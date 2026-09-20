// =============================================================================
// CnCoder Tools - 结构化 Patch 工具
// =============================================================================
// 支持基于 unified diff 格式的代码修改，比简单字符串替换更精确和安全。
// 提供四种操作：replace、insert、delete、create。
// =============================================================================

use crate::error::{ToolError, ToolResult};
use crate::executor::{has_file_been_read, read_first_hint, spawn_codegraph_index_for_files};
use crate::types::{ToolContext, ToolExecutionResult};
use serde::{Deserialize, Serialize};
use std::path::Path;
#[cfg(test)]
use std::sync::{Arc, RwLock};

/// Patch 操作类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum PatchOperation {
    /// 替换文件内容（基于上下文行匹配）
    #[serde(rename = "replace")]
    Replace {
        /// 文件路径（相对于项目根目录）；兼容 model 传 path/file 别名
        #[serde(alias = "path", alias = "file")]
        file_path: String,
        /// 要替换的旧内容（上下文行 + 待替换行）；兼容 old_str/old_string 别名
        #[serde(alias = "old_str", alias = "old_string")]
        old_content: String,
        /// 替换后的新内容；兼容 new_str/new_string 别名
        #[serde(alias = "new_str", alias = "new_string")]
        new_content: String,
    },
    /// 在指定位置插入内容
    #[serde(rename = "insert")]
    Insert {
        /// 文件路径（相对于项目根目录）
        #[serde(alias = "path", alias = "file")]
        file_path: String,
        /// 插入位置前的内容（用于定位）
        after: String,
        /// 要插入的内容
        content: String,
    },
    /// 删除指定内容
    #[serde(rename = "delete")]
    Delete {
        /// 文件路径（相对于项目根目录）
        #[serde(alias = "path", alias = "file")]
        file_path: String,
        /// 要删除的内容
        content: String,
    },
    /// 创建新文件
    #[serde(rename = "create")]
    Create {
        /// 文件路径（相对于项目根目录）
        #[serde(alias = "path", alias = "file")]
        file_path: String,
        /// 文件内容
        content: String,
    },
}

impl PatchOperation {
    /// 获取操作对应的文件路径
    pub fn file_path(&self) -> &str {
        match self {
            PatchOperation::Replace { file_path, .. } => file_path,
            PatchOperation::Insert { file_path, .. } => file_path,
            PatchOperation::Delete { file_path, .. } => file_path,
            PatchOperation::Create { file_path, .. } => file_path,
        }
    }
}

/// 应用 Patch 操作的结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchResult {
    /// 操作类型
    pub operation: String,
    /// 文件路径
    pub file_path: String,
    /// 是否成功
    pub success: bool,
    /// 变更描述
    pub description: String,
    /// 失败原因（如果有）
    pub error: Option<String>,
}

/// 应用单个 Patch 操作
pub async fn apply_patch_operation(
    operation: &PatchOperation,
    context: &ToolContext,
) -> Result<PatchResult, ToolError> {
    match operation {
        PatchOperation::Replace {
            file_path,
            old_content,
            new_content,
        } => apply_replace(context, file_path, old_content, new_content).await,
        PatchOperation::Insert {
            file_path,
            after,
            content,
        } => apply_insert(context, file_path, after, content).await,
        PatchOperation::Delete {
            file_path,
            content,
        } => apply_delete(context, file_path, content).await,
        PatchOperation::Create {
            file_path,
            content,
        } => apply_create(context, file_path, content).await,
    }
}

/// 解析文件路径，验证安全性
fn resolve_patch_path(file_path: &str, context: &ToolContext) -> ToolResult<std::path::PathBuf> {
    let path = Path::new(file_path);
    let working_dir = std::path::PathBuf::from(&context.working_dir);
    let normalized_working_dir = normalize_path(&working_dir);

    let full_path = if path.is_absolute() {
        // v1.0.343：模型传绝对路径时不再一律拒绝——只要规范化后仍落在工作目录内
        // 即放行（实测：apply_patch 对 E:/develop/xxx/src/... 报「不允许使用绝对路径」，
        // 导致同轮编辑全部失败）。越出工作目录的绝对路径仍拒绝。
        normalize_path(path)
    } else {
        normalize_path(&working_dir.join(path))
    };

    // 验证解析后的路径仍在工作目录内（与规范化后的工作目录比较）
    if !full_path.starts_with(&normalized_working_dir) {
        return Err(ToolError::PermissionDenied(format!(
            "路径逃逸出工作目录: {}",
            file_path
        )));
    }

    Ok(full_path)
}

