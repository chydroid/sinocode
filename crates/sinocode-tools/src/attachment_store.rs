// =============================================================================
// SinoCode Tools - 内容寻址附件仓库（图片卸载的恢复后端）
// =============================================================================
//
// 为什么需要它：
// 图片以 base64 内联进请求。`agent/image_offload.rs` 会把旧图移出请求，
// 但只留一句「原图仍在历史里」并不够——历史一旦被压缩/导出，原图就真的丢了。
// 本仓库在卸载时按内容哈希落盘，占位符带 `attachment_id`，模型可用
// `read_attachment` 工具按 id 取回，形成闭环。
//
// 设计：
// - id = sha256(base64 负载) 的 64 位十六进制；同一张图天然去重；
// - 每张图一个 `<id>.json`：{ media_type, data }；
// - 目录默认 `<data_local>/sinocode/attachments`，可用 `SINOCODE_ATTACHMENTS_DIR` 覆盖；
// - 写入后按文件数做一次轻量保留（默认最多 512 个），避免无限增长。
//
// 边界：
// - 只存图片（当前唯一会内联进请求的二进制内容）；
// - 写入发生在「卸载」这个低频路径，使用同步小文件 I/O（几 KB～几 MB），
//   不进入每轮热路径。
// =============================================================================

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// 默认保留的附件文件数上限
const DEFAULT_MAX_FILES: usize = 512;

/// 附件仓库错误
#[derive(Debug, thiserror::Error)]
pub enum AttachmentError {
    /// id 不是合法的 64 位十六进制
    #[error("附件 id 非法（应为 64 位十六进制）: {0}")]
    InvalidId(String),
    /// id 合法但文件不存在
    #[error("附件不存在: {0}")]
    NotFound(String),
    /// 文件读写失败
    #[error("附件读写失败: {0}")]
    Io(#[from] std::io::Error),
    /// 文件存在但 JSON 损坏
    #[error("附件内容损坏: {0}")]
    Corrupt(String),
}

/// 取回后的图片内容
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredImage {
    /// MIME 类型
    pub media_type: String,
    /// base64 负载
    pub data: String,
}

/// 内容寻址附件仓库
#[derive(Debug, Clone)]
pub struct AttachmentStore {
    dir: PathBuf,
}

impl AttachmentStore {
    /// 使用指定目录创建（测试/嵌入式场景）
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// 默认仓库：`SINOCODE_ATTACHMENTS_DIR` 优先，否则系统数据目录
    pub fn default_store() -> Self {
        if let Ok(dir) = std::env::var("SINOCODE_ATTACHMENTS_DIR") {
            let dir = dir.trim();
            if !dir.is_empty() {
                return Self::with_dir(dir);
            }
        }
        let base = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("sinocode")
            .join("attachments");
        Self::with_dir(base)
    }

    /// 仓库目录
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 图片内容对应的附件 id（sha256 十六进制）
    pub fn id_for(base64_data: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(base64_data.as_bytes());
        let digest = hasher.finalize();
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// 保存一张图片，返回附件 id；同内容重复保存不会产生新文件。
    pub fn store_image(
        &self,
        media_type: &str,
        base64_data: &str,
    ) -> Result<String, AttachmentError> {
        let id = Self::id_for(base64_data);
        std::fs::create_dir_all(&self.dir)?;
        let path = self.path_for(&id);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = self
            .dir
            .join(format!("{id}.{}.{nanos}.tmp", std::process::id()));

        if path.exists() {
            // 去重命中也要刷新 mtime：`prune_to` 按 `modified()` 淘汰最旧的
            // 文件。早期卸载、仍被占位符引用的图片若因去重而永远保留旧 mtime，
            // 会在约 512 张新图后被优先裁掉，违背「压缩/导出后仍可取回」。
            // 重写原字节（不换 media_type，保持首次写入者的口径）即可刷新 mtime。
            let bytes = std::fs::read(&path)?;
            std::fs::write(&tmp, &bytes)?;
            if let Err(e) = std::fs::rename(&tmp, &path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(AttachmentError::Io(e));
            }
        } else {
            let payload = serde_json::json!({
                "media_type": media_type,
                "data": base64_data,
            });
            // 先写临时文件再 rename，避免进程中断留下半截 JSON。
            // 临时名带 pid + 纳秒，避免两个进程/线程同时卸载同一张图时互相覆盖；
            // rename 撞上「目标已存在」说明另一路已完成，按成功处理（内容寻址，内容相同）。
            std::fs::write(&tmp, serde_json::to_vec(&payload).unwrap_or_default())?;
            if let Err(e) = std::fs::rename(&tmp, &path) {
                let _ = std::fs::remove_file(&tmp);
                if !path.exists() {
                    return Err(AttachmentError::Io(e));
                }
            }
            self.prune_to(DEFAULT_MAX_FILES)?;
        }
        Ok(id)
    }

    /// 按 id 取回图片
    pub fn load_image(&self, id: &str) -> Result<StoredImage, AttachmentError> {
        if !is_valid_id(id) {
            return Err(AttachmentError::InvalidId(id.to_string()));
        }
        let path = self.path_for(id);
        if !path.exists() {
            return Err(AttachmentError::NotFound(id.to_string()));
        }
        let bytes = std::fs::read(&path)?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| AttachmentError::Corrupt(e.to_string()))?;
        let media_type = value
            .get("media_type")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AttachmentError::Corrupt("缺少 media_type".to_string()))?;
        let data = value
            .get("data")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AttachmentError::Corrupt("缺少 data".to_string()))?;
        Ok(StoredImage {
            media_type: media_type.to_string(),
            data: data.to_string(),
        })
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// 只保留最新的 `max_files` 个附件（按修改时间）
    fn prune_to(&self, max_files: usize) -> std::io::Result<()> {
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if let Ok(modified) = meta.modified() {
                    files.push((modified, path));
                }
            }
        }
        if files.len() <= max_files {
            return Ok(());
        }
        files.sort_by_key(|(modified, _)| *modified);
        let remove_count = files.len() - max_files;
        for (_, path) in files.into_iter().take(remove_count) {
            let _ = std::fs::remove_file(path);
        }
        Ok(())
    }
}

