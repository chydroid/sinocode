//! `tools.invoke` 桥接层测试
//!
//! 重点验证三件事：
//! 1. **两阶段控制流真的工作** —— 首轮登记、次轮读结果
//! 2. **`tools.invoke` 无副作用** —— 它只登记，不执行任何工具
//! 3. **工具名白名单** —— 隐藏工具与不存在的工具都必须被拒

use std::sync::Arc;

use rhai::Scope;

use super::bridge::{
    is_tool_allowed, register_api, set_const, to_outcome_raw, with_caller_allowlist, OutputSink,
    ScriptTools, ToolCatalogEntry,
};
use crate::executor::ToolExecutor;
use crate::registry::ToolRegistry;
use crate::script::engine::{ScriptEngine, ScriptError, ScriptLimits};
use crate::types::{RiskLevel, Tool, ToolCategory, ToolContext};

fn make_executor() -> Arc<ToolExecutor> {
    let registry = Arc::new(ToolRegistry::new());
    registry
        .register(Tool::new(
            "read_file",
            "读取文件",
            ToolCategory::FileSystem,
            RiskLevel::Low,
        ))
        .expect("register read_file");
    registry
        .register(Tool::new(
            "run_command",
            "执行命令",
            ToolCategory::Command,
            RiskLevel::High,
        ))
        .expect("register run_command");

    // 隐藏工具：模型看不到，脚本也不该能看到
    let mut hidden = Tool::new(
        "legacy_tool",
        "已废弃工具",
        ToolCategory::Custom("test".to_string()),
        RiskLevel::Low,
    );
    hidden.hidden_from_llm = true;
    registry.register(hidden).expect("register hidden tool");

    Arc::new(ToolExecutor::new(registry, ToolContext::default()))
}

/// 构造「引擎 + 桥接 + 输出槽」
///
/// 保留 `ScriptEngine` 而非取出内部 `rhai::Engine`：前者的
/// `compile` / `eval_with_scope` 是配套的一对，避免「在 A 处注册、
/// 在 B 处求值」导致 API 找不到。
fn engine_with_bridge() -> (ScriptEngine, ScriptTools, OutputSink) {
    let limits = ScriptLimits::default();
    let mut se = ScriptEngine::new(limits.clone());
    register_api(se.engine_mut(), &limits);
    (se, ScriptTools::new(), OutputSink::new())
}

/// 构造注入了 tools / sink 的 scope
fn scope_with<'a>(tools: &ScriptTools, sink: &OutputSink) -> Scope<'a> {
    let mut scope = Scope::new();
    set_const(&mut scope, "tools", tools.clone());
    set_const(&mut scope, "sink", sink.clone());
    scope
}

/// 编译并求值为整数
fn run_int(engine: &ScriptEngine, scope: &mut Scope<'_>, code: &str) -> Result<i64, ScriptError> {
    let v = run_raw(engine, scope, code)?;
    Ok(v.as_int().unwrap_or_default())
}

/// 编译并求值为原始 Dynamic
fn run_raw(
    engine: &ScriptEngine,
    scope: &mut Scope<'_>,
    code: &str,
) -> Result<rhai::Dynamic, ScriptError> {
    let ast = engine.compile(code)?;
    engine.eval_with_scope(scope, &ast)
}

// ============================================================================
// 两阶段控制流
// ============================================================================

#[test]
fn call_records_without_executing() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);

    let v = run_int(&engine, &mut scope, r#"tools.invoke("read_file", "{}")"#).unwrap();

    // 返回序号 0，且调用已被登记（但未执行）
    assert_eq!(v, 0);
    let calls = tools.take_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "read_file");
}

#[test]
fn multiple_calls_get_sequential_indices() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);

    let code = r#"
        let a = tools.invoke("read_file", "{\"path\":\"a.txt\"}");
        let b = tools.invoke("read_file", "{\"path\":\"b.txt\"}");
        let c = tools.invoke("run_command", "{\"command\":\"ls\"}");
        a + b + c
    "#;
    let v = run_int(&engine, &mut scope, code).unwrap();

    assert_eq!(v, 3, "序号应为 0/1/2");
    let calls = tools.take_calls();
    assert_eq!(calls.len(), 3);
    // 参数必须被正确解析
    assert_eq!(calls[0].args["path"], "a.txt");
    assert_eq!(calls[2].args["command"], "ls");
}

