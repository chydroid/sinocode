// =============================================================================
// SinoCode Tools - 命令输出累加器：有界内存 + 全量落盘（v1.0.505）
// =============================================================================
//
// 【要解决的问题】此前 `run_command` 用 `append_capped` 把 stdout/stderr 各限到
// 10MB/5MB，**全部驻留内存**，而模型最终只能看到 `truncate_output_smart` 之后的
// 50KB/10KB —— 也就是花了 15MB 内存，只为了留下 60KB 有效信息；并发子代理各跑
// 一条长命令时峰值叠加，且超限之后的输出**永久丢失**，模型无从取回。
//
// 【本模块的形态】对标 Pi 的 `OutputAccumulator`（`output-accumulator.ts`）：
// - 内存只保留**头部 + 滚动尾部**（默认 128KB + 384KB），中间部分滚出内存窗口；
// - 一旦总量越过阈值，就把**逐字节全量**写入 `.sinocode/cmd-output/*.log`；
// - 渲染给模型的结果在缺口处标注省略量与日志路径，模型用 `read_file`
//   传 offset/limit 即可分页取回完整输出。
//
// 【为什么落在工作区内】与 v1.0.439 的后台命令日志同一策略：
// `.sinocode/` 已被 .gitignore 忽略，不污染用户仓库；且在项目根之内，
// `read_file` 无需越权即可读取（放到系统临时目录会被严格权限模式挡住）。
//
// 【为什么头部单独留预算】构建/测试日志的**第一处失败**往往在最前面，
// 纯尾部滚动会让模型看不到根因；Pi 的 `readFullOutput` 同样是头 + 尾。
//
// 【比 Pi 多的一层：关键行兜留】本仓库的截断早有「错误行优先」（见
// `truncate_with_error_priority`），但那只作用于最终渲染，救不回**已滚出内存**
// 的中间行。故滚动时顺手把命中关键词的行留在 `key` 区（有界 64KB），
// 保证「1MB 输出里第 400KB 那行 error」不会因为窗口滚动而从模型视野里消失。
// =============================================================================

use super::args_truncate::line_is_error_bearing;
use crate::types::ToolContext;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// 同一进程内的落盘序号，保证并发命令的日志文件名互不相同
static SPILL_SEQ: AtomicU64 = AtomicU64::new(0);

/// 落盘目录最多保留的文件数（超出按修改时间淘汰最旧的）
const MAX_KEPT_SPILL_FILES: usize = 24;
/// 落盘文件最长保留时间（小时）
const MAX_SPILL_AGE_HOURS: u64 = 24;
/// 滚出内存窗口的行里，命中关键词的行最多再留这么多字节。
/// 有界，且只在尾部滚动时增量填充（不会重复保留已在头/尾里的行）。
const KEY_LINE_BUDGET: usize = 64 * 1024;

/// 有界内存 + 可取回全量的命令输出累加器
pub(super) struct OutputSpool {
    /// 头部预算用完后冻结，此后不再追加
    head: String,
    /// 滚动尾部，超出预算时从队首丢弃
    tail: String,
    head_done: bool,
    total_bytes: u64,
    total_lines: u64,
    /// 已滚出内存窗口的字节/行数（缺口标注用）
    dropped_bytes: u64,
    dropped_lines: u64,
    /// 滚出窗口且命中关键词的行（有界），保证中间的错误行不丢
    key: String,
    key_lines: u64,
    file: Option<File>,
    path: Option<PathBuf>,
    head_cap: usize,
    tail_cap: usize,
    /// 越过该总量即开始落盘。必须 `>= head_cap + tail_cap`，
    /// 否则首次滚动时已有内容既不在内存也不在文件里。
    spill_threshold: usize,
    spill_dir: Option<PathBuf>,
    /// 落盘已不可用（未提供目录 / 建目录或开文件失败）。一旦置位就不再重试：
    /// 这条判定在每个输出行都会跑，重试会变成每行一次 `create_dir_all` + 全目录
    /// readdir，把「退化为纯内存模式」变成 O(行数 × 目录项) 的长命令卡顿。
    spill_disabled: bool,
}

