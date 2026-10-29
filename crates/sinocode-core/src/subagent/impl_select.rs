// =============================================================================
// SinoCode Core - Subagent 部分发现收集、模型选择与复杂度评估
// =============================================================================

use super::*;

impl SubagentManager {
    /// 聚合子代理对话历史中所有 assistant 的非空正文，作为"阶段性发现"保全。
    ///
    /// 探索型子代理常被要求"边查边记"，但模型未必遵守；若它在中间轮次输出过
    /// 部分发现、触顶时最后一条却是空工具消息，旧逻辑会把这些发现全部丢弃。
    /// 这里按出现顺序拼接所有非空、非纯工具轨迹的 assistant 文本（去重、用
    /// 分隔线区隔），总长超过 [`PARTIAL_FINDINGS_MIN_CHARS`] 才视为有效结论。
    pub(super) fn collect_partial_findings(&self, messages: &[ChatMessage]) -> Option<String> {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut parts: Vec<String> = Vec::new();

        // Part A: 收集 assistant 的非空正文（原有逻辑）
        for m in messages {
            if m.role != "assistant" {
                continue;
            }
            let text = m.content.as_text();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 过短的语气词（"好的"、"继续"）不算实质发现
            if trimmed.chars().count() < 20 {
                continue;
            }
            // 按前 120 字符去重，避免模型重复同一段结论时被反复拼接
            let fingerprint: String = trimmed.chars().take(120).collect();
            if !seen.insert(fingerprint) {
                continue;
            }
            parts.push(trimmed.to_string());
        }

        // v1.0.372: Part B — 额外收集 tool role 的工具结果摘要
        // 探索型子代理 80%+ 的发现藏在 run_command / search_files / read_file 等工具结果里！
        // 此前 collect_partial_findings 只收 assistant 文本，触顶时 tool_result 全丢，
        // 父代理只能拿到模型在"最后一分钟"草草写的总结，大量实质性发现归零。
        // 现在额外抓最近 N 条成功工具结果的**摘要**（截断到合理长度，带工具名），
        // 作为"工具侧发现"补充进阶段性结论。
        let mut tool_summaries: Vec<String> = Vec::new();
        let mut tool_seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        const MAX_TOOL_SUMMARIES: usize = 15; // 最多保留 15 条工具结果
        const TOOL_RESULT_MAX_CHARS: usize = 1500; // 每条截断到 1500 字符

        // 反向遍历（最近的在前），先收重要的
        for m in messages.iter().rev() {
            if tool_summaries.len() >= MAX_TOOL_SUMMARIES {
                break;
            }
            if m.role != "tool" {
                continue;
            }
            let text = m.content.as_text();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 跳过明显是失败的短错误消息
            if trimmed.len() < 10 && (trimmed.contains("error") || trimmed.contains("Error")) {
                continue;
            }
            // 取前 1500 字符作为摘要
            let summary: String = trimmed.chars().take(TOOL_RESULT_MAX_CHARS).collect();
            let summary = if trimmed.chars().count() > TOOL_RESULT_MAX_CHARS {
                format!("{}...(truncated)", summary)
            } else {
                summary
            };
            // 按前 80 字符去重（同一个搜索被调多次）
            let fp: String = trimmed.chars().take(80).collect();
            if !tool_seen.insert(fp) {
                continue;
            }
            tool_summaries.push(summary);
        }

        // 反转 tool_summaries 恢复时间顺序
        tool_summaries.reverse();

        // 合并
        if !tool_summaries.is_empty() {
            parts.push(format!(
                "### 🛠️ 工具结果摘要（{} 条，按执行顺序）\n\n{}",
                tool_summaries.len(),
                tool_summaries.join("\n\n---\n\n")
            ));
        }

        if parts.is_empty() {
            return None;
        }
        let joined = parts.join("\n\n---\n\n");
        if joined.chars().count() >= PARTIAL_FINDINGS_MIN_CHARS {
            Some(joined)
        } else {
            None
        }
    }

