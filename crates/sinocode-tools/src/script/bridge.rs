//! `tools.invoke` 桥接：让 rhai 脚本调用现有工具。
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
//! 1. `tools.invoke(name, args_json)` **只登记请求并返回序号**，不执行任何工具；
//! 2. 首轮求值结束后，宿主按登记顺序 `await` 真实工具（可并发）；
//! 3. 结果写入共享结果槽，脚本**再次**求值读取结果并产出最终输出。
//!
//! 这与 pi 的 `Promise.all` 语义等价（都是「先描述、后执行」），
//! 但完全避开同步/异步互操作。
//!
//! 代价是脚本要跑两轮。这对模型是可解释的 —— 工具描述里明确告知：
//! `tools.invoke` 返回序号，`tools.result(i)` 在**第二轮**才可用。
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

use super::engine::{CallOutcome, ScriptLimits};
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

/// 脚本内工具检索用的目录条目（宿主装配时从 `ToolRegistry` 拍下的不可变快照）
///
/// 只保留模型需要的三个字段，避免把整个 `Tool`（含 `Arc`、权限策略、usage 计数）
/// 拖进脚本桥接层；`parameters` 保留原始 JSON Schema，供 `tools.describe` 按字段点取。
#[derive(Debug, Clone)]
pub struct ToolCatalogEntry {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// 从注册表构造脚本可见的工具目录
///
/// 过滤口径必须与 [`is_tool_allowed`] 一致 —— 隐藏工具、调用方白名单之外的工具
/// 都不该被脚本「检索到」：能查到却不能调，比查不到更容易让模型写错脚本。
pub fn build_tool_catalog(executor: &ToolExecutor) -> Vec<ToolCatalogEntry> {
    executor
        .registry()
        .visible_to_llm()
        .into_iter()
        .filter(|t| is_tool_allowed(executor, &t.name))
        .map(|t| ToolCatalogEntry {
            name: t.name,
            description: t.description,
            parameters: t.parameters,
        })
        .collect()
}

/// 工具名归一化：小写 + 只保留 ASCII 字母数字
///
/// `read-file` / `Read_File` / `read_file` 都归一化为 `readfile`，
/// 与 pi codemode 文档的「仅大小写/标点之差」判定一致。
fn normalize_tool_name(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 脚本可访问的桥接对象（以 `tools` 常量注入 scope）
///
/// 注册为自定义类型而非闭包，因为 rhai 的 `register_fn` 要求
/// `SendSync + 'static` —— **闭包不能捕获外部状态**。
/// 把状态放进 `Arc` 再包成类型实例注入 scope，是 rhai 的标准做法。
#[derive(Clone)]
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
    /// 执行上下文：流式接口需要它做**与 read_file 完全相同**的路径校验
    ///
    /// # 为什么必须有
    ///
    /// `grep_lines` 直接读文件，若不校验路径就等于给沙箱开了一个
    /// 「绕过项目根与受保护文件」的后门。复用 [`crate::executor::resolve_path`]
    /// 是唯一能保证「流式与普通工具权限语义一致」的做法。
    context: Option<Arc<crate::types::ToolContext>>,
    /// 整次 script 调用的总 deadline，供**宿主侧**长耗时操作自查
    ///
    /// rhai 的 `on_progress` 只在脚本字节码之间触发，管不到原生函数内部：
    /// `grep_lines` 一旦进入扫描循环，200 万行也要扫完才返回。
    /// 外层看门狗到时只是**停止等待**，线程仍在跑。故把 deadline 传进来，
    /// 让扫描回调自己按时间退出。
    deadline: Option<std::time::Instant>,
    /// 工具目录快照，支撑 `tools.search` / `tools.describe`
    ///
    /// 不注入时这两个 API 明确报错（而不是返回空结果） —— 静默返回空目录
    /// 会让模型以为「没有匹配工具」，比直接报错更难排查。
    tool_catalog: Option<Arc<Vec<ToolCatalogEntry>>>,
}

impl ScriptTools {
    /// 创建空的桥接
    pub fn new() -> Self {
        Self {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            all_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            call_index: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            results: Arc::new(std::sync::Mutex::new(Vec::new())),
            paging_chains: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            context: None,
            deadline: None,
            tool_catalog: None,
        }
    }

    /// 注入执行上下文（宿主在构造后调用）
    ///
    /// 没有它，流式接口无法做路径校验，只能被禁用。
    pub fn with_context(mut self, ctx: Arc<crate::types::ToolContext>) -> Self {
        self.context = Some(ctx);
        self
    }