/// id 必须是 64 位小写/大写十六进制，防止路径穿越
fn is_valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("sinocode-att-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn id_is_stable_and_content_addressed() {
        let a = AttachmentStore::id_for("AAAA");
        let b = AttachmentStore::id_for("AAAA");
        let c = AttachmentStore::id_for("BBBB");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn store_and_load_roundtrip() {
        let dir = temp_dir();
        let store = AttachmentStore::with_dir(&dir);
        let id = store.store_image("image/png", "QUJD").unwrap();
        let image = store.load_image(&id).unwrap();
        assert_eq!(image.media_type, "image/png");
        assert_eq!(image.data, "QUJD");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_content_dedupes_to_one_file() {
        let dir = temp_dir();
        let store = AttachmentStore::with_dir(&dir);
        let a = store.store_image("image/png", "QUJD").unwrap();
        let b = store.store_image("image/jpeg", "QUJD").unwrap();
        assert_eq!(a, b, "同内容必须得到同一 id");
        let count = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(count, 1, "同内容只应落一个文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 去重命中必须刷新 mtime：`prune_to` 按 modified() 淘汰最旧的文件。
    /// 早期卸载、仍被占位符引用的图片若因去重而永远保留旧 mtime，
    /// 会在约 512 张新图后被优先裁掉，违背「压缩/导出后仍可取回」。
    #[test]
    fn dedup_refreshes_mtime_so_referenced_image_survives_prune() {
        let dir = temp_dir();
        let store = AttachmentStore::with_dir(&dir);

        let pinned = store.store_image("image/png", "UElOTkVE").unwrap();
        let pinned_path = dir.join(format!("{pinned}.json"));

        // 先攒到上限（不触发裁剪），此时 pinned 是最旧的
        for i in 0..(DEFAULT_MAX_FILES - 1) {
            store.store_image("image/png", &format!("NEW{i}")).unwrap();
        }

        // 重新卸载同一张图（去重命中）→ 应变成最近修改
        store.store_image("image/png", "UElOTkVE").unwrap();
        let refreshed = std::fs::metadata(&pinned_path).unwrap().modified().unwrap();

        // 再塞 2 张新图触发裁剪（总数 514 > 512）
        for i in 0..2 {
            store.store_image("image/png", &format!("TAIL{i}")).unwrap();
        }

        assert!(
            store.load_image(&pinned).is_ok(),
            "仍被占位符引用的图片不应被裁剪掉（去重命中应刷新 mtime）"
        );
        let final_mtime = std::fs::metadata(&pinned_path).unwrap().modified().unwrap();
        assert!(final_mtime >= refreshed, "裁剪不应改动保留下来的文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_ids_are_rejected() {
        let store = AttachmentStore::with_dir(std::env::temp_dir());
        assert!(matches!(
            store.load_image("../../../etc/passwd"),
            Err(AttachmentError::InvalidId(_))
        ));
        let missing = "0".repeat(64);
        assert!(matches!(
            store.load_image(&missing),
            Err(AttachmentError::NotFound(_))
        ));
    }
}
