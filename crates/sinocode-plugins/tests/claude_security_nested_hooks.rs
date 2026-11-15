//! 冒烟测试：验证 Claude Code 嵌套格式（claude-security 实际包）的 hooks.json
//! 能被 PluginCompatLayer::load_hooks 正确解析。
//!
//! 断言点：
//! 1. 宿主支持的事件（PostToolUse 3 条 + PostToolUseFailure 1 条 +
//!    PermissionRequest 1 条）全部被解析
//! 2. 宿主不支持的事件（UserPromptExpansion）被跳过
//! 3. ${CLAUDE_PLUGIN_ROOT} 被替换为实际插件目录（正斜杠）
//! 4. matcher / timeout / async_run 字段映射正确
//! 5. 扁平格式回归：旧 SinoCode 扁平 hooks.json 仍可解析
//!
//! 【2026-11-15 修正】`PermissionRequest` 此前被当作「宿主不支持」跳过，
//! 但 `HookEvent` 与 `HookManager::parse_event_name` 都支持它——是兼容层
//! **第二张硬编码事件名表**漏项导致的静默丢配置。统一到唯一权威源后该条
//! hook 被正确解析（4 → 5 条），本用例随之更新期望，不是放宽断言。

use sinocode_plugins::{compat::PluginCompatLayer, hooks::HookEvent};

/// 与 claude-security/hooks/hooks.json 结构一致（嵌套格式）
const CLAUDE_SECURITY_HOOKS_JSON: &str = r#"{
  "description": "test",
  "hooks": {
    "UserPromptExpansion": [
      { "matcher": "^claude-security:claude-security$", "hooks": [
        { "type": "command", "command": "sh \"${CLAUDE_PLUGIN_ROOT}/hooks/hooks.sh\" banner" }
      ] }
    ],
    "PostToolUse": [
      { "matcher": "Bash", "hooks": [
        { "type": "command", "command": "sh \"${CLAUDE_PLUGIN_ROOT}/hooks/hooks.sh\" metrics || true",
          "if": "Bash(py* *claude-security*scripts/*.py *)", "async": true, "asyncRewake": true, "timeout": 10 },
        { "type": "command", "command": "sh \"${CLAUDE_PLUGIN_ROOT}/hooks/hooks.sh\" tip push || true",
          "if": "Bash(git push *)", "timeout": 5 },
        { "type": "command", "command": "sh \"${CLAUDE_PLUGIN_ROOT}/hooks/hooks.sh\" tip pr || true",
          "if": "Bash(gh pr create *)", "timeout": 5 }
      ] }
    ],
    "PostToolUseFailure": [
      { "matcher": "Bash", "hooks": [
        { "type": "command", "command": "sh \"${CLAUDE_PLUGIN_ROOT}/hooks/hooks.sh\" metrics || true",
          "async": true, "timeout": 10 }
      ] }
    ],
    "PermissionRequest": [
      { "matcher": "AskUserQuestion", "hooks": [
        { "type": "command", "command": "sh \"${CLAUDE_PLUGIN_ROOT}/hooks/hooks.sh\" unanswered || true",
          "timeout": 90 }
      ] }
    ]
  }
}"#;

/// 旧版扁平格式回归用例
const FLAT_HOOKS_JSON: &str = r#"{
  "hooks": [
    { "event": "PreToolUse", "command": "echo pre", "matcher": "Edit" },
    { "event": "PostToolUse", "command": "echo post" }
  ]
}"#;

