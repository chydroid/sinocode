// =============================================================================
// SinoCode Core - 结构化代码编辑 (Structured Code Editing)
// =============================================================================
// SEARCH/REPLACE 块和 编辑策略：
// - SEARCH/REPLACE 块：精确替换，支持模糊匹配
// - 多种编辑策略：exact（精确）、fuzzy（模糊）、context（上下文）
// - 编辑验证：dry-run 模式，回滚能力
// - 批量编辑：多个编辑操作的原子性应用
// - 编辑冲突检测：防止多个编辑互相干扰
//
// 解决的问题：
//   1. 大段代码替换时容易出错（精确匹配失败）
//   2. 多个编辑操作可能互相冲突
//   3. 编辑失败时没有回滚机制
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

// =============================================================================
// 编辑操作类型
// =============================================================================

/// 编辑策略
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EditStrategy {
    /// 精确匹配：SEARCH 块必须完全匹配
    Exact,
    /// 模糊匹配：允许空白符差异
    Fuzzy,
    /// 上下文匹配：使用前后文定位
    Context,
    /// 智能匹配：自动选择最佳策略
    #[default]
    Smart,
}

/// SEARCH/REPLACE 编辑块
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchReplaceBlock {
    /// 搜索的内容
    pub search: String,
    /// 替换的内容
    pub replace: String,
    /// 文件路径
    pub file_path: PathBuf,
    /// 编辑策略
    #[serde(default)]
    pub strategy: EditStrategy,
    /// 块描述（可选）
    #[serde(default)]
    pub description: Option<String>,
    /// 期望匹配次数（None 表示不限制）
    #[serde(default)]
    pub expected_matches: Option<usize>,
}

/// 编辑操作
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum EditOperation {
    /// SEARCH/REPLACE 块
    SearchReplace(SearchReplaceBlock),
    /// 插入（在指定行后）
    InsertAfter {
        file_path: PathBuf,
        /// 搜索的锚点文本
        anchor: String,
        /// 插入的内容
        content: String,
        /// 编辑策略
        #[serde(default)]
        strategy: EditStrategy,
    },
    /// 插入（在指定行前）
    InsertBefore {
        file_path: PathBuf,
        /// 搜索的锚点文本
        anchor: String,
        /// 插入的内容
        content: String,
        /// 编辑策略
        #[serde(default)]
        strategy: EditStrategy,
    },
    /// 删除匹配的文本
    Delete {
        file_path: PathBuf,
        /// 要删除的文本
        search: String,
        /// 编辑策略
        #[serde(default)]
        strategy: EditStrategy,
    },
    /// 替换整个文件
    ReplaceFile {
        file_path: PathBuf,
        /// 新内容
        content: String,
    },
}

/// 批量编辑（原子性应用多个编辑操作）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchEdit {
    /// 编辑操作列表
    pub operations: Vec<EditOperation>,
    /// 描述
    #[serde(default)]
    pub description: String,
    /// 是否原子性（全部成功或全部回滚）
    #[serde(default = "default_true")]
    pub atomic: bool,
}

fn default_true() -> bool {
    true
}

// =============================================================================
// 编辑结果
// =============================================================================

/// 单个编辑操作的结果
#[derive(Debug, Clone)]
pub struct EditResult {
    /// 是否成功
    pub success: bool,
    /// 操作类型
    pub operation: String,
    /// 文件路径
    pub file_path: PathBuf,
    /// 匹配次数
    pub matches: usize,
    /// 替换次数
    pub replacements: usize,
    /// 错误信息
    pub error: Option<String>,
    /// 修改前的内容（用于回滚）
    pub original_content: Option<String>,
    /// 修改后的内容
    pub new_content: Option<String>,
    /// 差异描述
    pub diff_summary: Option<String>,
}

impl EditResult {
    /// 成功结果
    pub fn success(
        operation: &str,
        file_path: &Path,
        matches: usize,
        replacements: usize,
        original: Option<String>,
        new: Option<String>,
    ) -> Self {
        Self {
            success: true,
            operation: operation.to_string(),
            file_path: file_path.to_path_buf(),
            matches,
            replacements,
            error: None,
            original_content: original,
            new_content: new,
            diff_summary: None,
        }
    }

    /// 失败结果
    pub fn failure(operation: &str, file_path: &Path, error: String) -> Self {
        Self {
            success: false,
            operation: operation.to_string(),
            file_path: file_path.to_path_buf(),
            matches: 0,
            replacements: 0,
            error: Some(error),
            original_content: None,
            new_content: None,
            diff_summary: None,
        }
    }
}