impl OutputSpool {
    pub(super) fn new(
        head_cap: usize,
        tail_cap: usize,
        spill_threshold: usize,
        spill_dir: Option<PathBuf>,
    ) -> Self {
        debug_assert!(
            spill_threshold >= head_cap + tail_cap,
            "落盘阈值必须不小于内存预算之和，否则滚出的内容无处可去"
        );
        Self {
            head: String::new(),
            tail: String::new(),
            head_done: false,
            total_bytes: 0,
            total_lines: 0,
            dropped_bytes: 0,
            dropped_lines: 0,
            key: String::new(),
            key_lines: 0,
            file: None,
            path: None,
            head_cap,
            tail_cap,
            spill_threshold,
            spill_dir,
            spill_disabled: false,
        }
    }

    /// 累积一行（调用方已做多编码解码，这里只负责边界与落盘）
    pub(super) fn push_line(&mut self, text: &str) {
        let line_bytes = text.len() + 1;
        self.total_lines += 1;
        self.total_bytes += line_bytes as u64;

        // 先决定是否需要开落盘文件：此刻内存里还留着**全部**历史（阈值保证未滚动过），
        // 因此把 head+tail 整体补写一次，之后的每一行都直接追写。
        if !self.spill_disabled
            && self.file.is_none()
            && self.total_bytes as usize > self.spill_threshold
        {
            self.open_spill_file();
        }
        if let Some(f) = self.file.as_mut() {
            let _ = f.write_all(text.as_bytes());
            let _ = f.write_all(b"\n");
        }

        if !self.head_done {
            if self.head.len() + line_bytes <= self.head_cap {
                self.head.push_str(text);
                self.head.push('\n');
                return;
            }
            self.head_done = true;
        }
        self.tail.push_str(text);
        self.tail.push('\n');
        if self.tail.len() > self.tail_cap {
            self.roll_tail();
        }
    }

    /// 尾部超预算 → 从队首丢弃到 90% 预算，且对齐到行首与字符边界。
    /// 留 10% 余量是为摊薄 `drain` 的搬移成本（与 `append_bg_line` 同一手法）。
    fn roll_tail(&mut self) {
        // 落盘必须先于丢弃：spill 阈值基于 total_bytes，但 head 区遇到超长行会
        // 提前结束（head.len() < head_cap），此时 total_bytes 尚未越阀，tail 就
        // 先滚动，滚掉的行既不在内存也不在文件里。
        if self.file.is_none() && !self.spill_disabled {
            self.open_spill_file();
        }
        let target = self.tail_cap * 9 / 10;
        let mut at = self.tail.len().saturating_sub(target);
        while at < self.tail.len() && !self.tail.is_char_boundary(at) {
            at += 1;
        }
        // 对齐到行首：半行会诱导模型产出语法错误的引用
        if at < self.tail.len() {
            match self.tail[at..].find('\n') {
                Some(p) => at += p + 1,
                None => at = self.tail.len(),
            }
        }
        if at == 0 {
            return;
        }
        self.dropped_lines += self.tail[..at].bytes().filter(|b| *b == b'\n').count() as u64;
        self.dropped_bytes += at as u64;
        // 滚出去的内容里，命中关键词的行留在 `key` 区（有界）。
        // 只在「即将离开内存」时收集，因此不会与仍在 head/tail 里的行重复。
        if self.key.len() < KEY_LINE_BUDGET {
            for line in self.tail[..at].lines() {
                if !line_is_error_bearing(line) {
                    continue;
                }
                let cost = line.len() + 1;
                if self.key.len() + cost > KEY_LINE_BUDGET {
                    self.key
                        .push_str("...[关键行预算已满，其余错误行请从落盘文件读取]...\n");
                    break;
                }
                self.key.push_str(line);
                self.key.push('\n');
                self.key_lines += 1;
            }
        }
        self.tail.drain(..at);
    }

