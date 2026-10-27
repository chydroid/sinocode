//! TUI 侧子代理派发
//!
//! 背景：TUI 的后台 Agent 循环（`run_agent_loop`）此前把所有工具（含
//! `run_subagents_parallel`）都交给执行器执行，而 TUI 路径从未接入
//! `SubagentManager`（只有 REPL 接了），于是 `run_subagents_parallel` 命中
//! 执行器的「管理器未初始化」存根，TUI 永远派不出并行子代理。
//!
//! 本模块把该工具拦下，改为走 `SubagentManager`：用 TUI 已有的
//! `provider` + `executor` 直接构造（无需 router，子代理复用主 TUI 会话的
//! provider，鉴权天然一致），使 TUI 与 REPL 一样能派并行子代理。
//!
//! 与 core `AgentLoop` 的异步非阻塞版（占位回填 + `read_tool_result` 查进度）
//! 不同：TUI 循环本身就是后台 task，直接**阻塞**等全批收齐即可，机制更简单、
//! 结果一次到位，不引入异步回填与批次查询键那套复杂状态。

use std::sync::Arc;

use sinocode_core::subagent::{
    general_subagent_toolset, parse_parallel_tasks, readonly_subagent_toolset,
    SubagentConfig, SubagentManager, SubagentPermission, SubagentResult, SubagentType,
    EXPLORE_MAX_ITERATIONS, GENERAL_MAX_ITERATIONS, PLAN_MAX_ITERATIONS,
};
use sinocode_models::provider::ModelProvider;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::types::ToolExecutionResult;

/// 用 TUI 的 provider/executor 构造一个子代理管理器。
///
/// `SubagentManager::new` 内部 `router: None`——子代理按 [`ModelSelectionStrategy::Auto`]
/// 指定的模型 + provider 的 `default_model` 解析，与主 TUI 会话同一 provider，鉴权一致。
pub(crate) fn new_manager(
    provider: Arc<dyn ModelProvider>,
    executor: Arc<ToolExecutor>,
) -> Arc<SubagentManager> {
    Arc::new(SubagentManager::new(provider, executor))
}

/// 执行一批并行子代理并聚合成**一条** tool_result 文本（阻塞式）。
///
/// 对应模型调用 `run_subagents_parallel` 的 `tasks` 参数。每个子任务按
/// `agent_type`（`explore`/`plan`/默认 `general`）构造 `SubagentConfig`，
/// 全部交给 `SubagentManager::execute_parallel` 并行跑完，再聚合成可读结果。
pub(crate) async fn run_parallel(
    manager: &SubagentManager,
    model_name: &str,
    args: &serde_json::Value,
) -> Result<ToolExecutionResult, String> {
    // 解析 tasks（统一容错：字符串化 / 错 key / 顶层扁平 / 字符串元素）
    let tasks = parse_parallel_tasks(args)?;
    if tasks.is_empty() {
        return Err("tasks 不能为空数组，请至少提供一个子任务。".to_string());
    }

    // 每个子代理继承当前 TUI 会话的模型（Auto 策略三档同模型）
    let model = model_name.to_string();
    let auto = sinocode_core::subagent::ModelSelectionStrategy::Auto {
        simple_model: Some(model.clone()),
        medium_model: Some(model.clone()),
        complex_model: Some(model),
    };

    let mut configs: Vec<(SubagentConfig, String)> = Vec::with_capacity(tasks.len());
    for (i, task) in tasks.iter().enumerate() {
        let prompt = task
            .get("prompt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if prompt.is_empty() {
            let received: Vec<&str> = task
                .as_object()
                .map(|o| o.keys().map(String::as_str).collect())
                .unwrap_or_default();
            return Err(format!(
                "tasks[{}] 缺少必需参数 prompt（内容为给子代理的完整指令；当前字段: {}）。\
                 请为每个子任务提供 prompt。",
                i + 1,
                if received.is_empty() {
                    "无".to_string()
                } else {
                    received.join(", ")
                }
            ));
        }

        let description = task
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or(&format!("并行子任务 #{}", i + 1))
            .to_string();
        let agent_type_str = task
            .get("agent_type")
            .and_then(|v| v.as_str())
            .unwrap_or("general");

        let mut cfg = SubagentConfig::default();
        match agent_type_str {
            "explore" => {
                cfg.agent_type = SubagentType::Explore;
                cfg.name = format!("explore-{}", i + 1);
                cfg.permission = SubagentPermission::ReadOnly;
                cfg.max_iterations = EXPLORE_MAX_ITERATIONS;
                cfg.allowed_tools = Some(readonly_subagent_toolset());
            }
            "plan" => {
                cfg.agent_type = SubagentType::Plan;
                cfg.name = format!("plan-{}", i + 1);
                cfg.permission = SubagentPermission::ReadOnly;
                cfg.max_iterations = PLAN_MAX_ITERATIONS;
                cfg.allowed_tools = Some(readonly_subagent_toolset());
            }
            _ => {
                cfg.agent_type = SubagentType::General;
                cfg.name = format!("general-{}", i + 1);
                cfg.permission = SubagentPermission::FullAccess;
                cfg.max_iterations = GENERAL_MAX_ITERATIONS;
                cfg.allowed_tools = Some(general_subagent_toolset());
            }
        }
        cfg.description = description;
        cfg.model_selection = auto.clone();
        configs.push((cfg, prompt));
    }

    // 真正并行执行（阻塞等全批收齐——TUI 循环本就是后台 task，可承受）。
    // 先装上批次进度回调（对齐 REPL）：整批可能跑数分钟，逐个子代理完成即打一行，
    // 让等待可感知；这里用 tracing 落地，不动 TUI 渲染管线（最小改动、零风险）。
    {
        manager.set_progress_callback(Some(Arc::new(|ev| {
            let mark = if ev.success { "✓" } else { "✗" };
            tracing::info!(
                "[TUI 并行子代理] {}/{} {} {} 完成（{} 轮 / {}ms）",
                ev.completed,
                ev.total,
                ev.name,
                mark,
                ev.result.iterations,
                ev.duration_ms
            );
        })));
        manager.set_step_callback(Some(Arc::new(|ev| {
            tracing::debug!(
                "[TUI 子代理进度] {} 第 {}/{} 轮 · {}（已耗 {} token，本批已完成 {} 个）",
                ev.name,
                ev.iteration,
                ev.max_iterations,
                ev.tool,
                ev.tokens_used,
                ev.completed_before
            );
        })));
    }

    let results: Vec<SubagentResult> = manager
        .execute_parallel(configs)
        .await
        .map_err(|e| e.to_string())?;

    Ok(aggregate_results(&results))
}

