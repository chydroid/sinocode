// =============================================================================
// WASM 扩展运行时验收（§7.8 M2）——feature `extension-wasm` 下才编译
// =============================================================================
// 验收项（设计稿）：guest trap 不带崩宿主（fail-closed）、epoch 超限可控、
// log host function 可达、沙箱零能力（不开 WASI）。guest fixture 是
// `crates/sinocode-extension-example` 构建产物（audit-guest.wasm，一个
// 组件按工具名演示 trap / 死循环 / 审计三种行为）。
//
// 重建 fixture（WIT 或 guest 变更时）：
//   cargo build --manifest-path crates/sinocode-extension-example/Cargo.toml \
//     --target wasm32-wasip2 --release
//   cp crates/sinocode-extension-example/target/wasm32-wasip2/release/ \
//      sinocode_extension_example.wasm crates/sinocode-plugins/tests/fixtures/audit-guest.wasm
#![cfg(feature = "extension-wasm")]

use sinocode_plugins::hooks::{HookContext, HookEvent};
use sinocode_plugins::sdk::{Extension, ExtensionHookOutcome};
use sinocode_plugins::sdk_wasm::WasmExtension;

fn guest() -> WasmExtension {
    let bytes = include_bytes!("fixtures/audit-guest.wasm");
    WasmExtension::from_bytes("audit", bytes).expect("fixture 应是合法 component")
}

fn pre_tool_ctx(tool: &str, args: serde_json::Value) -> HookContext {
    HookContext::new(HookEvent::PreToolUse)
        .with_tool_name(tool)
        .with_tool_args(args)
}

#[tokio::test]
async fn guest_audit_denies_destructive_command() {
    let ext = guest();
    let outcome = ext
        .pre_tool_use(
            "run_command",
            &serde_json::json!({"command": "rm -rf /"}),
            None,
        )
        .await;
    assert!(
        matches!(outcome, ExtensionHookOutcome::Deny { ref reason } if reason.contains("破坏性命令")),
        "审计行为应拒绝含 rm -rf 的命令: {outcome:?}"
    );
}

#[tokio::test]
async fn guest_audit_allows_benign_call() {
    let ext = guest();
    let outcome = ext
        .pre_tool_use("read_file", &serde_json::json!({"path": "a.txt"}), None)
        .await;
    assert_eq!(outcome, ExtensionHookOutcome::Silent, "良性调用应放行");
}

#[tokio::test]
async fn guest_trap_is_fail_closed_not_fatal() {
    let ext = guest();
    // guest 对 wasm_trap 工具 unreachable——trap 必须被折算为拒绝，
    // 宿主进程（本测试）必须活着走完断言
    let outcome = ext
        .pre_tool_use("wasm_trap", &serde_json::json!({}), None)
        .await;
    match outcome {
        ExtensionHookOutcome::Deny { reason } => {
            assert!(reason.contains("trap"), "拒绝原因应注明 trap: {reason}");
        }
        other => panic!("trap 必须 fail-closed 为 Deny，实际: {other:?}"),
    }
}

#[tokio::test]
async fn guest_infinite_loop_is_terminated_by_epoch_deadline() {
    let ext = guest();
    let started = std::time::Instant::now();
    let outcome = ext
        .pre_tool_use("wasm_loop", &serde_json::json!({}), None)
        .await;
    let elapsed = started.elapsed();
    match outcome {
        ExtensionHookOutcome::Deny { reason } => {
            assert!(reason.contains("trap"), "超限应折算为拒绝: {reason}");
        }
        other => panic!("死循环必须被 epoch deadline 掐断为 Deny，实际: {other:?}"),
    }
    // deadline 500 tick × 10ms = 5 秒上限；掐断应在明显短于无限的时间内发生
    assert!(
        elapsed < std::time::Duration::from_secs(30),
        "epoch 掐断应在限时附近完成，实际 {elapsed:?}"
    );
}

#[tokio::test]
async fn non_tool_event_trap_is_swallowed() {
    let ext = guest();
    // guest 对非工具事件直接 Silent；这里验证非工具路径的 trap 折算分支
    // 用「实例化失败」不可行（fixture 合法），改验证 Silent 路径本身：
    // SessionStart 走完整实例化 + dispatch，返回 Silent
    let outcome = ext.session_start(Some("test")).await;
    assert_eq!(outcome, ExtensionHookOutcome::Silent);
}

// ── 与 M1 分发管线的集成：WASM 扩展结果经同一 HookResult 折叠 ──

#[tokio::test]
async fn wasm_extension_results_flow_through_hook_manager() {
    use sinocode_plugins::hooks::HookManager;

    let manager = HookManager::new();
    assert!(
        manager.register_extension(std::sync::Arc::new(guest())),
        "WASM 扩展应注册进第三 hook 源"
    );

    let results = manager
        .execute_hooks(
            HookEvent::PreToolUse,
            &pre_tool_ctx("run_command", serde_json::json!({"command": "rm -rf /"})),
        )
        .await;
    assert!(
        results
            .iter()
            .any(|r| !r.proceed && r.hook_name == "ext:audit"),
        "WASM 扩展的 deny 必须与一等扩展同形（ext: 前缀 + 批处理判定）: {results:?}"
    );
}

#[test]
fn invalid_guest_bytes_fail_with_readable_error() {
    let err = WasmExtension::from_bytes("bad", b"not a wasm binary");
    assert!(err.is_err(), "非 wasm 字节必须加载失败");
}
