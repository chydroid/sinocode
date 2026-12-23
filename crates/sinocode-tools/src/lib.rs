//! # SinoCode Tools - 工具系统库入口
//!
//! 工具系统是 Agent 与外部世界交互的桥梁，负责：
//! 1. 工具注册与发现
//! 2. 工具执行引擎
//! 3. 内置核心工具集
//! 4. MCP 客户端（Phase 1+）

pub mod attachment_store;
pub mod diff_view;
pub mod error;
pub mod executor;
pub mod file_mutation_queue;
pub mod gitignore;
pub mod html_utils;
pub mod lazy_user_mcp;
pub mod lsp;
pub mod mcp;
pub mod mcp_server;
pub mod partition;
pub mod permission_io;
pub mod process_tree;
pub mod registry;
pub mod script;
pub mod terminal;
pub mod tool_result_store;
pub mod types;
pub mod uri_resolver;
pub mod validation;

// 重新导出核心类型
pub use error::ToolError;
// v1.0.415：导出工具名纠错建议生成器，供 sinocode-core 的 InvalidTool 前置拦截
// 路径复用（此前只挂在执行器内部，Agent 循环更早拦截时模型拿不到定向建议）。
pub use executor::{
    fetch_url_for_context, format_tool_suggestion, normalize_goal_tool_args,
    normalize_todo_write_args, normalize_tool_args, suggest_tool_names, ToolExecutor,
};
pub use mcp::{
    CachedMcpSchema, McpClient, McpHttpClient, McpSchemaCache, McpServerConfig, McpTool,
    McpTransportConfig, PromptArgument, PromptInfo, PromptMessage, PromptMessageContent,
    PromptResult, ResourceContent, ResourceInfo,
};
pub use mcp_server::{McpServer, McpServerRunConfig};
pub use partition::{infer_dependencies, partition_tool_names, ToolPartition};
pub use registry::ToolRegistry;
pub use types::*;

// =============================================================================
// 原子文件写入
// =============================================================================
// Bug High 修复：所有文件编辑工具（write_file/edit_file/patch/hash_edit 等）
// 必须使用原子写入模式，避免进程崩溃/磁盘满/断电时留下半截文件。
//
// 实现策略（POSIX 原子 rename）：
//   1. 写入同目录临时文件（命名 .{原名}.tmp.{random}）
//   2. sync_all 确保数据落盘
//   3. rename 到目标路径（POSIX 原子；Windows MoveFileEx 带 REPLACE_EXISTING 近似原子）
//   4. 失败时清理临时文件
//
// 重要：sync_all + rename 必须在 spawn_blocking 中执行，
// 因为 tokio::fs::File 的 Drop 是 async 的，可能导致 Windows 上 rename 时
// 文件句柄未关闭，触发"拒绝访问 (os error 5)"错误。
// =============================================================================

use std::path::Path;

/// 解码命令/进程输出字节为字符串，避免中文 Windows 等环境下出现乱码。
///
/// 解码顺序：
/// 1. 优先 UTF-8（现代工具默认输出 UTF-8）。
/// 2. UTF-8 失败时，按常见东亚编码依次尝试：GBK（简体中文 cp936）、
///    Shift_JIS（日文）、Big5（繁体中文），任一能完整解码即采用。
/// 3. 全部失败则回退到 `from_utf8_lossy`（无效字节替换为 U+FFFD）。
///
/// 这样既能正确显示 UTF-8 输出，也能恢复中文 Windows 上 git/cargo/python
/// 等命令以 GBK 编码输出的中文内容，避免出现 `` 乱码。
///
/// 传统编码探测在所有平台启用：项目文件常由中文 Windows 编辑器写成 GBK，
/// 随后在 Linux/macOS 上被读取（与 `sinocode-sandbox` 的规则文件解码口径一致）。
pub fn decode_output(bytes: &[u8]) -> String {
    // 1) 先尝试 UTF-8
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }

    // 2) 尝试常见东亚编码
    // Windows 中文系统常用 GBK (Codepage 936)
    let (s, _, had_errors) = encoding_rs::GBK.decode(bytes);
    if !had_errors {
        return s.into_owned();
    }
    // 尝试 Shift_JIS (日文)
    let (s, _, had_errors) = encoding_rs::SHIFT_JIS.decode(bytes);
    if !had_errors {
        return s.into_owned();
    }
    // 尝试 Big5 (繁体中文)
    let (s, _, had_errors) = encoding_rs::BIG5.decode(bytes);
    if !had_errors {
        return s.into_owned();
    }

    // 3) 最终回退：lossy 解码
    String::from_utf8_lossy(bytes).into_owned()
}

