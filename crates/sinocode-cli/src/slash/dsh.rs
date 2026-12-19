//! DSH（DeepSeek Harness）插件命令兼容层的 CLI 接线。
//!
//! 用户在 TUI/REPL 聊天输入框直接输入 `dsh plugin --profile web add <source>`
//! 时，由输入路径拦截（TUI `send_message` / REPL 行循环 / 空闲泵载荷）后进入
//! 本处理器：安装走共享层 `sinocode_plugins::install_dsh_source`（只落盘），
//! 安装成功后**完全复用** `/plugin install` 的热加载步骤
//! [`reload_plugin_runtime`]（SessionStop → 重建 PluginRuntime →
//! register_sdk_extension_tools + Skills 元数据 + HookManager 换句柄 →
//! SessionStart），保证装完技能立即可用，而不是只落盘等重启。

use super::*;
use sinocode_plugins::DshCommand;

/// `dsh plugin` 的用法行（Usage / MissingSource 共用）。
pub(crate) const DSH_USAGE: &str =
    "用法: dsh plugin [--profile <name>] add <github:owner/repo | git URL | npm 包名 | 本地路径>";

/// 把解析结果渲染成回复文本；`Add` 返回 `None`（需要真正执行安装，见
/// [`handle_dsh_command`]）。TUI 与 REPL 共用这一份文案，避免两端漂移。
pub(crate) fn dsh_non_install_reply(cmd: &DshCommand) -> Option<String> {
    match cmd {
        DshCommand::Usage | DshCommand::MissingSource => Some(DSH_USAGE.to_string()),
        DshCommand::Unsupported(sub) => Some(format!(
            "dsh plugin {sub} 暂不支持，请使用 /plugin 的对应功能（/plugin help 查看全部子命令）"
        )),
        DshCommand::Add { .. } => None,
    }
}

/// 安装成功后的结果文案（名称/类型/路径 + profile 忽略附注 + 热加载结果）。
///
/// `reload` 是 [`reload_plugin_runtime`] 的结果：Ok 表示已热加载、技能立即
/// 可用；Err 时如实告知需重启（与 `/plugin install` 同口径，不假成功）。
pub(crate) fn dsh_install_reply(
    entry: &sinocode_plugins::InstalledEntry,
    profile: Option<&str>,
    reload: &anyhow::Result<()>,
) -> String {
    let kind = match entry.kind {
        sinocode_plugins::InstalledKind::Plugin => "插件",
        sinocode_plugins::InstalledKind::Skill => "技能",
    };
    let mut s = format!(
        "✓ 已安装: {}（类型: {}）→ {}",
        entry.name,
        kind,
        entry.path.display()
    );
    if let Some(p) = profile {
        s.push_str(&format!(
            "\n注: SinoCode 无 DSH profile 概念，--profile {p} 已忽略，已安装到 user 作用域"
        ));
    }
    match reload {
        Ok(()) => s.push_str("\n✓ 已热加载，新插件立即可用"),
        Err(e) => s.push_str(&format!("\n⚠ 热加载失败（需重启生效）: {e}")),
    }
    s
}

