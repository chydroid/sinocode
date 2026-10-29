// =============================================================================
// SinoCode Core - Agent Loop: 工具调用恢复
// =============================================================================

use super::*;

impl AgentLoop {
    /// 从文本内容中恢复文本包裹的工具调用
    ///
    /// 某些 provider（OpenRouter/Kimi/Mistral 等）不遵循标准 tool_calls 格式，
    /// 而是把工具调用包在纯文本里输出。此函数尝试从 text content 中解析出工具调用。
    ///
    /// 支持的格式：
    /// 1. `to=functions.xxx\n{json}`（OpenRouter/Kimi 风格）
    /// 2. `<tool_call>\n{"name":"xxx","arguments":{json}}\n</tool_call>`（Mistral 风格）
    /// 3. ````tool_code\nxxx\n{json}````（部分 provider）
    ///
    /// 仅当 `tool_calls` 为空且 `content` 中检测到工具调用模式时才尝试恢复。
    /// 恢复成功后从 content 中移除已解析的工具调用部分。
    ///
    /// 返回恢复的工具调用数量。
    pub(crate) fn recover_text_wrapped_tool_call(
        content: &mut String,
        tool_calls: &mut Vec<ToolCall>,
    ) -> usize {
        // v1.0.478：即使模型已通过原生 channel 给出了 tool_calls，正文里仍可能残留
        // 同一批调用的「文本化渲染」（实测形状见 strip_degenerate_tool_call_text）。
        // 旧实现在此直接 return 0，正文原样发给前端/写入历史 → 用户看到
        // `[tool_call: <call_name>…</call_name> <arg_name>…</arg_name> …]` 这类
        // 无意义片段。此处改为「只清洗、不解析」：剥掉退化文本，绝不把已有调用
        // 再解析一遍（避免产生重复调用）。
        if !tool_calls.is_empty() {
            let cleaned = Self::strip_degenerate_tool_call_text(content);
            if &cleaned != content {
                *content = cleaned;
            }
            return 0;
        }
        if content.is_empty() {
            return 0;
        }

        let mut recovered: Vec<ToolCall> = Vec::new();
        let mut cleaned_content = content.clone();

        // 格式1: to=functions.xxx\n{json}
        if let Some(recovery) = Self::parse_to_functions_format(&cleaned_content) {
            recovered.extend(recovery.calls);
            cleaned_content = recovery.cleaned_text;
        }

        // 格式2: <tool_call>\n{"name":"xxx","arguments":{json}}\n</tool_call>
        if recovered.is_empty() {
            if let Some(recovery) = Self::parse_xml_tool_call_format(&cleaned_content) {
                recovered.extend(recovery.calls);
                cleaned_content = recovery.cleaned_text;
            }
        }

        // 格式3: DSML 格式（MiniMax 模型）<｜DSML｜tool_calls>...</｜DSML｜tool_calls>
        if recovered.is_empty() {
            if let Some(recovery) = Self::parse_dsml_tool_call_format(&cleaned_content) {
                recovered.extend(recovery.calls);
                cleaned_content = recovery.cleaned_text;
            }

            // format4: MiniMax generic XML format
            if recovered.is_empty() {
                if let Some(recovery) = Self::parse_minimax_generic_format(&cleaned_content) {
                    recovered.extend(recovery.calls);
                    cleaned_content = recovery.cleaned_text;
                }
            }
        }

        // 格式5: 宽松泛型格式（无专用外层标记，靠 <invoke name="..."> 锚定）
        //
        // v1.0.435：部分模型（如 stealth/space-bunny-alpha）会输出 `<function_calls>`
        // 开标签却缺失对应闭标签、用 `</function>` 误闭合 `<invoke>`、参数写成
        // `<parameter=tasks>`（无引号）等畸形组合。前四个格式均要求精确的闭标签
        // （尤其 parse_minimax_generic_format 的 `text.find(end_marker)?` 硬失败），
        // 遇到这类输出会静默失败 → tool_calls 为空 → 分类器判 Final → 任务提前
        // 静默终止。此处改以 invoke 锚点 + 容错闭标签做兜底解析。
        if recovered.is_empty() {
            if let Some(recovery) = Self::parse_invoke_anchor_format(&cleaned_content) {
                recovered.extend(recovery.calls);
                cleaned_content = recovery.cleaned_text;
            }
        }

        // 格式6: Anthropic 风格 <tool_use> 文本块
        //
        // v1.0.464：线上事故——DS4-Flash 把本该走原生 tool_call 通道的调用退化成
        // 纯文本输出（实测形状：`<tool_use>\n{"name":"run_command","arguments":{…}}\n
        // </tool_use>`，闭合行还被误写成以 tool_call 结尾的标签（与开标签 tool_use 不配对））。前五个格式均不识别该形状，
        // 于是解析全落空 → tool_calls 为空 → 分类器判 Final → 整段 XML 被当
        // 最终回复，任务带着一个从未执行的命令「假完成」。此处补齐专用解析器。
        if recovered.is_empty() {
            if let Some(recovery) = Self::parse_tool_use_format(&cleaned_content) {
                recovered.extend(recovery.calls);
                cleaned_content = recovery.cleaned_text;
            }
        }

        // 格式7: `<function=NAME>` / `<function name="NAME">` + `<parameter=K>V</parameter>`
        //
        // v1.0.478：实测事故——模型把 run_subagents_parallel 调用写成
        // `<tool_call><function=NAME><parameter=intent>…</parameter><parameter=tasks>[…]
        // </parameter></function></tool_call>`。格式2 要求 `<tool_call>` 内是 JSON
        // （此块内是 XML 体 → 解析失败），格式5 要求 `<invoke name=` 锚点（此处是
        // `<function=`），导致前六个解析器全部落空 → 分类器判 TextToolCall →
        // 连发两轮「你提到了要执行的操作，但没有实际调用工具」，白白烧掉两轮推理。
        // 此处补齐专用解析器。
        if recovered.is_empty() {
            if let Some(recovery) = Self::parse_function_tag_format(&cleaned_content) {
                recovered.extend(recovery.calls);
                cleaned_content = recovery.cleaned_text;
            }
        }

        if recovered.is_empty() {
            // 不再静默丢弃：命中工具调用标记却解析不出调用，是「任务莫名停止」类
            // 故障的典型征兆。记录原文前缀，便于事后定位模型侧的协议漂移。
            if Self::has_unparsed_tool_call_markers(content) {
                warn!(
                    "检测到工具调用标记但未能解析出任何调用，疑似模型输出协议异常；content 前 {} 字符：{:?}",
                    300,
                    content.chars().take(300).collect::<String>()
                );
            }
            return 0;
        }

        let count = recovered.len();
        warn!(
            "从文本内容中恢复了 {} 个文本包裹的工具调用（非标准 provider 兼容）",
            count
        );
        tool_calls.extend(recovered);
        *content = cleaned_content.trim().to_string();
        count
    }