/// 剥离进程输出里的 ANSI/VT 转义序列，返回纯可见文本。
///
/// Vite/rollup/cargo 等工具即使 stdout 是管道也会输出 SGR 颜色码；这些字节
/// 进入 GUI system 消息（后台命令完成回执的「[输出尾部]」）后按纯文本渲染，
/// ESC 不可见、剩下的 `[39m[1m[2m` 呈现为乱码。所有进程输出捕获点
/// （run_command 流式/非流式/OS 沙箱、后台读取、转后台移交、自定义工具）
/// 必须在 `decode_output` 之后调用本函数，保证模型与 GUI 拿到的都是纯文本。
///
/// 覆盖面与 CLI TUI 的 `strip_ansi` 同口径（够用 + 不误伤）：
/// - CSI 序列 `ESC [ 参数… 终止字母`（颜色、光标、清屏、SGR…）；
/// - OSC 序列 `ESC ] … BEL/ST`（标题、超链接、OSC52）；
/// - 字符集指定等多字节转义（`ESC ( B` 等）与其它单字节转义。
///
///   只剥离、不解析 SGR 重新着色（渲染层有自己的配色）。
pub fn strip_ansi_escapes(s: &str) -> String {
    if !s.contains('\x1b') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for n in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&n) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(n) = chars.next() {
                    if n == '\x07' {
                        break;
                    }
                    if n == '\x1b' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            Some('(') | Some(')') | Some('#') | Some('%') => {
                chars.next();
                chars.next();
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// 文件编码类型：用于编辑链路"读-改-写"往返一致。
/// - `Utf8`：UTF-8（或 lossy 回退，回退场景写回按 UTF-8 处理）
/// - `Legacy(&'static Encoding)`：检测到的传统编码（GBK/Shift_JIS/Big5）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileEncoding {
    Utf8,
    Legacy(&'static encoding_rs::Encoding),
}

/// 检测文件字节流编码并解码，供文件编辑链路使用（H2 编码对称修复）。
///
/// 与 `decode_output` 的区别：同时返回检测到的编码与 BOM 标记，
/// 编辑写回时通过 `encode_with_encoding` 按同一编码重新编码，
/// 保证 GBK 等非 UTF-8 文件"能读也能改"，且读写往返不静默改变编码。
///
/// 返回 `(解码文本, 编码, 是否含 UTF-8 BOM)`。BOM 被剥离，不进入文本，
/// 避免模型从 read_file 复制首行文本做 old_str 时因隐含 BOM 匹配失败；
/// 写回时由 `encode_with_encoding` 恢复 BOM。
pub fn decode_with_encoding(bytes: &[u8]) -> (String, FileEncoding, bool) {
    // UTF-8 BOM 检测（EF BB BF）
    let has_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    let payload = if has_bom { &bytes[3..] } else { bytes };

    if let Ok(s) = std::str::from_utf8(payload) {
        return (s.to_string(), FileEncoding::Utf8, has_bom);
    }

    for enc in [encoding_rs::GBK, encoding_rs::SHIFT_JIS, encoding_rs::BIG5] {
        let (s, _, had_errors) = enc.decode(payload);
        if !had_errors {
            return (s.into_owned(), FileEncoding::Legacy(enc), false);
        }
    }

    (
        String::from_utf8_lossy(payload).into_owned(),
        FileEncoding::Utf8,
        has_bom,
    )
}

/// 按指定编码重新编码文本（与 `decode_with_encoding` 配对）。
///
/// - UTF-8：直接输出 UTF-8 字节（has_bom 时前置 BOM）
/// - Legacy：按原编码重新编码，保持文件编码不变
///
/// 返回 `(字节, 是否无损)`。Legacy 编码里出现原编码无法表示的字符时，
/// `encoding_rs` 会用 `&#NNNN;` 数字实体替换——旧实现把 `had_errors` 丢掉，
/// 文件被静默写坏且调用方毫不知情（模型以为写入成功，用户看到一串实体）。
/// 调用方必须把 `false` 转成用户/模型可见的提示。
pub fn encode_with_encoding(
    content: &str,
    encoding: FileEncoding,
    has_bom: bool,
) -> (Vec<u8>, bool) {
    let mut out: Vec<u8> = Vec::new();
    if has_bom {
        out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    let lossless = match encoding {
        FileEncoding::Utf8 => {
            out.extend_from_slice(content.as_bytes());
            true
        }
        FileEncoding::Legacy(enc) => {
            let (bytes, _, had_errors) = enc.encode(content);
            out.extend_from_slice(&bytes);
            !had_errors
        }
    };
    (out, lossless)
}

/// 原子写入文件（async 版本）
///
/// 使用 temp file + rename 模式，保证写入要么完全成功要么完全失败，
/// 不会因崩溃/磁盘满留下半截文件。
///
/// # 参数
/// - `path`: 目标文件路径
/// - `content`: 文件内容
///
/// # 错误
/// 任何 IO 错误都会返回 Err，临时文件会被清理。
pub async fn atomic_write_file(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let path = path.to_path_buf();
    let content = content.to_vec();

    // 在 spawn_blocking 中执行同步 IO，确保文件句柄在 rename 前完全关闭
    tokio::task::spawn_blocking(move || atomic_write_file_sync(&path, &content))
        .await
        .map_err(|e| std::io::Error::other(format!("spawn_blocking 失败: {}", e)))?
}

/// 原子写入文件（sync 版本，用于 spawn_blocking 场景或同步代码路径）
///
/// 优先使用 tempfile crate 的 NamedTempFile + persist，它在 Windows 上
/// 正确处理 MoveFileEx + MOVEFILE_REPLACE_EXISTING，同时保证"要么全写要么不写"。
///
/// 针对本产品在真实项目（如 csip-php）里遇到的 os error 5（拒绝访问）做了加固：
/// 1. 写入前清除目标文件的 Windows 只读属性——只读文件无法被 rename 替换；
/// 2. 若 persist（rename 覆盖）仍因目标文件被其它进程占用 / ACL 拒绝而失败，
///    且是 PermissionDenied，则降级为直接截断写入（File::create + write）。
///    Windows 上文件即使被打开（仅读/写共享）断开 rename 时，截断写入仍可成功，
///    优先保证内容写成功，用一次非原子性换可靠性。
pub fn atomic_write_file_sync(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use tempfile::NamedTempFile;

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "无效路径: 无父目录")
    })?;

    std::fs::create_dir_all(parent)?;

    // Windows 上只读目标文件会阻止 rename 替换（os error 5），先清除只读属性
    #[cfg(target_os = "windows")]
    clear_readonly_attribute(path);

    // 在同目录创建临时文件（避免跨设备 rename 失败）
    let mut tmp = match NamedTempFile::new_in(parent) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // 同目录创建临时文件被拒（目录 ACL 或临时文件冲突）：直接截断写入
            return write_file_direct_with_retry(path, content);
        }
        Err(e) => return Err(e),
    };
    {
        use std::io::Write;
        tmp.write_all(content)?;
        tmp.as_file().sync_all()?;
    }
    match tmp.persist(path) {
        Ok(_) => Ok(()),
        Err(err) => {
            // persist（rename 覆盖）失败：最常见是目标文件被其它进程占用
            // （Windows 上 rename 替换需目标具备 FILE_SHARE_DELETE），或文件/目录 ACL 拒绝。
            // 降级为直接截断写入——目标被打开（允许读/写共享）时仍可成功。
            if err.error.kind() == std::io::ErrorKind::PermissionDenied {
                return write_file_direct_with_retry(path, content);
            }
            Err(std::io::Error::other(format!(
                "原子写入 persist 失败: {}",
                err.error
            )))
        }
    }
}