/// 把一批子代理结果聚合成一条 tool_result 文本。
fn aggregate_results(results: &[SubagentResult]) -> ToolExecutionResult {
    let ok = results.iter().filter(|r| r.success).count();
    let mut out = String::new();
    out.push_str(&format!(
        "并行子代理完成：{}/{} 成功。\n\n",
        ok,
        results.len()
    ));

    for r in results {
        let mark = if r.success { "✓" } else { "✗" };
        out.push_str(&format!(
            "【{}】{}（{} 轮 / {} token / {}ms）\n",
            r.name,
            mark,
            r.iterations,
            r.tokens_used,
            r.duration_ms
        ));
        if let Some(err) = &r.error {
            out.push_str(&format!("  错误: {}\n", err));
        }
        let body = r.output.trim();
        if !body.is_empty() {
            out.push_str(&format!("  {}\n", truncate_body(body)));
        }
        out.push('\n');
    }

    ToolExecutionResult::success("run_subagents_parallel", out)
}

/// 子代理结论文本截断：把整份长文塞进 tool_result 会撑爆上下文，只留前段。
fn truncate_body(body: &str) -> String {
    const MAX: usize = 4000;
    if body.chars().count() <= MAX {
        return body.to_string();
    }
    let mut s: String = body.chars().take(MAX).collect();
    s.push_str("…（已截断，完整结论可用 read_tool_result 取回）");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_core::subagent::{SubagentResult, SubagentType};

    fn mk_result(success: bool, output: &str, error: Option<&str>) -> SubagentResult {
        SubagentResult {
            id: "id-1".into(),
            name: "general-1".into(),
            agent_type: SubagentType::General,
            output: output.into(),
            tokens_used: 100,
            input_tokens_used: 80,
            output_tokens_used: 20,
            iterations: 3,
            success,
            error: error.map(String::from),
            duration_ms: 42,
            files_written: vec!["a.rs".into()],
            write_failures: 0,
        }
    }

    #[test]
    fn aggregate_reports_success_and_failure() {
        let results = vec![
            mk_result(true, "结论 A", None),
            mk_result(false, "", Some("模型 401")),
        ];
        let res = aggregate_results(&results);
        assert!(res.success, "聚合结果应为 success（工具本身跑完了）");
        let text = res.content.as_deref().unwrap_or("");
        assert!(text.contains("1/2 成功"), "应报告成功/总数计数");
        assert!(text.contains("general-1"), "应带子代理名");
        assert!(text.contains("结论 A"), "成功子代理的正文应纳入");
        assert!(text.contains("模型 401"), "失败子代理的错误应透出");
    }

    #[test]
    fn aggregate_truncates_long_output() {
        let big = "x".repeat(10_000);
        let results = vec![mk_result(true, &big, None)];
        let text = aggregate_results(&results).content.unwrap();
        // 超长结论被截断，带截断提示，且原文不整段塞进 tool_result
        assert!(text.contains("已截断"));
        assert!(text.chars().count() < 6000, "长文本必须被截断，不应整段进入结果");
    }

    #[test]
    fn truncate_short_body_kept_as_is() {
        assert_eq!(truncate_body("短结论"), "短结论");
    }

    /// 冒烟：main.rs 的 TUI 分支经 `register_subagent_tools` 注册后，
    /// `run_subagents_parallel` 以**延迟**形式进入 registry（不进活跃表 `all()`，
    /// 故 `contains` 为 false），只能经 `get()`（覆盖延迟池）取到。
    /// 这正是 `App::new` 显式把它补进 TUI 模型工具清单所依赖的机制：
    /// 若 `get()` 取不到，TUI 模型就看不到、派不出子代理。
    #[test]
    fn run_subagents_parallel_is_registered() {
        use sinocode_tools::registry::ToolRegistry;
        let registry = ToolRegistry::default();
        registry
            .register_subagent_tools()
            .expect("注册子代理工具应成功");
        // 延迟注册：活跃表 all() 看不到，但确实登记在延迟池
        assert!(
            registry.is_deferred("run_subagents_parallel"),
            "run_subagents_parallel 应以延迟形式注册（.with_deferred()）"
        );
        // get() 覆盖延迟池：App::new 据此把工具定义补进模型工具清单
        assert!(
            registry.get("run_subagents_parallel").is_some(),
            "get() 必须能取到延迟注册的 run_subagents_parallel，否则 TUI 模型看不到该工具"
        );
    }
}
