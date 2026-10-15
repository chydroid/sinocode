//! 进程标题管理（借鉴 jcode `crates/jcode-base/src/process_title.rs`）
//!
//! 提供：
//! 1. `set_title()`：设置进程标题（argv[0]），跨平台支持 Linux/macOS/Windows
//! 2. Linux 上额外通过 `prctl(PR_SET_NAME)` 设置 `killall` 名（≤15 字符限制），
//!    让 `killall sinocode` 能精准匹配本进程
//! 3. `compact_process_title()`：将 prefix + name 合并并截断到 Linux 15 字符限制内
//! 4. `set_client_session_title()`：会话切换时更新标题为 `sinocode:c:<session_name>`
//!
//! 设计要点：
//! - `KILLALL_PROCESS_NAME = "sinocode"`（7 字符，远低于 15 字符限制）
//! - 调用 `proctitle::set_title()` 后再调用 `prctl`，确保 `killall` 名优先级最高
//! - Windows 下 `proctitle::set_title()` 设置控制台窗口标题，无 `prctl` 等价物
//! - 所有平台特定代码用 `cfg` 门控，无平台依赖时为 no-op

use std::sync::OnceLock;

/// Linux `prctl(PR_SET_NAME)` 设置的进程名最大长度（含结尾 \0）
const LINUX_PROCESS_TITLE_LIMIT: usize = 15;

/// `killall sinocode` 命令匹配的进程名（Linux 平台）
#[cfg(target_os = "linux")]
const KILLALL_PROCESS_NAME: &str = "sinocode";

/// 单次设置 killall 名的全局守卫，避免重复 syscall
static KILLALL_NAME_SET: OnceLock<()> = OnceLock::new();

/// 将 `prefix` 和可选的 `name` 合并为符合 Linux 15 字符限制的进程标题。
///
/// - 仅 `prefix`：原样返回（调用方需自行控制长度）
/// - `prefix + name`：从 `name` 头部取剩余配额的字符追加
///
/// # 示例
/// ```ignore
/// use sinocode_core::process_title::compact_process_title;
/// assert_eq!(compact_process_title("sinocode:c:", Some("fox")), "sinocode:c:fox");
/// assert_eq!(compact_process_title("sinocode:c:", None), "sinocode:c:");
/// // 超长 name 会被截断（"sinocode:c:" 11 字符 + 4 字符 = 15）
/// assert_eq!(compact_process_title("sinocode:c:", Some("abcdefghij")), "sinocode:c:abcd");
/// ```
pub fn compact_process_title(prefix: &str, name: Option<&str>) -> String {
    let mut title = prefix.to_string();
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        let remaining = LINUX_PROCESS_TITLE_LIMIT.saturating_sub(title.len());
        if remaining > 0 {
            title.push_str(&name.chars().take(remaining).collect::<String>());
        }
    }
    title
}

/// 设置进程标题（跨平台），并附加 Linux `killall` 名。
///
/// # 平台行为
/// - **Linux**：`proctitle::set_title()` 修改 argv[0]；`prctl(PR_SET_NAME)`
///   设置 15 字符内的 `killall` 名（仅首次调用，幂等）
/// - **macOS**：`proctitle::set_title()` 修改 argv[0]
/// - **Windows**：`proctitle::set_title()` 设置控制台窗口标题
///
/// # 示例
/// ```ignore
/// use sinocode_core::process_title::set_title;
/// set_title("sinocode");
/// set_title("sinocode:c:fox");
/// ```
pub fn set_title(title: impl AsRef<str>) {
    proctitle::set_title(title.as_ref());
    set_killall_process_name();
}

/// 设置 `killall` 进程名（Linux 专用，幂等）。
///
/// 仅在首次调用时执行 `prctl`，后续调用为 no-op，避免重复 syscall。
/// `KILLALL_PROCESS_NAME = "sinocode"`（7 字符），符合 15 字符限制。
#[cfg(target_os = "linux")]
fn set_killall_process_name() {
    KILLALL_NAME_SET.get_or_init(|| unsafe {
        let mut name = [0u8; 16];
        let bytes = KILLALL_PROCESS_NAME.as_bytes();
        let len = bytes.len().min(name.len().saturating_sub(1));
        name[..len].copy_from_slice(&bytes[..len]);
        let _ = libc::prctl(libc::PR_SET_NAME, name.as_ptr(), 0, 0, 0);
    });
}

/// 非 Linux 平台的 no-op 占位（保持调用方代码统一）。
#[cfg(not(target_os = "linux"))]
fn set_killall_process_name() {
    KILLALL_NAME_SET.get_or_init(|| ());
}

/// 设置通用客户端标题（无会话）。
///
/// 标题为 `sinocode:client`，符合 Linux 15 字符限制（共 13 字符）。
pub fn set_client_generic_title() {
    set_title(compact_process_title("sinocode:client", None));
}

