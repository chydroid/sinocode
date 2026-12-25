// =============================================================================
// Tauri Commands - 文件系统
// =============================================================================

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::commands::util::{get_project_root, validate_path_within_root, validate_rename_source};
use crate::dto::*;
use crate::state::PreviewServerHandle;
use crate::{decode_file_content, encode_gui_write_bytes, AppState};

/// 列出目录内容
#[tauri::command]
pub(crate) async fn list_directory(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<Vec<FileEntry>, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let mut entries = Vec::new();
    let ignore_dirs = [
        ".git",
        "node_modules",
        "target",
        "__pycache__",
        ".vs",
        "dist",
    ];

    let mut read_dir = tokio::fs::read_dir(&validated)
        .await
        .map_err(|e| format!("读取目录失败: {}", e))?;

    while let Some(entry) = read_dir.next_entry().await.map_err(|e| e.to_string())? {
        let name = entry.file_name().to_string_lossy().to_string();
        if ignore_dirs.contains(&name.as_str()) {
            continue;
        }

        let entry_path = entry.path().to_string_lossy().to_string();
        let metadata = entry.metadata().await.map_err(|e| e.to_string())?;
        let is_dir = metadata.is_dir();
        let size = if is_dir { None } else { Some(metadata.len()) };

        entries.push(FileEntry {
            name,
            path: entry_path,
            is_dir,
            children: None,
            size,
        });
    }

    // 目录优先，然后按名称排序
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(entries)
}

/// 列出文件（兼容旧前端接口）
#[tauri::command]
pub(crate) async fn list_files(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<Vec<FileEntry>, String> {
    // 复用 list_directory 实现
    list_directory(state, path).await
}

/// 列出项目所有文件（相对路径），用于 @file 引用补全
///
/// 递归扫描项目根目录，跳过构建产物和依赖目录，
/// 返回相对路径列表（使用 / 分隔符），最多 1000 个文件。
#[tauri::command]
pub(crate) async fn list_project_files(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ProjectFile>, String> {
    let root_str = get_project_root(&state).await;
    let root = std::path::PathBuf::from(&root_str);

    let files = tokio::task::spawn_blocking(move || -> Vec<ProjectFile> {
        let mut results = Vec::new();
        walk_project_files(&root, &root, &mut results, 1000);
        results
    })
    .await
    .map_err(|e| format!("列出项目文件失败: {}", e))?;

    Ok(files)
}

/// 递归收集项目文件，跳过忽略目录
pub(crate) fn walk_project_files(
    base: &std::path::Path,
    dir: &std::path::Path,
    results: &mut Vec<ProjectFile>,
    max: usize,
) {
    if results.len() >= max {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let ignored = [
        "target",
        "node_modules",
        ".git",
        "dist",
        "__pycache__",
        ".venv",
        "venv",
        "env",
        ".tox",
        ".cache",
        "coverage",
        ".next",
        ".nuxt",
        "out",
        "vendor",
        ".idea",
        ".vscode",
        ".sinocode",
    ];
    for entry in entries.flatten() {
        if results.len() >= max {
            return;
        }
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') || ignored.contains(&name) {
            continue;
        }
        // DirEntry::file_type 不跟随符号链接（path.is_dir() 会）：符号链接环可致
        // 无限递归/栈溢出，指向根外的链接会把外部文件泄露进列表（fs-3）。
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            walk_project_files(base, &path, results, max);
        } else if ft.is_file() {
            if let Ok(rel) = path.strip_prefix(base) {
                results.push(ProjectFile {
                    path: rel.to_string_lossy().replace('\\', "/"),
                    name: name.to_string(),
                });
            }
        }
    }
}

#[tauri::command]
pub(crate) async fn read_file_content(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;

    // M16 修复：IPC 消息大小限制，避免大文件传输导致前端 OOM 或 Tauri IPC 失败
    // Tauri IPC 默认对大消息有传输限制，超过 5MB 的文件应通过分片或外部编辑器打开
    const MAX_IPC_FILE_SIZE: u64 = 5 * 1024 * 1024; // 5 MB
    let metadata = tokio::fs::metadata(&validated)
        .await
        .map_err(|e| format!("读取文件元数据失败: {}", e))?;
    if metadata.len() > MAX_IPC_FILE_SIZE {
        return Err(format!(
            "文件过大（{} MB），超过 IPC 传输上限 5 MB。请使用外部编辑器打开，或通过 offset/limit 参数分片读取。",
            metadata.len() / 1024 / 1024
        ));
    }

    tokio::fs::read(&validated)
        .await
        .map(|bytes| decode_file_content(&bytes))
        .map_err(|e| format!("读取文件失败: {}", e))
}

/// 读取文件（兼容旧前端接口）
#[tauri::command]
pub(crate) async fn read_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<String, String> {
    read_file_content(state, path).await
}

/// R21: 启动 HTML 文件预览临时 http 服务器，返回服务根地址
///
/// 绑定 127.0.0.1 随机端口，服务该 HTML 文件所在目录，使 iframe 内相对引用的
/// CSS/JS/图片 可正常加载（直接渲染 file:// 或 srcDoc 时这些 JS 无法工作）。
/// 前端用返回地址拼接 `/{encodeURIComponent(文件名)}` 作为 iframe 的 src。
#[tauri::command]
pub(crate) async fn start_preview_server(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<String, String> {
    // 先停止旧预览服务器，避免重复启动占用端口
    stop_preview_server_inner(&state).await;

    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let metadata = tokio::fs::metadata(&validated)
        .await
        .map_err(|e| format!("预览文件不存在或不可读: {}", e))?;
    if !metadata.is_file() {
        return Err(format!(
            "仅支持预览文件，给定路径不是文件: {}",
            validated.display()
        ));
    }
    let fext = validated
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if fext != "html" && fext != "htm" {
        return Err(format!("仅支持预览 .html/.htm 文件，实际为 .{}", fext));
    }

    let file_name = validated
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| "无法解析预览文件名".to_string())?;
    let server_root = validated
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("绑定预览服务器端口失败: {}", e))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("获取预览端口失败: {}", e))?
        .port();

    // 仅服务该 html 所在目录；fallback 到该目录，相对资源可正确加载
    let serve_dir =
        tower_http::services::ServeDir::new(&server_root).append_index_html_on_directories(true);
    let app = axum::Router::new().fallback_service(serve_dir);
    let task = tauri::async_runtime::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("HTML 预览服务器退出异常: {}", e);
        }
    });

    let mut guard = state.preview_server.lock().await;
    if let Some(prev) = guard.take() {
        prev.task.abort();
    }
    *guard = Some(PreviewServerHandle { task });

    tracing::info!(
        "已启动 HTML 预览服务器: http://127.0.0.1:{}/{} (root={})",
        port,
        file_name,
        server_root.display()
    );
    Ok(format!("http://127.0.0.1:{}", port))
}

