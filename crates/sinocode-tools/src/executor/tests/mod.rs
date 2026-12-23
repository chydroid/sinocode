// =============================================================================
// SinoCode Tools - 工具执行器：单元测试：共享夹具
// =============================================================================

use super::*;
use crate::registry::ToolRegistry;
use tempfile::TempDir;

use part1::*;

mod part1;
mod part2;
mod part3;

/// 输出 ANSI 颜色码的测试命令（POSIX 语法，Windows 走默认 Git Bash，其余平台 sh）。
///
/// stdout 带 SGR 颜色 + OSC 标题，stderr 带 SGR 颜色；用于验证各进程输出
/// 捕获点在 decode_output 之后统一调用 strip_ansi_escapes（否则 GUI system
/// 消息把 `\x1b[39m` 渲染成 `[39m` 乱码，2026-12-22 用户截图实况）。
pub(super) fn ansi_emit_command() -> &'static str {
    "printf '\\033[32mgreen-ok\\033[0m\\033]0;title\\007\\n'; printf '\\033[31mred-err\\033[0m\\n' >&2"
}

/// 轮询后台进程直到结束（最多 10 秒），返回最终的 BackgroundProcessInfo。
pub(super) async fn wait_background_finished(
    ex: &ToolExecutor,
    id: u64,
) -> crate::types::BackgroundProcessInfo {
    let mut last = None;
    for _ in 0..100 {
        let info = ex
            .check_background_process(id)
            .await
            .expect("后台进程记录应存在");
        if !info.running {
            return info;
        }
        last = Some(info);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("后台进程 10s 内未结束，最后状态: {:?}", last);
}
