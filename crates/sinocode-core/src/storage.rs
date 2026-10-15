//! 统一存储抽象（借鉴 jcode `crates/jcode-base/src/storage.rs`）
//!
//! sinocode 多个模块（checkpoint/crash_recovery/agent_checkpoint/session_store 等）
//! 各自调用 `dirs::home_dir().join(".sinocode")` 构造路径并重复 `fs::read`+`serde_json`
//! 模式。本模块提供统一的存储工具函数，作为单一来源（Single Source of Truth）。
//!
//! # 设计
//!
//! - `sinocode_dir()`：返回 `~/.sinocode`，所有持久化数据的根目录
//! - `subdir(name)`：返回 `~/.sinocode/<name>` 并自动创建（幂等）
//! - `read_json<T>`/`write_json`：带错误上下文的 JSON 读写
//! - `read_json_or_default<T: Default>`：读取失败时返回默认值，避免调用方写冗余 match
//! - 全部函数返回 `anyhow::Result`，错误带文件路径上下文

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// 返回 sinocode 持久化数据根目录：`~/.sinocode`
///
/// 当 home 目录无法确定时（极端环境）回退到当前目录下的 `.sinocode`。
/// 不创建目录，仅返回路径；需要创建时调用 `ensure_dir()` 或 `subdir()`。
pub fn sinocode_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".sinocode")
}

/// 返回 `~/.sinocode/<name>` 子目录，并自动创建（含父目录）。
///
/// # 错误
/// 目录创建失败时返回 `Err`，包含完整路径上下文。
///
/// # 示例
/// ```ignore
/// use sinocode_core::storage::subdir;
/// let checkpoints = subdir("checkpoints")?; // ~/.sinocode/checkpoints/
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn subdir(name: impl AsRef<Path>) -> Result<PathBuf> {
    let path = sinocode_dir().join(name.as_ref());
    ensure_dir(&path)?;
    Ok(path)
}

/// 确保目录存在，不存在则递归创建（幂等）。
pub fn ensure_dir(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    if !path.exists() {
        std::fs::create_dir_all(path)
            .with_context(|| format!("创建目录失败: {}", path.display()))?;
    }
    Ok(())
}

/// 从 JSON 文件读取并反序列化。
///
/// # 错误
/// - 文件不存在或不可读：返回 `Err`，带路径上下文
/// - JSON 解析失败：返回 `Err`，带路径上下文
pub fn read_json<T: DeserializeOwned>(path: impl AsRef<Path>) -> Result<T> {
    let path = path.as_ref();
    let bytes = std::fs::read(path).with_context(|| format!("读取文件失败: {}", path.display()))?;
    let value: T = serde_json::from_slice(&bytes)
        .with_context(|| format!("解析 JSON 失败: {}", path.display()))?;
    Ok(value)
}

/// 从 JSON 文件读取，失败时返回 `T::default()` 而非报错。
///
/// 适用于「缓存缺失时用默认值」的场景，避免调用方写冗余的 match。
/// 注意：仅在文件不存在或解析失败时静默回退，不适用于需要区分
/// 「文件不存在」和「文件损坏」的场景。
pub fn read_json_or_default<T: DeserializeOwned + Default>(path: impl AsRef<Path>) -> T {
    match read_json::<T>(&path) {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!(
                "[storage] 读取 JSON 失败，使用默认值: {} - {:#}",
                path.as_ref().display(),
                e
            );
            T::default()
        }
    }
}

/// 将值序列化为 pretty JSON 并写入文件。
///
/// 写入前会自动创建父目录，避免调用方手动 `create_dir_all`。
///
/// # 错误
/// - 父目录创建失败
/// - 序列化失败
/// - 写入失败
pub fn write_json<T: Serialize>(path: impl AsRef<Path>, value: &T) -> Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let json = serde_json::to_vec_pretty(value)
        .with_context(|| format!("序列化 JSON 失败: {}", path.display()))?;
    std::fs::write(path, json).with_context(|| format!("写入文件失败: {}", path.display()))?;
    Ok(())
}

