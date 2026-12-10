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

use super::bridge::{is_tool_allowed, register_api, set_const, OutputSink, ScriptTools};
use super::engine::{finalize_output, ScriptEngine, ScriptLimits};
use crate::error::{ToolError, ToolResult};
use crate::executor::ToolExecutor;
use crate::types::{ToolContext, ToolExecutionResult};

/// `script` 工具名
pub const SCRIPT_TOOL_NAME: &str = "script";

/// 脚本最大嵌套深度：禁止 script 递归调用 script
///
/// 脚本里可以 `tools.invoke("script", ...)`，但那会形成自嵌套。
/// 第一道防线在白名单层（[`run_pending_calls`] 直接拒绝该名字）。
const MAX_SCRIPT_NESTING: usize = 0;

// R13-DEP-006：嵌套深度按**调用链**计数（而非全局）
//
// tokio task-local：值随 task 传递，`spawn_blocking` 的线程内不可见。
// 嵌套的 script 调用走的是 `run_pending_calls` → `executor.execute`，
// 处于同一 task，故能看到深度。
//
// # 为什么不能用全局 `AtomicU32`（实测踩坑，勿改）
//
// 最初用进程级 `static SCRIPT_DEPTH: AtomicU32`，结果 16 个测试互相干扰：
// 并发跑的用例在入口处看到彼此的深度，全部被误拒。
// **那不是测试的缺陷，而是真实的生产风险** ——
// `run_subagents_parallel` 会让多个子代理共享同一个 `Arc<ToolExecutor>`
// 并发调工具，两个**互不相干**的 script 调用会互相「看见」并误拒。
//
// 深度是**调用链**的属性（谁调用了我），不是**进程**的属性。
// 进程级计数把「并发」错当成了「嵌套」。
tokio::task_local! {
    /// 当前调用链上的 script 层数（进入后为 1，顶层为 0）
    static SCRIPT_DEPTH: std::cell::Cell<u32>;
}

/// 读取当前调用链的深度；无 task-local 上下文（最外层入口）时视为 0
fn current_depth() -> u32 {
    SCRIPT_DEPTH.try_with(|d| d.get()).unwrap_or(0)
}

/// `max_output_tokens` 换算后字节预算的**下界**（R13-DEP-002）
///
/// 低于此值时 `finalize_output` 放不下"省略 N 字节"标记，只能退化为纯截断，
/// 失去 head/tail 语义。256 字节足够容纳标记并保留两端各若干字符。
const MIN_OUTPUT_BUDGET_BYTES: usize = 256;

/// `timeout_ms` 下界：过小（如 0）会让 deadline 立即到期，脚本必然被杀
const MIN_TIMEOUT_MS: u64 = 100;

/// `timeout_ms` 上界：防止模型传入极大值导致脚本几乎无法被中断
const MAX_TIMEOUT_MS: u64 = 600_000;

/// 求值趟数上限（多趟循环的硬兜底）
///
/// # 取值依据
///
/// 一趟 = 一次脚本重放 + 一批工具执行。正常脚本停得很快：
/// 固定数量的调用在第 2 趟就收尾（`invoke` 去重后不再产生新调用）。
///
/// 只有**数据依赖**的循环才需要更多趟 —— 典型是 [`super::bridge`] 里
/// `read_all` 的自动分页，它每趟只登记**一页**。
///
/// 【v1.0.429 修】原先此值为 12，而 `READ_ALL_MAX_PAGES` 是 32 ——
/// **上限彼此不可达**：`read_all(path, 32)` 在 20 页文件上永远读不完，
/// 而 `READ_ALL_MAX_PAGES` 是个够不到的死常量（且宿主注释当时还写着
/// 「READ_ALL_MAX_PAGES 已把页数封顶，故这里给足余量即可」，与代码相反）。
/// 故本值必须 ≥ `READ_ALL_MAX_PAGES + 1`（多出的 1 趟用于「不再登记」的收尾）。
///
/// 之所以仍要设上限：趟数失控会让 `script` 变成一个隐藏的长任务，
/// 模型表面上只调了一次工具，实际在外面跑很久。
const MAX_PASSES: usize = super::bridge::READ_ALL_MAX_PAGES + 1;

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
/// ## R13-DEP-006：深度检查在此处，而非 `execute_script_inner`
///
/// 必须在**进入 async 之前**判定：超限时直接返回一个已完成的
/// `ToolExecutionResult`，不构造任何 future。否则嵌套调用的 future
/// 会把外层的 task-local scope 一并带进来，深度判断失去意义。
pub fn execute_script<'a>(
    args: &'a Value,
    context: &'a ToolContext,
    executor: &'a ToolExecutor,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolResult<ToolExecutionResult>> + Send + 'a>>
{
    // 语义：MAX_SCRIPT_NESTING = 0 表示「顶层（1 层）放行、不许嵌套」。
    // 故超限条件是「当前深度 > MAX」，不是「>= MAX」——
    // 后者会把工具本身也禁掉。
    let depth = current_depth();
    if depth as usize > MAX_SCRIPT_NESTING {
        return Box::pin(async move {
            Ok(ToolExecutionResult::failure(
                SCRIPT_TOOL_NAME,
                format!(
                    "script 嵌套深度超限（当前 {} 层，上限 {} 层）—— \
                     脚本不得通过 tools.invoke(\"script\", ...) 调用自身",
                    depth, MAX_SCRIPT_NESTING
                ),
            ))
        });
    }
    let next = std::cell::Cell::new(depth + 1);
    Box::pin(SCRIPT_DEPTH.scope(next, execute_script_inner(args, context, executor)))
}