/// R21: 停止 HTML 文件预览临时 http 服务器（关闭预览/切换标签时调用）
#[tauri::command]
pub(crate) async fn stop_preview_server(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    stop_preview_server_inner(&state).await;
    Ok(())
}

pub(crate) async fn stop_preview_server_inner(state: &AppState) {
    if let Some(handle) = state.preview_server.lock().await.take() {
        handle.task.abort();
    }
}

/// 写入文件
#[tauri::command]
pub(crate) async fn write_file_content(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    content: String,
) -> Result<(), String> {
    // M16 修复：IPC 写入大小限制，避免前端误传超大内容
    const MAX_IPC_WRITE_SIZE: usize = 10 * 1024 * 1024; // 10 MB
    if content.len() > MAX_IPC_WRITE_SIZE {
        return Err(format!(
            "写入内容过大（{} MB），超过 IPC 写入上限 10 MB。请使用外部编辑器或分片写入。",
            content.len() / 1024 / 1024
        ));
    }

    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, false).await?;
    if let Some(parent) = validated.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建目录失败: {}", e))?;
    }
    // 覆盖同名已有文件是 write_file 的合法语义（Editor 保存既有文件、
    // IPC 直写都走这里）：「新建不覆盖」的守卫只在调用方语义是「新建」时
    // 由前端 FileTree 的 list_files 查重实现，不能在后端一刀切，否则保存
    // 已存在的文件会被误拒。
    // 编码往返一致（H2）：读侧 `decode_file_content` 支持 UTF-8 BOM / UTF-16 /
    // GBK 等，写回必须按磁盘原编码重编码。此前直接写 UTF-8 字符串，GBK 的
    // .bat/.cmd、UTF-16 的 .ps1、带 BOM 文件在 GUI 一保存就被静默转成
    // UTF-8 无 BOM——原编辑器/解释器再按原编码打开就是乱码。
    let original = tokio::fs::read(&validated).await.ok();
    let bytes = encode_gui_write_bytes(original.as_deref(), &content, &validated)?;
    tokio::fs::write(&validated, &bytes)
        .await
        .map_err(|e| format!("写入文件失败: {}", e))
}

/// 写入文件（兼容旧前端接口）
#[tauri::command]
pub(crate) async fn write_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    content: String,
) -> Result<(), String> {
    write_file_content(state, path, content).await
}

// =============================================================================
// 项目提示词（项目根本地覆盖文件）
// =============================================================================

/// 项目提示词默认写入的文件名。
///
/// 选本地覆盖文件而不是 `SINOCODE.md`：后者在 `AGENTS.md` 存在时不会生效，
/// 而本地覆盖会作为最具体的指令来源追加，且只从当前项目根加载。
pub(crate) const PROJECT_PROMPT_FALLBACK_FILE: &str = "SINOCODE.local.md";
/// 与 core `context::instructions` 的本地覆盖候选同序。
const PROJECT_PROMPT_CANDIDATES: &[&str] =
    &["SINOCODE.local.md", "AGENTS.local.md", "CLAUDE.local.md"];