#[test]
fn results_readable_only_after_host_fills_them() {
    let (engine, tools, sink) = engine_with_bridge();

    // 第一轮：结果未就绪（results 为空）时**返回空串而不是报错**。
    //
    // 两阶段会对同一段脚本求值两次；若此刻报错，脚本在第一轮就中断，
    // 永远走不到第二轮。因此「未就绪」必须是软失败。
    let mut scope1 = scope_with(&tools, &sink);
    let v = run_raw(&engine, &mut scope1, r#"tools.result(0)"#)
        .expect("结果未就绪时不得报错，否则第一轮就中断了");
    assert_eq!(
        v.into_string().unwrap_or_default(),
        "",
        "第一轮读未就绪的结果应得空串"
    );

    // 宿主填入结果后，第二轮可读
    tools.set_results(vec![(true, "文件内容".to_string())]);
    let mut scope2 = scope_with(&tools, &sink);
    let v = run_raw(&engine, &mut scope2, r#"tools.result(0)"#).unwrap();
    assert_eq!(v.into_string().unwrap_or_default(), "文件内容");
}

/// 回归：`take_calls` 必须是 drain 语义，不能是 clone。
///
/// 两阶段对**同一段脚本**求值两次，第二轮的 `tools.invoke` 会再次登记。
/// 若 `take_calls` 只 clone 不清空，第二轮序号会整体后移
/// （第一轮占 0，第二轮拿到 1），于是 `tools.result(1)` 越界。
/// 该缺陷曾导致 script 工具**全部**两阶段用例失败。
#[test]
fn take_calls_drains_so_second_pass_indices_restart_at_zero() {
    let (engine, tools, sink) = engine_with_bridge();

    // 第一轮：登记 1 次
    let mut scope1 = scope_with(&tools, &sink);
    let _ = run_raw(
        &engine,
        &mut scope1,
        r#"let i = tools.invoke("read_file", "{}"); i"#,
    )
    .unwrap();
    assert_eq!(tools.take_calls().len(), 1);

    // 关键断言：取走后**本趟待执行区**必须为空。
    //
    // 【v1.0.429】不能�� `count_public()` 来断言 —— 它按修复后的语义
    // 返回**累计**已登记数（读 `all_calls`），而 `all_calls` 是**故意不清空**的：
    // 它给每个调用提供跨趟稳定的序号，是「同参去重 + 结果累积」的基础。
    // 「本趟待执行数」的正确观察入口是 `take_calls()` 的返回长度。
    assert!(
        tools.take_calls().is_empty(),
        "take_calls 后本趟待执行区应被清空，否则宿主会重复执行同一批调用"
    );
    // 累计数仍为 1（不清空是**设计意图**，不是泄漏）
    assert_eq!(
        tools.count_public(),
        1,
        "all_calls 跨趟累积不应清空 —— 它是稳定序号的依据"
    );

    // 第二轮：同一段脚本再次 invoke，序号必须重新从 0 开始
    let mut scope2 = scope_with(&tools, &sink);
    let v = run_raw(
        &engine,
        &mut scope2,
        r#"let i = tools.invoke("read_file", "{}"); i"#,
    )
    .unwrap();
    assert_eq!(v.as_int().unwrap(), 0, "第二轮 invoke 应重新编号为 0");
}

#[test]
fn ok_reflects_success_flag() {
    let (engine, tools, sink) = engine_with_bridge();
    tools.set_results(vec![(true, "ok".into()), (false, "boom".into())]);

    let mut scope = scope_with(&tools, &sink);
    let code = r#"
        let a = if tools.ok(0) { 1 } else { 0 };
        let b = if tools.ok(1) { 1 } else { 0 };
        a * 10 + b
    "#;
    let v = run_int(&engine, &mut scope, code).unwrap();
    assert_eq!(v, 10, "第一个成功(1)、第二个失败(0) → 1*10+0");
}

#[test]
fn out_of_range_result_is_rejected() {
    let (engine, tools, sink) = engine_with_bridge();
    tools.set_results(vec![(true, "only".into())]);

    let mut scope = scope_with(&tools, &sink);
    let err = run_raw(&engine, &mut scope, r#"tools.result(5)"#).expect_err("越界索引必须报错");
    assert!(err.to_string().contains("索引越界"), "实际: {}", err);

    // 2026-12-13 审计：负索引旧实现被 `i.max(0)` 钳到第 0 个结果，
    // 静默返回错误数据而非报错。
    let neg = run_raw(&engine, &mut scope, "tools.result(-1)").expect_err("负索引必须报错");
    assert!(neg.to_string().contains("索引越界"), "实际: {}", neg);
}

// ============================================================================
// count()：已登记调用数
// ============================================================================

#[test]
fn count_reflects_recorded_calls() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);
    // 注意：两个 invoke 的**参数必须不同**。
    // v1.0.428 起 `(工具名, 参数)` 相同的调用会被去重（返回同一序号、只登记一次），
    // 所以「两次同参数的 invoke 应记 2 次」这条旧预期已经不成立（见下个测试）。
    let code = r#"
        tools.invoke("read_file", "{\"file_path\":\"a.txt\"}");
        tools.invoke("read_file", "{\"file_path\":\"b.txt\"}");
        tools.count()
    "#;
    let v = run_int(&engine, &mut scope, code).unwrap();
    assert_eq!(v, 2);
}

// ============================================================================
// v1.0.428：同参去重 —— 多趟求值能成立的前提
// ============================================================================

/// 重放同一句 `tools.invoke` 时必须返回**同一个序号**且**不产生第二次调用**
///
/// # 为什么这条性质致命
///
/// 多趟求值会把同一段脚本反复重放。若去重失效，重放时那句 `invoke` 会再次登记
/// 一个新调用 —— 于是 `take_calls()` 永不为空，宿主的多趟循环**没有停机条件**，
/// 工具被重复执行、结果序号不断后移。这是「脚本层自动分页」能否成立的根。
#[test]
fn identical_invokes_are_deduplicated() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);
    let code = r#"
        let a = tools.invoke("read_file", "{\"file_path\":\"same.txt\"}");
        let b = tools.invoke("read_file", "{\"file_path\":\"same.txt\"}");
        [a, b, tools.count()]
    "#;
    let v = run_raw(&engine, &mut scope, code).expect("不应报错");
    let arr = v
        .clone()
        .try_cast::<rhai::Array>()
        .unwrap_or_else(|| panic!("返回应为数组，实际: {:?}", v));

    let a = arr[0].clone().try_cast::<i64>().expect("第 1 项应为整数");
    let b = arr[1].clone().try_cast::<i64>().expect("第 2 项应为整数");
    let cnt = arr[2].clone().try_cast::<i64>().expect("第 3 项应为整数");

    assert_eq!(a, b, "同参数 invoke 必须返回同一序号");
    assert_eq!(cnt, 1, "同参数 invoke 只能登记一次，实际 {}", cnt);
}

