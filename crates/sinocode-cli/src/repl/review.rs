// =============================================================================
// SinoCode CLI - REPL 审查、测试修复与简化
// =============================================================================

use super::*;

impl ReplSession {
    /// 执行代码审查
    ///
    /// 通过路由器调用模型，对指定文件或项目进行多维度审查。
    pub(crate) async fn execute_review(&mut self, file_args: &str) -> anyhow::Result<()> {
        let file_paths: Vec<String> = if file_args.is_empty() {
            Vec::new()
        } else {
            file_args.split_whitespace().map(String::from).collect()
        };

        let dimensions = vec![
            ReviewDimension::Security,
            ReviewDimension::Performance,
            ReviewDimension::Maintainability,
            ReviewDimension::Style,
        ];

        println!("\n🔍 开始代码审查...");
        if file_paths.is_empty() {
            println!("   范围: 整个项目");
        } else {
            println!("   范围: {}", file_paths.join(", "));
        }
        println!(
            "   维度: {}\n",
            dimensions
                .iter()
                .map(|d| d.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );

        let file_paths_opt = if file_paths.is_empty() {
            None
        } else {
            Some(file_paths)
        };

        // 为每个维度调用模型进行审查
        let mut results: Vec<ReviewResult> = Vec::new();
        for dimension in &dimensions {
            println!("📋 审查维度: {} ...", dimension);

            let prompt = self.build_review_prompt(dimension, &file_paths_opt);
            self.messages.push(ChatMessage::user(&prompt));

            // 调用模型
            let model = self.current_model.clone();
            let mut request = ChatRequest::new(&model, self.messages.clone());
            if !self.tools.is_empty() {
                request = request.with_tools(self.tools.clone());
            }
            let max_tokens = self
                .router
                .get_provider(self.router.default_provider_name().unwrap_or(""))
                .map(|p| p.max_output_tokens())
                .unwrap_or(4096);
            request = request.with_max_tokens(max_tokens);

            let (content, tool_calls) =
                match self.try_route_stream_inference(&prompt, request).await {
                    Ok(result) => result,
                    Err(_) => {
                        match self.try_route_non_stream_inference(&prompt).await {
                            Ok(result) => result,
                            Err(e) => {
                                println!("   ❌ 审查失败: {}", e);
                                self.messages.pop(); // 移除用户消息
                                continue;
                            }
                        }
                    }
                };

            // 将助手响应添加到对话历史
            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(&content)
            } else {
                ChatMessage::assistant_with_tools(&content, tool_calls)
            };
            self.messages.push(assistant_msg);

            // 解析审查结果
            let result = self.parse_review_output_from_text(dimension, &content);
            results.push(result);
            println!();
        }

        // 输出审查报告
        self.print_review_report(&results);

        Ok(())
    }

