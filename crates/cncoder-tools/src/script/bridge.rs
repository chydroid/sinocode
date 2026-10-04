//! `tools.call` 桥接：让 rhai 脚本调用现有工具。
//!
//! # 同步/异步桥接策略（本设计最关键的一处）
//!
//! rhai 是**同步**引擎，而 `ToolExecutor::execute` 是 `async fn`。
//! 直觉做法是在 rhai 回调里 `block_on` —— 但这会**死锁**：
//! `block_on` 阻塞当前线程，而 `execute` 需要 tokio worker 推进。
//! （即便用 `Handle::block_on` 能跑通，也会让脚本同步占用 worker，浪费并发槽。）
//!
//! 本模块采用**反向控制流**规避：
//!
//! 1. `tools.call(name, args_json)` **只登记请求并返回序号**，不执行任何工具；
//! 2. 首轮求值结束后，宿主按登记顺序 `await` 真实工具（可并发）；
//! 3. 结果写入共享结果槽，脚本**再次**求值读取结果并产出最终输出。
//!
//! 这与 pi 的 `Promise.all` 语义等价（都是「先描述、后执行」），
//! 但完全避开同步/异步互操作。
//!
//! 代价是脚本要跑两轮。这对模型是可解释的 —— 工具描述里明确告知：
//! `tools.call` 返回序号，`tools.result(i)` 在**第二轮**才可用。
//!
//! # 为什么 args 用 JSON 字符串而非自定义类型
//!
//! 最初尝试定义 `struct Json(Value)` 并实现 `rhai::CustomType`，
//! 但 rhai 的 `Variant` trait 被 `private::Sealed` 封闭，**无法手工实现**
//! （只能对 rhai 内置类型或 `rhai::serde` feature 的包装类型使用）。
//! 为避免为此启用 serde feature（扩大依赖面），
//! 改用「脚本侧传 JSON 字符串」—— `serde_json` 本就是本 crate 的既有依赖。

use std::sync::Arc;

use rhai::{Dynamic, Engine, Scope};
use serde_json::Value;

use super::engine::{CallOutcome, ScriptError, ScriptLimits};
use crate::executor::ToolExecutor;
use crate::types::ToolExecutionResult;

/// 一次已登记的工具调用
#[derive(Debug, Clone)]
pub struct PendingCall {
    /// 工具名
    pub name: String,
    /// 参数
    pub args: Value,
}

/// 脚本可访问的桥接对象（以 `tools` 常量注入 scope）
///
/// 注册为自定义类型而非闭包，因为 rhai 的 `register_fn` 要求
/// `SendSync + 'static` —— **闭包不能捕获外部状态**。
/// 把状态放进 `Arc` 再包成类型实例注入 scope，是 rhai 的标准做法。
#[derive(Debug, Clone)]
pub struct ScriptTools {
    /// 已登记的调用（宿主在首轮结束后读取）
    calls: Arc<std::sync::Mutex<Vec<PendingCall>>>,
    /// 真实结果（第二轮注入后脚本可读），每项为 `(是否成功, 结果文本)`
    results: Arc<std::sync::Mutex<Vec<(bool, String)>>>,
}

impl ScriptTools {
    /// 创建空的桥接
    pub fn new() -> Self {
        Self {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            results: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    /// 登记一次调用，返回其序号
    fn record(&self, name: &str, args_json: &str) -> Result<i64, Box<rhai::EvalAltResult>> {
        // 参数必须是合法 JSON —— 在**脚本内**即时报错，
        // 好过把解析失败推迟到宿主侧（那时模型已拿不到上下文）
        let args: Value = serde_json::from_str(args_json).map_err(|e| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!("tools.call 的 args 必须是合法 JSON 字符串：{}", e).into(),
                rhai::Position::NONE,
            ))
        })?;

