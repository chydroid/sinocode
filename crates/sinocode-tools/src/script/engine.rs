//! script 工具的沙箱求值内核
//!
//! 移植自 pi `packages/codemode` 的核心思想：**在沙箱内完成过滤/聚合，
//! 只让摘要进入模型上下文**。pi 用 QuickJS-WASM，本模块用 rhai
//! （同为嵌入式脚本引擎，同样默认无 I/O/无网络/无文件系统）。
//!
//! # 安全模型（重要）
//!
//! 本模块的安全性**不依赖**"沙箱能拦住什么"，而依赖"我们注入了什么"：
//!
//! - rhai 默认**没有**文件系统、网络、进程、环境变量、时间、随机数。
//!   脚本里写 `std::fs::read(...)` 是**编译期错误**，不是运行时拒绝。
//! - 要让脚本触及外部世界，唯一途径是我们显式注入的函数
//!   （Phase 2 起为 `tools.call`）。
//! - 注入的每个函数内部必须自行走**与模型直调完全相同的权限/审批链**，
//!   否则会成为绕过通道。
//!
//! # 资源上限
//!
//! 脚本由模型编写，不能假设它是良性的（可能死循环、爆内存、爆栈）。
//! [`ScriptLimits`] 集中管理全部上限，且**没有一条是"无限制"**。
//!
//! 详见 `docs/plan-script-tool.md`。

use std::time::Duration;

use rhai::{Dynamic, Engine, EvalAltResult, Scope, AST};

/// 脚本执行失败的统一类型
#[derive(Debug, thiserror::Error)]
pub enum ScriptError {
    /// 脚本语法/编译错误（含未注册 API 的调用）
    #[error("脚本编译失败: {0}")]
    Compile(String),

    /// 脚本运行错误（含类型错误、显式抛出的 error）
    #[error("脚本执行失败: {0}")]
    Runtime(String),

    /// 超过硬超时
    #[error("脚本超时（上限 {0}ms）")]
    Timeout(u64),

    /// 超过操作数上限（防死循环）
    #[error("脚本操作数超限（上限 {0}）——可能存在死循环")]
    OperationLimit(u64),

    /// 输出超过预算
    #[error("脚本输出超限（上限 {0} 字节）")]
    OutputLimit(usize),

    /// 脚本未产生任何输出
    #[error("脚本未产生输出——需调用 text(...) 或 return 以返回结果")]
    EmptyOutput,

    /// 内部错误
    #[error("内部错误: {0}")]
    Internal(String),
}

/// 脚本资源上限
///
/// 全部字段都有保守默认值，**不存在"无限制"选项** —— 因为脚本由模型生成，
/// 任何一处放开都可能让一次误写演变成进程挂死或内存耗尽。
#[derive(Debug, Clone)]
pub struct ScriptLimits {
    /// 硬超时（毫秒）
    pub timeout_ms: u64,
    /// 最大操作数（rhai 的"指令预算"，死循环会迅速耗尽）
    pub max_operations: u64,
    /// 最大调用栈深度
    pub max_call_levels: u64,
    /// 数组最大长度
    pub max_array_size: usize,
    /// map 最大长度
    pub max_map_size: usize,
    /// 字符串最大长度（字节）
    pub max_string_size: usize,
    /// 输出预算（字节）。超限后输出被截断并标记 `truncated`
    pub max_output_bytes: usize,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            // 与 pi codemode 的默认 60s 对齐，但本项目的模型响应通常更快
            timeout_ms: 60_000,
            // 足以完成数万次循环，又能在死循环时快速熔断
            max_operations: 1_000_000,
            max_call_levels: 64,
            max_array_size: 10_000,
            max_map_size: 10_000,
            // 单条 1 MiB —— 对齐 pi 的 bash.output 上限
            max_string_size: 1024 * 1024,
            // 模型可见输出默认 40 KiB ≈ 10k token
            max_output_bytes: 40 * 1024,
        }
    }
}

impl ScriptLimits {
    /// 从 `timeout_ms` 构造，其余取默认值
    pub fn with_timeout_ms(timeout_ms: u64) -> Self {
        Self {
            timeout_ms,
            ..Default::default()
        }
    }
}

/// 一次 `tools.call` 的完整结果
///
/// 这是移植 pi codemode 第 2 个设计的载体：
/// **脚本内看到 `full`，模型只会看到封顶后的脚本最终输出。**
#[derive(Debug, Clone, Default)]
pub struct CallOutcome {
    /// 完整结果（脚本内可见，上限 `max_string_size`）
    pub full: String,
    /// 是否因超限被截断
    pub truncated: bool,
    /// 截断时完整结果的落盘路径（若有）
    pub full_path: Option<std::path::PathBuf>,
}