/// 直接截断写入并用尽力短暂重试（覆盖被占用/瞬时锁的目录与文件）
fn write_file_direct_with_retry(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut last_err: Option<std::io::Error> = None;
    for attempt in 0..3 {
        match std::fs::File::create(path) {
            Ok(mut f) => {
                match f.write_all(content).and_then(|_| f.sync_all()) {
                    Ok(()) => {
                        // 清除可能的只读残留（Windows），确保后续可再次覆盖
                        #[cfg(target_os = "windows")]
                        clear_readonly_attribute(path);
                        return Ok(());
                    }
                    Err(e) => {
                        last_err = Some(e);
                        // 允许 write_all 的 would_block 型瞬时锁短暂等待后重试
                        if attempt < 2 {
                            std::thread::sleep(std::time::Duration::from_millis(
                                40 * (attempt + 1),
                            ));
                        }
                    }
                }
            }
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(40 * (attempt + 1)));
                }
            }
        }
    }
    let detail = last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| "未知".to_string());
    Err(std::io::Error::other(format!(
        "原子写入被拒(文件可能被占用或目录只读)，直接写入也未能完成: {}",
        detail
    )))
}

/// 清除目标文件的 Windows 只读属性（防止 rename 覆盖目标时 os error 5）
#[cfg(target_os = "windows")]
fn clear_readonly_attribute(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_READONLY, FILE_FLAGS_AND_ATTRIBUTES,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let ptr = PCWSTR(wide.as_ptr());
    let attrs = unsafe { GetFileAttributesW(ptr) };
    if attrs == u32::MAX {
        // INVALID_FILE_ATTRIBUTES
        return;
    }
    if attrs & FILE_ATTRIBUTE_READONLY.0 != 0 {
        let _ = unsafe {
            SetFileAttributesW(
                ptr,
                FILE_FLAGS_AND_ATTRIBUTES(attrs & !FILE_ATTRIBUTE_READONLY.0),
            )
        };
    }
}

