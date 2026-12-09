// =============================================================================
// sinocode-evals - 评估任务定义
// =============================================================================
// 一个 EvalCase 描述一次完全离线、确定性的评估运行：
// - fixture_files：运行前写入临时工作目录的文件（相对路径 → 内容）
// - turns：ScriptedProvider 逐轮返回的脚本化响应（真实 AgentLoop 驱动）
// - expect：运行结束后的断言（工具序列、文件状态、迭代/token 上限等）
//
// 脚本参数中的 "${WORKDIR}" 占位符会在运行时替换为临时目录绝对路径，
// 使任务集无需感知运行环境。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 单个评估任务
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalCase {
    /// 稳定任务 ID（用于报告/CI 比对）
    pub id: String,
    /// 人类可读描述
    pub description: String,
    /// 发给 Agent 的用户任务
    pub prompt: String,
    /// 运行前写入工作目录的 fixture（相对路径 → 文件内容）
    #[serde(default)]
    pub fixture_files: Vec<(String, String)>,
    /// 逐轮脚本化响应（按推理顺序消费，耗尽后再被请求即报错）
    pub turns: Vec<ScriptedTurn>,
    /// 期望与断言
    pub expect: Expectations,
    /// 可选的 harness 变体（hook / 插件包 / 进程内拦截）。
    ///
    /// 用于「同一任务、开/关 harness」的离线 A/B：`ScriptedProvider` 不看
    /// 请求体，所以 Skills 元数据与提示词改动在离线评估里不可观测，只有
    /// Hook 与进程内扩展会改变工具执行结果。None 表示保持基线行为。
    #[serde(default)]
    pub harness: Option<HarnessVariant>,
    /// 可选的确定性验收判据（P1）。
    ///
    /// 由 runner 在 `set_project_root` 之后注入 `AgentLoop`。与 `expect.files`
    /// 的区别：`expect` 是**运行结束后的断言**，验收是**模型收尾前的门禁**——
    /// 未通过会拦回循环并注入补救提示，因此能确定性验证「改了文件却没跑验收
    /// 就宣称完成」会被拦下，而不是只做事后判定。
    #[serde(default)]
    pub acceptance: Option<sinocode_core::goal_evaluator::AcceptanceSpec>,
}

/// 评估变体：给同一条 case 叠加 harness 侧的确定性差异
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HarnessVariant {
    /// 仓库内插件包目录（相对仓库根，如 `plugins/harness`；也接受绝对路径）。
    /// 会加载该包的 `hooks/hooks.json` 与 `skills/`。
    #[serde(default)]
    pub package_dir: Option<String>,
    /// 进程内 PreToolUse 拒绝名单（确定性、跨平台、不经 shell）
    #[serde(default)]
    pub deny_tools: Vec<String>,
}

/// 一轮脚本化模型响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptedTurn {
    /// 本轮正文内容（可为空——纯工具调用轮）
    #[serde(default)]
    pub text: String,
    /// 本轮要求执行的工具调用（按顺序）
    #[serde(default)]
    pub tool_calls: Vec<ScriptedToolCall>,
    /// 脚本化上报的输入 token（指标用）
    #[serde(default = "default_prompt_tokens")]
    pub prompt_tokens: u32,
    /// 脚本化上报的输出 token（指标用）
    #[serde(default = "default_completion_tokens")]
    pub completion_tokens: u32,
}

fn default_prompt_tokens() -> u32 {
    100
}

fn default_completion_tokens() -> u32 {
    50
}

/// 脚本化工具调用（参数为 JSON 对象，运行时做 ${WORKDIR} 替换）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptedToolCall {
    /// 工具调用 ID（模型侧 tool_call_id，需在同 case 内唯一）
    pub id: String,
    /// 工具名（如 write_file / read_file）
    pub name: String,
    /// 参数 JSON
    pub arguments: serde_json::Value,
}

/// 运行结果断言
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Expectations {
    /// 必须以 Done 正常结束（而非 Error/脚本耗尽）
    #[serde(default = "default_true")]
    pub expect_done: bool,
    /// 期望以 Error 终态结束且错误信息包含该子串（设置后 expect_done 应为 false）。
    /// 未设置时，终态 Error 一律判失败。
    #[serde(default)]
    pub expect_error_contains: Option<String>,
    /// 期望的工具调用名序列（精确顺序匹配）
    #[serde(default)]
    pub tool_sequence: Vec<String>,
    /// 失败工具结果数（success=false 的 ToolCallFinished 数量）
    #[serde(default)]
    pub tool_failures: usize,
    /// 最终文件状态断言
    #[serde(default)]
    pub files: Vec<FileExpectation>,
    /// 推理迭代数上限（含）
    #[serde(default)]
    pub max_iterations: Option<usize>,
    /// 总 token（输入+输出）下限
    #[serde(default)]
    pub min_total_tokens: Option<u64>,
}

fn default_true() -> bool {
    true
}

/// 单个文件的最终状态断言（相对工作目录）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileExpectation {
    /// 相对工作目录的路径
    pub path: PathBuf,
    /// 期望存在性（None 表示不检查）
    #[serde(default)]
    pub exists: Option<bool>,
    /// 期望文件内容包含该子串
    #[serde(default)]
    pub content_contains: Option<String>,
    /// 期望文件内容与之完全相等
    #[serde(default)]
    pub content_equals: Option<String>,
    /// 期望是否带 UTF-8 BOM（None 表示不检查）。
    ///
    /// `content_equals` 走 `read_to_string`，BOM 会被当作普通字符 U+FEFF 读进来，
    /// 用它表达「BOM 必须保留」既绕又脆；这里直接按字节前缀判定，语义明确。
    #[serde(default)]
    pub has_bom: Option<bool>,
}
