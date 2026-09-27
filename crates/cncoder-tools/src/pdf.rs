use std::path::Path;

pub struct PdfExtractResult {
    pub text: String,
    pub total_pages: u64,
}

pub enum PdfError {
    FileNotFound(String),
    NotPdf(String),
    PasswordProtected,
    Corrupted(String),
    InvalidPageRange { start: u64, end: u64, total: u64 },
    ParseError(String),
    IoError(std::io::Error),
}

impl std::fmt::Display for PdfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PdfError::FileNotFound(path) => write!(f, "文件不存在: {}", path),
            PdfError::NotPdf(path) => write!(f, "文件不是 PDF 格式: {}", path),
            PdfError::PasswordProtected => write!(f, "PDF 文件受密码保护，无法读取"),
            PdfError::Corrupted(msg) => write!(f, "PDF 文件已损坏或格式无效: {}", msg),
            PdfError::InvalidPageRange { start, end, total } => {
                write!(
                    f,
                    "页码范围无效: 第 {} 到第 {} 页，PDF 共 {} 页",
                    start, end, total
                )
            }
            PdfError::ParseError(msg) => write!(f, "PDF 解析失败: {}", msg),
            PdfError::IoError(e) => write!(f, "IO 错误: {}", e),
        }
    }
}

impl From<std::io::Error> for PdfError {
    fn from(e: std::io::Error) -> Self {
        PdfError::IoError(e)
    }
}

pub fn read_pdf(
    file_path: &Path,
    start_page: Option<u64>,
    end_page: Option<u64>,
) -> Result<PdfExtractResult, PdfError> {
    if !file_path.exists() {
        return Err(PdfError::FileNotFound(file_path.display().to_string()));
    }

    let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if !ext.eq_ignore_ascii_case("pdf") {
        return Err(PdfError::NotPdf(file_path.display().to_string()));
    }

    let bytes = std::fs::read(file_path)?;

    // v1.0.224：只做一次文本提取。旧实现 get_pdf_page_count 先完整提取一遍文本
    // 仅为验证可解析后丢弃，大 PDF 双倍解析耗时。
    let text = extract_text_internal(&bytes).map_err(|e| {
        let err_msg = e.to_string();
        if err_msg.contains("password") || err_msg.contains("encrypt") {
            PdfError::PasswordProtected
        } else if err_msg.contains("invalid") || err_msg.contains("corrupt") {
            PdfError::Corrupted(err_msg)
        } else {
            PdfError::ParseError(err_msg)
        }
    })?;

    let total_pages = get_page_count_from_pdf_crate(&bytes)
        .ok_or_else(|| PdfError::Corrupted("无法读取 PDF 文件结构".to_string()))?;
    let total = total_pages as u64;

    let start = start_page.unwrap_or(1).max(1);
    let end = end_page.unwrap_or(total).min(total);

    if start > total || start > end {
        return Err(PdfError::InvalidPageRange { start, end, total });
    }

    let result_text = build_result(&text, start, end, total);

    Ok(PdfExtractResult {
        text: result_text,
        total_pages: total,
    })
}

fn get_page_count_from_pdf_crate(data: &[u8]) -> Option<usize> {
    let content = String::from_utf8_lossy(data);

    if let Some(pages_pos) = content.find("/Type/Pages") {
        let remaining = &content[pages_pos..];
        if let Some(count_pos) = remaining.find("/Count") {
            let after_count = &remaining[count_pos + 6..];
            let num_str: String = after_count
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(count) = num_str.parse::<usize>() {
                if count > 0 {
                    return Some(count);
                }
            }
        }
    }

    let page_count = content.matches("/Type/Page").count();
    if page_count > 0 {
        return Some(page_count);
    }

    None
}

fn extract_text_internal(data: &[u8]) -> Result<String, String> {
    pdf_extract::extract_text_from_mem(data).map_err(|e| format!("{}", e))
}