/// JSON 对象的**键顺序不同**仍应视为同一个调用
///
/// `{"a":1,"b":2}` 与 `{"b":2,"a":1}` 在 JSON 语义上等价；
/// 若不规范化就当两个调用，模型稍微换个书写顺序就会触发重复执行。
#[test]
fn dedup_ignores_json_key_order() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);
    let code = r#"
        let a = tools.invoke("read_file", "{\"p\":\"x\",\"n\":1}");
        let b = tools.invoke("read_file", "{\"n\":1,\"p\":\"x\"}");
        [a, b, tools.count()]
    "#;
    let v = run_raw(&engine, &mut scope, code).expect("不应报错");
    let arr = v.clone().try_cast::<rhai::Array>().expect("返回应为数组");
    assert_eq!(
        arr[0].clone().try_cast::<i64>().unwrap(),
        arr[1].clone().try_cast::<i64>().unwrap(),
        "键顺序不同不影响同一调用判定"
    );
    assert_eq!(
        arr[2].clone().try_cast::<i64>().unwrap(),
        1,
        "键顺序不同时仍只登记一次"
    );
}

/// 不同工具名即使参数相同，也必须是两个不同的调用
#[test]
fn different_tool_names_are_not_deduplicated() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);
    let code = r#"
        tools.invoke("read_file", "{}");
        tools.invoke("list_directory", "{}");
        tools.count()
    "#;
    let v = run_int(&engine, &mut scope, code).unwrap();
    assert_eq!(v, 2);
}