/// 与项目指令合并预算一致，避免 UI 写入一份注定被裁剪的提示词。
const MAX_PROJECT_PROMPT_BYTES: usize = 64 * 1024;

/// 解析项目提示词目标文件：优先编辑已存在的本地覆盖文件，否则新建默认文件。
pub(crate) fn resolve_project_prompt_path(root: &Path) -> PathBuf {
    PROJECT_PROMPT_CANDIDATES
        .iter()
        .map(|name| root.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| root.join(PROJECT_PROMPT_FALLBACK_FILE))
}

fn read_project_prompt(root: &Path) -> std::io::Result<ProjectPrompt> {
    let path = resolve_project_prompt_path(root);
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let display_path = path.to_string_lossy().into_owned();
    match std::fs::read(&path) {
        Ok(bytes) => Ok(ProjectPrompt {
            file_name,
            path: display_path,
            content: decode_file_content(&bytes),
            exists: true,
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ProjectPrompt {
            file_name,
            path: display_path,
            content: String::new(),
            exists: false,
        }),
        Err(e) => Err(e),
    }
}

/// 写入项目提示词；内容为空白时删除文件（空白文件会占住本地覆盖候选位）。
fn write_project_prompt(root: &Path, content: &str) -> std::io::Result<PathBuf> {
    let path = resolve_project_prompt_path(root);
    if content.trim().is_empty() {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    } else {
        // 与 write_file_content 同口径：覆盖既有本地覆盖文件时保留原编码/BOM。
        let original = std::fs::read(&path).ok();
        let bytes = encode_gui_write_bytes(original.as_deref(), content, &path)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&path, bytes)?;
    }
    Ok(path)
}

/// 项目提示词需要明确的项目根；"."（未打开项目）写下去会落到应用工作目录。
///
/// 设置页会显式传入当前界面上的项目根，避免 `set_config` 与读盘之间的
/// 状态竞态（刚改完根目录时 AppState 可能还没切换）。
async fn project_prompt_root(state: &AppState, requested: Option<&str>) -> Result<PathBuf, String> {
    let root = match requested.map(str::trim).filter(|r| !r.is_empty()) {
        Some(root) => root.to_string(),
        None => get_project_root(state).await,
    };
    let trimmed = root.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == "./" {
        return Err("请先在项目设置中选择项目根目录".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err("项目根目录必须是绝对路径".to_string());
    }
    let meta = tokio::fs::metadata(&path)
        .await
        .map_err(|e| format!("项目根目录不可访问: {e}"))?;
    if !meta.is_dir() {
        return Err(format!("项目根目录不是目录: {}", path.display()));
    }
    Ok(path)
}

/// 读取当前项目的提示词（项目根本地覆盖文件）。
#[tauri::command]
pub(crate) async fn project_prompt_load(
    state: tauri::State<'_, Arc<AppState>>,
    project_root: Option<String>,
) -> Result<ProjectPrompt, String> {
    let root = project_prompt_root(&state, project_root.as_deref()).await?;
    tokio::task::spawn_blocking(move || read_project_prompt(&root))
        .await
        .map_err(|e| format!("读取项目提示词任务失败: {e}"))?
        .map_err(|e| format!("读取项目提示词失败: {e}"))
}

/// 保存当前项目的提示词并让项目上下文缓存立即失效。
///
/// 内容留空（或全空白）会删除提示词文件。
#[tauri::command]
pub(crate) async fn project_prompt_save(
    state: tauri::State<'_, Arc<AppState>>,
    project_root: Option<String>,
    content: String,
) -> Result<ProjectPrompt, String> {
    if content.len() > MAX_PROJECT_PROMPT_BYTES {
        return Err(format!(
            "项目提示词超过 {} KiB 上限",
            MAX_PROJECT_PROMPT_BYTES / 1024
        ));
    }
    let root = project_prompt_root(&state, project_root.as_deref()).await?;
    let write_root = root.clone();
    let saved = tokio::task::spawn_blocking(move || {
        write_project_prompt(&write_root, &content)?;
        read_project_prompt(&write_root)
    })
    .await
    .map_err(|e| format!("保存项目提示词任务失败: {e}"))?
    .map_err(|e| format!("保存项目提示词失败: {e}"))?;

    // 不依赖 mtime 粒度：显式失效，保证下一条消息就加载新提示词。
    sinocode_core::context::invalidate_project_context(&root);
    tracing::info!("项目提示词已保存: {}", saved.path);
    Ok(saved)
}

/// 创建目录（兼容旧前端接口）
///
/// 前端 FileTree 组件使用此命令创建新文件夹。
#[tauri::command]
pub(crate) async fn create_dir(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, false).await?;
    tokio::fs::create_dir_all(&validated)
        .await
        .map_err(|e| format!("创建目录失败: {}", e))
}