    /// 创建（或复用）落盘文件，并把当前内存里的全部历史补写进去。
    /// 建目录/开文件失败即退化为纯内存模式：宁可丢全量，不可让命令失败。
    fn open_spill_file(&mut self) {
        let Some(dir) = self.spill_dir.clone() else {
            self.spill_disabled = true;
            return;
        };
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::debug!("命令输出落盘目录创建失败 {dir:?}: {e}");
            self.spill_disabled = true;
            return;
        }
        prune_output_dir(&dir);
        let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("cmd-{}-{}.log", std::process::id(), seq));
        match OpenOptions::new()
            .create(true)
            .write(true)
            // 每次落盘都从空文件写起：文件名虽含 pid+seq，但 pid 会被系统复用，
            // 若不 truncate 就可能把上一次同 pid 同 seq 的残留接在后面。
            .truncate(true)
            .open(&path)
        {
            Ok(mut f) => {
                let _ = f.write_all(self.head.as_bytes());
                let _ = f.write_all(self.tail.as_bytes());
                self.file = Some(f);
                self.path = Some(path);
            }
            Err(e) => {
                tracing::debug!("命令输出落盘文件创建失败 {path:?}: {e}");
                self.spill_disabled = true;
            }
        }
    }

    /// 收尾：把缓冲写入磁盘并释放文件句柄（路径仍保留供渲染引用）
    pub(super) fn finish(&mut self) {
        if let Some(f) = self.file.as_mut() {
            let _ = f.flush();
        }
        self.file = None;
    }

    /// 渲染给模型看到的文本：头 + （缺口标注 + 滚出区命中的关键行）+ 尾
    pub(super) fn render(&self) -> String {
        let mut out = String::with_capacity(self.head.len() + self.tail.len() + 128);
        out.push_str(&self.head);
        if self.dropped_bytes > 0 {
            out.push_str(&match &self.path {
                Some(p) => format!(
                    "...[中间省略 {} 字节 / {} 行，完整输出已落盘: {}]\n",
                    self.dropped_bytes,
                    self.dropped_lines,
                    p.display()
                ),
                None => format!(
                    "...[中间省略 {} 字节 / {} 行，落盘不可用，无法取回]\n",
                    self.dropped_bytes, self.dropped_lines
                ),
            });
            if self.key_lines > 0 {
                out.push_str(&format!(
                    "[省略区里命中关键词的 {} 行（保留原文，便于不看文件也能定位根因）]\n",
                    self.key_lines
                ));
                out.push_str(&self.key);
            }
        }
        out.push_str(&self.tail);
        out
    }

    /// 落盘说明行（总量超过阈值但内存窗口还完整时，缺口标注不会出现，
    /// 靠这一行把路径交给模型）。未落盘时返回 None。
    pub(super) fn spill_note(&self) -> Option<String> {
        let path = self.path.as_ref()?;
        Some(format!(
            "[本次输出共 {} 字节 / {} 行，已全量写入 {}；需要缺口之外的内容时用 read_file 传该路径与 offset/limit 分页读取]",
            self.total_bytes,
            self.total_lines,
            path.display()
        ))
    }

    /// 落盘文件路径（未落盘时为 None）；供结构化结果透出 full_output_path
    pub(super) fn spill_path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    /// 渲染 + 落盘说明，供工具结果直接使用
    pub(super) fn render_with_note(&self) -> String {
        let mut out = self.render();
        if let Some(note) = self.spill_note() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&note);
            out.push('\n');
        }
        out
    }
}

/// 把一段完整输出直接写成一个落盘文件，返回路径（失败即 None，不影响命令结果）。
///
/// 非流式路径（无输出回调，如子代理）此前截断后全量直接丢失；有了这个入口，
/// 它也能给出 `full_output_path`，让模型用 `read_file` 分页取回。
pub(super) fn spill_text(spill_dir: &std::path::Path, content: &str) -> Option<PathBuf> {
    if content.is_empty() {
        return None;
    }
    spill_text_named(spill_dir, "cmd", "log", content)
}

/// 与 [spill_text] 相同，但可指定文件名前缀与扩展名（列表型结果用）。
pub(super) fn spill_text_named(
    spill_dir: &std::path::Path,
    prefix: &str,
    ext: &str,
    content: &str,
) -> Option<PathBuf> {
    if content.is_empty() {
        return None;
    }
    std::fs::create_dir_all(spill_dir).ok()?;
    prune_output_dir(spill_dir);
    let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = spill_dir.join(format!("{}-{}-{}.{}", prefix, std::process::id(), seq, ext));
    std::fs::write(&path, content).ok()?;
    Some(path)
}