    /// D4: 测试驱动修复循环
    ///
    /// 对标 /test 命令。运行项目测试，若失败则将失败信息
    /// 注入 agent 上下文触发自动修复，循环直到测试通过或达到最大迭代次数。
    ///
    /// # 参数
    /// - `args`: 最大迭代次数（默认 3，范围 1-10）
    pub(crate) async fn execute_test_fix(&mut self, args: &str) -> anyhow::Result<()> {
        let max_iterations = if args.trim().is_empty() {
            3
        } else {
            args.trim().parse::<usize>().unwrap_or(3).clamp(1, 10)
        };

        println!("\n🧪 开始测试驱动修复循环（最多 {} 轮）", max_iterations);
        println!("   项目目录: {}", self.project_dir.display());

        // 首次运行测试
        let mut result = sinocode_core::post_edit::run_tests(&self.project_dir).await;

        if result.passed {
            println!("✓ 所有测试通过，无需修复");
            return Ok(());
        }

        // Bug C2 修复：测试被跳过（命令缺失/未知项目类型）时直接退出，
        // 避免进入无意义的"修复→仍然跳过"循环
        if result.skipped {
            println!("⚠️ 测试被跳过，无法执行测试驱动修复：");
            println!("   {}", result.output);
            println!("   提示：请安装对应测试工具或确认项目类型后重试");
            return Ok(());
        }

        // Bug M1 修复：测试首次失败时，先尝试 2 次纯测试执行重试，
        // 过滤瞬时失败（flaky test、文件锁、缓存陈旧），避免无谓消耗 LLM 调用。
        const MAX_TEST_RETRIES: u32 = 2;
        let mut test_retry = 0u32;
        while !result.passed && !result.skipped && test_retry < MAX_TEST_RETRIES {
            test_retry += 1;
            let backoff = std::time::Duration::from_millis(500u64 * (1u64 << (test_retry - 1)));
            println!(
                "   ⟳ 测试可能瞬时失败，{}ms 后重试 ({}/{})",
                backoff.as_millis(),
                test_retry,
                MAX_TEST_RETRIES
            );
            tokio::time::sleep(backoff).await;
            result = sinocode_core::post_edit::run_tests(&self.project_dir).await;
        }
        // 重试后再次检查
        if result.passed {
            println!("✓ 测试在重试后通过（瞬时失败已过滤）");
            return Ok(());
        }
        if result.skipped {
            println!("⚠️ 重试后测试仍被跳过：{}", result.output);
            return Ok(());
        }

        println!("❌ 测试失败，开始修复循环...");

        for iteration in 1..=max_iterations {
            println!("\n─── 第 {}/{} 轮修复 ───", iteration, max_iterations);

            // 构造修复 prompt：包含测试失败信息
            let feedback = sinocode_core::post_edit::format_feedback(&[result.clone()])
                .unwrap_or_else(|| "测试失败，但无法获取详细失败信息".to_string());
            let prompt = format!(
                "测试驱动修复循环（第 {}/{} 轮）\n\n\
                以下是测试失败信息，请分析失败原因并修复代码：\n\n{}\n\n\
                要求：\n\
                1. 定位失败的测试和对应的源代码\n\
                2. 分析失败根因（不要只修复症状）\n\
                3. 使用 edit_file 等工具修复\n\
                4. 修复后不要重新运行测试（外部循环会自动运行）",
                iteration, max_iterations, feedback
            );

            // 调用 agent 修复（经 AgentLoop 完整工具调用循环）
            println!("🤖 调用 Agent 修复...");
            if let Err(e) = self.process_user_message(&prompt).await {
                println!("[错误] Agent 修复失败: {}", e);
                return Err(e);
            }

            // 重新运行测试
            println!("🧪 重新运行测试...");
            result = sinocode_core::post_edit::run_tests(&self.project_dir).await;

            if result.passed {
                println!("\n✓ 所有测试通过！修复成功（第 {} 轮）", iteration);
                return Ok(());
            }

            // Bug C2 修复：重试后变成 skipped（如测试工具被误删）也直接退出
            if result.skipped {
                println!("\n⚠️ 第 {} 轮后测试被跳过：{}", iteration, result.output);
                return Ok(());
            }

            println!("❌ 第 {} 轮修复后测试仍未通过", iteration);
        }

        println!("\n⚠️ 达到最大迭代次数 {}，测试仍未通过", max_iterations);
        let remaining = sinocode_core::post_edit::format_feedback(&[result])
            .unwrap_or_else(|| "（无法获取详细失败信息）".to_string());
        println!("   剩余失败信息：\n{}", remaining);

        Ok(())
    }

