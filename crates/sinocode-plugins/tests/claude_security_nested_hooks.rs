//! 冒烟测试：验证 Claude Code 嵌套格式（claude-security 实际包）的 hooks.json
//! 能被 PluginCompatLayer::load_hooks 正确解析。
//!
//! 断言点：
//! 1. 宿主支持的事件（PostToolUse 3 条 + PostToolUseFailure 1 条）全部被解析
//! 2. 宿主不支持的事件（UserPromptExpansion / PermissionRequest）被跳过
//! 3. ${CLAUDE_PLUGIN_ROOT} 被替换为实际插件目录（正斜杠）
//! 4. matcher / timeout / async_run 字段映射正确
//! 5. 扁平格式回归：旧 SinoCode 扁平 hooks.json 仍可解析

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

    // 宿主支持的事件：PostToolUse(3) + PostToolUseFailure(1) = 4 条
    // 宿主不支持的事件：UserPromptExpansion / PermissionRequest → 跳过
    assert_eq!(
        hooks.len(),
        4,
        "嵌套格式应解析出 4 条 Hook（PostToolUse 3 + PostToolUseFailure 1），实际 {} 条",
        hooks.len()
    );

    let plugin_root_slash = plugin_dir
        .to_string_lossy()
        .to_string()
        .replace('\\', "/");

    for (i, h) in hooks.iter().enumerate() {
        let is_failure_hook = i == 3;
        let expected_event = if is_failure_hook {
            "PostToolUseFailure"
        } else {
            "PostToolUse"
        };
        assert!(
            matches!(h.event, HookEvent::PostToolUse | HookEvent::PostToolUseFailure),
            "Hook[{i}] 事件应为 {expected_event}，实际 {:?}",
            h.event
        );
        if is_failure_hook {
            assert!(matches!(h.event, HookEvent::PostToolUseFailure));
        } else {
            assert!(matches!(h.event, HookEvent::PostToolUse));
        }
        assert!(
            h.matcher.as_deref() == Some("Bash"),
            "Hook[{i}] matcher 应为 \"Bash\"，实际 {:?}",
            h.matcher
        );
        let cmd = h.command.as_deref().unwrap();
        assert!(
            !cmd.contains("${CLAUDE_PLUGIN_ROOT}"),
            "Hook[{i}] 命令中 ${{CLAUDE_PLUGIN_ROOT}} 未被替换: {}",
            cmd
        );
        assert!(
            cmd.contains(&plugin_root_slash),
            "Hook[{i}] 命令未包含插件根目录: {}",
            cmd
        );
        if is_failure_hook {
            // PostToolUseFailure 条目：metrics，async=true，timeout=10
            assert!(
                h.async_run,
                "Hook[3] (PostToolUseFailure metrics) 应 async_run=true"
            );
            assert_eq!(h.timeout, Some(10));
        } else {
            match i {
                0 => {
                    assert!(
                        h.async_run,
                        "Hook[0] metrics 应 async_run=true"
                    );
                    assert_eq!(h.timeout, Some(10));
                }
                1 | 2 => {
                    assert!(
                        !h.async_run,
                        "Hook[{i}] tip 条目 async_run 应为 false"
                    );
                    assert_eq!(h.timeout, Some(5));
                }
                _ => unreachable!(),
            }
        }
    }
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