/// 处理 REPL 内拦截到的 `dsh plugin ...` 命令（非斜杠输入）。
///
/// 与 [`handle_plugin_slash`] 的 install 分支同形状：安装 → 热加载 → 打印。
/// 非 dsh 输入根本不会进入这里（调用方先经 `parse_dsh_command` 判定）。
pub(crate) async fn handle_dsh_command(
    cmd: DshCommand,
    session: &mut ReplSession,
) -> Result<(), String> {
    if let Some(reply) = dsh_non_install_reply(&cmd) {
        println!("{reply}");
        return Ok(());
    }
    let DshCommand::Add { profile, source } = cmd else {
        unreachable!("非 Add 分支已在 dsh_non_install_reply 覆盖");
    };
    let project_root = session.project_dir.clone();
    match sinocode_plugins::install_dsh_source(&source, "user", Some(&project_root)).await {
        Ok(entry) => {
            // 与 /plugin install 完全同一套安装后步骤：热加载运行时，
            // 技能/扩展工具/hooks 立即生效（不能只落盘）。
            let reload = reload_plugin_runtime(session).await;
            println!("{}", dsh_install_reply(&entry, profile.as_deref(), &reload));
            Ok(())
        }
        Err(e) => {
            println!("[错误] 安装失败: {e}");
            Err(e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Usage / MissingSource：只打印用法，不触网、不碰会话。
    #[test]
    fn usage_and_missing_source_render_usage_line() {
        for cmd in [DshCommand::Usage, DshCommand::MissingSource] {
            let reply = dsh_non_install_reply(&cmd).expect("非安装分支必须有回复");
            assert!(reply.contains("dsh plugin"), "{reply}");
            assert!(reply.contains("--profile <name>"), "{reply}");
            assert!(reply.contains("add"), "{reply}");
            assert!(reply.contains("github:owner/repo"), "{reply}");
        }
    }

    /// Unsupported：点名子命令并引导到 /plugin，不假装支持。
    #[test]
    fn unsupported_points_to_plugin_slash() {
        let reply = dsh_non_install_reply(&DshCommand::Unsupported("remove".to_string()))
            .expect("Unsupported 必须有回复");
        assert!(reply.contains("remove"), "{reply}");
        assert!(reply.contains("暂不支持"), "{reply}");
        assert!(reply.contains("/plugin"), "{reply}");
    }

    /// Add 不在纯文案分支里：必须走真正的安装路径。
    #[test]
    fn add_has_no_canned_reply() {
        assert!(dsh_non_install_reply(&DshCommand::Add {
            profile: None,
            source: "github:a/b".to_string(),
        })
        .is_none());
    }

    /// 成功文案：名称/类型/路径齐全；profile 为 Some 时附「已忽略」说明。
    #[test]
    fn install_reply_reports_entry_and_profile_note() {
        let entry = sinocode_plugins::InstalledEntry {
            name: "huashu-design".to_string(),
            kind: sinocode_plugins::InstalledKind::Skill,
            path: std::path::PathBuf::from("/tmp/skills/huashu-design"),
            commit: None,
        };
        let ok: anyhow::Result<()> = Ok(());
        let with_profile = dsh_install_reply(&entry, Some("web"), &ok);
        assert!(with_profile.contains("huashu-design"));
        assert!(with_profile.contains("技能"));
        assert!(with_profile.contains("huashu-design"), "{with_profile}");
        assert!(
            with_profile.contains(
                "SinoCode 无 DSH profile 概念，--profile web 已忽略，已安装到 user 作用域"
            ),
            "{with_profile}"
        );
        assert!(with_profile.contains("已热加载"), "{with_profile}");

        let without_profile = dsh_install_reply(&entry, None, &ok);
        assert!(!without_profile.contains("profile"), "{without_profile}");
    }

    /// 热加载失败必须如实告知（与 /plugin install 同口径），不能假报「立即可用」。
    #[test]
    fn install_reply_reports_reload_failure_honestly() {
        let entry = sinocode_plugins::InstalledEntry {
            name: "p".to_string(),
            kind: sinocode_plugins::InstalledKind::Plugin,
            path: std::path::PathBuf::from("/tmp/plugins/p"),
            commit: None,
        };
        let err: anyhow::Result<()> = Err(anyhow::anyhow!("运行时重建失败"));
        let reply = dsh_install_reply(&entry, None, &err);
        assert!(reply.contains("插件"), "{reply}");
        assert!(reply.contains("热加载失败"), "{reply}");
        assert!(reply.contains("运行时重建失败"), "{reply}");
        assert!(!reply.contains("立即可用"), "{reply}");
    }

    /// 路由判定：dsh 输入被识别为命令，普通聊天文本（含形近文本）不受影响。
    #[test]
    fn parse_routes_dsh_only() {
        assert!(sinocode_plugins::parse_dsh_command(
            "dsh plugin --profile web add github:alchaincyf/huashu-design"
        )
        .is_some());
        assert!(sinocode_plugins::parse_dsh_command("dsh plugin add ds-harness-remote").is_some());
        for plain in [
            "帮我看看 dsh plugin 是什么",
            "dsh 是什么工具",
            "plugin add foo",
            "请解释 dsh plugin add 的用法",
        ] {
            assert!(
                sinocode_plugins::parse_dsh_command(plain).is_none(),
                "普通文本不得被拦截: {plain}"
            );
        }
    }
}
