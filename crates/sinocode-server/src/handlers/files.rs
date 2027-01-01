// =============================================================================
// SinoCode Server - 文件操作 Handler
// =============================================================================
// 处理文件树查询、文件读取、写入和编辑操作。
// =============================================================================

use crate::error::ApiError;
use crate::protocol::NegotiatedJson;
use crate::state::AppState;
use crate::types::{
    EditFileRequest, FileTreeNode, FileTreeRequest, ReadFileResponse, WriteFileRequest,
};
use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use sinocode_core::agent::{AgentLoop, SandboxVerdict};
use std::path::{Component, Path, PathBuf};

/// 需要忽略的目录名称
const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "__pycache__",
    ".vscode",
    ".idea",
    "dist",
    ".next",
    ".nuxt",
    "vendor",
    ".cache",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".terraform",
];

/// 生成与目标文件同目录的唯一临时文件名（pid + 纳秒时间戳）。
///
/// 旧实现用 `<name>.<ext>.tmp` 固定名：两个请求并发写同一文件时会共用同一个
/// 临时文件——后写者覆盖前者内容、先完成者 rename 成功后，另一方的 rename 报
/// 文件不存在（用户侧表现为「写入失败」），且中途崩溃可能留下半截内容。
fn unique_temp_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    // 进程内自增序号兜底同纳秒碰撞；pid 兜底跨进程，nanos 兜底跨进程重启。
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sinocode");
    let mut tmp = path.to_path_buf();
    tmp.set_file_name(format!(
        ".{}.{}.{}.{}.tmp",
        name,
        std::process::id(),
        nanos,
        seq
    ));
    tmp
}

/// 文件读取查询参数
#[derive(Debug, Deserialize)]
pub struct ReadFileQuery {
    /// 文件路径
    pub path: String,
}

/// 文件树查询参数
#[derive(Debug, Deserialize)]
pub struct FileTreeQuery {
    /// 根目录路径
    pub path: Option<String>,
    /// 递归深度
    pub depth: Option<usize>,
}

/// 规范化路径，解析 `.` 和 `..` 组件
///
/// 注意：超出根的 `..` 会被保留（而非丢弃），以便调用方检测路径逃逸。
fn normalize_path(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                // 如果前一个组件是普通名称，弹出它（消除 `..`）
                // 否则保留 `..`（超出根），让调用方检测路径逃逸
                if let Some(last) = components.last() {
                    if matches!(last, Component::Normal(_)) {
                        components.pop();
                        continue;
                    }
                }
                components.push(comp);
            }
            c => components.push(c),
        }
    }
    components.iter().collect()
}

/// 验证路径是否在项目根目录内，防止路径遍历攻击与符号链接逃逸
///
/// 安全策略：
/// 1. 拒绝绝对路径
/// 2. 词法规范化后（解析 `.` / `..`）若仍残留 `..` 组件，说明试图逃逸
/// 3. 若目标路径已存在，使用 `canonicalize` 解析符号链接后再校验，
///    防止攻击者在 project_root 内创建指向 project_root 外（如 /etc）的 symlink
///
/// 注意：canonicalize 在路径不存在时会返回 Err，此时仅保留词法校验结果。
async fn validate_path_within_root(
    file_path: &str,
    project_root: &Path,
) -> Result<PathBuf, ApiError> {
    let path = Path::new(file_path);
    if path.is_absolute() {
        return Err(ApiError::bad_request(format!(
            "不允许使用绝对路径: {}",
            file_path
        )));
    }
    // 词法规范化：解析 `.` / `..` 组件。
    // 若规范化后仍包含 `..`，说明用户输入的 `..` 数量多于前缀深度，
    // 试图逃逸出 project_root，必须拒绝。
    let normalized = normalize_path(path);
    if normalized
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ApiError::bad_request(format!(
            "路径逃逸出项目根目录: {}",
            file_path
        )));
    }

    let full_path = project_root.join(&normalized);

    // 符号链接逃逸防护：解析最深存在祖先的真实物理路径后再次校验。
    // 目标本身不存在时，逐层上溯到已存在的祖先做 canonicalize——中间目录
    // 若是 symlink 且指向根外，此时即被拦下（与 executor resolve_path 对齐）。
    let canonical_root = tokio::fs::canonicalize(project_root)
        .await
        .unwrap_or_else(|_| project_root.to_path_buf());

    let mut probe = full_path.clone();
    loop {
        if let Ok(canonical_ancestor) = tokio::fs::canonicalize(&probe).await {
            if !canonical_ancestor.starts_with(&canonical_root) {
                return Err(ApiError::bad_request(format!(
                    "路径通过符号链接逃逸出项目根目录: {}",
                    file_path
                )));
            }
            // 祖先合法：把不存在的剩余尾部拼回，得到最终路径
            if probe == full_path {
                return Ok(full_path);
            }
            let tail = full_path
                .strip_prefix(&probe)
                .unwrap_or_else(|_| Path::new(""));
            return Ok(canonical_ancestor.join(tail));
        }
        match probe.parent() {
            Some(p) if !p.as_os_str().is_empty() => probe = p.to_path_buf(),
            _ => break,
        }
    }

    Ok(full_path)
}