async fn execute_script_inner(
    args: &Value,
    _context: &ToolContext,
    executor: &ToolExecutor,
) -> ToolResult<ToolExecutionResult> {
    let start = Instant::now();
    let parsed = ScriptArgs::from_json(args)?;

    // R13-DEP-005：整次调用的**总预算**。
    //
    // 【为什么必须有】脚本的 `timeout_ms` 只在 `run_pass` 内部生效（rhai 的
    // `on_progress` deadline）。而 `run_pending_calls` 夹在两轮 `run_pass`
    // **之间**，完全不受它约束 —— 于是：
    //
    // ```text
    // 模型写 N 个 tools.invoke("run_command", …)
    //   → 串行执行，每个工具自身默认超时 120s
    //   → 最坏 N × 120s，与声明的 60s 毫无关系
    // ```
    //
    // N=20 就是 40 分钟。声明的超时形同虚设，且模型的等待时间完全不可预期。
    // 故此处显式建立**覆盖全程**的 deadline，两轮求值与工具批次都从它取剩余时间。
    let total_budget = Duration::from_millis(parsed.limits.timeout_ms);
    let deadline = start + total_budget;

    // v1.0.429：注入执行上下文，使 `tools.grep_lines` 能复用
    // 与 read_file 完全相同的路径校验（NUL / 路径遍历 / 受保护文件 / 项目根）。
    // 用 `executor.context` 而非本函数的 `_context` 参数：
    // 脚本内调用的工具走的是 executor 那一份，必须与它们口径一致。
    // v1.0.574：注入工具目录快照，让脚本内可 `tools.search` / `tools.describe`。
    // 用值快照而非 registry 引用：多趟求值重放同一段脚本时，若中途 MCP 工具
    // 上线导致检索结果变化，脚本会在不同轮次登记出不同的调用，破坏确定性。
    let tools = ScriptTools::new()
        .with_context(std::sync::Arc::new(executor.tool_context().clone()))
        .with_deadline(deadline)
        .with_tool_catalog(super::bridge::build_tool_catalog(executor));

    // store 视图：读已提交的会话数据，写入只落在暂存区。
    // 两轮共用同一个 view —— 脚本在第二轮应能看到自己第一轮写的内容。
    // 真正的 commit 在函数末尾（且仅在成功时），见 store.rs 的语义说明。
    let store_view = super::store::ScriptStoreView::new(executor.script_store().snapshot());

    // ── ② 多趟求值：登记 → 执行 → 回填 → 再求值，直到不再产生新调用 ──
    //
    // # 为什么必须有「多趟」而不是固定两趟
    //
    // 固定两趟下，第 2 趟只能读第 1 趟登记的结果，**不可能**根据结果再决定
    // 下一次调用 —— 而「读完第 1 页再决定读第 2 页」恰恰是大文件处理的全部
    // 工作量所在。于是分页只能塞进 read_file 的工具描述里，让模型一页一页
    // 手动请求（每次往返都要把结果搬进上下文）。
    //
    // 多趟之后，脚本自己就能把这件事做完：模型只调用一次 script，
    // 脚本在沙箱里翻完所有页，只把摘要交回来。
    //
    // # 停机条件（三者任一）
    //
    // 1. 本趟**没有登记任何新调用** —— 唯一的正常收尾信号。
    //    得益于 `ScriptTools::record` 的同参去重，脚本被重放时重复执行同一句
    //    `tools.invoke` 不会产出新调用；只有真正的新调用才推进下一趟。
    // 2. 达到 [`MAX_PASSES`] —— 兜底，防止脚本自我循环。
    // 3. 预算耗尽（deadline 或批次被截断）—— 已取得的结果仍然会被用起来。
    //
    // # 为什么要每次都用**新的 sink**
    //
    // 每趟都是对同一段脚本的完整重放，若共用 sink，同一段内容会被重复追加。
    // 用「最后一趟的输出」即可：那趟读过所有已回填的结果，内容最完整。
    let mut budget_exhausted = false;
    let mut passes = 0usize;
    let mut round_capped = false;
    let output_text: String;

    loop {
        let pass_sink = OutputSink::new();
        let window = if budget_exhausted {
            OUTPUT_FINALIZE_GRACE
        } else {
            remaining(deadline)
        };

        if let Err(msg) = run_pass(
            parsed.code.clone(),
            parsed.limits.clone(),
            tools.clone(),
            pass_sink.clone(),
            store_view.clone(),
            window,
        )
        .await
        {
            // 失败 → 写入丢弃（不 commit），保持 store 干净
            return Ok(ToolExecutionResult::failure(SCRIPT_TOOL_NAME, msg));
        }

        let pending = tools.take_calls();
        if pending.is_empty() {
            // 正常收尾：本趟没有新调用
            output_text = pass_sink.snapshot();
            break;
        }
        tracing::debug!("[script] 第 {} 趟登记 {} 次调用", passes + 1, pending.len());

        // 兜底 2：趟数上限。注意即使到达上限，也已经跑完了一趟求值，
        // 本趟输出是「基于现有结果的、能拿到的最好结果」，比报错更有用。
        if passes >= MAX_PASSES {
            round_capped = true;
            output_text = pass_sink.snapshot();
            break;
        }
        passes += 1;

        // 兜底 3：预算已耗尽却还在申请新调用 —— 不再执行工具，
        // 直接用本趟输出收尾（脚本会看到空结果，自行降级）。
        if budget_exhausted {
            output_text = pass_sink.snapshot();
            break;
        }

        // ── 宿主执行真实工具 ──
        //
        // 受总预算约束：预算耗尽时**中止剩余调用**，但已完成的结果照常回填 ——
        // 脚本因此仍能看到部分数据并产出摘要，比整批丢弃更有用。
        let batch = run_pending_calls(pending, executor, remaining(deadline)).await;
        tools.set_results(batch.results);
        if batch.exhausted {
            budget_exhausted = true;
        }
    }

    // ── ⑤ 输出封顶 ──
    let raw_output = output_text;
    if raw_output.is_empty() {
        // 无输出 = 脚本没有完成它的职责 → 写入丢弃（不 commit）
        return Ok(ToolExecutionResult::failure(
            SCRIPT_TOOL_NAME,
            "脚本未产生输出 —— 请用 sink.text(...) 追加内容（注意必须写 sink. 前缀）。",
        ));
    }

    // ── ⑥ 提交 store 写入（**仅在走到这里才提交**）──
    //
    // 上面每一条 `return` 都是失败路径（编译错、运行错、超时、空输出），
    // 它们都不会执行到这行 —— 这正是「仅成功时提交」的实现方式：
    // 不用额外的 success 标志位，而是让控制流本身保证。
    //
    // 提交失败（容量超限等）**不**让整个脚本失败：脚本的输出已经算出来了，
    // 为一个辅助功能把主结果丢掉不划算。只记日志并告知模型。
    let writes = store_view.take_writes();
    let mut store_failed: Option<String> = None;
    if !writes.is_empty() {
        if let Err(e) = executor.script_store().commit(writes) {
            tracing::warn!("[script] store 提交失败（本次写入已丢弃）: {}", e);
            store_failed = Some(e);
        }
    }

    let outcome = finalize_output(raw_output, &parsed.limits);
    let mut result = ToolExecutionResult::success(SCRIPT_TOOL_NAME, outcome.output);
    result.duration_ms = start.elapsed().as_millis() as u64;
    if outcome.truncated {
        result
            .metadata
            .insert("truncated".to_string(), "true".to_string());
    }
    // 让模型知道「这批工具没跑完」，否则它会误以为结果就是全部
    if budget_exhausted {
        result
            .metadata
            .insert("budget_exhausted".to_string(), "true".to_string());
    }
    if round_capped {
        // 达到趟数上限：结果可能不完整（例如 ScriptTools::read_all 还没翻完所有页）。
        // 必须显式告知 —— 模型若以为已经读到文件末尾，会基于残缺数据下结论。
        result.metadata.insert(
            "round_capped".to_string(),
            format!(
                "达到 {} 趟上限，脚本可能未跑完（结果可能不完整）",
                MAX_PASSES
            ),
        );
    }
    if let Some(e) = store_failed {
        result.metadata.insert("store_commit_failed".to_string(), e);
    }
    Ok(result)
}

