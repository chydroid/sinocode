// =============================================================================
// SinoCode CLI - 日志写入与脱敏
// =============================================================================

// =============================================================================
// M15 修复：日志文件大小限制 + 轮转 + 旧日志清理
// =============================================================================

/// 清理超过指定天数的旧日志文件
///
/// 安全策略：
/// 1. 严格限定文件名前缀 `sinocode-` 和扩展名 `.log`（含轮转后缀 `.log.N`）
/// 2. 验证日期部分为合法 `YYYY-MM-DD` 格式，避免误删非日志文件
/// 3. 验证条目为文件而非目录，避免误删同名子目录
/// 4. 使用日期字符串字典序比较（ISO 日期格式天然支持）
pub(crate) fn cleanup_old_logs(log_dir: &std::path::Path, max_age_days: i64) {
    let cutoff = chrono::Local::now() - chrono::Duration::days(max_age_days);
    let cutoff_str = cutoff.format("%Y-%m-%d").to_string();

    if let Ok(entries) = std::fs::read_dir(log_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();

            // 严格限定前缀：必须是 sinocode- 开头
            if !name_str.starts_with("sinocode-") {
                continue;
            }

            // 验证条目是文件而非目录
            // 避免误删同目录下的 memory/ 等子目录
            if !entry.metadata().map(|m| m.is_file()).unwrap_or(false) {
                continue;
            }

            // 提取日期部分并验证格式
            if let Some(date_part) = name_str.strip_prefix("sinocode-") {
                let date_str: String = date_part.chars().take_while(|c| *c != '.').collect();
                // 验证日期格式为 YYYY-MM-DD（10 字符，第 5 和第 8 位为 '-'，其余为数字）
                // 这同时过滤掉非日志文件（如 events-*.jsonl、notes-*.txt 等）
                if !is_valid_iso_date(&date_str) {
                    continue;
                }
                // 字符串比较：YYYY-MM-DD 格式可直接字典序比较
                if date_str < cutoff_str {
                    let _ = std::fs::remove_file(entry.path());
                    tracing::debug!("清理旧日志: {}", name_str);
                }
            }
        }
    }
}

/// 验证字符串是否为合法的 ISO 日期格式 `YYYY-MM-DD`。
///
/// 仅做格式校验（4 位数字-2 位数字-2 位数字），不校验日期合法性
/// （如 2026-02-30 也会通过），因为清理逻辑用的是字典序比较，
/// 格式合法但日期非法的文件名不会影响正确文件的清理。
pub(crate) fn is_valid_iso_date(s: &str) -> bool {
    s.len() == 10
        && s.as_bytes()[4] == b'-'
        && s.as_bytes()[7] == b'-'
        && s.as_bytes()[0..4].iter().all(|b| b.is_ascii_digit())
        && s.as_bytes()[5..7].iter().all(|b| b.is_ascii_digit())
        && s.as_bytes()[8..10].iter().all(|b| b.is_ascii_digit())
}

/// 轮转日志文件：sinocode-YYYY-MM-DD.log → .1.log, .1.log → .2.log, ...
/// 保留最多 max_rotations 份轮转文件，超过的删除最旧的
pub(crate) fn rotate_log(log_dir: &std::path::Path, base_name: &str, max_rotations: usize) {
    // 从最旧的开始删除
    for i in (1..=max_rotations).rev() {
        let path = log_dir.join(format!("{}.{}", base_name, i));
        if path.exists() {
            if i == max_rotations {
                let _ = std::fs::remove_file(&path);
            } else {
                let next = log_dir.join(format!("{}.{}", base_name, i + 1));
                let _ = std::fs::rename(&path, &next);
            }
        }
    }
    // 当前日志文件轮转为 .1.log
    let current = log_dir.join(base_name);
    let rotated = log_dir.join(format!("{}.1", base_name));
    let _ = std::fs::rename(&current, &rotated);
}

/// 包装日志文件写入器，当文件超过大小限制时自动轮转
pub(crate) struct LogWriter {
    file: std::sync::Mutex<std::fs::File>,
    path: std::path::PathBuf,
    max_size: u64,
    max_rotations: usize,
    /// 当前文件对应的本地日期（YYYY-MM-DD）。跨天时按当日日期重开新文件。
    current_date: String,
}

impl LogWriter {
    pub(crate) fn new(
        file: std::fs::File,
        path: std::path::PathBuf,
        max_size: u64,
        max_rotations: usize,
    ) -> Self {
        Self {
            file: std::sync::Mutex::new(file),
            path,
            max_size,
            max_rotations,
            current_date: today_date_string(),
        }
    }