/// 批量编辑结果
#[derive(Debug, Clone)]
pub struct BatchEditResult {
    /// 是否全部成功
    pub success: bool,
    /// 总操作数
    pub total_operations: usize,
    /// 成功操作数
    pub success_count: usize,
    /// 失败操作数
    pub failure_count: usize,
    /// 每个操作的结果
    pub results: Vec<EditResult>,
    /// 回滚信息
    pub rollback_info: Option<String>,
}

// =============================================================================
// 编辑引擎
// =============================================================================

/// 结构化编辑引擎
pub struct StructuredEditor {
    /// 默认编辑策略
    pub default_strategy: EditStrategy,
    /// 是否启用 dry-run 模式
    pub dry_run: bool,
}

impl StructuredEditor {
    /// 创建编辑器
    pub fn new() -> Self {
        Self {
            default_strategy: EditStrategy::Smart,
            dry_run: false,
        }
    }

    /// 设置默认策略
    pub fn with_strategy(mut self, strategy: EditStrategy) -> Self {
        self.default_strategy = strategy;
        self
    }

    /// 设置 dry-run 模式
    pub fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    /// 执行单个 SEARCH/REPLACE 编辑
    pub fn apply_search_replace(&self, block: &SearchReplaceBlock) -> EditResult {
        // 读取文件
        let content = match std::fs::read_to_string(&block.file_path) {
            Ok(c) => c,
            Err(e) => {
                return EditResult::failure(
                    "search_replace",
                    &block.file_path,
                    format!("读取文件失败: {}", e),
                );
            }
        };

        let strategy = if block.strategy == EditStrategy::Smart {
            self.default_strategy
        } else {
            block.strategy
        };

        // 尝试匹配
        let matches = self.find_matches(&content, &block.search, strategy);
        let match_count = matches.len();

        // 检查匹配次数
        if let Some(expected) = block.expected_matches {
            if match_count != expected {
                return EditResult::failure(
                    "search_replace",
                    &block.file_path,
                    format!("期望 {} 次匹配，但找到 {} 次", expected, match_count),
                );
            }
        }

        if match_count == 0 {
            return EditResult::failure(
                "search_replace",
                &block.file_path,
                "未找到匹配的文本".to_string(),
            );
        }

        // 应用替换
        let new_content = self.apply_replacements(&content, &matches, &block.replace);
        let replacements = match_count;

        if self.dry_run {
            return EditResult::success(
                "search_replace (dry-run)",
                &block.file_path,
                match_count,
                replacements,
                Some(content.clone()),
                Some(new_content),
            );
        }

        // 写入文件
        let content_len = content.len();
        let new_content_len = new_content.len();
        match std::fs::write(&block.file_path, &new_content) {
            Ok(()) => {
                let mut result = EditResult::success(
                    "search_replace",
                    &block.file_path,
                    match_count,
                    replacements,
                    Some(content),
                    Some(new_content),
                );
                result.diff_summary = Some(format!(
                    "{} 处替换，共 {} 个字符变更",
                    replacements,
                    (new_content_len as i64 - content_len as i64).abs()
                ));
                info!(
                    "SEARCH/REPLACE: {} - {} 处匹配, {} 处替换",
                    block.file_path.display(),
                    match_count,
                    replacements
                );
                result
            }
            Err(e) => EditResult::failure(
                "search_replace",
                &block.file_path,
                format!("写入文件失败: {}", e),
            ),
        }
    }

    /// 查找匹配（支持多种策略）
    fn find_matches(
        &self,
        content: &str,
        search: &str,
        strategy: EditStrategy,
    ) -> Vec<(usize, usize)> {
        match strategy {
            EditStrategy::Exact => self.find_matches_exact(content, search),
            EditStrategy::Fuzzy => self.find_matches_fuzzy(content, search),
            EditStrategy::Context => self.find_matches_context(content, search),
            EditStrategy::Smart => {
                // Smart: 先尝试精确匹配，失败则尝试模糊匹配
                let exact = self.find_matches_exact(content, search);
                if !exact.is_empty() {
                    exact
                } else {
                    self.find_matches_fuzzy(content, search)
                }
            }
        }
    }

    /// 精确匹配
    fn find_matches_exact(&self, content: &str, search: &str) -> Vec<(usize, usize)> {
        // 空 search 会导致 find 永远返回 Some(0) 且 start 不前进 → 死循环
        if search.is_empty() {
            return Vec::new();
        }
        let mut matches = Vec::new();
        let mut start = 0;
        while let Some(pos) = content[start..].find(search) {
            let abs_pos = start + pos;
            matches.push((abs_pos, abs_pos + search.len()));
            // Bug 修复：原 `start = abs_pos + 1` 在 search 以多字节字符（如中文/emoji）
            // 开头时会落到字符中间，导致下一次 `content[start..]` 切片 panic。
            // 改为推进到匹配末尾（非重叠匹配），既避免 panic，又与 apply_replacements
            // 要求的非重叠区间一致（重叠区间会令 apply_replacements 的 last_end > start 而 panic）。
            start = abs_pos + search.len();
        }
        matches
    }

