// =============================================================================
// SinoCode TUI - 剪贴板读写（OSC52 复制 / Ctrl+V 文本、图片与文件列表粘贴）
// =============================================================================
// 自 tui.rs 拆出：tui.rs 已到 9000 行体积棘轮上限。逻辑与原注释零改动，
// 仅把函数可见性提升为 pub(super) 并由 tui.rs `use clipboard::*;` 引入。

use std::io;

/// 复制文本到系统剪贴板（OSC52）
///
/// 不依赖外部 `clip`/`pbcopy`：写 `ESC ] 52 ; c ; <base64> BEL`，Windows
/// Terminal / iTerm2 / kitty 等现代终端直接把 base64 解进系统剪贴板，SSH 会话
/// 也能透传（剪贴板在**本地**端，正是所求）。不支持的终端忽略序列，无副作用。
pub(super) fn copy_to_clipboard(text: &str) -> anyhow::Result<()> {
    use base64::Engine;
    use std::io::Write;
    let b64 = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = io::stdout();
    write!(out, "\x1b]52;c;{}\x07", b64)?;
    out.flush()?;
    Ok(())
}

/// 触碰系统剪贴板的测试串行锁（Windows 剪贴板是全局资源，并行测试会互相清场）。
#[cfg(all(test, windows))]
pub(super) static CLIPBOARD_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 清理超龄的剪贴板临时图片（`%TEMP%/sinocode-clipboard-*.png`，24 小时前）。
///
/// Ctrl+V 每次粘贴都落一个新 PNG，不清理会长期堆积；只删超龄文件，
/// 避免误删仍在输入框中引用、尚未发送的 `@image:` 引用。
pub(super) fn cleanup_stale_clipboard_images() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let cutoff =
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(24 * 60 * 60));
    let Some(cutoff) = cutoff else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !(name.starts_with("sinocode-clipboard-") && name.ends_with(".png")) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if modified < cutoff {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 读取系统剪贴板（Ctrl+V / Shift+Insert）
///
/// 与 [`copy_to_clipboard`] 的 OSC52 对称：读的是**本地**终端所在机器的剪贴板。
/// SSH 会话下 OSC52 写的是客户端剪贴板、这里读的是远端剪贴板，两者不互通——
/// 这是终端协议的限制，不在此处兜底。
#[cfg(windows)]
pub(super) fn read_clipboard() -> anyhow::Result<String> {
    // 必须走 `get_clipboard_string`：它先 `OpenClipboard`（带重试）再读。
    // 直接调 `formats::Unicode.read_clipboard` 只做 `GetClipboardData`，
    // 不先打开剪贴板 → 必然返回 1418「线程没有打开的剪贴板」。
    // 会话实证：WezTerm 把 Ctrl+V 原样送给应用（pwsh 由终端自己处理），
    // 旧实现因此只报错、贴不进来。
    clipboard_win::get_clipboard_string().map_err(|e| anyhow::anyhow!("{e:?}"))
}

#[cfg(not(windows))]
pub(super) fn read_clipboard() -> anyhow::Result<String> {
    // 依次尝试平台常见的剪贴板读取命令（首个成功即返回）
    let candidates: &[(&str, &[&str])] = &[
        ("pbpaste", &[]),
        ("wl-paste", &["--no-newline"]),
        ("xclip", &["-selection", "clipboard", "-o"]),
        ("xsel", &["--clipboard", "--output"]),
    ];
    let mut last_err = String::new();
    for (cmd, args) in candidates {
        match std::process::Command::new(cmd).args(*args).output() {
            Ok(out) if out.status.success() => {
                return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
            }
            Ok(out) => last_err = format!("{cmd} 退出码 {:?}", out.status.code()),
            Err(e) => last_err = format!("{cmd}: {e}"),
        }
    }
    Err(anyhow::anyhow!("没有可用的剪贴板读取工具（{last_err}）"))
}

/// 读取系统剪贴板里的图片，转成 PNG 字节（Ctrl+V 图片粘贴，对标 Pi）。
///
/// 返回 `Ok(None)` = 剪贴板没有图片（正常情况，回退文本粘贴）；
/// `Err` = 有图但读取/转码失败（调用方记日志后同样回退文本）。
#[cfg(windows)]
pub(super) fn read_clipboard_image() -> anyhow::Result<Option<Vec<u8>>> {
    use clipboard_win::{formats, raw};
    // 与 get_clipboard_string 同款带重试打开：其它进程短暂持有剪贴板时
    // 直接 open 会失败（截图工具/浏览器复制瞬间尤其常见）。
    let _clip = clipboard_win::Clipboard::new_attempts(10)
        .map_err(|e| anyhow::anyhow!("打开剪贴板失败：{e:?}"))?;
    // 注册格式 "PNG"（浏览器复制图片时提供）优先：无需转码。
    if let Some(png_format) = raw::register_format("PNG") {
        if raw::is_format_avail(png_format.get()) {
            let mut data = Vec::new();
            raw::get_vec(png_format.get(), &mut data)
                .map_err(|e| anyhow::anyhow!("读取剪贴板 PNG 失败：{e:?}"))?;
            if !data.is_empty() {
                return Ok(Some(data));
            }
        }
    }
    // 截图/画图复制走 CF_DIBV5 / CF_DIB：BITMAPINFOHEADER + 像素，
    // 补上 14 字节 BMP 文件头即是完整 BMP，交给 image crate 解码转 PNG。
    for format in [formats::CF_DIBV5, formats::CF_DIB] {
        if !raw::is_format_avail(format) {
            continue;
        }
        let mut dib = Vec::new();
        raw::get_vec(format, &mut dib).map_err(|e| anyhow::anyhow!("读取剪贴板位图失败：{e:?}"))?;
        let Some(bmp) = dib_to_bmp(&dib) else {
            continue;
        };
        let img = image::load_from_memory(&bmp)
            .map_err(|e| anyhow::anyhow!("解码剪贴板位图失败：{e}"))?;
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| anyhow::anyhow!("编码剪贴板图片失败：{e}"))?;
        return Ok(Some(png));
    }
    Ok(None)
}

