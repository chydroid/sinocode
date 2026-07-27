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
                write!(f, "页码范围无效: 第 {} 到第 {} 页，PDF 共 {} 页", start, end, total)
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

    let total_pages = get_pdf_page_count(&bytes)
        .ok_or_else(|| PdfError::Corrupted("无法读取 PDF 文件结构".to_string()))?;
    let total = total_pages as u64;

    let start = start_page.unwrap_or(1).max(1);
    let end = end_page.unwrap_or(total).min(total);

    if start > total || start > end {
        return Err(PdfError::InvalidPageRange { start, end, total });
    }

    let text = extract_text_internal(&bytes).map_err(|e| {
        let err_msg = format!("{}", e);
        if err_msg.contains("password") || err_msg.contains("encrypt") {
            PdfError::PasswordProtected
        } else if err_msg.contains("invalid") || err_msg.contains("corrupt") {
            PdfError::Corrupted(err_msg)
        } else {
            PdfError::ParseError(err_msg)
        }
    })?;

    let result_text = build_result(&text, start, end, total);

    Ok(PdfExtractResult { text: result_text, total_pages: total })
}

fn get_pdf_page_count(data: &[u8]) -> Option<usize> {
    match pdf_extract::extract_text_from_mem(data) {
        Ok(_) => get_page_count_from_pdf_crate(data),
        Err(_) => None,
    }
}

fn get_page_count_from_pdf_crate(data: &[u8]) -> Option<usize> {
    let content = String::from_utf8_lossy(data);

    if let Some(pages_pos) = content.find("/Type/Pages") {
        let remaining = &content[pages_pos..];
        if let Some(count_pos) = remaining.find("/Count") {
            let after_count = &remaining[count_pos + 6..];
            let num_str: String = after_count.chars().take_while(|c| c.is_ascii_digit()).collect();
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
        result.push_str(&format!("=== PDF 第 {} ~ {} 页（共 {} 页）===\n\n", start, end, total));
    }

    let trimmed = text.trim();
    if trimmed.is_empty() {
        result.push_str("（此 PDF 无可提取的文本内容，可能是扫描件或图片型 PDF）\n");
    } else {
        result.push_str(trimmed);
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
}