    /// 模糊匹配（忽略前导空白符差异）
    fn find_matches_fuzzy(&self, content: &str, search: &str) -> Vec<(usize, usize)> {
        // 先尝试精确匹配
        let exact = self.find_matches_exact(content, search);
        if !exact.is_empty() {
            return exact;
        }

        // 规范化空白符后再匹配
        let normalized_search = normalize_whitespace(search);
        // 空 search（或全空白规范化后为空）会导致死循环
        if normalized_search.is_empty() {
            return Vec::new();
        }
        let normalized_content = normalize_whitespace(content);

        let mut matches = Vec::new();
        let mut start = 0;
        while let Some(pos) = normalized_content[start..].find(&normalized_search) {
            let abs_pos = start + pos;
            // 映射回原始位置
            let raw_start = map_normalized_to_raw(content, &normalized_content, abs_pos);
            let raw_end = map_normalized_to_raw(
                content,
                &normalized_content,
                abs_pos + normalized_search.len(),
            );
            matches.push((raw_start, raw_end));
            // Bug 修复：原 `start = abs_pos + 1` 在规范化内容含多字节字符时会落到
            // 字符中间导致 `normalized_content[start..]` 切片 panic。改为推进到匹配末尾。
            start = abs_pos + normalized_search.len();
        }
        matches
    }

    /// 上下文匹配（使用前后文定位）
    fn find_matches_context(&self, content: &str, search: &str) -> Vec<(usize, usize)> {
        // 将搜索文本按行分割，使用第一行和最后一行作为上下文锚点
        let lines: Vec<&str> = search.lines().collect();
        if lines.is_empty() {
            return Vec::new();
        }

        if lines.len() == 1 {
            return self.find_matches_fuzzy(content, search);
        }

        let first_line = lines[0].trim();
        let _last_line = lines[lines.len() - 1].trim();

        // 找到所有包含首行的位置
        let content_lines: Vec<&str> = content.lines().collect();
        // 每行在原始内容里的起始字节偏移。`lines()` 会把 `\r\n` 整体剥掉，
        // 按 `line.len() + 1` 累加会在 CRLF 文件上每行少算 1 字节，第 n 行
        // 起点前移 n 字节，替换区间切进上一行正文（Windows 源码普遍是 CRLF）。
        // 这里按「行文本 + 其后实际换行符宽度」推进，LF/CRLF 都精确。
        let mut line_starts: Vec<usize> = Vec::with_capacity(content_lines.len());
        let mut cursor = 0usize;
        for line in &content_lines {
            line_starts.push(cursor);
            cursor += line.len();
            let after = &content[cursor..];
            if after.starts_with("\r\n") {
                cursor += 2;
            } else if after.starts_with('\n') {
                cursor += 1;
            }
        }
        let mut matches = Vec::new();

        for (i, line) in content_lines.iter().enumerate() {
            if line.trim().contains(first_line) {
                // 检查后续行是否也匹配
                if i + lines.len() <= content_lines.len() {
                    let mut all_match = true;
                    for (j, search_line) in lines.iter().enumerate() {
                        let content_line = content_lines[i + j];
                        if !content_line.trim().contains(search_line.trim()) {
                            all_match = false;
                            break;
                        }
                    }
                    if all_match {
                        // 区间 = 首行起点 .. 末行文本末尾（不含其后的换行符）
                        let last = i + lines.len() - 1;
                        let start = line_starts[i];
                        let end =
                            (line_starts[last] + content_lines[last].len()).min(content.len());
                        // 相邻起点可能命中同一段（search 首/末行相同或重复行），产生
                        // 重叠区间 → apply_replacements 的 `&content[last_end..*start]`
                        // 会反向切片 panic（exact/fuzzy 已同因修过）。跳过与上一区间重叠者。
                        if matches
                            .last()
                            .is_some_and(|(_, prev_end)| start < *prev_end)
                        {
                            continue;
                        }
                        matches.push((start, end));
                    }
                }
            }
        }

        matches
    }

    /// 应用替换
    fn apply_replacements(
        &self,
        content: &str,
        matches: &[(usize, usize)],
        replace: &str,
    ) -> String {
        let mut result = String::with_capacity(content.len() + replace.len());
        let mut last_end = 0;

        for (start, end) in matches {
            result.push_str(&content[last_end..*start]);
            result.push_str(replace);
            last_end = *end;
        }
        result.push_str(&content[last_end..]);
        result
    }