/// 列表型工具结果（搜索结果等）单文件最多落盘的行数。
///
/// 再大的命中集对模型没有实际意义，且一次性 join 会放大内存；截断处如实标注。
const SPILL_LIST_MAX_LINES: usize = 100_000;

/// 把超限的列表结果落盘，返回文件路径（失败即 None，不影响工具结果成功）。
pub(super) fn spill_list(
    spill_dir: &std::path::Path,
    prefix: &str,
    lines: &[String],
) -> Option<PathBuf> {
    if lines.is_empty() {
        return None;
    }
    let mut body = lines
        .iter()
        .take(SPILL_LIST_MAX_LINES)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > SPILL_LIST_MAX_LINES {
        body.push_str(&format!(
            "\n... 仅保存前 {} 条（共 {} 条）",
            SPILL_LIST_MAX_LINES,
            lines.len()
        ));
    }
    spill_text_named(spill_dir, prefix, "txt", &body)
}

/// 命令输出落盘目录（工作区内，与 v1.0.439 的后台日志同一策略）。
pub(super) fn spill_dir_for(context: &ToolContext) -> PathBuf {
    PathBuf::from(&context.working_dir)
        .join(".sinocode")
        .join("cmd-output")
}

/// 搜索结果等列表型结果落盘目录：与命令输出分开，避免搜索把命令日志挤掉。
pub(super) fn search_spill_dir_for(context: &ToolContext) -> PathBuf {
    PathBuf::from(&context.working_dir)
        .join(".sinocode")
        .join("search-output")
}