// ============================================================================
// text() 输出收集
// ============================================================================

#[test]
fn text_appends_to_sink() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);

    // rhai 要求显式写接收者（实测结论，见 register_output_api 文档）
    let code = r#"
        sink.text("第一行");
        sink.text_line("第二行");
        sink.text(42);
    "#;
    let _ = run_raw(&engine, &mut scope, code).unwrap();

    assert_eq!(sink.snapshot(), "第一行第二行\n42");
}

#[test]
fn text_line_appends_newline() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);
    let _ = run_raw(
        &engine,
        &mut scope,
        r#"sink.text_line("a"); sink.text_line("b");"#,
    )
    .unwrap();
    assert_eq!(sink.snapshot(), "a\nb\n");
}

// ============================================================================
// 参数校验
// ============================================================================

#[test]
fn invalid_json_args_is_rejected_at_script_time() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);

    let err = run_raw(
        &engine,
        &mut scope,
        r#"tools.invoke("read_file", "not json")"#,
    )
    .expect_err("非法 JSON 参数必须在脚本内就报错");
    assert!(err.to_string().contains("合法 JSON"), "实际: {}", err);
    // 失败的登记不应留下痕迹
    assert!(tools.take_calls().is_empty());
}

// ============================================================================
// 工具白名单：脚本不得看到隐藏工具与不存在的工具
// ============================================================================

#[test]
fn allowed_tool_passes_whitelist() {
    let ex = make_executor();
    assert!(is_tool_allowed(&ex, "read_file"));
    assert!(is_tool_allowed(&ex, "run_command"));
}

#[test]
fn hidden_tool_is_rejected_by_whitelist() {
    let ex = make_executor();
    assert!(
        !is_tool_allowed(&ex, "legacy_tool"),
        "hidden_from_llm 的工具不得被脚本调用 —— 那会绕过「模型看不到」的设计"
    );
}

#[test]
fn nonexistent_tool_is_rejected() {
    let ex = make_executor();
    assert!(
        !is_tool_allowed(&ex, "no_such_tool"),
        "不存在的工具必须被拒（否则可探测内部工具名）"
    );
    assert!(!is_tool_allowed(&ex, ""));
}

// ============================================================================
// v1.0.437：子代理隔离（权限提升修复）
//
// 背景：`is_tool_allowed` 原先只查「全局注册表 + hidden_from_llm」，
// **不查**子代理的 allowed_tools。只读（explore）子代理能借
// `tools.invoke("write_file", ...)` 越权写入 —— 绕过子代理隔离，
// 属于权限提升漏洞。
//
// 现改为两道判据：全局可见 **且** 在本次调用的白名单作用域内（若指定）。
// 白名单由 `with_caller_allowlist` 随调用作用域传入，不再是共享 ToolContext
// 上的字段——并行子代理共享同一个 Arc<ToolExecutor>，共享字段会互相覆盖。
// ============================================================================

