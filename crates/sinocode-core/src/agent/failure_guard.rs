// =============================================================================
// SinoCode Core - Agent Loop: 写失败熔断
// =============================================================================

use super::*;

/// 从单条 edit 项取 old_string 锚点（别名 old_str / old；缺失返回空串）
fn edit_old_string(edit: &serde_json::Value) -> String {
    edit.get("old_string")
        .or_else(|| edit.get("old_str"))
        .or_else(|| edit.get("old"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_default()
}

impl AgentLoop {
    // =========================================================================
    // D2：语义级写工具重复失败熔断（对齐 Reasonix `repeat_failure_guard.go`）
    // =========================================================================

    /// 是否为语义级熔断关注的写工具（edit_file / multi_edit / multi_file_edit）
    ///
    /// 仅针对「以 old_string 锚点定位」的编辑工具：其失败根因通常是锚点过期
    /// （内容已变/未找到/不唯一），换 new_string 无法解决，故按 old_string 判重。
    /// 其他写工具（write_file 全量覆盖等）重复失败由既有 tool_cooldown/连续失败
    /// 机制处理，不纳入本熔断。
    pub(super) fn is_anchor_edit_tool(&self, tool_name: &str) -> bool {
        matches!(tool_name, "edit_file" | "multi_edit" | "multi_file_edit")
    }

    /// 从工具参数提取语义签名：`"{tool}\u{0}{path}\u{0}{old_strings}"`
    ///
    /// old_strings 用 `\u{1}` 连接（multi_edit 取全部 edits 的 old_string）。
    /// 归一化 path：相对路径拼接 project_root，统一正斜杠、去 `\\?\`。返回
    /// `(signature, paths, old_strings)`；解析失败返回 None（不参与熔断）。
    pub(super) fn anchor_edit_signature(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<(String, Vec<String>, Vec<String>)> {
        // v1.0.340：multi_edit/multi_file_edit 路径可能放在 edits 每项里
        // （file/file_path/path 别名），外层缺失时从 edits[0] 推断，保证熔断签名
        // 能覆盖"路径写在 edit 项内"的调用形态。
        let outer_path = args
            .get("file_path")
            .or_else(|| args.get("path"))
            .or_else(|| args.get("file"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let edits_arr = args.get("edits").and_then(|v| v.as_array());
        let item_path = |i: usize| -> Option<String> {
            edits_arr?.get(i).and_then(|e| {
                e.get("file")
                    .or_else(|| e.get("file_path"))
                    .or_else(|| e.get("path"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
        };
        let file_path = outer_path.or_else(|| item_path(0))?;

        // 收集 old_string 锚点
        // v1.0.655：write_file 收编进 edit_file，全文覆盖形态（content 参数）
        // 不参与锚点熔断（无锚点），只有查找替换形态（old_str/edits）才收集。
        let mut old_strings: Vec<String> = Vec::new();
        match tool_name {
            "edit_file" => {
                // 全文覆盖形态：有 content 参数时跳过锚点收集（返回 None，不参与熔断）
                if args.get("content").is_some() {
                    return None;
                }
                let old = args
                    .get("old_string")
                    .or_else(|| args.get("old_str"))
                    .or_else(|| args.get("old"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                // v1.0.505：edit_file 新增 edits[] 批量形态（对标 Pi）。此时顶层没有
                // old_str，若仍只取顶层，锚点集合全空会被判成「无锚点」而 return None，
                // 批量调用整类绕过熔断——正是本熔断最该拦的「反复拿过期锚点重试」形态。
                if let Some(old) = old {
                    old_strings.push(old);
                } else if let Some(edits) = edits_arr {
                    old_strings.extend(edits.iter().map(edit_old_string));
                }
            }
            "multi_edit" | "multi_file_edit" => {
                if let Some(edits) = edits_arr {
                    old_strings.extend(edits.iter().map(edit_old_string));
                }
            }
            _ => return None,
        }
        if old_strings.is_empty() || old_strings.iter().all(|s| s.trim().is_empty()) {
            return None;
        }

        // 归一化文件路径
        let normalized = self.normalize_edit_path(&file_path);
        // multi_file_edit 外层无路径时，paths 收集全部 edit 项涉及的文件，
        // 供熔断记录展示与复核；签名仍以首个文件 + 全部锚点构造。
        let mut paths = vec![normalized.clone()];
        if tool_name == "multi_file_edit" {
            if let Some(edits) = edits_arr {
                for (i, _e) in edits.iter().enumerate().skip(1) {
                    if let Some(p) = item_path(i) {
                        let np = self.normalize_edit_path(&p);
                        if !paths.contains(&np) {
                            paths.push(np);
                        }
                    }
                }
            }
        }
        let signature = format!(
            "{}\u{0}{}\u{0}{}",
            tool_name,
            normalized,
            sanitize_join_failed_old_strings(&old_strings)
        );
        Some((signature, paths, old_strings))
    }

    /// 归一化编辑文件路径（统一正斜杠、去 `\\?\` 扩展前缀，最终用相对片段）
    ///
    /// 返回的是相对 project_root 的归一化片段，用于构造稳定语义签名与路径比较。
    pub(super) fn normalize_edit_path(&self, raw: &str) -> String {
        let mut p = raw.trim().to_string();
        for prefix in ["\\\\?\\", "//?/"] {
            if let Some(rest) = p.strip_prefix(prefix) {
                p = rest.to_string();
                break;
            }
        }
        p = p.replace('\\', "/");
        let p_trim = p.trim_start_matches('/');
        let pr = self.project_root.to_string_lossy();
        let pr_norm = pr
            .trim_start_matches("\\\\?\\")
            .trim_start_matches("//?/")
            .replace('\\', "/");
        let pr_norm = pr_norm.trim_end_matches('/');
        if let Some(stripped) = p_trim.strip_prefix(&format!("{}/", pr_norm)) {
            return stripped.to_string();
        }
        p_trim.to_string()
    }

    /// 解析写工具失败的错误分类（对齐 `repeatFailureErrorClass`）
    pub(super) fn edit_failure_class(tool_name: &str, err_msg: &str) -> String {
        if !matches!(tool_name, "edit_file" | "multi_edit" | "multi_file_edit") {
            return err_msg.to_string();
        }
        let first = err_msg.lines().next().unwrap_or(err_msg).to_string();
        let lower = first.to_lowercase();
        if lower.contains("old_string not found")
            || lower.contains("old_string 未找到")
            || lower.contains("找不到 old")
            || lower.contains("anchor not found")
            || lower.contains("没有找到")
        {
            "old_string_not_found".to_string()
        } else if lower.contains("old_string is not unique")
            || lower.contains("不唯一")
            || lower.contains("multiple matches")
            || lower.contains("not unique")
        {
            "old_string_not_unique".to_string()
        } else {
            first
        }
    }

    /// 判断是否需要在阻塞前复核文件状态（对齐 `repeatFailurePreviewRechecksState`）
    pub(super) fn edit_failure_needs_recheck(tool_name: &str, err_class: &str) -> bool {
        matches!(tool_name, "edit_file" | "multi_edit" | "multi_file_edit")
            && (err_class == "old_string_not_found" || err_class == "old_string_not_unique")
    }

    /// 记录一次写工具失败（对齐 `recordRepeatFailure`）。错误分类变化视为新的失败序列。
    pub(super) fn record_write_failure(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
        err_msg: &str,
    ) {
        if !self.is_anchor_edit_tool(tool_name) {
            return;
        }
        let Some((sig, paths, _)) = self.anchor_edit_signature(tool_name, args) else {
            return;
        };
        let err_class = Self::edit_failure_class(tool_name, err_msg);
        let state_recheck = Self::edit_failure_needs_recheck(tool_name, &err_class);
        let entry = self
            .write_failure_records
            .entry(sig)
            .or_insert(WriteFailureRecord {
                count: 0,
                err_class: String::new(),
                paths,
                state_recheck,
            });
        // 失败分类变化 → 重置序列（不同失败原因另行计数）
        if entry.err_class != err_class {
            entry.err_class = err_class;
            entry.count = 0;
            entry.state_recheck = state_recheck;
        }
        entry.count = entry.count.saturating_add(1);
        if entry.count >= WRITE_FAILURE_FUSE_THRESHOLD
            && entry.count == WRITE_FAILURE_FUSE_THRESHOLD
        {
            tracing::warn!(
                "语义级熔断: 写工具 '{}' 同一条 old_string 锚点连续失败 {} 次（分类: {}），\
                 后续调用将被拦截直至锚点可用",
                tool_name,
                entry.count,
                entry.err_class
            );
        }
    }

    /// 同文件写成功后清除该文件的写失败记录（对齐 `clearRepeatFailuresAfterMutation`）
    ///
    /// 对 state_recheck 类（old_string_not_found/not_unique）保留历史，直到复核确认
    /// 锚点已可用——不同编辑不会让旧锚点自动重新匹配；对普通类失败，同路径写成功
    /// 即认为失败条件已解除，直接清除。无法推断受影响路径时保守不清除。
    pub(super) fn clear_write_failures_after_mutation(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) {
        if self.write_failure_records.is_empty() {
            return;
        }
        let mutated_paths: Vec<String> =
            Self::extract_affected_files(tool_name, args, &self.project_root);
        if mutated_paths.is_empty() {
            return; // 无法归因受影响路径，保守保留记录
        }
        let keep_state = mutated_paths; // 见下方 retain 语义
        self.write_failure_records.retain(|_, rec| {
            if rec.state_recheck {
                return true; // 交由阻塞前复核决定
            }
            !keep_state.iter().any(|m| {
                rec.paths
                    .iter()
                    .any(|p| p == m || m.contains(p) || p.contains(m))
            })
        });
    }

    /// 改动账本的键与展示目标。
    ///
    /// 键用归一化路径，让「同一文件先失败后成功」对得上——模型两次调用可能一次
    /// 写绝对路径、一次写相对路径。参数里推不出路径时（实测形态是模型发出空参数
    /// `{}`）退化为工具名键：这类调用恰恰最该留痕，不能因为签名构造失败就漏记。
    fn mutation_ledger_key(&self, tool_name: &str, args: &serde_json::Value) -> (String, String) {
        let mut paths = Self::extract_affected_files(tool_name, args, &self.project_root);
        if paths.is_empty() {
            if let Some(p) = args.get("file").and_then(|v| v.as_str()) {
                paths.push(p.to_string());
            }
        }
        let Some(first) = paths.first() else {
            return (format!("{}\u{0}", tool_name), "<未指定目标>".to_string());
        };
        let key = self.normalize_edit_path(first);
        let target = paths
            .iter()
            .map(|p| self.normalize_edit_path(p))
            .collect::<Vec<_>>()
            .join(", ");
        (key, target)
    }

    /// 登记一次失败的文件改动（收尾时若仍未补回，Goal Gate 不放行"已完成"）。
    pub(super) fn record_pending_failed_mutation(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
        err_msg: &str,
    ) {
        if !MUTATING_TOOL_NAMES.contains(&tool_name) {
            return;
        }
        let (key, target) = self.mutation_ledger_key(tool_name, args);
        let error: String = err_msg
            .lines()
            .next()
            .unwrap_or(err_msg)
            .chars()
            .take(160)
            .collect();
        self.pending_failed_mutations.insert(
            key,
            PendingFailedMutation {
                tool_name: tool_name.to_string(),
                target,
                error,
            },
        );
    }

    /// 同目标写成功 → 该改动已落盘，撤销对应的失败登记。
    pub(super) fn clear_pending_failed_mutations(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) {
        if self.pending_failed_mutations.is_empty() || !MUTATING_TOOL_NAMES.contains(&tool_name) {
            return;
        }
        let (key, _) = self.mutation_ledger_key(tool_name, args);
        self.pending_failed_mutations.remove(&key);
        // 空参数失败登记在「未知目标」键下，无法按路径对上；同工具随后写成功即
        // 视为那次调用已被补回——重试必然带上了真实路径，否则不会成功。
        self.pending_failed_mutations
            .remove(&format!("{}\u{0}", tool_name));
    }

    /// 收尾拦截用的未补回改动清单；为空返回 None。
    pub(super) fn unresolved_mutation_reason(&self) -> Option<String> {
        if self.pending_failed_mutations.is_empty() {
            return None;
        }
        let mut items: Vec<String> = self
            .pending_failed_mutations
            .values()
            .map(|r| format!("- {} 目标 {}：{}", r.tool_name, r.target, r.error))
            .collect();
        items.sort();
        Some(format!(
            "本轮有 {} 处文件改动失败后从未成功补回：\n{}",
            items.len(),
            items.join("\n")
        ))
    }

    /// 阻塞前状态复核（对齐 `repeatedFailureBlock` + `Preview` 复核）：读当前文件，
    /// 若 old_string 锚点当前可精确匹配（找到了且该处可命中），放行并清空记录。
    pub(super) async fn recheck_anchor_after_fuse(
        &self,
        _tool_name: &str,
        args: &serde_json::Value,
        old_strings: &[String],
    ) -> bool {
        // 通过 read_file 复核：读文件确认锚点当前可匹配
        let file_path = args
            .get("file_path")
            .or_else(|| args.get("path"))
            .or_else(|| args.get("file"))
            .and_then(|v| v.as_str());
        let Some(file_path) = file_path else {
            return false;
        };
        let mut read_args = serde_json::Map::new();
        read_args.insert(
            "file_path".into(),
            serde_json::Value::String(file_path.to_string()),
        );
        let read_res = self
            .executor
            .execute("read_file", &serde_json::Value::Object(read_args))
            .await;
        let Ok(read_res) = read_res else {
            return false;
        };
        let content = read_res.content.unwrap_or_default();
        old_strings
            .iter()
            .filter(|o| !o.trim().is_empty())
            .all(|o| content.contains(&**o))
    }

    /// 执行写工具前的熔断检查：达到阈值后生成阻塞消息
    ///
    /// 返回 `Some(block_msg)` 表示应阻塞该调用；`None` 表示放行。
    pub(super) async fn check_write_failure_fuse(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<String> {
        if !self.is_anchor_edit_tool(tool_name) || self.write_failure_records.is_empty() {
            return None;
        }
        let (sig, _, old_strings) = self.anchor_edit_signature(tool_name, args)?;
        let record = self.write_failure_records.get(&sig)?;
        if record.count < WRITE_FAILURE_FUSE_THRESHOLD {
            return None;
        }
        // 状态类失败：阻塞前复核当前文件，锚点已可用则放行并清空记录
        if record.state_recheck
            && self
                .recheck_anchor_after_fuse(tool_name, args, &old_strings)
                .await
        {
            self.write_failure_records.remove(&sig);
            tracing::info!(
                "语义级熔断复核放行: '{}' 锚点已可重新匹配，清除熔断记录",
                tool_name
            );
            return None;
        }
        let directive = if record.state_recheck {
            "重新读取文件，按最新内容构造新的 old_string；\
             用 multi_edit 处理相关改动，或更换定位锚点"
        } else {
            "更换 old_string 锚点 / 改用多文件编辑 / 直接重写整段，不要用相同参数重试"
        };
        Some(format!(
            "[loop guard] 写工具 '{}' 的这条 old_string 锚点已连续失败 {} 次（分类: {}）。\
             锚点已过期或不再唯一，重试同一 anchor 不会成功。请{directive}，\
             或把阻塞原因写进最终答复。",
            tool_name, record.count, record.err_class
        ))
    }

    /// 计算写工具「重复成功」签名（对齐 Reasonix `repeatSuccessSignature`）
    ///
    /// - 只读工具返回 None（不参与成功循环防护）
    /// - 同参写工具（write_file/edit_file/multi_edit/multi_file_edit/move_file）：
    ///   签名 = `"{tool}\u{0}{canonical_args}"`，两次相同参数的调用视为重复成功
    /// - 写入型 shell 命令（run_command/shell/bash 中带文件写重定向/写入子命令）：
    ///   签名 = `"shell\u{0}{normalized_command}"`，覆盖「反复执行相同写入命令」的空转
    pub(super) fn success_repeat_signature(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<String> {
        if self.is_readonly_tool(tool_name) {
            return None;
        }
        match tool_name {
            // v1.0.655：write_file 收编进 edit_file，匹配列表只保留 edit_file。
            "edit_file" | "multi_edit" | "multi_file_edit" | "move_file" => {
                let canonical = serde_json::to_string(args).unwrap_or_default();
                Some(format!("{}\u{0}{}", tool_name, canonical))
            }
            "run_command" | "run_command_shell" | "shell" | "bash" | "cmd" => {
                let cmd = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                if is_shell_file_write_command(&cmd) {
                    Some(format!("shell\u{0}{}", normalize_shell_command(&cmd)))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// 执行前检查「重复成功」熔断：同参写工具成功达到阈值后生成阻塞消息
    ///
    /// 返回 `Some(block_msg)` 表示应阻塞该调用；`None` 表示放行。
    pub(super) fn check_write_success_fuse(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<String> {
        let sig = self.success_repeat_signature(tool_name, args)?;
        let count = *self.write_success_records.get(&sig)?;
        if count < WRITE_SUCCESS_FUSE_THRESHOLD {
            return None;
        }
        Some(format!(
            "[loop guard] 写工具 '{}' 已用相同参数成功 {} 次（{}）。\
             同参重复写入不会产生新结果，只会空转耗 token 或反复写文件。\
             请改策略：用 edit_file/multi_edit 精改、用 read/run 验证结果，\
             确需重跑请换用不同参数；或把阻塞原因写进最终答复。",
            tool_name, count, sig
        ))
    }

    /// 记录一次写工具「重复成功」计数（仅对成功且非只读、且属于受防护写工具/写型 shell）
    pub(super) fn record_write_success(&mut self, tool_name: &str, args: &serde_json::Value) {
        let Some(sig) = self.success_repeat_signature(tool_name, args) else {
            return;
        };
        let entry = self.write_success_records.entry(sig).or_insert(0);
        *entry = entry.saturating_add(1);
        if *entry == WRITE_SUCCESS_FUSE_THRESHOLD {
            tracing::warn!(
                "语义级成功熔断: 写工具 '{}' 同参成功 {} 次，下一次同参调用将被拦截",
                tool_name,
                *entry
            );
        }
    }

    /// G9: 记录文件活动到 file_activity 全局追踪器
    ///
    /// 在工具执行后，根据工具名和参数
    /// 推断文件操作类型（Read/Write/Edit/Delete/Rename/Move），记录到
    /// 进程级注册表，用于：
    /// - 会话级文件访问历史（哪些文件被读/写/创建/删除）
    /// - 文件热度统计（最常访问的文件）
    /// - 上下文提示（最近修改的文件优先纳入上下文）
    ///
    /// 仅记录文件相关工具，非文件工具（如 run_command/web_fetch）跳过。
    pub(super) fn record_file_activity(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        success: bool,
        result_content: &str,
    ) {
        use crate::file_activity::{self, FileActivityKind};

        // 映射工具名到文件操作类型
        // R9-IMPROVE-008 (AGENT-007): 补齐 is_tool_idempotent 中列为只读的工具
        // （view/view_file/find/file_tree/resolve_uri/view_uri），此前这些工具的
        // 读取活动未被记录到 file_activity，导致 /files 命令和审计数据不完整。
        // v1.0.655：write_file 收编进 edit_file，按参数形态区分 Write/Edit——
        // 有 content 参数视为 Write（全文覆盖/新建），有 old_str/edits 视为 Edit。
        let kind = match tool_name {
            "read_file" | "grep" | "glob" | "ls" | "list_files" | "search_files"
            | "search_content" | "view" | "view_file" | "find" | "file_tree" | "resolve_uri"
            | "view_uri" => FileActivityKind::Read,
            "edit_file" | "create_file" | "write_file" | "multi_edit" | "hash_edit"
            | "hashline_edit" | "apply_patch" | "patch" | "insert_at_line" | "replace_lines"
            | "syntax_aware_edit" => {
                // 参数形态分流：有 content → Write（全文覆盖/新建），否则 → Edit（查找替换）
                if tool_name == "edit_file" && args.get("content").is_some() {
                    FileActivityKind::Write
                } else {
                    FileActivityKind::Edit
                }
            }
            "delete_file" | "remove_file" => FileActivityKind::Delete,
            "rename_file" => FileActivityKind::Rename,
            "move_file" => FileActivityKind::Move,
            // 非文件工具：跳过
            _ => return,
        };

        // 提取文件路径（复用 extract_affected_files 的逻辑，但这里需要原始路径）
        let paths: Vec<String> = match tool_name {
            // 单文件操作：file_path 或 path 参数
            // v1.0.655：write_file 收编进 edit_file，保留 write_file 匹配历史会话事件。
            "edit_file" | "create_file" | "write_file" | "delete_file" | "remove_file"
            | "read_file" => args
                .get("file_path")
                .or_else(|| args.get("path"))
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            // 移动/复制/重命名：source + destination
            "rename_file" | "move_file" | "copy_file" => {
                let mut files = Vec::new();
                if let Some(src) = args
                    .get("source")
                    .or_else(|| args.get("from"))
                    .and_then(|v| v.as_str())
                {
                    files.push(src.to_string());
                }
                if let Some(dst) = args
                    .get("destination")
                    .or_else(|| args.get("to"))
                    .and_then(|v| v.as_str())
                {
                    files.push(dst.to_string());
                }
                files
            }
            // hash_edit / hashline_edit：edits[].file_path
            "hash_edit" | "hashline_edit" => args
                .get("edits")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path")
                                .and_then(|v| v.as_str())
                                .map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            // apply_patch / patch：operations[].file_path
            "apply_patch" | "patch" => args
                .get("operations")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path")
                                .and_then(|v| v.as_str())
                                .map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            // 行级编辑：file 参数（执行器 get_path_arg 优先 path，别名与 file_path 同样读）
            "insert_at_line" | "replace_lines" | "multi_edit" | "syntax_aware_edit" => args
                .get("file")
                .or_else(|| args.get("file_path"))
                .or_else(|| args.get("path"))
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            // grep/glob/search 等无具体文件路径，跳过
            _ => return,
        };

        if paths.is_empty() {
            return;
        }

        // 估算字节数（从结果内容长度，仅对读操作有意义）
        let bytes = if kind == FileActivityKind::Read {
            result_content.len() as u64
        } else {
            // 写操作：从 args.content 或 args.new_content 估算
            args.get("content")
                .or_else(|| args.get("new_content"))
                .and_then(|v| v.as_str())
                .map(|s| s.len() as u64)
                .unwrap_or(0)
        };

        let session_id = self.session_id.as_deref().unwrap_or("__default__");

        for path in paths {
            let normalized = file_activity::normalize_path(&path);
            if success {
                file_activity::touch_with_bytes(session_id, &normalized, kind, tool_name, bytes);
                // R10-DEEP-015: 发布 FileTouched 事件到 EventBus
                // （此前 publish_file_touched 从未被调用，事件孤岛）
                let op = match kind {
                    file_activity::FileActivityKind::Read => crate::event_bus::FileOp::Read,
                    file_activity::FileActivityKind::Write => crate::event_bus::FileOp::Write,
                    file_activity::FileActivityKind::Edit => crate::event_bus::FileOp::Edit,
                    file_activity::FileActivityKind::Delete => crate::event_bus::FileOp::Delete,
                    // Rename/Move 在 FileOp 枚举中没有对应值，统一映射为 Write
                    file_activity::FileActivityKind::Rename
                    | file_activity::FileActivityKind::Move => crate::event_bus::FileOp::Write,
                };
                crate::event_bus::publish_file_touched(session_id, &normalized, op);
            } else {
                let err = result_content.lines().next().unwrap_or("unknown error");
                file_activity::touch_failed(session_id, &normalized, kind, tool_name, err);
            }
        }
    }

    /// 根据用户消息关键词推断 conventional commit 前缀（R9-IMPROVE-007 / AGENT-011）
    ///
    /// 此前 auto_commit 硬编码 "feat:" 前缀，污染 git 历史。改为根据用户消息
    /// 内容推断提交类型，默认用中性的 "chore:" 而非 "feat:"。
    ///
    /// 推断规则（中英文关键词匹配，按优先级）：
    /// - fix: 修复/解决/bug/fix/repair/resolve
    /// - docs: 文档/doc/readme/文档
    /// - refactor: 重构/refactor/restructure
    /// - test: 测试/test/测试
    /// - style: 格式化/format/style/lint
    /// - perf: 性能/perf/optimize/优化
    /// - chore: （默认，无法匹配其他类型时）
    /// - feat: 新增/添加/实现/add/implement/create/new
    pub(super) fn infer_conventional_commit_prefix(&self, subject: &str) -> &'static str {
        let lower = subject.to_lowercase();
        // 注意优先级：fix 优先于 feat（"修复并新增" 应为 fix）
        if lower.contains("修复")
            || lower.contains("解决")
            || lower.contains("bug")
            || lower.contains("fix")
            || lower.contains("repair")
            || lower.contains("resolve")
        {
            "fix"
        } else if lower.contains("文档")
            || lower.contains("doc")
            || lower.contains("readme")
            || lower.contains("changelog")
        {
            "docs"
        } else if lower.contains("重构")
            || lower.contains("refactor")
            || lower.contains("restructure")
        {
            "refactor"
        } else if lower.contains("测试") || lower.contains("test") {
            "test"
        } else if lower.contains("格式化")
            || lower.contains("format")
            || lower.contains("style")
            || lower.contains("lint")
        {
            "style"
        } else if lower.contains("性能")
            || lower.contains("perf")
            || lower.contains("optimize")
            || lower.contains("优化")
        {
            "perf"
        } else if lower.contains("新增")
            || lower.contains("添加")
            || lower.contains("实现")
            || lower.contains("add")
            || lower.contains("implement")
            || lower.contains("create")
            || lower.contains("new")
            || lower.contains("feature")
        {
            "feat"
        } else {
            // 默认用中性的 chore，不虚假声称是新功能
            "chore"
        }
    }

    /// 按字节上限截断文本，且保证切点落在字符边界上。
    ///
    /// 直接 `&text[..n]` 在中文/emoji 等多字节字符跨过 n 时会 panic
    /// （`byte index n is not a char boundary`）。通知内容来自模型输出与
    /// 工具错误，几乎必然含中文，因此必须按 `is_char_boundary` 回退。
    fn truncate_for_notification(text: &str, max_bytes: usize) -> String {
        if text.len() <= max_bytes {
            return text.to_string();
        }
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &text[..end])
    }

    /// 发送任务完成邮件通知
    ///
    /// 若已配置 EmailNotifier，则异步发送通知；失败时静默忽略。
    pub(super) async fn notify_task_completed(&self, result: &str, elapsed_ms: u64) {
        use crate::notify_email::try_global_email_notifier;
        let notifier = try_global_email_notifier();
        if let Some(notifier) = notifier {
            let mut locked = notifier.lock().await;
            let secs = elapsed_ms as f64 / 1000.0;
            let summary = Self::truncate_for_notification(result, 500);
            let body = format!(
                "任务已成功完成。\n\n耗时: {:.1} 秒，迭代: {} 次\n\n结果摘要:\n{}",
                secs, self.state.iteration, summary
            );
            if let Err(e) = locked.notify_task_completed("任务完成", &body).await {
                warn!("发送邮件通知失败: {}", e);
            }
        }
    }

    /// 发送任务失败邮件通知
    pub(super) async fn notify_task_failed(&self, error: &str, elapsed_ms: u64) {
        use crate::notify_email::try_global_email_notifier;
        let notifier = try_global_email_notifier();
        if let Some(notifier) = notifier {
            let mut locked = notifier.lock().await;
            let secs = elapsed_ms as f64 / 1000.0;
            let err_summary = Self::truncate_for_notification(error, 500);
            let body = format!(
                "任务执行失败。\n\n耗时: {:.1} 秒，迭代: {} 次\n\n错误信息:\n{}",
                secs, self.state.iteration, err_summary
            );
            if let Err(e) = locked.notify_task_failed("任务失败", &body).await {
                warn!("发送邮件通知失败: {}", e);
            }
        }
    }

    /// 自动提交 Git 变更（自动提交机制）
    ///
    /// 在 Agent 完成一轮对话后自动执行：
    /// 1. `git add -A` 暂存所有变更
    /// 2. 检查是否有暂存变更（`git diff --cached --quiet`）
    /// 3. 如有变更，生成提交信息并提交
    ///
    /// 提交信息从用户原始消息生成，截断到 72 字符。
    pub(super) async fn auto_commit(&self) -> CoreResult<()> {
        use tokio::process::Command;

        let working_dir = &self.project_root;

        // Windows 下隐藏控制台窗口的辅助闭包
        #[cfg(target_os = "windows")]
        fn setup_no_window(cmd: &mut Command) {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(not(target_os = "windows"))]
        fn setup_no_window(_cmd: &mut Command) {}

        // 步骤 1：git add -A
        let mut add_cmd = Command::new("git");
        add_cmd
            .args(["add", "-A"])
            .current_dir(working_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        setup_no_window(&mut add_cmd);
        let add_result = add_cmd
            .output()
            .await
            .map_err(|e| CoreError::Internal(format!("git add 失败: {}", e)))?;

        if !add_result.status.success() {
            let stderr = String::from_utf8_lossy(&add_result.stderr);
            return Err(CoreError::Internal(format!(
                "git add 失败: {}",
                stderr.trim()
            )));
        }

        // 步骤 2：检查是否有暂存变更
        let mut diff_cmd = Command::new("git");
        diff_cmd
            .args(["diff", "--cached", "--quiet"])
            .current_dir(working_dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        setup_no_window(&mut diff_cmd);
        let diff_result = diff_cmd
            .output()
            .await
            .map_err(|e| CoreError::Internal(format!("git diff 失败: {}", e)))?;

        // git diff --cached --quiet 退出码 0 = 无变更，1 = 有变更
        if diff_result.status.code() == Some(0) {
            debug!("自动提交：无暂存变更，跳过提交");
            return Ok(());
        }

        // 步骤 3：生成提交信息并提交
        let user_msg = self
            .last_user_input
            .as_deref()
            .unwrap_or("auto-commit")
            .trim();
        // 截断到 72 字符（Git 推荐的提交标题长度）
        let subject: String = user_msg.chars().take(72).collect();
        // R9-IMPROVE-007 (AGENT-011): 此前所有自动提交都硬编码 "feat:" 前缀，
        // 污染 git 历史，破坏 conventional commits 工作流。
        // 改为根据用户消息关键词推断提交类型，默认用中性的 "chore:" 而非 "feat:"。
        let commit_message = if subject.is_empty() {
            "chore: auto-commit".to_string()
        } else {
            let prefix = self.infer_conventional_commit_prefix(&subject);
            format!("{}: {}", prefix, subject)
        };

        let mut commit_cmd = Command::new("git");
        commit_cmd
            .args(["commit", "-m", &commit_message])
            .current_dir(working_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        setup_no_window(&mut commit_cmd);
        let commit_result = commit_cmd
            .output()
            .await
            .map_err(|e| CoreError::Internal(format!("git commit 失败: {}", e)))?;

        if !commit_result.status.success() {
            let stderr = String::from_utf8_lossy(&commit_result.stderr);
            return Err(CoreError::Internal(format!(
                "git commit 失败: {}",
                stderr.trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&commit_result.stdout);
        info!("自动提交成功: {}", stdout.trim());
        Ok(())
    }

    /// 运行编辑后钩子（auto-lint / auto-test）
    ///
    /// 自动 lint 和自动测试修复机制：
    /// 1. 如果启用 auto_lint_after_edit，运行 linter 检查代码质量
    /// 2. 如果启用 auto_test_after_edit，运行测试检查功能回归
    /// 3. 始终运行密钥扫描，防止密钥泄露
    /// 4. 将失败结果追加到工具输出，指导 Agent 进行自动修复
    pub(super) async fn run_post_edit_hooks(
        &self,
        original_content: &str,
        _args: &serde_json::Value,
    ) -> String {
        use crate::post_edit::{format_code, format_feedback, run_lint, run_tests_for_file};

        let mut results = Vec::new();
        let working_dir = self.project_root.clone();

        // 获取被编辑的文件路径
        let edited_file = _args
            .get("file_path")
            .or_else(|| _args.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        // 密钥扫描（始终运行，安全优先策略）
        if !edited_file.is_empty() {
            let file_path = working_dir.join(edited_file);
            let secrets = crate::secrets_scan::scan_file(&file_path).await;
            if !secrets.is_empty() {
                if let Some(warning) = crate::secrets_scan::format_findings(&secrets) {
                    warn!("检测到 {} 个潜在密钥泄露 in {}", secrets.len(), edited_file);
                    // 将密钥警告直接追加到原始内容前面，确保 Agent 注意到
                    return format!("{}\n\n---\n{}", warning, original_content);
                }
            }
        }

        // 自动修复循环（format→lint→re-lint，最多 2 轮）
        // 自动修复：先格式化减少格式类 lint 错误，再检查
        if self.config.auto_fix_after_edit {
            debug!("编辑后自动运行修复循环: {}", edited_file);
            for round in 1..=2u8 {
                debug!("修复循环第 {} 轮: 运行格式化", round);
                let format_result = format_code(&working_dir, edited_file).await;
                if !format_result.passed && !format_result.skipped {
                    warn!("第 {} 轮格式化失败: {}", round, format_result.output.trim());
                }

                debug!("修复循环第 {} 轮: 运行 lint 检查", round);
                let lint_result = run_lint(&working_dir, edited_file).await;
                // skipped 表示 linter 不可用或超时：重跑一轮不会有不同结果，
                // 只会把超时时间翻倍（300s → 600s），必须与 passed 一并结束循环。
                if lint_result.passed || lint_result.skipped {
                    debug!("第 {} 轮 lint 无需继续修复，修复循环完成", round);
                    results.push(lint_result);
                    break;
                }
                warn!(
                    "第 {} 轮 lint 失败: {} 个错误",
                    round, lint_result.error_count
                );
                if round == 2 {
                    // 最后一轮仍失败，push 结果供反馈
                    results.push(lint_result);
                }
            }
        } else if self.config.auto_lint_after_edit {
            // 原有逻辑：仅 lint 不修复（向后兼容）
            debug!("编辑后自动运行 lint 检查: {}", edited_file);
            let lint_result = run_lint(&working_dir, edited_file).await;
            if !lint_result.passed {
                warn!("lint 检查失败: {} 个错误", lint_result.error_count);
            }
            results.push(lint_result);
        }

        // 语法级校验（v1.0.454 接线）：每次写入后用该语言自带的解析器做一次纯语法检查。
        //
        // 【为什么必须有这一步】此前 `code_validation.rs`（1336 行，含 Rust/Python/JS/Go/Java
        // 的编译与测试验证）虽然实现完整、单测齐全，但**在生产路径上零调用点**——
        // 验证闭环实际不存在。而已有的 `auto_lint_after_edit` / `auto_test_after_edit`
        // 两个开关默认关闭，且即便打开也只跑 lint / test，不做最基础的语法检查。
        // 结果是「括号没闭合」这类错误要等到下一轮模型调用、甚至最终总结时才暴露。
        //
        // 【为什么用 syntax_validate 而不是 quick_validate】`quick_validate` 的默认配置
        // `compile_check=true` + `run_tests=true`，对 Rust 等价于每次编辑都 cargo build +
        // cargo test（默认 120s 超时），无法放进编辑的关键路径。`syntax_validate` 只做
        // 解析，单文件开销在毫秒级，不改变交互节奏。
        //
        // 【失败反馈】语法错误会追加到工具输出末尾（与 lint/test 反馈同一通道），
        // 模型在下一轮即可看到并修正，形成「写 → 验 → 修」的最小闭环。
        if !edited_file.is_empty() {
            let file_path = working_dir.join(edited_file);
            match crate::code_validation::syntax_validate(&file_path) {
                Ok(result) if !result.passed => {
                    warn!(
                        "语法检查失败: {} ({} 个错误)",
                        edited_file,
                        result.compile_errors.len()
                    );
                    let details: Vec<String> = result
                        .compile_errors
                        .iter()
                        .take(5)
                        .map(|e| format!("- {}", e.message))
                        .collect();
                    let syntax_feedback = format!(
                        "⚠️ 语法检查失败（{}）：\n{}\n\n请修复上述语法错误后重新写入。",
                        edited_file,
                        details.join("\n")
                    );
                    return format!("{}\n\n---\n{}", original_content, syntax_feedback);
                }
                Ok(_) => {
                    debug!("语法检查通过: {}", edited_file);
                }
                Err(e) => {
                    // 校验器本身不可用（环境缺工具等），绝不能因此阻断正常编辑
                    debug!("语法检查跳过 {}: {}", edited_file, e);
                }
            }
        }

        // 自动 test（仅在 lint 通过/跳过或未启用 lint 时运行，避免浪费时间去测一份 lint 已失败的代码）
        //
        // skipped 必须视为可通过：linter 未安装/超时并不代表代码有错，
        // 若把它当成 lint 失败，auto_test 在未装 ruff 的 Python 项目等场景下
        // 永远不会运行——开关打开了却无效。
        if self.config.auto_test_after_edit {
            let lint_passed = results
                .iter()
                .all(|r| r.check_type != "lint" || r.passed || r.skipped);
            if lint_passed {
                // 按**被编辑文件**所属子项目执行最小范围检查（详见
                // `run_tests_for_file` 的说明）：旧实现走整仓 `run_tests`，
                // 在 Rust workspace 根编辑 `gui/**/*.tsx` 会跑全量 `cargo test`
                // 并把无关文件的编译错误挂到本次编辑结果上——2026-11-27 会话
                // 27 次慢编辑累计 4754 秒、26 次 tsx 编辑带 Rust 错误的主因。
                debug!("编辑后自动运行测试（按被编辑文件判定子项目）: {edited_file}");
                let test_result = run_tests_for_file(&working_dir, edited_file).await;
                // skipped 是"未执行"而非"失败"：不应按失败计错误数，也不该
                // 让模型以为需要修复（`format_feedback` 会把 skipped 归入中性附注）。
                if !test_result.passed && !test_result.skipped {
                    warn!("测试失败: {} 个错误", test_result.error_count);
                }
                results.push(test_result);
            }
        }

        // 格式化反馈消息
        if let Some(feedback) = format_feedback(&results) {
            format!("{}\n\n---\n{}", original_content, feedback)
        } else {
            original_content.to_string()
        }
    }

    /// 未注册工具的统一错误：工具不存在 + 定向纠错建议。
    ///
    /// 避免旧别名/拼错名落入 MCP 兜底时得到「所有 MCP 服务器均不可用：.」这种
    /// 误导性内部错误（实测 `write_file` 在晚归一路径中即如此）。
    fn unknown_tool_error(&self, tool_name: &str) -> sinocode_tools::error::ToolError {
        let mut candidates = self.executor.registry().names();
        candidates.extend(self.executor.registry().mcp_catalog_tool_names());
        let suggestion = sinocode_tools::format_tool_suggestion(tool_name, &candidates);
        sinocode_tools::error::ToolError::ToolNotFound(format!(
            "工具 '{}' 不存在于内置工具或 MCP 服务器中。{}",
            tool_name, suggestion
        ))
    }

    /// 执行 MCP 工具调用
    ///
    /// 当工具名不在内置 registry 中时，尝试通过 MCP 客户端执行。
    /// 支持两种格式：
    /// - `mcp__{server_name}__{tool_name}` 格式（推荐，精确匹配服务器）
    /// - 原始工具名格式（遍历所有客户端尝试调用）
    pub(super) async fn execute_mcp_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<sinocode_tools::types::ToolExecutionResult, sinocode_tools::error::ToolError> {
        if let Some(ref mcp_clients) = self.mcp_clients {
            // 短暂持锁：clone 所有 client 的 Arc 副本后立即释放全局锁
            let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
                let clients = mcp_clients.lock().await;
                clients.iter().cloned().collect()
            };
            // 全局锁已释放，逐个 lock 调用 call_tool（不阻塞其他 MCP 操作）

            // ── 快速预检查：在调用前检查 MCP 服务器可用性 ──
            // 避免"先调用失败再想办法解决"的问题
            let mut healthy_clients: Vec<sinocode_tools::mcp::SharedMcpClient> = Vec::new();
            let mut unhealthy_servers: Vec<String> = Vec::new();

            for client_arc in &client_arcs {
                let is_healthy = {
                    let mut guard = client_arc.lock().await;
                    guard.is_healthy() && guard.is_alive()
                };
                if is_healthy {
                    healthy_clients.push(client_arc.clone());
                } else {
                    let server_name = {
                        let guard = client_arc.lock().await;
                        guard.server_name().to_string()
                    };
                    unhealthy_servers.push(server_name);
                }
            }

            // 如果所有 MCP 服务器都不健康，立即返回错误
            if healthy_clients.is_empty() {
                // 非 mcp__ 前缀的调用本不该走到 MCP 兜底（多为旧别名漏归一或
                // 拼错名）：报「工具不存在 + 建议」而不是误导性的 MCP 故障。
                if !tool_name.starts_with("mcp__") {
                    return Err(self.unknown_tool_error(tool_name));
                }
                return Err(sinocode_tools::error::ToolError::Internal(format!(
                    "所有 MCP 服务器均不可用: {}. 请检查 MCP 配置并重启相关服务。",
                    unhealthy_servers.join(", ")
                )));
            }

            // 解析 mcp__ 前缀格式
            let (target_server, actual_tool_name) = if tool_name.starts_with("mcp__") {
                let parts: Vec<&str> = tool_name.splitn(3, "__").collect();
                if parts.len() == 3 {
                    (Some(parts[1]), parts[2])
                } else {
                    (None, tool_name)
                }
            } else {
                (None, tool_name)
            };

            // 优先在健康客户端中查找
            let mut last_error = None;
            for client_arc in &healthy_clients {
                // 如果指定了目标服务器，只匹配该服务器
                if let Some(server) = target_server {
                    let name_match = {
                        let guard = client_arc.lock().await;
                        // 使用 sanitized 名称比较，确保 MCP 服务器名含特殊字符（如点号）
                        // 时也能正确匹配 sanitized 后的工具名前缀
                        sinocode_tools::types::sanitize_tool_name(guard.server_name()) == server
                    };
                    if !name_match {
                        continue;
                    }
                }
                // 修复：使用 timeout 包装 call_tool 调用，避免 MCP 服务器无响应时
                // 永久持有客户端锁导致同一服务器的所有其他操作被阻塞。
                // 60 秒超时与 executor/ 中的 execute_mcp_tool 保持一致。
                let mut client = client_arc.lock().await;
                let call_result = tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    client.call_tool(actual_tool_name, args.clone()),
                )
                .await;
                // 锁在此处释放（client 离开作用域）
                match call_result {
                    Ok(Ok(result)) => return Ok(result),
                    Ok(Err(e)) => {
                        // 当前客户端不包含该工具或调用失败，继续尝试下一个
                        debug!("MCP 客户端调用工具 '{}' 失败: {}", tool_name, e);
                        last_error = Some(e);
                        continue;
                    }
                    Err(_) => {
                        // Bug M2 修复：超时后标记不健康并调度异步重启，
                        // 避免后续调用持续失败。stop 加 5 秒超时避免无限阻塞。
                        warn!(
                            "MCP 客户端调用工具 '{}' 超时（60秒），标记不健康并调度重启",
                            tool_name
                        );
                        client.mark_unhealthy();
                        let _ =
                            tokio::time::timeout(std::time::Duration::from_secs(5), client.stop())
                                .await;
                        // 释放锁后异步重启，避免阻塞当前循环
                        drop(client);
                        let client_arc_clone = client_arc.clone();
                        let tool_name_clone = tool_name.to_string();
                        tokio::spawn(async move {
                            // CONC-BUG-010 修复：health_check 内部有指数退避重试（最多 3 次，
                            // 每次 1s/2s 延迟），最坏情况持锁 ~6 秒。期间所有其他线程对同一
                            // MCP 客户端的调用都会阻塞等待锁。这里加 10 秒总超时，
                            // 超时则放弃重启并标记永久不健康，避免锁被长期占用。
                            let health_ok =
                                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                                    let mut guard = client_arc_clone.lock().await;
                                    guard.health_check().await
                                })
                                .await;
                            match health_ok {
                                Ok(true) => tracing::info!(
                                    "MCP 服务器（调用工具 '{}' 时超时）自动重启成功",
                                    tool_name_clone
                                ),
                                Ok(false) => tracing::error!(
                                    "MCP 服务器（调用工具 '{}' 时超时）自动重启失败，需手动 reload",
                                    tool_name_clone
                                ),
                                Err(_) => tracing::error!(
                                    "MCP 服务器（调用工具 '{}' 时超时）自动重启超时（>10s），放弃重启",
                                    tool_name_clone
                                ),
                            }
                        });
                        continue;
                    }
                }
            }

            // 健康客户端未找到工具，返回更详细的错误信息
            return match last_error {
                Some(e) => Err(sinocode_tools::error::ToolError::ExecutionFailed {
                    tool: tool_name.to_string(),
                    message: format!("MCP 服务器健康但调用失败: {}", e),
                }),
                None => {
                    if tool_name.starts_with("mcp__") {
                        Err(sinocode_tools::error::ToolError::ToolNotFound(format!(
                            "工具 '{}' 不存在于任何 MCP 服务器中（已检查 {} 个健康服务器）",
                            tool_name,
                            healthy_clients.len()
                        )))
                    } else {
                        Err(self.unknown_tool_error(tool_name))
                    }
                }
            };
        }

        Err(self.unknown_tool_error(tool_name))
    }
}

#[cfg(test)]
mod notification_truncate_tests {
    use super::*;

    #[test]
    fn test_truncate_for_notification_multibyte_boundary() {
        // 400 个汉字 = 1200 字节，500 不在字符边界上；旧实现直接切片会 panic
        let text = "中".repeat(400);
        let truncated = AgentLoop::truncate_for_notification(&text, 500);
        assert!(truncated.ends_with("..."));
        let body = truncated.trim_end_matches("...");
        assert_eq!(body.len(), 498);
        assert!(body.chars().all(|c| c == '中'));
    }

    #[test]
    fn test_truncate_for_notification_short_and_ascii() {
        assert_eq!(AgentLoop::truncate_for_notification("short", 500), "short");
        assert_eq!(AgentLoop::truncate_for_notification("abcdef", 3), "abc...");
    }
}