        let mut g = self.calls.lock().map_err(|_| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                "tools 内部锁已中毒".into(),
                rhai::Position::NONE,
            ))
        })?;
        g.push(PendingCall {
            name: name.to_string(),
            args,
        });
        Ok((g.len() - 1) as i64)
    }

    /// 取出已登记的调用，**并清空登记区**（drain 语义）
    ///
    /// # 【必须 drain 而非 clone，勿改】
    ///
    /// 两阶段会对**同一段脚本**求值两次，故第二轮里 `tools.invoke` 会
    /// **再次执行**。若此处只 clone 不清空，第二轮的 `invoke` 会把新调用
    /// 追加到第一轮之后，于是第二轮拿到的序号整体后移：
    ///
    /// ```text
    /// 第一轮：invoke → 序号 0                    → 宿主执行 → results.len()=1
    /// 第二轮：invoke → 序号 1（错！应为 0）→ tools.result(1) 越界（共 1 个）
    /// ```
    ///
    /// 实测症状：`tools.result(1) 索引越界（共 1 个结果）`，
    /// 且**所有**多调用/两阶段用例同时失败。
    ///
    /// 清空后第二轮的 `invoke` 从 0 重新编号，与 `results` 一一对应。
    pub fn take_calls(&self) -> Vec<PendingCall> {
        self.calls
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    /// 写入结果（宿主在真实执行后调用）
    pub fn set_results(&self, items: Vec<(bool, String)>) {
        if let Ok(mut g) = self.results.lock() {
            *g = items;
        }
    }

    /// 脚本内读取第 i 个结果
    ///
    /// # 【两阶段语义，勿改】
    ///
    /// 两阶段对**同一段脚本**求值两次，故第一轮求值时 `results` **必然为空**
    /// （宿主还没执行工具）。若此时报错，脚本会在第一轮就中断，
    /// 永远走不到第二轮 —— 所以「未就绪」必须软失败。
    ///
    /// 故 `results` 为空时返回**空串**；真正的越界错误留到第二轮
    /// （那时 `results` 非空，若索引仍越界则说明脚本确实写错了）。
    ///
    /// 注：`bridge_tests::results_readable_only_after_host_fills_them`
    /// 钉死了这一行为。
    fn result(&self, i: i64) -> Result<String, Box<rhai::EvalAltResult>> {
        let g = self.results.lock().map_err(|_| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                "tools 内部锁已中毒".into(),
                rhai::Position::NONE,
            ))
        })?;
        if g.is_empty() {
            // 第一轮：结果尚未就绪，返回空串让脚本继续跑完
            return Ok(String::new());
        }
        match g.get(i.max(0) as usize) {
            Some((_, text)) => Ok(text.clone()),
            None => Err(Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!(
                    "tools.result({}) 索引越界（共 {} 个结果）。\
                     提示：tools.invoke 返回的序号才可用于 tools.result。",
                    i,
                    g.len()
                )
                .into(),
                rhai::Position::NONE,
            ))),
        }
    }

    /// 脚本内查询第 i 个调用是否成功
    ///
    /// 第一轮返回 `false`（结果尚未就绪），语义同 [`Self::result`]。
    fn ok(&self, i: i64) -> Result<bool, Box<rhai::EvalAltResult>> {
        let g = self.results.lock().map_err(|_| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                "tools 内部锁已中毒".into(),
                rhai::Position::NONE,
            ))
        })?;
        Ok(g.get(i.max(0) as usize).map(|(ok, _)| *ok).unwrap_or(false))
    }

    /// 已登记的调用数
    fn count(&self) -> i64 {
        self.calls.lock().map(|g| g.len() as i64).unwrap_or(0)
    }

    /// [`Self::count`] 的宿主侧版本（供测试断言 drain 语义）
    pub fn count_public(&self) -> usize {
        self.calls.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// 结果数（第二轮才有值）
    fn result_count(&self) -> i64 {
        self.results.lock().map(|g| g.len() as i64).unwrap_or(0)
    }
}

impl Default for ScriptTools {
    fn default() -> Self {
        Self::new()
    }
}

/// 脚本输出收集器（以 `sink` 常量注入 scope）
#[derive(Debug, Clone)]
pub struct OutputSink(Arc<std::sync::Mutex<String>>);

impl OutputSink {
    /// 创建空收集器
    pub fn new() -> Self {
        Self(Arc::new(std::sync::Mutex::new(String::new())))
    }

    /// 追加输出
    pub fn push_str(&self, s: &str) {
        if let Ok(mut g) = self.0.lock() {
            g.push_str(s);
        }
    }