#[tokio::test]
async fn caller_allowlist_blocks_tools_outside_subagent_scope() {
    // 用生产注册表（ToolRegistry::default() 已内置全部内置工具），
    // 确保 write_file 等工具**确实存在于注册表** —— 否则「被拒」可能只是
    // 因为工具不存在，测不出白名单是否真的生效。
    let registry = Arc::new(ToolRegistry::default());
    assert!(
        registry.get("write_file").is_some(),
        "前提：write_file 应在生产注册表中"
    );
    let ex = Arc::new(ToolExecutor::new(registry, Default::default()));

    // 模拟 explore 子代理：只给只读工具
    with_caller_allowlist(
        Some(vec!["read_file".to_string(), "search_files".to_string()]),
        async {
            assert!(
                is_tool_allowed(&ex, "read_file"),
                "白名单内的只读工具应放行"
            );
            assert!(
                !is_tool_allowed(&ex, "write_file"),
                "只读子代理不得借 script 调 write_file（v1.0.437 权限提升修复）"
            );
            assert!(
                !is_tool_allowed(&ex, "run_command"),
                "只读子代理不得借 script 调 run_command"
            );
            assert!(
                !is_tool_allowed(&ex, "edit_file"),
                "只读子代理不得借 script 调 edit_file"
            );
        },
    )
    .await;
}

#[tokio::test]
async fn caller_allowlist_none_means_unrestricted() {
    // 主代理场景：不在任何白名单作用域内 → 仅按全局注册表判定。
    // 注意本文件的 make_executor 只注册了 read_file / run_command / legacy_tool，
    // 故断言用这两个真实存在的工具。
    let ex = make_executor();
    assert!(is_tool_allowed(&ex, "read_file"));
    assert!(
        is_tool_allowed(&ex, "run_command"),
        "未指定白名单时不应额外收窄（原语义：主代理可用全部工具）"
    );

    // 通用子代理场景：allowed_tools = None → 显式传 None，同样不收窄。
    // 旧实现在这里会错误地收窄成「只有黑板两个工具」（判空判的是追加后的列表）。
    with_caller_allowlist(None, async {
        assert!(is_tool_allowed(&ex, "read_file"));
        assert!(
            is_tool_allowed(&ex, "run_command"),
            "allowed_tools=None 的通用子代理不得被收窄"
        );
    })
    .await;
}

#[tokio::test]
async fn caller_allowlist_still_respects_hidden_tools() {
    // 双道判据是「与」关系：即便在调用方白名单里，hidden 工具仍必须被拒
    let ex = make_executor();
    with_caller_allowlist(
        Some(vec!["legacy_tool".to_string(), "read_file".to_string()]),
        async {
            assert!(
                !is_tool_allowed(&ex, "legacy_tool"),
                "调用方白名单不能把 hidden 工具「洗白」"
            );
            assert!(is_tool_allowed(&ex, "read_file"));
        },
    )
    .await;
}

/// 白名单必须随调用作用域生灭，**不得残留**
///
/// 旧实现写共享 `ToolContext` 且全仓无复位点：子代理跑完一次 script 之后，
/// 主代理后续的脚本会被那份残留白名单静默收窄。
#[tokio::test]
async fn caller_allowlist_does_not_leak_out_of_its_scope() {
    let ex = make_executor();
    with_caller_allowlist(Some(vec!["read_file".to_string()]), async {
        assert!(!is_tool_allowed(&ex, "run_command"));
    })
    .await;
    assert!(
        is_tool_allowed(&ex, "run_command"),
        "作用域结束后白名单必须失效，否则主代理后续脚本被静默收窄"
    );
}

/// 并行子代理各自持有白名单，互不覆盖
///
/// 旧实现：并行 worker 共享同一个 `Arc<ToolExecutor>`，白名单是 context 上的
/// 一个 `Arc<RwLock<Option<Vec<String>>>>`。只读子代理写入 Some(list) 后，
/// 通用子代理写入 None 会把它冲掉 —— v1.0.437 的隔离在并发下失效。
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_callers_do_not_share_one_allowlist() {
    let ex = Arc::new(ToolExecutor::new(
        Arc::new(ToolRegistry::default()),
        Default::default(),
    ));

    let readonly_ex = ex.clone();
    let readonly = tokio::spawn(async move {
        with_caller_allowlist(Some(vec!["read_file".to_string()]), async {
            for _ in 0..50 {
                tokio::task::yield_now().await;
                assert!(
                    !is_tool_allowed(&readonly_ex, "write_file"),
                    "只读子代理的隔离不得被兄弟代理覆盖"
                );
            }
        })
        .await;
    });

    let general_ex = ex.clone();
    let general = tokio::spawn(async move {
        with_caller_allowlist(None, async {
            for _ in 0..50 {
                tokio::task::yield_now().await;
                assert!(
                    is_tool_allowed(&general_ex, "write_file"),
                    "通用子代理不该被兄弟代理的白名单收窄"
                );
            }
        })
        .await;
    });

    readonly.await.unwrap();
    general.await.unwrap();
}