fn build_result(text: &str, start: u64, end: u64, total: u64) -> String {
    let mut result = String::new();

    if start == 1 && end == total {
        result.push_str(&format!("=== PDF 全文（共 {} 页）===\n\n", total));
    } else {
        result.push_str(&format!(
            "=== PDF 第 {} ~ {} 页（共 {} 页）===\n\n",
            start, end, total
        ));
    }

    let trimmed = text.trim();
    if trimmed.is_empty() {
        result.push_str("（此 PDF 无可提取的文本内容，可能是扫描件或图片型 PDF）\n");
        result.push('\n');
        return result;
    }

    // v1.0.224：按页码范围实际切分——pdf_extract 以 \x0c（换页符）分隔页。
    // 旧实现完全忽略 start/end，无论请求哪段都返回全文，仅打印"第 X~Y 页"的
    // 假头，大 PDF 按页读取形同虚设且浪费上下文。
    let pages: Vec<&str> = text.split('\x0c').collect();
    if pages.len() >= total as usize {
        let selected: Vec<String> = pages[(start - 1) as usize..end as usize]
            .iter()
            .enumerate()
            .map(|(i, page)| {
                let page_no = start + i as u64;
                let body = page.trim();
                if body.is_empty() {
                    format!("── 第 {} 页 ──\n（本页无可提取文本）", page_no)
                } else {
                    format!("── 第 {} 页 ──\n{}", page_no, body)
                }
            })
            .collect();
        result.push_str(&selected.join("\n\n"));
    } else {
        // 切分数与文档声明页数不符（异常结构）：退回全文并说明，保证结果可用
        result.push_str(trimmed);
        result.push_str(&format!(
            "\n\n[注] 页切分（{} 段）与文档页数（{} 页）不一致，已返回全文。",
            pages.len(),
            total
        ));
    }

    result.push('\n');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_not_found() {
        let result = read_pdf(Path::new("nonexistent.pdf"), None, None);
        assert!(matches!(result, Err(PdfError::FileNotFound(_))));
    }

    #[test]
    fn test_not_pdf_extension() {
        let result = read_pdf(Path::new("Cargo.toml"), None, None);
        assert!(matches!(result, Err(PdfError::NotPdf(_))));
    }

    /// v1.0.224：build_result 必须按页码范围真实切分（旧实现忽略范围返回全文）
    #[test]
    fn test_build_result_slices_by_page_range() {
        // 模拟 pdf_extract 输出：3 页，以 \x0c 分隔（末尾带一个换页符）
        let text = "page-one\n\x0cpage-two\n\x0cpage-three\n\x0c";

        // 只取第 2 页
        let result = build_result(text, 2, 2, 3);
        assert!(result.contains("── 第 2 页 ──"), "应带页码标头: {}", result);
        assert!(result.contains("page-two"), "应包含第 2 页内容: {}", result);
        assert!(!result.contains("page-one"), "不应包含第 1 页: {}", result);
        assert!(
            !result.contains("page-three"),
            "不应包含第 3 页: {}",
            result
        );

        // 取第 1~2 页范围
        let result2 = build_result(text, 1, 2, 3);
        assert!(result2.contains("page-one") && result2.contains("page-two"));
        assert!(!result2.contains("page-three"));

        // 全文范围保持原行为
        let result3 = build_result(text, 1, 3, 3);
        assert!(result3.contains("PDF 全文"));
        assert!(result3.contains("page-one") && result3.contains("page-three"));
    }

    /// v1.0.224：切分段数与声明页数不符时退回全文并说明（不崩溃、不静默丢内容）
    #[test]
    fn test_build_result_fallback_on_page_count_mismatch() {
        let text = "only-content-no-formfeed";
        let result = build_result(text, 1, 1, 5);
        assert!(
            result.contains("only-content-no-formfeed"),
            "应退回全文: {}",
            result
        );
        assert!(result.contains("已返回全文"), "应说明退回原因: {}", result);
    }
}