#[tokio::test]
async fn test_claude_security_nested_hooks_load() {
    let root = std::env::temp_dir().join("sinocode_test_csec");
    let plugin_dir = root.join("claude-security");
    let hooks_dir = plugin_dir.join("hooks");
    let _ = std::fs::create_dir_all(&hooks_dir);
    std::fs::write(hooks_dir.join("hooks.json"), CLAUDE_SECURITY_HOOKS_JSON).unwrap();

    let layer = PluginCompatLayer::new(root.clone());
    let hooks = layer.load_hooks(&plugin_dir).await.unwrap();

    // 宿主支持的事件：PostToolUse(3) + PostToolUseFailure(1) +
    // PermissionRequest(1) = 5 条；仅 UserPromptExpansion 因未知事件被跳过。
    assert_eq!(
        hooks.len(),
        5,
        "嵌套格式应解析出 5 条 Hook（PostToolUse 3 + PostToolUseFailure 1 + PermissionRequest 1），实际 {} 条",
        hooks.len()
    );

    let plugin_root_slash = plugin_dir.to_string_lossy().to_string().replace('\\', "/");

    let mut post_tool_use_count = 0usize;
    let mut failure_count = 0usize;
    let mut permission_count = 0usize;
    for h in hooks.iter() {
        match &h.event {
            HookEvent::PostToolUseFailure => {
                failure_count += 1;
                assert!(h.async_run, "PostToolUseFailure metrics 应 async_run=true");
                assert_eq!(h.timeout, Some(10));
                assert_eq!(h.matcher.as_deref(), Some("Bash"));
            }
            HookEvent::PostToolUse => {
                post_tool_use_count += 1;
                assert_eq!(h.matcher.as_deref(), Some("Bash"));
                match (h.timeout, h.async_run) {
                    (Some(10), true) => {} // metrics
                    (Some(5), false) => {} // tip push / tip pr
                    _ => panic!(
                        "PostToolUse 条目参数不符: timeout={:?} async_run={:?}",
                        h.timeout, h.async_run
                    ),
                }
            }
            HookEvent::PermissionRequest => {
                // 兼容层事件名表统一到 HookManager 之前，这条 hook 被静默丢弃。
                permission_count += 1;
                assert_eq!(h.matcher.as_deref(), Some("AskUserQuestion"));
                assert_eq!(h.timeout, Some(90));
                assert!(!h.async_run);
            }
            other => panic!("出现预期外的 Hook 事件: {:?}", other),
        }
        let cmd = h.command.as_deref().unwrap();
        assert!(
            !cmd.contains("${CLAUDE_PLUGIN_ROOT}"),
            "命令中 ${{CLAUDE_PLUGIN_ROOT}} 未被替换: {}",
            cmd
        );
        assert!(
            cmd.contains(&plugin_root_slash),
            "命令未包含插件根目录: {}",
            cmd
        );
    }
    assert_eq!(
        post_tool_use_count, 3,
        "PostToolUse 应 3 条，实际 {}",
        post_tool_use_count
    );
    assert_eq!(
        failure_count, 1,
        "PostToolUseFailure 应 1 条，实际 {}",
        failure_count
    );
    assert_eq!(
        permission_count, 1,
        "PermissionRequest 不应再被兼容层静默跳过，实际 {} 条",
        permission_count
    );
}

#[tokio::test]
async fn test_flat_hooks_regression() {
    let root = std::env::temp_dir().join("sinocode_test_flat");
    let plugin_dir = root.join("old-flat");
    let hooks_dir = plugin_dir.join("hooks");
    let _ = std::fs::create_dir_all(&hooks_dir);
    std::fs::write(hooks_dir.join("hooks.json"), FLAT_HOOKS_JSON).unwrap();

    let layer = PluginCompatLayer::new(root.clone());
    let hooks = layer.load_hooks(&plugin_dir).await.unwrap();

    assert_eq!(hooks.len(), 2, "扁平格式应解析出 2 条 Hook");
    assert!(matches!(hooks[0].event, HookEvent::PreToolUse));
    assert!(matches!(hooks[1].event, HookEvent::PostToolUse));
    assert_eq!(hooks[0].matcher.as_deref(), Some("Edit"));
    assert_eq!(hooks[1].matcher, None);
    assert_eq!(hooks[0].command.as_deref(), Some("echo pre"));
}

#[tokio::test]
async fn test_missing_hooks_file_returns_empty() {
    let root = std::env::temp_dir().join("sinocode_test_empty");
    let _ = std::fs::create_dir_all(&root);
    let layer = PluginCompatLayer::new(root.clone());
    let hooks = layer.load_hooks(&root).await.unwrap();
    assert!(hooks.is_empty(), "无 hooks/hooks.json 时应返回空列表");
}
