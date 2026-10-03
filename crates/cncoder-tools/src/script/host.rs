//! 宿主侧 `script` 工具实现：把两阶段求值真正跑起来。
//!
//! 流程（与 `bridge.rs` 的反向控制流配套）：
//!
//! ```text
//! ① 解析参数 → 编译脚本（语法错误在此暴露，省一轮模型往返）
//! ② 第一轮求值：脚本登记 tools.invoke(...) 调用
//! ③ 宿主按登记顺序 await 真实工具（走同一个 ToolExecutor::execute）
//! ④ 回填结果 → 第二轮求值：脚本读 tools.result(i) 并 sink.text(...) 输出
//! ⑤ 输出封顶后进入模型上下文
//! ```
//!
//! # 安全要点（务必保持）
//!
//! - **第 ③ 步必须回调同一个 [`ToolExecutor::execute`]**，不得新建旁路，
//!   否则 script 就成了绕过权限/审批链的通道。
//! - **禁止 script 递归调用 script**：脚本里 `tools.invoke("script", ...)`
//!   会让脚本能自己套自己，绕过所有资源上限。故显式拒绝。
//! - 工具名走 [`is_tool_allowed`] 白名单（拒绝隐藏工具与不存在的工具）。

use std::time::{Duration, Instant};

use rhai::Scope;
use serde_json::Value;

use super::bridge::{
    is_tool_allowed, register_api, set_const, to_outcome, OutputSink, ScriptTools,
};
use super::engine::{finalize_output, ScriptEngine, ScriptLimits};
use crate::error::{ToolError, ToolResult};
use crate::executor::ToolExecutor;
use crate::types::{ToolContext, ToolExecutionResult};

/// `script` 工具名
pub const SCRIPT_TOOL_NAME: &str = "script";

/// 脚本最大嵌套深度：禁止 script 递归调用 script
///
/// 脚本里可以 `tools.invoke("script", ...)`，但那会形成自嵌套。
/// 本项目在**白名单层**直接拒绝该名字（见 [`execute_script`]），
/// 此常量仅作文档锚点与将来的深度计数预留。
const MAX_SCRIPT_NESTING: usize = 0;

/// `max_output_tokens` 换算后字节预算的**下界**（R13-DEP-002）
///
/// 低于此值时 `finalize_output` 放不下"省略 N 字节"标记，只能退化为纯截断，
/// 失去 head/tail 语义。256 字节足够容纳标记并保留两端各若干字符。
const MIN_OUTPUT_BUDGET_BYTES: usize = 256;

/// `timeout_ms` 下界：过小（如 0）会让 deadline 立即到期，脚本必然被杀
const MIN_TIMEOUT_MS: u64 = 100;

/// `timeout_ms` 上界：防止模型传入极大值导致脚本几乎无法被中断
const MAX_TIMEOUT_MS: u64 = 600_000;

/// `script` 工具参数
#[derive(Debug, Clone)]
pub struct ScriptArgs {
    /// 脚本源码
    pub code: String,
    /// 资源上限
    pub limits: ScriptLimits,
}

impl ScriptArgs {
    /// 从 JSON 参数解析
    ///
    /// 参数：
    /// - `code`（必需）：rhai 脚本源码
    /// - `timeout_ms`（可选）：硬超时，默认 60000
    /// - `max_output_tokens`（可选）：模型可见输出预算，默认 10000 token
    pub fn from_json(args: &Value) -> ToolResult<Self> {
        let code = args
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments {
                tool: SCRIPT_TOOL_NAME.to_string(),
                message: "script 工具缺少必需参数 'code'".to_string(),
            })?
            .to_string();

