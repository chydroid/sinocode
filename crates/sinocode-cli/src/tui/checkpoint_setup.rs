// =============================================================================
// SinoCode TUI - 检查点装配（v1.0.701 BUG-A）
// =============================================================================
// TUI 分支在 main.rs 的 al.set_checkpoint_manager 之前 return，检查点装配
// 必须发生在 TUI 自己的装配链里：executor 写前检查点 + 引擎轮次检查点。
// 存储目录按项目根 hash 分目录（~/.sinocode/checkpoints/{hash}/），切根
// 必须重建 manager，否则新项目的写操作把检查点写进旧项目目录。

use sinocode_core::checkpoint::{CheckpointCallbackWrapper, CheckpointManager};
use sinocode_tools::executor::ToolExecutor;
use std::sync::Arc;

/// 为指定项目根创建检查点回调包装器（TUI 装配 / 切根共用）。
///
/// 初始化失败仅告警并返回 None：检查点是保护性能力，不可用时降级为
/// 不建检查点，绝不阻断 TUI 启动（与 headless 的降级口径一致）。
pub(super) fn create_checkpoint_callback(
    project_root: &std::path::Path,
) -> Option<Arc<CheckpointCallbackWrapper>> {
    match CheckpointManager::default_path(project_root.to_path_buf()) {
        Ok(manager) => Some(Arc::new(CheckpointCallbackWrapper::new(manager))),
        Err(e) => {
            tracing::warn!("TUI 检查点管理器初始化失败，本会话不创建检查点: {e}");
            None
        }
    }
}

/// 把写前检查点回调装进 executor context 的 RwLock。
///
/// 与路径白名单同理：main.rs 的 al.set_checkpoint_manager 在 TUI 分支
/// return 之后，够不着这个 executor，装配必须发生在 run_tui 里。
/// 引擎侧轮次/写前检查点由 App.checkpoint_callback 每轮注入新 AgentLoop。
pub(super) fn install_executor_checkpoint(executor: &ToolExecutor) {
    let root = std::path::PathBuf::from(&executor.context().working_dir);
    if let Some(wrapper) = create_checkpoint_callback(&root) {
        let ctx = executor.context();
        let mut guard = ctx
            .checkpoint_callback
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(wrapper);
    }
}