    /// 执行 InsertAfter 操作
    pub fn apply_insert_after(
        &self,
        file_path: &Path,
        anchor: &str,
        content_to_insert: &str,
        strategy: EditStrategy,
    ) -> EditResult {
        let content = match std::fs::read_to_string(file_path) {
            Ok(c) => c,
            Err(e) => {
                return EditResult::failure(
                    "insert_after",
                    file_path,
                    format!("读取文件失败: {}", e),
                );
            }
        };

        let matches = self.find_matches(&content, anchor, strategy);
        if matches.is_empty() {
            return EditResult::failure("insert_after", file_path, "未找到锚点文本".to_string());
        }

        // 在最后一个匹配后插入
        let (_, end) = matches[matches.len() - 1];
        // 找到该行的结束位置
        let insert_pos = content[end..]
            .find('\n')
            .map(|p| end + p + 1)
            .unwrap_or(content.len());

        let mut new_content = String::with_capacity(content.len() + content_to_insert.len() + 1);
        new_content.push_str(&content[..insert_pos]);
        new_content.push_str(content_to_insert);
        if !content_to_insert.ends_with('\n') {
            new_content.push('\n');
        }
        new_content.push_str(&content[insert_pos..]);

        if self.dry_run {
            return EditResult::success(
                "insert_after (dry-run)",
                file_path,
                1,
                1,
                Some(content),
                Some(new_content),
            );
        }

        match std::fs::write(file_path, &new_content) {
            Ok(()) => {
                info!("InsertAfter: {} - 在锚点后插入", file_path.display());
                EditResult::success(
                    "insert_after",
                    file_path,
                    1,
                    1,
                    Some(content),
                    Some(new_content),
                )
            }
            Err(e) => {
                EditResult::failure("insert_after", file_path, format!("写入文件失败: {}", e))
            }
        }
    }

    /// 执行 Delete 操作
    pub fn apply_delete(
        &self,
        file_path: &Path,
        search: &str,
        strategy: EditStrategy,
    ) -> EditResult {
        let block = SearchReplaceBlock {
            search: search.to_string(),
            replace: String::new(),
            file_path: file_path.to_path_buf(),
            strategy,
            description: None,
            expected_matches: None,
        };
        self.apply_search_replace(&block)
    }

    /// 执行 ReplaceFile 操作
    pub fn apply_replace_file(&self, file_path: &Path, content: &str) -> EditResult {
        let original = std::fs::read_to_string(file_path).ok();

        if self.dry_run {
            return EditResult::success(
                "replace_file (dry-run)",
                file_path,
                1,
                1,
                original,
                Some(content.to_string()),
            );
        }

        match std::fs::write(file_path, content) {
            Ok(()) => {
                info!("ReplaceFile: {} - 整体替换", file_path.display());
                EditResult::success(
                    "replace_file",
                    file_path,
                    1,
                    1,
                    original,
                    Some(content.to_string()),
                )
            }
            Err(e) => {
                EditResult::failure("replace_file", file_path, format!("写入文件失败: {}", e))
            }
        }
    }

    /// 执行单个编辑操作
    pub fn apply_operation(&self, op: &EditOperation) -> EditResult {
        match op {
            EditOperation::SearchReplace(block) => self.apply_search_replace(block),
            EditOperation::InsertAfter {
                file_path,
                anchor,
                content,
                strategy,
            } => self.apply_insert_after(file_path, anchor, content, *strategy),
            EditOperation::InsertBefore {
                file_path,
                anchor,
                content,
                strategy,
            } => {
                // InsertBefore 通过构造一个 SEARCH/REPLACE 块来实现
                let block = SearchReplaceBlock {
                    search: anchor.clone(),
                    replace: format!("{}\n{}", content, anchor),
                    file_path: file_path.clone(),
                    strategy: *strategy,
                    description: None,
                    expected_matches: Some(1),
                };
                self.apply_search_replace(&block)
            }
            EditOperation::Delete {
                file_path,
                search,
                strategy,
            } => self.apply_delete(file_path, search, *strategy),
            EditOperation::ReplaceFile { file_path, content } => {
                self.apply_replace_file(file_path, content)
            }
        }
    }