        // 输出预算按 token → 字节换算（约 4 字节/token，中文偏保守）
        //
        // R13-DEP-002：模型可自由传该值，故两道防护缺一不可：
        // 1. `checked_mul`：debug 下 `t * 4` 溢出即 panic（release 绕成天文数字）；
        // 2. 下界钳制：预算过小会让 finalize_output 无法表达"省略"语义
        //    （已在 engine.rs 侧做安全降级，这里再钳一道以保证语义正常）。
        let max_output_bytes = args
            .get("max_output_tokens")
            .and_then(Value::as_u64)
            .and_then(|t| t.checked_mul(4))
            .map(|b| b as usize)
            .map(|b| b.clamp(MIN_OUTPUT_BUDGET_BYTES, usize::MAX))
            .unwrap_or(ScriptLimits::default().max_output_bytes);

        // 超时同理：0 会让 deadline 立即到期，脚本必然被杀；
        // 过大的值则让脚本近乎无法被中断，故设上界。
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .filter(|t| *t >= MIN_TIMEOUT_MS)
            .unwrap_or(ScriptLimits::default().timeout_ms)
            .min(MAX_TIMEOUT_MS);

        let mut limits = ScriptLimits::with_timeout_ms(timeout_ms);
        limits.max_output_bytes = max_output_bytes;

        Ok(Self { code, limits })
    }
}

/// 执行 `script` 工具
///
/// 见模块文档的流程说明。
/// # 为什么要 `Box::pin`（**因类型递归**，与栈大小无关）
///
/// 本函数体包含「两轮 rhai 求值 + N 次工具执行」，其中会回调
/// `ToolExecutor::execute`；而 `execute` 的分发链里又有本函数
/// → 构成**类型层面**的递归。Rust 要求递归的 async fn 必须 boxing，
/// 否则 future 类型大小无法确定，**编译不过**。
///
/// 注意：rhai 求值本身已放进 `spawn_blocking`（因其 `Engine` 非 `Send`），
/// 所以这里 boxing 不会与那个约束冲突。
///
/// ## 曾有一段错误的注释（已修正，勿回退）
///
/// 原注释称「`executor.execute` 的 future 体积很大，整条链叠起来超出
/// tokio worker 的 2MiB 栈，实测 STATUS_STACK_OVERFLOW」，并据此在
/// `run_pass` 里自建 16MiB 线程。
///
/// **该归因是错的**，实测数据：
/// - `execute_inner` 的 future 仅 **3,664 字节**（0.0035 MiB）；
/// - 在**自建 64MiB 线程**上同样溢出 → 排除「栈太小」；
/// - 入口深度计数显示 `execute` 只进入 **1 次** → 排除「无限递归」；
/// - 真正的根因是 `resolve_path` 在 `working_dir` 退化为空时的
///   **无限递归**（R13-DEEP-004），已在其自身处修复。
///
/// 也就是说：本文件的 16MiB 自建线程**并非修复所必需**。它保留下来是因为
/// 「rhai `Engine` 非 `Send` ⇒ 同步求值必须离开 async 上下文」这一条
/// **独立成立**且确实需要大栈线程；但请勿把它当作爆栈的修复。
pub fn execute_script<'a>(
    args: &'a Value,
    context: &'a ToolContext,
    executor: &'a ToolExecutor,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolResult<ToolExecutionResult>> + Send + 'a>>
{
    Box::pin(execute_script_inner(args, context, executor))
}

