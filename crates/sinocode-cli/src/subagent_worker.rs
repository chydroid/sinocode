// =============================================================================
// SinoCode CLI - Subagent Worker
// =============================================================================
// Fork 模式子进程入口。由父进程通过 `sinocode subagent-worker <config> <task>` 派生，
// 在独立进程内执行 Agent Loop，结果通过 stdout 末行 JSON 返回。
//
// IPC 协议：
//   - 输入：命令行参数
//       config: SubagentConfig JSON 文件路径
//       task:   任务文本
//   - 输出：
//       stdout 末行: SubagentResult JSON（一行）
//       stderr:     过程日志（tracing）
//   - 退出码（Bug High 修复：统一文档，与函数实现一致）：
//       0 子代理执行成功（SubagentResult.success == true）
//       1 子代理执行失败（SubagentResult.success == false 或 manager.execute 返回 Err）
//       2 启动致命错误（读取配置/构建 provider 失败等，由上层 anyhow::Result 处理）
// =============================================================================

use std::path::PathBuf;

use anyhow::Result;
use tracing::{error, info};

use sinocode_core::subagent::{SubagentConfig, SubagentExecutionMode, SubagentManager};

use crate::provider_factory::{build_provider_and_executor, load_config};

/// Worker 入口：从命令行参数解析输入，执行子代理，写结果到 stdout。
///
/// 返回退出码（Bug High 修复：统一文档）：
///   0 子代理执行成功
///   1 子代理执行失败
///   2 启动致命错误（由上层 anyhow::Result 处理）
pub async fn run_worker(config_path: PathBuf, task: String) -> Result<u8> {
    // ── 读取 SubagentConfig ──
    let config_bytes = std::fs::read(&config_path)
        .map_err(|e| anyhow::anyhow!("读取 SubagentConfig 文件失败 {:?}: {}", config_path, e))?;
    let mut config: SubagentConfig = serde_json::from_slice(&config_bytes)
        .map_err(|e| anyhow::anyhow!("解析 SubagentConfig JSON 失败: {}", e))?;

    // 强制 Inline 防止递归 fork
    config.execution_mode = SubagentExecutionMode::Inline;

    // ── 加载 SinoCodeConfig 并构建 provider/executor ──
    let cc_config = load_config();
    // 与主入口同一优先级：父进程注入的 SINOCODE_PROJECT_ROOT > 进程 cwd。
    // 刻意不读 config.general.project_root（GUI「上次打开的项目」持久化状态），
    // 否则 fork 出的子代理会跑去别的项目改文件；absolutize 保证绝对路径 +
    // 剥 Windows `\\?\` 前缀，与主会话的路径/沙箱判定同坐标系。
    let project_dir = crate::absolutize_project_dir(&crate::resolve_project_dir(
        None,
        std::env::var("SINOCODE_PROJECT_ROOT").ok(),
    ));
    let model_hint = cc_config.general.default_model.clone();
    let oss = false;

    let runtime = build_provider_and_executor(&cc_config, &project_dir, false, &model_hint, oss)
        .await
        .map_err(|e| anyhow::anyhow!("构建 provider/executor 失败: {}", e))?;

    // ── 执行子代理 ──
    info!(
        "subagent-worker 启动: name={}, task 长度={}",
        config.name,
        task.len()
    );

    let manager = SubagentManager::with_router(
        runtime.provider.clone(),
        runtime.executor.clone(),
        sinocode_core::fork_router(&runtime.router, None),
    );
    let result = manager.execute(config, task).await;

    // ── 清理临时配置文件 ──
    let _ = std::fs::remove_file(&config_path);

    match result {
        Ok(subagent_result) => {
            // 序列化为单行 JSON 写入 stdout
            // Bug High 修复：兜底 JSON 必须包含 success 字段，
            // 否则父进程反序列化 SubagentResult 时会失败（success 无 #[serde(default)]）
            let json = serde_json::to_string(&subagent_result).unwrap_or_else(|e| {
                serde_json::json!({
                    "id": "",
                    "name": "",
                    "agent_type": "general",
                    "output": "",
                    "tokens_used": 0,
                    "input_tokens_used": 0,
                    "output_tokens_used": 0,
                    "iterations": 0,
                    "success": false,
                    "error": format!("序列化结果失败: {}", e),
                    "duration_ms": 0,
                })
                .to_string()
            });
            println!("{}", json);
            // 成功执行且 success=true 返回 0，否则 1
            Ok(if subagent_result.success { 0 } else { 1 })
        }
        Err(e) => {
            error!("子代理执行失败: {}", e);
            // 仍输出一个失败结果 JSON，便于父进程解析
            let failure = serde_json::json!({
                "id": "",
                "name": "",
                "agent_type": "general",
                "output": "",
                "tokens_used": 0,
                "input_tokens_used": 0,
                "output_tokens_used": 0,
                "iterations": 0,
                "success": false,
                "error": format!("{}", e),
                "duration_ms": 0,
            });
            println!("{}", failure);
            Ok(1)
        }
    }
}