/// 删除文件或目录
///
/// 前端 FileTree 组件使用此命令删除文件或文件夹。
#[tauri::command]
pub(crate) async fn delete_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let meta = tokio::fs::metadata(&validated)
        .await
        .map_err(|e| format!("获取文件信息失败: {}", e))?;
    if meta.is_dir() {
        tokio::fs::remove_dir_all(&validated)
            .await
            .map_err(|e| format!("删除目录失败: {}", e))
    } else {
        tokio::fs::remove_file(&validated)
            .await
            .map_err(|e| format!("删除文件失败: {}", e))
    }
}

/// 重命名/移动文件或目录
///
/// R16-DEEP-037: 前端 FileTree 右键菜单使用此命令重命名文件或文件夹。
#[tauri::command]
pub(crate) async fn rename_file(
    state: tauri::State<'_, Arc<AppState>>,
    old_path: String,
    new_path: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    // fs-5：rename 源保留最后一段不解析（不跟随符号链接），使 rename 作用于
    // 链接本身而非其目标；全量 canonicalize 会把目标实体移走。
    let validated_old = validate_rename_source(&old_path, &project_root).await?;
    let validated_new = validate_path_within_root(&new_path, &project_root, false).await?;
    tokio::fs::rename(&validated_old, &validated_new)
        .await
        .map_err(|e| format!("重命名失败: {}", e))
}

/// 复制文件或目录（递归复制目录）
///
/// R16-DEEP-037: 前端 FileTree 右键菜单使用此命令复制文件或文件夹。
#[tauri::command]
pub(crate) async fn copy_entry(
    state: tauri::State<'_, Arc<AppState>>,
    src_path: String,
    dest_path: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let validated_src = validate_path_within_root(&src_path, &project_root, true).await?;
    let validated_dest = validate_path_within_root(&dest_path, &project_root, false).await?;

    let meta = tokio::fs::metadata(&validated_src)
        .await
        .map_err(|e| format!("获取源文件信息失败: {}", e))?;

    if meta.is_dir() {
        // 拒绝把目录复制进自身或子目录：`copy a → a/sub` 会边写边遍历出
        // 新目录，无限递归直到磁盘写满（前端只拦了 src == dest 的相等情形）。
        if validated_dest.starts_with(&validated_src) {
            return Err("不能把目录复制到它自身或子目录内".to_string());
        }
        // 递归复制目录
        tokio::task::spawn_blocking(move || {
            copy_dir_recursive(
                std::path::Path::new(&validated_src),
                std::path::Path::new(&validated_dest),
            )
        })
        .await
        .map_err(|e| format!("复制任务失败: {}", e))?
        .map_err(|e| format!("复制目录失败: {}", e))
    } else {
        tokio::fs::copy(&validated_src, &validated_dest)
            .await
            .map_err(|e| format!("复制文件失败: {}", e))?;
        Ok(())
    }
}

/// 递归复制目录的辅助函数
pub(crate) fn copy_dir_recursive(
    src: &std::path::Path,
    dest: &std::path::Path,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dest_path = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&src_path, &dest_path)?;
        } else {
            std::fs::copy(&src_path, &dest_path)?;
        }
    }
    Ok(())
}

/// 在系统文件资源管理器中打开目录或选中文件
///
/// R16-DEEP-037: 前端 FileTree 右键菜单使用此命令在 Windows 资源管理器中打开。
#[tauri::command]
pub(crate) async fn open_in_explorer(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut cmd = std::process::Command::new("explorer");
        cmd.arg(&validated).creation_flags(CREATE_NO_WINDOW);
        cmd.spawn()
            .map_err(|e| format!("打开资源管理器失败: {}", e))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&validated)
            .spawn()
            .map_err(|e| format!("打开 Finder 失败: {}", e))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&validated)
            .spawn()
            .map_err(|e| format!("打开文件管理器失败: {}", e))?;
        Ok(())
    }
}