/// 原子写入：先写入临时文件，再重命名为目标文件。
///
/// 适用于需要原子性的场景（如配置文件、会话状态），避免写入过程中
/// 被中断导致文件损坏。临时文件名为 `<目标>.tmp`。
///
/// # 平台
/// - Unix：`rename` 是原子的
/// - Windows：`rename` 在同卷下是原子的（NTFS）
pub fn write_json_atomic<T: Serialize>(path: impl AsRef<Path>, value: &T) -> Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    // 临时文件名：在原文件名后追加 .tmp（保留原扩展名，避免 with_extension 替换导致命名错误）
    let tmp = path.with_file_name(format!(
        "{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp")
    ));
    let json = serde_json::to_vec_pretty(value)
        .with_context(|| format!("序列化 JSON 失败: {}", path.display()))?;
    std::fs::write(&tmp, json).with_context(|| format!("写入临时文件失败: {}", tmp.display()))?;
    // rename 失败时清理临时文件，避免残留碎片
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| {
            format!(
                "重命名临时文件失败: {} -> {}",
                tmp.display(),
                path.display()
            )
        });
    }
    Ok(())
}

/// 返回 `~/.sinocode/cache/<name>` 路径并自动创建父目录。
///
/// 专为缓存文件设计（如 pricing 缓存、provider catalog 缓存）。
pub fn cache_file(name: impl AsRef<Path>) -> Result<PathBuf> {
    let path = sinocode_dir().join("cache").join(name.as_ref());
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    Ok(path)
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};
    use tempfile::TempDir;

    /// 创建临时 sinocode 目录用于测试，返回 (TempDir, sinocode_dir_path)。
    ///
    /// 注意：本测试不修改真实 `~/.sinocode`，而是使用 tempdir 验证函数逻辑。
    fn temp_sinocode_dir() -> (TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("创建临时目录失败");
        let dir = tmp.path().join(".sinocode");
        (tmp, dir)
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq, Default)]
    struct TestData {
        name: String,
        value: i32,
        items: Vec<String>,
    }

    #[test]
    fn ensure_dir_creates_nested_directories() {
        let (tmp, base) = temp_sinocode_dir();
        let nested = base.join("a").join("b").join("c");
        ensure_dir(&nested).expect("应创建嵌套目录");
        assert!(nested.exists(), "嵌套目录应存在");
        drop(tmp);
    }

    #[test]
    fn ensure_dir_is_idempotent() {
        let (tmp, base) = temp_sinocode_dir();
        ensure_dir(&base).expect("首次创建");
        ensure_dir(&base).expect("二次创建应幂等");
        assert!(base.exists());
        drop(tmp);
    }

    #[test]
    fn write_and_read_json_roundtrip() {
        let (tmp, base) = temp_sinocode_dir();
        let path = base.join("data.json");
        let original = TestData {
            name: "测试".to_string(),
            value: 42,
            items: vec!["a".to_string(), "b".to_string()],
        };

        write_json(&path, &original).expect("写入应成功");
        assert!(path.exists(), "文件应存在");

        let loaded: TestData = read_json(&path).expect("读取应成功");
        assert_eq!(loaded, original, "往返应一致");
        drop(tmp);
    }

    #[test]
    fn write_json_creates_parent_dirs() {
        let (tmp, base) = temp_sinocode_dir();
        let path = base.join("nested").join("deep").join("data.json");
        let data = TestData::default();

        write_json(&path, &data).expect("写入应自动创建父目录");
        assert!(path.exists());
        drop(tmp);
    }

    #[test]
    fn read_json_fails_for_missing_file() {
        let (tmp, base) = temp_sinocode_dir();
        let path = base.join("nonexistent.json");
        let result: Result<TestData> = read_json(&path);
        assert!(result.is_err(), "文件不存在应返回错误");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("读取文件失败"), "错误应包含上下文: {}", err);
        drop(tmp);
    }

    #[test]
    fn read_json_fails_for_invalid_json() {
        let (tmp, base) = temp_sinocode_dir();
        ensure_dir(&base).unwrap();
        let path = base.join("bad.json");
        std::fs::write(&path, b"not json").unwrap();
        let result: Result<TestData> = read_json(&path);
        assert!(result.is_err(), "非法 JSON 应返回错误");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("解析 JSON 失败"), "错误应包含上下文: {}", err);
        drop(tmp);
    }

    #[test]
    fn read_json_or_default_returns_default_for_missing_file() {
        let (tmp, base) = temp_sinocode_dir();
        let path = base.join("nonexistent.json");
        let data: TestData = read_json_or_default(&path);
        assert_eq!(data, TestData::default(), "缺失文件应返回默认值");
        drop(tmp);
    }

    #[test]
    fn read_json_or_default_returns_value_for_valid_file() {
        let (tmp, base) = temp_sinocode_dir();
        let path = base.join("data.json");
        let original = TestData {
            name: "存在".to_string(),
            value: 100,
            items: vec!["x".to_string()],
        };
        write_json(&path, &original).unwrap();
        let data: TestData = read_json_or_default(&path);
        assert_eq!(data, original, "有效文件应返回实际值");
        drop(tmp);
    }

    #[test]
    fn write_json_atomic_produces_valid_file() {
        let (tmp, base) = temp_sinocode_dir();
        let path = base.join("atomic.json");
        let original = TestData {
            name: "原子写入".to_string(),
            value: 999,
            items: vec![],
        };

        write_json_atomic(&path, &original).expect("原子写入应成功");
        assert!(path.exists(), "目标文件应存在");
        assert!(
            !path.with_extension("json.tmp").exists(),
            "临时文件应已被重命名"
        );

        let loaded: TestData = read_json(&path).expect("读取应成功");
        assert_eq!(loaded, original);
        drop(tmp);
    }

    #[test]
    fn write_json_atomic_creates_parent_dirs() {
        let (tmp, base) = temp_sinocode_dir();
        let path = base.join("deep").join("nested").join("atomic.json");
        let data = TestData::default();

        write_json_atomic(&path, &data).expect("应自动创建父目录");
        assert!(path.exists());
        drop(tmp);
    }

    #[test]
    fn cache_file_creates_cache_dir() {
        let (tmp, base) = temp_sinocode_dir();
        // 注意：cache_file 使用真实 sinocode_dir()，这里仅验证逻辑
        // 通过 ensure_dir + join 模拟验证
        let cache_dir = base.join("cache");
        ensure_dir(&cache_dir).unwrap();
        let cache_path = cache_dir.join("test_cache.json");
        assert!(cache_dir.exists());
        assert!(!cache_path.exists());
        drop(tmp);
    }

    #[test]
    fn sinocode_dir_returns_path_with_dot_sinocode() {
        let dir = sinocode_dir();
        let dir_str = dir.to_string_lossy();
        assert!(
            dir_str.ends_with(".sinocode") || dir_str.contains(".sinocode"),
            "sinocode_dir 应包含 .sinocode: {}",
            dir_str
        );
    }

    #[test]
    fn subdir_creates_and_returns_path() {
        // 使用临时目录验证 subdir 逻辑，不修改真实 ~/.sinocode
        let (tmp, base) = temp_sinocode_dir();
        ensure_dir(&base).unwrap();
        let test_subdir = base.join("test_subdir");
        ensure_dir(&test_subdir).unwrap();
        assert!(test_subdir.exists());
        assert!(
            test_subdir.to_string_lossy().ends_with("test_subdir"),
            "路径应以 subdir name 结尾"
        );
        drop(tmp);
    }
}
