//! 宿主函数 `execute_script` 的端到端测试
//!
//! 重点验证：
//! 1. **两阶段流程真的能拿到真实工具结果**（不是只测登记）
//! 2. **白名单**——隐藏工具 / 不存在工具被拒
//! 3. **递归防护**——script 不能调 script
//! 4. **输出封顶**与**空输出**处理
//!
//! 【重要】本文件用 `#[tokio::test(flavor = "multi_thread")]`。
//!
//! ## 历史归因更正（勿回退）
//!
//! 本文件原注释写：必须用 multi_thread，否则 `execute_script` 回调
//! `ToolExecutor::execute` 时会 **STATUS_STACK_OVERFLOW**。
//!
//! **该归因是错的**。当时的崩溃实为 `resolve_path` 在 `working_dir` 退化为空时
//! 的**无限递归**（R13-DEEP-004）：它与本测试的 runtime flavor 无关，
//! 在 64MiB 线程上同样溢出，且 `execute` 入口深度计数显示只进入 1 次。
//! 根因已在 `executor::resolve_path` / `path_lexically_within` 处修复。
//!
//! multi_thread 保留是为了让 `run_pass` 里的 `spawn_blocking` 有独立 worker，
//! 与爆栈无关。另注：不要改用手建
//! `Builder::new_current_thread().build().block_on(..)` —— 与项目测试风格不一致。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use serde_json::json;

use super::host::{build_tool, execute_script, ScriptArgs};
use crate::error::ToolResult;
use crate::executor::ToolExecutor;
use crate::registry::ToolRegistry;
use crate::script::engine::ScriptLimits;
use crate::types::{Tool, ToolCategory, ToolContext, ToolExecutionResult, RiskLevel};

/// 构造 executor
///
/// # 两个关键点（均为实测踩坑，勿改）
///
/// ## 1. 必须用 `ToolRegistry::default()`，不能手工注册
/// 手工只注册 `read_file` 等少数工具时，脚本调用会走到缺少工具定义的分支。
/// 用真实注册表既贴近实际运行环境，也顺带覆盖了「`script` 自身在注册表中」
/// 这一真实场景。
///
/// ## 2. `ToolContext` 的 `working_dir` 必须是**真实存在的绝对目录**
///
/// 注意 `ToolExecutor::execute` **不使用**调用方传入的 `context`，
/// 而是用 `self.context`（`executor.rs:1595` `let context = self.context.clone();`）。
/// 所以 `run()` 里传给 `execute_script` 的 `ctx()` 对被调工具**无效** ——
/// 真正决定路径能否解析的是这里 `ToolExecutor::new` 的第二个参数。
///
/// 若此处用 `ToolContext::default()`（`working_dir == "."`），则：
/// - `normalize_path(".")` → 空路径；
/// - 读 `std::env::temp_dir()` 下的绝对路径会被判「不在项目根目录内」而拒绝。
///
/// 这正是修复前那批测试报 `绝对路径不在项目根目录内: ...（项目根目录: .）` 的原因。
fn make_executor() -> Arc<ToolExecutor> {
    let registry = Arc::new(ToolRegistry::default());

    // 追加一个测试专用工具 `legacy`：hidden_from_llm，脚本不得触及
    let mut hidden = Tool::new(
        "legacy",
        "已废弃",
        ToolCategory::Custom("test".to_string()),
        RiskLevel::Low,
    );
    hidden.hidden_from_llm = true;
    registry.register(hidden).expect("register hidden");

    Arc::new(ToolExecutor::new(registry, ctx()))
}

/// 测试用 ToolContext
///
/// 【重要】`working_dir` 用**真实存在的绝对目录**（系统临时目录）：
/// - 绝不能是 `"."`：`normalize_path(".")` 得空路径，会触发 `resolve_path`
///   无限递归（R13-DEEP-004，进程爆栈）；
/// - 必须是测试写文件的那个目录，否则 `read_file` 会以
///   「绝对路径不在项目根目录内」被拒。
///
/// 另注：本 context 只对 `execute_script` 自身有效；脚本内调用的工具走
/// `executor.context`（见 [`make_executor`] 的说明）。
fn ctx() -> ToolContext {
    let dir = std::env::temp_dir().to_string_lossy().to_string();
    ToolContext {
        working_dir: dir,
        skip_approval: true,
        timeout_ms: 5000,
        ..Default::default()
    }
}