    /// 执行批量编辑（原子性）
    pub fn apply_batch(&self, batch: &BatchEdit) -> BatchEditResult {
        let total = batch.operations.len();
        let mut results = Vec::with_capacity(total);
        let mut backups = Vec::new();

        for op in &batch.operations {
            // 备份当前文件内容
            let file_path = match op {
                EditOperation::SearchReplace(block) => &block.file_path,
                EditOperation::InsertAfter { file_path, .. } => file_path,
                EditOperation::InsertBefore { file_path, .. } => file_path,
                EditOperation::Delete { file_path, .. } => file_path,
                EditOperation::ReplaceFile { file_path, .. } => file_path,
            };

            if let Ok(content) = std::fs::read_to_string(file_path) {
                backups.push((file_path.clone(), content));
            }

            let result = self.apply_operation(op);
            if !result.success && batch.atomic {
                // 回滚所有已应用的操作
                for (path, content) in backups.iter().rev() {
                    if let Err(e) = std::fs::write(path, content) {
                        warn!("回滚失败 {}: {}", path.display(), e);
                    }
                }
                return BatchEditResult {
                    success: false,
                    total_operations: total,
                    success_count: results.len(),
                    failure_count: 1,
                    results,
                    rollback_info: Some(format!(
                        "原子性编辑失败，已回滚所有 {} 个操作",
                        backups.len()
                    )),
                };
            }
            results.push(result);
        }

        let success_count = results.iter().filter(|r| r.success).count();
        let failure_count = results.len() - success_count;

        BatchEditResult {
            success: failure_count == 0,
            total_operations: total,
            success_count,
            failure_count,
            results,
            rollback_info: None,
        }
    }

    /// 回滚编辑（使用 EditResult 中的 original_content）
    pub fn rollback(&self, result: &EditResult) -> std::io::Result<()> {
        if let Some(ref original) = result.original_content {
            std::fs::write(&result.file_path, original)?;
            info!("回滚编辑: {}", result.file_path.display());
        }
        Ok(())
    }

    /// 生成编辑差异描述
    pub fn generate_diff(&self, original: &str, modified: &str) -> String {
        let orig_lines: Vec<&str> = original.lines().collect();
        let mod_lines: Vec<&str> = modified.lines().collect();

        let mut diff = String::new();
        let max_len = orig_lines.len().max(mod_lines.len());

        for i in 0..max_len {
            let orig = orig_lines.get(i);
            let mod_ = mod_lines.get(i);

            match (orig, mod_) {
                (Some(o), Some(m)) if o == m => {
                    // 相同行，不显示
                }
                (Some(o), Some(m)) => {
                    diff.push_str(&format!("  {}: - {}\n", i + 1, o));
                    diff.push_str(&format!("  {}: + {}\n", i + 1, m));
                }
                (Some(o), None) => {
                    diff.push_str(&format!("  {}: - {}\n", i + 1, o));
                }
                (None, Some(m)) => {
                    diff.push_str(&format!("  {}: + {}\n", i + 1, m));
                }
                (None, None) => {}
            }
        }

        diff
    }
}

impl Default for StructuredEditor {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 规范化空白符（将连续的空白符替换为单个空格）
fn normalize_whitespace(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut in_whitespace = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_whitespace {
                result.push(' ');
                in_whitespace = true;
            }
        } else {
            result.push(c);
            in_whitespace = false;
        }
    }
    result
}

/// 将规范化字符串中的字节位置映射回原始字符串的字节位置
///
/// Bug 修复：原实现用 `raw.chars().enumerate()` 的字符索引 `i` 当作字节索引
/// 传入 `raw[skip..]`，在含多字节字符（中文/emoji）时会因落在字符中间而 panic。
/// 且原实现返回的也是字符索引，被调用方当作字节偏移用于 `content[start..end]`，
/// 多字节场景下同样会 panic 或错位。重写为全程使用 `char_indices` 的字节偏移。
fn map_normalized_to_raw(raw: &str, normalized: &str, normalized_pos: usize) -> usize {
    let mut norm_byte = 0usize; // normalized 中的字节偏移
    let mut prev_was_ws = false; // 原始串中前一个字符是否为空白（用于跳过被折叠的连续空白）

    for (raw_byte, raw_c) in raw.char_indices() {
        // 被折叠的连续空白：normalized 中只占一个 ' '，已在遇到首个空白时消费，
        // 此处直接跳过，不做位置检查（否则会返回空白串中间的错误位置）。
        if raw_c.is_whitespace() && prev_was_ws {
            continue;
        }
        // 到达或越过目标位置 → 返回当前原始字节偏移
        if norm_byte >= normalized_pos {
            return raw_byte;
        }
        // 推进 normalized 偏移
        if raw_c.is_whitespace() {
            // 一段连续空白在 normalized 中压缩为单个空格（1 字节）
            norm_byte += 1;
            prev_was_ws = true;
        } else {
            norm_byte += raw_c.len_utf8();
            prev_was_ws = false;
        }
    }
    // 越过末尾或 normalized_pos 超出范围 → 返回原始串长度
    let _ = normalized; // 保留参数以兼容调用方签名，实际由规范化规则保证一致性
    raw.len()
}