/// 距总 deadline 的剩余时间，下限 1ms
///
/// 下限的作用：`tokio::time::timeout` 传 `Duration::ZERO` 会立即超时，
/// 而「刚好用完预算」与「预算早就不够」在语义上等价，直接返回 0 会让
/// 收尾逻辑误判。用 1ms 让两者都走同一条正常的超时路径。
fn remaining(deadline: Instant) -> Duration {
    deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1))
}

/// 预算耗尽后仍给脚本的收尾窗口（纯计算 + 输出，不含工具执行）
const OUTPUT_FINALIZE_GRACE: Duration = Duration::from_millis(500);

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
/// 本身就很深（executor/），实测经 script 调工具时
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
/// # `window`：本轮可用的时间预算
///
/// R13-DEP-005：预算由调用方传入（从整次调用的总 deadline 派生），
/// 而非本函数自行 `limits.timeout_ms` —— 否则每一轮都拿到完整预算，
/// 总时长会变成 `N轮 × 预算`。
///
/// 看门狗 = `window` + 1s 宽限，只比脚本 deadline 稍长，故不会误杀正常脚本
/// （正常脚本会先自行结束）。
async fn run_pass(
    code: String,
    limits: ScriptLimits,
    tools: ScriptTools,
    sink: OutputSink,
    store_view: super::store::ScriptStoreView,
    window: Duration,
) -> Result<(), String> {
    // 脚本自身的 rhai deadline 也要跟着收窄：否则 Engine 构造时按
    // `limits.timeout_ms` 算 deadline，而实际只剩 window，
    // 内层熔断会形同虚设（外层看门狗虽能兜住，但报错信息会误导模型）。
    let effective = ScriptLimits {
        timeout_ms: (window.as_millis() as u64).clamp(1, limits.timeout_ms),
        ..limits.clone()
    };
    let timeout_ms = effective.timeout_ms;
    let watchdog = window.saturating_add(Duration::from_secs(1));

    let fut = tokio::task::spawn_blocking(move || {
        // 16MiB：rhai 深递归/超限时优先爆这条专用线程的栈
        std::thread::Builder::new()
            .name("sinocode-script".to_string())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let mut se = ScriptEngine::new(effective.clone());
                register_api(se.engine_mut(), &effective);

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
                    set_const(&mut scope, "store", store_view);
                    se.eval_with_scope(&mut scope, &ast)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                })
            })
            .map_err(|e| format!("创建脚本线程失败: {}", e))?
            .join()
            .map_err(|_| "脚本线程 panic".to_string())?
    });

    // R13-DEP-003：看门狗 —— 不无限期等待 join()，让调用方能按时拿到超时错误。
    //
    // 【它做不到什么】超时只是**放弃等待**：`spawn_blocking` 的线程与
    // `sinocode-script` 线程都还在跑，Rust 无法强杀线程。所以宿主侧的长耗时
    // 操作必须自己看 deadline（见 `ScriptTools::with_deadline` / `grep_lines`），
    // 否则「已超时」的脚本仍会在后台把整份文件扫完。
    match tokio::time::timeout(watchdog, fut).await {
        Ok(res) => {
            // spawn_blocking 返回 Result<T, JoinError>，其中 T 是线程闭包的返回值：
            // Ok(Ok(())) = 成功，Ok(Err(msg)) = 编译/运行错误，Err = 线程 panic。
            res.map_err(|e| format!("脚本执行线程异常: {}", e))?
        }
        Err(_) => Err(format!(
            "脚本执行超时（本轮上限 {}ms），已中止等待",
            timeout_ms
        )),
    }
}