async fn execute_script_inner(
    args: &Value,
    _context: &ToolContext,
    executor: &ToolExecutor,
) -> ToolResult<ToolExecutionResult> {
    let start = Instant::now();
    let parsed = ScriptArgs::from_json(args)?;

    let tools = ScriptTools::new();

    // ── ② 第一轮求值：登记工具调用 ──
    //
    // 【关键】第一轮用**独立的 sink**，其输出**必须丢弃**。
    // 第一轮 `results` 尚未就绪（`tools.result` 一律返回空串、`tools.ok` 一律 false），
    // 此刻产出的任何输出都是「假的」。若与第二轮共用一个 sink，模型会看到
    // 同一段内容出现两次（实测 `ok_reflects_tool_success` 得到 "FAILEDFAILED"）。
    //
    // 无工具调用时，两轮完全等价（无结果可读），故直接沿用第一轮输出即可，
    // 不必再跑第二遍 —— 也就不存在「重复输出」的问题。
    let sink = OutputSink::new();
    if let Err(msg) = run_pass(
        parsed.code.clone(),
        parsed.limits.clone(),
        tools.clone(),
        sink.clone(),
    )
    .await
    {
        return Ok(ToolExecutionResult::failure(SCRIPT_TOOL_NAME, msg));
    }

    let pending = tools.take_calls();
    let has_calls = !pending.is_empty();
    tracing::debug!("[script] 第一轮完成：登记 {} 次调用", pending.len());

    // ── ③ 宿主执行真实工具 ──
    if has_calls {
        let results = run_pending_calls(pending, executor).await;
        tools.set_results(results);
    }

    // ── ④ 第二轮求值：读结果并产出最终输出 ──
    //
    // 有调用时：用**全新的 sink** 重跑同一段脚本，只有这一轮基于真实结果的
    // 输出才进入模型上下文（第一轮的假输出已被丢弃）。
    let output_text = if has_calls {
        let sink2 = OutputSink::new();
        if let Err(msg) = run_pass(
            parsed.code.clone(),
            parsed.limits.clone(),
            tools.clone(),
            sink2.clone(),
        )
        .await
        {
            return Ok(ToolExecutionResult::failure(SCRIPT_TOOL_NAME, msg));
        }
        sink2.snapshot()
    } else {
        sink.snapshot()
    };

    // ── ⑤ 输出封顶 ──
    let raw_output = output_text;
    if raw_output.is_empty() {
        return Ok(ToolExecutionResult::failure(
            SCRIPT_TOOL_NAME,
            "脚本未产生输出 —— 请用 sink.text(...) 追加内容（注意必须写 sink. 前缀）。",
        ));
    }

    let outcome = finalize_output(raw_output, &parsed.limits);
    let mut result = ToolExecutionResult::success(SCRIPT_TOOL_NAME, outcome.output);
    result.duration_ms = start.elapsed().as_millis() as u64;
    if outcome.truncated {
        result
            .metadata
            .insert("truncated".to_string(), "true".to_string());
    }
    Ok(result)
}