    /// 解析 Anthropic 风格 `<tool_use>{json}</tool_use>` 文本块
    ///
    /// v1.0.464。实测退化形状（DS4-Flash，事故会话 [265]）：
    /// ```text
    /// <tool_use>
    /// {"name": "run_command", "arguments": {"command": "...", ...}}
    ///
    /// </tool_use>
    /// ```
    /// 特征：
    /// 1. 外层 `<tool_use>` ... `</tool_use>`（闭标签缺失时退化为读到文本末尾，
    ///    剩余的截断场景交由 looks_like_tool_call_anchor 触发重试）；
    /// 2. 块内第一个平衡 JSON 对象携带 name/arguments 载荷；
    /// 3. 可能误嵌其他协议的残留标记（随消费区间一并清理）。
    pub(super) fn parse_tool_use_format(text: &str) -> Option<ToolCallRecovery> {
        const OPEN: &str = "<tool_use>";
        const CLOSE: &str = "</tool_use>";

        let mut calls: Vec<ToolCall> = Vec::new();
        let mut consumed: Vec<(usize, usize)> = Vec::new();

        let mut search_from = 0usize;
        while search_from < text.len() {
            let Some(open_rel) = text[search_from..].find(OPEN) else {
                break;
            };
            let open_start = search_from + open_rel;
            let body_start = open_start + OPEN.len();
            // 闭标签缺失时读到文本末尾（畸形但常见）
            let (block_end, body_end) = match text[body_start..].find(CLOSE) {
                Some(p) => (body_start + p + CLOSE.len(), body_start + p),
                None => (text.len(), text.len()),
            };
            // 无论本块是否解析成功，下一轮都从本块末尾继续（防死循环）
            search_from = block_end.max(body_start + 1);

            let body = &text[body_start..body_end];

            // 块内第一个平衡 JSON 对象即调用载荷
            let Some(json_rel) = body.find('{') else {
                warn!(
                    "<tool_use> 块内无 JSON 载荷，跳过：{:?}",
                    body.chars().take(120).collect::<String>()
                );
                continue;
            };
            let Some(json_str) = Self::extract_balanced_json(&body[json_rel..]) else {
                warn!(
                    "<tool_use> 块内 JSON 未闭合（疑似 max_tokens 截断），跳过：{:?}",
                    body.chars().take(120).collect::<String>()
                );
                continue;
            };

            let parsed: serde_json::Value = match serde_json::from_str(json_str) {
                Ok(v) => v,
                Err(e) => {
                    warn!(
                        "<tool_use> 块 JSON 解析失败: {}, raw={:?}",
                        e,
                        json_str.chars().take(200).collect::<String>()
                    );
                    continue;
                }
            };

            let Some(name) = parsed.get("name").and_then(|v| v.as_str()) else {
                warn!("<tool_use> 块缺少 name 字段，跳过");
                continue;
            };
            if name.is_empty() {
                continue;
            }

            let arguments = match parsed.get("arguments") {
                // provider 把 arguments 预序列化成了字符串
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => "{}".to_string(),
            };

            consumed.push((open_start, block_end));
            calls.push(ToolCall {
                id: format!("recovered_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: name.to_string(),
                    arguments,
                },
            });
        }

        if calls.is_empty() {
            return None;
        }

        // 清理已消费区间（跳过重叠部分），并剥离三反引号 fence 残留
        let mut cleaned = String::with_capacity(text.len());
        let mut cursor = 0usize;
        for (s, e) in consumed {
            if s > cursor {
                cleaned.push_str(&text[cursor..s]);
            }
            cursor = cursor.max(e);
        }
        if cursor < text.len() {
            cleaned.push_str(&text[cursor..]);
        }
        let fence = "`".repeat(3);
        cleaned = cleaned.replace(&fence, "");

        info!("<tool_use> 文本块解析成功：{} 个调用", calls.len());
        Some(ToolCallRecovery {
            calls,
            cleaned_text: cleaned.trim().to_string(),
        })
    }