/// 写临时文件并返回路径（用正斜杠，供 read_file 读取）
///
/// - 用全局自增计数器命名，避免内容长度相同导致多个测试写同一文件
/// - Windows 路径的反斜杠会被 rhai 当转义序列（`\U` → Invalid escape sequence），
///   故统一替换为正斜杠
fn write_temp(content: &str) -> String {
    use std::io::Write;
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);

    let mut p = std::env::temp_dir();
    p.push(format!("cncoder_script_t{}_{}.txt", std::process::id(), n));
    let mut f = std::fs::File::create(&p).expect("create temp");
    f.write_all(content.as_bytes()).expect("write temp");
    p.to_string_lossy().replace('\\', "/")
}

/// 构造 `tools.invoke("read_file", ...)` 的脚本片段
fn invoke_read(path: &str) -> String {
    format!(
        r#"tools.invoke("read_file", "{{\"path\":\"{}\"}}")"#,
        path
    )
}

async fn run(code: &str) -> ToolResult<ToolExecutionResult> {
    let ex = make_executor();
    // 全部 bind 为具名局部量：避免临时值（含 json! 构造）跨 .await 存活
    let args = json!({ "code": code });
    let context = ctx();
    // 加超时，卡住时能明确报出是「宿主实现」问题而非测试写法
    match tokio::time::timeout(
        std::time::Duration::from_secs(20),
        execute_script(&args, &context, &ex),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => panic!("execute_script 超时 20s —— 宿主实现可能存在死锁（脚本: {}）", code),
    }
}

async fn run_with(code: &str, extra: serde_json::Value) -> ToolResult<ToolExecutionResult> {
    let ex = make_executor();
    let mut args = json!({ "code": code });
    if let Some(o) = extra.as_object() {
        for (k, v) in o {
            args[k] = v.clone();
        }
    }
    execute_script(&args, &ctx(), &ex).await
}

// ============================================================================
// 参数解析
// ============================================================================

#[test]
fn missing_code_is_rejected() {
    let r = ScriptArgs::from_json(&json!({}));
    assert!(r.is_err(), "缺 code 应报错");
    assert!(r.unwrap_err().to_string().contains("code"));
}

#[test]
fn custom_limits_are_applied() {
    let args = ScriptArgs::from_json(&json!({
        "code": "sink.text(1);",
        "timeout_ms": 1234,
        "max_output_tokens": 5000,
    }))
    .unwrap();
    assert_eq!(args.limits.timeout_ms, 1234);
    // R13-DEP-002：预算过小会被钳到 MIN_OUTPUT_BUDGET_BYTES(256)，
    // 因为更小的值放不下「省略 N 字节」标记，finalize_output 只能退化截断。
    // 故此处用 5000 token（= 20000 字节，位于钳制区间之上）验证正常换算。
    assert_eq!(args.limits.max_output_bytes, 20000, "5000 token × 4 = 20000 字节");
}

/// R13-DEP-002：过小的输出预算被钳到下界，而非原样透传。
#[test]
fn tiny_output_budget_is_clamped_to_floor() {
    let args = ScriptArgs::from_json(&json!({
        "code": "sink.text(1);",
        "max_output_tokens": 1,   // → 4 字节，远小于标记长度
    }))
    .unwrap();
    assert_eq!(
        args.limits.max_output_bytes, 256,
        "极小预算应被钳到 256 字节（下界）"
    );
}

#[test]
fn default_limits_applied_when_absent() {
    let args = ScriptArgs::from_json(&json!({ "code": "sink.text(1);" })).unwrap();
    assert_eq!(args.limits.timeout_ms, ScriptLimits::default().timeout_ms);
    assert_eq!(
        args.limits.max_output_bytes,
        ScriptLimits::default().max_output_bytes
    );
}

// ============================================================================
// 基本执行
// ============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn pure_computation_script_works() {
    let r = run(r#"let s = 0; for i in 0..10 { s += i; } sink.text(s);"#)
        .await
        .unwrap();
    assert!(r.success, "错误: {:?}", r.error);
    assert_eq!(r.content.unwrap(), "45");
}