/// 单轮求值：编译 + 执行，跑在**大栈线程**上
///
/// # 为什么需要自建线程
///
/// **rhai 的 `Engine` / `Dynamic` 不是 `Send`**（内部用 `Rc` 与裸指针缓存）
/// → future 不能在 `.await` 期间持有它们 → 同步求值必须整段离开 async 上下文。
/// 自建 `std::thread` 天然满足这一点，且栈大小可指定。
///
/// 另有一个**独立成立**的好处：脚本超时被 `max_operations` 熔断、或 rhai 自身
/// 出现深递归时，爆掉的是这条专用线程的栈，而不是 tokio worker 的栈。
///
/// ## 曾有一段错误的注释（已修正，勿回退）
///
/// 原注释写「tokio blocking 线程栈只有 2MiB，而 `executor.execute` 的状态机
/// 本身就很深（executor.rs 14000+ 行），实测经 script 调工具时
/// STATUS_STACK_OVERFLOW」，并把自建线程当作**爆栈修复**。
///
/// **该归因是错的**：在 64MiB 线程上跑同一路径**仍然溢出**，
/// 且实测 `execute_inner` future 只有 3,664 字节。
/// 真正根因是 `resolve_path` 无限递归（R13-DEEP-004），已在那边修好。
///
/// 保留 16MiB 栈的理由只剩上面那两条（脱离 async 上下文 + 隔离故障），
/// 不再是「修爆栈」。
///
/// 返回：`Ok(Ok(()))` 成功 / `Ok(Err(msg))` 编译或运行错误 / `Err(_)` 线程 panic。
///
/// # R13-DEP-003：外层看门狗（防止 blocking 线程被永久占住）
///
/// rhai 自身的熔断（`on_progress` + `max_operations`）只覆盖**求值阶段**。
/// 但本函数末尾的 `join()` 是**无期限阻塞等待**：若线程卡在求值之外的地方
/// （如 runtime 构建异常、future 死锁），`spawn_blocking` 的线程会被**永久占住**。
/// tokio blocking 池默认上限 512 个线程 —— 反复调用 script 即可耗尽，
/// 之后所有 `spawn_blocking`（含其他工具）都会排队卡死。
///
/// 故在 `await` 侧加一层看门狗：超时即返回错误，**不**等待 join 完成。
/// 残余的线程可能仍会跑完并自行退出（它不持有任何需要回收的资源，
/// 全部产出都已写进 `tools` / `sink` 这两个 `Arc` 槽）。
async fn run_pass(
    code: String,
    limits: ScriptLimits,
    tools: ScriptTools,
    sink: OutputSink,
) -> Result<(), String> {
    // 看门狗预算 = 脚本自身预算 + 编译/启动余量，再加 1s 宽限。
    // 只比脚本 deadline 稍长，故不会误杀正常脚本（正常脚本会先自行结束）。
    let timeout_ms = limits.timeout_ms;
    let watchdog = Duration::from_millis(timeout_ms).saturating_add(Duration::from_secs(1));

    let fut = tokio::task::spawn_blocking(move || {
        // 16MiB：rhai 深递归/超限时优先爆这条专用线程的栈
        std::thread::Builder::new()
            .name("cncoder-script".to_string())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let mut se = ScriptEngine::new(limits.clone());
                register_api(se.engine_mut(), &limits);

                let ast = match se.compile(&code) {
                    Ok(a) => a,
                    Err(e) => return Err(format!("脚本编译失败: {}", e)),
                };

                // Engine 构造完就固定在本线程，后续求值不再跨线程
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => return Err(format!("创建脚本运行时失败: {}", e)),
                };

                rt.block_on(async {
                    let mut scope = Scope::new();
                    set_const(&mut scope, "tools", tools);
                    set_const(&mut scope, "sink", sink);
                    se.eval_with_scope(&mut scope, &ast)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                })
            })
            .map_err(|e| format!("创建脚本线程失败: {}", e))?
            .join()
            .map_err(|_| "脚本线程 panic".to_string())?
    });

    // R13-DEP-003：看门狗 —— 不无限期等待 join()，避免占死 blocking 线程。
    match tokio::time::timeout(watchdog, fut).await {
        Ok(res) => {
            // spawn_blocking 返回 Result<T, JoinError>，其中 T 是线程闭包的返回值：
            // Ok(Ok(())) = 成功，Ok(Err(msg)) = 编译/运行错误，Err = 线程 panic。
            res.map_err(|e| format!("脚本执行线程异常: {}", e))?
        }
        Err(_) => Err(format!(
            "脚本执行超时（上限 {}ms），已中止等待",
            timeout_ms
        )),
    }
}

