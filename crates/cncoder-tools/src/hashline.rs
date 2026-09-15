// =============================================================================
// CnCoder Tools - Hashline 内容哈希编辑
// =============================================================================
// 对标 oh-my-pi 的 Hashline 功能：用内容哈希精准定位行，实现低 token 编辑。
//
// 核心思想：
// - 读取文件时，为每行计算短哈希（SHA-256 前 12 hex 字符 = 48 bit）
// - LLM 看到带哈希注释的内容：`#a1b2c3d4e5f6 | line content`
// - 编辑时只需指定哈希 + 新内容，无需回传完整旧行
// - 节省 token：编辑 1000 行文件中的 1 行，仅需 ~60 token 而非 ~10000 token
//
// 哈希稳定性：
// - 哈希基于行内容（去除行尾 \n 和 \r\n），不依赖行号
// - 行号会因编辑而漂移，但内容哈希始终稳定
// - 同一内容在不同行产生相同哈希（编辑时需附加上下文消歧）
//
// 消歧策略：
// - 单行哈希唯一时直接定位
// - 哈希冲突时，LLM 可提供相邻行的哈希作为上下文锚点（anchor_hash）
// =============================================================================

use crate::error::{ToolError, ToolResult};
use crate::types::{ToolContext, ToolExecutionResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
#[cfg(test)]
use std::sync::{Arc, RwLock};

/// 哈希长度（hex 字符数）。12 字符 = 48 bit，1000 行冲突概率 < 10^-6
const HASH_LEN: usize = 12;

/// 哈希行注释前缀
const HASHLINE_PREFIX: &str = "#";

/// 哈希行内容分隔符
const HASHLINE_SEPARATOR: &str = " | ";

// =============================================================================
// 哈希计算
// =============================================================================

/// 计算单行内容的短哈希
///
/// 哈希基于行内容（去除行尾换行符），返回 12 字符 hex 字符串。
/// 相同内容始终产生相同哈希，不同内容极低概率冲突。
pub fn hash_line(content: &str) -> String {
    let trimmed = content.strip_suffix('\n').unwrap_or(content);
    let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
    let mut hasher = Sha256::new();
    hasher.update(trimmed.as_bytes());
    let result = hasher.finalize();
    let hex = result.iter().map(|b| format!("{:02x}", b)).collect::<String>();
    hex[..HASH_LEN].to_string()
}

/// 为文件内容生成带哈希注释的格式
///
/// 每行格式：`#a1b2c3d4e5f6 | 原始行内容`
/// 空行也会获得哈希（基于空字符串）。
pub fn annotate_lines(content: &str) -> String {
    let mut result = String::with_capacity(content.len() + content.lines().count() * (HASH_LEN + 5));
    for line in content.split_inclusive('\n') {
        let hash = hash_line(line);
        result.push_str(HASHLINE_PREFIX);
        result.push_str(&hash);
        result.push_str(HASHLINE_SEPARATOR);
        result.push_str(line);
    }
    result
}

/// 从带哈希注释的行中提取原始内容
///
/// 输入 `#a1b2c3d4e5f6 | hello\n` → 输出 `hello\n`
/// 如果行不以哈希前缀开头，原样返回。
pub fn strip_hash_annotation(line: &str) -> &str {
    if line.starts_with(HASHLINE_PREFIX) && line.len() > HASH_LEN + HASHLINE_SEPARATOR.len() {
        let after_hash = &line[1..];
        if after_hash.len() >= HASH_LEN {
            let separator_start = HASH_LEN;
            // 检查字节位置是否为有效字符边界，避免在多字节 UTF-8 字符中间切片导致 panic
            if after_hash.is_char_boundary(separator_start)
                && after_hash[separator_start..].starts_with(HASHLINE_SEPARATOR)
            {
                return &after_hash[separator_start + HASHLINE_SEPARATOR.len()..];
            }
        }
    }
    line
}

// =============================================================================
// 哈希定位
// =============================================================================

/// 文件行及其哈希
#[derive(Debug, Clone)]
pub struct HashedLine {
    /// 1-based 行号
    pub line_number: usize,
    /// 行内容（不含换行符）
    pub content: String,
    /// 内容哈希
    pub hash: String,
}

/// 在文件内容中查找指定哈希的行
///
/// 返回所有匹配行的列表（通常应只有 1 个，多个表示哈希冲突）。
pub fn find_lines_by_hash(content: &str, hash: &str) -> Vec<HashedLine> {
    let mut matches = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let line_hash = hash_line(line);
        if line_hash == hash {
            matches.push(HashedLine {
                line_number: idx + 1,
                content: line.to_string(),
                hash: line_hash,
            });
        }
    }
    matches
}