// ============================================================================
// 输出截断
// ============================================================================

#[test]
fn tool_output_truncation_preserves_chinese_boundary() {
    let limits = ScriptLimits {
        max_string_size: 101, // 奇数，落在中国字中间
        ..Default::default()
    };
    let raw = "中".repeat(200);
    let out = to_outcome_raw(&raw, &limits);
    assert!(out.truncated);
    // 关键：不能切出非法 UTF-8
    assert!(std::str::from_utf8(out.full.as_bytes()).is_ok());
    assert!(out.full.contains("已截断"));
}

#[test]
fn tool_output_within_limit_passes_through() {
    let limits = ScriptLimits::default();
    let out = to_outcome_raw("短输出", &limits);
    assert_eq!(out.full, "短输出");
    assert!(!out.truncated);
}

#[test]
fn empty_tool_output_is_handled() {
    let limits = ScriptLimits::default();
    let out = to_outcome_raw("", &limits);
    assert_eq!(out.full, "");
    assert!(!out.truncated);
}

// ============================================================================
// 端到端：完整两阶段流程（script 工具的核心价值场景）
// ============================================================================

#[test]
fn full_two_phase_flow_with_filtering() {
    let (engine, tools, sink) = engine_with_bridge();

    // ── 第一轮：登记 3 次调用 ──
    let mut scope1 = scope_with(&tools, &sink);
    let code1 = r#"
        tools.invoke("read_file", "{\"path\":\"a\"}");
        tools.invoke("read_file", "{\"path\":\"b\"}");
        tools.invoke("read_file", "{\"path\":\"c\"}");
    "#;
    let _ = run_raw(&engine, &mut scope1, code1).unwrap();
    assert_eq!(tools.take_calls().len(), 3);

    // ── 宿主执行工具，回填结果 ──
    tools.set_results(vec![
        (true, "重要：错误率上升".to_string()),
        (true, "次要：格式调整".to_string()),
        (true, "重要：性能退化".to_string()),
    ]);

    // ── 第二轮：脚本内过滤，只输出关心的 ──
    let mut scope2 = scope_with(&tools, &sink);
    let code2 = r#"
        let n = tools.result_count();
        for i in 0..n {
            let t = tools.result(i);
            if t.contains("重要") {
                sink.text_line(t);
            }
        }
    "#;
    let _ = run_raw(&engine, &mut scope2, code2).unwrap();

    let out = sink.snapshot();
    assert!(out.contains("错误率上升"), "实际: {}", out);
    assert!(out.contains("性能退化"), "实际: {}", out);
    assert!(
        !out.contains("次要"),
        "被过滤的内容不应出现在输出中，实际: {}",
        out
    );
}

#[test]
fn script_without_tool_calls_needs_only_one_pass() {
    // 纯计算脚本不应报错（宿主可只跑一轮）
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);

    let _ = run_raw(
        &engine,
        &mut scope,
        r#"let s = 0; for i in 0..10 { s += i; } sink.text(s);"#,
    )
    .unwrap();

    assert_eq!(sink.snapshot(), "45");
    assert!(tools.take_calls().is_empty(), "纯计算不应登记任何调用");
}

// ============================================================================
// 结构化结果 + 脚本内工具检索（v1.0.574）
// ============================================================================

fn sample_catalog() -> Vec<ToolCatalogEntry> {
    vec![
        ToolCatalogEntry {
            name: "file_read".to_string(),
            description: "读取项目内文件内容".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string" } }
            }),
        },
        ToolCatalogEntry {
            name: "file_write".to_string(),
            description: "写入文件内容".to_string(),
            parameters: serde_json::json!({ "type": "object" }),
        },
        ToolCatalogEntry {
            name: "run_command".to_string(),
            description: "执行 shell 命令".to_string(),
            parameters: serde_json::json!({ "type": "object" }),
        },
    ]
}