/// 并发执行一批工具调用，结果与登记序号**严格一一对应**
///
/// # 递归防护
///
/// 显式拒绝 `script` 工具的自调用（`MAX_SCRIPT_NESTING == 0` 即不允许嵌套）。
/// 若放开门户，脚本可 `tools.invoke("script", ...)` 无限套娃，
/// 每个嵌套层都会新建引擎、绕过单层资源上限。
///
/// # R13-DEP-008：并发化
///
/// 原为顺序执行，而 script 的核心价值恰恰是「批量」——
/// 顺序执行让 N 次调用的耗时线性累加，抵消了工具本可并行带来的收益。
///
/// ## 为什么并发是安全的（逐条核实，不是假设）
///
/// 1. **同文件写仍串行**：`lock_affected_files` 在**每个 `execute` 内部**
///    取锁（`executor/` `match_tool_and_execute_inner`），且多把锁按
///    **规范化路径字典序**获取 → 经典 AB-BA 死锁不可能发生。
///    这套机制本就是为「并行子代理共享同一 executor」设计的，
///    script 并发只是它的又一个调用方。
/// 2. **结果索引不乱序**：`join_all` 保序返回，与 `invoke` 登记顺序严格对齐。
///    这是硬要求 —— 脚本按 `tools.result(i)` 取值，乱序即数据错乱。
/// 3. **共享状态均已用锁保护**：`result_cache` / `recent_calls` /
///    `file_queue` / `permission_rules` 全是 `Arc<Mutex<..>>` 或 `Arc<RwLock<..>>`。
/// 4. **总预算仍能中止**：每个 future 各自套 `timeout(剩余预算)`，
///    并发不改变「总时长受 deadline 约束」这一事实。
///
/// ## 并发度上限
///
/// 不做无界并发 —— 模型可能写 500 个 `invoke`，那会瞬间占满连接池与文件句柄。
/// `MAX_CONCURRENT_CALLS` 限制同时在飞的数量，超出的分批等待。
/// 分批用 `buffer_unordered` 的替代：`chunks` + 逐批 `join_all`。
///
/// 返回值第二项 `exhausted` 供宿主透出给模型，避免它误以为结果就是全部。
async fn run_pending_calls(
    pending: Vec<super::bridge::PendingCall>,
    executor: &ToolExecutor,
    budget: Duration,
) -> PendingBatch {
    let deadline = Instant::now() + budget;
    let total = pending.len();

    // ── 第 1 阶段：同步判定（零成本，不占并发槽）──
    //
    // 白名单拒绝、递归防护、预算已耗尽 —— 这三类都不需要真正执行工具，
    // 且判定是纯 CPU 的。先做完可以让后续只为「真的要跑」的调用占并发槽。
    //
    // 预分配的 `slots` 与 `pending` **等长且同序**，故并发写入不会错位。
    let mut slots: Vec<Option<(bool, String)>> = vec![None; total];
    // R13-DEP-008：按**连续同类段**切分，段内并发、段间保持登记顺序。
    //
    // 【为什么不按 parallelizable 分成两堆】曾那样做过，实测**破坏了顺序**：
    // 脚本写 `write a → read a → write b → read b` 时，分堆会让 2 个 read
    // 全部先跑（并发段）、再跑 2 个 write（串行段）—— 顺序整个颠倒，
    // `read a` 读到的是旧内容，且**完全静默**（没有报错，只是结果不对）。
    //
    // 正确语义是「保持脚本声明的先后」：
    // - 连续的只读调用 → 合成一段并发（它们互不干扰，安全）
    // - 任何有副作用的调用 → 自成一段，串行，且**不能被跨越**
    let mut segments: Vec<Segment> = Vec::new();
    let mut exhausted = false;
    let mut skipped = 0usize;
    // v1.0.645：拒绝分支的定向建议候选，懒构造一次（只在真有拒绝时才拍目录）
    let mut reject_candidates: Option<Vec<String>> = None;

    for (idx, call) in pending.into_iter().enumerate() {
        // 预算检查放在白名单之前：白名单拒绝是零成本的，
        // 不必因预算耗尽而把它标成「未执行」—— 那会让模型误判失败原因。
        if Instant::now() >= deadline {
            exhausted = true;
            skipped += 1;
            continue;
        }

        // 白名单：拒绝隐藏工具、不存在的工具
        if !is_tool_allowed(executor, &call.name) {
            // v1.0.645：复用主对话的定向纠错建议（executor/args_truncate），
            // 脚本里写错工具名时不至于只拿到一句无方向的拒绝、模型盲目重试。
            let candidates = reject_candidates.get_or_insert_with(|| {
                super::bridge::build_tool_catalog(executor)
                    .into_iter()
                    .map(|e| e.name)
                    .collect()
            });
            let suggestion = crate::executor::format_tool_suggestion(&call.name, candidates);
            slots[idx] = Some((
                false,
                format!(
                    "工具 '{}' 不可用（不存在，或未对模型公开）{}",
                    call.name, suggestion
                ),
            ));
            continue;
        }

        // 递归防护：禁止 script 调 script（否则可无限套娃，绕过单层资源上限）
        // 注：这是第一道防线；`execute_script` 入口另有深度计数兜底（R13-DEP-006）。
        if MAX_SCRIPT_NESTING == 0 && call.name == SCRIPT_TOOL_NAME {
            slots[idx] = Some((
                false,
                "script 工具不支持递归调用自身（会导致资源上限失效）".to_string(),
            ));
            continue;
        }

        // R13-DEP-008：**按 `parallelizable` 分流**。
        //
        // 只读工具（`parallelizable = true`）走并发；可能有副作用的
        // （`run_command` / `write_file` / `edit_file` 等）保持串行。
        //
        // 【为什么不一律并发】最初实现是「全部并发」，实测让
        // `parallelizable = false` 的命令也并发跑了 ——
        // 那等于**绕过工具自己声明的约束**：`run_command` 标成 false
        // 的理由就是「可能有副作用，需串行」（用户的 cd、环境变量、
        // 端口占用都假定命令一个个来）。
        //
        // 项目既有代码（`execute_batch`）按同一标记分流，保持一致。
        // 未知工具默认不可并发（安全优先，同 `execute_batch`）。
        let parallelizable = executor
            .registry()
            .get(&call.name)
            .map(|t| t.parallelizable)
            .unwrap_or(false);

        if parallelizable {
            // 并发调用：接到上一段只读段（若也是只读段），否则另起一段
            match segments.last_mut() {
                Some(Segment::Parallel(v)) => v.push((idx, call)),
                _ => segments.push(Segment::Parallel(vec![(idx, call)])),
            }
        } else {
            // 副作用调用：自成一段，保证它与前后调用的先后关系
            segments.push(Segment::Serial((idx, call)));
        }
    }

    // ── 第 2 阶段：逐段执行（段内并发 / 段间顺序）──
    //
    // R13-DEP-007：并发段包在 `in_script_batch` 作用域内 ——
    // 脚本里的重复调用是**模型显式编排**，不属于 Doom Loop（无进展空转）。
    // 详见 `executor::in_script_batch` 上方的论证。
    //
    // 预算耗尽时**停止开新段**，但已完成段的结果保留（槽位已填）。
    'segments: for segment in segments {
        if Instant::now() >= deadline {
            exhausted = true;
            break 'segments;
        }
        match segment {
            Segment::Parallel(calls) => {
                crate::executor::in_script_batch_scope(async {
                    for chunk in calls.chunks(MAX_CONCURRENT_CALLS) {
                        let futures: Vec<_> = chunk
                            .iter()
                            .map(|(idx, call)| {
                                let call_budget = remaining(deadline);
                                // v1.0.426：走 `execute_for_script` 而非 `execute`，
                                // 让脚本拿到**未截断**的完整结果（Pi 式双额度）。
                                // 走的仍是同一个 execute_inner —— 权限/审批链完全不变，
                                // 只是结果里额外带回一份完整版本供脚本过滤。
                                let fut =
                                    Box::pin(executor.execute_for_script(&call.name, &call.args));
                                let name = call.name.clone();
                                async move {
                                    let outcome = match tokio::time::timeout(call_budget, fut).await
                                    {
                                        Ok(Ok(res)) => {
                                            let o = to_outcome_for_script(&res);
                                            CallResult::Done(res.success, o)
                                        }
                                        Ok(Err(e)) => {
                                            // 工具级错误（如参数非法/权限拒绝）不应中断
                                            // 整个脚本 —— 交给脚本自行判断。
                                            CallResult::Done(false, format!("工具执行失败: {}", e))
                                        }
                                        // R13-DEP-005：被总预算中止。**必须用独立变体**，
                                        // 不能拿「空文本 + 失败」当哨兵 —— 工具本身失败时
                                        // 文本也可能为空，两者会混淆。
                                        Err(_) => CallResult::BudgetCut,
                                    };
                                    (*idx, name, outcome)
                                }
                            })
                            .collect();
                        let results = futures::future::join_all(futures).await;
                        for (idx, name, outcome) in results {
                            match outcome {
                                CallResult::Done(ok, text) => slots[idx] = Some((ok, text)),
                                CallResult::BudgetCut => {
                                    exhausted = true;
                                    slots[idx] = Some((
                                        false,
                                        format!("工具 '{}' 未执行：脚本总时间预算已耗尽", name),
                                    ));
                                }
                            }
                        }
                    }
                })
                .await;
            }
            Segment::Serial((idx, call)) => {
                let call_budget = remaining(deadline);
                // 同上：脚本路径走双额度通道
                let fut = Box::pin(executor.execute_for_script(&call.name, &call.args));
                match tokio::time::timeout(call_budget, fut).await {
                    Ok(Ok(res)) => {
                        let o = to_outcome_for_script(&res);
                        slots[idx] = Some((res.success, o));
                    }
                    Ok(Err(e)) => {
                        slots[idx] = Some((false, format!("工具执行失败: {}", e)));
                    }
                    Err(_) => {
                        exhausted = true;
                        slots[idx] = Some((
                            false,
                            format!("工具 '{}' 未执行：脚本总时间预算已耗尽", call.name),
                        ));
                    }
                }
            }
        }
    }

    // 补齐未执行的槽位（预算在第 1 阶段就已耗尽的调用）
    //
    // 理由：这些调用**根本没有执行**，但它们仍占据一个序号，
    // 必须留下占位结果，否则 `tools.result(i)` 的索引会整体前移，
    // 脚本读到的将是**错位的数据**（这是本模块最不能出的错）。
    // 另用 metadata `budget_exhausted` 告知模型，使其不误以为结果完整。
    let mut out = Vec::with_capacity(total);
    for slot in slots {
        match slot {
            Some(v) => out.push(v),
            None => {
                exhausted = true;
                out.push((false, "该调用未执行：脚本总时间预算已耗尽".to_string()));
            }
        }
    }

    if exhausted && skipped > 0 {
        tracing::warn!(
            "[script] 时间预算耗尽：跳过 {} 次调用（总预算 {:?}）",
            skipped,
            budget
        );
    }

    PendingBatch {
        results: out,
        exhausted,
    }
}

