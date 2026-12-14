// =============================================================================
// SinoCode Core - Subagent 黑板工具执行与权限校验
// =============================================================================

use super::*;

impl SubagentManager {
    /// 执行黑板工具（blackboard_read / blackboard_write）
    ///
    /// 黑板工具不经过 ToolExecutor，直接操作共享黑板。
    pub(super) async fn execute_blackboard_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> String {
        match tool_name {
            "blackboard_read" => {
                let key = args.get("key").and_then(|v| v.as_str());
                if let Some(key) = key {
                    self.blackboard
                        .read(key)
                        .await
                        .unwrap_or_else(|| format!("键 '{}' 不存在", key))
                } else {
                    let all = self.blackboard.read_all().await;
                    if all.is_empty() {
                        "黑板为空".to_string()
                    } else {
                        all.iter()
                            .map(|(k, v)| format!("{}: {}", k, v))
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                }
            }
            "blackboard_write" => {
                let key = args.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let value = args.get("value").and_then(|v| v.as_str()).unwrap_or("");
                self.blackboard.write(key, value.to_string()).await;
                format!("已写入黑板: {}={}", key, value)
            }
            _ => format!("未知的黑板工具: {}", tool_name),
        }
    }

    /// 检查工具调用是否被权限允许
    pub(super) fn check_permission(
        &self,
        config: &SubagentConfig,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> CoreResult<()> {
        // 先归一到规范名再做风险等级查表：否则别名（`exec` 等）在 registry 里
        // 查不到，风险检查会被静默跳过，等于绕过只读/受限写入子代理的安全边界。
        let tool_name = sinocode_tools::types::resolve_tool_name(tool_name);
        match &config.permission {
            SubagentPermission::ReadOnly => {
                // 只读代理：只允许低风险工具
                let tool = self.executor.registry().get(tool_name);
                if let Some(tool) = tool {
                    if tool.risk_level > RiskLevel::Low {
                        return Err(CoreError::ToolError(format!(
                            "只读子代理不允许执行 '{}'（风险等级: {:?}）",
                            tool_name, tool.risk_level
                        )));
                    }
                }
                Ok(())
            }
            SubagentPermission::RestrictedWrite(allowed_dirs) => {
                // 检查文件修改工具的目标路径是否在允许的目录内
                if Self::is_file_modifying_tool(tool_name) {
                    if let Some(path) = Self::extract_path_from_args(args) {
                        let path_str = path.to_string_lossy();
                        // P6.1: 修复沙箱路径转义漏洞（.. 逃逸）
                        // 参考 MiMo-Code 54adaac 和本项目 executor/ 与 permission.rs:380 的策略：
                        // 1. 显式拒绝包含 `..` 组件的路径 — Path::starts_with 不规范化路径，
                        //    `/worktree/.sinocode/../src/x.ts` 的前 3 个组件匹配 `.sinocode`，
                        //    但实际落在 src/，可逃逸沙箱。
                        // 2. canonicalize 在文件不存在时失败回退到未规范化路径，fallback 不安全。
                        // 3. 模型生成的路径不应包含 `..`，与 executor/ 和 permission.rs 保持一致。
                        if path
                            .components()
                            .any(|c| c == std::path::Component::ParentDir)
                        {
                            return Err(CoreError::ToolError(format!(
                                "受限写入子代理拒绝包含 '..' 的路径（防止沙箱逃逸）: {}",
                                path_str
                            )));
                        }
                        let canonical_path =
                            std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                        let in_allowed_dir = allowed_dirs.iter().any(|dir| {
                            let dir_path = std::path::PathBuf::from(dir);
                            let canonical_dir = std::fs::canonicalize(&dir_path)
                                .unwrap_or_else(|_| dir_path.clone());
                            canonical_path.starts_with(&canonical_dir)
                        });
                        if !in_allowed_dir {
                            return Err(CoreError::ToolError(format!(
                                "受限写入子代理不允许修改目录外的文件: {} (允许的目录: {:?})",
                                path_str, allowed_dirs
                            )));
                        }
                    }
                }
                // 命令执行类工具不允许
                if Self::is_command_tool(tool_name) {
                    return Err(CoreError::ToolError(format!(
                        "受限写入子代理不允许执行命令: '{}'",
                        tool_name
                    )));
                }
                // 高风险工具也不允许
                let tool = self.executor.registry().get(tool_name);
                if let Some(tool) = tool {
                    if tool.risk_level >= RiskLevel::High {
                        return Err(CoreError::ToolError(format!(
                            "受限写入子代理不允许执行高风险工具 '{}'（风险等级: {:?}）",
                            tool_name, tool.risk_level
                        )));
                    }
                }
                Ok(())
            }
            SubagentPermission::FullAccess => Ok(()),
        }
    }

    /// 判断工具是否为文件修改类工具
    ///
    /// v1.0.388：先经 `resolve_tool_name` 规范化（别名/旧名 → 现存工具名），
    /// 再与当前注册表中的写工具比较，单一事实源，不再维护死名长列表。
    pub(super) fn is_file_modifying_tool(tool_name: &str) -> bool {
        matches!(
            sinocode_tools::types::resolve_tool_name(tool_name),
            // v1.0.655：write_file 收编进 edit_file，resolve_tool_name 归一后
            // 只会看到 edit_file；delete_file/move_file 归一到 run_command。
            "edit_file" | "delete_file" | "move_file"
        )
    }

    /// 判断工具是否为命令执行类工具（别名先规范化）
    pub(super) fn is_command_tool(tool_name: &str) -> bool {
        sinocode_tools::types::resolve_tool_name(tool_name) == "run_command"
    }

    /// 从工具参数中提取文件路径
    pub(super) fn extract_path_from_args(args: &serde_json::Value) -> Option<std::path::PathBuf> {
        // R3.3b: 补充 source/destination/target_path/dest/new_path 等参数名，
        // 防止 move_file/copy_file/rename_file 等工具绕过沙箱路径权限检查
        for key in &[
            "file_path",
            "path",
            "directory",
            "source",
            "destination",
            "target_path",
            "dest",
            "new_path",
            "target",
        ] {
            if let Some(path) = args.get(*key).and_then(|v| v.as_str()) {
                return Some(std::path::PathBuf::from(path));
            }
        }
        None
    }

    /// 检查工具是否在允许列表中
    pub(super) fn check_tool_allowed(
        &self,
        config: &SubagentConfig,
        tool_name: &str,
    ) -> CoreResult<()> {
        if let Some(ref allowed) = config.allowed_tools {
            // 两边都按 `resolve_tool_name` 归一后再比较：允许列表里存的是规范名
            // （`run_command`），模型可能给别名（`exec`/`bash`）。只比原始字符串
            // 会让同一工具「门禁拒绝、执行器却认识」，且不同调用点结论不一致。
            let canonical = sinocode_tools::types::resolve_tool_name(tool_name);
            let permitted = allowed
                .iter()
                .any(|entry| sinocode_tools::types::resolve_tool_name(entry) == canonical);
            if !permitted {
                return Err(CoreError::ToolError(format!(
                    "工具 '{}' 不在子代理的允许列表中",
                    tool_name
                )));
            }
        }
        Ok(())
    }
}