/// 在文件内容中查找指定哈希的行，使用锚点消歧
///
/// `target_hash` - 要定位的行哈希
/// `anchor_hash` - 相邻行哈希（前一行或后一行），用于消歧
/// `anchor_position` - 锚点位置（before/after）
pub fn find_line_with_anchor(
    content: &str,
    target_hash: &str,
    anchor_hash: &str,
    anchor_position: AnchorPosition,
) -> Option<HashedLine> {
    let lines: Vec<&str> = content.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        if hash_line(line) == target_hash {
            let anchor_idx = match anchor_position {
                AnchorPosition::Before => idx.checked_sub(1),
                AnchorPosition::After => {
                    if idx + 1 < lines.len() {
                        Some(idx + 1)
                    } else {
                        None
                    }
                }
            };
            if let Some(a_idx) = anchor_idx {
                if hash_line(lines[a_idx]) == anchor_hash {
                    return Some(HashedLine {
                        line_number: idx + 1,
                        content: line.to_string(),
                        hash: target_hash.to_string(),
                    });
                }
            }
        }
    }
    None
}

/// 锚点位置
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum AnchorPosition {
    /// 锚点在目标行之前
    Before,
    /// 锚点在目标行之后
    After,
}

// =============================================================================
// 哈希编辑操作
// =============================================================================

/// 哈希编辑操作类型
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum HashEdit {
    /// 替换哈希标识的行
    #[serde(rename = "hash_replace")]
    Replace {
        /// 文件路径（相对于项目根目录）
        file_path: String,
        /// 目标行哈希
        hash: String,
        /// 替换后的新内容（可以是多行）
        new_content: String,
        /// 可选：相邻行哈希，用于消歧
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_hash: Option<String>,
        /// 锚点位置（仅在 anchor_hash 存在时有效）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_position: Option<AnchorPosition>,
    },
    /// 删除哈希标识的行
    #[serde(rename = "hash_delete")]
    Delete {
        file_path: String,
        hash: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_position: Option<AnchorPosition>,
    },
    /// 在哈希标识的行之后插入内容
    #[serde(rename = "hash_insert_after")]
    InsertAfter {
        file_path: String,
        hash: String,
        /// 要插入的内容（可以是多行）
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_position: Option<AnchorPosition>,
    },
    /// 在哈希标识的行之前插入内容
    #[serde(rename = "hash_insert_before")]
    InsertBefore {
        file_path: String,
        hash: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_position: Option<AnchorPosition>,
    },
    /// 替换哈希范围内的多行
    #[serde(rename = "hash_replace_range")]
    ReplaceRange {
        file_path: String,
        /// 起始行哈希
        start_hash: String,
        /// 结束行哈希
        end_hash: String,
        /// 替换后的新内容
        new_content: String,
    },
}

impl HashEdit {
    /// 获取操作的文件路径
    pub fn file_path(&self) -> &str {
        match self {
            HashEdit::Replace { file_path, .. }
            | HashEdit::Delete { file_path, .. }
            | HashEdit::InsertAfter { file_path, .. }
            | HashEdit::InsertBefore { file_path, .. }
            | HashEdit::ReplaceRange { file_path, .. } => file_path,
        }
    }
}

/// 哈希编辑结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashEditResult {
    pub operation: String,
    pub file_path: String,
    pub success: bool,
    pub description: String,
    pub error: Option<String>,
}

// =============================================================================
// 哈希编辑执行
// =============================================================================

/// 解析文件路径（复用 patch 模块的安全检查逻辑）
fn resolve_hash_path(file_path: &str, context: &ToolContext) -> ToolResult<std::path::PathBuf> {
    let path = Path::new(file_path);
    if path.is_absolute() {
        return Err(ToolError::PermissionDenied(format!(
            "不允许使用绝对路径: {}",
            file_path
        )));
    }
    let working_dir = std::path::PathBuf::from(&context.working_dir);
    let normalized_working_dir = normalize_path(&working_dir);
    let full_path = normalize_path(&working_dir.join(path));
    // 与规范化后的工作目录比较，避免 working_dir 含 "." 组件时检查失效
    if !full_path.starts_with(&normalized_working_dir) {
        return Err(ToolError::PermissionDenied(format!(
            "路径逃逸出工作目录: {}",
            file_path
        )));
    }
    Ok(full_path)
}