    /// 注入整次调用的总 deadline（宿主在构造后调用）
    ///
    /// 不注入则宿主侧长耗时操作只受行数上限约束，不受时间约束。
    pub fn with_deadline(mut self, deadline: std::time::Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// 注入工具目录快照，启用 `tools.search` / `tools.describe`
    ///
    /// 目录是**值快照**而非 registry 引用：脚本执行过程中 MCP 工具可能上线、
    /// deferred 工具可能被激活，若实时读 registry 会让「同一段脚本重放」在
    /// 不同轮次看到不同的检索结果，破坏多趟求值的确定性。
    pub fn with_tool_catalog(mut self, catalog: Vec<ToolCatalogEntry>) -> Self {
        self.tool_catalog = Some(Arc::new(catalog));
        self
    }

    /// 把脚本里的工具名解析为目录中的规范名（pi codemode 的容错语义）
    ///
    /// 精确命中优先；否则归一化（小写 + 仅 ASCII 字母数字）后**恰好一个**
    /// 目录条目匹配才替换。0 个或多个匹配保留原名，交给宿主拒绝并给建议。
    ///
    /// 解析目标只能来自 `tool_catalog` —— 它已按 [`is_tool_allowed`] 过滤，
    /// 故不可能解析到隐藏工具或调用方白名单之外的工具。
    fn resolve_tool_name(&self, name: &str) -> String {
        let Some(catalog) = self.tool_catalog.as_deref() else {
            return name.to_string();
        };
        if catalog.iter().any(|e| e.name == name) {
            return name.to_string();
        }
        // v1.0.655：write_file 收编进 edit_file。脚本里写 "write_file" 时，
        // 通过 resolve_tool_name 的别名映射改写到 edit_file（若 catalog 里有
        // edit_file）。其他旧别名（create_file/new_file/...）同理。
        let canonical = crate::types::resolve_tool_name(name);
        if canonical != name && catalog.iter().any(|e| e.name == canonical) {
            return canonical.to_string();
        }
        let needle = normalize_tool_name(name);
        if needle.is_empty() {
            return name.to_string();
        }
        let mut hits = catalog
            .iter()
            .filter(|e| normalize_tool_name(&e.name) == needle);
        match (hits.next(), hits.next()) {
            (Some(entry), None) => entry.name.clone(),
            _ => name.to_string(),
        }
    }

    /// 是否已超出总预算
    fn expired(&self) -> bool {
        self.deadline
            .is_some_and(|d| std::time::Instant::now() >= d)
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
        // v1.0.645：大小写/标点容错 —— 与恰好一个可见工具仅大小写/标点之差的名字
        // 解析为该工具的规范名（pi codemode 的 `tools.Bash` = `tools.bash`）。
        // 解析发生在登记前，故同参去重键也用规范名：跨写法幂等。
        let name = self.resolve_tool_name(name);
        // 参数必须是合法 JSON —— 在**脚本内**即时报错，
        // 好过把解析失败推迟到宿主侧（那时模型已拿不到上下文）
        let args: Value = serde_json::from_str(args_json).map_err(|e| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!("tools.invoke 的 args 必须是合法 JSON 字符串：{}", e).into(),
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

    /// 脚本内**流式**筛选文件内容：宿主逐行匹配，脚本只拿统计
    ///
    /// # 为什么必须有这个（v1.0.429）
    ///
    /// [`Self::read_all`] 把每页 `push_str` 累成**单个字符串**，于是 500MB
    /// 的日志读到 1MiB 就被截断 —— **剩下 499MB 一个字节都拿不到**。
    /// 那不叫省 token，叫把数据永久丢在门外。
    ///
    /// 本接口改为「读一行 → 匹配 → 丢���这一行」：内存 O(一行)，
    /// 与文件大小**无关**，500MB 日志也只占一行内存。
    ///
    /// # 为什么回调是「字符串参数」而不是 rhai 函数
    ///
    /// 最初设计成 `|line| { ... }` 回调（rhai `FnPtr`），但那要求宿主
    /// 在扫描过程中反复调用 rhai 闭包，而闭包需要 `&Engine` + `&AST`
    /// 才能求值 —— 二者在 `bridge.rs` 里都拿不到（Engine 建在 `host.rs`）。
    ///
    /// 改为「宿主侧纯 Rust 匹配」后：
    /// - 绕开引擎依赖（`FnPtr::call` 收不到 `&Engine`）；
    /// - 扫描速度提升一个数量级（没有 200 万次闭包调用开销）；
    /// - 语义更贴合真实需求：脚本要的是「**有多少条命中 / 最后一条是什么**」，
    ///   而不是「对每行跑任意逻辑」。
    ///
    /// 需要逐行自定义逻辑时，脚本仍可用 [`Self::read_all`] 处理小文件。
    ///
    /// # 用法（rhai）
    ///
    /// ```rhai
    /// let r = tools.grep_lines("app.log", "ERROR");
    /// sink.text("错误数=" + r.count);
    /// sink.text("最后一条=" + r.last);
    /// ```
    ///
    /// # 安全
    ///
    /// 路径经 [`crate::executor::resolve_path`] 校验，与普通工具调用**同一套**
    /// 规则（NUL / 路径遍历 / 受保护文件 / 项目根）。不给流式开后门。
    ///
    /// # 为什么用**同步** IO（v1.0.429 的一个真实教训）
    ///
    /// 最初这函数走 async + `block_on`，测试直接 panic：
    /// `Cannot start a runtime from within a runtime` ——
    /// 因为脚本本来就在 `run_pass` 的 `rt.block_on` 里，**再建一个就是嵌套**。
    ///
    /// 脚本跑在专用线程（`sinocode-script`，16MiB 栈）上，那条线程不服务
    /// 任何 tokio worker，于是在那里做阻塞 IO 完全安全，且实现更简单。
    fn grep_lines(&self, path: &str, needle: &str) -> ToolBridgeResult<Dynamic> {
        let context = match self.context.as_ref() {
            Some(c) => c,
            // 没注入上下文 = 流式接口不可用。直接报错而不是静默降级，
            // 否则脚本会拿到"成功但 count=0"，那比报错难查得多。
            None => {
                return Err(Box::new(rhai::EvalAltResult::ErrorRuntime(
                    "grep_lines 不可用：执行上下文未注入".into(),
                    rhai::Position::NONE,
                )))
            }
        };

        // ── 沙箱安全关键（v1.0.429 修的真实漏洞）──
        //
        // 不能直接用 `self.context` 调 `resolve_path`：`resolve_path` 会先看
        // `current_tool_name` 是否在 `runtime_overrides` 里，是则走**宽松分支**
        // （只拒 `..`，**不检查项目根**）。
        //
        // 而 `script` 工具 `requires_approval = true`：用户批准后 agent 会把
        // `"script"` 插入 `runtime_overrides`，脚本执行期间
        // `current_tool_name` 正是 `Some("script")`。
        // 于是 `tools.grep_lines("C:/Users/.../.aws/credentials", "AKIA")`
        // **能读到项目外文件**，而同一脚本里 `tools.invoke("read_file", ...)`
        // 读同一路径会被拒（`current_tool_name` 被改写成 `"read_file"`，
        // 不在 overrides 里，走严格分支）。
        //
        // 即 `grep_lines` 会成为比 `read_file` **更宽松**的后门。
        // 更糟的是 `current_tool_name` 全局粘滞（无恢复），导致同一段脚本
        // 第 1 趟宽松、第 2 趟之后严格 —— **安全语义随趟数漂移**。
        //
        // 修法：造一个 `current_tool_name` 为空的 context 副本，
        // 使 `resolve_path` **必定**走严格分支。
        let strict_ctx = (**context).clone();
        *strict_ctx
            .current_tool_name
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;

        // 复用与 read_file **完全相同**的路径校验
        let full_path = crate::executor::resolve_path(path, &strict_ctx).map_err(|e| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!("grep_lines 路径无效：{}", e).into(),
                rhai::Position::NONE,
            ))
        })?;

        let len = std::fs::metadata(&full_path).map(|m| m.len()).unwrap_or(0);
        crate::executor::detect_binary_head_blocking(&full_path, len).map_err(|e| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!("grep_lines 失败: {}", e).into(),
                rhai::Position::NONE,
            ))
        })?;

        let mut count: i64 = 0;
        let mut first = String::new();
        let mut last = String::new();
        let mut timed_out = false;

        // 内存 O(一行)：与文件大小无关，500MB 日志也只占一行
        let stats = crate::executor::scan_lines_blocking(
            &full_path,
            0,
            crate::executor::SCRIPT_SCAN_MAX_LINES,
            crate::executor::MAX_READ_LINE_LEN,
            |_idx, line| {
                // 时间预算自查：rhai 的 on_progress 进不到这里，
                // 不主动退出就会把 200 万行扫完，远超脚本声明的 timeout_ms。
                if self.expired() {
                    timed_out = true;
                    return false;
                }
                if line.contains(needle) {
                    count += 1;
                    if first.is_empty() {
                        first = line.to_string();
                    }
                    last = line.to_string();
                }
                true
            },
        )
        .map_err(|e| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!("grep_lines 读取失败: {}", io_err_reason(&e)).into(),
                rhai::Position::NONE,
            ))
        })?;

        let mut map = rhai::Map::new();
        map.insert("count".into(), Dynamic::from(count));
        map.insert("first".into(), Dynamic::from(first));
        map.insert("last".into(), Dynamic::from(last));
        map.insert(
            "truncated".into(),
            Dynamic::from(stats.truncated_lines as i64),
        );
        map.insert("stopped_early".into(), Dynamic::from(stats.stopped_early));
        // 与 stopped_early 分开报：后者也可能是触到行数上限，
        // 只有 timed_out 才说明「count 是预算内的部分统计」。
        map.insert("timed_out".into(), Dynamic::from(timed_out));
        Ok(Dynamic::from(map))
    }

    /// **自动分页读取整份文件**：脚本层负责翻页，模型无需感知
    ///
    /// # 【v1.0.429 重要限制】只适用于「全文塞得进脚本字符串上限」的文件
    ///
    /// 本函数把各页 `push_str` 累成**单个字符串**，而 rhai 字符串有
    /// [`ScriptLimits::max_string_size`] 的硬上限（1MiB）。因此：
    ///
    /// - 文件 ≲ 1MiB：完全可用；
    /// - 文件 ≫ 1MiB：`r.text` 会被 [`to_outcome_raw`] head/tail 截断，
    ///   **中间内容静默丢失**。此时 `complete` 仍是 `true` ——
    ///   契约与行为不符。
    ///
    /// 这不是可以「调大上限」解决的问题：上限存在是为了保护沙箱，
    /// 且模型上下文本身也装不下 1MiB 以上的原文。
    ///
    /// **大文件请用 [`Self::grep_lines`]** —— 它逐行流式处理，
    /// 内存 O(一行)，与文件大小无关，是大文件的正确工具。
    ///
    /// 保留 `read_all` 的理由：小文件用它最省事（一次调用拿到全文），
    /// 且它演示了「多趟 + 去重」的完整机制，可作为教学示例。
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

        // 【v1.0.429 修】**不传 `limit`**，让 read_file 自己按额度决定页大小。
        //
        // 早先硬编码 `limit = READ_PAGE_MAX_LINES`（模型档 2000 行），
        // 那会让 `read_page_budget` 走 `Some(limit)` 分支，字节额度取
        // `max_file_read_size`（**10MB**）而非脚本档的 1MiB ——
        // 于是单页可产出 10MB 文本，再被 `to_outcome_for_script` 按
        // `max_string_size = 1MiB` 做 head/tail 截断，**中间约一半内容静默丢失**，
        // 而返回值仍是 `complete = true`。
        //
        // 平均行长 > ~524 字节的文件（minified JS / JSONL / 日志）必然触发。
        // 契约是「读整份文件」，静默丢一半却报告完成，比报错糟得多。
        //
        // 不传 limit 后，`read_page_budget` 走 `None` 分支，
        // 经 `script_result_mode()` 拿到脚本档（20000 行 / 1MiB），
        // 与 `to_outcome_for_script` 的 1MiB 上限**天然对齐**。
        //
        // 原注释担心的「两处必须是同一个数，否则 next_offset 错位」不成立：
        // `next_offset` 由**实际窗口**算出（见 `finish_read_file`），
        // 无论页大小是多少都不会错位。
        let next_offset: Option<i64> = {
            let chains = match self.paging_chains.lock() {
                Ok(g) => g,
                Err(_) => return Self::lock_err("paging_chains"),
            };
            match chains.get(path) {
                None => Some(0), // 尚未开始：登记首页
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
            // 不传 `limit`：由 read_file 按当前额度（脚本档）自行决定页大小。
            // 详见本函数开头的说明 —— 传了会绕过脚本字节额度，导致每页中间被截。
            let args = serde_json::json!({ "file_path": path, "offset": offset });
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

        // 累加上限：留出余量，避免 rhai 在字符串运算时抛
        // `Length of string too large`（实测那是**硬失败**，
        //  不是截断 —— 整个脚本直接报错退出，什么输出都没有）。
        //
        // 用「上限的一半」而非全部：拼接时 `push_str` 本身还要分配中间缓冲，
        // 顶到上限会直接失败。宁可少读几页并如实报告 `clipped`，
        // 也不能让脚本整个崩掉。
        let accumulate_cap = super::engine::ScriptLimits::default().max_string_size / 2;
        let mut text = String::new();
        let mut pages = 0usize;
        let mut all_ready = true;
        let mut last_ok = true;
        let mut clipped = false;

        for (n, idx) in chain.iter().enumerate() {
            match self.result_at(*idx) {
                Some(t) => {
                    let piece = strip_paging_lines(&t);
                    if text.len() + piece.len() <= accumulate_cap {
                        text.push_str(&piece);
                    } else {
                        // 放不下剩余部分：截到剩余额度后停止累加
                        let room = accumulate_cap.saturating_sub(text.len());
                        let boundary = floor_boundary(&piece, room);
                        text.push_str(boundary);
                        clipped = true;
                        break;
                    }
                    pages = n + 1;
                }
                None => all_ready = false,
            }
        }

        // `complete` 只表示「已读到文件末尾」，**不表示「结果完整」** ——
        // 后者还取决于累计文本是否触到沙箱上限。二者必须分开报，
        // 否则模型会把「被截断的文本」当成完整数据来推理。
        let complete = if all_ready && !chain.is_empty() && !clipped {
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
        // 【v1.0.429】`clipped=true` 表示 text 因超沙箱上限而被截断，
        // 内容不完整 —— 脚本与模型**必须**据此改用 `grep_lines`
        // 之类的流式接口，而不是把残缺文本当完整数据。
        map.insert("clipped".into(), Dynamic::from(clipped));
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
        // 2026-12-13 审计：负索引旧实现被 `i.max(0)` 静默钳到第 0 个结果，
        // 与「越界必须明确报错、不静默给错值」的自身契约相悖。
        match usize::try_from(i).ok().and_then(|idx| g.get(idx)) {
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
        // 与 result/result_json 同口径：第一轮结果未就绪时软失败返回 false，
        // 就绪后负索引或越界必须明确报错，不静默钳到 0。
        if g.is_empty() {
            return Ok(false);
        }
        match usize::try_from(i).ok().and_then(|idx| g.get(idx)) {
            Some((ok, _)) => Ok(*ok),
            None => Err(Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!("tools.ok({}) 索引越界（共 {} 个结果）", i, g.len()).into(),
                rhai::Position::NONE,
            ))),
        }
    }

    /// 脚本内读取第 i 个结果的**结构化视图**
    ///
    /// 与 `result(i)` 同样守两阶段语义：结果未就绪（第一轮重放）时返回空 Map，
    /// 让脚本能安全跑完；就绪后按 JSON 原样还原为 rhai Map / Array / 标量，
    /// 脚本可直接 `r.total`、`r.items[0].name`，不必再手工切字符串。
    ///
    /// 非 JSON 结果会**明确报错**并提示改用 `result(i)` —— 静默给空值会让模型
    /// 误判「工具没有数据」。对齐 Pi codemode 按 `outputSchema` 取字段的能力。
    fn result_json(&self, i: i64) -> ToolBridgeResult<Dynamic> {
        let g = self.results.lock().map_err(|_| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                "tools 内部锁已中毒".into(),
                rhai::Position::NONE,
            ))
        })?;
        if g.is_empty() {
            return Ok(Dynamic::from_map(rhai::Map::new()));
        }
        // 2026-12-13 审计：负索引同样按越界报错（旧实现静默返回第 0 个结果）。
        let Some((_, text)) = usize::try_from(i).ok().and_then(|idx| g.get(idx)) else {
            return Err(Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!(
                    "tools.result_json({}) 索引越界（共 {} 个结果）。\
                     提示：tools.invoke 返回的序号才可用于 result_json。",
                    i,
                    g.len()
                )
                .into(),
                rhai::Position::NONE,
            )));
        };
        if text.trim().is_empty() {
            return Ok(Dynamic::from_map(rhai::Map::new()));
        }
        let value: Value = serde_json::from_str(text).map_err(|e| {
            Box::new(rhai::EvalAltResult::ErrorRuntime(
                format!(
                    "tools.result_json({i}) 的结果不是合法 JSON（{e}）；\
                     请改用 tools.result({i}) 取文本。若结果本应是 JSON，\
                     可能是超出沙箱可见额度被截断。"
                )
                .into(),
                rhai::Position::NONE,
            ))
        })?;
        super::store::value_to_dynamic(&value)
    }

    /// 脚本内按关键词检索可调用的工具（纯查询，不登记调用、无副作用）
    ///
    /// 打分是「工具名精确/包含 + 描述包含」的加权命中数，排序稳定（同分按名），
    /// 与 MCP 目录 `search_tools` 元工具的口径一致。返回
    /// `[{ name, description, score }, ...]`，脚本可据此拼出 `tools.invoke` 的名字。
    fn search(&self, query: &str, limit: i64) -> ToolBridgeResult<Dynamic> {
        let Some(catalog) = self.tool_catalog.as_deref() else {
            return Err(Box::new(rhai::EvalAltResult::ErrorRuntime(
                "工具目录未装配：tools.search 不可用（宿主未注入 catalog）".into(),
                rhai::Position::NONE,
            )));
        };
        let cap = limit.clamp(1, 50) as usize;
        // 中文没有词边界，故只按非字母数字切分；少于 2 字符的 token 噪音太大，丢弃。
        let tokens: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
            .filter(|s| s.len() >= 2)
            .map(|s| s.to_ascii_lowercase())
            .collect();
        if tokens.is_empty() {
            return Ok(Dynamic::from_array(Vec::new()));
        }
        let mut scored: Vec<(i64, &ToolCatalogEntry)> = catalog
            .iter()
            .filter_map(|entry| {
                let name = entry.name.to_ascii_lowercase();
                let desc = entry.description.to_ascii_lowercase();
                let mut score = 0i64;
                for token in &tokens {
                    if name == *token {
                        score += 100;
                    } else if name.contains(token) {
                        score += 10;
                    }
                    if desc.contains(token) {
                        score += 2;
                    }
                }
                (score > 0).then_some((score, entry))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        let rows: Vec<Dynamic> = scored
            .into_iter()
            .take(cap)
            .map(|(score, entry)| {
                let mut row = rhai::Map::new();
                row.insert("name".into(), Dynamic::from(entry.name.clone()));
                row.insert(
                    "description".into(),
                    Dynamic::from(entry.description.clone()),
                );
                row.insert("score".into(), Dynamic::from(score));
                Dynamic::from_map(row)
            })
            .collect();
        Ok(Dynamic::from_array(rows))
    }

    /// 脚本内查询单个工具的完整定义（纯查询）
    ///
    /// 未注入 catalog、或名字不在可见目录里时返回空 Map，不报错 —— 脚本常在
    /// 循环里探测工具是否存在，报错会打断整段重放。
    fn describe(&self, name: &str) -> ToolBridgeResult<Dynamic> {
        let Some(catalog) = self.tool_catalog.as_deref() else {
            return Ok(Dynamic::from_map(rhai::Map::new()));
        };
        let resolved = self.resolve_tool_name(name);
        let Some(entry) = catalog.iter().find(|e| e.name == resolved) else {
            return Ok(Dynamic::from_map(rhai::Map::new()));
        };
        let mut row = rhai::Map::new();
        row.insert("name".into(), Dynamic::from(entry.name.clone()));
        row.insert(
            "description".into(),
            Dynamic::from(entry.description.clone()),
        );
        row.insert(
            "parameters".into(),
            super::store::value_to_dynamic(&entry.parameters)?,
        );
        row.insert(
            "declaration".into(),
            Dynamic::from(super::declarations::render_tool_signature(
                &entry.name,
                &entry.parameters,
            )),
        );
        Ok(Dynamic::from_map(row))
    }

    /// 已登记的调用数
    ///
    /// # v1.0.429 修：读 `all_calls` 而非 `calls`
    ///
    /// 原先读 `self.calls` —— 那是「本趟待执行数」，每趟被 `take_calls()`
    /// drain 空。多趟下**第 2 趟起恒为 0**，而 `host.rs` 把它描述成
    /// 「已登记数」，脚本作者极易写出：
    ///
    /// ```rhai
    /// let n = tools.count();
    /// for i in 0..n { sink.text(tools.result(i)); }   // 第 2 趟 n=0 → 循环不执行
    /// ```
    ///
    /// 结果 `sink` 全空 → 宿主判定「脚本未产生输出」而整体失败，
    /// 而脚本作者从任何一趟都看不出原因。
    ///
    /// 改为读 `all_calls`（累计登记数）后，语义与描述一致且跨趟稳定。
    fn count(&self) -> i64 {
        self.all_calls.lock().map(|g| g.len() as i64).unwrap_or(0)
    }

    /// [`Self::count`] 的宿主侧版本（供测试断言语义）
    pub fn count_public(&self) -> usize {
        self.all_calls.lock().map(|g| g.len()).unwrap_or(0)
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
/// `read_all` 允许的**最大页数**硬上限
///
/// 多趟求值每趟最多登记一页，趟数由 [`super::host::MAX_PASSES`] 兜底，
/// 故本值必须 ≤ `MAX_PASSES - 1`（多出的一趟用于「不再登记」的收尾）。
/// `MAX_PASSES` 正是按本值推导的（`READ_ALL_MAX_PAGES + 1`），
/// 所以模型写 `read_all(path, 32)` 时确实能把 32 页读满。
///
/// 上限存在的意义：模型写错脚本时不至于耗尽时间预算。
pub(crate) const READ_ALL_MAX_PAGES: usize = 32;
/// 把 `std::io::Error` 转成脚本可读的简短原因
///
/// 刻意只取 `ErrorKind` 对应的固定短语，不把 OS 原文（如含路径的
/// "文件名、目录名或卷标语法不正确")直接抛给脚本 —— 那种话既啰嗦
/// 又可能泄露本机路径结构。
fn io_err_reason(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => "文件不存在",
        ErrorKind::PermissionDenied => "无权限访问",
        ErrorKind::InvalidData => "不是有效的 UTF-8/文本数据",
        _ => "读取失败（详见宿主日志）",
    }
}

/// 机器段前缀（`read_file` 专用，脚本层按行首匹配）
///
/// # 为什么必须**按行**匹配而不能用 `rfind`/`find` 搜子串
///
/// 审计发现过一个真实缺陷：最初用 `text.find("next_offset=")` 搜全文，
/// 命中的是**正文**里的那一处 —— 本仓库自己的 `executor/` 里就写着
/// `next_offset={}`，任何源码/日志都可能含。
///
/// 改成 `rfind` 也**不够**：测试 `read_all_immune_to_paging_markers_in_file_content`
/// 证明，当**每一行正文**都含 `[PAGING next_offset=7 has_more=true]` 时，
/// `rfind` 命中的是最后一页正文里的那一处 → `has_more=true` 但
/// `next_offset=7` → 反复读 offset=7 → 被同参去重 → chain 不增长 →
/// 静默只读 2 页就停。
///
/// 正解：机器段由 [`crate::executor::finish_read_file`] 追加在末尾，
/// 且**独占一行**（行首即标记）。故只认「行首是标记」的那些行 ——
///
/// 行首匹配天然不会被行内关键字骗过：正文行首是行号（`{:>6}\t`），
/// 绝无可能是 `[PAGING`。
const PAGING_LINE_PREFIX: &str = "[PAGING ";

/// 找出所有「行首为 PAGING 标记」的行
fn paging_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim_start)
        .filter(move |l| l.starts_with(PAGING_LINE_PREFIX))
}