    /// 测试/内部用：以指定「当前日期」构造，便于模拟跨天。
    #[cfg(test)]
    fn with_date(
        file: std::fs::File,
        path: std::path::PathBuf,
        max_size: u64,
        max_rotations: usize,
        date: String,
    ) -> Self {
        Self {
            file: std::sync::Mutex::new(file),
            path,
            max_size,
            max_rotations,
            current_date: date,
        }
    }

    pub(crate) fn maybe_rotate(&self) {
        let Ok(file) = self.file.lock() else { return };
        if let Ok(metadata) = file.metadata() {
            if metadata.len() >= self.max_size {
                drop(file);
                // 释放锁后执行轮转
                let base_name = self
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("sinocode.log");
                let parent = self
                    .path
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."));
                rotate_log(parent, base_name, self.max_rotations);
                // 重新打开文件
                if let Ok(new_file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)
                {
                    if let Ok(mut guard) = self.file.lock() {
                        *guard = new_file;
                    }
                }
            }
        }
    }

    /// v1.0.685：跨天滚动。TUI/REPL 常驻数天时，旧实现把全部日志写进启动
    /// 那天的文件，当日日志恒空。日期变化即按 `sinocode-<新日期>.log`
    /// 重开文件（沿用大小轮转/清理约定），后续写入全部落新文件。
    ///
    /// 只对 `sinocode-YYYY-MM-DD.log` 命名的路径生效；其它命名的文件
    /// （测试或调用方自定义路径）保持原路径不动，避免误改语义。
    fn maybe_roll_date(&mut self, today: &str) {
        if today == self.current_date {
            return;
        }
        let Some(name) = self.path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        let Some(date_part) = name
            .strip_prefix("sinocode-")
            .and_then(|rest| rest.strip_suffix(".log"))
        else {
            return;
        };
        if !is_valid_iso_date(date_part) || date_part != self.current_date {
            return;
        }
        let new_path = self.path.with_file_name(format!("sinocode-{today}.log"));
        let Ok(new_file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&new_path)
        else {
            // 打开失败保持旧文件继续写，绝不因滚动失败丢日志
            return;
        };
        if let Ok(mut guard) = self.file.lock() {
            *guard = new_file;
            self.path = new_path;
            self.current_date = today.to_string();
        }
    }
}

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // 跨天检查每次 write 都做：取本地日期是进程内缓存的廉价调用，
        // 且日志默认 error 级、事件稀疏，不构成热路径。
        let today = today_date_string();
        self.maybe_roll_date(&today);
        // 检查是否需要轮转（每 4KB 检查一次以减少开销）
        if buf.len() >= 4096 {
            self.maybe_rotate();
        }
        let mut guard = self
            .file
            .lock()
            .map_err(|_| std::io::Error::other("日志锁获取失败"))?;
        guard.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut guard = self
            .file
            .lock()
            .map_err(|_| std::io::Error::other("日志锁获取失败"))?;
        guard.flush()
    }
}

/// 当前本地日期（YYYY-MM-DD），与 main.rs 的日志文件命名同源。
fn today_date_string() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

// =============================================================================
// v1.0.418：日志落盘前的 URL query 脱敏
// =============================================================================
// 背景：`sinocode_models::provider::mask_url_secrets` 只在 provider 的**错误构造点**
// 调用，且依赖一份"已知敏感参数名"清单。任何新增 provider、或把 URL 塞进
// `tracing::info!("{:?}", …)` 的地方，都会绕过它。Gemini 的 `key=` 参数此前
// 就因此把真实 API Key 落进了 ~/.sinocode/logs/。
//
// 做法：在**日志写入层**统一抹掉 URL 的整段 query。`redact_url_queries` 不依赖
// 参数名清单，所以能兜住清单里没有、以后也不会加进去的所有敏感参数。
//
// 只做 URL 脱敏，**不**调用 `log_redact::sanitize_log_value`——它会把内容截断到
// 160 字符，那是给结构化字段值设计的，用在日志行上会毁掉诊断信息。
//
// 为什么按 flush 边界而不是 write 边界处理：tracing 的 fmt layer 在每个事件
// 写完后调用 flush，按 flush 冲刷能拿到**完整行**。若按 write 处理，缓冲区
// 恰好从 URL 中间切断时就会漏掉密钥（切在 `?` 之前则完全失效），
// 强行处理还会切坏跨块的多字节 UTF-8 字符。

/// 单次 flush 前最多缓冲的字节数。超过则强制冲刷，避免异常情况下无限增长。
pub(crate) const REDACT_BUFFER_MAX: usize = 64 * 1024;

/// 包装任意 writer，在冲刷前对完整行做 URL query 脱敏。
pub(crate) struct RedactingWriter<W> {
    inner: W,
    buf: Vec<u8>,
}