/// 把文件目标展开成绝对路径（沙箱 `allowed_paths` 是绝对口径，相对路径直接比较会误判越界）
fn absolute_sandbox_target(path: &Path, project_root: &Path) -> String {
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        // 与 validate_path_within_root 同坐标系：相对路径始终基于 project_root，
        // 不能按进程 cwd 绝对化（server 启动 cwd 常与项目根不同）。
        project_root.join(path)
    };
    resolved.to_string_lossy().into_owned()
}

/// 对 HTTP 文件操作执行与 CLI/TUI/GUI 同一份共享实现的沙箱检查
///
/// 复用 `AgentLoop::check_sandbox_for_tool`（三端共享实现）：受保护文件（`.env` 等）、
/// 路径白名单/严格模式、审批策略与审计写入 `guard_operation` 一次做完，
/// 避免 HTTP 端点绕开沙箱或自行拼一套漂移的判定。
/// 拒绝原因原样带入 API 错误；`Ask`（需审批）在 server 无交互通道时同样拒绝。
async fn enforce_sandbox(
    state: &AppState,
    project_root: &Path,
    tool_name: &str,
    path: &Path,
    display_path: &str,
) -> Result<(), ApiError> {
    let executor = state.executor.read().await.clone();
    let args = serde_json::json!({ "path": absolute_sandbox_target(path, project_root) });
    match AgentLoop::check_sandbox_for_tool(
        executor.as_ref(),
        &state.sandbox_guard,
        tool_name,
        &args,
    )
    .await
    {
        SandboxVerdict::Allow => Ok(()),
        SandboxVerdict::Ask(reason) | SandboxVerdict::Hard(reason) => Err(ApiError::forbidden(
            format!("沙箱策略拒绝访问 {}: {}", display_path, reason),
        )),
    }
}

/// 获取文件树
///
/// GET /api/files/tree
pub async fn get_file_tree(
    State(state): State<AppState>,
    Query(query): Query<FileTreeQuery>,
) -> Result<Json<FileTreeNode>, ApiError> {
    let config = state.config.read().await;
    let project_root = config
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string());
    drop(config);

    let max_depth = query.depth.unwrap_or(3);

    // 安全：如果指定了 path 参数，必须校验其在项目根目录内，防止目录遍历与符号链接逃逸
    let root_path = if let Some(ref p) = query.path {
        validate_path_within_root(p, Path::new(&project_root)).await?
    } else {
        PathBuf::from(&project_root)
    };

    enforce_sandbox(
        &state,
        Path::new(&project_root),
        "read_file",
        &root_path,
        query.path.as_deref().unwrap_or(&project_root),
    )
    .await?;

    if !root_path.exists() {
        return Err(ApiError::file_not_found(
            root_path.to_string_lossy().as_ref(),
        ));
    }

    if !root_path.is_dir() {
        return Err(ApiError::bad_request(format!(
            "路径不是目录: {}",
            root_path.to_string_lossy()
        )));
    }

    let root_owned = root_path.to_path_buf();
    let tree = tokio::task::spawn_blocking(move || build_file_tree(&root_owned, max_depth, 0))
        .await
        .map_err(|e| ApiError::internal(format!("文件树构建任务失败: {}", e)))??;

    Ok(Json(tree))
}

