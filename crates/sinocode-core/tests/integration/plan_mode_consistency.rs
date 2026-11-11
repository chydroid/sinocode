// =============================================================================
// 集成测试 - plan_mode 三机制（A/B/C）真相源一致性
// =============================================================================
// 构建/计划模式曾被拆成三套互不相认的机制：
//   A. AgentMode 状态机（工具白名单，AgentMode::is_tool_allowed）
//   B. AgentLoopConfig.plan_mode（引擎侧：提示词注入 / 批次拦截 / 计划写盘）
//   C. ToolContext.plan_mode（工具执行层：按风险等级拦高风险工具）
// 本次收敛在 GUI/CLI/Server 各装配点让 B 与 C 由同一个 plan 开关派生；A 是
// 正交的 5 态状态机，但对「计划模式 = 只读」这一语义必须与 B/C 同向，否则会
// 退化成「状态栏显示 Plan、工具层却放行写」这类互相矛盾的反馈。
//
// 本测试锁定该契约：给定同一个 plan 布尔值，三套机制对写工具的判定必须一致
// （都拦写 / 都放行），并验证 C 的开关是共享 Arc<RwLock>、支持运行时热切换
// ——这正是设置页 set_config 与 TUI toggle 能同步开关、无需重建引擎的前提。
// 装配点本身是各 crate 的私有异步函数、依赖运行时状态，无法在此直接调用；
// 这里验证它们派生所依赖的、可观测的三机制一致性。
// =============================================================================

use sinocode_core::agent::AgentLoopConfig;
use sinocode_core::agent_mode::AgentMode;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;
use std::sync::{Arc, RwLock};

/// 以单一 plan 开关构造工具执行层（机制 C）。skip_approval=true 让 plan=false
/// 分支能真正执行写工具（对齐 tools_test.rs::create_executor）；Plan Mode 检查
/// 在权限审批之前、与 skip_approval 无关，故 plan=true 分支仍会被拦。
fn executor_for(plan: bool, dir: &std::path::Path) -> ToolExecutor {
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        working_dir: dir.to_string_lossy().to_string(),
        plan_mode: Arc::new(RwLock::new(plan)),
        skip_approval: true,
        permission_mode: Arc::new(RwLock::new("recommended".to_string())),
        ..Default::default()
    };
    ToolExecutor::new(registry, context)
}

fn write_args(name: &str) -> serde_json::Value {
    serde_json::json!({ "file_path": name, "content": "x" })
}

/// plan=true：三套机制一致表达「只读」——B 开、A(Plan) 拦写放读、C 拦写。
#[tokio::test]
async fn plan_on_abc_all_read_only() {
    let mut b = AgentLoopConfig::default();
    assert!(!b.plan_mode, "AgentLoopConfig 默认不应处于计划模式");
    b.plan_mode = true;

    assert!(
        !AgentMode::Plan.is_tool_allowed("write_file"),
        "Plan 白名单须拦写"
    );
    assert!(
        AgentMode::Plan.is_tool_allowed("read_file"),
        "Plan 白名单须放读"
    );

    let tmp = tempfile::tempdir().unwrap();
    let executor = executor_for(b.plan_mode, tmp.path());
    let write = executor
        .execute("write_file", &write_args("probe.txt"))
        .await;
    assert!(
        write.is_err(),
        "plan=true 时 C 机制须拦下写工具，否则与 A/B 矛盾"
    );

    // 一致性契约：C 的拦截结论与 A(Plan) 对同一工具的结论一致。
    assert_eq!(
        write.is_err(),
        !AgentMode::Plan.is_tool_allowed("write_file"),
        "A 与 C 对 write_file 的判定必须一致"
    );
}

/// plan=false：三套机制一致表达「可写」——B 关、A(Build) 全放行、C 放行写。
#[tokio::test]
async fn plan_off_abc_all_writable() {
    let b = AgentLoopConfig::default();
    assert!(!b.plan_mode, "B 机制默认关闭计划模式");

    assert!(
        AgentMode::Build.is_tool_allowed("write_file"),
        "Build 白名单须放行写"
    );

    let tmp = tempfile::tempdir().unwrap();
    let executor = executor_for(b.plan_mode, tmp.path());
    let write = executor
        .execute("write_file", &write_args("probe.txt"))
        .await;
    let result = write.expect("plan=false 时 C 机制不应拦下 write_file");
    assert!(result.success, "plan=false 时写工具应真正执行成功");

    assert_eq!(
        result.success,
        AgentMode::Build.is_tool_allowed("write_file"),
        "A 与 C 对 write_file 的判定必须一致"
    );
}

/// C 的开关是共享 Arc<RwLock>：运行时写入新 plan 值后，同一个 executor 下一次
/// 调用立即按新值判定，无需重建引擎。这是各装配点把 B/C 放在共享 Arc 上、
/// 设置页 set_config 与 TUI toggle 才能热同步的原因。
#[tokio::test]
async fn c_switch_is_live_on_shared_arc() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = Arc::new(RwLock::new(false));
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        working_dir: tmp.path().to_string_lossy().to_string(),
        plan_mode: shared.clone(),
        skip_approval: true,
        permission_mode: Arc::new(RwLock::new("recommended".to_string())),
        ..Default::default()
    };
    let executor = ToolExecutor::new(registry, context);

    let first = executor
        .execute("write_file", &write_args("a.txt"))
        .await
        .unwrap();
    assert!(first.success, "初始 plan=false 应放行写");

    *shared.write().unwrap() = true; // 模拟设置页写入 / TUI 切换
    let second = executor
        .execute("write_file", &write_args("b.txt"))
        .await;
    assert!(
        second.is_err(),
        "热切换到 plan=true 后 C 应立即按新值拦写"
    );
}