impl<W: std::io::Write> RedactingWriter<W> {
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            buf: Vec::new(),
        }
    }

    /// 对缓冲内容逐行脱敏后写入内层，并清空缓冲。
    pub(crate) fn flush_sanitized(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        // 非 UTF-8 用有损转换兜底：日志不应因为一个坏字节而整体丢失
        let text = String::from_utf8_lossy(&self.buf);
        let redacted: String = text
            .split_inclusive('\n')
            .map(sinocode_core::log_redact::redact_url_queries)
            .collect();
        self.buf.clear();
        self.inner.write_all(redacted.as_bytes())
    }
}

impl<W: std::io::Write> std::io::Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(buf);
        if self.buf.len() >= REDACT_BUFFER_MAX {
            self.flush_sanitized()?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_sanitized()?;
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn log_writer_rolls_to_new_file_on_date_change() {
        let dir = tempfile::tempdir().unwrap();
        // 直接测滚动机制（固定日期）：write 边界每次取真实当日日期，
        // 若在本测试里走 write 会被真实日期干扰；write 触发另有专门测试。
        let old_path = dir.path().join("sinocode-2026-12-24.log");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&old_path)
            .unwrap();
        let mut writer = LogWriter::with_date(
            file,
            old_path.clone(),
            10 * 1024 * 1024,
            5,
            "2026-12-24".to_string(),
        );
        // 旧文件先落一行（直接写内层句柄，模拟跨天前的既有内容）
        writer
            .file
            .lock()
            .unwrap()
            .write_all(b"day one line\n")
            .unwrap();

        writer.maybe_roll_date("2026-12-25");
        // 滚动后写入走新句柄（同样直接写内层，避开真实日期）
        writer
            .file
            .lock()
            .unwrap()
            .write_all(b"day two line\n")
            .unwrap();
        writer.flush().unwrap();

        let new_path = dir.path().join("sinocode-2026-12-25.log");
        assert_eq!(
            std::fs::read_to_string(&old_path).unwrap(),
            "day one line\n",
            "旧日期文件不应再收到跨天后的写入"
        );
        assert_eq!(
            std::fs::read_to_string(&new_path).unwrap(),
            "day two line\n",
            "跨天后的写入必须落到当日新文件"
        );
        assert_eq!(writer.path, new_path);
        assert_eq!(writer.current_date, "2026-12-25");
    }

    #[test]
    fn log_writer_same_date_keeps_file() {
        let dir = tempfile::tempdir().unwrap();
        // 用真实今天：write 边界取真实日期，同日语义必须与真实时钟一致
        let today = today_date_string();
        let path = dir.path().join(format!("sinocode-{today}.log"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        let mut writer =
            LogWriter::with_date(file, path.clone(), 10 * 1024 * 1024, 5, today.clone());
        writer.maybe_roll_date(&today);
        writer.write_all(b"same day\n").unwrap();
        writer.flush().unwrap();
        assert_eq!(writer.path, path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "same day\n");
    }

    #[test]
    fn log_writer_non_dated_path_never_rolls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("custom.log");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        let mut writer = LogWriter::with_date(
            file,
            path.clone(),
            10 * 1024 * 1024,
            5,
            "2026-12-24".to_string(),
        );
        writer.maybe_roll_date("2026-12-25");
        writer.write_all(b"custom\n").unwrap();
        writer.flush().unwrap();
        assert_eq!(writer.path, path, "非日期命名路径不得被滚动改名");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "custom\n");
        assert!(
            !dir.path().join("sinocode-2026-12-25.log").exists(),
            "不得凭空创建日期命名文件"
        );
    }

    #[test]
    fn log_writer_write_boundary_triggers_daily_roll() {
        // 生产语义验证：write 自身取当日日期，构造时日期若是「昨天」，
        // 第一次 write 就应换到当日文件（不需要外部显式调用）。
        let dir = tempfile::tempdir().unwrap();
        let yesterday = (chrono::Local::now() - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        let old_path = dir.path().join(format!("sinocode-{yesterday}.log"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&old_path)
            .unwrap();
        let mut writer =
            LogWriter::with_date(file, old_path.clone(), 10 * 1024 * 1024, 5, yesterday);
        writer.write_all(b"after midnight\n").unwrap();
        writer.flush().unwrap();
        let today = today_date_string();
        let new_path = dir.path().join(format!("sinocode-{today}.log"));
        assert_eq!(
            std::fs::read_to_string(&new_path).unwrap(),
            "after midnight\n",
            "write 边界必须完成跨天换文件"
        );
        assert!(
            std::fs::read_to_string(&old_path).unwrap().is_empty(),
            "旧文件不应收到跨天写入"
        );
    }
}