fn engine_with_catalog() -> (ScriptEngine, ScriptTools, OutputSink) {
    let (se, tools, sink) = engine_with_bridge();
    (se, tools.with_tool_catalog(sample_catalog()), sink)
}

#[test]
fn result_json_pending_is_safe_to_read() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);

    // 第一轮重放时结果必然未就绪；整段脚本要能跑完，字段访问不得让它中断。
    let v = run_raw(
        &engine,
        &mut scope,
        r#"let r = tools.result_json(0); sink.text(r.total);"#,
    );
    assert!(v.is_ok(), "未就绪时应返回可安全取字段的空对象: {v:?}");
}

#[test]
fn result_json_exposes_nested_json_fields() {
    let (engine, tools, sink) = engine_with_bridge();
    tools.set_results(vec![(
        true,
        r#"{"total":3,"items":[{"name":"alpha"},{"name":"beta"}]}"#.to_string(),
    )]);
    let mut scope = scope_with(&tools, &sink);

    let _ = run_raw(
        &engine,
        &mut scope,
        r#"let r = tools.result_json(0); sink.text(r.total); sink.text("|"); sink.text(r.items[1].name);"#,
    )
    .expect("JSON 结果应能按字段点取");

    assert_eq!(sink.snapshot(), "3|beta");
}