fn normalize_path(path: &Path) -> std::path::PathBuf {
    let mut components = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !components.is_empty() {
                    components.pop();
                }
            }
            c => components.push(c),
        }
    }
    components.iter().collect()
}

/// v1.0.224：编码对称读取——GBK 等传统编码文件同样可编辑（旧实现 read_to_string
/// 直接失败），返回 (解码文本, 编码, BOM 标记) 供写回时保持一致。
async fn read_file_for_hash_edit(
    full_path: &Path,
) -> std::io::Result<(String, crate::FileEncoding, bool)> {
    let bytes = tokio::fs::read(full_path).await?;
    Ok(crate::decode_with_encoding(&bytes))
}

/// v1.0.224：按原编码原子写回（与 read_file_for_hash_edit 配对，保证读-改-写往返一致）。
async fn write_file_for_hash_edit(
    full_path: &Path,
    new_content: &str,
    encoding: crate::FileEncoding,
    has_bom: bool,
) -> std::io::Result<()> {
    let bytes = crate::encode_with_encoding(new_content, encoding, has_bom);
    crate::atomic_write_file(full_path, &bytes).await
}

/// 定位目标行，支持锚点消歧
fn locate_target_line(
    content: &str,
    hash: &str,
    anchor_hash: &Option<String>,
    anchor_position: &Option<AnchorPosition>,
) -> ToolResult<HashedLine> {
    match anchor_hash {
        Some(ah) => {
            let ap = anchor_position
                .as_ref()
                .ok_or_else(|| ToolError::InvalidArguments {
                    tool: "hash_edit".to_string(),
                    message: "提供了 anchor_hash 但未指定 anchor_position".to_string(),
                })?;
            find_line_with_anchor(content, hash, ah, ap.clone()).ok_or_else(|| {
                ToolError::ExecutionFailed {
                    tool: "hash_edit".to_string(),
                    message: format!(
                        "未找到哈希 '{}' 且锚点 '{}' 在 {:?} 位置的行",
                        hash, ah, ap
                    ),
                }
            })
        }
        None => {
            let matches = find_lines_by_hash(content, hash);
            match matches.len() {
                0 => Err(ToolError::ExecutionFailed {
                    tool: "hash_edit".to_string(),
                    message: format!("未找到哈希为 '{}' 的行", hash),
                }),
                1 => Ok(matches.into_iter().next().unwrap()),
                _ => Err(ToolError::ExecutionFailed {
                    tool: "hash_edit".to_string(),
                    message: format!(
                        "找到 {} 处哈希为 '{}' 的行（哈希冲突）。请提供 anchor_hash 消歧。",
                        matches.len(),
                        hash
                    ),
                }),
            }
        }
    }
}

/// 应用单个哈希编辑操作
pub async fn apply_hash_edit(
    edit: &HashEdit,
    context: &ToolContext,
) -> Result<HashEditResult, ToolError> {
    match edit {
        HashEdit::Replace {
            file_path,
            hash,
            new_content,
            anchor_hash,
            anchor_position,
        } => {
            apply_hash_replace(context, file_path, hash, new_content, anchor_hash, anchor_position)
                .await
        }
        HashEdit::Delete {
            file_path,
            hash,
            anchor_hash,
            anchor_position,
        } => apply_hash_delete(context, file_path, hash, anchor_hash, anchor_position).await,
        HashEdit::InsertAfter {
            file_path,
            hash,
            content,
            anchor_hash,
            anchor_position,
        } => {
            apply_hash_insert(context, file_path, hash, content, anchor_hash, anchor_position, true)
                .await
        }
        HashEdit::InsertBefore {
            file_path,
            hash,
            content,
            anchor_hash,
            anchor_position,
        } => {
            apply_hash_insert(context, file_path, hash, content, anchor_hash, anchor_position, false)
                .await
        }
        HashEdit::ReplaceRange {
            file_path,
            start_hash,
            end_hash,
            new_content,
        } => apply_hash_replace_range(context, file_path, start_hash, end_hash, new_content).await,
    }
}