/// 获取文件树（POST，使用 FileTreeRequest 请求体）
///
/// POST /api/files/tree
pub async fn get_file_tree_post(
    State(state): State<AppState>,
    NegotiatedJson(req): NegotiatedJson<FileTreeRequest>,
) -> Result<Json<FileTreeNode>, ApiError> {
    let config = state.config.read().await;
    let project_root = config
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string());
    drop(config);

    let max_depth = req.depth.unwrap_or(3);

    // 统一使用 validate_path_within_root 校验路径，防止绝对路径、目录遍历和符号链接逃逸
    let root_path = validate_path_within_root(&req.path, Path::new(&project_root)).await?;
    enforce_sandbox(
        &state,
        Path::new(&project_root),
        "read_file",
        &root_path,
        &req.path,
    )
    .await?;

    if !root_path.exists() {
        return Err(ApiError::file_not_found(&req.path));
    }

    if !root_path.is_dir() {
        return Err(ApiError::bad_request(format!("路径不是目录: {}", req.path)));
    }

    let root_owned = root_path.to_path_buf();
    let tree = tokio::task::spawn_blocking(move || build_file_tree(&root_owned, max_depth, 0))
        .await
        .map_err(|e| ApiError::internal(format!("文件树构建任务失败: {}", e)))??;

    Ok(Json(tree))
}

/// 读取文件内容
///
/// GET /api/files/read?path=xxx
pub async fn read_file(
    State(state): State<AppState>,
    Query(query): Query<ReadFileQuery>,
) -> Result<Json<ReadFileResponse>, ApiError> {
    let config = state.config.read().await;
    let project_root = config
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string());
    drop(config);

    let path = validate_path_within_root(&query.path, Path::new(&project_root)).await?;
    enforce_sandbox(
        &state,
        Path::new(&project_root),
        "read_file",
        &path,
        &query.path,
    )
    .await?;

    // R17-DEEP-005: 消除 TOCTOU 竞态和文件大小检查窗口
    // 原实现先 exists()/is_file() 同步检查，再 metadata() 异步检查，再 read_to_string() 异步读取，
    // 三步之间文件可能被删除/替换/增长。且 metadata.len() 检查与 read_to_string 之间存在窗口，
    // 文件可能在检查通过后被追加写入超过 MAX_READ_SIZE，导致 read_to_string OOM。
    //
    // 修复：直接 open + take(MAX_READ_SIZE + 1) 限制读取字节数，
    // 一次性消除 exists/is_file/metadata/read_to_string 四次独立检查的竞态窗口。
    const MAX_READ_SIZE: u64 = 10 * 1024 * 1024; // 10 MiB

    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(&path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::file_not_found(&query.path)
        } else {
            ApiError::file_read_failed(e.to_string())
        }
    })?;

    // 检查是否为文件（而非目录等）
    let metadata = file
        .metadata()
        .await
        .map_err(|e| ApiError::file_read_failed(e.to_string()))?;
    if !metadata.is_file() {
        return Err(ApiError::bad_request(format!(
            "路径不是文件: {}",
            query.path
        )));
    }

    // take(MAX_READ_SIZE + 1) 读取最多 MAX_READ_SIZE + 1 字节
    // 如果实际读到 > MAX_READ_SIZE，说明文件过大
    let mut reader = file.take(MAX_READ_SIZE + 1);
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| ApiError::file_read_failed(e.to_string()))?;

    if bytes.len() as u64 > MAX_READ_SIZE {
        return Err(ApiError::bad_request(format!(
            "文件过大（超过 {} 字节上限）",
            MAX_READ_SIZE
        )));
    }

    let content = String::from_utf8(bytes)
        .map_err(|e| ApiError::bad_request(format!("文件不是有效的 UTF-8 文本: {}", e)))?;

    Ok(Json(ReadFileResponse {
        path: query.path,
        content,
    }))
}