/// 使用系统默认关联应用打开文件（Word/Excel/PPT/PDF/图片/压缩包等二进制文档）
///
/// 与 open_in_explorer（在资源管理器中定位文件）不同，本命令把文件交给
/// 系统默认应用打开；若系统无关联应用则返回错误，前端据此提示用户，
/// 避免将二进制内容读入编辑器显示为乱码。
#[tauri::command]
pub(crate) async fn open_path_external(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<(), String> {
    // 与 open_in_explorer 一致：路径必须先通过沙箱校验。
    // 原实现把前端传入的 path 直接拼进 `cmd /c start "" <path>`，命令行走
    // Rust 的转义规则只在含空格时加引号，因此文件名里的 `&`（Windows 合法
    // 文件名字符）会被 cmd.exe 当作命令分隔符执行 —— 属于命令注入。
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;

    #[cfg(target_os = "windows")]
    {
        // 改用 ShellExecuteW：不经过 cmd.exe 解析，路径原样交给 Shell，
        // 从根本上消除引号/特殊字符（& | ^ > < %）注入。
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let to_wide =
            |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
        let file_w = to_wide(&validated.to_string_lossy());
        let open_w = to_wide("open");
        let result = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(open_w.as_ptr()),
                PCWSTR(file_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // 返回值 >= 32 表示成功；否则是 SE_ERR_* 错误码
        let code = result.0 as i32;
        if code >= 32 {
            Ok(())
        } else {
            Err(format!(
                "调用系统默认应用打开失败（错误码 {}，可能没有关联的应用程序）",
                code
            ))
        }
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&validated)
            .spawn()
            .map_err(|e| format!("打开失败（可能没有关联的应用程序）: {}", e))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&validated)
            .spawn()
            .map_err(|e| format!("打开失败（可能没有关联的应用程序）: {}", e))?;
        Ok(())
    }
}

/// 按扩展名推断图片 MIME 类型（用于图片预览 data URL）
pub(crate) fn image_mime_for_path(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

/// 读取图片文件为 data URL（资源管理器中双击图片在 GUI 内正确预览，而非二进制乱码）
#[tauri::command]
pub(crate) async fn read_image_data(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;

    // 图片预览上限：base64 后约膨胀 1.33 倍，避免 IPC 传输过大
    const MAX_IMAGE_SIZE: u64 = 10 * 1024 * 1024; // 10 MB
    let metadata = tokio::fs::metadata(&validated)
        .await
        .map_err(|e| format!("读取图片元数据失败: {}", e))?;
    if metadata.len() > MAX_IMAGE_SIZE {
        return Err(format!(
            "图片过大（{} MB），超过预览上限 10 MB，请使用系统默认应用打开。",
            metadata.len() / 1024 / 1024
        ));
    }

    let bytes = tokio::fs::read(&validated)
        .await
        .map_err(|e| format!("读取图片失败: {}", e))?;
    let mime = image_mime_for_path(&validated).unwrap_or("image/png");
    Ok(format!(
        "data:{};base64,{}",
        mime,
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes)
    ))
}

/// 搜索文件名
///
/// 递归遍历目录树，返回文件名包含指定模式的文件路径列表。
/// 跳过隐藏目录和常见忽略目录（node_modules、target 等）。
#[tauri::command]
pub(crate) async fn search_files(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    pattern: String,
) -> Result<Vec<String>, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let root = validated;
    let pattern_lower = pattern.to_lowercase();

    // 使用 spawn_blocking 将同步 I/O 移到专用线程池，避免阻塞 tokio 运行时
    let results = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        fn walk_dir(dir: &std::path::Path, pattern: &str, results: &mut Vec<String>) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    // file_type 不跟随符号链接，避免链接环与越根遍历（fs-3）。
                    if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        if name.starts_with('.')
                            || name == "node_modules"
                            || name == "target"
                            || name == "__pycache__"
                            || name == "dist"
                            || name == ".git"
                        {
                            continue;
                        }
                        walk_dir(&path, pattern, results);
                    } else if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        if name.to_lowercase().contains(pattern) {
                            results.push(path.to_string_lossy().to_string());
                        }
                    }
                }
            }
        }
        walk_dir(&root, &pattern_lower, &mut results);
        results.truncate(200);
        results
    })
    .await
    .map_err(|e| format!("搜索任务失败: {}", e))?;

    Ok(results)
}

/// fs-4：内容搜索的单文件大小上限。超过则跳过，避免把超大文件整体读入内存
/// 导致 OOM 或长时间占用 spawn_blocking 线程（2 MiB 覆盖绝大多数源码/文本文件）。
const GREP_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// fs-4：判断文件是否超出内容搜索大小上限（元数据不可读时保守跳过）。
fn exceeds_grep_size_limit(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.len() > GREP_MAX_FILE_BYTES)
        .unwrap_or(true)
}