/// 从 LLM 响应中解析 SEARCH/REPLACE 块
///
/// 格式：
/// ```language
/// // filepath
/// <<<<<<< SEARCH
/// 原始代码
/// =======
/// 替换代码
/// >>>>>>> REPLACE
/// ```
pub fn parse_search_replace_blocks(text: &str) -> Vec<SearchReplaceBlock> {
    let mut blocks = Vec::new();

    // 模式2: 文件路径注释行
    let file_pattern = regex::Regex::new(r"(?m)^\s*(?://|#|--)\s*(.+\.\w+)\s*$")
        .expect("文件路径注释正则表达式硬编码，不应失败");

    // 模式1: SEARCH/REPLACE 块格式
    let search_replace_pattern =
        regex::Regex::new(r"(?s)<<<<<<< SEARCH\s*\n(.*?)\n?=======\s*\n(.*?)\n?>>>>>>> REPLACE")
            .expect("SEARCH/REPLACE 正则表达式硬编码，不应失败");

    // Bug 修复：原实现先收集文本中「所有」路径注释行，最后用最后一个注释路径
    // current_file 套用到所有 SEARCH 块上。当 LLM 输出包含多个文件（每个文件各自
    // 带路径注释）时，所有块都会被错误地关联到最后一个文件。改为对每个 SEARCH 块
    // 取其「之前最近」的路径注释行，使块与文件正确一一对应。
    for cap in search_replace_pattern.captures_iter(text) {
        let search = cap[1].to_string();
        let replace = cap[2].to_string();

        // 找到该块起始位置之前最近的路径注释行
        let block_start = cap.get(0).map(|m| m.start()).unwrap_or(0);
        let prefix = &text[..block_start];
        let file = file_pattern.captures_iter(prefix).last().and_then(|c| {
            let path = c[1].trim();
            if path.contains('.') && !path.contains(' ') {
                Some(PathBuf::from(path))
            } else {
                None
            }
        });

        if let Some(file) = file {
            blocks.push(SearchReplaceBlock {
                search,
                replace,
                file_path: file,
                strategy: EditStrategy::Smart,
                description: None,
                expected_matches: None,
            });
        }
    }

    blocks
}

/// 从 LLM 响应中解析文件编辑指令
///
/// 支持多种格式：
/// 1. SEARCH/REPLACE 块
/// 2. diff 语言围栏代码块
/// 3. 文件路径标记 + 代码块
pub fn parse_edit_instructions(text: &str) -> Vec<EditOperation> {
    let mut operations = Vec::new();

    // 解析 SEARCH/REPLACE 块
    let blocks = parse_search_replace_blocks(text);
    for block in blocks {
        operations.push(EditOperation::SearchReplace(block));
    }

    // 解析 diff 格式
    let diff_pattern =
        regex::Regex::new(r"(?s)```diff\s*\n(?:---\s+(.+?)\n\+\+\+\s+(.+?)\n)?(.*?)```")
            .expect("diff 格式正则表达式硬编码，不应失败");

    for cap in diff_pattern.captures_iter(text) {
        let file_path = cap
            .get(2)
            .or_else(|| cap.get(1))
            .map(|m| PathBuf::from(m.as_str().trim()));
        let _diff_content = cap[3].to_string();

        if let Some(_path) = file_path {
            // diff 格式暂不解析为单个操作，留给现有的 patch 模块处理
            debug!("检测到 diff 格式编辑指令");
        }
    }

    operations
}

// =============================================================================
// 全局编辑器
// =============================================================================

static GLOBAL_EDITOR: std::sync::OnceLock<StructuredEditor> = std::sync::OnceLock::new();