/// 有界清理落盘目录：先删超过 `MAX_SPILL_AGE_HOURS` 的，再按修改时间淘汰
/// 超出 `MAX_KEPT_SPILL_FILES` 的。best-effort，任何错误都忽略（清理失败
/// 不该让命令失败），单次 readdir 的开销相对一条命令可忽略。
fn prune_output_dir(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff =
        std::time::SystemTime::now() - std::time::Duration::from_secs(MAX_SPILL_AGE_HOURS * 3600);
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if mtime < cutoff {
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        files.push((mtime, entry.path()));
    }
    if files.len() <= MAX_KEPT_SPILL_FILES {
        return;
    }
    // Reverse → 新→旧排序，便于按下标切掉最旧的一批
    files.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    for (_, path) in files[MAX_KEPT_SPILL_FILES..].iter() {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "cn_spool_{}_{}_{}",
            tag,
            std::process::id(),
            SPILL_SEQ.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn small_output_stays_in_memory_without_spill() {
        let d = dir("small");
        let mut s = OutputSpool::new(128, 128, 256, Some(d.clone()));
        s.push_line("hello");
        s.push_line("world");
        s.finish();
        assert_eq!(s.render(), "hello\nworld\n");
        assert!(s.spill_note().is_none(), "未越阈值不应落盘");
        assert!(!d.exists());
    }

    #[test]
    fn crossing_threshold_spills_full_output_and_keeps_head_and_tail() {
        // 头 40B / 尾 40B / 阈值 80B：写 20 行 × 10B = 200B
        let d = dir("spill");
        let mut s = OutputSpool::new(40, 40, 80, Some(d.clone()));
        for i in 0..20 {
            s.push_line(&format!("L{i:02}------"));
        }
        s.finish();

        let rendered = s.render();
        assert!(rendered.contains("L00------"), "头部必须保留：{rendered}");
        assert!(rendered.contains("L19------"), "尾部必须保留：{rendered}");
        assert!(
            !rendered.contains("L09------"),
            "中间行应滚出内存：{rendered}"
        );
        assert!(rendered.contains("完整输出已落盘"), "缺口处应给出路径");

        // 全量落盘：文件里能找回被滚掉的中间行
        let path = s.path.clone().expect("应已落盘");
        let full = std::fs::read_to_string(&path).unwrap();
        assert!(full.contains("L09------"), "落盘文件必须含完整输出");
        assert_eq!(full.len(), s.total_bytes as usize);
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            full.len() as u64,
            "落盘字节数应与累计写入量一致"
        );

        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn gap_marker_never_splits_a_line() {
        let d = dir("boundary");
        let mut s = OutputSpool::new(20, 20, 40, Some(d.clone()));
        for i in 0..50 {
            s.push_line(&format!("{:0>6}-abcdef", i));
        }
        s.finish();
        let rendered = s.render();
        let mut kept = 0;
        for line in rendered.lines() {
            if line.starts_with("...[") {
                continue;
            }
            assert_eq!(line.len(), 13, "出现半行 {line:?}");
            kept += 1;
        }
        assert!(kept > 0, "渲染结果不应只剩缺口标注");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn rolled_out_error_line_is_still_surfaced() {
        // 回归本模块相对 Pi 多出的一层：错误行滚出内存窗口后不能从模型视野消失
        let d = dir("keyline");
        let mut s = OutputSpool::new(40, 40, 80, Some(d.clone()));
        for i in 0..30 {
            let line = if i == 12 {
                "ERROR boom".to_string()
            } else {
                format!("ok{:0>4}-----", i)
            };
            s.push_line(&line);
        }
        s.finish();
        let rendered = s.render();
        assert!(
            rendered.contains("ERROR boom"),
            "滚出窗口的错误行必须由关键行兜留带回：{rendered}"
        );
        assert!(rendered.contains("命中关键词"));
        // 落盘文件里同样能找到它
        let full = std::fs::read_to_string(s.path.clone().unwrap()).unwrap();
        assert!(full.contains("ERROR boom"));
        // 预算有界
        assert!(s.key.len() <= KEY_LINE_BUDGET + 128);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn no_spill_dir_degrades_to_memory_only() {
        // 落盘不可用（目录建不出来 / 未提供）时仍要给出「无法取回」的诚实标注
        let mut s = OutputSpool::new(10, 10, 20, None);
        for _ in 0..10 {
            s.push_line("0123456789");
        }
        s.finish();
        assert!(s.render().contains("落盘不可用"), "{}", s.render());
        assert!(s.spill_note().is_none());
    }

    #[test]
    fn spill_failure_is_not_retried_per_line() {
        // 落盘目录建不出来时必须一次失败后退化为纯内存：若每行都重试，
        // 长命令会在每行触发一次 create_dir_all + prune_output_dir 的 readdir。
        let d = dir("failspill");
        std::fs::create_dir_all(&d).unwrap();
        // 用普通文件占住目录名，令 create_dir_all 必然失败
        let blocker = d.join("blocker");
        std::fs::write(&blocker, "x").unwrap();

        let mut s = OutputSpool::new(4, 4, 8, Some(blocker.join("sub")));
        s.push_line("0123456789");
        assert!(s.spill_disabled, "首次落盘失败后必须停止重试");
        assert!(s.spill_note().is_none());
        for _ in 0..200 {
            s.push_line("0123456789");
        }
        assert!(s.spill_disabled);
        let rendered = s.render();
        assert!(rendered.contains("落盘不可用"), "{rendered}");

        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn head_budget_freezes_after_use() {
        // 头部预算一旦用满即冻结：后续行只进尾部，头部不再变化
        let mut s = OutputSpool::new(12, 100, 200, None);
        s.push_line("aaaa");
        s.push_line("bbbb");
        s.push_line("cccc");
        assert_eq!(s.head, "aaaa\nbbbb\n");
        assert!(s.head_done);
        assert!(s.tail.contains("cccc"));
    }

    #[test]
    fn prune_keeps_newest_and_drops_old() {
        let d = dir("prune");
        std::fs::create_dir_all(&d).unwrap();
        // 造 30 个文件，全部「刚刚创建」→ 只应留下 MAX_KEPT_SPILL_FILES 个
        for i in 0..30 {
            std::fs::write(d.join(format!("f{i}.log")), "x").unwrap();
        }
        prune_output_dir(&d);
        let left = std::fs::read_dir(&d).unwrap().count();
        assert_eq!(left, MAX_KEPT_SPILL_FILES, "落盘目录必须有界");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn spill_list_writes_prefixed_file_with_all_lines() {
        let d = dir("list");
        let lines: Vec<String> = (0..3).map(|i| format!("line {i}")).collect();
        let p = spill_list(&d, "search", &lines).expect("应落盘");
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("search-"), "前缀应体现在文件名上: {name}");
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "line 0\nline 1\nline 2"
        );
        assert!(spill_list(&d, "search", &[]).is_none(), "空列表不落盘");
        std::fs::remove_dir_all(&d).ok();
    }
}