/// 执行段：连续的同类调用合成一段
///
/// 这是并发化与**顺序正确性**的平衡点：
/// - `Parallel`：连续只读调用，互不干扰 → 可并发
/// - `Serial`：**单个**有副作用的调用 → 独占一段，保证与前后调用的先后
enum Segment {
    Parallel(Vec<(usize, super::bridge::PendingCall)>),
    Serial((usize, super::bridge::PendingCall)),
}

/// 单个工具调用的并发执行结果
enum CallResult {
    /// 已完成（`ok` 为工具自身成功与否，`text` 为脚本可见的结果文本）
    Done(bool, String),
    /// 被总预算中止（与「工具失败」必须区分）
    BudgetCut,
}

/// 同时在飞的工具调用数上限
///
/// 不做无界并发：模型可能写几百个 `invoke`，那会瞬间占满连接池与文件句柄。
/// 8 是权衡值 —— 足以让 I/O 密集调用（read_file/web_fetch）充分并行，
/// 又不会对子进程与网络造成突发压力。
const MAX_CONCURRENT_CALLS: usize = 8;

/// 一批工具调用的执行结果
struct PendingBatch {
    /// 每个调用的 `(是否成功, 结果文本)`，与脚本登记的序号一一对应
    results: Vec<(bool, String)>,
    /// 是否因总预算耗尽而未能执行全部调用
    exhausted: bool,
}

