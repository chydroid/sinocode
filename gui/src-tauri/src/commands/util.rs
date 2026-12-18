// =============================================================================
// 命令层共享工具（项目根解析 / 路径安全校验）
// =============================================================================

use crate::AppState;

/// 获取当前项目根目录（**项目切换的权威来源**）
///
/// # 为什么读 `state.project_root` 而不是 `config.general.project_root`
///
/// 此前本函数读 `config.general.project_root`，但那**不是**权威值：
///
/// - `state.project_root` 在 `set_config("project_root")`（切项目）与
///   `init_second_instance`（启动）两处写入，是 executor / agent 实际使用的工作目录；
/// - `config.general.project_root` 只在 `set_config("project_root")` 里写，
///   且是**持久化**字段 —— 它记着「上一次成功打开的项目」。
///
/// 二者会分叉的典型场景（v1.0.426 实测）：
/// 用户切到 `E:\develop\csip-php` 干活，会话正常；但 `config.general.project_root`
/// 仍停留在 `E:\develop\daka`。此时 Editor 收到工具的
/// `tool_call_finished` 事件后调 `read_file` 回读改动内容做diff 预览，
/// 却拿 `daka` 当根去校验 `csip-php` 下的文件 → 必然报
/// 「路径逃逸了项目根目录（安全限制）」。
///
/// 该报错**与权限无关**（用户即便把权限设为「全权」也照样出现），
/// 因为它压根不是权限判定，而是「用错了根目录」的安全校验。
///
/// 现在统一以 `state.project_root` 为准：它才是工具真正能访问的根。
///
/// 占位值（空串 / `.` / `./`，即本窗口还没打开项目）映射为 `.`，**不再**回退
/// `config.general.project_root`：那是跨进程共享的持久化字段，另一个窗口打开项目
/// 会把它写盘、本窗口热重载又会把新值灌进 `state.config`，回退等于把「没打开项目
/// 的窗口」悄悄指到别人的项目上（2026-12-18 跨窗口串根事故，口径见
/// [`crate::state::window_working_root`]）。
pub(crate) async fn get_project_root(state: &AppState) -> String {
    let root = state.project_root.read().await.clone();
    crate::state::window_working_root(&root)
}