#[cfg(test)]
mod atomic_write_tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_atomic_write_file_creates_new_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test.txt");
        atomic_write_file(&path, b"hello world").await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello world");
    }

    #[tokio::test]
    async fn test_atomic_write_file_overwrites_existing() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test.txt");
        std::fs::write(&path, b"old content").unwrap();

        atomic_write_file(&path, b"new content").await.unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"new content");
    }

    #[tokio::test]
    async fn test_atomic_write_file_creates_parent_dirs() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sub").join("dir").join("test.txt");

        atomic_write_file(&path, b"nested").await.unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"nested");
    }

    #[tokio::test]
    async fn test_atomic_write_file_sync_basic() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sync_test.txt");

        atomic_write_file_sync(&path, b"sync content").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"sync content");
    }

    #[tokio::test]
    async fn test_atomic_write_file_no_tmp_residue() {
        // 验证写入成功后临时文件被清理
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("clean.txt");

        atomic_write_file(&path, b"clean").await.unwrap();

        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1, "应只保留目标文件，无临时文件残留");
    }

    /// v1.0.280 回归：Windows 上目标文件带只读属性时必须能成功覆盖
    ///
    /// 复现场景：模型 write_file 时若目标被设过只读，rename 替换会报
    /// "拒绝访问 (os error 5)"。本测试先用 windows 只读属性标记目标，
    /// 再调用原子写，验证 clear_readonly_attribute + 成功覆盖。
    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_atomic_write_file_overwrites_readonly_windows() {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{
            GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_READONLY,
            FILE_FLAGS_AND_ATTRIBUTES,
        };
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("readonly.txt");
        std::fs::write(&path, b"old").unwrap();

        // 设置只读属性
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let ptr = windows::core::PCWSTR(wide.as_ptr());
        let attrs = unsafe { GetFileAttributesW(ptr) };
        unsafe {
            SetFileAttributesW(
                ptr,
                FILE_FLAGS_AND_ATTRIBUTES(attrs | FILE_ATTRIBUTE_READONLY.0),
            )
        }
        .unwrap();
        assert_ne!(
            unsafe { GetFileAttributesW(ptr) } & FILE_ATTRIBUTE_READONLY.0,
            0,
            "前置条件失败：应已设为只读"
        );

        // 覆盖写入
        atomic_write_file_sync(&path, b"new-content").unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"new-content",
            "只读文件也应能被覆盖"
        );

        // 写完后不应残留只读属性（保证后续可再覆盖）
        let after = unsafe { GetFileAttributesW(ptr) };
        assert_eq!(after & FILE_ATTRIBUTE_READONLY.0, 0, "写入后应清除只读属性");
    }
}

#[cfg(test)]
mod strip_ansi_tests {
    use super::strip_ansi_escapes;

    #[test]
    fn plain_text_is_untouched() {
        assert_eq!(strip_ansi_escapes("普通文本 build ok"), "普通文本 build ok");
    }

    #[test]
    fn sgr_color_codes_are_stripped() {
        assert_eq!(strip_ansi_escapes("\x1b[31m失败\x1b[0m"), "失败");
        assert_eq!(strip_ansi_escapes("\x1b[1;32m绿\x1b[m"), "绿");
        // 截图实况：Vite/rollup 输出尾部的 [39m[1m[2m 乱码来源
        assert_eq!(
            strip_ansi_escapes("\x1b[39m\x1b[1m\x1b[2m✓ built in 3.2s\x1b[22m"),
            "✓ built in 3.2s"
        );
    }

    #[test]
    fn cursor_and_clear_sequences_are_stripped() {
        assert_eq!(strip_ansi_escapes("\x1b[2J\x1b[H正文"), "正文");
        assert_eq!(strip_ansi_escapes("前\x1b[10;20H后"), "前后");
    }

    #[test]
    fn osc_title_and_hyperlink_are_stripped() {
        assert_eq!(strip_ansi_escapes("\x1b]0;标题\x07正文"), "正文");
        assert_eq!(
            strip_ansi_escapes("\x1b]8;;http://x\x1b\\链接\x1b]8;;\x1b\\"),
            "链接"
        );
    }

    #[test]
    fn charset_and_lone_escape_are_stripped() {
        assert_eq!(strip_ansi_escapes("\x1b(Babc"), "abc");
        assert_eq!(strip_ansi_escapes("abc\x1b"), "abc");
        assert_eq!(strip_ansi_escapes("\x1b7保存\x1b8"), "保存");
    }

    #[test]
    fn multibyte_text_and_newlines_are_preserved() {
        assert_eq!(
            strip_ansi_escapes("\x1b[32m编译完成\x1b[0m\n下一行"),
            "编译完成\n下一行"
        );
    }
}