/// 搜索文件内容
///
/// 递归遍历目录树，在文件内容中搜索包含指定模式的行。
/// 返回匹配的文件路径、行号和预览。
#[tauri::command]
pub(crate) async fn grep_content(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    pattern: String,
) -> Result<Vec<GrepResult>, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let root = validated;

    // 使用 spawn_blocking 将同步 I/O 移到专用线程池，避免阻塞 tokio 运行时
    let results = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        fn walk_dir(dir: &std::path::Path, pattern: &str, results: &mut Vec<GrepResult>) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    // file_type 不跟随符号链接，避免链接环与越根遍历（fs-3）。
                    if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        if name.starts_with('.')
                            || name == "node_modules"
                            || name == "target"
                            || name == "__pycache__"
                            || name == "dist"
                            || name == ".git"
                        {
                            continue;
                        }
                        walk_dir(&path, pattern, results);
                    } else if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                        // fs-4：跳过超大文件，避免整文件读入内存致 OOM/卡死。
                        if exceeds_grep_size_limit(&path) {
                            continue;
                        }
                        if let Ok(content) = std::fs::read(&path).map(|b| decode_file_content(&b)) {
                            for (line_num, line) in content.lines().enumerate() {
                                if line.contains(pattern) {
                                    let preview: String = line.trim().chars().take(200).collect();
                                    results.push(GrepResult {
                                        path: path.to_string_lossy().to_string(),
                                        line: line_num + 1,
                                        preview,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        walk_dir(&root, &pattern, &mut results);
        results.truncate(100);
        results
    })
    .await
    .map_err(|e| format!("搜索任务失败: {}", e))?;

    Ok(results)
}

// =============================================================================
// 按需符号搜索（Pi 口径：给模型「探索工具」，不做预建仓库地图）
// =============================================================================
//
// 背景：Pi 实测**没有** code map / repo map 特性（无 /map 命令、无 tree-sitter /
// LSP / 符号索引、无注入系统提示的结构概览），模型靠 ls/find/grep/read 按需探索。
// 本项目 v1.0.455 也刻意撤回了静态 repo_map 注入（前缀缓存击穿 + 快照不可追问）。
//
// 但 GUI 的 `SymbolSearch.tsx` 与 ChatPanel 的 `@symbol:` 补全一直调用
// `search_symbols` —— 后端自 CodeGraph 移除后就不存在了，是两处死桩。
// 这里补一个**按需、无索引、无系统提示注入**的实现：每次查询现场遍历项目
// 源码、按行做轻量定义式识别，返回上限 200 条。刻意不缓存、不写盘、不注入
// prompt，避免重演 v1.0.455 的回归。

/// 单次查询的文件数上限（防大仓库拖垮 UI）
const SYMBOL_MAX_FILES: usize = 2_000;
/// 单文件读取上限（跳过超大生成文件）
const SYMBOL_MAX_FILE_BYTES: u64 = 256 * 1024;
/// 结果条数上限
const SYMBOL_MAX_RESULTS: usize = 200;

/// 常见源码扩展名（其余扩展名跳过，避免二进制/资源文件）
fn is_source_ext(ext: &str) -> bool {
    let ext = ext.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "c"
            | "h"
            | "cpp"
            | "cc"
            | "hpp"
            | "cs"
            | "rb"
            | "php"
            | "swift"
            | "scala"
            | "lua"
            | "sh"
    )
}

/// 从一行源码里识别一个「定义」。返回 (符号名, kind)。
///
/// 只用前缀/子串判定，不引正则、不建 AST：这是按需补全，不是语义索引。
/// 覆盖 Rust / TS-JS / Python / Go / Java-C#-C-C++ 的常见声明形态。
fn parse_definition(line: &str) -> Option<(String, &'static str)> {
    let t = line.trim_start();
    // 逐个剥离修饰符（可叠加，如 `export async function` / `pub unsafe fn`）。
    // 每轮只剥一个前缀，直到没有匹配为止。
    let mut rest = t;
    loop {
        let mut stripped_any = false;
        for prefix in [
            "pub(crate) ",
            "pub(super) ",
            "pub ",
            "export ",
            "default ",
            "async ",
            "static ",
            "unsafe ",
            "extern ",
            "abstract ",
            "final ",
            "override ",
            "virtual ",
            "inline ",
        ] {
            if let Some(stripped) = rest.strip_prefix(prefix) {
                rest = stripped.trim_start();
                stripped_any = true;
                break;
            }
        }
        if !stripped_any {
            break;
        }
    }

    // (前缀, kind) 表：顺序敏感（`function ` 需在 `fn ` 之后，`def ` 需在
    // `default ` 剥离之后）。命中即取声明名，未命中返回 None。
    const DECL_PREFIXES: &[(&str, &str)] = &[
        ("fn ", "function"),
        ("struct ", "struct"),
        ("enum ", "enum"),
        ("trait ", "trait"),
        ("impl ", "impl"),
        ("mod ", "module"),
        ("class ", "class"),
        ("interface ", "interface"),
        ("function ", "function"),
        ("def ", "function"),
        ("func ", "function"),
        ("type ", "type"),
        ("const ", "constant"),
        ("let ", "variable"),
        ("var ", "variable"),
    ];
    let (kind, after) = DECL_PREFIXES
        .iter()
        .find_map(|(prefix, kind)| rest.strip_prefix(*prefix).map(|a| (*kind, a)))?;

    // 取声明名：到第一个非标识符字符为止
    let name: String = after
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if name.is_empty() || name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((name, kind))
}

/// 按需搜索项目里的符号定义（不预建索引、不缓存、不注入系统提示）。
///
/// 参数 `path` 缺省为项目根；`query` 为符号名子串（大小写不敏感）。
/// 同步遍历放在 `spawn_blocking`，避免阻塞 tokio 运行时。
#[tauri::command]
pub(crate) async fn search_symbols(
    state: tauri::State<'_, Arc<AppState>>,
    query: String,
    path: Option<String>,
) -> Result<Vec<SymbolInfo>, String> {
    let project_root = get_project_root(&state).await;
    let root = match path {
        Some(p) => validate_path_within_root(&p, &project_root, true).await?,
        None => std::path::PathBuf::from(&project_root),
    };
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let query_lower = query.to_lowercase();

    let results = tokio::task::spawn_blocking(move || {
        let mut out: Vec<SymbolInfo> = Vec::new();
        let mut files_visited = 0usize;

        fn walk(
            dir: &std::path::Path,
            root: &std::path::Path,
            query: &str,
            out: &mut Vec<SymbolInfo>,
            files_visited: &mut usize,
        ) {
            if out.len() >= SYMBOL_MAX_RESULTS || *files_visited >= SYMBOL_MAX_FILES {
                return;
            }
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                if out.len() >= SYMBOL_MAX_RESULTS || *files_visited >= SYMBOL_MAX_FILES {
                    break;
                }
                let p = entry.path();
                // file_type 不跟随符号链接，避免链接环与越根遍历（fs-3）。
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if name.starts_with('.')
                        || matches!(
                            name,
                            "node_modules" | "target" | "dist" | "build" | "__pycache__" | "vendor"
                        )
                    {
                        continue;
                    }
                    walk(&p, root, query, out, files_visited);
                } else if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    let ext = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if !is_source_ext(&ext) {
                        continue;
                    }
                    if std::fs::metadata(&p)
                        .map(|m| m.len() > SYMBOL_MAX_FILE_BYTES)
                        .unwrap_or(true)
                    {
                        continue;
                    }
                    *files_visited += 1;
                    let Ok(bytes) = std::fs::read(&p) else {
                        continue;
                    };
                    let content = decode_file_content(&bytes);
                    for (idx, line) in content.lines().enumerate() {
                        if let Some((name, kind)) = parse_definition(line) {
                            if !name.to_lowercase().contains(query) {
                                continue;
                            }
                            let rel = p
                                .strip_prefix(root)
                                .unwrap_or(&p)
                                .to_string_lossy()
                                .replace('\\', "/");
                            out.push(SymbolInfo {
                                qualified_name: name.clone(),
                                name,
                                file_path: rel,
                                kind: kind.to_string(),
                                start_line: idx + 1,
                            });
                            if out.len() >= SYMBOL_MAX_RESULTS {
                                break;
                            }
                        }
                    }
                }
            }
        }

        walk(&root, &root, &query_lower, &mut out, &mut files_visited);
        out
    })
    .await
    .map_err(|e| format!("符号搜索任务失败: {}", e))?;

    Ok(results)
}