    /// 根据策略选择模型
    ///
    /// 返回 (提供商名称, 模型名称)。
    /// 对于 SameAsParent 策略，使用主代理的当前模型；
    /// 对于 Fixed 策略，使用指定模型；
    /// 对于 Auto 策略，根据任务描述估算复杂度后选择对应模型。
    ///
    /// **R13-FIX-003 (MODEL-NOT-FOUND)**: 新增模型可用性检查。
    /// 子代理仅持有单一 provider，若父代理传入的模型不在该 provider 的
    /// `available_models` 列表中，API 会返回 HTTP 406 "model_not_found"。
    /// 现在统一在 `select_model` 中校验，不可用时回退到 provider 的默认模型。
    pub(super) fn select_model(
        &self,
        strategy: &ModelSelectionStrategy,
        task_description: &str,
    ) -> (String, String) {
        let (provider_name, model_name) = match strategy {
            ModelSelectionStrategy::SameAsParent => {
                (self.default_provider.clone(), self.default_model.clone())
            }
            ModelSelectionStrategy::Fixed { model, provider } => {
                let provider = provider
                    .clone()
                    .unwrap_or_else(|| self.default_provider.clone());
                (provider, model.clone())
            }
            ModelSelectionStrategy::Auto {
                simple_model,
                medium_model,
                complex_model,
            } => {
                let complexity = self.estimate_complexity(task_description);
                match complexity {
                    TaskComplexity::Simple => {
                        let model = simple_model
                            .clone()
                            .unwrap_or_else(|| self.default_model.clone());
                        info!("子代理自动选模型: 复杂度=Simple, 模型={}", model);
                        (self.default_provider.clone(), model)
                    }
                    TaskComplexity::Medium => {
                        let model = medium_model
                            .clone()
                            .unwrap_or_else(|| self.default_model.clone());
                        info!("子代理自动选模型: 复杂度=Medium, 模型={}", model);
                        (self.default_provider.clone(), model)
                    }
                    TaskComplexity::Complex => {
                        let model = complex_model
                            .clone()
                            .unwrap_or_else(|| self.default_model.clone());
                        info!("子代理自动选模型: 复杂度=Complex, 模型={}", model);
                        (self.default_provider.clone(), model)
                    }
                }
            }
        };

        // v1.0.325：模型可用性校验必须与实际推理链路一致。
        // - 有路由器（GUI 正常路径）：以父会话路由器为准——此前这里只查启动期固定
        //   provider，父会话模型不在其列表中时模型名被调包成默认 provider 的模型，
        //   随后流式推理按调包后的模型路由到无 cookie 的 provider，仍然 401。
        // - 无路由器（测试/外部直接构造 manager）：维持对固定 provider 的校验回退。
        let available = if let Some(router) = &self.router {
            // 静态列表 ∪ 动态目录：与 route/find_provider_for_model 的判定口径一致
            router.is_model_known(&model_name)
        } else {
            self.provider.is_model_available(&model_name)
        };
        if !available {
            // 三级 fallback 链：router.default_model → 当前 provider.default_model → SubagentManager.default_model
            // v1.0.362：原来只兜底 router.default_model，若该模型也不可用则直接交由底层报错。
            // 现在链式尝试多个来源，尽量找到一个有效模型。
            let fallback_from_router = if let Some(router) = &self.router {
                router.default_model()
            } else {
                None
            };
            let fallback_from_provider = if let Some(router) = &self.router {
                // 有路由器：通过 provider_name 在路由器里找对应 provider 的 default_model
                if !provider_name.is_empty() {
                    router
                        .get_provider(&provider_name)
                        .map(|p| p.config().default_model.clone())
                        .filter(|m| !m.is_empty())
                } else {
                    None
                }
            } else {
                // 无路由器：直接用固定 provider 的 default_model
                let dm = self.provider.default_model().to_string();
                if dm.is_empty() {
                    None
                } else {
                    Some(dm)
                }
            };
            let fallback_from_self = Some(self.default_model.clone()).filter(|m| !m.is_empty());

            let fallbacks: Vec<String> = vec![
                fallback_from_router,
                fallback_from_provider,
                fallback_from_self,
            ]
            .into_iter()
            .flatten()
            .collect();

            for fb in fallbacks {
                if fb != model_name && !fb.is_empty() {
                    let via = if !provider_name.is_empty() {
                        format!("（提供商: {}）", provider_name)
                    } else {
                        String::new()
                    };
                    warn!(
                        "子代理所选模型 '{}' 不可用，回退到模型 '{}'{}",
                        model_name, fb, via
                    );
                    return (provider_name, fb);
                }
            }
            // 所有 fallback 都无效：保留原名交给 chat_stream_for_model 的多 provider 兜底链
            warn!(
                "子代理所选模型 '{}' 不可用且无有效 fallback，交由底层兜底链",
                model_name
            );
        }
        (provider_name, model_name)
    }