/// CF_DIB(V5) 裸字节 → 完整 BMP 文件（补 BITMAPFILEHEADER）。
///
/// 像素偏移必须按头算：BITMAPINFOHEADER(40) 后可能有调色板；
/// BI_BITFIELDS(3)/BI_ALPHABITFIELDS(6) 时 40 字节头后还跟着 3/4 个
/// u32 掩码（截图工具常见的 32 位 top-down DIB 即此形态）。
/// 偏移算错会把掩码/调色板当像素，解出整幅花屏。
#[cfg(windows)]
pub(super) fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 12 {
        return None;
    }
    let read_u32 = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(dib.get(at..at + 4)?.try_into().ok()?))
    };
    let read_u16 = |at: usize| -> Option<u16> {
        Some(u16::from_le_bytes(dib.get(at..at + 2)?.try_into().ok()?))
    };
    let header_size = read_u32(0)? as usize;
    let pixel_offset = if header_size == 12 {
        // BITMAPCOREHEADER：调色板项 3 字节（RGBTRIPLE）
        let bits = read_u16(10)?;
        let colors = if bits <= 8 { 1usize << bits } else { 0 };
        header_size + colors * 3
    } else {
        if header_size < 40 || header_size > dib.len() || dib.len() < 40 {
            return None;
        }
        let bits = read_u16(14)?;
        let compression = read_u32(16)?;
        let mut colors = read_u32(32)? as usize;
        if colors == 0 && bits <= 8 {
            colors = 1usize << bits;
        }
        let mut offset = header_size + colors * 4;
        if header_size == 40 && compression == 3 {
            offset += 3 * 4;
        }
        if header_size == 40 && compression == 6 {
            offset += 4 * 4;
        }
        offset
    };
    if pixel_offset > dib.len() {
        return None;
    }
    let file_size = 14usize.checked_add(dib.len())?;
    if file_size > u32::MAX as usize {
        return None;
    }
    let mut bmp = Vec::with_capacity(file_size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(file_size as u32).to_le_bytes());
    bmp.extend_from_slice(&[0u8; 4]);
    bmp.extend_from_slice(&((14 + pixel_offset) as u32).to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

#[cfg(target_os = "macos")]
pub(super) fn read_clipboard_image() -> anyhow::Result<Option<Vec<u8>>> {
    // macOS 剪贴板图片：osascript 取 «class PNGf»，输出形如
    // `«data PNGf89504E47...»`（十六进制）。无图片时脚本失败 → 静默回退文本。
    let out = std::process::Command::new("osascript")
        .args(["-e", "get the clipboard as «class PNGf»"])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let s = String::from_utf8_lossy(&o.stdout);
            Ok(parse_osascript_png_hex(&s))
        }
        _ => Ok(None),
    }
}

/// 解析 osascript `«data PNGf<hex>»` 输出为 PNG 字节；格式不符返回 None。
#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_osascript_png_hex(text: &str) -> Option<Vec<u8>> {
    let start = text.find("PNGf")? + 4;
    let end = text[start..].find('»')? + start;
    let hex = text[start..end].trim();
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let raw = hex.as_bytes();
    for i in (0..raw.len()).step_by(2) {
        let s = std::str::from_utf8(&raw[i..i + 2]).ok()?;
        bytes.push(u8::from_str_radix(s, 16).ok()?);
    }
    Some(bytes)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(super) fn read_clipboard_image() -> anyhow::Result<Option<Vec<u8>>> {
    // Wayland 优先（wl-paste 能列出类型，空剪贴板不会串到 X11 的旧内容），
    // 其次 X11 的 xclip。
    let candidates: &[(&str, &[&str])] = &[
        ("wl-paste", &["--type", "image/png", "--no-newline"]),
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        ),
    ];
    for (cmd, args) in candidates {
        match std::process::Command::new(cmd).args(*args).output() {
            Ok(out) if out.status.success() && !out.stdout.is_empty() => {
                return Ok(Some(out.stdout));
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    Ok(None)
}

/// 读取剪贴板里的文件列表（资源管理器「复制」图片文件 → CF_HDROP），
/// 只保留支持的图片扩展名。无文件列表/非图片文件返回空（回退文本粘贴）。
#[cfg(windows)]
pub(super) fn read_clipboard_image_files() -> Vec<std::path::PathBuf> {
    use clipboard_win::Getter as _;
    let Ok(_clip) = clipboard_win::Clipboard::new_attempts(10) else {
        return Vec::new();
    };
    let mut files = Vec::<String>::new();
    if clipboard_win::formats::FileList
        .read_clipboard(&mut files)
        .is_err()
    {
        return Vec::new();
    }
    files
        .into_iter()
        .map(std::path::PathBuf::from)
        .filter(|p| {
            matches!(
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .as_deref(),
                Some("png" | "jpg" | "jpeg" | "gif" | "webp")
            )
        })
        .collect()
}

#[cfg(not(windows))]
pub(super) fn read_clipboard_image_files() -> Vec<std::path::PathBuf> {
    // 非 Windows 平台没有统一的文件列表剪贴板格式，交由文本路径处理。
    Vec::new()
}