#[cfg(test)]
mod symbol_search_tests {
    use super::{is_source_ext, parse_definition};

    #[test]
    fn parse_definition_covers_common_languages() {
        let cases: &[(&str, &str, &str)] = &[
            ("pub fn run_loop() {", "run_loop", "function"),
            ("fn helper(x: i32)", "helper", "function"),
            ("pub struct ChatMessage {", "ChatMessage", "struct"),
            ("enum Mode {", "Mode", "enum"),
            ("pub trait Provider {", "Provider", "trait"),
            ("impl Foo for Bar {", "Foo", "impl"),
            ("mod context;", "context", "module"),
            ("export class App extends React.Component", "App", "class"),
            ("interface Props {", "Props", "interface"),
            ("export async function fetchData()", "fetchData", "function"),
            ("def compute(x):", "compute", "function"),
            ("class Handler:", "Handler", "class"),
            ("type Config struct {", "Config", "type"),
            ("const MAX = 10;", "MAX", "constant"),
        ];
        for (line, name, kind) in cases {
            let got = parse_definition(line);
            assert!(got.is_some(), "未识别定义: {line:?}");
            let (got_name, got_kind) = got.unwrap();
            assert_eq!(got_name, *name, "符号名不符: {line:?}");
            assert_eq!(got_kind, *kind, "kind 不符: {line:?}");
        }
    }

    #[test]
    fn parse_definition_rejects_non_definitions() {
        for line in [
            "",
            "let x = compute();",
            "// fn commented_out()",
            "return foo;",
            "123 invalid",
            "    ",
            "println!(\"hello\");",
        ] {
            // `let` 会被识别为 variable，属预期；其余必须拒绝
            if line.trim_start().starts_with("let ") {
                continue;
            }
            assert!(
                parse_definition(line).is_none(),
                "不应把普通语句当定义: {line:?}"
            );
        }
    }

    #[test]
    fn source_ext_filter_is_bounded() {
        assert!(is_source_ext("rs"));
        assert!(is_source_ext("TSX"));
        assert!(is_source_ext("py"));
        assert!(!is_source_ext("png"));
        assert!(!is_source_ext("json"));
        assert!(!is_source_ext("md"));
    }
}