#[test]
fn result_json_accepts_top_level_array_and_scalars() {
    let (engine, tools, sink) = engine_with_bridge();
    tools.set_results(vec![(true, r#"[10, 20, 30]"#.to_string())]);
    let mut scope = scope_with(&tools, &sink);

    let _ = run_raw(
        &engine,
        &mut scope,
        r#"let r = tools.result_json(0); sink.text(r[2]);"#,
    )
    .expect("顶层数组也应还原为 rhai Array");
    assert_eq!(sink.snapshot(), "30");
}

#[test]
fn result_json_rejects_plain_text_with_actionable_hint() {
    let (engine, tools, sink) = engine_with_bridge();
    tools.set_results(vec![(true, "就是一段纯文本".to_string())]);
    let mut scope = scope_with(&tools, &sink);

    let err = run_raw(&engine, &mut scope, "tools.result_json(0)")
        .expect_err("非 JSON 结果不得静默变成空值");
    let msg = err.to_string();
    assert!(
        msg.contains("tools.result(0)"),
        "错误信息要给出替代 API: {msg}"
    );
}

#[test]
fn result_json_out_of_range_is_rejected() {
    let (engine, tools, sink) = engine_with_bridge();
    tools.set_results(vec![(true, "{}".to_string())]);
    let mut scope = scope_with(&tools, &sink);
    let err = run_raw(&engine, &mut scope, "tools.result_json(7)").unwrap_err();
    assert!(err.to_string().contains("索引越界"), "实际: {err}");

    // 2026-12-13 审计：负索引同样不得静默返回第 0 个结果。
    let neg = run_raw(&engine, &mut scope, "tools.result_json(-1)").unwrap_err();
    assert!(neg.to_string().contains("索引越界"), "实际: {neg}");
}

#[test]
fn search_ranks_name_matches_and_honors_limit() {
    let (engine, tools, sink) = engine_with_catalog();
    let mut scope = scope_with(&tools, &sink);

    let _ = run_raw(
        &engine,
        &mut scope,
        r#"
            let hits = tools.search("file", 2);
            sink.text(hits.len()); sink.text("|");
            sink.text(hits[0].name); sink.text("|"); sink.text(hits[1].name);
        "#,
    )
    .expect("检索应可执行");

    assert_eq!(sink.snapshot(), "2|file_read|file_write");
    assert!(
        tools.take_calls().is_empty(),
        "search 是纯查询，不得登记任何工具调用"
    );
}

#[test]
fn search_without_catalog_fails_loudly() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);
    let err = run_raw(&engine, &mut scope, r#"tools.search("file", 3)"#).unwrap_err();
    assert!(
        err.to_string().contains("工具目录未装配"),
        "静默返回空目录会让模型误判: {err}"
    );
}

#[test]
fn search_empty_query_returns_empty_without_error() {
    let (engine, tools, sink) = engine_with_catalog();
    let mut scope = scope_with(&tools, &sink);
    let _ = run_raw(
        &engine,
        &mut scope,
        r#"sink.text(tools.search("  ", 5).len());"#,
    )
    .unwrap();
    assert_eq!(sink.snapshot(), "0");
}

#[test]
fn describe_returns_schema_and_unknown_is_empty() {
    let (engine, tools, sink) = engine_with_catalog();
    let mut scope = scope_with(&tools, &sink);

    let _ = run_raw(
        &engine,
        &mut scope,
        r#"
            let d = tools.describe("file_read");
            sink.text(d.parameters["type"]); sink.text("|");
            sink.text(d.parameters["properties"]["path"]["type"]); sink.text("|");
            sink.text(tools.describe("does_not_exist").len());
        "#,
    )
    .expect("describe 应返回可点取的参数 schema");

    assert_eq!(sink.snapshot(), "object|string|0");
}

// ============================================================================
// 工具名容错解析 + describe declaration（v1.0.645，对齐 pi codemode）
// ============================================================================

#[test]
fn invoke_resolves_case_and_punctuation_to_canonical_name() {
    let (engine, tools, sink) = engine_with_catalog();
    let mut scope = scope_with(&tools, &sink);
    let _ = run_raw(
        &engine,
        &mut scope,
        r#"tools.invoke("File-Read", "{\"path\":\"a.txt\"}")"#,
    )
    .unwrap();

    let calls = tools.take_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "file_read", "登记名应为目录中的规范名");
}

#[test]
fn same_args_dedupes_across_spellings() {
    let (engine, tools, sink) = engine_with_catalog();
    let mut scope = scope_with(&tools, &sink);
    let v = run_int(
        &engine,
        &mut scope,
        r#"
            let a = tools.invoke("file_read", "{\"path\":\"a.txt\"}");
            let b = tools.invoke("File-Read", "{\"path\":\"a.txt\"}");
            a * 10 + b
        "#,
    )
    .unwrap();

    assert_eq!(v, 0, "跨写法同参应返回同一序号");
    assert_eq!(tools.take_calls().len(), 1, "跨写法同参只能登记一次");
}

#[test]
fn ambiguous_normalized_name_is_left_as_written() {
    let (engine, tools, sink) = engine_with_bridge();
    let ambiguous = vec![
        ToolCatalogEntry {
            name: "a-b".to_string(),
            description: "dash".to_string(),
            parameters: serde_json::json!({"type":"object"}),
        },
        ToolCatalogEntry {
            name: "a_b".to_string(),
            description: "underscore".to_string(),
            parameters: serde_json::json!({"type":"object"}),
        },
    ];
    let tools = tools.with_tool_catalog(ambiguous);
    let mut scope = scope_with(&tools, &sink);

    let _ = run_raw(&engine, &mut scope, r#"tools.invoke("AB", "{}")"#).unwrap();
    let calls = tools.take_calls();
    assert_eq!(calls[0].name, "AB", "归一化命中多个时不得猜，保留原名");
}

#[test]
fn without_catalog_name_is_left_as_written() {
    let (engine, tools, sink) = engine_with_bridge();
    let mut scope = scope_with(&tools, &sink);

    let _ = run_raw(&engine, &mut scope, r#"tools.invoke("Read_File", "{}")"#).unwrap();
    assert_eq!(tools.take_calls()[0].name, "Read_File");
}

#[test]
fn describe_resolves_variant_and_exposes_declaration() {
    let (engine, tools, sink) = engine_with_catalog();
    let mut scope = scope_with(&tools, &sink);

    let _ = run_raw(
        &engine,
        &mut scope,
        r#"
            let d = tools.describe("File_Read");
            sink.text(d.name); sink.text("|");
            sink.text(d.declaration);
        "#,
    )
    .unwrap();

    assert_eq!(
        sink.snapshot(),
        "file_read|file_read(args: { path?: string; }): string;",
        "describe 应解析变体名并返回紧凑声明"
    );
}