/// 取脚本应看到的工具结果文本（Pi 式双额度的脚本侧）
///
/// # 为什么不能直接用 `result.content`
///
/// 各工具在构造 `ToolExecutionResult` 时已按**模型额度**把内容截断
/// （`TRUNCATE_DEFAULT_MAX_BYTES` = 50KB / 2000 行）。脚本若直接读
/// `content`，拿到的就是模型看到的那份 —— 「沙箱内过滤」从此没有任何
/// token收益，只是把同一段截断数据换个格式再吐一遍。
///
/// # 优先级
///
/// 将工具执行结果转换为交给脚本的文本。
///
/// # 双额度模型（v1.0.426）
///
/// 本函数读取的 `result.content` 已经是**脚本可见额度**（1 MiB）下的产物：
/// [`crate::executor::execute_for_script`] 通过 task-local 标记，
/// 让共享截断原语把上限从模型额度（50KB）提升到脚本额度。
///
/// 因此「沙箱内过滤、只让摘要见模型」才真正成立 —— 脚本在最多 1 MiB 的
/// 原始数据上做聚合/过滤，模型只拿到脚本返回的那几十字节结论。
///
/// # 为什么这样做就够了
///
/// 曾经这里实现过一条「按内容指纹回查完整结果」的备用路径，但它是死的：
/// agent 层写入落盘存储的正是 `ToolExecutionResult.content` 本身，
/// 按自己的指纹反查永远只能查到自己。真正的瓶颈在**截断发生的位置**，
/// 而不在落盘环节 —— 放宽那里，本函数无需任何特殊处理即可受益。
///
/// # 上限
///
/// 脚本侧仍受 [`ScriptLimits::max_string_size`]（默认 1 MiB，对齐 Pi 的
/// bash 1MiB）约束 —— 完整不等于无限，rhai 字符串上限是硬边界。
fn to_outcome_for_script(result: &ToolExecutionResult) -> String {
    // 直接复用宿主的既有转换：`content`/`error` 二选一 + 1MiB 上限。
    // 不自己拼装这两条分支，是为了避免与 `to_outcome` 行为 divergent
    // （例如 error 分支漏掉大小上限）。本函数存在的意义在于——它是脚本
    // 侧读取额度的**唯一**收口，双额度的调整只需要改这里。
    super::bridge::to_outcome(result, &ScriptLimits::default()).full
}