/// 按登记顺序执行工具调用
///
/// # 递归防护
///
/// 显式拒绝 `script` 工具的自调用（`MAX_SCRIPT_NESTING == 0` 即不允许嵌套）。
/// 若放开门户，脚本可 `tools.invoke("script", ...)` 无限套娃，
/// 每个嵌套层都会新建引擎、绕过单层资源上限。
async fn run_pending_calls(
    pending: Vec<super::bridge::PendingCall>,
    executor: &ToolExecutor,
) -> Vec<(bool, String)> {
    let mut out = Vec::with_capacity(pending.len());

    for call in pending {
        // 白名单：拒绝隐藏工具、不存在的工具
        if !is_tool_allowed(executor, &call.name) {
            out.push((
                false,
                format!(
                    "工具 '{}' 不可用（不存在，或未对模型公开）",
                    call.name
                ),
            ));
            continue;
        }

        // 递归防护：禁止 script 调 script（否则可无限套娃，绕过单层资源上限）
        if MAX_SCRIPT_NESTING == 0 && call.name == SCRIPT_TOOL_NAME {
            out.push((
                false,
                "script 工具不支持递归调用自身（会导致资源上限失效）".to_string(),
            ));
            continue;
        }

        // ★ 安全底线：走与模型直调**完全相同**的 execute 入口 ★
        // 这确保权限检查、审批流、文件串行队列等全部生效。
        tracing::debug!("[script] 执行工具 {}", call.name);
        // 【为何 Box::pin】类型递归：execute → … → execute_script → execute。
        // boxing 后状态机在堆上，栈上只留指针。
        match Box::pin(executor.execute(&call.name, &call.args)).await {
            Ok(res) => {
                let outcome = to_outcome(&res, &ScriptLimits::default());
                out.push((res.success, outcome.full));
            }
            Err(e) => {
                // 工具级错误（如参数非法/权限拒绝）不应中断整个脚本 ——
                // 把它作为该次调用的失败结果交给脚本，脚本可自行判断。
                out.push((false, format!("工具执行失败: {}", e)));
            }
        }
    }

    out
}

/// 构造 `script` 工具定义（供注册到 registry）
pub fn build_tool() -> crate::types::Tool {
    use crate::types::{RiskLevel, Tool, ToolCategory};

    let code_desc = concat!(
        "rhai 脚本源码。可用 API：",
        "tools.invoke(name, args_json) 登记调用并返回序号；",
        "tools.result(i) 读结果（第二轮才可读）；",
        "tools.ok(i) 判断成功；",
        "tools.count() 已登记数；",
        "tools.result_count() 结果数；",
        "sink.text(v) / sink.text_line(v) 追加输出（必须写 sink. 前缀）。",
        "args_json 须为合法 JSON 字符串。"
    );

    let tool = Tool::new(
        SCRIPT_TOOL_NAME,
        concat!(
            "执行一段受限脚本，可多次调用其他工具并在脚本内过滤结果，只把摘要返回给模型。",
            "适合：需要调用同一工具多次、批量处理、或对大输出做筛选聚合的场景。",
            "简单场景直接调工具即可，不必用脚本。"
        ),
        ToolCategory::Custom("script".to_string()),
        RiskLevel::High,
    );

    let mut tool = tool;
    // 注：json! 宏内的字符串若含裸 { } 会被误解析，故先构造 description 常量再引用
    tool.parameters = serde_json::json!({
        "type": "object",
        "properties": {
            "code": { "type": "string", "description": code_desc },
            "timeout_ms": {
                "type": "integer",
                "description": "硬超时（毫秒），默认 60000"
            },
            "max_output_tokens": {
                "type": "integer",
                "description": "进入模型上下文的输出预算（token），默认 10000"
            }
        },
        "required": ["code"]
    });

    // 脚本能调其他工具，风险等同被调工具，故需审批；
    // 脚本自身已在沙箱内，不设 parallelizable（脚本内已可顺序登记多次）。
    tool.requires_approval = true;
    tool.parallelizable = false;
    tool.default_timeout_secs = 120;

    tool.system_prompt_snippet = Some(
        "批量调用或过滤大输出时用 script：脚本内先 tools.invoke 登记多次调用，再读 tools.result 过滤聚合，最后 sink.text 输出摘要。"
            .to_string(),
    );

    tool.usage_guidelines = vec![
        "tools.invoke 只登记不执行；真实结果在第二轮 tools.result(i) 才可读".to_string(),
        "输出必须写 sink.text(...) —— 写裸 text(...) 会报 Function not found".to_string(),
        "args 必须是合法 JSON 字符串，形如 {\"path\":\"a.txt\"}（需转义双引号）".to_string(),
    ];

    tool
}