/// 获取全局编辑器
pub fn global_editor() -> &'static StructuredEditor {
    GLOBAL_EDITOR.get_or_init(StructuredEditor::new)
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_find_matches_exact() {
        let editor = StructuredEditor::new();
        let content = "hello world\nhello world\n";
        let matches = editor.find_matches_exact(content, "hello world");
        assert_eq!(matches.len(), 2);
    }

    #[test]
    fn test_find_matches_fuzzy() {
        let editor = StructuredEditor::new();
        let content = "hello   world\nhello\t\tworld\n";
        let matches = editor.find_matches_fuzzy(content, "hello world");
        // 模糊匹配将空白规范化后匹配
        assert!(!matches.is_empty());
    }

    #[test]
    fn test_find_matches_context() {
        let editor = StructuredEditor::new();
        let content = "fn foo() {\n    let x = 1;\n    let y = 2;\n}\n";
        let search = "fn foo() {\n    let x = 1;\n    let y = 2;\n}";
        let matches = editor.find_matches_context(content, search);
        assert_eq!(matches.len(), 1);
    }

    /// Context 策略在 CRLF 文件上的字节偏移必须与真实换行宽度一致。
    ///
    /// `str::lines()` 会把 `\r\n` 整体剥掉，若按 `line.len() + 1` 累加偏移，
    /// 每行少算 1 字节，第 n 行的起点就前移 n 字节——替换会切进上一行的正文。
    #[test]
    fn context_strategy_offsets_are_correct_on_crlf() {
        let editor = StructuredEditor::new();
        let content = "alpha\r\nbeta\r\ngamma\r\ndelta\r\n";
        let search = "gamma\r\ndelta";
        let matches = editor.find_matches_context(content, search);
        assert_eq!(matches.len(), 1, "应命中一处");
        let (start, end) = matches[0];
        assert_eq!(
            &content[start..end],
            "gamma\r\ndelta",
            "区间必须精确覆盖锚点文本"
        );
        let replaced = editor.apply_replacements(content, &matches, "OMEGA");
        assert_eq!(replaced, "alpha\r\nbeta\r\nOMEGA\r\n");
    }

    /// 末行无换行符时，Context 策略的 end 不得越过内容长度。
    #[test]
    fn context_strategy_handles_missing_trailing_newline() {
        let editor = StructuredEditor::new();
        let content = "alpha\nbeta\ngamma";
        let search = "beta\ngamma";
        let matches = editor.find_matches_context(content, search);
        assert_eq!(matches.len(), 1);
        let (start, end) = matches[0];
        assert_eq!(&content[start..end], "beta\ngamma");
        let replaced = editor.apply_replacements(content, &matches, "OMEGA");
        assert_eq!(replaced, "alpha\nOMEGA");
    }

    /// 回归：search 首/末行相同（或内容有重复行）时，相邻起点会命中同一段，
    /// 产生重叠区间——`apply_replacements` 的 `&content[last_end..*start]`
    /// 反向切片 panic。重叠匹配必须被跳过。
    #[test]
    fn context_strategy_skips_overlapping_matches() {
        let editor = StructuredEditor::new();
        let content = "alpha\nalpha\nalpha\n";
        let search = "alpha\nalpha";
        let matches = editor.find_matches_context(content, search);
        assert_eq!(matches.len(), 1, "重叠区间必须被跳过，只保留首个");
        let replaced = editor.apply_replacements(content, &matches, "OMEGA");
        assert_eq!(replaced, "OMEGA\nalpha\n");
    }

    #[test]
    fn test_apply_replacements() {
        let editor = StructuredEditor::new();
        let content = "hello world\n";
        let matches = editor.find_matches_exact(content, "world");
        let result = editor.apply_replacements(content, &matches, "universe");
        assert_eq!(result, "hello universe\n");
    }

    #[test]
    fn test_apply_replacements_multiple() {
        let editor = StructuredEditor::new();
        let content = "hello world\nhello world\n";
        let matches = editor.find_matches_exact(content, "world");
        let result = editor.apply_replacements(content, &matches, "universe");
        assert_eq!(result, "hello universe\nhello universe\n");
    }

    #[test]
    fn test_search_replace_block() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.txt");
        std::fs::write(&file_path, "hello world\nthis is a test\n").unwrap();

        let editor = StructuredEditor::new();
        let block = SearchReplaceBlock {
            search: "world".to_string(),
            replace: "universe".to_string(),
            file_path: file_path.clone(),
            strategy: EditStrategy::Exact,
            description: None,
            expected_matches: None,
        };

        let result = editor.apply_search_replace(&block);
        assert!(result.success);
        assert_eq!(result.matches, 1);
        assert_eq!(result.replacements, 1);

        let content = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "hello universe\nthis is a test\n");
    }

    #[test]
    fn test_search_replace_no_match() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.txt");
        std::fs::write(&file_path, "hello world\n").unwrap();

        let editor = StructuredEditor::new();
        let block = SearchReplaceBlock {
            search: "nonexistent".to_string(),
            replace: "nothing".to_string(),
            file_path: file_path.clone(),
            strategy: EditStrategy::Exact,
            description: None,
            expected_matches: None,
        };

        let result = editor.apply_search_replace(&block);
        assert!(!result.success);
        assert!(result.error.unwrap().contains("未找到匹配"));
    }

    #[test]
    fn test_dry_run() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.txt");
        let original = "hello world\n";
        std::fs::write(&file_path, original).unwrap();

        let editor = StructuredEditor::new().with_dry_run(true);
        let block = SearchReplaceBlock {
            search: "world".to_string(),
            replace: "universe".to_string(),
            file_path: file_path.clone(),
            strategy: EditStrategy::Exact,
            description: None,
            expected_matches: None,
        };

        let result = editor.apply_search_replace(&block);
        assert!(result.success);
        // 文件内容不应被修改
        let content = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, original);
    }

    #[test]
    fn test_rollback() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.txt");
        let original = "hello world\n";
        std::fs::write(&file_path, original).unwrap();

        let editor = StructuredEditor::new();
        let block = SearchReplaceBlock {
            search: "world".to_string(),
            replace: "universe".to_string(),
            file_path: file_path.clone(),
            strategy: EditStrategy::Exact,
            description: None,
            expected_matches: None,
        };

        let result = editor.apply_search_replace(&block);
        assert!(result.success);

        // 回滚
        editor.rollback(&result).unwrap();
        let content = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, original);
    }

    #[test]
    fn test_batch_edit_atomic() {
        let dir = TempDir::new().unwrap();
        let file1 = dir.path().join("file1.txt");
        let file2 = dir.path().join("file2.txt");
        std::fs::write(&file1, "hello world\n").unwrap();
        std::fs::write(&file2, "foo bar\n").unwrap();

        let editor = StructuredEditor::new();
        let batch = BatchEdit {
            operations: vec![
                EditOperation::SearchReplace(SearchReplaceBlock {
                    search: "world".to_string(),
                    replace: "universe".to_string(),
                    file_path: file1.clone(),
                    strategy: EditStrategy::Exact,
                    description: None,
                    expected_matches: None,
                }),
                EditOperation::SearchReplace(SearchReplaceBlock {
                    search: "nonexistent".to_string(),
                    replace: "nothing".to_string(),
                    file_path: file2.clone(),
                    strategy: EditStrategy::Exact,
                    description: None,
                    expected_matches: None,
                }),
            ],
            description: "测试原子性".to_string(),
            atomic: true,
        };

        let result = editor.apply_batch(&batch);
        assert!(!result.success);
        // file1 应该被回滚
        let content1 = std::fs::read_to_string(&file1).unwrap();
        assert_eq!(content1, "hello world\n");
    }

    #[test]
    fn test_parse_search_replace_blocks() {
        let text = r#"// src/main.rs
<<<<<<< SEARCH
old code
=======
new code
>>>>>>> REPLACE"#;

        let blocks = parse_search_replace_blocks(text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].search.trim(), "old code");
        assert_eq!(blocks[0].replace.trim(), "new code");
        assert_eq!(blocks[0].file_path, PathBuf::from("src/main.rs"));
    }

    #[test]
    fn test_normalize_whitespace() {
        assert_eq!(normalize_whitespace("hello   world"), "hello world");
        assert_eq!(normalize_whitespace("hello\t\tworld"), "hello world");
        assert_eq!(normalize_whitespace("hello\nworld"), "hello world");
    }

    // ---- 多字节字符回归测试（修复前会 panic）----

    /// 回归测试：search 以多字节字符开头且存在 2+ 次匹配时，
    /// 原 `start = abs_pos + 1` 会落到字符中间导致 `content[start..]` panic。
    #[test]
    fn test_find_matches_exact_multibyte_no_panic() {
        let editor = StructuredEditor::new();
        let content = "重构A 重构B";
        let matches = editor.find_matches_exact(content, "重构");
        assert_eq!(matches.len(), 2, "应找到 2 次非重叠匹配");
        // "重构"=6B；首次在字节 0；"重构A "=3+3+1+1=8B，故第二次在字节 8
        assert_eq!(matches[0], (0, 6));
        assert_eq!(matches[1], (8, 14));
    }

    /// 回归测试：模糊匹配在多字节内容上不应 panic（原 start=abs_pos+1 同样有问题）。
    #[test]
    fn test_find_matches_fuzzy_multibyte_no_panic() {
        let editor = StructuredEditor::new();
        // 含连续空格的中文内容，强制走模糊匹配路径
        let content = "重构  A   重构  B";
        let matches = editor.find_matches_fuzzy(content, "重构");
        assert_eq!(matches.len(), 2, "模糊匹配应找到 2 次");
    }

    /// 回归测试：map_normalized_to_raw 在多字节+折叠空白场景下应返回正确的字节偏移。
    #[test]
    fn test_map_normalized_to_raw_multibyte() {
        // raw: 重(0-2) (3) (4) 构(5-7) → normalized: 重(0-2) (3) 构(4-6)
        let raw = "重  构";
        let normalized = normalize_whitespace(raw);
        // normalized 中 "构" 起始字节偏移为 4
        let pos = map_normalized_to_raw(raw, &normalized, 4);
        // raw 中 "构" 起始字节偏移为 5（重=3B + 2空格=2B）
        assert_eq!(pos, 5, "应映射到 raw 中 '构' 的字节偏移 5");
    }

    /// 回归测试：空 search 应安全返回空结果（原实现会死循环）。
    #[test]
    fn test_find_matches_exact_empty_search() {
        let editor = StructuredEditor::new();
        let matches = editor.find_matches_exact("hello", "");
        assert!(matches.is_empty());
    }
}