    /// 构建审查提示词
    pub(crate) fn build_review_prompt(
        &self,
        dimension: &ReviewDimension,
        file_paths: &Option<Vec<String>>,
    ) -> String {
        let files_desc = match file_paths {
            Some(paths) => paths.join(", "),
            None => "整个项目".to_string(),
        };

        match dimension {
            ReviewDimension::Security => format!(
                "请对以下文件进行安全性审查: {}\n\n\
                 关注以下方面:\n\
                 1. SQL 注入、XSS、CSRF 等常见漏洞\n\
                 2. 敏感信息泄露（硬编码密钥、日志中的敏感数据）\n\
                 3. 不安全的加密算法或随机数生成器\n\
                 4. 路径遍历、命令注入等攻击向量\n\
                 5. 权限和认证问题\n\n\
                 请以结构化格式输出:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Performance => format!(
                "请对以下文件进行性能审查: {}\n\n\
                 关注以下方面:\n\
                 1. 不必要的内存分配和拷贝\n\
                 2. O(n²) 或更高复杂度的算法\n\
                 3. 阻塞 I/O 操作\n\
                 4. 缺少缓存或重复计算\n\
                 5. 资源泄露（未关闭的连接、文件句柄）\n\n\
                 请以结构化格式输出:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Maintainability => format!(
                "请对以下文件进行可维护性审查: {}\n\n\
                 关注以下方面:\n\
                 1. 过长的函数或方法（>50行）\n\
                 2. 过深的嵌套（>3层）\n\
                 3. 重复代码\n\
                 4. 缺少错误处理\n\
                 5. 不清晰的命名和注释\n\n\
                 请以结构化格式输出:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Style => format!(
                "请对以下文件进行代码风格审查: {}\n\n\
                 关注以下方面:\n\
                 1. 命名规范一致性\n\
                 2. 代码格式化问题\n\
                 3. 注释质量\n\
                 4. 模块组织\n\
                 5. API 设计一致性\n\n\
                 请以结构化格式输出:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
        }
    }

    /// 从模型输出文本中解析审查结果
    pub(crate) fn parse_review_output_from_text(
        &self,
        dimension: &ReviewDimension,
        output: &str,
    ) -> ReviewResult {
        let mut score: u8 = 8;
        let mut issues = Vec::new();
        let mut suggestions = Vec::new();

        // 提取评分
        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("## 评分") || trimmed.starts_with("# 评分") {
                if let Some(num_part) = trimmed.split(':').nth(1) {
                    let num_str: String = num_part
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if let Ok(s) = num_str.parse::<u8>() {
                        if (1..=10).contains(&s) {
                            score = s;
                        }
                    }
                }
            }
        }

        // 解析问题行
        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("- [") {
                if let Some(end_bracket) = trimmed.find(']') {
                    let severity = trimmed[3..end_bracket].trim().to_string();
                    let rest = trimmed[end_bracket + 1..]
                        .trim_start_matches('-')
                        .trim()
                        .to_string();

                    // 尝试提取修复建议
                    let (main_part, fix_suggestion) = if let Some(start) = rest.rfind('(') {
                        if let Some(end) = rest.rfind(')') {
                            if start < end {
                                (
                                    rest[..start].trim().to_string(),
                                    Some(rest[start + 1..end].trim().to_string()),
                                )
                            } else {
                                (rest.clone(), None)
                            }
                        } else {
                            (rest.clone(), None)
                        }
                    } else {
                        (rest.clone(), None)
                    };

                    // 尝试提取文件路径和行号
                    let (file_path, line_number, description) =
                        if let Some(pos) = main_part.find(" - ") {
                            let loc = main_part[..pos].trim().to_string();
                            let desc = main_part[pos + 3..].trim().to_string();
                            if let Some(colon_pos) = loc.rfind(':') {
                                let line_num = loc[colon_pos + 1..].trim().parse::<u32>().ok();
                                (Some(loc[..colon_pos].trim().to_string()), line_num, desc)
                            } else {
                                (Some(loc), None, desc)
                            }
                        } else {
                            (None, None, main_part)
                        };

                    issues.push(sinocode_core::agent::ReviewIssue {
                        severity,
                        file_path,
                        line_number,
                        description,
                        fix_suggestion,
                    });
                }
            } else if trimmed.starts_with("- ") && !trimmed.starts_with("- [") {
                suggestions.push(trimmed[2..].trim().to_string());
            }
        }