    /// 估算任务复杂度
    ///
    /// R9-IMPROVE-024 (SUBAGENT-002): 改进任务复杂度评估算法。
    ///
    /// 此前实现的问题：
    /// 1. **无加权**：简单关键词和复杂关键词各计 1 分，"格式化" 和 "重构" 权重相同，
    ///    导致 "重构并格式化" 这种实际为 Complex 的任务被判为 Simple（1:1 平局走 Simple 分支）。
    /// 2. **无否定语境过滤**："不重构"、"无需优化"、"don't refactor" 等否定表述会被
    ///    误判为 Complex，导致模型选择过重。
    /// 3. **无任务规模信号**：忽略 "所有"、"整个"、"多文件"、"across modules" 等规模词，
    ///    这些词是复杂度的强信号。
    /// 4. **简单比较无阈值**：`complex_score > simple_score` 的简单比较缺乏明确阈值，
    ///    边界情况（如 1:0）行为不直观。
    ///
    /// 改进方案：
    /// - 加权评分：复杂关键词权重 3（架构/重构），中等权重 2（优化/设计），简单权重 1
    /// - 否定语境过滤：检测关键词前 8 字符内的否定词，过滤掉被否定的关键词
    /// - 任务规模信号：检测规模词，每命中一个为 complex_score 加 2 分
    /// - 阈值化决策：complex_score >= 3 且 > simple_score → Complex；
    ///   simple_score > 0 且 complex_score < 3 → Simple；否则 Medium
    pub(super) fn estimate_complexity(&self, description: &str) -> TaskComplexity {
        let desc = description.to_lowercase();

        // 加权关键词表（关键词, 权重）
        // 权重反映该词对复杂度的指示强度
        const SIMPLE_KEYWORDS: &[(&str, u32)] = &[
            ("格式化", 1),
            ("重命名", 1),
            ("查找", 1),
            ("列出", 1),
            ("简单", 1),
            ("format", 1),
            ("rename", 1),
            ("find", 1),
            ("list", 1),
            ("simple", 1),
        ];
        const COMPLEX_KEYWORDS: &[(&str, u32)] = &[
            // 高权重：架构性改动
            ("架构", 3),
            ("architect", 3),
            ("重构", 3),
            ("refactor", 3),
            ("restructure", 3),
            // 中权重：设计/优化
            ("设计", 2),
            ("design", 2),
            ("优化", 2),
            ("optimize", 2),
            ("多文件", 2),
            ("复杂", 2),
            ("complex", 2),
        ];
        // 任务规模信号词（命中即为复杂度强信号）
        const SCALE_KEYWORDS: &[&str] = &[
            "所有",
            "整个",
            "全部",
            "跨模块",
            "多个模块",
            "全面",
            "彻底",
            "all",
            "entire",
            "whole",
            "across modules",
            "multiple files",
            "comprehensive",
            "throughout",
        ];
        // 否定词（中英文），用于过滤被否定的关键词
        const NEGATION_WORDS: &[&str] = &[
            "不", "无需", "不要", "不用", "并非", "没有", "避免", "don't", "no need", "without",
            "not", "never", "avoid",
        ];

        // 检测某个关键词命中是否处于否定语境（关键词前 8 字符内出现否定词）
        // 注意：必须按字符（而非字节）切片，否则中文字符多字节会 panic
        let is_negated = |haystack: &str, keyword: &str| -> bool {
            if let Some(pos) = haystack.find(keyword) {
                // 取关键词前的字符（最多 8 个），按字符边界安全切片
                let prefix: String = haystack[..pos]
                    .chars()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                NEGATION_WORDS.iter().any(|neg| prefix.contains(neg))
            } else {
                false
            }
        };

        // 累加简单分（过滤被否定的关键词）
        let simple_score: u32 = SIMPLE_KEYWORDS
            .iter()
            .filter(|(kw, _)| desc.contains(kw) && !is_negated(&desc, kw))
            .map(|(_, w)| *w)
            .sum();

        // 累加复杂分（过滤被否定的关键词）
        let mut complex_score: u32 = COMPLEX_KEYWORDS
            .iter()
            .filter(|(kw, _)| desc.contains(kw) && !is_negated(&desc, kw))
            .map(|(_, w)| *w)
            .sum();

        // 任务规模信号：每个命中为 complex 加 2 分
        let scale_hits: u32 = SCALE_KEYWORDS
            .iter()
            .filter(|kw| desc.contains(*kw) && !is_negated(&desc, kw))
            .count() as u32;
        complex_score += scale_hits * 2;

        // 阈值化决策
        if complex_score >= 3 && complex_score > simple_score {
            TaskComplexity::Complex
        } else if simple_score > 0 && complex_score < 3 {
            TaskComplexity::Simple
        } else {
            TaskComplexity::Medium
        }
    }
}