    /// 解析 `<function=NAME>` / `<function name="NAME">` + `<parameter=K>V</parameter>` 格式
    ///
    /// v1.0.478。实测退化形状（DeepSeek-V4.1-Flash，事故会话 [49]）：
    /// ```text
    /// <tool_call><function=run_subagents_parallel>
    /// <parameter=intent>…</parameter>
    /// <parameter=tasks>[{…}]</parameter>
    /// </function></tool_call>
    /// ```
    /// 特征：
    /// 1. 调用名写在 `<function=NAME>`（无引号）或 `<function name="NAME">` 开标签里；
    /// 2. 参数写成 `<parameter=K>V</parameter>` 或 `<parameter name="K">V</parameter>`；
    /// 3. 外层可能再套一层 `<tool_call>`（本解析器负责顺带清理）。
    pub(super) fn parse_function_tag_format(text: &str) -> Option<ToolCallRecovery> {
        // 开标签：兼容 `<function=NAME>`、`<function name="NAME">`、`<function name=NAME>`
        static OPEN_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r#"<function(?:\s*name\s*=\s*"?([^"\s>]+)"?|\s*=\s*"?([^"\s>]+)"?)\s*>"#,
            )
            .expect("OPEN_RE 模式为编译期常量，必须合法")
        });
        // 参数：兼容 `<parameter name="K">V</parameter>`、`<parameter=K>V</parameter>`
        static PARAM_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r#"(?s)<parameter(?:\s*name\s*=\s*"([^"]+)"|\s*=\s*"?([^"\s>]+)"?)[^>]*>(.*?)</parameter>"#,
            )
            .expect("PARAM_RE 模式为编译期常量，必须合法")
        });

        let opens: Vec<(usize, usize, String)> = OPEN_RE
            .captures_iter(text)
            .filter_map(|cap| {
                let m = cap.get(0)?;
                let name = cap.get(1).or_else(|| cap.get(2))?.as_str().to_string();
                if name.is_empty() {
                    return None;
                }
                Some((m.start(), m.end(), name))
            })
            .collect();
        if opens.is_empty() {
            return None;
        }

        const CLOSE: &str = "</function>";
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut consumed: Vec<(usize, usize)> = Vec::new();

        for (idx, (open_start, body_start, name)) in opens.iter().enumerate() {
            // 本块正文上界：下一个 `<function` 起点（防贪婪吞并后续调用）或文本末尾
            let next_boundary = opens.get(idx + 1).map(|(s, _, _)| *s).unwrap_or(text.len());
            let close_rel = text[*body_start..next_boundary]
                .find(CLOSE)
                .map(|p| p + *body_start);
            let body_end = close_rel.unwrap_or(next_boundary);
            let block_end = close_rel.map(|p| p + CLOSE.len()).unwrap_or(next_boundary);

            let mut args = serde_json::Map::new();
            for p in PARAM_RE.captures_iter(&text[*body_start..body_end]) {
                let pname = match (p.get(1), p.get(2)) {
                    (Some(g), _) => g.as_str().to_string(),
                    (None, Some(g)) => g.as_str().to_string(),
                    (None, None) => continue,
                };
                let raw = p
                    .get(3)
                    .map(|m| m.as_str().trim().to_string())
                    .unwrap_or_default();
                let value = serde_json::from_str::<serde_json::Value>(&raw)
                    .unwrap_or(serde_json::Value::String(raw));
                args.insert(pname, value);
            }

            consumed.push((*open_start, block_end));
            calls.push(ToolCall {
                id: format!("function_tag_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: name.clone(),
                    arguments: serde_json::Value::Object(args).to_string(),
                },
            });
        }

        if calls.is_empty() {
            return None;
        }

        // 清理已消费区间，并顺带剥离外层可能残留的 `<tool_call>` 包裹标签
        let mut cleaned = String::with_capacity(text.len());
        let mut cursor = 0usize;
        for (s, e) in consumed {
            if s > cursor {
                cleaned.push_str(&text[cursor..s]);
            }
            cursor = cursor.max(e);
        }
        if cursor < text.len() {
            cleaned.push_str(&text[cursor..]);
        }
        for tag in ["<tool_call>", "</tool_call>", "</function>"] {
            cleaned = cleaned.replace(tag, "");
        }

        info!(
            "<function=…> 文本块解析成功：{} 个调用（function 标签格式）",
            calls.len()
        );
        Some(ToolCallRecovery {
            calls,
            cleaned_text: cleaned.trim().to_string(),
        })
    }

    /// 解析 `to=functions.xxx\n{json}` 格式的工具调用
    pub(super) fn parse_to_functions_format(text: &str) -> Option<ToolCallRecovery> {
        let marker = "to=functions.";
        let pos = text.find(marker)?;
        let after_marker = &text[pos + marker.len()..];

        // 提取工具名（直到换行或空白）
        let name_end = after_marker
            .find(|c: char| c.is_whitespace() || c == '\n')
            .unwrap_or(after_marker.len());
        let tool_name = after_marker[..name_end].trim();
        if tool_name.is_empty() {
            return None;
        }

        // 提取 JSON 参数（从第一个 { 开始）
        let json_start = after_marker.find('{')?;
        let json_slice = &after_marker[json_start..];

        // 流式解析 JSON 对象（找到匹配的闭合括号）
        let json_str = Self::extract_balanced_json(json_slice)?;

        // 验证 JSON 可解析
        // R11-DEEP-003: 修复错误吞噬。原 `.ok()?` 把 JSON 解析失败静默转为 None，
        // 导致模型请求的工具调用被完全丢弃且无日志。Agent 误以为模型未发起工具调用，
        // 用户看到"模型说要用某工具但实际没调用"且日志查不到原因。
        if let Err(e) = serde_json::from_str::<serde_json::Value>(json_str) {
            warn!(
                "工具调用 JSON 恢复失败（balanced_json 路径）: {}, raw={:?}",
                e,
                json_str.chars().take(200).collect::<String>()
            );
            return None;
        }

        // 构建清理后的文本（移除工具调用部分）
        let cleaned = format!(
            "{}{}",
            &text[..pos],
            &after_marker[json_start + json_str.len()..]
        );

        Some(ToolCallRecovery {
            calls: vec![ToolCall {
                id: format!("recovered_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: tool_name.to_string(),
                    arguments: json_str.to_string(),
                },
            }],
            cleaned_text: cleaned,
        })
    }

    /// 解析 `<tool_call>\n{"name":"xxx","arguments":{json}}\n</tool_call>` 格式
    pub(super) fn parse_xml_tool_call_format(text: &str) -> Option<ToolCallRecovery> {
        let start_marker = "<tool_call>";
        let end_marker = "</tool_call>";

        let start_pos = text.find(start_marker)?;
        let end_pos = text.find(end_marker)?;
        if end_pos <= start_pos + start_marker.len() {
            return None;
        }

        let json_str = text[start_pos + start_marker.len()..end_pos].trim();
        // R11-DEEP-003: 修复错误吞噬。同 balanced_json 路径，原 `.ok()?` 静默丢弃解析失败。
        let parsed: serde_json::Value = match serde_json::from_str(json_str) {
            Ok(v) => v,
            Err(e) => {
                warn!(
                    "工具调用 JSON 恢复失败（XML marker 路径 {}..{}）: {}, raw={:?}",
                    start_marker,
                    end_marker,
                    e,
                    json_str.chars().take(200).collect::<String>()
                );
                return None;
            }
        };

        let name = parsed.get("name")?.as_str()?.to_string();
        let arguments = parsed
            .get("arguments")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "{}".to_string());

        let cleaned = format!(
            "{}{}",
            &text[..start_pos],
            &text[end_pos + end_marker.len()..]
        );

        Some(ToolCallRecovery {
            calls: vec![ToolCall {
                id: format!("recovered_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall { name, arguments },
            }],
            cleaned_text: cleaned,
        })
    }

    /// 解析 DSML 格式的工具调用（DeepSeek / MiniMax 的特殊记号序列化）
    ///
    /// 规范形状：
    /// ```xml
    /// <｜DSML｜tool_calls>
    /// <｜DSML｜invoke name="read_file">
    /// <｜DSML｜parameter name="file_path" string="true">/path/to/file</｜DSML｜parameter>
    /// </｜DSML｜invoke>
    /// </｜DSML｜tool_calls>
    /// ```
    ///
    /// v1.0.480：整段重写。旧实现硬要求「精确的 `<｜DSML｜tool_calls>` 外层标记」+
    /// 「`<｜DSML｜invoke name="x">` 属性写法」，`text.find(start_marker)?` 一找不到外层
    /// 标记就整体返回 None。实测事故会话 session_202610162240193770000
    /// （deepseek-v4.1-flash）的三处真实形状没有一个满足：
    ///   · 外层标记整个缺失，正文直接以 `<｜DSML｜invoke name="run_command">` 开头；
    ///   · 标签名被本地化：`<｜DSML｜调用 run_subagents_parallel>`；
    ///   · 参数名写法漂移：`<｜DSML｜parameter=tasks>`（无引号）、
    ///     `<｜DSML｜parameter>intent>值`（名字漏在标签外的正文里）、闭合写成裸 `</｜DSML｜>`。
    /// 于是恢复链一个调用都拿不到 → `looks_like_tool_call_anchor` 同样认不出（它只认
    /// ASCII `<invoke`）→ 分类器判 Final → 整段工具调用被当作最终回复写进历史并结束任务，
    /// 用户看到的就是「乱码 + 任务假完成」。
    ///
    /// 新策略：先把 DSML 记号**规范化**成通用 `<invoke name="x">` / `<parameter name="k">`
    /// 形状，再交给已验证足够宽容的 `parse_invoke_anchor_format` 解析（复用既有容错逻辑，
    /// 不再造第二套）。cleaned_text 仍按**原文**的 DSML 产物区间重建，避免规范化出来的
    /// 人工标签泄漏进历史正文。
    #[allow(clippy::regex_creation_in_loops)]
    pub(super) fn parse_dsml_tool_call_format(text: &str) -> Option<ToolCallRecovery> {
        let normalized = Self::normalize_dsml_tags(text)?;
        let mut recovery = Self::parse_invoke_anchor_format(&normalized)?;
        let (span_start, span_end) = Self::dsml_artifact_span(text)?;
        recovery.cleaned_text = format!("{}{}", &text[..span_start], &text[span_end..])
            .trim()
            .to_string();
        info!(
            "DSML 工具调用解析成功：{} 个调用（记号规范化后复用泛型锚点解析）",
            recovery.calls.len()
        );
        Some(recovery)
    }

    /// DSML 标签匹配：`<｜DSML｜xxx>` / `</｜DSML｜>`
    ///
    /// 分隔符实测是全角竖线 U+FF5C，但模型也会漂移到 ASCII `|`，两者都收。
    /// `[^\n<>]*` 而非 `[^<>]*`：标签内禁止跨行，否则流式截断留下的半个标签会把
    /// 后面的正常正文整段吞掉。
    pub(super) fn dsml_tag_re() -> &'static regex::Regex {
        static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"</?[|｜]\s*DSML\s*[|｜][^\n<>]*>")
                .expect("DSML 标签模式为编译期常量，必须合法")
        });
        &RE
    }

    /// DSML 产物在原文中的字节区间：首个标签起点 ~ 末个标签终点
    ///
    /// 必须用原文算：规范化之后的文本与原文字节偏移已不对应，按它切除会切错位置。
    pub(super) fn dsml_artifact_span(text: &str) -> Option<(usize, usize)> {
        let mut span: Option<(usize, usize)> = None;
        for m in Self::dsml_tag_re().find_iter(text) {
            span = Some(match span {
                Some((start, _)) => (start, m.end()),
                None => (m.start(), m.end()),
            });
        }
        span
    }

    /// 取单个 DSML 标签里的记号名与属性串（`</｜DSML｜parameter>` → `parameter`）
    pub(super) fn dsml_tag_body(tag: &str) -> Option<&str> {
        static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^</?[|｜]\s*DSML\s*[|｜]\s*([^<>]*)>$")
                .expect("DSML 标签体模式为编译期常量，必须合法")
        });
        RE.captures(tag)?.get(1).map(|m| m.as_str())
    }

    /// 从标签体提取键名，兼容 `name="k"` / `=k` / 裸词 `k` 三种写法
    ///
    /// `keyword` 是已知标签名（parameter / invoke / 调用），先剥掉它再取剩下的第一个
    /// 标识符。`name` 自身不算键名——否则残缺写法 `parameter name=` 会解析出一个名为
    /// name 的幽灵参数。
    pub(super) fn dsml_tag_key(body: &str, keyword: &str) -> Option<String> {
        static RE_NAMED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r#"name\s*=\s*"([^"]+)""#)
                .expect("RE_NAMED 模式为编译期常量，必须合法")
        });
        static RE_IDENT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"[A-Za-z_][A-Za-z0-9_.\-]*")
                .expect("RE_IDENT 模式为编译期常量，必须合法")
        });
        if let Some(c) = RE_NAMED.captures(body) {
            return c.get(1).map(|m| m.as_str().to_string());
        }
        let after = body.rsplit(keyword).next().unwrap_or("");
        let key = RE_IDENT.find(after).map(|m| m.as_str().to_string())?;
        if key == "name" {
            return None;
        }
        Some(key)
    }

    /// 把 DSML 记号逐标签改写为通用 XML 标签，标签之间的正文原样保留
    ///
    /// 返回 None 表示 DSML 标签不足 2 个：单个 `<｜DSML｜ calls>` 之类的残留片段不构成
    /// 一次调用，只应由 strip_degenerate_tool_call_text 清洗，不该进解析路径。
    pub(super) fn normalize_dsml_tags(text: &str) -> Option<String> {
        let tags: Vec<(usize, usize, String)> = Self::dsml_tag_re()
            .find_iter(text)
            .map(|m| (m.start(), m.end(), m.as_str().to_string()))
            .collect();
        if tags.len() < 2 {
            return None;
        }
        // 实测漂移 `<｜DSML｜parameter>intent>值`：参数名漏在标签外的正文开头
        static RE_LEAKED_NAME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r#"^\s*([A-Za-z_][A-Za-z0-9_.\-]*)>"#)
                .expect("RE_LEAKED_NAME 模式为编译期常量，必须合法")
        });

        let mut out = String::with_capacity(text.len());
        let mut cursor = 0usize;
        // 裸闭合标签 `</｜DSML｜>` 到底闭合了谁，只能靠这对状态判定
        let mut inside_param = false;
        let mut inside_invoke = false;
        // 闭标签用 concat! 拼出，避免与正文里的同名标记在源码里混淆
        const CLOSE_PARAM: &str = concat!("<", "/parameter", ">");
        const CLOSE_INVOKE: &str = concat!("<", "/invoke", ">");

        for (idx, (start, end, raw)) in tags.iter().enumerate() {
            out.push_str(&text[cursor..*start]);
            cursor = *end;

            let body = Self::dsml_tag_body(raw).unwrap_or("");
            let lowered = body.to_ascii_lowercase();
            let is_param = lowered.contains("parameter");
            let is_invoke = lowered.contains("invoke") || body.contains("调用");
            let is_wrapper = lowered.contains("tool_calls")
                || lowered.contains("function_calls")
                || lowered.trim() == "calls";
            if raw.starts_with("</") {
                // 闭标签：先认标签自带的类型，认不出来再退到状态机兜底
                if is_param {
                    out.push_str(CLOSE_PARAM);
                    inside_param = false;
                } else if is_invoke {
                    if inside_param {
                        out.push_str(CLOSE_PARAM);
                        inside_param = false;
                    }
                    out.push_str(CLOSE_INVOKE);
                    inside_invoke = false;
                } else if is_wrapper {
                    if inside_param {
                        out.push_str(CLOSE_PARAM);
                        inside_param = false;
                    }
                    if inside_invoke {
                        out.push_str(CLOSE_INVOKE);
                        inside_invoke = false;
                    }
                } else if inside_param {
                    // 裸闭合：优先闭合尚未关闭的最内层结构
                    out.push_str(CLOSE_PARAM);
                    inside_param = false;
                } else if inside_invoke {
                    out.push_str(CLOSE_INVOKE);
                    inside_invoke = false;
                }
                continue;
            }
            if is_param {
                let mut key = Self::dsml_tag_key(body, "parameter");
                if key.is_none() {
                    // 名字漏在标签外时读回来，并把这段 `intent>` 从正文里删掉；
                    // 否则参数名丢失、参数值还多带一个前缀。
                    let next_start = tags.get(idx + 1).map(|(s, _, _)| *s).unwrap_or(text.len());
                    if let Some(caps) = RE_LEAKED_NAME.captures(&text[*end..next_start]) {
                        key = caps.get(1).map(|m| m.as_str().to_string());
                        cursor = *end + caps.get(0).map(|m| m.end()).unwrap_or(0);
                    }
                }
                match key {
                    Some(k) => out.push_str(&format!(r#"<parameter name="{k}">"#)),
                    None => out.push_str(r#"<parameter>"#),
                }
                inside_param = true;
            } else if is_invoke {
                let kw = if lowered.contains("invoke") {
                    "invoke"
                } else {
                    "调用"
                };
                // 工具名缺失 → 无法定位调用目标：丢标签、留正文
                if let Some(n) = Self::dsml_tag_key(body, kw) {
                    out.push_str(&format!(r#"<invoke name="{n}">"#));
                    inside_invoke = true;
                }
            } else if is_wrapper {
                out.push_str("<function_calls>");
            }
            // 其余未知记号：丢标签、留正文，由后续闭标签状态机兜底
        }
        out.push_str(&text[cursor..]);
        Some(out)
    }

    /// 内容里是否存在「成形的」DSML 调用块（≥2 个标签，且至少一个带调用语义）
    ///
    /// 本函数参与控制流，因此比诊断用的 has_unparsed_tool_call_markers 严格：单个残留
    /// 标签（实测中原生 tool_calls 旁边漂出来的 `<｜DSML｜ calls>`）不算调用意图——否则
    /// 每个残留片段都会白白烧掉一轮重试。
    pub(super) fn has_dsml_call_shape(content: &str) -> bool {
        if !content.contains("DSML") {
            return false;
        }
        let mut tags = 0usize;
        let mut has_call_semantics = false;
        for m in Self::dsml_tag_re().find_iter(content) {
            tags += 1;
            let body = Self::dsml_tag_body(m.as_str()).unwrap_or("");
            let lowered = body.to_ascii_lowercase();
            if lowered.contains("parameter")
                || lowered.contains("invoke")
                || body.contains("调用")
                || lowered.contains("name=")
            {
                has_call_semantics = true;
            }
        }
        tags >= 2 && has_call_semantics
    }
    /// 解析 MiniMax 通用 XML 格式的工具调用
    ///
    /// 支持三种格式：
    /// <summary>
    /// // 格式1 (invoke + parameter 子元素):
    /// // <minimax:tool_call>
    /// //   <invoke name="grep_search">
    /// //     <parameter name="path">xxx</parameter>
    /// //   </invoke>
    /// // </minimax:tool_call>
    /// //
    /// // 格式2 (tool_name 作为元素名):
    /// // <minimax:tool_call>
    /// //   <grep_search>
    /// //     <parameter name="path">xxx</parameter>
    /// //   </grep_search>
    /// // </minimax:tool_call>
    /// //
    /// // 格式3 (invoke 内联 JSON):
    /// // <minimax:tool_call>
    /// //   <invoke name="grep_search">{"path":"xxx"}</invoke>
    /// // </minimax:tool_call>
    /// </summary>
    #[allow(clippy::regex_creation_in_loops)]
    pub(super) fn parse_minimax_generic_format(text: &str) -> Option<ToolCallRecovery> {
        let start_marker = "<minimax:tool_call>";
        let end_marker = "</minimax:tool_call>";

        let start_pos = text.find(start_marker);
        let end_pos = text.find(end_marker)?;

        let block = if let Some(sp) = start_pos {
            if end_pos > sp + start_marker.len() {
                &text[sp + start_marker.len()..end_pos]
            } else {
                return None;
            }
        } else {
            &text[..end_pos]
        };
        let mut calls = Vec::new();

        // Format 1 & 3: <invoke name="tool_name">...(<parameter> or inline JSON)
        let invoke_pattern =
            regex::Regex::new(r#"<invoke\s+name="([^"]+)"\s*>(.*?)</invoke>"#).ok()?;

        for invoke_cap in invoke_pattern.captures_iter(block) {
            let name = invoke_cap.get(1)?.as_str().to_string();
            let invoke_body = invoke_cap.get(2)?.as_str();
            #[allow(clippy::regex_creation_in_loops)]
            // Try Format 3: invoke body is inline JSON
            let trimmed_body = invoke_body.trim();
            if !trimmed_body.is_empty() && trimmed_body.starts_with("{") {
                if let Ok(json_args) = serde_json::from_str::<serde_json::Value>(trimmed_body) {
                    if json_args.is_object() {
                        calls.push(ToolCall {
                            id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name,
                                arguments: json_args.to_string(),
                            },
                        });
                        continue;
                    }
                }
            }

            // Format 1: parse <parameter> elements
            let param_pattern =
                regex::Regex::new(r#"<parameter\s+name="([^"]+)"\s*>(.*?)</parameter>"#).ok()?;

            let mut args = serde_json::Map::new();
            for param_cap in param_pattern.captures_iter(invoke_body) {
                let param_name = param_cap.get(1)?.as_str().to_string();
                let param_value = param_cap.get(2)?.as_str().trim().to_string();
                let value = serde_json::from_str::<serde_json::Value>(&param_value)
                    .unwrap_or(serde_json::Value::String(param_value));
                args.insert(param_name, value);
            }

            calls.push(ToolCall {
                id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name,
                    arguments: serde_json::Value::Object(args).to_string(),
                },
            });
        }

        // Format 2a: <tool_name>...</invoke> (tool name as element, invoke as closing)
        // MiniMax generic format where tool name is the tag, closing tag is always </invoke>
        if calls.is_empty() {
            let named_pattern =
                regex::Regex::new(r#"<([a-zA-Z_][a-zA-Z0-9_]*)\b[^>]*>(.*?)</invoke>"#).ok()?;

            for named_cap in named_pattern.captures_iter(block) {
                #[allow(clippy::regex_creation_in_loops)]
                let name = named_cap.get(1)?.as_str().to_string();
                let body = named_cap.get(2)?.as_str();

                // Skip structural elements
                if name == "invoke" || name == "parameter" || name == "minimax" {
                    continue;
                }

                // Must contain <parameter> elements to be a valid tool call
                let param_pattern =
                    regex::Regex::new(r#"<parameter\s+name="([^"]+)"\s*>(.*?)</parameter>"#)
                        .ok()?;

                let mut args = serde_json::Map::new();
                for param_cap in param_pattern.captures_iter(body) {
                    let param_name = param_cap.get(1)?.as_str().to_string();
                    let param_value = param_cap.get(2)?.as_str().trim().to_string();
                    let value = serde_json::from_str::<serde_json::Value>(&param_value)
                        .unwrap_or(serde_json::Value::String(param_value));
                    args.insert(param_name, value);
                }

                if !args.is_empty() {
                    calls.push(ToolCall {
                        id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                        call_type: "function".to_string(),
                        function: FunctionCall {
                            name,
                            arguments: serde_json::Value::Object(args).to_string(),
                        },
                    });
                }
            }
        }

        // Format 2b: Fallback - <invoke> block without name, first <parameter> value is tool name
        // Handles malformed format like: <read,

        if calls.is_empty() {
            let fallback_pattern = regex::Regex::new(r#"<invoke>\s*(.*?)</invoke>"#).ok()?;

            for fallback_cap in fallback_pattern.captures_iter(block) {
                let body = fallback_cap.get(1)?.as_str();

                let param_pattern =
                    regex::Regex::new(r#"<parameter\s+name="([^"]+)"\s*>(.*?)</parameter>"#)
                        .ok()?;

                let mut args = serde_json::Map::new();
                let mut tool_name = None;

                for (i, param_cap) in param_pattern.captures_iter(body).enumerate() {
                    let param_name = param_cap.get(1)?.as_str().to_string();
                    let param_value = param_cap.get(2)?.as_str().trim().to_string();
                    let value = serde_json::from_str::<serde_json::Value>(&param_value)
                        .unwrap_or_else(|_| serde_json::Value::String(param_value.clone()));

                    if i == 0 {
                        tool_name = Some(param_value);
                    } else {
                        args.insert(param_name, value);
                    }
                }

                if let Some(name) = tool_name {
                    calls.push(ToolCall {
                        id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                        call_type: "function".to_string(),
                        function: FunctionCall {
                            name,
                            arguments: serde_json::Value::Object(args).to_string(),
                        },
                    });
                }
            }

            // Try malformed format: <tool_name, <parameter>...</invoke>
            if calls.is_empty() {
                let malformed_pattern =
                    regex::Regex::new(r#"<([a-zA-Z_][a-zA-Z0-9_]*)\s*,\s*[^>]*>(.*?)</invoke>"#)
                        .ok()?;

                for malformed_cap in malformed_pattern.captures_iter(block) {
                    let name = malformed_cap.get(1)?.as_str().to_string();
                    let body = malformed_cap.get(2)?.as_str();

                    if name == "invoke" || name == "parameter" || name == "minimax" {
                        continue;
                    }

                    let param_pattern =
                        regex::Regex::new(r#"<parameter\s+name="([^"]+)"\s*>(.*?)</parameter>"#)
                            .ok()?;

                    let mut args = serde_json::Map::new();
                    for param_cap in param_pattern.captures_iter(body) {
                        let param_name = param_cap.get(1)?.as_str().to_string();
                        let param_value = param_cap.get(2)?.as_str().trim().to_string();
                        let value = serde_json::from_str::<serde_json::Value>(&param_value)
                            .unwrap_or(serde_json::Value::String(param_value));
                        args.insert(param_name, value);
                    }

                    if !args.is_empty() {
                        calls.push(ToolCall {
                            id: format!("minimax_{}", uuid::Uuid::new_v4().as_simple()),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name,
                                arguments: serde_json::Value::Object(args).to_string(),
                            },
                        });
                    }
                }
            }
        }

        let cleaned = match start_pos {
            Some(sp) => format!("{}{}", &text[..sp], &text[end_pos + end_marker.len()..]),
            None => text[end_pos + end_marker.len()..].to_string(),
        };

        if !calls.is_empty() {
            info!(
                "MiniMax 工具调用解析成功: {} 个调用, start_pos={:?}, end_pos={}",
                calls.len(),
                start_pos,
                end_pos
            );
        } else {
            debug!("MiniMax 工具调用解析失败: 未找到有效的工具调用");
        }

        Some(ToolCallRecovery {
            calls,
            cleaned_text: cleaned,
        })
    }

    /// 判断内容是否含有「疑似工具调用」标记（用于解析失败时的可观测性告警）
    ///
    /// v1.0.435：仅作诊断用途，不参与控制流，因此可以放宽到宁可误报。
    /// 若内容含这些标记却最终 `tool_calls` 为空，说明模型与框架之间的工具调用
    /// 协议出现了漂移——这正是「任务莫名停止、且日志无痕」的根因所在。
    pub(crate) fn has_unparsed_tool_call_markers(content: &str) -> bool {
        const MARKERS: [&str; 15] = [
            "<function_calls>",
            "</function_calls>",
            "<invoke",
            "<parameter",
            "to=functions.",
            "<minimax:tool_call>",
            "<｜DSML｜tool_calls>",
            "<tool_call>",
            "</tool_call>",
            "<function_call",
            // v1.0.464：DeepSeek/Anthropic 风格回退。部分模型（如 DS4-Flash）会把本该走
            // 原生 tool_call 通道的调用，以 Anthropic 的 <tool_use> 文本块退化输出
            // （实测形状：<tool_use>\n{"name":..,"arguments":{..}}\n</tool_use>）。
            // 此前五种解析器与标记表均未覆盖该形状，导致「工具调用被原样当文本输出 →
            // 分类器判 Final → 任务假完成」。补充标记与专用解析器（见 parse_tool_use_format）。
            "<tool_use>",
            // v1.0.478：`<function=NAME>` / `<function name="NAME">` 退化开标签
            // （实测：`<tool_call><function=run_subagents_parallel><parameter=intent>…`）。
            "<function=",
            "<function name=",
            // v1.0.480：DSML 特殊记号的任意漂移形状。实测事故里 `<｜DSML｜invoke …>` 缺外层
            // 标记、标签名被本地化成 `<｜DSML｜调用 X>`、闭合写成裸 `</｜DSML｜>`，旧解析器
            // 全部落空。标记表是 Final 分支前的最后一道安全网（见 classify_assistant_step
            // 第 7 步）：命中即判 TextToolCall 走重试，而不是把整段协议文本当最终回复收尾。
            // 只认带竖线的完整记号，避免正文单纯提到 DSML 一词就误触发重试。
            "｜DSML｜",
            "|DSML|",
        ];
        MARKERS.iter().any(|m| content.contains(m))
    }

    /// 高置信度判定：正文里存在「模型想调用工具」的锚点信号
    ///
    /// v1.0.435。与 `has_unparsed_tool_call_markers`（宽松、仅诊断）不同，
    /// 本函数参与控制流，必须低误报——只有出现 `<invoke name="工具名"` 或
    /// `to=functions.` 这类几乎不可能出现在自然语言正文里的结构才返回 true。
    /// 因此避免了"模型在讲解 XML 格式"时被误判成要调工具。
    pub(crate) fn looks_like_tool_call_anchor(content: &str) -> bool {
        // `to=functions.` 是协议前缀，自然语言正文里不会出现，可直接判定
        if content.contains("to=functions.") {
            return true;
        }

        // v1.0.480：DSML 特殊记号调用块。实测事故里整段调用写成
        // `<｜DSML｜调用 run_subagents_parallel>` + `<｜DSML｜parameter>intent>…` + 裸
        // `</｜DSML｜>`：既没有 ASCII `<invoke`，也没有旧代码要求的精确外层标记，于是本函数
        // 返回 false → 分类器判 Final → 工具调用文本被当最终回复写进历史、任务假完成。
        // 结构要求见 has_dsml_call_shape（避免把「讲解 DSML 协议」误判成要调工具）。
        if Self::has_dsml_call_shape(content) {
            warn!(
                "响应含 DSML 特殊记号调用块（退化的工具调用输出），判为需重试而非最终回复；\
             content 前 120 字符：{:?}",
                content.chars().take(120).collect::<String>()
            );
            return true;
        }

        // v1.0.478：`<function=NAME>` / `<function name="NAME">` + 参数体的退化形状
        // （实测：`<tool_call><function=run_subagents_parallel><parameter=intent>…`）。
        // 要求同时出现 function 开标签与参数/闭标签，避免把「讲解 XML 语法」误判成调用。
        static RE_FUNCTION_TAG: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| {
                regex::Regex::new(
                    r#"<function(?:\s*name\s*=\s*"?[^"\s>]+"?|\s*=\s*"?[^"\s>]+"?)\s*>"#,
                )
                .expect("RE_FUNCTION_TAG 模式为编译期常量，必须合法")
            });
        if RE_FUNCTION_TAG.is_match(content)
            && (content.contains("<parameter") || content.contains("</function"))
        {
            warn!(
                "响应含 <function=…> 文本块（退化的工具调用输出），判为需重试而非最终回复；\
             content 前 120 字符：{:?}",
                content.chars().take(120).collect::<String>()
            );
            return true;
        }

        // v1.0.464：Anthropic 风格 <tool_use> 块。单独出现开标签不足以判定
        // （模型可能在讲解格式），要求块内同时带 JSON 载荷（"name":）或
        // 误嵌的  闭合标记，才认定是退化的工具调用。
        // 实测事故形状（四行）：开标签 <tool_use>、JSON 载荷、一行误写的
        // tool_call 结尾闭合标签、末行 tool_use 结尾闭合标签 —— 若不拦截会直落 Final，把整段 XML 当最终回复假完成。
        if content.contains("<tool_use>") {
            // 要求 JSON 载荷（"name":）才判定——只提格式名不算，避免误报重试
            let has_payload = content.contains("\"name\":");
            if has_payload {
                warn!(
                    "响应含 <tool_use> 文本块（退化的工具调用输出），判为需重试而非最终回复；\
                 content 前 120 字符：{:?}",
                    content.chars().take(120).collect::<String>()
                );
                return true;
            }
        }

        // 其余情况要求「结构完整度」达标：真正的工具调用会带参数或闭标签，
        // 而模型在讲解 XML 语法时通常只提一句开标签（`<invoke name="tool">`）。
        // 只认开标签会把"讲解格式"误判成"要调工具"，白白触发重试并弹出
        // 误导性Warning —— 那是比原 bug 更糟的回归。
        let has_invoke = regex::Regex::new(r#"<invoke\b[^>]*name\s*=\s*"[^"]+""#)
            .is_ok_and(|re| re.is_match(content));
        if !has_invoke {
            return false;
        }
        let has_payload = content.contains("<parameter")
            || content.contains("</invoke>")
            || content.contains("</function_calls>")
            || content.contains("</function>")
            || content.contains("<｜DSML｜tool_calls>")
            || content.contains("<minimax:tool_call>");
        has_payload
            // 外层标记完整存在时，本身就足以说明意图
            || content.contains("<function_calls>")
            || content.contains("<minimax:tool_call>")
            || content.contains("<｜DSML｜tool_calls>")
    }

    /// 宽松泛型解析器：以 `<invoke name="xxx">` 为锚点，容错各种畸形闭标签
    ///
    /// v1.0.435。背景：某些模型会把工具调用包在纯文本里输出，但形状不规整：
    /// ```text
    /// <function_calls>              ← 有开标签
    /// <invoke name="run_subagents_parallel">
    /// <parameter name="intent">…</parameter>
    /// <parameter=tasks>[{…}]</parameter>   ← 无引号写法
    /// </function>                   ← 用 </function> 误闭合
    /// ```
    /// 既无 `</function_calls>` 也无 `</invoke>`，导致既有四个格式解析器全部落空。
    ///
    /// 策略：
    /// 1. 用 `<invoke name="...">` 开标签锚定调用起点；
    /// 2. 块的结束位置依次尝试 `</invoke>` → `</function_calls>` →
    ///    `</function>` → 下一个 `<invoke` 起点 → 文本末尾，全部容错；
    /// 3. 参数标签同时接受 `<parameter name="x">` 与 `<parameter=x>` 两种写法；
    /// 4. 参数值优先按 JSON 解析，失败则退化为字符串，保证不丢信息。
    pub(super) fn parse_invoke_anchor_format(text: &str) -> Option<ToolCallRecovery> {
        // 锚点：<invoke 后可跟空白/引号/name=，宽松匹配以兼容 `<invoke name=` 与 `<invoke>`
        let open_re = regex::Regex::new(r#"<invoke\b[^>]*name\s*=\s*"([^"]+)""#).ok()?;

        let mut spans: Vec<(usize, usize, String)> = Vec::new();
        for cap in open_re.captures_iter(text) {
            let m = cap.get(0)?;
            spans.push((m.start(), m.end(), cap.get(1)?.as_str().to_string()));
        }
        if spans.is_empty() {
            return None;
        }

        // 候选闭标签，按优先级在前一个块内查找
        const CLOSERS: [&str; 3] = ["</invoke>", "</function_calls>", "</function>"];
        let invoke_open_re = regex::Regex::new(r#"<invoke\b[^>]*>"#).ok()?;

        let mut calls: Vec<ToolCall> = Vec::new();
        // 已消费的文本区间（用于拼装 cleaned_text），按出现顺序合并
        let mut consumed: Vec<(usize, usize)> = Vec::new();

        for (idx, (start, body_start, name)) in spans.iter().enumerate() {
            // 本块的正文终点：优先取「下一个 invoke 起点」作为上界，避免贪婪匹配吞掉后续调用
            let next_boundary = spans.get(idx + 1).map(|(s, _, _)| *s).unwrap_or(text.len());

            // 闭标签必须在 [body_start, next_boundary) 内，否则会串到下一个调用里
            let close_rel = CLOSERS
                .iter()
                .filter_map(|c| {
                    text[*body_start..next_boundary]
                        .find(c)
                        .map(|p| p + *body_start)
                })
                .min();

            let body_end = close_rel.unwrap_or(next_boundary);
            let invoke_body = &text[*body_start..body_end];

            // 块起点可能包含更外层的 <function_calls> 开标签，一并计入待清理区间
            let block_start = invoke_open_re
                .find_iter(text)
                .find(|m| m.start() == *start)
                .map(|m| m.start())
                .unwrap_or(*start);
            consumed.push((block_start, body_end));

            // 参数：兼容 name="x" 与 裸 =x 两种写法
            // 必须加 (?s)：参数值常跨多行（如 JSON 数组、代码片段），Rust regex
            // 的 `.` 默认不匹配换行，漏掉会导致静默解析出零参数。
            // 模式为编译期常量：本函数会被循环调用逐块解析 invoke，用 LazyLock
            // 只编译一次（修复 clippy regex_creation_in_loop）。
            static PARAM_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(
                r#"(?s)<parameter\b[^>]*(?:name\s*=\s*"([^"]+)"|=\s*"?([A-Za-z_][A-Za-z0-9_.\-]*)"?)[^>]*>(.*?)</parameter>"#,
            )
            .expect("PARAM_RE 模式为编译期常量，必须合法")
            });
            let param_re = &*PARAM_RE;

            let mut args = serde_json::Map::new();
            for p in param_re.captures_iter(invoke_body) {
                let pname = match (p.get(1), p.get(2)) {
                    (Some(g), _) => g.as_str().to_string(),
                    (None, Some(g)) => g.as_str().to_string(),
                    // 既无 name= 也无裸 =x 形态：取开标签里第一个标识符作为参数名
                    (None, None) => {
                        let open_tag = p.get(0).map(|m| m.as_str()).unwrap_or("");
                        static IDENT_RE: std::sync::LazyLock<regex::Regex> =
                            std::sync::LazyLock::new(|| {
                                regex::Regex::new(r#"[A-Za-z_][A-Za-z0-9_.\-]*"#)
                                    .expect("IDENT_RE 模式为编译期常量，必须合法")
                            });
                        match IDENT_RE.find(open_tag) {
                            Some(m) => m.as_str().to_string(),
                            None => continue,
                        }
                    }
                };
                let raw = p
                    .get(3)
                    .map(|m| m.as_str().trim().to_string())
                    .unwrap_or_default();
                let value = serde_json::from_str::<serde_json::Value>(&raw)
                    .unwrap_or(serde_json::Value::String(raw));
                args.insert(pname, value);
            }

            // 参数被模型用 `</function>` 之类误闭合时兜底：整块当单个 JSON 参数
            if args.is_empty() {
                let t = invoke_body.trim();
                if !t.is_empty() && t.starts_with('{') {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
                        if let Some(obj) = v.as_object() {
                            for (k, val) in obj {
                                args.insert(k.clone(), val.clone());
                            }
                        }
                    }
                }
            }

            if args.is_empty() {
                warn!(
                    "宽松泛型解析：工具 \"{}\" 未解析出任何参数，按空参数调用处理",
                    name
                );
            }

            calls.push(ToolCall {
                id: format!("invoke_anchor_{}", uuid::Uuid::new_v4().as_simple()),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: name.clone(),
                    arguments: serde_json::Value::Object(args).to_string(),
                },
            });
        }

        if calls.is_empty() {
            return None;
        }

        // 清理已消费的区间，并顺带剥掉可能残留的外层开标签
        let mut cleaned = String::with_capacity(text.len());
        let mut cursor = 0usize;
        for (s, e) in consumed {
            if s > cursor {
                cleaned.push_str(&text[cursor..s]);
            }
            cursor = cursor.max(e);
        }
        if cursor < text.len() {
            cleaned.push_str(&text[cursor..]);
        }
        for tag in [
            "<function_calls>",
            "</function_calls>",
            "</tool_call>",
            "</function>",
            "</invoke>",
        ] {
            cleaned = cleaned.replace(tag, "");
        }

        info!(
            "宽松泛型工具调用解析成功：{} 个调用（容错闭标签格式）",
            calls.len()
        );

        Some(ToolCallRecovery {
            calls,
            cleaned_text: cleaned.trim().to_string(),
        })
    }
    /// 从字符串中提取平衡的 JSON 对象
    ///
    /// 从第一个 `{` 开始，找到匹配的 `}` 闭合，
    /// 处理嵌套大括号和字符串内的大括号。
    pub(super) fn extract_balanced_json(s: &str) -> Option<&str> {
        let bytes = s.as_bytes();
        if bytes.is_empty() || bytes[0] != b'{' {
            return None;
        }

        let mut depth: i32 = 0;
        let mut in_string = false;
        let mut escape = false;

        for (i, &b) in bytes.iter().enumerate() {
            if escape {
                escape = false;
                continue;
            }
            if b == b'\\' && in_string {
                escape = true;
                continue;
            }
            if b == b'"' {
                in_string = !in_string;
                continue;
            }
            if in_string {
                continue;
            }
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[..=i]);
                }
            }
        }
        None
    }

    pub(super) fn classify_assistant_step(
        &self,
        tool_calls: &[ToolCall],
        content: &str,
        finish_reason: &Option<String>,
    ) -> StepClassification {
        // 1. 有工具调用 → 继续
        if !tool_calls.is_empty() {
            return StepClassification::Continue;
        }

        // 1.5 v1.0.435 安全网：无结构化工具调用、但正文里有高置信度工具调用锚点，
        // 说明上一轮文本兜底解析（recover_text_wrapped_tool_call）没能吃下这种形状。
        // 此时若按下面的路径落到 Final，会把整段 XML 当最终回复收尾 —— 表现为
        // 「任务莫名其妙停止」且日志无痕。这里改为重试，让模型以更规范的协议重发，
        // 而不是静默结束一个尚未完成的任务。
        if Self::looks_like_tool_call_anchor(content) {
            warn!(
                "响应含工具调用锚点(<invoke/function_calls)但未解析出结构化调用，\
                 判为需重试而非最终回复（避免任务静默终止）；content 前 120 字符：{:?}",
                content.chars().take(120).collect::<String>()
            );
            return StepClassification::TextToolCall;
        }

        // 2. finish_reason = error → 失败
        if finish_reason.as_deref() == Some("error") {
            return StepClassification::Failed("模型返回错误".to_string());
        }

        // 3. finish_reason = content_filter → 被过滤
        if finish_reason.as_deref() == Some("content_filter") {
            return StepClassification::Filtered;
        }

        // 4. 无文本内容 → 区分 ThinkOnly 和 Invalid
        let content_trimmed = content.trim();
        if content_trimmed.is_empty() {
            // 如果有思考内容但无文本内容 → ThinkOnly
            // （扩展思考模式下，模型可能只返回思考内容而无文本输出）
            if self.last_inference_had_thinking {
                // P6.2: GPT reasoning models 可能合法地以 reasoning 结束 step 而无 text part。
                // 之前的分类总是返回 ThinkOnly，导致对 GPT 系列模型触发不必要重试（最多 3 次）。
                // 参考 MiMo-Code 5a19a94：当模型匹配 gpt-* / o1 / o3 / o4 等 reasoning model
                // 且 step 有 reasoning 但无 text 时，分类为 Final 而非 ThinkOnly。
                if self.is_gpt_reasoning_model() {
                    debug!("GPT reasoning model 以 reasoning 结束 step（无 text），分类为 Final");
                    return StepClassification::Final;
                }
                return StepClassification::ThinkOnly;
            }
            return StepClassification::Invalid;
        }

        // 5. 有文本内容但看起来像工具调用描述 → TextToolCall
        if Self::looks_like_task_intent(content) {
            return StepClassification::TextToolCall;
        }

        // 6. 输出被 max_tokens 截断（finish_reason=length/max_tokens/...）→ 禁止判为最终。
        //    截断意味着模型尚未说完/尚未发出工具调用（常因超大上下文耗尽了输出配额，
        //    只剩一段没写完的诊断/计划文字）。此时复用「ThinkOnly / 需续写」路径注入
        //    续写提示继续推进，避免把半截的「先重新读取文件确认现状：」当最终回复收尾，
        //    产生残缺的 Done 输出。
        if Self::is_truncated_finish_reason(finish_reason) {
            return StepClassification::ThinkOnly;
        }

        // 6.5 v1.0.473 安全网：finish_reason 缺失（None）+ 正文以延续性标点
        //     （冒号/逗号/顿号）结尾 → 判为被截断，复用 ThinkOnly 续写路径。
        //     背景见 collect_stream 内的 v1.0.473 注释：z-ai 系网关的流失从不
        //     携带 finish_reason，截断与正常结束同为 None；上游已按「None +
        //     延续标点 + 无工具调用」补了 stream_interrupted 哨兵（第 6 步拦截），
        //     这里兜底覆盖上游标记缺失的残余路径（非流式收集、其它调用方直接
        //     传入 finish_reason=None 的场景），避免半截话再次被当最终回复收尾。
        if finish_reason.is_none() && Self::content_ends_mid_sentence(content_trimmed) {
            warn!(
                "finish_reason 缺失且正文以延续性标点结尾，判为输出被截断（需续写）而非最终回复；\
                 content 尾部 80 字符：{:?}",
                content_trimmed
                    .chars()
                    .rev()
                    .take(80)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            );
            return StepClassification::ThinkOnly;
        }

        // 7. v1.0.468 安全网（收口兜底）：走到这里说明内容非空、非截断、
        //    非任务意图叙述，按理是正常最终回复。但若正文里仍残留未解析的
        //    工具调用标记（<invoke>/<parameter>/<function_calls>/<tool_use> 等），
        //    说明模型本意是要调工具，只是格式没被解析器吃下——此时若直落
        //    Final，会把整段 XML 当最终回复假完成，任务在无总结的情况下
        //    静默终止（用户反馈的"任务没完成也没出总结就停了"）。
        //    此处用宽松的 `has_unparsed_tool_call_markers` 兜底，命中即判
        //    TextToolCall 走重试路径，让模型以规范协议重发，而不是收尾。
        if Self::has_unparsed_tool_call_markers(content) {
            warn!(
                "正文含未解析的工具调用标记却走到 Final 分支，判为需重试而非最终回复；\
                 content 前 120 字符：{:?}",
                content.chars().take(120).collect::<String>()
            );
            return StepClassification::TextToolCall;
        }

        // 7.5 v1.0.525 安全网：正文最后一句是「我这就去做」这类未完成的行动意图，
        //    但本轮没有任何工具调用 —— 模型把动作写进了正文却没发调用。若按
        //    Final 收尾，任务会在半途静默结束（用户只看到一大段推演、既没完成
        //    也没总结）。2026-10-29 21:11 事故：16k 字英文推演以
        //    "Let me check `run_command_shell` first." 结尾，会话直接 Completed。
        if Self::content_ends_with_pending_action(content) {
            warn!(
                "正文以未完成的行动意图结尾却无工具调用，判为需续写而非最终回复；\
                 content 尾部 80 字符：{:?}",
                content_trimmed
                    .chars()
                    .rev()
                    .take(80)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            );
            return StepClassification::ThinkOnly;
        }

        // 8. 正常完成
        StepClassification::Final
    }
}