        ReviewResult {
            dimension: dimension.to_string(),
            issues,
            score,
            suggestions,
        }
    }

    /// 打印审查报告
    pub(crate) fn print_review_report(&self, results: &[ReviewResult]) {
        println!("\n{}", "═".repeat(60));
        println!("📋 代码审查报告");
        println!("{}", "═".repeat(60));

        let mut total_score: u32 = 0;
        let mut total_issues: usize = 0;

        for result in results {
            total_score += result.score as u32;
            total_issues += result.issues.len();

            println!(
                "\n┌─ {} 审查 (评分: {}/10) ─┐",
                result.dimension, result.score
            );

            if result.issues.is_empty() {
                println!("│ ✅ 未发现问题");
            } else {
                for issue in &result.issues {
                    let severity_icon = match issue.severity.as_str() {
                        "critical" => "🔴",
                        "high" => "🟠",
                        "medium" => "🟡",
                        "low" => "🟢",
                        _ => "ℹ️",
                    };
                    let location = match (&issue.file_path, &issue.line_number) {
                        (Some(f), Some(l)) => format!("{}:{}", f, l),
                        (Some(f), None) => f.clone(),
                        _ => "N/A".to_string(),
                    };
                    println!(
                        "│ {} [{}] {} - {}",
                        severity_icon, issue.severity, location, issue.description
                    );
                    if let Some(fix) = &issue.fix_suggestion {
                        println!("│    💡 修复: {}", fix);
                    }
                }
            }

            if !result.suggestions.is_empty() {
                println!("│");
                for suggestion in &result.suggestions {
                    println!("│ 💡 {}", suggestion);
                }
            }

            println!("└{}┘", "─".repeat(40));
        }

        let avg_score = if !results.is_empty() {
            total_score / results.len() as u32
        } else {
            0
        };
        println!(
            "\n📊 总体评分: {}/10 | 发现问题: {} 个",
            avg_score, total_issues
        );
        println!("{}", "═".repeat(60));
    }

    /// 执行代码简化分析
    ///
    /// 通过路由器调用模型，对指定文件进行简化分析。
    pub(crate) async fn execute_simplify(&mut self, file_args: &str) -> anyhow::Result<()> {
        let file_paths: Vec<String> = if file_args.is_empty() {
            println!("❌ 请指定要简化分析的文件路径: /simplify <文件路径>");
            return Ok(());
        } else {
            file_args.split_whitespace().map(String::from).collect()
        };

        println!("\n🔧 开始代码简化分析...");
        println!("   文件: {}\n", file_paths.join(", "));

        let mut results: Vec<SimplifyResult> = Vec::new();

        for file_path in &file_paths {
            println!("📄 分析: {} ...", file_path);

            let prompt = format!(
                "请分析以下文件的代码复杂性，并提出简化建议: {}\n\n\
                 关注以下方面:\n\
                 1. 过度抽象（不必要的 trait、泛型、设计模式）\n\
                 2. 冗余代码（重复逻辑、无用变量）\n\
                 3. 不必要的复杂性（过度嵌套、复杂条件）\n\
                 4. 可合并的函数或模块\n\
                 5. 可用标准库替代的自定义实现\n\n\
                 对每个简化建议，提供原始代码和简化后的代码。\n\
                 输出格式:\n\
                 ## 复杂性问题:\n\
                 - [类型] 位置 - 描述\n\
                 ## 简化建议:\n\
                 - [类型] 描述\n\
                   原始: `代码`\n\
                   简化: `代码`\n\
                 ## 可节省行数: X",
                file_path
            );

            self.messages.push(ChatMessage::user(&prompt));

            // 调用模型
            let model = self.current_model.clone();
            let mut request = ChatRequest::new(&model, self.messages.clone());
            if !self.tools.is_empty() {
                request = request.with_tools(self.tools.clone());
            }
            let max_tokens = self
                .router
                .get_provider(self.router.default_provider_name().unwrap_or(""))
                .map(|p| p.max_output_tokens())
                .unwrap_or(4096);
            request = request.with_max_tokens(max_tokens);

            let (content, tool_calls) =
                match self.try_route_stream_inference(&prompt, request).await {
                    Ok(result) => result,
                    Err(_) => match self.try_route_non_stream_inference(&prompt).await {
                        Ok(result) => result,
                        Err(e) => {
                            println!("   ❌ 简化分析失败: {}", e);
                            self.messages.pop();
                            continue;
                        }
                    },
                };

            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(&content)
            } else {
                ChatMessage::assistant_with_tools(&content, tool_calls)
            };
            self.messages.push(assistant_msg);

            // 解析简化结果
            let result = self.parse_simplify_output_from_text(file_path, &content);
            results.push(result);
            println!();
        }

        // 输出简化报告
        self.print_simplify_report(&results);

        Ok(())
    }

    /// 从模型输出文本中解析简化结果
    pub(crate) fn parse_simplify_output_from_text(
        &self,
        file_path: &str,
        output: &str,
    ) -> SimplifyResult {
        let mut complexities = Vec::new();
        let mut suggestions = Vec::new();
        let mut lines_savable: u32 = 0;

        for line in output.lines() {
            let trimmed = line.trim();

            // 解析复杂性问题
            if trimmed.starts_with("- [") && !trimmed.contains("简化建议") {
                if let Some(end_bracket) = trimmed.find(']') {
                    let issue_type = trimmed[3..end_bracket].trim().to_string();
                    let rest = trimmed[end_bracket + 1..]
                        .trim_start_matches('-')
                        .trim()
                        .to_string();

                    let (location, description) = if let Some(pos) = rest.find(" - ") {
                        (
                            rest[..pos].trim().to_string(),
                            rest[pos + 3..].trim().to_string(),
                        )
                    } else {
                        (String::new(), rest)
                    };

                    complexities.push(sinocode_core::agent::ComplexityIssue {
                        issue_type,
                        location,
                        description,
                    });
                }
            }

            // 解析可节省行数
            if trimmed.contains("可节省行数") {
                if let Some(num_str) = trimmed.split(':').nth(1) {
                    let num: String = num_str.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(n) = num.parse::<u32>() {
                        lines_savable = n;
                    }
                }
            }
        }

        // 解析简化建议
        let mut in_suggestions = false;
        let mut current: Option<sinocode_core::agent::SimplifySuggestion> = None;

        for line in output.lines() {
            let trimmed = line.trim();

            if trimmed.starts_with("## 简化建议") {
                in_suggestions = true;
                continue;
            }
            if trimmed.starts_with("## ") && in_suggestions {
                in_suggestions = false;
                if let Some(s) = current.take() {
                    suggestions.push(s);
                }
                continue;
            }

            if in_suggestions && trimmed.starts_with("- [") {
                if let Some(s) = current.take() {
                    suggestions.push(s);
                }
                if let Some(end_bracket) = trimmed.find(']') {
                    let suggestion_type = trimmed[3..end_bracket].trim().to_string();
                    let description = trimmed[end_bracket + 1..]
                        .trim_start_matches('-')
                        .trim()
                        .to_string();
                    current = Some(sinocode_core::agent::SimplifySuggestion {
                        suggestion_type,
                        description,
                        original: None,
                        simplified: None,
                    });
                }
            } else if in_suggestions {
                if let Some(ref mut s) = current {
                    if trimmed.starts_with("原始:") || trimmed.starts_with("原始：") {
                        let code = trimmed
                            .trim_start_matches("原始:")
                            .trim_start_matches("原始：")
                            .trim();
                        s.original = Some(
                            code.trim_start_matches('`')
                                .trim_end_matches('`')
                                .to_string(),
                        );
                    } else if trimmed.starts_with("简化:") || trimmed.starts_with("简化：") {
                        let code = trimmed
                            .trim_start_matches("简化:")
                            .trim_start_matches("简化：")
                            .trim();
                        s.simplified = Some(
                            code.trim_start_matches('`')
                                .trim_end_matches('`')
                                .to_string(),
                        );
                    }
                }
            }
        }

        if let Some(s) = current.take() {
            suggestions.push(s);
        }

        SimplifyResult {
            file_path: file_path.to_string(),
            complexities,
            suggestions,
            lines_savable,
        }
    }

    /// 打印简化报告
    pub(crate) fn print_simplify_report(&self, results: &[SimplifyResult]) {
        println!("\n{}", "═".repeat(60));
        println!("🔧 代码简化分析报告");
        println!("{}", "═".repeat(60));

        let mut total_savable: u32 = 0;
        let mut total_suggestions: usize = 0;

        for result in results {
            total_savable += result.lines_savable;
            total_suggestions += result.suggestions.len();

            println!("\n┌─ {} ─┐", result.file_path);

            if result.complexities.is_empty() {
                println!("│ ✅ 未发现复杂性问题");
            } else {
                println!("│ 复杂性问题:");
                for issue in &result.complexities {
                    println!(
                        "│   ⚠️ [{}] {} - {}",
                        issue.issue_type, issue.location, issue.description
                    );
                }
            }

            if !result.suggestions.is_empty() {
                println!("│");
                println!("│ 简化建议:");
                for suggestion in &result.suggestions {
                    println!(
                        "│   💡 [{}] {}",
                        suggestion.suggestion_type, suggestion.description
                    );
                    if let Some(ref original) = suggestion.original {
                        println!("│      原始: {}", truncate_str(original, 80));
                    }
                    if let Some(ref simplified) = suggestion.simplified {
                        println!("│      简化: {}", truncate_str(simplified, 80));
                    }
                }
            }

            if result.lines_savable > 0 {
                println!("│");
                println!("│ 📊 可节省行数: {}", result.lines_savable);
            }

            println!("└{}┘", "─".repeat(40));
        }

        println!(
            "\n📊 总计: {} 个简化建议, 可节省 {} 行代码",
            total_suggestions, total_savable
        );
        println!("{}", "═".repeat(60));
    }
}