/// 脚本执行产物
#[derive(Debug, Clone, Default)]
pub struct ScriptOutcome {
    /// 进入模型上下文的输出（已封顶）
    pub output: String,
    /// 输出是否被截断
    pub truncated: bool,
    /// 截断后完整输出的落盘路径
    pub full_path: Option<std::path::PathBuf>,
    /// 脚本执行耗时（毫秒）
    pub elapsed_ms: u64,
}

/// 脚本求值器
///
/// 不含 `tools.call`（Phase 2 注入）。当前仅提供纯计算 + `text()` 输出。
pub struct ScriptEngine {
    engine: Engine,
    limits: ScriptLimits,
}

impl ScriptEngine {
    /// 创建引擎
    ///
    /// `Engine` 内部是可复用的（同配置下多次 `eval` 无需重建），
    /// 但 `Engine` 不是 `Sync`，故调用方应在 `spawn_blocking` 内使用本类型。
    pub fn new(limits: ScriptLimits) -> Self {
        let mut engine = Engine::new();

        // ── 资源上限：把「模型写错脚本」的最坏情况限制在可接受范围内 ──
        // 注意：rhai 的 set_max_* 全部收 `usize`，唯独 operations 收 `u64`。
        engine.set_max_operations(limits.max_operations);
        engine.set_max_call_levels(limits.max_call_levels as usize);
        engine.set_max_array_size(limits.max_array_size);
        engine.set_max_map_size(limits.max_map_size);
        engine.set_max_string_size(limits.max_string_size);
        // 限制表达式/函数嵌套深度，防深层嵌套导致的栈压力
        engine.set_max_expr_depths(64, 32);

        // ── 超时 ──
        // rhai 1.x 没有 `set_max_time`；正规途径是 `on_progress` 回调：
        // 每 N 个操作被调用一次，返回 `Some(token)` 立即终止脚本。
        // 这里用「操作数 × 单操作最坏耗时」估算时间片，保守取值。
        let deadline = std::time::Instant::now()
            + Duration::from_millis(limits.timeout_ms.max(1));
        engine.on_progress(move |ops| {
            if std::time::Instant::now() >= deadline {
                Some(Dynamic::from("__sinocode_script_timeout__"))
            } else {
                let _ = ops;
                None
            }
        });

        Self { engine, limits }
    }

    /// 当前资源上限
    pub fn limits(&self) -> &ScriptLimits {
        &self.limits
    }

    /// 注册类型（供 Phase 2 的 `tools.call` 返回值使用）
    pub fn engine_mut(&mut self) -> &mut Engine {
        &mut self.engine
    }

    /// 取出内部引擎
    ///
    /// 供宿主侧需要自行注册 API 后连续求值的场景使用（如两阶段 script 执行）。
    pub fn into_engine(self) -> Engine {
        self.engine
    }

    /// 预编译脚本
    ///
    /// 分离编译与执行有两个好处：
    /// 1. 语法错误在拿到工具结果**之前**就能暴露（省一轮往返）
    /// 2. 编译期就会拒绝未注册的 API（如 `std::fs::read`），这是安全边界的一部分
    pub fn compile(&self, code: &str) -> Result<AST, ScriptError> {
        self.engine
            .compile(code)
            .map_err(|e| ScriptError::Compile(e.to_string()))
    }

    /// 纯计算求值（不注入 `tools.call`）
    ///
    /// 返回脚本的返回值。Phase 1 用于验证沙箱封闭性与资源上限。
    pub fn eval(&self, code: &str) -> Result<Dynamic, ScriptError> {
        let ast = self.compile(code)?;
        let mut scope = Scope::new();
        self.engine
            .eval_ast_with_scope::<Dynamic>(&mut scope, &ast)
            .map_err(map_rhai_error)
    }

    /// 带作用域求值
    pub fn eval_with_scope(
        &self,
        scope: &mut Scope,
        ast: &AST,
    ) -> Result<Dynamic, ScriptError> {
        self.engine
            .eval_ast_with_scope::<Dynamic>(scope, ast)
            .map_err(map_rhai_error)
    }

    /// 编译以检查语法（不求值）
    pub fn validate(&self, code: &str) -> Result<(), ScriptError> {
        self.compile(code).map(|_| ())
    }
}

