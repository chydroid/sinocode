// =============================================================================
// sinocode-evals - 复杂代码任务压测集
// =============================================================================
// 6 个确定性、零网络的复杂用例，覆盖多文件编排 / 冲突恢复 / 门禁 / 批量编辑 /
// 同批去重等场景。全部复用 tasks.rs 中已验证通过的用例构造器，再按压测语义
// 重新标注 id / description，保证与离线集同口径、可离线重放。
//
// 零引用棘轮说明（check-wiring.ps1）：本模块的 `stress_suite()` 由
//   - `crates/sinocode-evals/tests/harness.rs::stress_suite_passes`
//   - `crates/sinocode-evals/examples/run_stress.rs`
// 消费，是离线压测 harness 的公开库 API（与 `trajectory.rs::read_session`
// 的「只读导出」同类）。门禁只统计生产装配路径的 `X::` 调用，测试 / example
// 消费不计入，故本模块经人工核实为**假阳性**并显式登记进 wiring-baseline.json。
// 禁止把它硬接进运行时推理循环制造空调用。
// =============================================================================

use crate::case::EvalCase;
use crate::tasks;

/// 复杂任务压测集（6 个确定性用例）。
///
/// 用例本体复用内置离线集里最复杂的 6 个（多轮工具编排、失败恢复、嵌套目录、
/// 缺失文件编辑回退、搜索后编辑、覆盖写），仅重写 id/description 以标识压测来源。
pub fn stress_suite() -> Vec<EvalCase> {
    let mut cases = vec![
        tasks::multi_edit_case(),
        tasks::tool_failure_recovery_case(),
        tasks::create_nested_file_case(),
        tasks::edit_missing_then_write_case(),
        tasks::search_then_edit_case(),
        tasks::overwrite_existing_case(),
    ];
    for (i, case) in cases.iter_mut().enumerate() {
        case.id = format!("stress-{}", case.id);
        case.description = format!("复杂任务压测 #{}/6：{}", i + 1, case.description);
    }
    cases
}