/// 构造 `script` 工具定义（供注册到 registry）
pub fn build_tool() -> crate::types::Tool {
    use crate::types::{RiskLevel, Tool, ToolCategory};

    let code_desc = concat!(
        "rhai 脚本源码。可用 API：",
        "tools.grep_lines(path, needle) 流式扫描大文件，返回 {count, first, last, truncated, stopped_early, timed_out}（**大文件首选**，内存与文件大小无关；",
        "  timed_out=true 表示预算耗尽提前停扫，count 只是部分统计，不可当作总数）；",
        "tools.read_all(path, max_pages) 分页读全文，返回 {text, pages, complete, ok, clipped}（**仅小文件**；",
        "  clipped=true 表示 text 超出沙箱上限被截断、中间内容已丢失，须改用 grep_lines）；",
        "tools.page_has_more(text) / tools.page_next(text) 解析 read_file 的分页信号；",
        "tools.invoke(name, args_json) 登记调用并返回序号；tools.result(i) 读结果（等宿主执行完该轮，循环自动推进）；",
        "tools.result_json(i) 把 JSON 结果还原成对象/数组，可直接 r.total、r.items[0].name；非 JSON 结果会报错（改用 tools.result(i)），未就绪时为空对象，先用 tools.result_count() > i 守卫；",
        "tools.search(\"关键词\", 5) 检索可调用工具，返回 [{name, description, score}]；tools.describe(name) 返回 {name, description, parameters, declaration}，declaration 是比原始 schema 更省的调用声明，优先输出它；",
        "tools.ok(i) 判断成功；tools.count() 累计登记数；tools.result_count() 结果数；",
        "sink.text(v) / sink.text_line(v) 追加输出（必须写 sink. 前缀）；",
        "输出超预算时只保留首尾，中间字节直接丢弃且事后取不回来——请在脚本内先聚合再输出。",
        "store.set/k、store.load/k、store.remove/k、store.keys() 读写项目级存储（按工作目录隔离，仅脚本成功时提交）。",
        "args_json 须为合法 JSON 字符串。",
        "需用户审批的工具（按当前权限模式判定）在脚本内会被直接拒绝——脚本内没有审批条，请改在主对话中直接发起该工具。",
        "相同 (工具名, 参数) 的 invoke 自动去重，只执行一次；",
        "脚本可反复重放求值：某轮读到结果后又登记新调用，会继续下一轮，直到没有新调用。"
    );

    let tool = Tool::new(
        SCRIPT_TOOL_NAME,
        concat!(
            "执行受限脚本，可多次调用其他工具并在脚本内过滤结果，只把摘要返回给模型。",
            "适合重复调用同一工具、批量处理、筛选聚合大输出，或",
            "在沙箱内统计/检索大文件（用 tools.grep_lines 流式扫描，不把全文搬进上下文）。",
            "简单场景直接调工具即可。"
        ),
        // v1.0.434 致命 bug 修复：这里**绝不能**用 `ToolCategory::Custom(..)`。
        //
        // `Custom(_)` 是执行器里「自定义工具」分支的判据（executor/ 的工具分发：
        // `matches!(tool.category, ToolCategory::Custom(_))` → execute_custom_tool），
        // 而 execute_custom_tool 的第一件事就是取 `custom_command` —— 内置工具没有它，
        // 于是**每次调用都 0ms 秒失败**「自定义工具 'script' 未配置 command」。
        // 实测 2026-10-05 22:58:50 现场即如此：`script` 自 9082b57 引入起从未真正跑通过。
        //
        // 真正的自定义工具（config 里的 `[[tools.custom]]`）由
        // `register_custom_tools` 注册，必然带 `custom_command`；
        // `script` 的执行逻辑在内置分发里（`"script" => host::execute_script`），
        // 语义上是执行类工具，故归类 `Command`。
        ToolCategory::Command,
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
        "批量调用或过滤大输出时用 script：先 tools.invoke 登记调用，再 tools.result 过滤聚合，最后 sink.text 输出摘要。"
            .to_string(),
    );

    tool.usage_guidelines = vec![
        "tools.invoke 只登记不执行；结果等该轮工具执行完才可读，脚本会自动进入下一轮".to_string(),
        "工具返回 JSON 时用 tools.result_json(i) 直接按字段取值，别对 tools.result(i) 做字符串切割；\
         不确定工具名时先 tools.search(\"关键词\", 5)，再用 tools.describe(name) 查参数（declaration 字段比原始 schema 省 token）"
            .to_string(),
        "统计/检索大文件用 tools.grep_lines(path, needle)：流式扫描，内存与文件大小无关，\
         适合日志排查、统计命中、定位首末条；确需全文才用 read_all"
            .to_string(),
        "输出必须写 sink.text(...)，裸 text(...) 会报 Function not found".to_string(),
        "args 须为合法 JSON 字符串，形如 {\"path\":\"a.txt\"}（转义双引号）".to_string(),
        "store 用于跨 script 调用传数据（如分批读同一目录）；仅脚本成功时提交，中途失败则丢弃"
            .to_string(),
        "整个 script 调用（含所有工具执行与轮次）受 timeout_ms 总预算约束；\
         耗尽时仍能拿到已完成调用的结果"
            .to_string(),
    ];

    tool
}
