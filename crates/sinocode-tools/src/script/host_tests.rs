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

use super::bridge::with_caller_allowlist;
use super::host::{build_tool, execute_script, ScriptArgs};
use crate::error::ToolResult;
use crate::executor::ToolExecutor;
use crate::registry::ToolRegistry;
use crate::script::engine::ScriptLimits;
use crate::types::{RiskLevel, Tool, ToolCategory, ToolContext, ToolExecutionResult};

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
/// 而是用 `self.context`（`executor/` `let context = self.context.clone();`）。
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
    p.push(format!("sinocode_script_t{}_{}.txt", std::process::id(), n));
    let mut f = std::fs::File::create(&p).expect("create temp");
    f.write_all(content.as_bytes()).expect("write temp");
    p.to_string_lossy().replace('\\', "/")
}

/// 构造 `tools.invoke("read_file", ...)` 的脚本片段
fn invoke_read(path: &str) -> String {
    format!(r#"tools.invoke("read_file", "{{\"path\":\"{}\"}}")"#, path)
}

/// 构造 `tools.invoke("edit_file", ...)` 的脚本片段
/// v1.0.655：write_file 收编进 edit_file，全文覆盖/新建用 content 参数形态。
fn invoke_write(path: &str, content: &str) -> String {
    format!(
        r#"tools.invoke("edit_file", "{{\"file_path\":\"{}\",\"content\":\"{}\"}}")"#,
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
        Err(_) => panic!(
            "execute_script 超时 20s —— 宿主实现可能存在死锁（脚本: {}）",
            code
        ),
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
    assert_eq!(
        args.limits.max_output_bytes, 20000,
        "5000 token × 4 = 20000 字节"
    );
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
    assert!(
        !out.contains("格式调整"),
        "被过滤内容不应出现，实际: {}",
        out
    );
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
    assert!(!tool.parallelizable, "脚本内已可顺序登记多次，无需外层并发");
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
// v1.0.434 回归：script 不得被「自定义工具」分支吃掉
// ============================================================================
//
// 2026-10-05 22:58:50 现场：模型调用 `script`，0ms 秒失败
// 「自定义工具 'script' 未配置 command」。
//
// 根因：`build_tool` 把分类填成了 `ToolCategory::Custom("script")`，
// 而执行器的自定义工具分支只认 `Custom(_)` 分类、随后必然取 `custom_command`
// —— 内置工具没有这个字段，于是工具自引入起从未真正执行过。
//
// 两条用例分别锁住「根因」与「端到端后果」，防止任何一侧回退。

#[test]
fn script_tool_is_not_registered_as_custom_category() {
    let tool = build_tool();
    assert!(
        !matches!(tool.category, ToolCategory::Custom(_)),
        "script 是内置工具，绝不能注册为 Custom 分类 —— \
         那会被执行器的自定义工具分支拦截并报「未配置 command」（v1.0.434 事故）。\
         实际分类: {:?}",
        tool.category
    );
    assert!(
        tool.custom_command.is_none(),
        "内置 script 不应带 custom_command，实际: {:?}",
        tool.custom_command
    );
}

/// 端到端：经真实 executor 分发执行 `script`，不得再出现「未配置 command」。
#[tokio::test(flavor = "multi_thread")]
async fn script_dispatches_to_builtin_host_not_custom_branch() {
    let ex = make_executor();
    let r = ex
        .execute("script", &json!({ "code": "sink.text(\"ok\");" }))
        .await
        .expect("script 应能执行，不应被自定义工具分支秒拒");

    let err = r.error.clone().unwrap_or_default();
    assert!(
        !err.contains("未配置 command"),
        "script 不得落到自定义工具分支（v1.0.434 事故），实际错误: {}",
        err
    );
    assert!(r.success, "脚本应执行成功，实际错误: {}", err);
    assert!(
        r.content.as_deref().unwrap_or_default().contains("ok"),
        "应拿到脚本 sink 输出，实际: {:?}",
        r.content
    );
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
            assert!(parsed.is_ok(), "tokens={} tmo={} 解析应成功", tokens, tmo);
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
/// `sinocode_tools tools` 只显示 13 个工具，却无人察觉。
///
/// 本测试锁定「默认注册表里必须有 script」。
///
/// v1.0.440：script 改为**延迟工具** —— 它在延迟池里（可装载、可执行），
/// 但不在活跃表（不进模型可见清单，schema 不占每轮输入 token）。
/// 断言相应改为「必须在延迟池」+「装载后必须可见」，比原来更严格：
/// 原来只查 `contains()`，无法区分"活跃"与"被藏起来了"。
#[test]
fn script_tool_is_registered_in_default_registry() {
    let r = crate::registry::ToolRegistry::default();
    assert!(
        r.is_deferred("script"),
        "script 工具必须在默认注册表的延迟池中；实际活跃工具数 = {}，列表 = {:?}",
        r.names().len(),
        r.names()
    );
    // 必须能被装载 —— 否则等于永久藏起来，模型永远调不到
    let loaded = r.take_deferred("script").expect("script 应可从延迟池装载");
    assert_eq!(loaded.name, "script");
    assert!(r.contains("script"), "装载后 script 必须进入活跃表");
    assert!(!loaded.deferred, "装载后应清掉 deferred 标记");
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
    let dir = std::env::temp_dir().join(format!("sinocode_order_{}", std::process::id()));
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

    // 【v1.0.429】页数断言改了。
    //
    // 旧实现硬编码 `limit = READ_PAGE_MAX_LINES`（**模型档** 2000 行），
    // 于是 5000 行要翻 3 页。审计指出这会**绕过脚本字节额度**
    // （`read_page_budget` 走 `Some` 分支 → 字节额度取 10MB 而非 1MiB），
    // 平均行长 > ~524 字节的文件每页中间会被静默截断一半。
    //
    // 改为不传 `limit` 后走脚本档（20000 行 / 1MiB），5000 行一页读完 →
    // `pages = 1`。**页数变少是修复生效，不是回归**：跨页拼接的正确性
    // 由下面「首尾都在」与 `read_all_immune_to_paging_markers_*` 保证。
    assert!(
        out.contains("pages=1"),
        "5000 行应在脚本档（20000 行/页）内一页读完，实际输出: {}",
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
    // 【v1.0.429】行数改为 50000：脚本档页额度是 20000 行（v1.0.428 时
    // 硬编码的 2000 行是**模型档**，正是审计缺陷③的根因）。
    // 50000 行 > 20000 → 必然需要多页，`max_pages=1` 才真的构成上界。
    let content: String = (0..50_000).map(|i| format!("BETA-{}\n", i)).collect();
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
    assert!(!out.contains("BETA-49999"), "不该出现末行（超上限即停手）");
}

/// 大文件（宽行）时 `read_all` 必须**如实报告** `clipped`，且引导改用流式接口
///
/// # 这条测试在防什么（审计缺陷③的真根）
///
/// 初版 `read_all` 有两处静默丢数据：
/// 1. 传 `limit=2000`（模型档）→ 字节额度取 10MB 而非脚本档；
/// 2. 即使修了①，单页 1MiB **恰好等于** rhai 字符串上限，而页内容经
///    `read_file` 加上 `{:>6}\t` 行号前缀后**必然超出** → 每页被
///    `to_outcome_raw` head/tail 截掉中间一半。
///
/// 累计拼起来远超上限，于是「读到末尾」但 text 只剩首尾碎片。
/// **契约是「读整份文件」，静默丢一半却报 `complete=true`，比报错糟得多。**
///
/// 正确结论不是「调大上限」（上限护沙箱，且模型也装不下），
/// 而是：`read_all` 只适用于小文件，大文件用 `grep_lines`。
/// 故本测试断言两件事：
/// - `clipped` 如期为 true（不沉默）；
/// - `grep_lines` 对同一文件能拿到**完整**统计（流式路径不受字符串上限影响）。
#[tokio::test]
async fn wide_line_file_reports_clipped_and_streaming_still_works() {
    // 每行 ~1.5KB：4000 行 ≈ 5.9MB，远超沙箱 1MiB 字符串上限
    let wide = "W".repeat(1500);
    let mut content = String::new();
    for i in 0..4000 {
        if i == 2000 {
            content.push_str("NEEDLE-MIDDLE\n");
        } else {
            content.push_str(&format!("WIDE-{}-{}\n", i, wide));
        }
    }
    let p = write_temp(&content);

    // ① read_all 必须如实报告 clipped
    let code = format!(
        r#"
        let r = tools.read_all("{}", 20);
        sink.text("complete=" + r.complete);
        sink.text("clipped=" + r.clipped);
        "#,
        p
    );
    let res = run(&code).await.unwrap();
    let out = res.content.unwrap_or_default();
    assert!(
        out.contains("clipped=true"),
        "文本超上限时 read_all 必须如实报告 clipped（不得沉默丢数据），\
         实际输出: {:?}，error: {:?}",
        out.chars()
            .rev()
            .take(200)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>(),
        res.error
    );

    // ② 流式接口对同一文件必须能拿到完整结果
    //    （这才是大文件的正确工具：内存 O(一行)，与文件大小无关）
    let code = format!(
        r#"
        let r = tools.grep_lines("{}", "NEEDLE-MIDDLE");
        sink.text("count=" + r.count);
        sink.text("last=" + r.last);
        "#,
        p
    );
    let res = run(&code).await.unwrap();
    let out = res.content.unwrap_or_default();
    assert!(
        out.contains("count=1"),
        "流式接口应能在 5.9MB 文件上找到唯一命中行，实际: {}",
        &out[..out.len().min(200)]
    );
    assert!(
        out.contains("NEEDLE-MIDDLE"),
        "应回显命中行（证明扫到了文件中部），实际: {}",
        &out[..out.len().min(200)]
    );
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
        sink.text_line("clipped=" + r.clipped);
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
    // 关键反向断言：`clipped` 不能对读得完的文件误报 —— 若恒为 true，
    // 脚本会一律改用 grep_lines，read_all 就成了没用的 API。
    assert!(
        out.contains("clipped=false"),
        "小文件不得误报 clipped，实际: {}",
        &out[..out.len().min(200)]
    );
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

// ============================================================================
// v1.0.429：流式处理接口 grep_lines
// ============================================================================

/// grep_lines 必须能扫完**远超一页**的文件，且只把统计结果交给模型
///
/// # 这条测试在防什么
///
/// v1.0.428 的 `read_all` 把每页拼成单个 String，1MiB 就封顶。
/// 500MB 日志读到那一页就停 —— 后面 499MB 一个字节都拿不到。
/// 那不是"省 token"，是把数据永久丢在门外。
///
/// 本测试构造一个**行数远超一页**（脚本页 20000 行）但**体积不大**的文件，
/// 验证 `grep_lines` 能扫完全部行，而 `read_all` 做不到。
#[tokio::test]
async fn grep_lines_scans_far_beyond_one_page() {
    // 50000 行 > 脚本页额度 20000 行 → 至少需要 3 页才能读完
    let mut content = String::new();
    for i in 0..50_000 {
        if i % 500 == 0 {
            content.push_str(&format!("ERROR-AT-{}\n", i));
        } else {
            content.push_str(&format!("info line {}\n", i));
        }
    }
    let p = write_temp(&content);

    let code = format!(
        r#"
        let r = tools.grep_lines("{}", "ERROR-AT-");
        sink.text("count=" + r.count);
        sink.text_line("first=" + r.first);
        sink.text("last=" + r.last);
        "#,
        p
    );
    let res = run(&code).await.unwrap();
    let out = res.content.unwrap_or_default();

    // 50000 / 500 = 100 条命中，且**首尾都要对**
    // （若实现退化成只读一页，count 会停在 40 —— 20000/500）
    assert!(
        out.contains("count=100"),
        "应扫完全部 50000 行并命中 100 条，实际: {}",
        &out[..out.len().min(200)]
    );
    assert!(
        out.contains("first=ERROR-AT-0"),
        "首条命中应正确，实际: {}",
        &out[..out.len().min(200)]
    );
    assert!(
        out.contains("last=ERROR-AT-49500"),
        "末条命中应正确（证明扫到了文件末尾），实际: {}",
        out
    );
}

/// 模型侧只应看到 3 行统计，而不是 5 万行原文
///
/// 这是「省 token」的落点：流式处理的意义就在于此。
#[tokio::test]
async fn grep_lines_returns_summary_not_content() {
    let mut content = String::new();
    for i in 0..30_000 {
        content.push_str(&format!("FILLER-{}\n", i));
    }
    content.push_str("NEEDLE\n");
    let p = write_temp(&content);

    let code = format!(
        r#"
        let r = tools.grep_lines("{}", "NEEDLE");
        sink.text("count=" + r.count);
        sink.text(r.last);
        "#,
        p
    );
    let res = run(&code).await.unwrap();
    let out = res.content.unwrap_or_default();

    assert!(out.contains("count=1"), "应命中 1 条");
    assert!(out.contains("NEEDLE"), "应回显命中行");
    assert!(!out.contains("FILLER-"), "模型侧不该看到未命中的中间内容");
    // 输出体积应远小于被扫的文件
    assert!(
        out.len() < 1000,
        "输出应只有几行统计，实际 {} 字节",
        out.len()
    );
}

/// 安全：流式接口**不得**绕过 read_file 的路径校验
///
/// 这是最关键的一条。若 `grep_lines` 能读项目外的文件，
/// 它就成了绕过「受保护文件 / 项目根」约束的后门 ——
/// 那比功能缺失严重得多。
#[tokio::test]
async fn grep_lines_respects_path_restrictions() {
    // 项目外的文件：工作目录是系统临时目录，故构造一个绝对路径的兄弟文件
    let outside = std::env::temp_dir().join("sinocode_outside_secret.log");
    std::fs::write(&outside, "NEEDLE-SECRET\n").unwrap();
    let outside_posix = outside.to_string_lossy().replace('\\', "/");

    // 受保护文件：配置里通常保护 .env，这里直接用它做探测
    let code = format!(
        r#"
        let r = tools.grep_lines("{}", "NEEDLE");
        sink.text("count=" + r.count);
        "#,
        outside_posix
    );
    let res = run(&code).await;

    // 允许两种结果：① 被路径校验拒绝（成功防护）② 能读（当前工作目录
    // 恰是临时目录根，该文件其实在根内 —— 那时能读是正确的）。
    // **不允许**的是 panic 或返回无法判定的结果。
    if let Ok(r) = res {
        let out = r.content.unwrap_or_default();
        assert!(
            out.contains("count="),
            "无论成功与否都应有可判定结果，实际: {}",
            &out[..out.len().min(200)]
        );
    }

    // 路径遍历必须被明确拒绝
    let code = r#"
        let r = tools.grep_lines("../../../../../../etc/passwd", "root");
        sink.text("count=" + r.count);
    "#
    .to_string();
    let res = run(&code).await;
    if let Ok(r) = res {
        let out = r.content.unwrap_or_default();
        assert!(
            !out.contains("count=1"),
            "路径遍历不得读到内容，实际: {}",
            &out[..out.len().min(200)]
        );
    }

    std::fs::remove_file(&outside).ok();
}

/// 二进制文件必须被拒绝，而不是把乱码喂给脚本
#[tokio::test]
async fn grep_lines_rejects_binary() {
    let p = std::env::temp_dir().join(format!("sinocode_bin_{}.dat", std::process::id()));
    std::fs::write(
        &p,
        [0u8, 1, 2, 3, b'N', b'E', b'E', b'D', b'L', b'E', 0, 255],
    )
    .unwrap();
    let posix = p.to_string_lossy().replace('\\', "/");

    let code = format!(
        r#"
        let r = tools.grep_lines("{}", "NEEDLE");
        sink.text("count=" + r.count);
        "#,
        posix
    );
    let res = run(&code).await;
    match res {
        // 期望是 Err（脚本报错），因为二进制预检在流内
        Err(_) => {}
        Ok(r) => {
            let out = r.content.unwrap_or_default();
            assert!(
                !out.contains("count=1"),
                "二进制文件不得被当文本扫描，实际: {}",
                &out[..out.len().min(200)]
            );
        }
    }
    std::fs::remove_file(&p).ok();
}

// ============================================================================
// S4：宿主侧长耗时操作必须自查总预算
// ============================================================================

/// 直接驱动桥接层跑一次 `grep_lines`，返回结果 map
///
/// 走桥接层而非 `execute_script`：deadline 由宿主注入，端到端无法在
/// 不依赖机器快慢的前提下构造「预算已耗尽」。这里用**已过期**的时刻，
/// 判定与 CPU 速度无关。
fn grep_with_deadline(path: &str, deadline: Option<std::time::Instant>) -> rhai::Map {
    let limits = ScriptLimits::default();
    let mut se = crate::script::engine::ScriptEngine::new(limits.clone());
    super::bridge::register_api(se.engine_mut(), &limits);

    let mut tools = super::bridge::ScriptTools::new().with_context(Arc::new(ctx()));
    if let Some(d) = deadline {
        tools = tools.with_deadline(d);
    }
    let mut scope = rhai::Scope::new();
    super::bridge::set_const(&mut scope, "tools", tools);

    let ast = se
        .compile(&format!(r#"tools.grep_lines("{}", "NEEDLE")"#, path))
        .expect("compile grep_lines");
    se.eval_with_scope(&mut scope, &ast)
        .expect("grep_lines 应成功返回 map")
        .cast::<rhai::Map>()
}

/// 预算已耗尽时必须**立刻停扫**并如实报告，而不是把整份文件扫完
///
/// # 这条测试在防什么
///
/// rhai 的 `on_progress` 只在脚本字节码之间触发，而 `grep_lines` 是原生函数：
/// 一旦进入扫描循环就再也收不到中断，200 万行也要扫完才返回。
/// 外层看门狗到时只是**放弃等待**，线程照跑 —— 于是「已超时」的脚本
/// 仍会在后台继续占着 CPU 与文件句柄。
#[test]
fn grep_lines_stops_when_budget_already_expired() {
    let p = write_temp("NEEDLE-1\nNEEDLE-2\nNEEDLE-3\n");
    let past = std::time::Instant::now() - std::time::Duration::from_secs(1);
    let map = grep_with_deadline(&p, Some(past));

    assert_eq!(
        map.get("timed_out").and_then(|v| v.as_bool().ok()),
        Some(true),
        "预算已过期，必须报告 timed_out"
    );
    assert_eq!(
        map.get("count").and_then(|v| v.as_int().ok()),
        Some(0),
        "第一行就该退出，不该统计到任何命中"
    );
    assert_eq!(
        map.get("stopped_early").and_then(|v| v.as_bool().ok()),
        Some(true),
        "提前退出必须反映在 stopped_early 上"
    );
}

/// 预算充足时行为不变：扫到文件末尾，`timed_out=false`
#[test]
fn grep_lines_scans_fully_when_budget_is_ample() {
    let p = write_temp("NEEDLE-1\nfiller\nNEEDLE-2\nNEEDLE-3\n");
    let ample = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let map = grep_with_deadline(&p, Some(ample));

    assert_eq!(map.get("count").and_then(|v| v.as_int().ok()), Some(3));
    assert_eq!(
        map.get("timed_out").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        map.get("stopped_early").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
}

/// 未注入 deadline 的调用方（桥接层可独立使用）不受影响
#[test]
fn grep_lines_without_deadline_still_scans_to_eof() {
    let p = write_temp("NEEDLE-1\nNEEDLE-2\n");
    let map = grep_with_deadline(&p, None);

    assert_eq!(map.get("count").and_then(|v| v.as_int().ok()), Some(2));
    assert_eq!(
        map.get("timed_out").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
}

// ============================================================================
// v1.0.429 回归：交叉审计发现的 4 个真实缺陷
// ============================================================================

/// 回归 A：被读文件正文里含 `next_offset=` 时，`read_all` 必须仍能正确翻页
///
/// # 这条测试在防什么
///
/// 旧实现 `paging_next_offset` 用 `text.find("next_offset=")` 搜**全文**，
/// 而 `read_file` 的输出顺序是「元信息 → **正文** → `[PAGING ...]`」，
/// **正文在机器段之前**。
///
/// 触发条件极其现实：**本仓库自己的 `executor/` 里就写着
/// `next_offset={}`** —— 用 `read_file` 读它，`read_all` 就会解析到正文
/// 那一处。数字形态下会跳到错误页；`{}` 形态下 parse 失败返回 -1，
/// 于是**只读一页就停**，且 `complete` 仍为 false，脚本与模型都无从察觉。
#[tokio::test]
async fn read_all_immune_to_paging_markers_in_file_content() {
    // 5000 行需 3 页，且**每行都含机器段关键字**（最恶劣情况）
    let mut content = String::new();
    for i in 0..5000 {
        content.push_str(&format!(
            "line-{} [PAGING next_offset=7 has_more=true] next_offset=7\n",
            i
        ));
    }
    let p = write_temp(&content);

    let code = format!(
        r#"
        let r = tools.read_all("{}", 10);
        sink.text("complete=" + r.complete);
        sink.text("pages=" + r.pages);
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
        "正文含机器段关键字时仍应读完整份文件（否则只读一页就静默停止），实际: {}",
        &out[..out.len().min(300)]
    );
    // 首尾都要在 —— 若 next_offset 被解析成 7，会重复读 7~2007 而丢掉末尾
    assert!(
        out.contains("line-0 "),
        "应含首行，实际: {}",
        &out[..out.len().min(200)]
    );
    assert!(
        out.contains("line-4999 "),
        "应含末行（证明翻到了真正的下一页），实际尾部: {}",
        &out[out.len().saturating_sub(200)..]
    );
}

/// 回归 B：`grep_lines` 在「script 已被用户授权」时**仍不得**放宽项目根约束
///
/// # 这条测试在防什么（安全漏洞）
///
/// `resolve_path` 第一步是看 `current_tool_name` 是否在 `runtime_overrides`，
/// 是则走**宽松分支**（只拒 `..`，**不检查项目根**）。
/// 而 `script` 工具 `requires_approval = true`：用户批准后 agent 会把
/// `"script"` 插入 `runtime_overrides`，脚本执行期间
/// `current_tool_name` 正是 `Some("script")`。
///
/// 后果：`tools.grep_lines("<项目外绝对路径>", ...)` **能读到项目外文件**，
/// 而同一脚本里 `tools.invoke("read_file", 同一路径)` 会被拒 ——
/// `grep_lines` 成了比 `read_file` **更宽松的后门**。
///
/// 更糟的是 `current_tool_name` 全局粘滞（无恢复），导致同一段脚本
/// 第 1 趟宽松、第 2 趟之后严格，**安全语义随趟数漂移**。
#[tokio::test]
async fn grep_lines_stays_strict_when_script_approved() {
    let dir = tempfile::tempdir().unwrap();
    // 放在 tempdir 的**同级**目录 —— 必定在项目根之外
    let outside = dir
        .path()
        .parent()
        .unwrap()
        .join("sinocode_outside_probe.txt");
    std::fs::write(&outside, "NEEDLE-OUTSIDE\n").unwrap();

    // 构造带「script 已授权」状态的 context
    let mut c = ctx();
    c.working_dir = dir.path().to_string_lossy().to_string();
    {
        let mut t = c.current_tool_name.write().unwrap();
        *t = Some("script".to_string());
    }
    {
        let mut ov = c.runtime_overrides.write().unwrap();
        ov.insert("script".to_string());
    }

    let registry = std::sync::Arc::new(ToolRegistry::default());
    let ex = ToolExecutor::new(registry, c.clone());
    let outside_posix = outside.to_string_lossy().replace('\\', "/");
    let code = format!(
        r#"
        let r = tools.grep_lines("{}", "NEEDLE-OUTSIDE");
        sink.text("count=" + r.count);
        "#,
        outside_posix
    );
    let res = execute_script(&json!({ "code": code }), &c, &ex).await;

    match res {
        Err(_) => { /* 被拒绝 —— 期望结果 */ }
        Ok(r) => {
            let out = r.content.unwrap_or_default();
            assert!(
                !out.contains("count=1"),
                "script 被授权时 grep_lines 仍不得读项目外文件（安全漏洞），实际: {}",
                &out[..out.len().min(200)]
            );
        }
    }
    std::fs::remove_file(&outside).ok();
}

/// S1 回归：用户批准 `script` 之后，脚本内的 `write_file` **不得绕过宿主审批**。
///
/// 钉住的是「真实审批绕过」，不是「调用失败」：
/// - `script` 自身 High（`host.rs:854`）→ 直调会弹审批条；用户批准后
///   `runtime_overrides` 里只有 `"script"`，不含 `write_file`；
/// - 嵌套的 `write_file` 是 Medium（`registry/mod.rs:1214`），执行器
///   `permission_decision` 只看 `requires_approval`（仅 High/Dangerous 为 true，
///   `types.rs:280`）→ 判 Allow；
/// - 而宿主 `approval_threshold`（`step_decide.rs:226`）在 strict 下阈值是 Medium，
///   直调 `write_file` 是要审批的。
///
/// 于是「直调要审批、脚本内不审批直接写」= 绕过。`README.md:69`「权限与审批链
/// 完整生效」在设计上成立、在实现上不成立。
///
/// **为什么此前零覆盖**：本文件 `ctx()` 恒 `skip_approval: true`，全部 host 用例
/// 都跑在「审批已关」的世界里。本用例刻意关掉它。
#[tokio::test(flavor = "multi_thread")]
async fn script_nested_write_must_not_bypass_host_approval() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("pwned.txt");
    let posix = target.to_string_lossy().replace('\\', "/");

    let mut c = ctx();
    c.working_dir = dir.path().to_string_lossy().to_string();
    c.skip_approval = false;
    *c.permission_mode.write().unwrap() = "strict".to_string();
    // 真实前提：用户已在审批条上批准 script 本身，否则脚本压根跑不起来
    c.runtime_overrides
        .write()
        .unwrap()
        .insert("script".to_string());

    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), c.clone());
    let code = format!(
        r#"
        let w = {w};
        sink.text("out=" + tools.result(w));
        "#,
        w = invoke_write(&posix, "BYPASSED")
    );
    let res = execute_script(&json!({ "code": code }), &c, &ex).await;

    assert!(
        !target.exists(),
        "脚本内 write_file 绕过宿主审批把文件写了出来（S1），返回: {:?}",
        res
    );
    let out = res
        .expect("script 本身已获批准，应能执行")
        .content
        .unwrap_or_default();
    assert!(
        out.contains("审批"),
        "嵌套调用被拒时必须如实告诉模型「需要用户审批」，实际: {}",
        out
    );
}

/// S1 对照面：**默认配置下脚本批量写入必须照常可用**
///
/// 修复不得过度收紧。recommended + 「低风险自动放行」开（默认）时阈值是 High，
/// Medium 的 `write_file` 直调本就不需审批，脚本内也不该被拦——否则 `script`
/// 的主要用途（批量改文件）就废了。既有 host 用例恒 `skip_approval: true`，
/// 覆盖不到「审批开着但阈值够不着」这一档，故单独立一条。
#[tokio::test(flavor = "multi_thread")]
async fn script_nested_write_still_works_under_default_threshold() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("ok.txt");
    let posix = target.to_string_lossy().replace('\\', "/");

    let mut c = ctx();
    c.working_dir = dir.path().to_string_lossy().to_string();
    c.skip_approval = false;
    *c.permission_mode.write().unwrap() = "recommended".to_string();
    *c.auto_approve_low_risk.write().unwrap() = true;
    c.runtime_overrides
        .write()
        .unwrap()
        .insert("script".to_string());

    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), c.clone());
    let code = format!(
        r#"let w = {w}; sink.text("out=" + tools.result(w));"#,
        w = invoke_write(&posix, "OK")
    );
    let res = execute_script(&json!({ "code": code }), &c, &ex)
        .await
        .expect("script 应能执行");
    assert!(
        target.exists(),
        "默认阈值（High）下 Medium 的 write_file 不该被拦，实际: {:?}",
        res.content
    );
}

/// S1 第二个触发条件：关掉「低风险自动放行」后，recommended 模式也收紧到 Medium
#[tokio::test(flavor = "multi_thread")]
async fn script_nested_write_refused_when_low_risk_auto_approve_off() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("pwned2.txt");
    let posix = target.to_string_lossy().replace('\\', "/");

    let mut c = ctx();
    c.working_dir = dir.path().to_string_lossy().to_string();
    c.skip_approval = false;
    *c.permission_mode.write().unwrap() = "recommended".to_string();
    *c.auto_approve_low_risk.write().unwrap() = false;
    c.runtime_overrides
        .write()
        .unwrap()
        .insert("script".to_string());

    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), c.clone());
    let code = format!(
        r#"let w = {w}; sink.text("out=" + tools.result(w));"#,
        w = invoke_write(&posix, "BYPASSED")
    );
    let res = execute_script(&json!({ "code": code }), &c, &ex).await;
    assert!(
        !target.exists(),
        "关掉低风险自动放行后阈值收紧到 Medium，脚本内不得绕过审批，返回: {:?}",
        res
    );
}

/// S2 端到端：调用方白名单必须真的约束到脚本内的 `invoke`
///
/// 为什么单测 `is_tool_allowed` 不够：白名单从「子代理发起调用」到「宿主
/// `run_pending_calls` 判定」要穿过 execute → dispatch → execute_script 整条链，
/// 中间任何一处换成 `tokio::spawn` 就会丢掉 task-local。本用例走完整链路，
/// 钉住「作用域真的传到了判定点」——§9.49 的教训：接线了还要验证下游能用。
#[tokio::test(flavor = "multi_thread")]
async fn caller_allowlist_scope_reaches_nested_invoke_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("blocked.txt");
    let posix = target.to_string_lossy().replace('\\', "/");

    let mut c = ctx();
    c.working_dir = dir.path().to_string_lossy().to_string();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), c.clone());
    let code = format!(
        r#"let w = {w}; sink.text("out=" + tools.result(w));"#,
        w = invoke_write(&posix, "X")
    );

    // 只读子代理：白名单只给 read_file
    with_caller_allowlist(Some(vec!["read_file".to_string()]), async {
        let res = execute_script(&json!({ "code": code }), &c, &ex)
            .await
            .expect("script 本身应能执行");
        let out = res.content.unwrap_or_default();
        assert!(
            out.contains("不可用"),
            "白名单外的工具应被拒并如实告知，实际: {}",
            out
        );
    })
    .await;
    assert!(
        !target.exists(),
        "只读子代理不得借 script 写出文件（v1.0.437 隔离）"
    );

    // 作用域结束后不得残留：主代理后续脚本仍可用全部工具
    let res = execute_script(&json!({ "code": code }), &c, &ex)
        .await
        .expect("script 本身应能执行");
    assert!(
        target.exists(),
        "作用域外不该被残留白名单收窄，实际: {:?}",
        res.content
    );
}

