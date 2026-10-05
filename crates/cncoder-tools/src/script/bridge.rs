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

/// 桥接函数统一返回类型
type ToolBridgeResult<T> = Result<T, Box<rhai::EvalAltResult>>;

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
    /// 已登记但**尚未执行**的调用（宿主每趟结束后 drain）
    calls: Arc<std::sync::Mutex<Vec<PendingCall>>>,
    /// 已登记过的**全部**调用（含已执行的），用于给每个调用一个稳定序号
    ///
    /// v1.0.428 引入：多趟求值下脚本会被反复重放，`all_calls` 让
    /// 「第 i 次调用」在整段生命周期中始终指向同一个工具调用，
    /// 结果向量与它严格同序对齐。
    all_calls: Arc<std::sync::Mutex<Vec<PendingCall>>>,
    /// `(工具名, 规范化参数)` → 稳定序号，用于**同参去重**
    ///
    /// # 为什么必须去重（这是多趟求值能否成立的前提）
    ///
    /// 多趟求值会把**同一段脚本**反复重放 —— 上一趟写过的 `tools.invoke`
    /// 下一趟会再执行一次。若照单全收，脚本里那句
    /// `let a = tools.invoke("read_file", ...)` 会被登记两次 → 工具重复执行、
    /// 序号错位、且永远有新调用导致停机条件不成立。
    ///
    /// 去重后：重放时的相同调用直接返回**原序号**（幂等、零额外开销），
    /// 只有真正的新调用（如翻到下一页）才会推进。
    call_index: Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>>,
    /// 真实结果（**累积追加**，与 `all_calls` 同序对齐）
    results: Arc<std::sync::Mutex<Vec<(bool, String)>>>,
    /// 自动分页读取的调用链：文件路径 → 已登记的页序号序列
    paging_chains: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<usize>>>>,
}

impl ScriptTools {
    /// 创建空的桥接
    pub fn new() -> Self {
        Self {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            all_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            call_index: Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            results: Arc::new(std::sync::Mutex::new(Vec::new())),
            paging_chains: Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
        }
    }

    /// 锁中毒时的统一报错
    fn lock_err<T>(what: &str) -> ToolBridgeResult<T> {
        Err(Box::new(rhai::EvalAltResult::ErrorRuntime(
            format!("tools 内部锁已中毒（{}）", what).into(),
            rhai::Position::NONE,
        )))
    }

