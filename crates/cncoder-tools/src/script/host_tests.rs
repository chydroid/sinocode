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

/// 构造 `tools.invoke("write_file", ...)` 的脚本片段
fn invoke_write(path: &str, content: &str) -> String {
    format!(
        r#"tools.invoke("write_file", "{{\"file_path\":\"{}\",\"content\":\"{}\"}}")"#,
        path, content
    )
}

/// 构造 `tools.invoke("run_command", ...)` 的脚本片段
///
/// # 三个坑（都实测踩过）
///
/// 1. `tools.invoke` 的第二个参数必须是 **JSON 对象**，不是裸命令字符串。
///    传 `ping -n 3 x` 会报 `expected value at line 1 column 1`（serde_json 失败）。
/// 2. JSON 里的 `"` 必须转义成 `\"` 才能放进 rhai 字符串字面量，
///    否则脚本**编译**失败（`Expecting ',' to separate the arguments`）。
/// 3. **不要**把 `{`/`}` 转义成 `{{`/`}}` —— 那只对 `format!` 的模板有效。
///    本函数自己就用 `format!`，但花括号在**参数位置**（不在模板里），
///    多转义会产出 `{{"command":...}}`，rhai 解析后传给 serde_json 时
///    报 `key must be a string at line 1 column 2`。
fn invoke_run_command(command: &str) -> String {
    let json = serde_json::json!({ "command": command }).to_string();
    let escaped = json.replace('"', "\\\"");
    format!(r#"tools.invoke("run_command", "{}")"#, escaped)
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

/// 在**同一个 executor** 上连续跑多次脚本（测跨调用持久化）
///
/// # 为什么不能用 `run` / `run_with`
///
/// 那两个每次都 `make_executor()` 新建实例，而 `store` 挂在 executor 上，
/// 故它们只能测「单次调用内」的行为。跨调用语义必须复用同一实例。
///
/// 另注：`store` 的写入仅在脚本**成功**时提交，故第一个脚本必须产出输出
/// （否则会走「无输出 → 失败」路径，写入被丢弃）。
async fn run_reusing(ex: &Arc<ToolExecutor>, code: &str) -> ToolResult<ToolExecutionResult> {
    let args = json!({ "code": code });
    match tokio::time::timeout(
        std::time::Duration::from_secs(20),
        execute_script(&args, &ctx(), ex),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => panic!("execute_script 超时 20s（脚本: {}）", code),
    }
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
    // v1.0.428：两阶段已升级为「多趟」，措辞随之改变 ——
    // 关键信息是「结果不是立刻可读，但脚本会自动继续」，而不是「只有第二轮」。
    assert!(
        joined.contains("该轮工具执行完") && joined.contains("下一轮"),
        "应说明结果就绪时机与自动续轮语义，实际: {}",
        joined
    );
    assert!(joined.contains("sink.text"), "应说明输出写法");
    // 自动分页是本轮的核心能力，必须在描述里可被发现
    assert!(
        joined.contains("read_all"),
        "应说明 tools.read_all 可自动翻页读完整文件，实际: {}",
        joined
    );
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

// ============================================================================
/// R13-DEP-005 回归：总预算必须覆盖**工具执行**段，不只是脚本求值。
///
/// # 工具选型：预算测试必须用**串行**工具（`run_command`）
///
/// 这与并发测试的选型恰好相反，理由是两种机制各自的触发条件不同：
///
/// | 测试 | 目标机制 | 需要什么 | 用什么 |
/// |---|---|---|---|
/// | 并发测试 | 多个只读调用**同时**在飞 | `parallelizable=true` + 单次够慢 | `list_directory` 递归 |
/// | **本测试** | 总时长被 deadline 截断 | 单次**足够慢**，串行累加才超时 | `run_command` 睡眠 |
///
/// 踩过的坑：用 `list_directory` 时 4 个调用**并发**跑完（n=4，未触发预算），
/// 反证了并发确实生效，但也说明它测不到预算 —— 串行的 `run_command`
/// 才是预算的 correct 触发对象。
///
/// 断言只用**确定性信号**（`budget_exhausted` 标记 + 「未执行」占位），
/// 不用墙钟耗时 —— 后者在并发负载下会随机变红。
#[tokio::test(flavor = "multi_thread")]
async fn total_budget_covers_tool_execution() {
    // windows 用 `&`，unix 用 `;`：两者都是「顺序执行，不管前者结果」
    let seq_op = if cfg!(windows) { " & " } else { "; " };
    let sleep_cmd = if cfg!(windows) {
        "ping -n 3 127.0.0.1"
    } else {
        "sleep 1.2"
    };
    // 三次调用必须**互不相同**（v1.0.428 起同参数 `invoke` 会被去重，
    // 写三遍同一条命令将只得到一次调用，也就测不到「串行累加超时」）。
    // 故给每条命令追加一个仅用于区分参数的尾随 echo —— 不改变被测性质
    // （每条仍各跑约 3 次 ping 间隔 / 1.2 秒），只是让三者参数不同。
    let call0 = invoke_run_command(sleep_cmd);
    let call1 = invoke_run_command(&format!("{}{}echo 1", sleep_cmd, seq_op));
    let call2 = invoke_run_command(&format!("{}{}echo 2", sleep_cmd, seq_op));
    let code = format!(
        r#"
        let a = {c0};
        let b = {c1};
        let d = {c2};
        sink.text("r0=" + tools.result(0));
        sink.text("r1=" + tools.result(1));
        sink.text("r2=" + tools.result(2));
        "#,
        c0 = call0,
        c1 = call1,
        c2 = call2
    );

    // 预算取下界 100ms，远小于 3 × 1.2s 串行执行
    let r = run_with(&code, json!({ "timeout_ms": 100 })).await;
    let res = r.expect("不应返回 Err");

    assert!(
        res.metadata.contains_key("budget_exhausted"),
        "预算耗尽必须标记（否则模型会误以为结果完整）: metadata={:?}",
        res.metadata
    );

    // 【关键】被预算中止的调用会留下**占位结果**（含「未执行」），
    // 以保持 `tools.result(i)` 的索引与 `invoke` 序号对齐 ——
    // 不可丢弃，否则脚本读到的会是**错位的数据**。
    // 故此处断言的是「至少一个结果为占位」，而非 `result_count()` 变小。
    let out = res.content.unwrap_or_default();
    let cut = ["r0=", "r1=", "r2="]
        .iter()
        .filter(|k| {
            out.split(**k)
                .nth(1)
                .map(|seg| seg.contains("未执行"))
                .unwrap_or(false)
        })
        .count();
    assert!(
        cut > 0,
        "应有调用被预算中止（占位含「未执行」），实际无占位。输出: {}",
        &out[..out.len().min(400)]
    );
}

/// R13-DEP-005 回归：预算耗尽时，已完成的工具结果**仍须回填**给脚本。
///
/// 这是本修复的核心价值 —— 不是「超时即全丢」，而是「超时但保留成果」。
/// 用「1 个瞬时完成的 read_file + 3 个慢的串行命令」：
/// 第 0 个必定在预算内完成，后续被中止，脚本仍应读到第 0 个结果的内容。
#[tokio::test(flavor = "multi_thread")]
async fn completed_results_survive_budget_exhaustion() {
    let tmp = write_temp("survive probe");
    let sleep_cmd = if cfg!(windows) {
        "ping -n 3 127.0.0.1"
    } else {
        "sleep 1.2"
    };
    let code = format!(
        r#"
        let fast = {};
        let s1 = {c};
        let s2 = {c};
        let s3 = {c};
        let first = tools.result(0);
        sink.text("first=" + first);
        "#,
        invoke_read(&tmp),
        c = invoke_run_command(sleep_cmd)
    );

    // 预算足够第 0 个 read_file 完成（毫秒级），但不够跑完 3 × 1.2s
    let r = run_with(&code, json!({ "timeout_ms": 500 })).await;
    let res = r.expect("不应返回 Err");

    assert!(
        res.success,
        "预算耗尽也应产出输出（部分成果保留）: {:?}",
        res.error
    );
    let out = res.content.unwrap_or_default();
    assert!(
        out.contains("survive probe"),
        "预算耗尽时已完成的结果必须回填给脚本，实际输出: {}",
        out
    );
    assert!(
        res.metadata.contains_key("budget_exhausted"),
        "应标记预算耗尽: metadata={:?}",
        res.metadata
    );
}

// ============================================================================
// R13-DEP-006：递归深度计数
// ============================================================================

/// R13-DEP-006：script 不得递归调用自身（白名单层拒绝）
#[tokio::test(flavor = "multi_thread")]
async fn script_cannot_invoke_itself() {
    let code = r#"
        let inner = tools.invoke("script", "{\"code\":\"sink.text(1);\"}");
        sink.text("result=" + tools.result(0));
    "#;
    let r = run(code).await;
    let res = r.expect("不应返回 Err");
    assert!(res.success, "脚本本身应跑完，只是自调用被拒");
    let out = res.content.unwrap_or_default();
    assert!(
        out.contains("递归") || out.contains("不可用"),
        "应明确告知不支持递归，实际: {}",
        out
    );
}

/// R13-DEP-006 回归：深度计数器必须在脚本结束后归零（RAII 生效）。
///
/// 若 `Drop` 未生效（例如某条 return 路径漏掉），计数会只增不减，
/// 之后**所有** script 调用都会被误拒 —— 这是最难排查的故障模式。
#[tokio::test(flavor = "multi_thread")]
async fn depth_counter_returns_to_zero_after_each_call() {
    let ex = make_executor();

    // 连续多次调用，其中一次故意失败（走错误路径）
    let _ = run_reusing(&ex, r#"sink.text("ok1");"#).await;
    let _ = run_reusing(&ex, r#"sink.text("ok2");"#).await;
    // 语法错误 → 编译失败路径
    let _ = run_reusing(&ex, r#"this is not valid rhai (((""#).await;
    // 无输出 → 失败路径
    let _ = run_reusing(&ex, r#"let x = 1;"#).await;

    // 【关键】必须验证「后续调用仍然正常」—— 若深度计数只增不减，
    // 这一句会因超限而失败。这才是该测试真正要防的故障模式。
    let r = run_reusing(&ex, r#"sink.text("still_works");"#).await;
    let res = r.expect("不应返回 Err");
    assert!(
        res.success,
        "多次调用（含失败路径）后 script 必须仍可用 —— 深度计数可能只增不减: {:?}",
        res.error
    );
    assert!(res.content.unwrap_or_default().contains("still_works"));
}

/// R13-DEP-006 回归：嵌套被拒后 script 工具**仍必须可用**。
///
/// 若深度计数只增不减，一次被拒的嵌套就会让之后所有 script 调用被误拒 ——
/// 工具被永久禁用，且症状与「注册失败」（R13-DEP-004）极像：静默、能力消失。
#[tokio::test(flavor = "multi_thread")]
async fn depth_rejection_leaves_no_dirty_count() {
    let ex = make_executor();

    // 触发一次 script → script 的自调用（白名单层拒绝）
    let nested = r#"
        let i = tools.invoke("script", "{\"code\":\"sink.text(1);\"}");
        sink.text("r=" + tools.result(0));
    "#;
    let r = run_reusing(&ex, nested).await;
    let res = r.expect("不应返回 Err");
    assert!(res.success, "外层脚本本身应跑完: {:?}", res.error);
    let out = res.content.unwrap_or_default();
    assert!(
        out.contains("递归") || out.contains("不可用"),
        "嵌套调用应被明确拒绝，实际输出: {}",
        out
    );

    // 关键：被拒之后 script 必须照常工作
    let r2 = run_reusing(&ex, r#"sink.text("alive");"#).await;
    let res2 = r2.expect("不应返回 Err");
    assert!(
        res2.success,
        "嵌套被拒后 script 不得被连带禁用（深度计数可能只增不减）: {:?}",
        res2.error
    );
    assert!(res2.content.unwrap_or_default().contains("alive"));
}

/// R13-DEP-006 单元级：深度计数的 task-local 语义
///
/// 【为什么要有这个测试】前两个测试只能验证「工具仍可用」这个**间接**后果。
/// 本测试直接验证 task-local 的关键性质：**并发调用互不干扰** ——
/// 这正是从全局 `AtomicU32` 改为 task-local 的原因（全局版会让并发的
/// 16 个测试互相误判深度）。
///
/// 修复前：两个并发调用在入口处看到彼此的深度 → 全部被拒。
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_script_calls_do_not_share_depth() {
    let ex = Arc::clone(&make_executor());

    // 两个并发的 script 调用（都应成功）
    let (a, b) = tokio::join!(
        run_reusing(&ex, r#"sink.text("A");"#),
        run_reusing(&ex, r#"sink.text("B");"#)
    );

    let ra = a.expect("A 不应返回 Err");
    let rb = b.expect("B 不应返回 Err");
    assert!(
        ra.success && rb.success,
        "并发调用必须都成功（深度不得互相干扰）: A={:?} B={:?}",
        ra.error,
        rb.error
    );
    assert!(ra.content.unwrap_or_default().contains("A"));
    assert!(rb.content.unwrap_or_default().contains("B"));
}

// ============================================================================
// store / load 跨调用持久化
// ============================================================================

/// store 写入在成功时提交，并可被后续 script 调用读出
#[tokio::test(flavor = "multi_thread")]
async fn store_persists_across_calls_on_success() {
    let ex = make_executor();

    // 第一次调用：写入
    let r1 = run_reusing(
        &ex,
        r#"
        store.set("greeting", "hello");
        store.set("n", 42);
        sink.text("written");
        "#,
    )
    .await;
    let res1 = r1.expect("不应返回 Err");
    assert!(res1.success, "第一次调用应成功: {:?}", res1.error);

    // 第二次调用：读出（新建 executor 内的新视图，但同一 store）
    let r2 = run_reusing(
        &ex,
        r#"
        sink.text(store.load("greeting") + "/" + store.load("n").to_string());
        "#,
    )
    .await;
    let res2 = r2.expect("不应返回 Err");
    assert!(res2.success, "第二次调用应成功: {:?}", res2.error);
    let out = res2.content.unwrap_or_default();
    assert!(
        out.contains("hello") && out.contains("42"),
        "跨调用读不到 store，实际输出: {}",
        out
    );
}

/// 失败脚本的 store 写入必须丢弃（对齐 pi 的「仅成功时提交」）
#[tokio::test(flavor = "multi_thread")]
async fn store_writes_discarded_when_script_fails() {
    let ex = make_executor();

    // 写入了 store，但脚本**无输出** → 走失败路径
    let r = run_reusing(
        &ex,
        r#"
        store.set("should_not_persist", "dirty");
        let x = 1;   // 无 sink.text → 失败
        "#,
    )
    .await;
    let res = r.expect("不应返回 Err");
    assert!(!res.success, "无输出的脚本应失败");

    // 后续调用读不到脏数据
    let r2 = run_reusing(
        &ex,
        r#"
        let v = store.load("should_not_persist");
        sink.text("is_unit=" + (v == ()).to_string());
        "#,
    )
    .await;
    let res2 = r2.expect("不应返回 Err");
    let out = res2.content.unwrap_or_default();
    assert!(
        out.contains("is_unit=true"),
        "失败脚本的写入必须丢弃，实际输出: {}",
        out
    );
}

/// store 支持删除与键列举
#[tokio::test(flavor = "multi_thread")]
async fn store_remove_and_keys_work() {
    let ex = make_executor();

    let r1 = run_reusing(
        &ex,
        r#"
        store.set("a", 1);
        store.set("b", 2);
        sink.text("n=" + store.keys().len().to_string());
        "#,
    )
    .await;
    assert!(r1.unwrap().success);

    let r2 = run_reusing(
        &ex,
        r#"
        store.remove("a");
        let keys = store.keys();
        sink.text("after_remove=" + keys.len().to_string());
        "#,
    )
    .await;
    let out = r2.unwrap().content.unwrap_or_default();
    assert!(
        out.contains("after_remove=1"),
        "删除后应只剩 1 个键，实际: {}",
        out
    );
}

/// 容量超限必须让脚本**明确失败**，而不是静默丢数据
#[tokio::test(flavor = "multi_thread")]
async fn store_capacity_overflow_fails_script() {
    // 单值上限 256 KiB；写 300 KiB 必超限
    let big = "x".repeat(300 * 1024);
    let code = format!(
        r#"
        store.set("big", "{}");
        sink.text("should not reach");
        "#,
        big
    );
    let r = run(&code).await;
    let res = r.expect("不应返回 Err");
    assert!(
        !res.success,
        "容量超限必须失败（不得静默丢数据），实际 success=true，输出: {:?}",
        res.content
    );
    let err = res.error.unwrap_or_default();
    assert!(
        err.contains("超过单值上限") || err.contains("已满"),
        "错误信息应说明容量问题，实际: {}",
        err
    );
}

// ============================================================================
// R13-DEP-007：批量调用不被 Doom Loop 误拦
// ============================================================================

/// R13-DEP-007 回归：脚本对**同一文件** `read_file` 3 次必须全部成功。
///
/// 修复前第 3 次被拒（实测）：
/// `检测到 Doom Loop：工具 'read_file' 以相同参数重复调用 3 次`
/// —— 而「对同一工具调用多次」正是 script 工具**存在的全部理由**。
#[tokio::test(flavor = "multi_thread")]
async fn batch_same_file_is_not_blocked_by_doom_loop() {
    let p = write_temp("same file content");
    let call = invoke_read(&p);
    let code = format!(
        r#"
        let a = {c};
        let b = {c};
        let d = {c};
        sink.text("r0=" + tools.result(a));
        sink.text("r1=" + tools.result(b));
        sink.text("r2=" + tools.result(d));
        "#,
        c = call
    );
    let r = run(&code).await.unwrap();
    assert!(r.success, "脚本应成功: {:?}", r.error);
    let out = r.content.unwrap_or_default();
    assert!(
        !out.contains("Doom Loop"),
        "批量调用不得被 Doom Loop 拦截，实际输出: {}",
        out
    );
    // 三个结果都应拿到真实内容
    for i in 0..3 {
        let marker = format!("r{}=", i);
        let seg = out
            .split(&marker)
            .nth(1)
            .unwrap_or_else(|| panic!("输出应含 {}，实际: {}", marker, out));
        assert!(
            seg.contains("same file content"),
            "第 {} 个结果应是文件内容，实际: {}",
            i,
            seg
        );
    }
}

/// R13-DEP-007 边界：豁免只覆盖 script 内部，**模型直调仍受 Doom Loop 约束**。
///
/// 这是本修复的安全底线 —— 若豁免范围扩散到普通工具调用，
/// 就等于给「重复空转」开了永久后门，Agent 会重新陷入烧 token 的循环。
#[tokio::test(flavor = "multi_thread")]
async fn doom_loop_still_applies_outside_script() {
    let ex = make_executor();
    let p = write_temp("doom guard");

    // 直接经 executor 调 3 次（不经 script），第 3 次应被拒
    let args = json!({ "path": p });
    for i in 0..2 {
        let res = ex.execute("read_file", &args).await;
        assert!(res.is_ok(), "第 {} 次应成功: {:?}", i, res.err());
    }
    let third = ex.execute("read_file", &args).await;
    assert!(
        third.is_err(),
        "模型直调时 Doom Loop 必须仍然生效（豁免范围不得扩散）"
    );
    let msg = third.unwrap_err().to_string();
    assert!(
        msg.contains("Doom Loop"),
        "错误应说明 Doom Loop，实际: {}",
        msg
    );
}

// ============================================================================
// R13-DEP-008：批量调用并发化
// ============================================================================

/// R13-DEP-008：并发执行时**结果索引必须与 invoke 序号严格对应**。
///
/// 这是本改动最不能出的错：脚本按 `tools.result(i)` 取值，
/// 一旦错位就读到了**别人的数据**（且完全静默）。
///
/// 用「读 3 个内容各异的文件」验证：每个结果必须与它自己的文件对应。
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_results_keep_index_alignment() {
    // 内容长度差异大，制造乱序机会
    let files: Vec<String> = (0..6)
        .map(|i| write_temp(&format!("marker-{}-{}", i, "x".repeat(i * 50))))
        .collect();
    let calls: Vec<String> = files.iter().map(|f| invoke_read(f)).collect();
    let code = format!(
        r#"
        let a = {c0};
        let b = {c1};
        let c = {c2};
        let d = {c3};
        let e = {c4};
        let f = {c5};
        sink.text("i0=" + tools.result(a));
        sink.text("i1=" + tools.result(b));
        sink.text("i2=" + tools.result(c));
        sink.text("i3=" + tools.result(d));
        sink.text("i4=" + tools.result(e));
        sink.text("i5=" + tools.result(f));
        "#,
        c0 = calls[0],
        c1 = calls[1],
        c2 = calls[2],
        c3 = calls[3],
        c4 = calls[4],
        c5 = calls[5]
    );

    let r = run(&code).await.unwrap();
    assert!(r.success, "脚本应成功: {:?}", r.error);
    let out = r.content.unwrap_or_default();

    // 逐个断言：结果 i 必须含 marker-i
    for i in 0..6 {
        let marker = format!("marker-{}-", i);
        let key = format!("i{}=", i);
        let seg = out
            .split(&key)
            .nth(1)
            .unwrap_or_else(|| panic!("输出应含 {}，实际: {}", key, out));
        assert!(
            seg.contains(&marker),
            "结果 {} 应含 {}（索引错位！），实际该段: {}",
            i,
            marker,
            seg.chars().take(120).collect::<String>()
        );
    }
}

/// R13-DEP-008：调用顺序必须与脚本声明的**登记顺序**一致。
///
/// 并发化最大的风险不是「不够快」，而是**顺序被打破**：
/// 脚本写「改 A 再读 A」时，若两次调用被并发，读到的可能是旧内容
/// —— 且**完全静默**（不报错，只是结果不对）。
///
/// 判据是**内容**而非耗时，故在任何平台上都稳定、不会随机变红。
#[tokio::test(flavor = "multi_thread")]
async fn side_effect_tools_run_in_registration_order() {
    let dir = std::env::temp_dir().join(format!("cncoder_order_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let f1 = dir.join("a.txt");
    let f2 = dir.join("b.txt");
    let f3 = dir.join("c.txt");
    let p = |f: &std::path::Path| f.to_string_lossy().replace('\\', "/");

    // 登记顺序：write a → read a → write b → read b → write c → read c
    // write_file 是 parallelizable=false（串行段），read_file 是 true（并发段），
    // 于是段序列是 [S(write a), P(read a), S(write b), P(read b), ...]，
    // 每个 P 段只有一个元素 —— 实际就是严格按登记顺序执行。
    let code = format!(
        r#"
        let w1 = {w1};
        let r1 = {r1};
        let w2 = {w2};
        let r2 = {r2};
        let w3 = {w3};
        let r3 = {r3};
        sink.text("r1=" + tools.result(r1));
        sink.text("r2=" + tools.result(r2));
        sink.text("r3=" + tools.result(r3));
        "#,
        w1 = invoke_write(&p(&f1), "v1"),
        r1 = invoke_read(&p(&f1)),
        w2 = invoke_write(&p(&f2), "v2"),
        r2 = invoke_read(&p(&f2)),
        w3 = invoke_write(&p(&f3), "v3"),
        r3 = invoke_read(&p(&f3))
    );

    let r = run(&code).await.unwrap();
    let out = r.content.unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);

    // 每个 read 必须读到**它之前**那次 write 的内容
    for (i, tag) in ["r1=", "r2=", "r3="].iter().enumerate() {
        let seg = out
            .split(*tag)
            .nth(1)
            .unwrap_or_else(|| panic!("输出应含 {}，实际: {}", tag, out));
        assert!(
            seg.contains(&format!("v{}", i + 1)),
            "{} 应读到 v{}（写-读配对错位 = 顺序被打乱），实际: {}",
            tag,
            i + 1,
            seg.chars().take(150).collect::<String>()
        );
    }
}

// ============================================================================
// v1.0.428：自动分页读完整份大文件
// ============================================================================

/// `tools.read_all` 应自动把大文件翻完，且**脚本只写了一次调用**
///
/// # 这条测试钉住的契约
///
/// 「让脚本层自动做分页」的全部价值在于：模型**不需要**知道有分页这回事。
/// 如果实现退化成「脚本自己写循环调 invoke + 算 offset」，那么换个模型、
/// 或者模型忘了写循环，分页就失效了 —— 责任被转移回模型，不叫自动化。
///
/// 脚本代码里只有一句 `tools.read_all(path, 8)`，没有任何 offset 计算、
/// 没有任何循环 —— 翻页全部由宿主在多趟之间完成。
#[tokio::test]
async fn read_all_paginates_automatically_across_passes() {
    // 5000 行 > 脚本页额度 2000 行，必须翻 3 页才读完
    let content: String = (0..5000).map(|i| format!("ALPHA-{}\n", i)).collect();
    let p = write_temp(&content);

    // 注意 max_output_tokens 要给足：5000 行拼起来约 100KB，
    // 默认 10000 token（40KB）会把**中间**截掉 —— 那是输出封顶的正常行为，
    // 与分页是否正确无关。此处放大预算只为让断言能看到全部三页。
    let code = format!(
        r#"
        let r = tools.read_all("{}", 10);
        sink.text("pages=" + r.pages);
        sink.text_line("complete=" + r.complete);
        sink.text(r.text);
        "#,
        p
    );

    let res = run_with(&code, json!({ "max_output_tokens": 60000 }))
        .await
        .unwrap();
    let out = res.content.unwrap_or_default();

    assert!(
        out.contains("complete=true"),
        "宿主应把文件读完，实际输出尾部: {}",
        &out[out.len().saturating_sub(300)..]
    );
    // 首尾内容都要在，证明 3 页被正确拼接（顺序错乱会缺中间或重复）
    assert!(out.contains("ALPHA-0"), "应含首行");
    assert!(out.contains("ALPHA-4999"), "应含末行");
    assert!(out.contains("ALPHA-2000"), "应含第 2001 行（第二页起点）");
    assert!(out.contains("ALPHA-3999"), "应含第三页内容");

    // 页数标记应为 3（5000 行 / 2000 行）
    assert!(
        out.contains("pages=3"),
        "应恰好翻 3 页，实际输出: {}",
        &out[..out.len().min(200)]
    );

    // 机器可读元信息必须被剥离，否则拼出来的正文里会混进 3 份 FILE_READ_META
    assert!(
        !out.contains("[FILE_READ_META:"),
        "拼接结果不应残留 FILE_READ_META"
    );
    assert!(!out.contains("[PAGING "), "拼接结果不应残留 PAGING 行");
}

/// 达到 `max_pages` 上限时应停手，并如实报告未读完
///
/// 与上一条互为对照：自动分页**必须有上界**，否则模型一次 `read_all`
/// 就能把宿主变成一个不受控的长任务。
#[tokio::test]
async fn read_all_stops_at_max_pages_and_reports_incomplete() {
    let content: String = (0..5000).map(|i| format!("BETA-{}\n", i)).collect();
    let p = write_temp(&content);

    // 只允许翻 1 页 → 必然读不完
    let code = format!(
        r#"
        let r = tools.read_all("{}", 1);
        sink.text("complete=" + r.complete);
        sink.text("pages=" + r.pages);
        sink.text(r.text);
        "#,
        p
    );

    let res = run(&code).await.unwrap();
    let out = res.content.unwrap_or_default();

    assert!(
        out.contains("complete=false"),
        "只翻 1 页不可能读完，必须如实报告，实际: {}",
        &out[..out.len().min(200)]
    );
    assert!(out.contains("pages=1"), "应恰好取 1 页");
    assert!(out.contains("BETA-0"), "首页内容应在");
    assert!(!out.contains("BETA-4999"), "不该出现末行（超上限即停手）");
}

/// 小文件应**一页读完**，不多余地多跑趟
///
/// 防的是另一个方向的退化：为了翻页而翻页。
#[tokio::test]
async fn read_all_single_page_for_small_file() {
    let p = write_temp("SMALL-ONLY-LINE\n");
    let code = format!(
        r#"
        let r = tools.read_all("{}", 5);
        sink.text("complete=" + r.complete);
        sink.text("pages=" + r.pages);
        sink.text(r.text);
        "#,
        p
    );
    let res = run(&code).await.unwrap();
    let out = res.content.unwrap_or_default();
    assert!(out.contains("complete=true"), "小文件应一次读完");
    assert!(out.contains("pages=1"), "小文件应只取 1 页");
    assert!(out.contains("SMALL-ONLY-LINE"), "内容应可见");
}

/// `read_all` 产出的正文必须能被脚本用于聚合 —— 这才是省 token 的落点
///
/// 前几条测「读全了」，这条测「读全之后能算出模型真正要的那一个数字」。
#[tokio::test]
async fn read_all_content_is_usable_for_in_sandbox_aggregation() {
    // 1000 行「噪音 + 目标行」，目标行只出现 1 次
    let mut content = String::new();
    for i in 0..1000 {
        if i == 777 {
            content.push_str("NEEDLE-777\n");
        } else {
            content.push_str(&format!("noise-{}\n", i));
        }
    }
    let p = write_temp(&content);

    let code = format!(
        r#"
        let r = tools.read_all("{}", 5);
        // 只把命中行交给模型，而不是整份文件
        if r.text.contains("NEEDLE-777") {{
            sink.text("hit: NEEDLE-777");
        }} else {{
            sink.text("miss");
        }}
        "#,
        p
    );
    let res = run(&code).await.unwrap();
    let out = res.content.unwrap_or_default();
    assert!(
        out.contains("hit: NEEDLE-777"),
        "脚本应在沙箱内定位到目标行，实际: {}",
        &out[..out.len().min(300)]
    );
    assert!(
        !out.contains("noise-500"),
        "模型侧不该看到与结论无关的中间内容"
    );
}