/// 从 `read_file` 结果中取出 `[PAGING ...]` 段文本；没有则 `None`
fn paging_segment(text: &str) -> Option<&str> {
    paging_lines(text).last().map(|l| {
        let end = l.find(']').unwrap_or(l.len());
        &l[..end]
    })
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
///
/// 【必须限定在 `paging_segment` 内解析 —— 见该函数的说明】
/// 早先的实现用 `text.find("next_offset=")` 搜全文，会命中**被读文件的正文**，
/// 导致 `read_all` 翻页到错误位置甚至静默只读一页。
fn paging_next_offset(text: &str) -> i64 {
    let seg = match paging_segment(text) {
        Some(s) => s,
        None => return -1,
    };
    let key = "next_offset=";
    let p = match seg.find(key) {
        Some(p) => p,
        None => return -1,
    };
    let digits: String = seg[p + key.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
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
        if t.starts_with("[FILE_READ_META:") || t.starts_with("[PAGING ") || t.starts_with("[提示]")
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
/// 注册的函数**全部无副作用**（`tools.invoke` 只登记，不执行工具），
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
    engine.register_fn(
        "invoke",
        |tools: &mut ScriptTools, name: &str, args_json: &str| tools.record(name, args_json),
    );

    // ── tools.result(i) -> String：读第 i 个结果 ──
    engine.register_fn("result", |tools: &mut ScriptTools, i: i64| tools.result(i));

    // ── tools.result_json(i) -> map/array/标量：结构化读第 i 个结果 ──
    //
    // 与 result(i) 并存而非替换：绝大多数内置工具返回的是纯文本，
    // 强行 JSON 化只会让脚本在第一轮重放时报错。
    engine.register_fn("result_json", |tools: &mut ScriptTools, i: i64| {
        tools.result_json(i)
    });

    // ── 脚本内工具检索（纯查询，不进 invoke 队列）──
    engine.register_fn(
        "search",
        |tools: &mut ScriptTools, query: &str, limit: i64| tools.search(query, limit),
    );
    engine.register_fn("describe", |tools: &mut ScriptTools, name: &str| {
        tools.describe(name)
    });

    // ── tools.ok(i) -> bool：第 i 个调用是否成功 ──
    engine.register_fn("ok", |tools: &mut ScriptTools, i: i64| tools.ok(i));

    // ── tools.count() -> i64：已登记调用数 ──
    engine.register_fn("count", |tools: &mut ScriptTools| tools.count());

    // ── tools.result_count() -> i64：结果数 ──
    engine.register_fn("result_count", |tools: &mut ScriptTools| {
        tools.result_count()
    });

    // ── tools.read_all(path, max_pages) -> map：自动分页读完整份文件 ──
    //
    // v1.0.428：把「大文件要分页」这件事从模型手里挪到脚本层。
    // 脚本不必算 offset、不必判断是否读完 —— 见 ScriptTools::read_all。
    engine.register_fn(
        "read_all",
        |tools: &mut ScriptTools, path: &str, max_pages: i64| tools.read_all(path, max_pages),
    );

    // ── tools.grep_lines(path, needle) -> {count, first, last, truncated} ──
    //
    // v1.0.429：read_all 会把全文物化成单个字符串（500MB 日志读到 1MiB
    // 就被截断，后面全丢）。grep_lines 改为流式逐行匹配，内存与文件大小无关。
    engine.register_fn(
        "grep_lines",
        |tools: &mut ScriptTools, path: &str, needle: &str| tools.grep_lines(path, needle),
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
    engine.register_fn(
        "remove",
        |view: &mut super::store::ScriptStoreView, key: &str| view.store(key, None),
    );

    // ── store.load(key) -> Dynamic：键不存在时返回 ()（rhai 的 unit）──
    //
    // 返回 `Dynamic` 而非 String：脚本可直接对结果取字段/索引，
    // 无需自己 parse。缺失键返回 unit，脚本可用 `== ()` 判断。
    engine.register_fn(
        "load",
        |view: &mut super::store::ScriptStoreView, key: &str| match view.load(key) {
            Some(json) => super::store::json_to_dynamic(&json),
            None => Ok(Dynamic::from(())),
        },
    );

    // ── store.keys() -> Array：列出所有键（便于脚本自省）──
    engine.register_fn(
        "keys",
        |view: &mut super::store::ScriptStoreView| -> Result<Dynamic, Box<rhai::EvalAltResult>> {
            let mut keys: Vec<Dynamic> = view.load_keys().into_iter().map(Dynamic::from).collect();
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
/// 这与 `tools.invoke(...)` 的写法差异（前者带 `sink.` 前缀）已在工具描述中明确告知模型。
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

tokio::task_local! {
    /// 本次 `script` 调用的**调用方工具白名单**（`None` = 不额外限制）
    ///
    /// 为什么是 task-local 而不是 `ToolContext` 上的共享字段：并行子代理共享
    /// 同一个 `Arc<ToolExecutor>`（`impl_execute.rs` 明确克隆 Arc），写共享字段
    /// 会让只读子代理的 `Some(list)` 被兄弟代理的 `None` 覆盖 —— v1.0.437 的
    /// 隔离在并发下失效；且该字段写完从不复位，残留值还会静默收窄主代理后续
    /// 的脚本。task-local 随调用作用域生灭，两个问题一起消失。
    static CALLER_ALLOWLIST: Option<Vec<String>>;
}

/// 在「调用方工具白名单」作用域内执行 future（子代理发起 `script` 时用）
///
/// 作用域覆盖整次脚本执行：白名单的唯一消费点 `is_tool_allowed` 由宿主在
/// `run_pending_calls` 里调用，与调用方在**同一个 task**（rhai 求值在
/// `spawn_blocking` 里，但白名单判定不在其中），故 task-local 可见。
pub async fn with_caller_allowlist<F, T>(allowlist: Option<Vec<String>>, f: F) -> T
where
    F: std::future::Future<Output = T>,
{
    CALLER_ALLOWLIST.scope(allowlist, f).await
}

/// 当前作用域的调用方白名单；不在作用域内时返回 `None`（表示「未指定」）
fn caller_allowlist() -> Option<Option<Vec<String>>> {
    CALLER_ALLOWLIST.try_with(|v| v.clone()).ok()
}

/// 校验工具是否可被脚本调用
///
/// 两个理由必须校验：
/// 1. **存在性** —— 否则模型可探测未文档化的内部工具名；
/// 2. **`hidden_from_llm`** —— 隐藏工具是「保留兼容但模型看不到」，
///    脚本能看到它们就等于绕过了该设计（如已废弃的 `search_content`/`git_status`）。
///
/// 判断脚本是否允许调用某个工具。
///
/// v1.0.437 安全修复：原实现只查「全局注册表 + 未对模型隐藏」，
/// 因此**子代理的收窄工具集形同虚设** —— explore（只读）子代理能借
/// `tools.invoke("write_file", ...)` 越权写入，等于绕过子代理隔离。
///
/// 现改为两道判据（须同时满足）：
/// 1. 全局注册表里存在，且未对模型隐藏（原有语义）；
/// 2. 若本次调用带调用方白名单（子代理场景），该工具必须在其中。
///
/// 第 2 条对主代理不生效（`None`）——主代理本就该看到全部工具。
pub fn is_tool_allowed(executor: &ToolExecutor, name: &str) -> bool {
    if executor
        .registry()
        .get(name)
        .map(|t| !t.hidden_from_llm)
        .unwrap_or(false)
    {
        // v1.0.437：叠加调用方白名单（子代理隔离的关键）
        match caller_allowlist() {
            Some(None) | None => true,
            Some(Some(list)) => list.iter().any(|t| t == name),
        }
    } else {
        false
    }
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
pub fn set_const<T: Clone + Send + Sync + 'static>(scope: &mut Scope<'_>, name: &str, value: T) {
    scope.push_constant(name, value);
}