async fn apply_hash_replace(
    context: &ToolContext,
    file_path: &str,
    hash: &str,
    new_content: &str,
    anchor_hash: &Option<String>,
    anchor_position: &Option<AnchorPosition>,
) -> Result<HashEditResult, ToolError> {
    let full_path = resolve_hash_path(file_path, context)?;
    let (content, encoding, has_bom) = read_file_for_hash_edit(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "hash_edit".to_string(),
            message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    let target = locate_target_line(&content, hash, anchor_hash, anchor_position)?;

    let new_file_content = replace_line_by_number(&content, target.line_number, new_content);

    write_file_for_hash_edit(&full_path, &new_file_content, encoding, has_bom)
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "hash_edit".to_string(),
            message: format!("写入文件 '{}' 失败: {}", full_path.display(), e),
        })?;

    Ok(HashEditResult {
        operation: "hash_replace".to_string(),
        file_path: file_path.to_string(),
        success: true,
        description: format!(
            "替换第 {} 行（哈希 {}）为 {} 行新内容",
            target.line_number,
            hash,
            new_content.lines().count()
        ),
        error: None,
    })
}

async fn apply_hash_delete(
    context: &ToolContext,
    file_path: &str,
    hash: &str,
    anchor_hash: &Option<String>,
    anchor_position: &Option<AnchorPosition>,
) -> Result<HashEditResult, ToolError> {
    let full_path = resolve_hash_path(file_path, context)?;
    let (content, encoding, has_bom) = read_file_for_hash_edit(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "hash_edit".to_string(),
            message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    let target = locate_target_line(&content, hash, anchor_hash, anchor_position)?;
    let new_file_content = delete_line_by_number(&content, target.line_number);

    write_file_for_hash_edit(&full_path, &new_file_content, encoding, has_bom)
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "hash_edit".to_string(),
            message: format!("写入文件 '{}' 失败: {}", full_path.display(), e),
        })?;

    Ok(HashEditResult {
        operation: "hash_delete".to_string(),
        file_path: file_path.to_string(),
        success: true,
        description: format!("删除第 {} 行（哈希 {}）", target.line_number, hash),
        error: None,
    })
}

async fn apply_hash_insert(
    context: &ToolContext,
    file_path: &str,
    hash: &str,
    insert_content: &str,
    anchor_hash: &Option<String>,
    anchor_position: &Option<AnchorPosition>,
    after: bool,
) -> Result<HashEditResult, ToolError> {
    let full_path = resolve_hash_path(file_path, context)?;
    let (content, encoding, has_bom) = read_file_for_hash_edit(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "hash_edit".to_string(),
            message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    let target = locate_target_line(&content, hash, anchor_hash, anchor_position)?;
    let insert_line = if after {
        target.line_number + 1
    } else {
        target.line_number
    };
    let new_file_content = insert_at_line(&content, insert_line, insert_content);

    write_file_for_hash_edit(&full_path, &new_file_content, encoding, has_bom)
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "hash_edit".to_string(),
            message: format!("写入文件 '{}' 失败: {}", full_path.display(), e),
        })?;

    let op_name = if after { "hash_insert_after" } else { "hash_insert_before" };
    Ok(HashEditResult {
        operation: op_name.to_string(),
        file_path: file_path.to_string(),
        success: true,
        description: format!(
            "在第 {} 行{}插入 {} 行内容",
            target.line_number,
            if after { "后" } else { "前" },
            insert_content.lines().count()
        ),
        error: None,
    })
}

async fn apply_hash_replace_range(
    context: &ToolContext,
    file_path: &str,
    start_hash: &str,
    end_hash: &str,
    new_content: &str,
) -> Result<HashEditResult, ToolError> {
    let full_path = resolve_hash_path(file_path, context)?;
    let (content, encoding, has_bom) = read_file_for_hash_edit(&full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "hash_edit".to_string(),
            message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;

    let start_matches = find_lines_by_hash(&content, start_hash);
    let end_matches = find_lines_by_hash(&content, end_hash);

    let start_line = match start_matches.len() {
        0 => {
            return Err(ToolError::ExecutionFailed {
                tool: "hash_edit".to_string(),
                message: format!("未找到起始哈希 '{}'", start_hash),
            })
        }
        1 => start_matches[0].line_number,
        _ => {
            return Err(ToolError::ExecutionFailed {
                tool: "hash_edit".to_string(),
                message: format!(
                    "起始哈希 '{}' 匹配 {} 行，需唯一",
                    start_hash,
                    start_matches.len()
                ),
            })
        }
    };

    let end_line = match end_matches.len() {
        0 => {
            return Err(ToolError::ExecutionFailed {
                tool: "hash_edit".to_string(),
                message: format!("未找到结束哈希 '{}'", end_hash),
            })
        }
        1 => end_matches[0].line_number,
        _ => {
            return Err(ToolError::ExecutionFailed {
                tool: "hash_edit".to_string(),
                message: format!(
                    "结束哈希 '{}' 匹配 {} 行，需唯一",
                    end_hash,
                    end_matches.len()
                ),
            })
        }
    };

    if end_line < start_line {
        return Err(ToolError::ExecutionFailed {
            tool: "hash_edit".to_string(),
            message: format!(
                "结束行 {} 在起始行 {} 之前",
                end_line, start_line
            ),
        });
    }

    let new_file_content = replace_line_range(&content, start_line, end_line, new_content);

    write_file_for_hash_edit(&full_path, &new_file_content, encoding, has_bom)
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "hash_edit".to_string(),
            message: format!("写入文件 '{}' 失败: {}", full_path.display(), e),
        })?;

    let replaced_count = end_line - start_line + 1;
    Ok(HashEditResult {
        operation: "hash_replace_range".to_string(),
        file_path: file_path.to_string(),
        success: true,
        description: format!(
            "替换第 {}-{} 行（{} 行）为 {} 行新内容",
            start_line,
            end_line,
            replaced_count,
            new_content.lines().count()
        ),
        error: None,
    })
}