/// 写入文件
///
/// POST /api/files/write
pub async fn write_file(
    State(state): State<AppState>,
    NegotiatedJson(req): NegotiatedJson<WriteFileRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.config.read().await;
    let project_root = config
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string());
    drop(config);

    let path = validate_path_within_root(&req.path, Path::new(&project_root)).await?;
    // 写路径按写工具映射（FileWrite / Medium），受保护文件与严格模式策略与 CLI 一致
    enforce_sandbox(
        &state,
        Path::new(&project_root),
        "edit_file",
        &path,
        &req.path,
    )
    .await?;

    // 写入内容大小限制：防止超大写入导致 OOM 或磁盘耗尽
    const MAX_WRITE_SIZE: usize = 10 * 1024 * 1024; // 10 MiB
    if req.content.len() > MAX_WRITE_SIZE {
        return Err(ApiError::bad_request(format!(
            "写入内容过大（{} 字节），最大允许 {} 字节",
            req.content.len(),
            MAX_WRITE_SIZE
        )));
    }

    // 自动创建父目录
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| ApiError::file_write_failed(e.to_string()))?;
    }

    // R12-F8: 使用 tmp + rename 原子写入，防止崩溃导致半截文件
    let temp_path = unique_temp_path(&path);
    tokio::fs::write(&temp_path, &req.content)
        .await
        .map_err(|e| ApiError::file_write_failed(e.to_string()))?;
    tokio::fs::rename(&temp_path, &path).await.map_err(|e| {
        // rename 失败时清理临时文件
        // R17-DEEP-009: 记录清理失败错误，避免静默丢失临时文件
        let temp_path_clone = temp_path.clone();
        tokio::spawn(async move {
            if let Err(e) = tokio::fs::remove_file(&temp_path_clone).await {
                tracing::warn!("清理临时文件失败: {}", e);
            }
        });
        ApiError::file_write_failed(e.to_string())
    })?;

    tracing::info!("文件已写入: {}", req.path);

    Ok(Json(serde_json::json!({
        "success": true,
        "message": format!("文件已写入: {}", req.path)
    })))
}

/// 编辑文件（查找替换）
///
/// POST /api/files/edit
pub async fn edit_file(
    State(state): State<AppState>,
    NegotiatedJson(req): NegotiatedJson<EditFileRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.config.read().await;
    let project_root = config
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string());
    drop(config);

    let path = validate_path_within_root(&req.path, Path::new(&project_root)).await?;
    enforce_sandbox(
        &state,
        Path::new(&project_root),
        "edit_file",
        &path,
        &req.path,
    )
    .await?;

    // R17-DEEP-006: 移除冗余的 exists() 检查，消除 TOCTOU 竞态
    // （exists() 与 read_to_string() 之间文件可能被删除）
    // 直接调用 read_to_string，通过错误类型判断文件是否存在
    let content = tokio::fs::read_to_string(&path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::file_not_found(&req.path)
        } else {
            ApiError::file_read_failed(e.to_string())
        }
    })?;

    // 查找匹配
    let match_count = content.matches(&req.old_str).count();
    if match_count == 0 {
        return Err(ApiError::bad_request("未找到要替换的内容"));
    }
    if match_count > 1 {
        return Err(ApiError::bad_request(format!(
            "找到 {} 处匹配，old_str 必须唯一匹配",
            match_count
        )));
    }

    // 执行替换
    let new_content = content.replacen(&req.old_str, &req.new_str, 1);

    // R12-F8: 使用 tmp + rename 原子写入，防止编辑过程中崩溃导致源文件损坏
    let temp_path = unique_temp_path(&path);
    tokio::fs::write(&temp_path, &new_content)
        .await
        .map_err(|e| ApiError::file_write_failed(e.to_string()))?;
    tokio::fs::rename(&temp_path, &path).await.map_err(|e| {
        let temp_path_clone = temp_path.clone();
        tokio::spawn(async move {
            let _ = tokio::fs::remove_file(&temp_path_clone).await;
        });
        ApiError::file_write_failed(e.to_string())
    })?;

    tracing::info!("文件已编辑: {} (替换了 1 处)", req.path);

    Ok(Json(serde_json::json!({
        "success": true,
        "message": format!("文件已编辑: {} (替换了 1 处)", req.path)
    })))
}