#[cfg(test)]
mod project_prompt_tests {
    use super::{
        read_project_prompt, resolve_project_prompt_path, write_project_prompt,
        PROJECT_PROMPT_FALLBACK_FILE,
    };
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sinocode-project-prompt-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建测试目录");
        dir
    }

    #[test]
    fn defaults_to_sinocode_local_when_absent() {
        let root = temp_root("default");
        assert_eq!(
            resolve_project_prompt_path(&root),
            root.join(PROJECT_PROMPT_FALLBACK_FILE)
        );
        let prompt = read_project_prompt(&root).expect("读取不存在的提示词应返回空值");
        assert!(!prompt.exists);
        assert!(prompt.content.is_empty());
        assert_eq!(prompt.file_name, PROJECT_PROMPT_FALLBACK_FILE);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn edits_existing_local_override_file() {
        let root = temp_root("existing");
        std::fs::write(root.join("CLAUDE.local.md"), "existing").unwrap();
        assert_eq!(
            resolve_project_prompt_path(&root),
            root.join("CLAUDE.local.md")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_and_clear_roundtrip() {
        let root = temp_root("roundtrip");
        let path = write_project_prompt(&root, "# 项目规则\n只在本项目生效").expect("保存提示词");
        assert_eq!(path, root.join(PROJECT_PROMPT_FALLBACK_FILE));

        let prompt = read_project_prompt(&root).expect("读取提示词");
        assert!(prompt.exists);
        assert_eq!(prompt.content, "# 项目规则\n只在本项目生效");

        write_project_prompt(&root, "   \n").expect("空白内容应删除文件");
        let cleared = read_project_prompt(&root).expect("读取已清空提示词");
        assert!(!cleared.exists);
        assert!(!root.join(PROJECT_PROMPT_FALLBACK_FILE).is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn saved_prompt_is_loaded_by_core_instructions() {
        let root = temp_root("core-load");
        write_project_prompt(&root, "PROJECT_PROMPT_MARKER_9F3C").expect("保存提示词");
        let loaded = sinocode_core::load_project_instructions(&root).expect("应加载项目指令");
        assert!(
            loaded.contains("PROJECT_PROMPT_MARKER_9F3C"),
            "保存的项目提示词必须被 core 指令加载器识别: {loaded}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 覆盖既有 GBK 本地覆盖文件时，保存不得把文件静默转成 UTF-8。
    #[test]
    fn overwriting_gbk_prompt_preserves_encoding() {
        let root = temp_root("gbk-prompt");
        let path = root.join(PROJECT_PROMPT_FALLBACK_FILE);
        let (original, _, had_errors) = encoding_rs::GBK.encode("# 项目规则\r\n旧内容\r\n");
        assert!(!had_errors);
        std::fs::write(&path, &original).unwrap();

        write_project_prompt(&root, "# 项目规则\r\n新内容\r\n").expect("保存 GBK 提示词");
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            std::str::from_utf8(&bytes).is_err(),
            "GBK 中文写回不应变成合法 UTF-8（否则已被静默转码）"
        );
        let prompt = read_project_prompt(&root).expect("读取提示词");
        assert_eq!(prompt.content, "# 项目规则\r\n新内容\r\n");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod walk_and_grep_tests {
    use super::{exceeds_grep_size_limit, walk_project_files, GREP_MAX_FILE_BYTES};
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sinocode-walk-grep-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建测试目录");
        dir
    }

    /// fs-3：目录符号链接环不得导致重复/无限遍历（walk 用不跟随链接的 file_type）。
    /// Windows 建符号链接需开发者模式/特权，失败则跳过（Linux CI 会真实执行）。
    #[test]
    fn walk_does_not_follow_dir_symlink_loop() {
        let root = temp_root("loop");
        std::fs::write(root.join("real.txt"), "x").unwrap();
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let link = sub.join("loop");
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_dir(&root, &link);
        #[cfg(not(windows))]
        let created = std::os::unix::fs::symlink(&root, &link);
        if created.is_err() {
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let mut results = Vec::new();
        walk_project_files(&root, &root, &mut results, 1000);
        let real_count = results.iter().filter(|f| f.name == "real.txt").count();
        assert_eq!(real_count, 1, "符号链接环不应导致重复/无限遍历");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// fs-4：超过大小上限的文件必须跳过（稀疏文件，避免真实写 2 MiB）。
    #[test]
    fn grep_skips_oversized_files() {
        let root = temp_root("size");
        let big = root.join("big.txt");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(GREP_MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(exceeds_grep_size_limit(&big), "超限文件应跳过");
        let small = root.join("small.txt");
        std::fs::write(&small, "hello").unwrap();
        assert!(!exceeds_grep_size_limit(&small), "小文件不应跳过");
        let _ = std::fs::remove_dir_all(&root);
    }
}