/// 把 rhai 错误映射为携带上限信息的 [`ScriptError`]
///
/// 关键点：rhai 把「操作数超限」和「超时」都报成 `ErrorEvaluation`，必须靠
/// 匹配错误文本区分——否则无法给用户可操作的提示。
fn map_rhai_error(err: Box<EvalAltResult>) -> ScriptError {
    match *err {
        // `on_progress` 返回 Some(token) 触发的终止 —— 这就是超时路径
        EvalAltResult::ErrorTerminated(token, _) => {
            if token.to_string() == TIMEOUT_TOKEN {
                ScriptError::Timeout(0)
            } else {
                ScriptError::Runtime(format!("脚本被终止: {}", token))
            }
        }
        EvalAltResult::ErrorTooManyOperations(_) => ScriptError::OperationLimit(0),
        // 下列变体都是「脚本规模超限」，归入 Runtime 并保留原始描述
        EvalAltResult::ErrorStackOverflow(_)
        | EvalAltResult::ErrorTooManyVariables(_)
        | EvalAltResult::ErrorDataTooLarge(_, _)
        | EvalAltResult::ErrorStringBounds(_, _, _)
        | EvalAltResult::ErrorArrayBounds(_, _, _)
        | EvalAltResult::ErrorBitFieldBounds(_, _, _)
        | EvalAltResult::ErrorRuntime(_, _) => ScriptError::Runtime(err.to_string()),
        _ => ScriptError::Runtime(err.to_string()),
    }
}

/// `on_progress` 回调返回此 token 时表示脚本因超时被终止
const TIMEOUT_TOKEN: &str = "__sinocode_script_timeout__";

/// 把脚本返回值/输出转换为进入模型上下文的文本，并施加输出预算
///
/// 对齐 pi 的语义：超长时保留首尾，中间以省略标记替代，并落盘完整内容。
///
/// # R13-DEP-002：预算过小不得 panic（**模型可直接触发**）
///
/// 模型可自由传 `max_output_tokens`（`host.rs::from_json` 直接 `t * 4`），
/// 于是 `max_output_bytes` 可以任意小——`max_output_tokens: 1` → 4 字节。
/// 旧实现的三处减法在预算小于标记长度时全部会 **usize 下溢**：
///
/// ```text
/// engine.rs:284  max_output_bytes - head_budget - 32   ← 下溢
/// engine.rs:289  text.len() - tail_budget              ← 下溢
/// engine.rs:294  text.len() - head_end - (...)         ← 下溢
/// ```
///
/// debug 构建下溢即 panic（`attempt to subtract with overflow`），
/// release 下会绕成天文数字并触发切片越界 panic —— 两种都是**进程崩溃**。
///
/// 修法：预算小到放不下标记时**退化为纯截断**（不做 head/tail 拼接），
/// 语义仍然正确（有损但安全），且全程使用饱和运算。
pub fn finalize_output(text: String, limits: &ScriptLimits) -> ScriptOutcome {
    let mut outcome = ScriptOutcome {
        elapsed_ms: 0,
        ..Default::default()
    };

    if text.len() <= limits.max_output_bytes {
        outcome.output = text;
        return outcome;
    }

    // 标记本身的字节数（含两侧换行）
    const MARKER_OVERHEAD: usize = 32;

    // 预算连标记都放不下 → 退化为纯截断，避免任何减法下溢
    if limits.max_output_bytes <= MARKER_OVERHEAD {
        let end = floor_char_boundary(&text, limits.max_output_bytes);
        outcome.truncated = true;
        outcome.output = text[..end].to_string();
        return outcome;
    }

    // 超限：保留首尾各一半，中间以标记替代（对齐 pi 的 head/tail 保留策略）
    // 用 saturating_sub：此处 max_output_bytes > 32，但 head_budget 仍需防下溢
    let head_budget = limits.max_output_bytes / 2;
    let tail_budget = limits
        .max_output_bytes
        .saturating_sub(head_budget)
        .saturating_sub(MARKER_OVERHEAD);

    let mut out = String::with_capacity(limits.max_output_bytes);
    // 回退到字符边界，避免切出乱码
    let head_end = floor_char_boundary(&text, head_budget);
    // tail_budget 可能为 0（预算刚过 32），此时 tail_start == text.len()
    let tail_start = ceil_char_boundary(&text, text.len().saturating_sub(tail_budget));

    // head/tail 不得交叠，否则会重复输出同一段内容
    if head_end > tail_start {
        outcome.truncated = true;
        outcome.output = text[..floor_char_boundary(&text, limits.max_output_bytes)].to_string();
        return outcome;
    }

    out.push_str(&text[..head_end]);
    let omitted = text
        .len()
        .saturating_sub(head_end)
        .saturating_sub(text.len().saturating_sub(tail_start));
    out.push_str(&format!(
        "\n\n… [省略 {} 字节；完整内容可用 read_tool_result 读取] …\n\n",
        omitted
    ));
    out.push_str(&text[tail_start..]);

    outcome.truncated = true;
    outcome.output = out;
    outcome
}

/// 向下的字符边界（<= `idx`）
fn floor_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut i = idx;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// 向上的字符边界（>= `idx`）
fn ceil_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut i = idx;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// 超时辅助：把 `Duration` 转成毫秒
pub fn duration_ms(d: Duration) -> u64 {
    d.as_millis() as u64
}