    /// 登记一次调用，返回其**稳定序号**
    ///
    /// 【同参去重】`(工具名, 规范化参数)` 已登记过则直接返回原序号，
    /// 不再登记第二次 —— 详见字段 `call_index` 的说明。
    fn record(&self, name: &str, args_json: &str) -> ToolBridgeResult<i64> {
        // 参数必须是合法 JSON —— 在**脚本内**即时报错，
        // 好过把解析失败推迟到宿主侧（那时模型已拿不到上下文）
        let args: Value = serde_json::from_str(args_json).map_err(|e| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!("tools.call 的 args 必须是合法 JSON 字符串：{}", e).into(),
                rhai::Position::NONE,
            ))
        })?;

        // 用**序列化回写**的结果做键：这样 `{"a":1,"b":2}` 与
        // `{"b":2,"a":1}` 不会被当成两个不同调用（JSON 对象的键顺序无关语义）。
        let canonical = serde_json::to_string(&args).unwrap_or_else(|_| args_json.to_string());
        let key = format!("{}\u{1f}{}", name, canonical);

        if let Ok(idx) = self.call_index.lock() {
            // 优化路径：先无锁读一次，绝大多数重复调用在这里就返回了
            if let Some(&i) = idx.get(&key) {
                return Ok(i as i64);
            }
        }

        let mut pending = self.calls.lock().map_err(|_| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                "tools 内部锁已中毒".into(),
                rhai::Position::NONE,
            ))
        })?;
        let mut all = match self.all_calls.lock() {
            Ok(g) => g,
            Err(_) => return Self::lock_err("all_calls"),
        };
        let mut index = match self.call_index.lock() {
            Ok(g) => g,
            Err(_) => return Self::lock_err("call_index"),
        };

        // 二次确认：拿到写锁后可能有并发写入已登记同一个 key
        //
        // 【不可删】这不是冗余检查：无锁那次读与本次加锁之间存在窗口，
        // 并发登记同一参数时会把重复调用放进 `pending`。
        // 后果不是"多执行一次"那么简单 —— 多趟循环的停机条件是
        // 「本趟无新调用」，而重放每趟都会产生新调用，于是**永不停机**。
        if let Some(&i) = index.get(&key) {
            return Ok(i as i64);
        }

        let call = PendingCall {
            name: name.to_string(),
            args,
        };
        pending.push(call.clone());
        all.push(call);
        let idx = all.len() - 1;
        index.insert(key, idx);
        Ok(idx as i64)
    }

    /// 取出**本趟新登记**的调用，并清空登记区（drain 语义）
    ///
    /// # 【必须 drain，勿改】
    ///
    /// 每趟结束后宿主执行这里取到的批次；不 drain 就会把同一批反复执行。
    ///
    /// # 与 1.0.427 之前的区别
    ///
    /// 过去 drain 的隐含作用之一是「让第二轮的 `invoke` 从 0 重新编号」，
    /// 从而与 `results` 对齐。v1.0.428 起这个功能改由 [`ScriptTools::record`]
    /// 的**同参去重 + 稳定序号**承担 —— 去重保证重放时不产生新调用，
    /// 稳定序号保证对齐，二者叠加后 drain 只剩「取出本趟新调用」这一件事。
    ///
    /// 返回值**为空**是宿主判定「可以收尾」的**唯一**信号。
    pub fn take_calls(&self) -> Vec<PendingCall> {
        self.calls
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    /// **追加**执行结果（宿主在某趟插入到下一趟之间调用）
    ///
    /// # 为什么是追加而不是覆盖
    ///
    /// v1.0.428 引入多趟求值：第 k 趟关心的是**前 k-1 趟的全部结果**。
    /// 覆盖会让脚本在第 3 趟看不到第 1 趟的结果，数据依赖的分页就不成立。
    ///
    /// 追加顺序必须与 [`Self::take_calls`] 取出的批次顺序一致 ——
    /// `run_pending_calls` 保证按序返回，故 `results` 与 `all_calls` 始终同序。
    pub fn set_results(&self, items: Vec<(bool, String)>) {
        if let Ok(mut g) = self.results.lock() {
            g.extend(items);
        }
    }

    /// 读取第 i 个结果；该结果尚未就绪时返回 `None`
    ///
    /// 与脚本侧 [`Self::result`] 的区别：这里**不软失败**，
    /// 宿主侧的自动分页逻辑需要区分「还没结果」和「结果就是空串」。
    fn result_at(&self, i: usize) -> Option<String> {
        self.results
            .lock()
            .ok()
            .and_then(|g| g.get(i).map(|(_, text)| text.clone()))
    }

    /// **自动分页读取整份文件**：脚本层负责翻页，模型无需感知
    ///
    /// # 这就是「让脚本层自动做」的具体形态
    ///
    /// 另一种做法是往 `read_file` 的工具描述里写「大文件请用 offset/limit 分片」，
    /// 那等于把分页负担转嫁给模型：它要记得还有下一页、要算 offset、要决定何时停。
    /// 而现在契约是：**脚本想要整份文件，就调一次 `read_all`，其余交给宿主**。
    ///
    /// # 跨趟推进机制
    ///
    /// 每趟最多登记**一页**：
    ///
    /// ```text
    /// 第 1 趟：results 空 → 登记第 1 页 → 返回空文本
    /// 第 2 趟：拿到第 1 页 → 仍有后续 → 登记第 2 页 → 返回第 1 页内容
    /// 第 3 趟：拿到第 1、2 页 → ……
    /// 第 k 趟：最后一页没有后续 → 不再登记 → 宿主判定收尾，输出累计全文
    /// ```
    ///
    /// 「不再登记新调用」正是 [`super::host`] 结束多趟循环的判据。
    ///
    /// # 返回 map
    ///
    /// - `text`：已取到的正文（已剥离 `[FILE_READ_META]` / `[PAGING]` 等机器行）
    /// - `pages`：已取页数
    /// - `complete`：是否已读到文件末尾
    fn read_all(&self, path: &str, max_pages: i64) -> ToolBridgeResult<Dynamic> {
        let max_pages = max_pages.max(1).min(READ_ALL_MAX_PAGES as i64) as usize;
        // 与 read_file 的默认页行数保持一致：两处必须是同一个数，
        // 否则 next_offset 与实际页大小错位，会出现重复行或跳行。
        let page_limit = crate::executor::READ_PAGE_MAX_LINES;

        // ── 步骤 1：判断是否需要登记下一页 ──
        //
        // 刻意**先放锁再登记**：`record` 会去拿另外几把锁，
        // 持有 chains 锁去调它会引入锁顺序依赖（将来有人反向持有时即死锁）。
        let next_offset: Option<i64> = {
            let chains = match self.paging_chains.lock() {
                Ok(g) => g,
                Err(_) => return Self::lock_err("paging_chains"),
            };
            match chains.get(path) {
                None => Some(0),          // 尚未开始：登记首页
                Some(chain) if chain.is_empty() => Some(0),
                Some(chain) if chain.len() >= max_pages => None, // 已达页数上限
                Some(chain) => match chain.last().and_then(|&i| self.result_at(i)) {
                    Some(text) if paging_has_more(&text) => {
                        let n = paging_next_offset(&text);
                        if n >= 0 {
                            Some(n)
                        } else {
                            None
                        }
                    }
                    _ => None,
                },
            }
        };

        if let Some(offset) = next_offset {
            let args =
                serde_json::json!({ "file_path": path, "offset": offset, "limit": page_limit });
            let idx = self.record("read_file", &args.to_string())? as usize;
            let mut chains = match self.paging_chains.lock() {
                Ok(g) => g,
                Err(_) => return Self::lock_err("paging_chains"),
            };
            let chain = chains.entry(path.to_string()).or_default();
            if !chain.contains(&idx) {
                chain.push(idx);
            }
        }

        // ── 步骤 2：累计已就绪的页 ──
        let chain = {
            let chains = match self.paging_chains.lock() {
                Ok(g) => g,
                Err(_) => return Self::lock_err("paging_chains"),
            };
            chains.get(path).cloned().unwrap_or_default()
        };

        let mut text = String::new();
        let mut pages = 0usize;
        let mut all_ready = true;
        let mut last_ok = true;

        for (n, idx) in chain.iter().enumerate() {
            match self.result_at(*idx) {
                Some(t) => {
                    text.push_str(&strip_paging_lines(&t));
                    pages = n + 1;
                }
                None => all_ready = false,
            }
        }

        let complete = if all_ready && !chain.is_empty() {
            match self.result_at(*chain.last().unwrap()) {
                Some(t) => !paging_has_more(&t),
                None => false,
            }
        } else {
            false
        };
        if let Some(&last) = chain.last() {
            last_ok = self
                .results
                .lock()
                .ok()
                .and_then(|g| g.get(last).map(|(ok, _)| *ok))
                .unwrap_or(true);
        }

        let mut map = rhai::Map::new();
        map.insert("text".into(), Dynamic::from(text));
        map.insert("pages".into(), Dynamic::from(pages as i64));
        map.insert("complete".into(), Dynamic::from(complete));
        map.insert("ok".into(), Dynamic::from(last_ok));
        Ok(Dynamic::from(map))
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

/// `read_all` 允许的**最大页数**硬上限
///
/// 多趟求值每趟至少一次工具调用，页数是线性成本。上限存在的意义是：
/// 模型写错脚本（比如在循环里无限 `read_all`）时不至于耗尽时间预算。
const READ_ALL_MAX_PAGES: usize = 32;

/// 从 read_file 结果中取出 `[PAGING ...]` 段文本；没有则 `None`
fn paging_segment(text: &str) -> Option<&str> {
    let start = text.find("[PAGING ")?;
    let rest = &text[start..];
    let end = rest.find(']')?;
    Some(&rest[..end])
}

/// 文本里是否标记了「还有更多内容」
fn paging_has_more(text: &str) -> bool {
    paging_segment(text)
        .map(|seg| seg.contains("has_more=true"))
        .unwrap_or(false)
}

/// 下一页的起始 offset（0-based）；没有则 `-1`
///
/// `-1` 而非 0：0 是合法 offset（文件开头），用 0 表示「没有」无法区分。
fn paging_next_offset(text: &str) -> i64 {
    let digits: String = match text.find("next_offset=") {
        Some(p) => text[p + "next_offset=".len()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect(),
        None => return -1,
    };
    digits.parse::<i64>().unwrap_or(-1)
}

/// 剥离机器可读的元信息行，只留正文
///
/// 自动分页会把 N 页拼起来，若不剥离，正文里会混入 N 份
/// `[FILE_READ_META]` / `[PAGING]` —— 那既占 token 又干扰阅读。
fn strip_paging_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("[FILE_READ_META:")
            || t.starts_with("[PAGING ")
            || t.starts_with("[提示]")
        {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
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

    // ── tools.read_all(path, max_pages) -> map：自动分页读完整份文件 ──
    //
    // v1.0.428：把「大文件要分页」这件事从模型手里挪到脚本层。
    // 脚本不必算 offset、不必判断是否读完 —— 见 ScriptTools::read_all。
    engine.register_fn(
        "read_all",
        |tools: &mut ScriptTools, path: &str, max_pages: i64| tools.read_all(path, max_pages),
    );

    // ── 分页信号的解析辅助（供手写翻页循环的脚本用）──
    engine.register_fn("page_has_more", |text: &str| paging_has_more(text));
    engine.register_fn("page_next", |text: &str| paging_next_offset(text));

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