/// 将前端传入的文件路径规范化为相对 project_root 的正斜杠路径，
/// 与 session_changes 记录（extract_affected_files 规范化）的 key 对齐。
/// 兼容绝对路径 / 反斜杠，避免 remove/find 因路径格式不一致而失败。
pub(crate) fn normalize_session_change_path(file_path: &str, project_root: &str) -> String {
    let p = std::path::Path::new(file_path);
    if p.is_absolute() {
        p.strip_prefix(project_root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    } else {
        file_path.replace('\\', "/")
    }
}

/// 校验路径在项目根目录内，防止路径遍历和符号链接逃逸
///
/// 返回 canonicalized 后的绝对路径。若路径不在项目根目录内则返回 Err。
/// `must_exist`: true=路径必须存在（读/删除），false=允许不存在（写入/创建）
pub(crate) async fn validate_path_within_root(
    path: &str,
    project_root: &str,
    must_exist: bool,
) -> Result<std::path::PathBuf, String> {
    let root_canonical = tokio::fs::canonicalize(project_root)
        .await
        .map_err(|e| format!("无法解析项目根目录: {}", e))?;

    let target = std::path::Path::new(path);

    // 拒绝包含 .. 组件的路径（防路径遍历）
    for component in target.components() {
        if let std::path::Component::ParentDir = component {
            return Err(format!("路径包含 '..' 组件，疑似路径遍历: {}", path));
        }
    }

    // 绝对路径：canonicalize 后检查是否在项目根目录内
    if target.is_absolute() {
        if must_exist {
            let target_canonical = tokio::fs::canonicalize(target)
                .await
                .map_err(|e| format!("路径不存在或无法访问: {}", e))?;
            if !target_canonical.starts_with(&root_canonical) {
                return Err(format!("路径 '{}' 逃逸了项目根目录（安全限制）", path));
            }
            Ok(target_canonical)
        } else {
            // 写入操作：canonicalize 父目录
            let parent = target.parent().unwrap_or(&root_canonical);
            let parent_canonical = tokio::fs::canonicalize(parent)
                .await
                .map_err(|e| format!("父目录不存在或无法访问: {}", e))?;
            if !parent_canonical.starts_with(&root_canonical) {
                return Err(format!(
                    "路径 '{}' 的父目录逃逸了项目根目录（安全限制）",
                    path
                ));
            }
            let resolved = parent_canonical.join(
                target
                    .file_name()
                    .ok_or_else(|| format!("无效的文件名: {}", path))?,
            );
            guard_write_target(resolved, &root_canonical, path).await
        }
    } else {
        // 相对路径：基于 project_root 解析
        let target_abs = root_canonical.join(target);

        if must_exist {
            let target_canonical = tokio::fs::canonicalize(&target_abs)
                .await
                .map_err(|e| format!("路径不存在或无法访问: {}", e))?;
            if !target_canonical.starts_with(&root_canonical) {
                return Err(format!("路径 '{}' 逃逸了项目根目录（安全限制）", path));
            }
            Ok(target_canonical)
        } else {
            let parent = target_abs.parent().unwrap_or(&root_canonical);
            let parent_canonical = tokio::fs::canonicalize(parent)
                .await
                .map_err(|e| format!("父目录不存在或无法访问: {}", e))?;
            if !parent_canonical.starts_with(&root_canonical) {
                return Err(format!(
                    "路径 '{}' 的父目录逃逸了项目根目录（安全限制）",
                    path
                ));
            }
            let resolved = parent_canonical.join(
                target_abs
                    .file_name()
                    .ok_or_else(|| format!("无效的文件名: {}", path))?,
            );
            guard_write_target(resolved, &root_canonical, path).await
        }
    }
}

/// 写入操作的最终落点校验：目标已存在时（含符号链接），其真实路径也必须在
/// 项目根内。
///
/// 只 canonicalize 父目录时，根内一个指向根外的符号链接会让随后的写/创建
/// 沿链接落到根外（`validate_path_within_root(..., must_exist=false)` 的洞）。
/// 目标不存在（新建）时 `canonicalize` 返回 Err，跳过即可（父目录已验证）。
async fn guard_write_target(
    resolved: std::path::PathBuf,
    root_canonical: &std::path::Path,
    path: &str,
) -> Result<std::path::PathBuf, String> {
    if let Ok(real) = tokio::fs::canonicalize(&resolved).await {
        if !real.starts_with(root_canonical) {
            return Err(format!(
                "路径 '{}' 经由符号链接逃逸了项目根目录（安全限制）",
                path
            ));
        }
    }
    Ok(resolved)
}

/// 重命名源路径校验：canonicalize 父目录并校验在根内，但**保留最后一段不解析**
/// （不跟随符号链接），使 `rename` 作用于链接本身而非其目标。
///
/// `validate_path_within_root(..., must_exist=true)` 的全量 canonicalize 会把符号
/// 链接解析成目标真实路径，导致 rename 移走目标实体（fs-5）。源须存在（链接本身
/// 也算存在，用 `symlink_metadata` 判定，不跟随链接）。
pub(crate) async fn validate_rename_source(
    path: &str,
    project_root: &str,
) -> Result<std::path::PathBuf, String> {
    let root_canonical = tokio::fs::canonicalize(project_root)
        .await
        .map_err(|e| format!("无法解析项目根目录: {}", e))?;
    let target = std::path::Path::new(path);
    for component in target.components() {
        if let std::path::Component::ParentDir = component {
            return Err(format!("路径包含 '..' 组件，疑似路径遍历: {}", path));
        }
    }
    let target_abs = if target.is_absolute() {
        target.to_path_buf()
    } else {
        root_canonical.join(target)
    };
    let parent = target_abs.parent().unwrap_or(&root_canonical);
    let parent_canonical = tokio::fs::canonicalize(parent)
        .await
        .map_err(|e| format!("父目录不存在或无法访问: {}", e))?;
    if !parent_canonical.starts_with(&root_canonical) {
        return Err(format!(
            "路径 '{}' 的父目录逃逸了项目根目录（安全限制）",
            path
        ));
    }
    let resolved = parent_canonical.join(
        target_abs
            .file_name()
            .ok_or_else(|| format!("无效的文件名: {}", path))?,
    );
    // symlink_metadata 不跟随链接：链接本身也算存在；不存在则报错。
    tokio::fs::symlink_metadata(&resolved)
        .await
        .map_err(|e| format!("路径不存在或无法访问: {}", e))?;
    Ok(resolved)
}

#[cfg(test)]
mod rename_source_tests {
    use super::validate_rename_source;
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sinocode-rename-src-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建测试目录");
        dir
    }

    #[tokio::test]
    async fn rejects_parent_dir_traversal() {
        let root = temp_root("traversal");
        let err = validate_rename_source("../escape.txt", root.to_str().unwrap())
            .await
            .unwrap_err();
        assert!(err.contains(".."), "应拒绝 '..' 遍历: {err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn rejects_out_of_root_source() {
        let root = temp_root("outroot");
        let outside =
            std::env::temp_dir().join(format!("sinocode-rename-outside-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("f.txt"), "x").unwrap();
        let err = validate_rename_source(
            outside.join("f.txt").to_str().unwrap(),
            root.to_str().unwrap(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("逃逸"), "应拒绝根外源: {err}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[tokio::test]
    async fn rejects_nonexistent_source() {
        let root = temp_root("missing");
        let err = validate_rename_source("nope.txt", root.to_str().unwrap())
            .await
            .unwrap_err();
        assert!(err.contains("不存在"), "不存在的源应报错: {err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// fs-5：rename 源必须保留链接本身（最后一段不解析），否则 rename 会移走
    /// 目标实体。Windows 建符号链接需特权，失败则跳过（Linux CI 会真实执行）。
    #[tokio::test]
    async fn preserves_symlink_itself_not_target() {
        let root = temp_root("symlink");
        std::fs::write(root.join("target.txt"), "real").unwrap();
        let link = root.join("link.txt");
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(root.join("target.txt"), &link);
        #[cfg(not(windows))]
        let created = std::os::unix::fs::symlink(root.join("target.txt"), &link);
        if created.is_err() {
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let got = validate_rename_source("link.txt", root.to_str().unwrap())
            .await
            .expect("链接本身应通过校验");
        assert_eq!(got.file_name().unwrap(), "link.txt", "不应解析成目标文件名");
        assert!(
            std::fs::symlink_metadata(&got)
                .unwrap()
                .file_type()
                .is_symlink(),
            "返回路径应仍是符号链接本身"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