/// 规范化路径，解析 `.` 和 `..` 组件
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
async fn read_file_for_patch(
    full_path: &Path,
) -> Result<(String, crate::FileEncoding, bool), ToolError> {
    let bytes = tokio::fs::read(full_path).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: format!("读取文件 '{}' 失败: {}", full_path.display(), e),
        }
    })?;
    Ok(crate::decode_with_encoding(&bytes))
}

/// v1.0.224：按原编码原子写回（与 read_file_for_patch 配对，保证读-改-写往返一致）。
async fn write_file_for_patch(
    full_path: &Path,
    new_content: &str,
    encoding: crate::FileEncoding,
    has_bom: bool,
) -> Result<(), ToolError> {
    let bytes = crate::encode_with_encoding(new_content, encoding, has_bom);
    crate::atomic_write_file(full_path, &bytes).await.map_err(|e| {
        ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: format!("写入文件 '{}' 失败: {}", full_path.display(), e),
        }
    })
}

async fn apply_replace(
    context: &ToolContext,
    file_path: &str,
    old_content: &str,
    new_content: &str,
) -> Result<PatchResult, ToolError> {
    let full_path = resolve_patch_path(file_path, context)?;

    // v1.0.224：编码对称读取——GBK 等传统编码文件同样可编辑，写回时保持原编码
    let (content, encoding, has_bom) = read_file_for_patch(&full_path).await?;

    // 查找并替换
    let used_fuzzy_match = false;
    if !content.contains(old_content) {
        // 精确匹配失败，尝试归一化模糊匹配（忽略行首尾空白、统一换行符差异）
        // 这解决了 CRLF vs LF、tab vs space、行尾空白差异导致的编辑失败问题
        let normalized_old = normalize_whitespace(old_content);
        let normalized_content = normalize_whitespace(&content);
        if let Some(norm_start) = normalized_content.find(&normalized_old) {
            // 归一化匹配成功，定位原始文件中的对应区间
            // 策略：归一化后每个"行"对应原文的一段，通过行映射找到原始偏移
            let original_segment = locate_original_segment(&content, &normalized_content, norm_start, &normalized_old);
            if let Some((orig_start, orig_end)) = original_segment {
                // 检查归一化匹配是否唯一
                let fuzzy_match_count = normalized_content.matches(&normalized_old).count();
                if fuzzy_match_count > 1 {
                    return Err(ToolError::ExecutionFailed {
                        tool: "apply_patch".to_string(),
                        message: format!(
                            "精确匹配未找到，模糊匹配找到 {} 处匹配。请提供更多上下文行以唯一标识替换位置。",
                            fuzzy_match_count
                        ),
                    });
                }
                // 使用原始区间执行替换
                let new_file_content = format!(
                    "{}{}{}",
                    &content[..orig_start],
                    new_content,
                    &content[orig_end..]
                );
                // 按原编码原子写回（v1.0.224 编码对称）
                write_file_for_patch(&full_path, &new_file_content, encoding, has_bom).await?;

                return Ok(PatchResult {
                    operation: "replace".to_string(),
                    file_path: file_path.to_string(),
                    success: true,
                    description: format!(
                        "替换了 {} 字节的内容（使用了模糊匹配，忽略空白差异）",
                        orig_end - orig_start
                    ),
                    error: None,
                });
            }
        }
        // R-v1.0.312：精确/模糊均未命中。若本会话从未 read_file 过该文件，追加"先读后改"
        // 确定性指引，引导模型先 read_file 拿到真实内容再复制精确的 old_content。
        let mut base_msg = "未找到要替换的内容。请检查 old_content 是否与文件中的内容完全一致。".to_string();
        if !has_file_been_read(context, &full_path) {
            base_msg.push_str(&read_first_hint(context, &full_path));
        }
        return Err(ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: base_msg,
        });
    }

    // 检查是否有多处匹配
    let match_count = content.matches(old_content).count();
    if match_count > 1 {
        return Err(ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: format!(
                "找到 {} 处匹配，替换操作不唯一。请提供更多上下文行以唯一标识替换位置。",
                match_count
            ),
        });
    }

    let new_file_content = content.replacen(old_content, new_content, 1);
    let _ = used_fuzzy_match; // 精确匹配路径不使用模糊标记

    // 按原编码原子写回（v1.0.224 编码对称）
    write_file_for_patch(&full_path, &new_file_content, encoding, has_bom).await?;

    Ok(PatchResult {
        operation: "replace".to_string(),
        file_path: file_path.to_string(),
        success: true,
        description: format!("替换了 {} 字节的内容", old_content.len()),
        error: None,
    })
}