#[tokio::test(flavor = "multi_thread")]
async fn syntax_error_is_reported_as_tool_failure() {
    // 编译失败属「工具执行失败」，故返回 Ok(failure) 而非 Err
    let r = run("let x = ;;;").await.unwrap();
    assert!(!r.success, "语法错误应返回 failure");
    assert!(r.error.unwrap().contains("编译失败"));
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_output_is_reported_with_hint() {
    let r = run("let x = 1;").await.unwrap();
    assert!(!r.success, "无输出应返回 failure");
    let err = r.error.unwrap();
    assert!(
        err.contains("sink.text"),
        "错误应提示用 sink.text，实际: {}",
        err
    );
}

// ============================================================================
// 两阶段：真实工具调用
// ============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn single_tool_call_round_trip() {
    let path = write_temp("hello single");
    let code = format!(
        "let i = {}; sink.text(tools.result(i));",
        invoke_read(&path)
    );
    let r = run(&code).await.unwrap();
    assert!(r.success, "实际错误: {:?}", r.error);
    assert!(
        r.content.unwrap().contains("hello single"),
        "应读到文件内容"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn multiple_calls_are_all_executed() {
    let p1 = write_temp("marker-AAA");
    let p2 = write_temp("marker-BBB");
    let p3 = write_temp("marker-CCC");
    let code = format!(
        r#"
        let a = {a};
        let b = {b};
        let c = {c};
        sink.text(tools.result(a));
        sink.text(tools.result(b));
        sink.text(tools.result(c));
        "#,
        a = invoke_read(&p1),
        b = invoke_read(&p2),
        c = invoke_read(&p3),
    );
    let r = run(&code).await.unwrap();
    assert!(r.success, "实际错误: {:?}", r.error);
    let out = r.content.unwrap();
    for m in ["marker-AAA", "marker-BBB", "marker-CCC"] {
        assert!(out.contains(m), "结果应含 {}，实际: {}", m, out);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn results_can_be_filtered_in_script() {
    // 这是 script 工具的核心价值：沙箱内过滤，只让摘要进模型
    let pa = write_temp("重要：错误率上升");
    let pb = write_temp("次要：格式调整");
    let code = format!(
        r#"
        let a = {a};
        let b = {b};
        if tools.result(a).contains("重要") {{ sink.text_line(tools.result(a)); }}
        if tools.result(b).contains("重要") {{ sink.text_line(tools.result(b)); }}
        "#,
        a = invoke_read(&pa),
        b = invoke_read(&pb),
    );
    let r = run(&code).await.unwrap();
    assert!(r.success, "实际错误: {:?}", r.error);
    let out = r.content.unwrap();
    assert!(out.contains("错误率上升"), "实际: {}", out);
    assert!(!out.contains("格式调整"), "被过滤内容不应出现，实际: {}", out);
}

#[tokio::test(flavor = "multi_thread")]
async fn ok_reflects_tool_success() {
    // 读不存在的文件 → 工具失败 → tools.ok 应为 false
    let code = r#"
        let i = tools.invoke("read_file", "{\"path\":\"/definitely/not/exists_zzz.txt\"}");
        if tools.ok(i) { sink.text("OK"); } else { sink.text("FAILED"); }
    "#;
    let r = run(code).await.unwrap();
    assert!(r.success, "脚本本身应成功，实际: {:?}", r.error);
    assert_eq!(r.content.unwrap(), "FAILED");
}

/// 回归：两轮求值**不得**把输出累积两次。
///
/// 第一轮 `results` 尚未就绪（`tools.result` 返回空串、`tools.ok` 返回 false），
/// 其输出是「假的」。若两轮共用一个 `OutputSink`，模型会看到同一段内容
/// 出现两次 —— 实测本用例曾得到 `"FAILEDFAILED"` 而非 `"FAILED"`。
///
/// 修法：第一轮与第二轮各用独立 sink，只把**第二轮**的输出交给模型。
#[tokio::test(flavor = "multi_thread")]
async fn output_is_not_duplicated_across_two_passes() {
    // 无分支的纯输出：若两轮共用 sink，必然出现两遍
    let code = r#"
        let i = tools.invoke("read_file", "{\"path\":\"/definitely/not/exists_zzz.txt\"}");
        sink.text("MARKER-ONCE");
    "#;
    let r = run(code).await.unwrap();
    assert!(r.success, "脚本本身应成功，实际: {:?}", r.error);
    let out = r.content.unwrap();
    assert_eq!(
        out.matches("MARKER-ONCE").count(),
        1,
        "输出只应出现一次（两轮不得累积），实际: {:?}",
        out
    );
}

// ============================================================================
// 白名单与递归防护
// ============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn hidden_tool_is_refused_with_message() {
    let code = r#"
        let i = tools.invoke("legacy", "{}");
        sink.text(tools.result(i));
    "#;
    let r = run(code).await.unwrap();
    assert!(r.success, "脚本本身应成功");
    let out = r.content.unwrap();
    assert!(
        out.contains("不可用"),
        "隐藏工具应被拒并说明原因，实际: {}",
        out
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nonexistent_tool_is_refused() {
    let code = r#"
        let i = tools.invoke("no_such_tool", "{}");
        sink.text(tools.result(i));
    "#;
    let r = run(code).await.unwrap();
    assert!(r.success, "脚本本身应成功");
    assert!(r.content.unwrap().contains("不可用"));
}

#[tokio::test(flavor = "multi_thread")]
async fn script_cannot_recurse_into_itself() {
    // 递归防护：script 调 script 必须被拒，否则可无限套娃绕过资源上限
    let code = r#"
        let i = tools.invoke("script", "{\"code\":\"sink.text(1);\"}");
        sink.text(tools.result(i));
    "#;
    let r = run(code).await.unwrap();
    assert!(r.success, "脚本本身应成功");
    let out = r.content.unwrap();
    assert!(
        out.contains("递归") || out.contains("不可用"),
        "script 自调用应被拒，实际: {}",
        out
    );
}

// ============================================================================
// 输出封顶
// ============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn oversized_output_is_truncated_with_budget_arg() {
    // max_output_tokens=20 → 80 字节预算；生成远超此长度的输出
    let code = r#"
        let s = "";
        for i in 0..200 { s += "中文内容"; }
        sink.text(s);
    "#;
    let r = run_with(code, json!({ "max_output_tokens": 20 }))
        .await
        .unwrap();
    assert!(r.success, "实际错误: {:?}", r.error);
    let out = r.content.unwrap();
    assert!(
        out.len() < 400,
        "输出应被截断到接近预算，实际 {} 字节",
        out.len()
    );
    assert!(
        out.contains("省略"),
        "应包含省略标记，实际前 80 字节: {}",
        &out[..out.len().min(80)]
    );
    assert_eq!(r.metadata.get("truncated"), Some(&"true".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn output_within_budget_is_not_marked_truncated() {
    let r = run(r#"sink.text("短");"#).await.unwrap();
    assert!(!r.metadata.contains_key("truncated"));
}

// ============================================================================
// 工具定义
// ============================================================================

#[test]
fn build_tool_has_valid_schema() {
    let tool = build_tool();
    assert_eq!(tool.name, "script");
    assert_eq!(
        tool.parameters["required"][0], "code",
        "code 必须是必需参数"
    );
    assert!(tool.parameters["properties"]["code"].is_object());
    assert!(tool.requires_approval, "能调其他工具，必须需审批");
    assert!(
        !tool.parallelizable,
        "脚本内已可顺序登记多次，无需外层并发"
    );
}

#[test]
fn build_tool_documents_api_for_model() {
    let tool = build_tool();
    let desc = tool.parameters["properties"]["code"]["description"]
        .as_str()
        .unwrap_or_default();
    for api in ["tools.invoke", "tools.result", "tools.ok", "sink.text"] {
        assert!(desc.contains(api), "描述应包含 {}，实际: {}", api, desc);
    }
    assert!(
        desc.contains("sink. 前缀"),
        "描述应说明 sink. 前缀要求，实际: {}",
        desc
    );
}

#[test]
fn build_tool_has_usage_guidelines() {
    let tool = build_tool();
    assert!(!tool.usage_guidelines.is_empty());
    let joined = tool.usage_guidelines.join(" | ");
    assert!(joined.contains("第二轮"), "应说明两阶段语义");
    assert!(joined.contains("sink.text"), "应说明输出写法");
}

#[test]
fn system_prompt_snippet_present() {
    assert!(build_tool().system_prompt_snippet.is_some());
}

// ============================================================================
// 回归：模型可控参数不得导致 panic / 失控（R13-DEP-002 / R13-DEP-003）
// ============================================================================

/// R13-DEP-002：`max_output_tokens` 与 `timeout_ms` 由模型自由填写，
/// 旧实现 `t * 4` 会溢出 panic，且预算过小会让 finalize_output 下溢 panic。
/// 此处覆盖边界值：0 / 1 / 极小 / 极大 / u64::MAX。
#[test]
fn hostile_output_and_timeout_args_do_not_panic() {
    for tokens in [0u64, 1, 2, 63, 64, u64::MAX / 4, u64::MAX] {
        for tmo in [0u64, 1, 99, 100, u64::MAX] {
            let args = json!({
                "code": "sink.text(\"x\");",
                "max_output_tokens": tokens,
                "timeout_ms": tmo,
            });
            // 关键：解析不得 panic
            let parsed = ScriptArgs::from_json(&args);
            assert!(
                parsed.is_ok(),
                "tokens={} tmo={} 解析应成功",
                tokens,
                tmo
            );
            let p = parsed.unwrap();
            // 预算须落在合理区间（既不为 0，也不大到荒谬）
            assert!(
                p.limits.max_output_bytes >= 256,
                "tokens={} 预算被钳到过小: {}",
                tokens,
                p.limits.max_output_bytes
            );
            assert!(
                p.limits.timeout_ms >= 100 && p.limits.timeout_ms <= 600_000,
                "tmo={} 超时被钳到越界值: {}",
                tmo,
                p.limits.timeout_ms
            );
        }
    }
}

/// R13-DEP-002 端到端：极小输出预算必须「安全降级」而非崩溃。
#[tokio::test(flavor = "multi_thread")]
async fn tiny_output_budget_degrades_instead_of_crashing() {
    // 触发截断路径（输出远大于预算）。用 rhai 确实支持的循环拼接，
    // 不用 String::repeat（rhai 未注册该方法，会报 Function not found）。
    let code = r#"
        let s = "";
        for i in 0..200 { s += "0123456789abcdefghij"; }
        sink.text(s);
    "#;
    let r = run_with(code, json!({ "max_output_tokens": 1 })).await;
    // 允许「成功但被截断」或「返回 failure」，但绝不能 panic / 整进程崩
    match r {
        Ok(res) => {
            assert!(res.success, "应成功返回（截断后）: {:?}", res.error);
            assert!(
                res.content.as_ref().map(|c| c.len()).unwrap_or(0) < 4096,
                "输出应被压到预算附近"
            );
        }
        Err(e) => panic!("不应返回 Err: {}", e),
    }
}

/// R13-DEP-003：看门狗存在性验证（超时后必须返回错误而非无限等待）。
///
/// 构造一个「必然超时」的脚本：极短 timeout_ms + 较大的循环量。
/// 看门狗预算 = timeout + 1s，故应在 2s 内得到结果（成功或超时错误），
/// 关键是**不挂死**。
#[tokio::test(flavor = "multi_thread")]
async fn watchdog_prevents_indefinite_block() {
    use std::time::Instant;
    let code = r#"
        let s = 0;
        for i in 0..100000000 { s += i; }
        sink.text(s);
    "#;
    let start = Instant::now();
    let r = run_with(code, json!({ "timeout_ms": 100 })).await;
    let elapsed = start.elapsed();

    // 无论成功还是失败都必须在有限时间内返回
    assert!(
        elapsed < std::time::Duration::from_secs(20),
        "script 未被看门狗中止，耗时 {:?} —— 存在挂死风险",
        elapsed
    );
    let _ = r;
}

// ============================================================================
// R13-DEP-004：script 必须真的注册进默认注册表
// ============================================================================

/// 回归：`script` 曾被误注册到 `register_subagent_tools`（依赖 GUI 注入、
/// CLI/server 永不调用），导致**代码已写、测试全绿、实际从未注册**。
/// `cncoder_tools tools` 只显示 13 个工具，却无人察觉。
///
/// 本测试锁定「默认注册表里必须有 script」。
#[test]
fn script_tool_is_registered_in_default_registry() {
    let r = crate::registry::ToolRegistry::default();
    assert!(
        r.contains("script"),
        "script 工具必须在默认注册表中；实际工具数 = {}，列表 = {:?}",
        r.names().len(),
        r.names()
    );
}

/// 配套：确认 script 定义本身可用（避免"注册了但定义残缺"）。
#[test]
fn script_tool_definition_is_complete() {
    let t = build_tool();
    assert_eq!(t.name, "script");
    assert!(
        t.parameters["properties"]["code"].is_object(),
        "schema 必须含 code 参数"
    );
    assert!(!t.hidden_from_llm, "script 应对模型可见");
    assert!(t.requires_approval, "能调其他工具，必须需审批");
}