// =============================================================================
// 行级操作工具函数
// =============================================================================

/// 替换指定行号（1-based）的行
fn replace_line_by_number(content: &str, line_number: usize, new_content: &str) -> String {
    let mut result = String::with_capacity(content.len());
    let mut replaced = false;
    let mut total_lines = 0;

    for (idx, line) in content.split_inclusive('\n').enumerate() {
        let current_line = idx + 1;
        total_lines = current_line;
        if current_line == line_number {
            let has_newline = line.ends_with('\n');
            result.push_str(new_content);
            if has_newline && !new_content.ends_with('\n') {
                result.push('\n');
            }
            replaced = true;
        } else {
            result.push_str(line);
        }
    }

    // 如果目标行是最后一行且没有换行符
    if !replaced && line_number == total_lines + 1 {
        result.push_str(new_content);
    }

    result
}

/// 删除指定行号（1-based）的行
fn delete_line_by_number(content: &str, line_number: usize) -> String {
    let mut result = String::with_capacity(content.len());

    for (idx, line) in content.split_inclusive('\n').enumerate() {
        let current_line = idx + 1;
        if current_line != line_number {
            result.push_str(line);
        }
    }

    result
}

/// 在指定行号（1-based）处插入内容
fn insert_at_line(content: &str, line_number: usize, insert_content: &str) -> String {
    let mut result = String::with_capacity(content.len() + insert_content.len());
    let mut inserted = false;
    let mut total_lines = 0;

    for (idx, line) in content.split_inclusive('\n').enumerate() {
        let current_line = idx + 1;
        total_lines = current_line;
        if current_line == line_number {
            result.push_str(insert_content);
            if !insert_content.ends_with('\n') {
                result.push('\n');
            }
            inserted = true;
        }
        result.push_str(line);
    }

    if !inserted && line_number == total_lines + 1 {
        let has_newline = insert_content.ends_with('\n');
        // 若原文件最后一行无换行符，需先补一个换行分隔符，避免插入内容与最后一行
        // 拼接成同一行（数据错乱）。
        if !result.ends_with('\n') {
            result.push('\n');
        }
        result.push_str(insert_content);
        if !has_newline {
            result.push('\n');
        }
    }

    result
}

/// 替换行号范围（1-based, inclusive）
fn replace_line_range(content: &str, start: usize, end: usize, new_content: &str) -> String {
    let mut result = String::with_capacity(content.len());
    let mut replaced = false;

    for (current_line, line) in (1..).zip(content.split_inclusive('\n')) {
        if current_line < start || current_line > end {
            result.push_str(line);
        } else if !replaced {
            let has_newline = line.ends_with('\n');
            result.push_str(new_content);
            if has_newline && !new_content.ends_with('\n') {
                result.push('\n');
            }
            replaced = true;
        }
    }

    result
}

// =============================================================================
// hash_edit 工具执行入口
// =============================================================================