/// 设置带会话 ID 的客户端标题。
///
/// 截断 `session_id` 以满足 Linux 15 字符限制，最终形如 `sinocode:c:<id前缀>`。
///
/// # 参数
/// - `session_id`：会话唯一标识（如 UUID 或 `session_fox_123`）
///
/// # 示例
/// ```ignore
/// use sinocode_core::process_title::set_client_session_title;
/// set_client_session_title("session_fox_123");  // → "sinocode:c:ses"
/// ```
pub fn set_client_session_title(session_id: &str) {
    set_title(compact_process_title("sinocode:c:", Some(session_id)));
}

/// 设置服务端标题（如 `sinocode-server` 进程）。
///
/// 截断 `server_name` 以满足 Linux 15 字符限制。
pub fn set_server_title(server_name: &str) {
    set_title(compact_process_title("sinocode:s:", Some(server_name)));
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_title_prefix_only() {
        assert_eq!(compact_process_title("sinocode:c:", None), "sinocode:c:");
        assert_eq!(
            compact_process_title("sinocode:client", None),
            "sinocode:client"
        );
    }

    #[test]
    fn compact_title_prefix_and_short_name() {
        // "sinocode:c:" (10) + "fox" (3) = 13 ≤ 15
        assert_eq!(
            compact_process_title("sinocode:c:", Some("fox")),
            "sinocode:c:fox"
        );
    }

    #[test]
    fn compact_title_prefix_and_long_name_truncates() {
        // "sinocode:c:" (11) + 4 chars from "abcdefghij" = 15
        assert_eq!(
            compact_process_title("sinocode:c:", Some("abcdefghij")),
            "sinocode:c:abcd"
        );
    }

    #[test]
    fn compact_title_empty_name_falls_back_to_prefix() {
        assert_eq!(compact_process_title("sinocode:c:", Some("")), "sinocode:c:");
        assert_eq!(
            compact_process_title("sinocode:client", Some("")),
            "sinocode:client"
        );
    }

    #[test]
    fn compact_title_long_prefix_no_room_for_name() {
        // prefix 已达 15 字符限制，name 不会被追加
        let prefix = "sinocode:longpre"; // 15 chars
        assert_eq!(compact_process_title(prefix, Some("xyz")), prefix);
    }

    #[test]
    fn compact_title_prefix_exceeds_limit_saturates() {
        // prefix 超过 15 字符时 saturating_sub 返回 0，name 不会被追加
        let prefix = "sinocode:verylongprefix"; // 22 chars
        assert_eq!(compact_process_title(prefix, Some("xyz")), prefix);
    }

    #[test]
    fn compact_title_unicode_name_uses_chars_not_bytes() {
        // 中文字符按 char 计算，剩余 4 个 char 空间
        // "sinocode:c:" (11) + 4 chars of "你好世界会话" = 15 chars
        let result = compact_process_title("sinocode:c:", Some("你好世界会话"));
        assert_eq!(result, "sinocode:c:你好世界");
    }

    #[test]
    fn killall_name_is_within_linux_limit() {
        // "sinocode" = 7 字符，必须 ≤ 15
        #[cfg(target_os = "linux")]
        {
            assert!(KILLALL_PROCESS_NAME.len() <= LINUX_PROCESS_TITLE_LIMIT);
            assert_eq!(KILLALL_PROCESS_NAME, "sinocode");
        }
        // 非 Linux 平台仅验证常量长度
        assert!("sinocode".len() <= LINUX_PROCESS_TITLE_LIMIT);
    }

    #[test]
    fn set_killall_process_name_is_idempotent() {
        // 多次调用不应 panic 或产生副作用
        set_killall_process_name();
        set_killall_process_name();
        set_killall_process_name();
        // 验证 OnceLock 已初始化
        assert!(KILLALL_NAME_SET.get().is_some());
    }

    #[test]
    fn set_title_does_not_panic_for_various_inputs() {
        // 跨平台调用 set_title 不应 panic
        // 注意：实际修改进程标题，测试仅验证不崩溃
        set_title("sinocode");
        set_title("sinocode:c:fox");
        set_title("");
        set_title("测试标题");
    }

    #[test]
    fn set_client_session_title_truncates_long_id() {
        // UUID 形如 "550e8400-e29b-41d4-a716-446655440000" (36 chars)
        // "sinocode:c:" (10) + 5 chars = 15
        let long_id = "550e8400-e29b-41d4-a716-446655440000";
        set_client_session_title(long_id);
        // 不验证实际标题（依赖系统调用），仅验证不崩溃
    }

    #[test]
    fn set_server_title_truncates_long_name() {
        let long_name = "very-long-server-name-that-exceeds-limit";
        set_server_title(long_name);
        // 不验证实际标题，仅验证不崩溃
    }

    #[test]
    fn set_client_generic_title_does_not_panic() {
        set_client_generic_title();
        set_client_generic_title();
    }
}
