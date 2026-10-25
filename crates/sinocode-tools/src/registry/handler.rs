// =============================================================================
// SinoCode Tools - 进程内扩展工具的执行体槽位（§7.8 M1）
// =============================================================================
// `ToolRegistry` 此前是纯数据注册表：`Tool` 只有定义，builtin 工具的执行
// 硬编码在 executor 的 match 分支里，命令式自定义工具走子进程模板。这里
// 补上第三个执行形态——**进程内 Rust 执行体**：扩展实现 `ToolHandler`，
// 随 `Tool` 定义一起注册进 registry，executor 在 Custom 子进程分支**之前**
// 查槽命中即调用（§7.8 设计稿：builtin 路径零改动的最小侵入点）。
//
// 故障模型（§7.8，对齐 Pi 的两分法）：handler 的 panic **不**在此包——
// 一等扩展与 builtin 同信任级，panic = bug 应当炸出来；WASM guest 的 trap
// 才转 failure（M2）。权限门禁（requires_approval / risk_level）对 handler
// 工具照常生效：门禁在 executor 的前置检查里跑，读的是 Tool 定义。

use std::sync::Arc;

use super::ToolRegistry;
use crate::error::ToolResult;
use crate::types::{ToolContext, ToolExecutionResult};

/// 进程内扩展工具的执行体（§7.8 M1）
///
/// 与命令式 Custom 工具的区别：执行在宿主进程内、参数与结果都是强类型
/// 值、不经过 shell 模板替换。实现方应当保持调用轻量或自行内部并发——
/// executor 会按 `Tool.default_timeout_secs` 施加超时，超时时整个 future
/// 被丢弃（与子进程路径「超时即终止」的语义一致）。
///
/// `context` 是只读执行上下文（工作目录、配置快照），**不含** executor
/// 本身——扩展工具递归调用其他工具的能力按 §7.8 列为 M2+ 的 executeTool
/// 走管线设计，M1 不开放。
#[async_trait::async_trait]
pub trait ToolHandler: Send + Sync {
    /// 执行工具调用
    ///
    /// `tool_name` 是注册名（含扩展前缀），`args` 是模型给出的参数对象。
    // async_trait 会给生成的包装函数再叠一层 #[must_use]，与返回值
    // Result 自身的 must_use 撞出 double_must_use——显式豁免。
    #[allow(clippy::double_must_use)]
    async fn execute(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        context: &ToolContext,
    ) -> ToolResult<ToolExecutionResult>;
}

/// 扩展工具注册项：定义 + 执行体成对出现
///
/// 定义进 registry 的活跃工具表（进模型可见清单、占 schema token、
/// 走权限门禁），执行体进 handler 槽。两者分开注册会漂移（有定义没执行体
/// 的调用会在执行期才失败），所以注册入口成对收口（`register_handler_tool`，
/// 实现在 `mod.rs`——handlers 字段在那里）。
pub struct ToolHandlerRegistration {
    pub tool: crate::types::Tool,
    pub handler: Arc<dyn ToolHandler>,
}

impl ToolRegistry {
    /// 查某工具的进程内执行体（executor 分流用）
    pub fn handler_for(&self, name: &str) -> Option<Arc<dyn ToolHandler>> {
        self.handlers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
    }

    /// 注销扩展工具：定义与执行体一并移除，返回是否确有此工具
    pub fn unregister_handler_tool(&self, name: &str) -> bool {
        let removed_def = self.unregister(name).is_ok();
        let mut slots = self.handlers.write().unwrap_or_else(|e| e.into_inner());
        let removed_handler = slots.remove(name).is_some();
        removed_def || removed_handler
    }

    /// 扩展工具数（诊断/测试用）
    pub fn handler_tool_count(&self) -> usize {
        self.handlers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}