async fn apply_insert(
    context: &ToolContext,
    file_path: &str,
    after: &str,
    content: &str,
) -> Result<PatchResult, ToolError> {
    let full_path = resolve_patch_path(file_path, context)?;

    // v1.0.224：编码对称读取（与 apply_replace 同策略）
    let (file_content, encoding, has_bom) = read_file_for_patch(&full_path).await?;

    let matches: Vec<usize> = file_content.match_indices(after).map(|(i, _)| i).collect();
    if matches.is_empty() {
        return Err(ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: "未找到插入位置标记。请检查 'after' 内容是否与文件中的内容一致。".to_string(),
        });
    }

    // 检查是否有多处匹配
    if matches.len() > 1 {
        return Err(ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: format!(
                "找到 {} 处匹配，插入位置不唯一。请提供更多上下文以唯一标识插入位置。",
                matches.len()
            ),
        });
    }

    let pos = matches[0];

    let insert_pos = pos + after.len();
    let mut new_content = String::with_capacity(file_content.len() + content.len() + 1);
    new_content.push_str(&file_content[..insert_pos]);
    // 仅在 after 未以换行结尾且后续内容未以换行开头时插入换行，避免产生双换行
    if !after.ends_with('\n') && !file_content[insert_pos..].starts_with('\n') {
        new_content.push('\n');
    }
    new_content.push_str(content);
    new_content.push_str(&file_content[insert_pos..]);

    // 按原编码原子写回（v1.0.224 编码对称）
    write_file_for_patch(&full_path, &new_content, encoding, has_bom).await?;

    Ok(PatchResult {
        operation: "insert".to_string(),
        file_path: file_path.to_string(),
        success: true,
        description: format!("在指定位置后插入了 {} 字节", content.len()),
        error: None,
    })
}

async fn apply_delete(
    context: &ToolContext,
    file_path: &str,
    content: &str,
) -> Result<PatchResult, ToolError> {
    let full_path = resolve_patch_path(file_path, context)?;

    // v1.0.224：编码对称读取（与 apply_replace 同策略）
    let (file_content, encoding, has_bom) = read_file_for_patch(&full_path).await?;

    if !file_content.contains(content) {
        return Err(ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: "未找到要删除的内容。请检查 content 是否与文件中的内容一致。".to_string(),
        });
    }

    let match_count = file_content.matches(content).count();
    if match_count > 1 {
        return Err(ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: format!(
                "找到 {} 处匹配，删除操作不唯一。请提供更多上下文。",
                match_count
            ),
        });
    }

    let new_content = file_content.replacen(content, "", 1);
    // 清理多余空行（循环处理 4+ 个连续换行）
    let mut new_content = new_content;
    while new_content.contains("\n\n\n") {
        new_content = new_content.replace("\n\n\n", "\n\n");
    }

    // 按原编码原子写回（v1.0.224 编码对称）
    write_file_for_patch(&full_path, &new_content, encoding, has_bom).await?;

    Ok(PatchResult {
        operation: "delete".to_string(),
        file_path: file_path.to_string(),
        success: true,
        description: format!("删除了 {} 字节的内容", content.len()),
        error: None,
    })
}

async fn apply_create(
    context: &ToolContext,
    file_path: &str,
    content: &str,
) -> Result<PatchResult, ToolError> {
    let full_path = resolve_patch_path(file_path, context)?;

    // 检查文件是否已存在
    if full_path.exists() {
        return Err(ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: format!(
                "文件已存在: {}。如需覆盖请使用 replace 操作。",
                file_path
            ),
        });
    }

    // 创建父目录
    if let Some(parent) = full_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "apply_patch".to_string(),
                message: format!("创建目录 '{}' 失败: {}", parent.display(), e),
            })?;
    }

    crate::atomic_write_file(&full_path, content.as_bytes())
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "apply_patch".to_string(),
            message: format!("写入文件 '{}' 失败: {}", full_path.display(), e),
        })?;

    Ok(PatchResult {
        operation: "create".to_string(),
        file_path: file_path.to_string(),
        success: true,
        description: format!("创建了新文件，共 {} 字节", content.len()),
        error: None,
    })
}