/// 执行 hash_edit 工具
///
/// 参数: edits (必须，数组) - 哈希编辑操作列表
pub async fn execute_hash_edit(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let edits = args.get("edits").ok_or_else(|| ToolError::InvalidArguments {
        tool: "hash_edit".to_string(),
        message: "缺少必需参数 edits".to_string(),
    })?;

    let edit_list: Vec<HashEdit> =
        serde_json::from_value(edits.clone()).map_err(|e| ToolError::InvalidArguments {
            tool: "hash_edit".to_string(),
            message: format!("解析哈希编辑操作失败: {}", e),
        })?;

    if edit_list.is_empty() {
        return Err(ToolError::InvalidArguments {
            tool: "hash_edit".to_string(),
            message: "edits 不能为空".to_string(),
        });
    }

    let mut results = Vec::with_capacity(edit_list.len());
    for edit in &edit_list {
        match apply_hash_edit(edit, context).await {
            Ok(result) => results.push(result),
            Err(e) => results.push(HashEditResult {
                operation: format!("{:?}", edit),
                file_path: edit.file_path().to_string(),
                success: false,
                description: String::new(),
                error: Some(e.to_string()),
            }),
        }
    }

    let success_count = results.iter().filter(|r| r.success).count();
    let fail_count = results.len() - success_count;

    let output = serde_json::to_string_pretty(&results)
        .unwrap_or_else(|_| format!("成功: {}, 失败: {}", success_count, fail_count));

    if fail_count == 0 {
        Ok(ToolExecutionResult::success("hash_edit", output))
    } else {
        // R47：与 apply_patch 对齐——失败必须给出每个失败操作的具体原因，而非只报计数。
        let mut detail = format!("部分操作失败: 成功 {}, 失败 {}", success_count, fail_count);
        let failing: Vec<_> = results.iter().filter(|r| !r.success).collect();
        if !failing.is_empty() {
            detail.push_str("\n失败原因：");
            for r in failing {
                let kind = r.operation.split(' ').next().unwrap_or("edit");
                let reason = r.error.as_deref().unwrap_or("无错误详情");
                detail.push_str(&format!("\n- [{}] {}: {}", kind, r.file_path, reason));
            }
        }
        Ok(ToolExecutionResult::failure("hash_edit", detail))
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn test_context(temp_dir: &std::path::Path) -> ToolContext {
        ToolContext {
            working_dir: temp_dir.to_string_lossy().to_string(),
            plan_mode: Arc::new(RwLock::new(false)),
            skip_approval: true,
            permission_mode: Arc::new(RwLock::new("recommended".to_string())),
            timeout_ms: 5000,
            max_file_read_size: 10 * 1024 * 1024,
            command_timeout_secs: 0,
            command_idle_timeout_secs: Arc::new(RwLock::new(180)),
            os_sandbox_config: None,
            checkpoint_callback: Arc::new(RwLock::new(None)),
            edit_transaction_callback: None,
            session_history_searcher: None,
            skill_loader: None,
            output_callback: Arc::new(RwLock::new(None)),
            allowed_commands: None,
            session_allowed_commands: Arc::new(RwLock::new(std::collections::HashSet::new())),
            tool_timeouts: Default::default(),
            permission_rules: Default::default(),
            protected_files: Default::default(),
            runtime_overrides: Default::default(),
            current_tool_name: Default::default(),
            cancellation_token: tokio_util::sync::CancellationToken::new(),
            stdin_request_tx: None,
            file_fingerprints: Default::default(),
        }
    }

    #[test]
    fn test_hash_line_stable() {
        let h1 = hash_line("hello world");
        let h2 = hash_line("hello world");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), HASH_LEN);
    }

    #[test]
    fn test_hash_line_trims_newline() {
        let h1 = hash_line("hello\n");
        let h2 = hash_line("hello");
        assert_eq!(h1, h2);
    }

    #[test]
    fn test_hash_line_trims_crlf() {
        let h1 = hash_line("hello\r\n");
        let h2 = hash_line("hello");
        assert_eq!(h1, h2);
    }

    #[test]
    fn test_hash_line_different_content() {
        let h1 = hash_line("hello world");
        let h2 = hash_line("hello world!");
        assert_ne!(h1, h2);
    }

    #[test]
    fn test_annotate_lines_format() {
        let content = "line1\nline2\n";
        let annotated = annotate_lines(content);
        assert!(annotated.contains("#"));
        assert!(annotated.contains(" | line1"));
        assert!(annotated.contains(" | line2"));
    }

    #[test]
    fn test_annotate_preserves_content() {
        let content = "fn main() {\n    println!(\"hi\");\n}\n";
        let annotated = annotate_lines(content);
        let stripped: String = annotated
            .lines()
            .map(strip_hash_annotation)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(stripped.contains("fn main() {"));
        assert!(stripped.contains("println!(\"hi\");"));
        assert!(stripped.contains("}"));
    }

    #[test]
    fn test_strip_hash_annotation() {
        let line = "#a1b2c3d4e5f6 | hello world\n";
        assert_eq!(strip_hash_annotation(line), "hello world\n");
    }

    #[test]
    fn test_strip_hash_annotation_no_prefix() {
        let line = "regular line\n";
        assert_eq!(strip_hash_annotation(line), "regular line\n");
    }

    #[test]
    fn test_find_lines_by_hash_single() {
        let content = "line1\nline2\nline3\n";
        let hash = hash_line("line2");
        let matches = find_lines_by_hash(content, &hash);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].line_number, 2);
        assert_eq!(matches[0].content, "line2");
    }

    #[test]
    fn test_find_lines_by_hash_multiple() {
        let content = "dup\ndup\ndup\n";
        let hash = hash_line("dup");
        let matches = find_lines_by_hash(content, &hash);
        assert_eq!(matches.len(), 3);
    }

    #[test]
    fn test_find_lines_by_hash_not_found() {
        let content = "line1\nline2\n";
        let matches = find_lines_by_hash(content, "nonexistent_hash");
        assert!(matches.is_empty());
    }

    #[test]
    fn test_find_line_with_anchor_before() {
        let content = "anchor\ntarget\nother\n";
        let target_hash = hash_line("target");
        let anchor_hash = hash_line("anchor");
        let found = find_line_with_anchor(
            content,
            &target_hash,
            &anchor_hash,
            AnchorPosition::Before,
        );
        assert!(found.is_some());
        assert_eq!(found.unwrap().line_number, 2);
    }

    #[test]
    fn test_find_line_with_anchor_after() {
        let content = "target\nanchor\nother\n";
        let target_hash = hash_line("target");
        let anchor_hash = hash_line("anchor");
        let found = find_line_with_anchor(
            content,
            &target_hash,
            &anchor_hash,
            AnchorPosition::After,
        );
        assert!(found.is_some());
        assert_eq!(found.unwrap().line_number, 1);
    }

    #[test]
    fn test_find_line_with_anchor_wrong_position() {
        let content = "anchor\ntarget\nother\n";
        let target_hash = hash_line("target");
        let anchor_hash = hash_line("anchor");
        let found = find_line_with_anchor(
            content,
            &target_hash,
            &anchor_hash,
            AnchorPosition::After,
        );
        assert!(found.is_none());
    }

    #[tokio::test]
    async fn test_hash_replace_basic() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\nline3\n")
            .await
            .unwrap();

        let hash = hash_line("line2");
        let edit = HashEdit::Replace {
            file_path: "test.txt".to_string(),
            hash,
            new_content: "REPLACED".to_string(),
            anchor_hash: None,
            anchor_position: None,
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "line1\nREPLACED\nline3\n");
    }

    #[tokio::test]
    async fn test_hash_delete_basic() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\nline3\n")
            .await
            .unwrap();

        let hash = hash_line("line2");
        let edit = HashEdit::Delete {
            file_path: "test.txt".to_string(),
            hash,
            anchor_hash: None,
            anchor_position: None,
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "line1\nline3\n");
    }

    #[tokio::test]
    async fn test_hash_insert_after() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\n")
            .await
            .unwrap();

        let hash = hash_line("line1");
        let edit = HashEdit::InsertAfter {
            file_path: "test.txt".to_string(),
            hash,
            content: "INSERTED".to_string(),
            anchor_hash: None,
            anchor_position: None,
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "line1\nINSERTED\nline2\n");
    }

    #[tokio::test]
    async fn test_hash_insert_before() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\n")
            .await
            .unwrap();

        let hash = hash_line("line2");
        let edit = HashEdit::InsertBefore {
            file_path: "test.txt".to_string(),
            hash,
            content: "INSERTED".to_string(),
            anchor_hash: None,
            anchor_position: None,
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "line1\nINSERTED\nline2\n");
    }

    #[tokio::test]
    async fn test_hash_replace_range() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\nline3\nline4\nline5\n")
            .await
            .unwrap();

        let start_hash = hash_line("line2");
        let end_hash = hash_line("line4");
        let edit = HashEdit::ReplaceRange {
            file_path: "test.txt".to_string(),
            start_hash,
            end_hash,
            new_content: "REPLACED_RANGE".to_string(),
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "line1\nREPLACED_RANGE\nline5\n");
    }

    #[tokio::test]
    async fn test_hash_replace_with_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        // 两行 "dup" 内容，需要锚点消歧
        // 行1: dup, 行2: anchor, 行3: dup
        tokio::fs::write(&file_path, "dup\nanchor\ndup\n")
            .await
            .unwrap();

        let target_hash = hash_line("dup");
        let anchor_hash = hash_line("anchor");

        // Before: 锚点在目标行之前 → 匹配行3（anchor 在行2，是行3的前一行）
        let edit = HashEdit::Replace {
            file_path: "test.txt".to_string(),
            hash: target_hash.clone(),
            new_content: "UNIQUE".to_string(),
            anchor_hash: Some(anchor_hash.clone()),
            anchor_position: Some(AnchorPosition::Before),
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "dup\nanchor\nUNIQUE\n");

        // After: 锚点在目标行之后 → 匹配行1（anchor 在行2，是行1的后一行）
        tokio::fs::write(&file_path, "dup\nanchor\ndup\n")
            .await
            .unwrap();
        let edit_after = HashEdit::Replace {
            file_path: "test.txt".to_string(),
            hash: target_hash,
            new_content: "UNIQUE".to_string(),
            anchor_hash: Some(anchor_hash),
            anchor_position: Some(AnchorPosition::After),
        };

        let result = apply_hash_edit(&edit_after, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "UNIQUE\nanchor\ndup\n");
    }

    #[tokio::test]
    async fn test_hash_edit_hash_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\n")
            .await
            .unwrap();

        let edit = HashEdit::Replace {
            file_path: "test.txt".to_string(),
            hash: "nonexistent_hash".to_string(),
            new_content: "replaced".to_string(),
            anchor_hash: None,
            anchor_position: None,
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_hash_edit_hash_collision_without_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "dup\ndup\n")
            .await
            .unwrap();

        let hash = hash_line("dup");
        let edit = HashEdit::Delete {
            file_path: "test.txt".to_string(),
            hash,
            anchor_hash: None,
            anchor_position: None,
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_execute_hash_edit_multiple() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\nline3\n")
            .await
            .unwrap();

        let hash2 = hash_line("line2");
        let args = serde_json::json!({
            "edits": [
                {
                    "type": "hash_replace",
                    "file_path": "test.txt",
                    "hash": hash2,
                    "new_content": "replaced2"
                }
            ]
        });

        let result = execute_hash_edit(&args, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "line1\nreplaced2\nline3\n");
    }

    #[tokio::test]
    async fn test_hash_replace_multiline() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\nline3\n")
            .await
            .unwrap();

        let hash = hash_line("line2");
        let edit = HashEdit::Replace {
            file_path: "test.txt".to_string(),
            hash,
            new_content: "new_a\nnew_b\nnew_c".to_string(),
            anchor_hash: None,
            anchor_position: None,
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "line1\nnew_a\nnew_b\nnew_c\nline3\n");
    }

    #[tokio::test]
    async fn test_hash_edit_path_traversal_rejected() {
        let dir = tempfile::tempdir().unwrap();

        let edit = HashEdit::Replace {
            file_path: "../../../etc/passwd".to_string(),
            hash: "anyhash".to_string(),
            new_content: "bad".to_string(),
            anchor_hash: None,
            anchor_position: None,
        };
        let result = apply_hash_edit(&edit, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_hash_edit_absolute_path_rejected() {
        let dir = tempfile::tempdir().unwrap();

        let edit = HashEdit::Replace {
            file_path: "/etc/passwd".to_string(),
            hash: "anyhash".to_string(),
            new_content: "bad".to_string(),
            anchor_hash: None,
            anchor_position: None,
        };

        let result = apply_hash_edit(&edit, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[test]
    fn test_replace_line_by_number_middle() {
        let content = "a\nb\nc\n";
        let result = replace_line_by_number(content, 2, "B");
        assert_eq!(result, "a\nB\nc\n");
    }

    #[test]
    fn test_replace_line_by_number_last() {
        let content = "a\nb\nc\n";
        let result = replace_line_by_number(content, 3, "C");
        assert_eq!(result, "a\nb\nC\n");
    }

    #[test]
    fn test_delete_line_by_number() {
        let content = "a\nb\nc\n";
        let result = delete_line_by_number(content, 2);
        assert_eq!(result, "a\nc\n");
    }

    #[test]
    fn test_insert_at_line() {
        let content = "a\nc\n";
        let result = insert_at_line(content, 2, "b");
        assert_eq!(result, "a\nb\nc\n");
    }

    #[test]
    fn test_replace_line_range() {
        let content = "a\nb\nc\nd\ne\n";
        let result = replace_line_range(content, 2, 4, "X");
        assert_eq!(result, "a\nX\ne\n");
    }
}