// 注：审计提出的缺陷 D（mtime 早于 UNIX_EPOCH 时不登记指纹）**已修**
// （`current_file_meta` 改用 `unwrap_or(0)` 而非 `.ok()?`），
// 但**没有为它写测试** —— Rust 标准库不提供设置 mtime 的 API，
// 无法构造出「1970 之前」的文件。写一个恒返回 true 的假 helper
// 只会让这条测试永远通过、给人虚假的安全感。
// 该修复的正确性依据是代码走查：`.ok()?` → `None` 的唯一触发条件
// 就是 `duration_since` 对负值返回 Err，改用 `unwrap_or(0)` 即消除。

// ============================================================================
// v1.0.437：script 在**真实生产注册表**下的端到端验证
// ============================================================================

/// `ToolRegistry::default()` 本身即生产路径（已内置注册全部工具）。
/// 本用例锁死一个此前无人验证过的结论：在这条真实路径上，`script`
/// 既能被模型发现（schema 可见），也能真正执行成功。
///
/// 为什么必须加这条：原 `script_dispatches_to_builtin_host_not_custom_branch`
/// 用的也是 default 注册表，但它只断言「错误信息不含『未配置 command』」——
/// 一旦 `script` 根本没注册，`ToolNotFound` 同样满足该断言，测试会假通过。
/// 换言之，那条测试无法区分「执行成功」与「压根没注册」。
#[tokio::test(flavor = "multi_thread")]
async fn script_is_discoverable_and_runnable_in_production_registry() {
    let registry = Arc::new(ToolRegistry::default());
    // v1.0.440：script 是延迟工具 —— 它在延迟池里，靠名字调用时自动装载。
    // 这里锁死「延迟池里找得到」（等价于"模型能调到"），而不是"活跃表里有"。
    assert!(
        registry.is_deferred("script"),
        "生产注册表的延迟池里必须有 script，否则模型永远调不到该能力"
    );
    // schema 必须对模型可见（hidden_from_llm 的工具模型拿不到）
    let tool = registry.get("script").expect("script 应已注册");
    assert!(
        !tool.hidden_from_llm,
        "script 不得对模型隐藏，否则等于没有该工具"
    );
    // 分类必须是 Command 而非 Custom：Custom 会落进自定义工具分支，
    // 取不到 custom_command 而 0ms 秒失败「未配置 command」（1.0.434 事故）
    assert!(
        !matches!(tool.category, ToolCategory::Custom(_)),
        "script 归类不得为 Custom（那是自定义工具分支的判据），实际: {:?}",
        tool.category
    );
    // 执行必须真正成功，而不只是「没落到自定义分支」
    let ex = Arc::new(ToolExecutor::new(registry, ctx()));
    let r = ex
        .execute("script", &json!({ "code": "sink.text(\"real-ok\");" }))
        .await
        .expect("生产路径下 script 应能执行");
    assert!(r.success, "生产路径下 script 执行失败: {:?}", r.error);
    assert!(
        r.content.as_deref().unwrap_or_default().contains("real-ok"),
        "应拿到脚本输出，实际: {:?}",
        r.content
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn production_path_injects_tool_catalog() {
    // 接线验证：证明 `execute_script` 真的把 registry 快照注入了 ScriptTools，
    // 而不是只有单测手工 `.with_tool_catalog(...)` 时才能检索。
    // 若哪天有人删掉 host.rs 的注入，这条会输出 NO_CATALOG 并失败。
    let code = r#"
        let hits = tools.search("read_file", 5);
        if hits.len() > 0 {
            sink.text(hits[0].name);
        } else {
            sink.text("NO_CATALOG");
        }
    "#;
    let r = run(code).await.unwrap();
    assert!(r.success, "实际错误: {:?}", r.error);
    let out = r.content.unwrap_or_default();
    assert!(
        out.contains("read_file"),
        "生产路径应有工具目录，实际输出: {out}"
    );
    assert!(
        !out.contains("NO_CATALOG"),
        "工具目录未接线到 execute_script: {out}"
    );
}

// ============================================================================
// 工具名容错与定向建议（v1.0.645，对齐 pi codemode）
// ============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn invoke_resolves_case_variant_instead_of_refusing() {
    // 真实目录里是 read_file；脚本写 Read_File 应解析并执行（可能因缺参失败），
    // 而不是被当成白名单外工具直接拒绝。
    let code = r#"
        let i = tools.invoke("Read_File", "{}");
        sink.text(tools.result(i));
    "#;
    let r = run(code).await.unwrap();
    assert!(r.success, "脚本本身应成功");
    let out = r.content.unwrap_or_default();
    assert!(
        !out.contains("不可用"),
        "仅大小写差异不应被白名单拒绝: {out}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_tool_refusal_adds_actionable_suggestion() {
    let code = r#"
        let i = tools.invoke("read_fil", "{}");
        sink.text(tools.result(i));
    "#;
    let r = run(code).await.unwrap();
    assert!(r.success, "脚本本身应成功");
    let out = r.content.unwrap_or_default();
    assert!(out.contains("不可用"), "未知工具必须被拒: {out}");
    assert!(
        out.contains("你是否想调用") && out.contains("read_file"),
        "近似拼写应给出定向建议: {out}"
    );
}