/// 标准化空白（用于模糊匹配）
fn normalize_whitespace(s: &str) -> String {
    s.lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 将归一化后的匹配区间映射回原始文件中的字节偏移区间。
///
/// 归一化过程：去除每行首尾空白、过滤空行、用 `\n` 连接。
/// 此函数通过逐行扫描原始文件，累计归一化后的偏移，找到与目标区间对应的原始字节范围。
///
/// 返回 None 表示映射失败（理论上不应发生，除非归一化逻辑与匹配不一致）。
fn locate_original_segment(
    original: &str,
    normalized: &str,
    norm_start: usize,
    normalized_old: &str,
) -> Option<(usize, usize)> {
    let norm_end = norm_start + normalized_old.len();

    // 边界检查
    if norm_end > normalized.len() {
        return None;
    }

    // 逐行扫描原始文件，累计归一化偏移，找到匹配区间对应的原始字节范围
    let mut norm_pos = 0usize; // 归一化字符串中的当前偏移
    let mut orig_pos = 0usize; // 原始字符串中的当前字节偏移
    let mut found_start: Option<usize> = None;
    let mut found_end: Option<usize> = None;

    for line in original.lines() {
        let line_start = orig_pos;
        let line_trimmed = line.trim();

        // 计算原始行到下一行的偏移（包括行尾符 \n 或 \r\n）
        let line_with_ending_len = original[line_start..]
            .find('\n')
            .map(|n| n + 1)
            .unwrap_or(line.len());
        orig_pos = line_start + line_with_ending_len;

        if line_trimmed.is_empty() {
            continue; // 空行在归一化中被过滤
        }

        let norm_line_len = line_trimmed.len();

        // 检查归一化匹配是否开始于当前行
        if found_start.is_none() && norm_pos + norm_line_len > norm_start {
            // 在 line 中找 line_trimmed 的起始位置（处理前导空白）
            let trim_start_in_line = line.find(line_trimmed).unwrap_or(0);
            found_start = Some(line_start + trim_start_in_line + (norm_start - norm_pos));
        }

        // 检查归一化匹配是否结束于当前行
        if found_start.is_some() && found_end.is_none() && norm_pos + norm_line_len >= norm_end {
            let trim_start_in_line = line.find(line_trimmed).unwrap_or(0);
            let end_offset_in_trimmed = norm_end - norm_pos;
            found_end = Some(line_start + trim_start_in_line + end_offset_in_trimmed);
        }

        norm_pos += norm_line_len;
        // 归一化用 \n 连接，每行后加 1（除非是最后一行）
        if norm_pos < normalized.len() {
            norm_pos += 1;
        }

        if found_start.is_some() && found_end.is_some() {
            break;
        }
    }

    // 如果匹配跨越到归一化字符串末尾
    if found_start.is_some() && found_end.is_none() && norm_end == normalized.len() {
        found_end = Some(original.len());
    }

    match (found_start, found_end) {
        (Some(s), Some(e)) if s <= e && e <= original.len() => Some((s, e)),
        _ => None,
    }
}

/// 解析 unified diff 格式的 patch
///
/// 正确处理多 hunk：每个 hunk 独立解析，生成独立的 PatchOperation。
/// 去除文件路径的 `a/` / `b/` 前缀。
pub fn parse_unified_diff(diff: &str) -> ToolResult<Vec<PatchOperation>> {
    let mut operations = Vec::new();
    let mut current_file: Option<String> = None;
    let mut current_hunk_old: Vec<String> = Vec::new();
    let mut current_hunk_new: Vec<String> = Vec::new();
    let mut in_hunk = false;

    for line in diff.lines() {
        if line.starts_with("--- ") {
            // 新文件头开始，保存前一个 hunk（纯新增 hunk 的 old 为空但 new 非空）
            if in_hunk && (!current_hunk_old.is_empty() || !current_hunk_new.is_empty()) {
                operations.push(make_replace_op(&current_file, &current_hunk_old, &current_hunk_new));
                current_hunk_old.clear();
                current_hunk_new.clear();
            }
            // 提取旧文件名，去除 a/ 前缀
            let path = line.trim_start_matches("--- ").split('\t').next().unwrap_or("");
            let path = path.strip_prefix("a/").unwrap_or(path);
            current_file = Some(path.to_string());
            in_hunk = false;
        } else if line.starts_with("+++ ") {
            // 如果 --- 没有设置文件名，从 +++ 提取
            if current_file.is_none() {
                let path = line.trim_start_matches("+++ ").split('\t').next().unwrap_or("");
                let path = path.strip_prefix("b/").unwrap_or(path);
                current_file = Some(path.to_string());
            }
        } else if line.starts_with("@@") {
            // 新 hunk 开始，保存前一个 hunk
            if in_hunk && (!current_hunk_old.is_empty() || !current_hunk_new.is_empty()) {
                operations.push(make_replace_op(&current_file, &current_hunk_old, &current_hunk_new));
                current_hunk_old.clear();
                current_hunk_new.clear();
            }
            in_hunk = true;
        } else if in_hunk {
            if let Some(stripped) = line.strip_prefix('-') {
                current_hunk_old.push(stripped.to_string());
            } else if let Some(stripped) = line.strip_prefix('+') {
                current_hunk_new.push(stripped.to_string());
            } else if let Some(stripped) = line.strip_prefix(' ') {
                // 上下文行
                current_hunk_old.push(stripped.to_string());
                current_hunk_new.push(stripped.to_string());
            } else if line == "\\ No newline at end of file" {
                // 忽略
            }
        }
    }

    // 保存最后一个 hunk
    if in_hunk && (!current_hunk_old.is_empty() || !current_hunk_new.is_empty()) {
        operations.push(make_replace_op(&current_file, &current_hunk_old, &current_hunk_new));
    }

    Ok(operations)
}

/// 从 hunk 的旧行和新行构建 Replace 操作
fn make_replace_op(file: &Option<String>, old: &[String], new: &[String]) -> PatchOperation {
    PatchOperation::Replace {
        file_path: file.clone().unwrap_or_default(),
        old_content: old.join("\n"),
        new_content: new.join("\n"),
    }
}

/// 对模型传入的 operations 做容忍归一化：当某项缺 `type` 但从字段组合能无歧义推断时自动补齐，
/// 避免 `replace`/`insert` 因漏传 type 被 schema 拦截后模型盲目重试。
///
/// 仅推断无歧义组合（避免误判产生破坏性编辑）：
/// - 同时含 old_content 与 new_content → replace
/// - 含 after（插入锚点）→ insert
///
/// 其余情况原样保留，交给 serde 精确报错（缺 type 仍会明确提示）。
fn infer_and_fill_operation_types(operations: &mut serde_json::Value) {
    let Some(arr) = operations.as_array_mut() else {
        return;
    };
    for op in arr.iter_mut() {
        let obj = match op.as_object_mut() {
            Some(o) => o,
            None => continue,
        };
        let has_type = obj
            .get("type")
            .and_then(|t| t.as_str())
            .map(|t| !t.is_empty())
            .unwrap_or(false);
        if has_type {
            continue;
        }
        let has_old = [
            "old_content", "old_str", "old_string",
        ]
        .iter()
        .any(|k| obj.contains_key(*k));
        let has_new = [
            "new_content", "new_str", "new_string",
        ]
        .iter()
        .any(|k| obj.contains_key(*k));
        let has_after = ["after"].iter().any(|k| obj.contains_key(*k));
        if has_old && has_new {
            obj.insert("type".to_string(), serde_json::Value::String("replace".into()));
        } else if has_after {
            obj.insert("type".to_string(), serde_json::Value::String("insert".into()));
        }
    }
}

/// 执行 apply_patch 工具
///
/// 参数: operations (必须，数组)
pub async fn execute_apply_patch(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let operations = args.get("operations").ok_or_else(|| {
        ToolError::InvalidArguments {
            tool: "apply_patch".to_string(),
            message: "缺少必需参数 operations".to_string(),
        }
    })?;

    let mut operations_value = operations.clone();
    // 容忍归一化：模型常漏传 operation 的 `type`（schema 拒绝后只能盲目重试）。
    // 从字段组合做无歧义推断并自动补齐，避免改个小文件反复卡在参数校验。
    infer_and_fill_operation_types(&mut operations_value);

    let ops: Vec<PatchOperation> =
        serde_json::from_value(operations_value).map_err(|e| ToolError::InvalidArguments {
            tool: "apply_patch".to_string(),
            message: format!("解析 Patch 操作失败: {}", e),
        })?;

    if ops.is_empty() {
        return Err(ToolError::InvalidArguments {
            tool: "apply_patch".to_string(),
            message: "operations 不能为空".to_string(),
        });
    }

    let mut results = Vec::with_capacity(ops.len());
    for op in &ops {
        match apply_patch_operation(op, context).await {
            Ok(result) => results.push(result),
            Err(e) => results.push(PatchResult {
                operation: format!("{:?}", op),
                file_path: op.file_path().to_string(),
                success: false,
                description: String::new(),
                error: Some(e.to_string()),
            }),
        }
    }

    let success_count = results.iter().filter(|r| r.success).count();
    let fail_count = results.len() - success_count;

    // CodeGraph 主动索引：收集成功 patch 的文件全路径
    let edited_paths: Vec<std::path::PathBuf> = results
        .iter()
        .filter(|r| r.success)
        .map(|r| {
            let root = std::path::PathBuf::from(&context.working_dir);
            
            root.join(&r.file_path)
        })
        .collect();
    if !edited_paths.is_empty() {
        spawn_codegraph_index_for_files(
            Path::new(&context.working_dir),
            &edited_paths,
        );
    }

    let output = serde_json::to_string_pretty(&results)
        .unwrap_or_else(|_| format!("成功: {}, 失败: {}", success_count, fail_count));

    if fail_count == 0 {
        Ok(ToolExecutionResult::success("apply_patch", output))
    } else {
        // R47 修复：失败消息必须给出每个失败操作的**具体原因**（哪个文件、哪类操作、报了什么错），
        // 而不能只报"成功 X, 失败 Y"的计数结果。此前把 error 丢弃，导致模型拿到「部分操作失败:
        // 成功 2, 失败 1」+「建议: 未知错误」毫无可修正信息，只能盲目重试。
        let mut detail = format!("部分操作失败: 成功 {}, 失败 {}", success_count, fail_count);
        let failing: Vec<_> = results.iter().filter(|r| !r.success).collect();
        if !failing.is_empty() {
            detail.push_str("\n失败原因：");
            for r in failing {
                // operation 是 PatchOperation 的 Debug 输出（含 old/new_content，过长），
                // 只取前缀来标识操作类型，主体展示文件 + 真实错误原因。
                let kind = r.operation.split(' ').next().unwrap_or("replace");
                let reason = r.error.as_deref().unwrap_or("无错误详情");
                detail.push_str(&format!("\n- [{}] {}: {}", kind, r.file_path, reason));
            }
        }
        Ok(ToolExecutionResult::failure("apply_patch", detail))
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 创建测试用的上下文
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

    #[tokio::test]
    async fn test_apply_replace() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "hello world\nfoo bar\n")
            .await
            .unwrap();

        let op = PatchOperation::Replace {
            file_path: "test.txt".to_string(),
            old_content: "hello world".to_string(),
            new_content: "hello rust".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "hello rust\nfoo bar\n");
    }

    #[tokio::test]
    async fn test_apply_insert() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\n")
            .await
            .unwrap();

        let op = PatchOperation::Insert {
            file_path: "test.txt".to_string(),
            after: "line1".to_string(),
            content: "inserted line".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert!(content.contains("inserted line"));
        assert!(content.contains("line1"));
        assert!(content.contains("line2"));
    }

    #[tokio::test]
    async fn test_apply_delete() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nto_delete\nline3\n")
            .await
            .unwrap();

        let op = PatchOperation::Delete {
            file_path: "test.txt".to_string(),
            content: "to_delete\n".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert!(!content.contains("to_delete"));
    }

    #[tokio::test]
    async fn test_apply_create() {
        let dir = tempfile::tempdir().unwrap();

        let op = PatchOperation::Create {
            file_path: "new_file.txt".to_string(),
            content: "new content".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(dir.path().join("new_file.txt"))
            .await
            .unwrap();
        assert_eq!(content, "new content");
    }

    #[tokio::test]
    async fn test_replace_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "hello world\n")
            .await
            .unwrap();

        let op = PatchOperation::Replace {
            file_path: "test.txt".to_string(),
            old_content: "not found".to_string(),
            new_content: "replacement".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_replace_multiple_matches() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "dup\ndup\n").await.unwrap();

        let op = PatchOperation::Replace {
            file_path: "test.txt".to_string(),
            old_content: "dup".to_string(),
            new_content: "unique".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_create_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "existing").await.unwrap();

        let op = PatchOperation::Create {
            file_path: "test.txt".to_string(),
            content: "new".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_unified_diff() {
        let diff = "--- a/test.txt\n+++ b/test.txt\n@@ -1,3 +1,3 @@\n line1\n-old\n+new\n line3\n";
        let ops = parse_unified_diff(diff).unwrap();
        assert!(!ops.is_empty());
        // 去除 a/ 前缀后，文件路径应为 test.txt
        assert_eq!(ops[0].file_path(), "test.txt");
    }

    #[test]
    fn test_parse_unified_diff_multiple_hunks() {
        // 多 hunk 测试：每个 hunk 应生成独立的 PatchOperation
        let diff = "\
--- a/test.txt\n+++ b/test.txt\n@@ -1,3 +1,3 @@\n line1\n-old1\n+new1\n line3\n@@ -5,3 +5,3 @@\n line5\n-old2\n+new2\n line7\n";
        let ops = parse_unified_diff(diff).unwrap();
        assert_eq!(ops.len(), 2, "多 hunk 应生成 2 个 PatchOperation");
        assert_eq!(ops[0].file_path(), "test.txt");
        assert_eq!(ops[1].file_path(), "test.txt");
        // 第一个 hunk
        match &ops[0] {
            PatchOperation::Replace { old_content, new_content, .. } => {
                assert!(old_content.contains("old1"));
                assert!(new_content.contains("new1"));
            }
            _ => panic!("期望 Replace 操作"),
        }
        // 第二个 hunk
        match &ops[1] {
            PatchOperation::Replace { old_content, new_content, .. } => {
                assert!(old_content.contains("old2"));
                assert!(new_content.contains("new2"));
            }
            _ => panic!("期望 Replace 操作"),
        }
    }

    #[tokio::test]
    async fn test_apply_patch_via_executor() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "hello world\n")
            .await
            .unwrap();

        let args = serde_json::json!({
            "operations": [
                {
                    "type": "replace",
                    "file_path": "test.txt",
                    "old_content": "hello world",
                    "new_content": "hello rust"
                }
            ]
        });

        let result = execute_apply_patch(&args, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "hello rust\n");
    }

    /// 回归：模型漏传 operation 的 `type`（再现 2026-09-14 考试项目会话 /operations/0: "type"
    /// is a required property）。字段组合 old+new 无歧义时应自动推断为 replace，而不是被拦截。
    #[tokio::test]
    async fn test_apply_patch_infers_missing_type() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("infer.txt");
        tokio::fs::write(&file_path, "alpha beta\n").await.unwrap();

        // 无 type 字段，仅 old_content + new_content → 应推断为 replace
        let args = serde_json::json!({
            "operations": [
                {
                    "file_path": "infer.txt",
                    "old_content": "alpha beta",
                    "new_content": "alpha omega"
                }
            ]
        });

        let result = execute_apply_patch(&args, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success, "缺 type 的 replace 应被自动推断执行");

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "alpha omega\n");
    }

    #[tokio::test]
    async fn test_apply_patch_multiple_operations() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\nline3\n")
            .await
            .unwrap();

        let args = serde_json::json!({
            "operations": [
                {
                    "type": "replace",
                    "file_path": "test.txt",
                    "old_content": "line1",
                    "new_content": "replaced1"
                },
                {
                    "type": "create",
                    "file_path": "new.txt",
                    "content": "new file content"
                }
            ]
        });

        let result = execute_apply_patch(&args, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "replaced1\nline2\nline3\n");

        let new_content = tokio::fs::read_to_string(dir.path().join("new.txt"))
            .await
            .unwrap();
        assert_eq!(new_content, "new file content");
    }

    #[tokio::test]
    async fn test_path_traversal_rejected() {
        let dir = tempfile::tempdir().unwrap();

        let op = PatchOperation::Create {
            file_path: "../../../etc/malicious.txt".to_string(),
            content: "bad".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_apply_patch_alias_compat() {
        // 模型常按 schema 别名传参（path / old_str / new_str / file）。
        // 回归：apply_patch 必须兼容这些别名，否则「参数验证失败」导致模型反复重试。
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "hello world\n")
            .await
            .unwrap();

        let args = serde_json::json!({
            "operations": [
                {
                    "type": "replace",
                    "path": "test.txt",
                    "old_str": "hello world",
                    "new_str": "hello rust"
                },
                {
                    "type": "create",
                    "path": "new.txt",
                    "content": "alias created"
                }
            ]
        });

        let result = execute_apply_patch(&args, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success, "结果应成功：{result:?}");

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content, "hello rust\n");
        let new_content = tokio::fs::read_to_string(dir.path().join("new.txt"))
            .await
            .unwrap();
        assert_eq!(new_content, "alias created");
    }

    #[tokio::test]
    async fn test_absolute_path_rejected() {
        let dir = tempfile::tempdir().unwrap();

        let op = PatchOperation::Create {
            file_path: "/etc/malicious.txt".to_string(),
            content: "bad".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_create_with_subdirectory() {
        let dir = tempfile::tempdir().unwrap();

        let op = PatchOperation::Create {
            file_path: "sub/dir/new_file.txt".to_string(),
            content: "nested content".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success);

        let content = tokio::fs::read_to_string(dir.path().join("sub/dir/new_file.txt"))
            .await
            .unwrap();
        assert_eq!(content, "nested content");
    }

    #[tokio::test]
    async fn test_replace_whitespace_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "hello  world\n")
            .await
            .unwrap();

        let op = PatchOperation::Replace {
            file_path: "test.txt".to_string(),
            old_content: "hello world".to_string(), // 只有一个空格，文件中有两个
            new_content: "replaced".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_delete_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\n")
            .await
            .unwrap();

        let op = PatchOperation::Delete {
            file_path: "test.txt".to_string(),
            content: "not_exist".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_insert_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        tokio::fs::write(&file_path, "line1\nline2\n")
            .await
            .unwrap();

        let op = PatchOperation::Insert {
            file_path: "test.txt".to_string(),
            after: "not_exist".to_string(),
            content: "inserted".to_string(),
        };

        let result = apply_patch_operation(&op, &test_context(dir.path())).await;
        assert!(result.is_err());
    }

    /// v1.0.224：编码对称往返——GBK 文件 replace 后仍是 GBK 字节（旧实现
    /// read_to_string 直接失败，GBK 文件"能读不能改"）
    #[tokio::test]
    async fn test_apply_replace_gbk_encoding_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("gbk.txt");
        // "你好 world" 的 GBK 编码（前 4 字节为 GBK，非 UTF-8）
        let gbk_bytes: Vec<u8> = vec![0xC4, 0xE3, 0xBA, 0xC3, b' ', b'w', b'o', b'r', b'l', b'd'];
        tokio::fs::write(&file_path, &gbk_bytes).await.unwrap();

        let op = PatchOperation::Replace {
            file_path: "gbk.txt".to_string(),
            old_content: "world".to_string(),
            new_content: "世界".to_string(),
        };
        let result = apply_patch_operation(&op, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success, "GBK 文件应可编辑: {:?}", result.error);

        // 写回后仍是 GBK 编码："你好 世界"
        let new_bytes = tokio::fs::read(&file_path).await.unwrap();
        let expected: Vec<u8> = vec![
            0xC4, 0xE3, 0xBA, 0xC3, b' ', // "你好 "
            0xCA, 0xC0, 0xBD, 0xE7, // "世界" 的 GBK 编码
        ];
        assert_eq!(new_bytes, expected, "写回应保持 GBK 编码");
        // 确认不是 UTF-8（UTF-8 的"世界"是 6 字节）
        let (decoded, encoding, _) = crate::decode_with_encoding(&new_bytes);
        assert_eq!(decoded, "你好 世界");
        assert!(
            matches!(encoding, crate::FileEncoding::Legacy(_)),
            "编码应检测为 Legacy(GBK)"
        );
    }

    /// v1.0.224：编码对称——GBK 文件 delete 同样可用且写回保持编码
    #[tokio::test]
    async fn test_apply_delete_gbk_file() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("gbk_del.txt");
        // "你好\nworld" 的 GBK 编码
        let gbk_bytes: Vec<u8> = vec![0xC4, 0xE3, 0xBA, 0xC3, b'\n', b'w', b'o', b'r', b'l', b'd'];
        tokio::fs::write(&file_path, &gbk_bytes).await.unwrap();

        let op = PatchOperation::Delete {
            file_path: "gbk_del.txt".to_string(),
            content: "world".to_string(),
        };
        let result = apply_patch_operation(&op, &test_context(dir.path()))
            .await
            .unwrap();
        assert!(result.success, "GBK 文件 delete 应成功: {:?}", result.error);

        let new_bytes = tokio::fs::read(&file_path).await.unwrap();
        let expected: Vec<u8> = vec![0xC4, 0xE3, 0xBA, 0xC3, b'\n']; // "你好\n"
        assert_eq!(new_bytes, expected, "删除后应保持 GBK 编码");
    }
}