    /// 取当前输出
    pub fn snapshot(&self) -> String {
        self.0.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Default for OutputSink {
    fn default() -> Self {
        Self::new()
    }
}

/// 注册脚本 API 到引擎
///
/// 注册的函数**全部无副作用**（`tools.call` 只登记，不执行工具），
/// 因此不存在「脚本中途部分执行」的中间态 —— 要么全部登记后由宿主执行，
/// 要么宿主不执行。这让失败可回滚，也让副作用语义清晰。
///
/// # 为什么没有 `store_view` 参数
///
/// 脚本里 `store` 是**注入 scope 的常量**（`ScriptStoreView` 实例），
/// rhai 的方法解析在调用时从 scope 取它 —— 注册期不需要持有实例。
/// 真正需要保证的是「写入只落暂存区」，那由 `ScriptStoreView` 自身
/// 的实现与宿主的提交时机共同保证（见 `store.rs`）。
pub fn register_api(engine: &mut Engine, _limits: &ScriptLimits) {
    // ── tools.invoke(name, args_json) -> i64：登记调用，返回序号 ──
    //
    // 【实测坑】方法名**不能**叫 `call` —— rhai 把它当保留语法关键字，
    // 解析为函数调用并报 "Data type incorrect: string (expecting Fn)"。
    // 故用 `invoke`（语义也更贴切：本工具确实是在宿主侧执行）。
    engine.register_fn("invoke", |tools: &mut ScriptTools, name: &str, args_json: &str| {
        tools.record(name, args_json)
    });

    // ── tools.result(i) -> String：读第 i 个结果 ──
    engine.register_fn("result", |tools: &mut ScriptTools, i: i64| tools.result(i));

    // ── tools.ok(i) -> bool：第 i 个调用是否成功 ──
    engine.register_fn("ok", |tools: &mut ScriptTools, i: i64| tools.ok(i));

    // ── tools.count() -> i64：已登记调用数 ──
    engine.register_fn("count", |tools: &mut ScriptTools| tools.count());

    // ── tools.result_count() -> i64：结果数 ──
    engine.register_fn("result_count", |tools: &mut ScriptTools| tools.result_count());

    // ── text / text_line：追加输出（详见 register_output_api 的实测说明）──
    register_output_api(engine);

    // 让 rhai 认识桥接类型（`tools.xxx()` 方法解析需要）
    engine.register_type::<ScriptTools>();

    // ── store / load：跨调用共享数据（仅成功时提交）──
    register_store_api(engine);
}

/// 注册 store API（`store.set` / `store.load` / `store.remove` / `store.keys`）
///
/// 单独成函数而非内联在 `register_api`，是为了让「写入需宿主提交」
/// 这一关键语义在代码结构上就可见。
///
/// # 为什么没有 `view` 参数
///
/// 注册的是**方法**（首参为 `&mut ScriptStoreView`），rhai 会在调用时
/// 从 scope 里取那个常量实例 —— 注册期不需要也不该持有它。
/// 持有反而会诱使实现「在注册期就写点东西进 store」，那正是要禁止的。
pub fn register_store_api(engine: &mut Engine) {
    // ── store.set(key, value) ──
    //
    // 【实测坑】方法名不能叫 `store` —— 与注入的常量名 `store` 冲突，
    // rhai 解析 `store.set(...)` 时会去找自由函数而报 "Function not found"。
    // 故用 `set`。
    //
    // 值用 `Dynamic` 而非字符串：这样脚本可以直接写
    // `store.set("k", [1, 2, 3])`，由宿主侧序列化成 JSON 存储
    // （`store::dynamic_to_json` 负责，无法序列化的类型会得到明确报错）。
    engine.register_fn(
        "set",
        |view: &mut super::store::ScriptStoreView, key: &str, value: Dynamic| {
            let json = super::store::dynamic_to_json(&value)?;
            view.store(key, Some(json))
        },
    );

    // ── store.remove(key)：等价于 pi 的 store(key, undefined) ──
    engine.register_fn("remove", |view: &mut super::store::ScriptStoreView, key: &str| {
        view.store(key, None)
    });

    // ── store.load(key) -> Dynamic：键不存在时返回 ()（rhai 的 unit）──
    //
    // 返回 `Dynamic` 而非 String：脚本可直接对结果取字段/索引，
    // 无需自己 parse。缺失键返回 unit，脚本可用 `== ()` 判断。
    engine.register_fn("load", |view: &mut super::store::ScriptStoreView, key: &str| {
        match view.load(key) {
            Some(json) => super::store::json_to_dynamic(&json),
            None => Ok(Dynamic::from(())),
        }
    });

    // ── store.keys() -> Array：列出所有键（便于脚本自省）──
    engine.register_fn(
        "keys",
        |view: &mut super::store::ScriptStoreView| -> Result<Dynamic, Box<rhai::EvalAltResult>> {
            let mut keys: Vec<Dynamic> = view
                .load_keys()
                .into_iter()
                .map(Dynamic::from)
                .collect();
            keys.sort_by_key(|a| a.to_string());
            Ok(Dynamic::from_array(keys))
        },
    );

    engine.register_type::<super::store::ScriptStoreView>();
}

/// 注册输出 API（`text` / `text_line`）
///
/// # 【实测结论，勿轻易改动】
///
/// rhai **不会**自动把 scope 中的常量当作接收者。注册为「首参是该类型」
/// 的函数后，脚本里**必须显式写接收者**：
///
/// ```rhai
/// sink.text("hello");      // ✅ 可行
/// text("hello");           // ❌ Function not found
/// ```
///
/// 这与 `tools.call(...)` 的写法差异（前者带 `sink.` 前缀）已在
/// `docs/plan-script-tool.md` 的工具描述中明确告知模型。
///
/// 若未来希望脚本写裸 `text(...)`，需改用 `rhai::module` 或
/// `Engine::register_global_module` 包装 —— 那会引入新的生命周期约束，
/// 当前不值得。
pub fn register_output_api(engine: &mut Engine) {
    engine.register_fn("text", |sink: &mut OutputSink, v: Dynamic| {
        sink.push_str(&dynamic_to_string(&v));
    });

    engine.register_fn("text_line", |sink: &mut OutputSink, v: Dynamic| {
        sink.push_str(&dynamic_to_string(&v));
        sink.push_str("\n");
    });

    // 让 rhai 认识该类型（方法解析需要）
    engine.register_type::<OutputSink>();
}

/// 把一次真实工具执行结果转成脚本可见的 [`CallOutcome`]
pub fn to_outcome(result: &ToolExecutionResult, limits: &ScriptLimits) -> CallOutcome {
    let raw = match (&result.content, &result.error) {
        (Some(c), _) => c.clone(),
        (None, Some(e)) => e.clone(),
        (None, None) => String::new(),
    };

    to_outcome_raw(&raw, limits)
}

/// 按字节上限截断工具结果，保持 UTF-8 字符边界
pub fn to_outcome_raw(raw: &str, limits: &ScriptLimits) -> CallOutcome {
    if raw.len() <= limits.max_string_size {
        return CallOutcome {
            full: raw.to_string(),
            truncated: false,
            full_path: None,
        };
    }

    // 超限：保留首尾（与 finalize_output 策略一致）
    let head = limits.max_string_size / 2;
    let tail = limits.max_string_size.saturating_sub(head);
    let head_end = floor_boundary(raw, head);
    let tail_start = ceil_boundary(raw, raw.len().saturating_sub(tail));

    let mut out = String::with_capacity(limits.max_string_size);
    out.push_str(head_end);
    out.push_str("\n… [工具输出已截断] …\n");
    out.push_str(tail_start);

    CallOutcome {
        full: out,
        truncated: true,
        full_path: None,
    }
}

fn floor_boundary(s: &str, idx: usize) -> &str {
    if idx >= s.len() {
        return s;
    }
    let mut i = idx;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

fn ceil_boundary(s: &str, idx: usize) -> &str {
    if idx >= s.len() {
        return s;
    }
    let mut i = idx;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    &s[i..]
}

/// 校验工具是否可被脚本调用
///
/// 两个理由必须校验：
/// 1. **存在性** —— 否则模型可探测未文档化的内部工具名；
/// 2. **`hidden_from_llm`** —— 隐藏工具是「保留兼容但模型看不到」，
///    脚本能看到它们就等于绕过了该设计（如已废弃的 `search_content`/`git_status`）。
pub fn is_tool_allowed(executor: &ToolExecutor, name: &str) -> bool {
    executor
        .registry()
        .get(name)
        .map(|t| !t.hidden_from_llm)
        .unwrap_or(false)
}

/// Dynamic → String（字符串原样取，其他类型用 Display）
pub fn dynamic_to_string(v: &Dynamic) -> String {
    // 注意：Dynamic::try_cast 在本版本返回 Option<T>（不是 Result）
    if v.is_string() {
        v.clone().into_string().unwrap_or_default()
    } else if let Ok(c) = v.as_char() {
        c.to_string()
    } else {
        v.to_string()
    }
}

/// 在 scope 中注入只读常量
pub fn set_const<T: Clone + Send + Sync + 'static>(
    scope: &mut Scope<'_>,
    name: &str,
    value: T,
) {
    scope.push_constant(name, value);
}

/// 桥接层错误
pub fn bridge_error(msg: impl Into<String>) -> ScriptError {
    ScriptError::Internal(msg.into())
}