/// 文件树允许的最大递归深度。
///
/// `depth` 来自请求参数（GET query / POST body），此前直接透传：传
/// `depth=100000` 会在同步线程上递归到栈溢出（abort 整个 server 进程），
/// 传超大值也会让单次请求遍历整棵目录树。正常 UI 只用到 3 层左右，
/// 16 层已远超实际需要。
const MAX_TREE_DEPTH: usize = 16;

/// 递归构建文件树
///
/// 安全约束：
/// - 深度钳制到 [`MAX_TREE_DEPTH`]，防请求参数导致栈溢出；
/// - **不跟随符号链接**：`read_dir` 返回的条目用 `file_type()`（等价
///   `symlink_metadata`）判断，链接本身被跳过。否则指向根目录之外的链接
///   会把外部文件名/结构泄漏给客户端，自引用链接还会造成重复遍历。
fn build_file_tree(
    path: &Path,
    max_depth: usize,
    current_depth: usize,
) -> Result<FileTreeNode, ApiError> {
    let max_depth = max_depth.min(MAX_TREE_DEPTH);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    let is_dir = path.is_dir();

    let children = if is_dir && current_depth < max_depth {
        // 检查是否在忽略列表中
        if IGNORED_DIRS.contains(&name.as_str()) {
            Vec::new()
        } else {
            let mut entries: Vec<FileTreeNode> = Vec::new();

            if let Ok(read_dir) = std::fs::read_dir(path) {
                let mut dir_entries: Vec<_> = read_dir.filter_map(|e| e.ok()).collect();

                // 排序：目录在前，文件在后，同类型按名称排序
                dir_entries.sort_by(|a, b| {
                    let a_is_dir = a.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    let b_is_dir = b.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    match (a_is_dir, b_is_dir) {
                        (true, false) => std::cmp::Ordering::Less,
                        (false, true) => std::cmp::Ordering::Greater,
                        _ => a.file_name().cmp(&b.file_name()),
                    }
                });

                for entry in dir_entries {
                    let entry_name = entry.file_name().to_string_lossy().to_string();
                    // 跳过忽略的目录
                    if IGNORED_DIRS.contains(&entry_name.as_str()) {
                        continue;
                    }
                    // 跳过隐藏文件/目录（以 . 开头，但排除 .sinocode）
                    if entry_name.starts_with('.') && entry_name != ".sinocode" {
                        continue;
                    }
                    // 不跟随符号链接（含 Windows 目录联接）：file_type 不解析链接，
                    // is_symlink 为真时整条跳过，防根外泄漏与链接环重复遍历。
                    if entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                        continue;
                    }

                    if let Ok(child) = build_file_tree(&entry.path(), max_depth, current_depth + 1)
                    {
                        entries.push(child);
                    }
                }
            }

            entries
        }
    } else {
        Vec::new()
    };

    Ok(FileTreeNode {
        name,
        path: path.to_string_lossy().to_string(),
        is_dir,
        children,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// v1.0.655：同一目标的两次临时文件名必须不同（并发写同一文件时不再共用
    /// 一个 `.tmp` 互相覆盖），且必须与目标同目录（保证 rename 原子）。
    #[test]
    fn unique_temp_path_is_unique_and_colocated() {
        let p = PathBuf::from("dir/file.rs");
        let a = unique_temp_path(&p);
        let b = unique_temp_path(&p);
        assert_ne!(a, b, "同一目标的两次临时名不得相同");
        assert_eq!(a.parent(), p.parent(), "临时文件必须与目标同目录");
        assert!(
            a.file_name()
                .unwrap()
                .to_string_lossy()
                .contains(&std::process::id().to_string()),
            "临时名应含 pid 以区分进程"
        );
    }

    /// TC-2.1: project_root 为已存在目录时不应误拒合法相对路径
    /// 这是 Round 2 发现的 P1 bug：Path::starts_with 按组件比较，
    /// 当 project_root="." 且 full_path 不含 "." 前缀时被误判为逃逸
    #[tokio::test]
    async fn test_validate_path_within_root_dot_project_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let mut f = std::fs::File::create(root.join("test.txt")).unwrap();
        writeln!(f, "hello").unwrap();

        let result = validate_path_within_root("test.txt", root).await;
        assert!(result.is_ok(), "合法相对路径被误拒: {:?}", result.err());
    }

    /// TC-2.2: 绝对路径应被拒绝
    #[tokio::test]
    async fn test_validate_path_within_root_rejects_absolute() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let abs_path = if cfg!(windows) {
            "C:\\Windows\\System32\\drivers\\etc\\hosts"
        } else {
            "/etc/passwd"
        };
        let result = validate_path_within_root(abs_path, root).await;
        assert!(result.is_err(), "绝对路径未被拒绝");
    }

    /// TC-2.3: 路径遍历 `../` 应被拒绝
    #[tokio::test]
    async fn test_validate_path_within_root_rejects_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let result = validate_path_within_root("../../../etc/passwd", root).await;
        assert!(result.is_err(), "路径遍历未被拒绝");
    }

    /// TC-2.4: 不存在路径应通过词法校验（仅在 canonicalize 时拒绝）
    #[tokio::test]
    async fn test_validate_path_within_root_nonexistent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let result = validate_path_within_root("nonexistent_file.txt", root).await;
        assert!(result.is_ok(), "不存在的相对路径应通过词法校验");
    }

    /// 盘符相对路径（Windows `C:foo`）既不是绝对路径、也不含 `..`，
    /// 但 `Path::join` 遇到 prefix 会**整段替换**根目录，从而写出根外。
    #[tokio::test]
    #[cfg(windows)]
    async fn test_validate_path_within_root_rejects_drive_relative() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let result = validate_path_within_root("C:nonexistent_sinocode_probe.txt", root).await;
        assert!(
            result.is_err(),
            "盘符相对路径逃逸出项目根目录: {:?}",
            result.ok()
        );
    }

    /// TC-2.5: 正常子目录路径应通过
    #[tokio::test]
    async fn test_validate_path_within_root_subdir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        std::fs::create_dir_all(root.join("subdir/nested")).unwrap();
        std::fs::write(root.join("subdir/nested/file.txt"), "content").unwrap();

        let result = validate_path_within_root("subdir/nested/file.txt", root).await;
        assert!(result.is_ok(), "子目录路径应通过: {:?}", result.err());
    }

    /// 请求里的 depth 必须被钳制：超大 depth 不得让递归突破 `MAX_TREE_DEPTH`，
    /// 否则同步线程栈溢出会 abort 整个 server。
    #[test]
    fn build_file_tree_clamps_excessive_depth() {
        let tmp = tempfile::tempdir().unwrap();
        let mut dir = tmp.path().to_path_buf();
        for i in 0..(MAX_TREE_DEPTH + 4) {
            dir = dir.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&dir).unwrap();

        let tree = build_file_tree(tmp.path(), usize::MAX, 0).unwrap();

        // 节点层数 = 根 + 每层子目录；`current_depth < max_depth` 最多展开
        // max_depth 层，因此总层数上界为 MAX_TREE_DEPTH + 1。
        fn depth_of(node: &FileTreeNode) -> usize {
            1 + node.children.iter().map(depth_of).max().unwrap_or(0)
        }
        assert!(
            depth_of(&tree) <= MAX_TREE_DEPTH + 1,
            "depth 未钳制，实际层数 {}",
            depth_of(&tree)
        );
        // 建了 MAX_TREE_DEPTH + 4 层：未钳制时应为 MAX_TREE_DEPTH + 5，钳制后必须更浅。
        assert!(depth_of(&tree) < MAX_TREE_DEPTH + 5);
    }

    /// 指向目录的符号链接不得被文件树跟随（根外结构泄漏 + 链接环重复遍历）。
    #[cfg(unix)]
    #[test]
    fn build_file_tree_skips_symlinked_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();

        let tree = build_file_tree(&root, 3, 0).unwrap();
        let names: Vec<&str> = tree.children.iter().map(|c| c.name.as_str()).collect();
        assert!(!names.contains(&"link"), "符号链接目录被跟随: {names:?}");
    }
}
