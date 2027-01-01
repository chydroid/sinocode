// =============================================================================
// 会话 v2 阶段 A：append-only JSONL 镜像
// =============================================================================
// 设计目标：
//
// 1. JSON 仍是读模型 / 权威源，镜像只做**双写**，任何镜像故障都不影响保存主流程；
// 2. 镜像逐行追加，具备条目级审计能力（每条消息记录何时被追加/替换/重置）；
// 3. 崩溃后可从镜像恢复：解析时容忍「最后一行未写完」，截断到最后一条完整记录；
// 4. 写入使用 tokio 异步 append（不阻塞 async 执行器），不照搬 Pi 的 appendFileSync。
//
// 增量策略（避免每次保存全量重写镜像）：
// - 新消息 → 追加 `messages` 记录（`from` 为起始下标，可一次带多条）；
// - 最后一条消息内容变化（流式收尾 / 工具结果回填）→ 追加 `replace` 记录；
// - 消息数变少（rewind / 压缩 / 分支回退）→ 追加 `reset` 记录（整段消息快照）；
// - 每次保存都追加一条 `meta` 记录（除消息外的会话元数据，最后一条生效）。
//
// 镜像不承载 UI 事件流（`events`）、undo 快照与快照栈：它们体积大且与「会话条目」
// 无关，仍由 JSON 权威保存；从镜像重建的会话在这几个字段上为空。

use super::{SessionData, SessionStore};
use crate::error::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

/// 镜像线格式版本。与开放交换格式 `SESSION_JSONL_VERSION` 独立演进：
/// 镜像额外包含 `replace` / `reset` 记录，不属于 v1 开放格式。
pub(crate) const MIRROR_VERSION: u32 = 1;

/// 镜像记录（逐行 JSON，按 `typ` 区分）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "typ", rename_all = "snake_case")]
enum MirrorRecord {
    /// 首行：会话头（仅在重写镜像时写入一次）
    Session {
        version: u32,
        id: String,
        timestamp: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent_session_id: Option<String>,
    },
    /// 追加一段新消息；`from` 必须等于当前已镜像的消息数
    Messages { from: usize, entries: Vec<Value> },
    /// 替换某条已镜像消息（通常是流式收尾的最后一条）
    Replace { index: usize, message: Value },
    /// 消息整体重置（rewind / 压缩 / 分支回退导致的消息数减少）
    Reset { messages: Vec<Value> },
    /// 会话元数据（除消息、事件流、快照外的 SessionData 字段，最后一条生效）
    Meta { data: Value },
}

/// 镜像审计结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorAudit {
    /// 完整记录数（不含被忽略的截断尾行）
    pub records: usize,
    /// `messages` 记录数
    pub message_records: usize,
    /// `replace` 记录数
    pub replace_records: usize,
    /// `reset` 记录数
    pub reset_records: usize,
    /// `meta` 记录数
    pub meta_records: usize,
    /// 当前可见消息数
    pub messages: usize,
    /// 被忽略的不完整尾行字节数（0 表示无截断）
    pub truncated_tail_bytes: usize,
    /// 是否有会话头与 meta（可独立重建）且无截断
    pub complete: bool,
}

/// 进程内镜像进度（每个会话一份）
#[derive(Debug, Clone, Default)]
pub(crate) struct MirrorState {
    /// 磁盘上是否已有可用会话头
    pub header_present: bool,
    /// 磁盘上是否已有 meta 记录
    pub meta_present: bool,
    /// 已镜像的消息数
    pub count: usize,
    /// 已镜像的全部消息指纹（用于检测中间插入 / 修改，而非只比末尾一条）
    pub msg_hashes: Vec<u64>,
}

/// `SINOCODE_SESSION_MIRROR` 取值解析：缺省开启，`0/false/off/no` 关闭
pub(crate) fn mirror_flag_enabled(value: Option<&str>) -> bool {
    match value {
        None => true,
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
    }
}

pub(crate) fn mirror_enabled_from_env() -> bool {
    mirror_flag_enabled(std::env::var("SINOCODE_SESSION_MIRROR").ok().as_deref())
}

fn hash_value(value: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    serde_json::to_string(value)
        .unwrap_or_default()
        .hash(&mut hasher);
    hasher.finish()
}

/// 除消息外的元数据快照（剔除体积大且不属于会话条目的字段）
fn meta_value(data: &SessionData) -> CoreResult<Value> {
    let mut value = serde_json::to_value(data).map_err(CoreError::SerializationError)?;
    if let Some(obj) = value.as_object_mut() {
        // `task_events` 会随每次 sync 整段复制，长会话下镜像体积按
        // “保存次数 × 事件条数” 膨胀；它与快照栈同属镜像不承载的运行态，
        // 一并剔除（反序列化侧均有 serde default）。
        for key in [
            "messages",
            "events",
            "snapshots",
            "rewind_undo_snapshot",
            "task_events",
            "context_snapshot",
        ] {
            obj.remove(key);
        }
    }
    Ok(value)
}

fn record_to_line<T: Serialize>(record: &T) -> CoreResult<String> {
    let mut line = serde_json::to_string(record).map_err(CoreError::SerializationError)?;
    line.push('\n');
    Ok(line)
}

/// 镜像扫描结果
#[derive(Default)]
struct MirrorScan {
    header_present: bool,
    header_id: Option<String>,
    meta_present: bool,
    count: usize,
    msg_hashes: Vec<u64>,
    meta: Option<Value>,
    messages: Vec<Value>,
    records: usize,
    message_records: usize,
    replace_records: usize,
    reset_records: usize,
    meta_records: usize,
    truncated_tail_bytes: usize,
}

/// 逐行扫描镜像文本。
///
/// - `collect=true`：同时收集消息（用于重建）；
/// - 末尾未写完的半行被忽略并记入 `truncated_tail_bytes`（崩溃恢复语义）；
/// - 中间行损坏、未知类型、版本不符、下标不连续 → 返回错误（镜像不可信）。
fn scan_mirror(text: &str, collect: bool) -> CoreResult<MirrorScan> {
    let mut scan = MirrorScan::default();
    let ends_with_newline = text.ends_with('\n');
    let lines: Vec<&str> = text.split('\n').collect();
    let last_content_idx = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .unwrap_or(0);

    for (idx, raw) in lines.iter().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let parsed: Result<MirrorRecord, _> = serde_json::from_str(raw);
        let record = match parsed {
            Ok(record) => record,
            Err(e) => {
                // 只有「文件末尾且结尾无换行」的半行才算崩溃截断，中间损坏一律报错
                if idx == last_content_idx && !ends_with_newline {
                    scan.truncated_tail_bytes = raw.len();
                    break;
                }
                return Err(CoreError::SessionError(format!(
                    "JSONL 镜像第 {} 行解析失败: {}",
                    idx + 1,
                    e
                )));
            }
        };

        match record {
            MirrorRecord::Session { version, id, .. } => {
                if version != MIRROR_VERSION {
                    return Err(CoreError::SessionError(format!(
                        "不支持的 JSONL 镜像版本: {}（当前支持 {}）",
                        version, MIRROR_VERSION
                    )));
                }
                if scan.header_present {
                    return Err(CoreError::SessionError("JSONL 镜像出现多个会话头".into()));
                }
                scan.header_present = true;
                scan.header_id = Some(id);
            }
            MirrorRecord::Messages { from, entries } => {
                if from != scan.count {
                    return Err(CoreError::SessionError(format!(
                        "JSONL 镜像消息下标断裂: 期望 {}，实际 {}",
                        scan.count, from
                    )));
                }
                scan.count += entries.len();
                if collect {
                    scan.messages.extend(entries.iter().cloned());
                }
                scan.msg_hashes.extend(entries.iter().map(hash_value));
                scan.message_records += 1;
            }
            MirrorRecord::Replace { index, message } => {
                if index >= scan.count {
                    return Err(CoreError::SessionError(format!(
                        "JSONL 镜像替换下标越界: {}（当前消息数 {}）",
                        index, scan.count
                    )));
                }
                if collect {
                    scan.messages[index] = message.clone();
                }
                scan.msg_hashes[index] = hash_value(&message);
                scan.replace_records += 1;
            }
            MirrorRecord::Reset { messages } => {
                scan.count = messages.len();
                if collect {
                    scan.messages = messages.clone();
                }
                scan.msg_hashes = messages.iter().map(hash_value).collect();
                scan.reset_records += 1;
            }
            MirrorRecord::Meta { data } => {
                scan.meta = Some(data);
                scan.meta_present = true;
                scan.meta_records += 1;
            }
        }
        scan.records += 1;
    }

    Ok(scan)
}

impl SessionStore {
    /// 镜像文件路径：与 JSON 同目录的 `{id}.jsonl`
    pub(crate) fn mirror_path_for(&self, id: &str) -> CoreResult<PathBuf> {
        Ok(self.session_file_path(id)?.with_extension("jsonl"))
    }

    /// 保存后同步镜像（best-effort，失败只记日志）
    pub(crate) async fn mirror_sync(&self, data: &SessionData) {
        if !self.mirror_enabled {
            return;
        }
        if let Err(e) = self.try_mirror_sync(data).await {
            warn!(
                "会话 {} 的 JSONL 镜像同步失败（不影响 JSON 主存储）: {}",
                data.id, e
            );
            // 丢弃进度，下次同步重新扫描磁盘：半行写入会被判定为截断并触发整体重写
            self.mirror_states
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&data.id);
        }
    }

    async fn try_mirror_sync(&self, data: &SessionData) -> CoreResult<()> {
        let path = self.mirror_path_for(&data.id)?;
        self.ensure_dir().await?;

        let state = self.mirror_state(&data.id, &path).await?;
        // 镜像与 JSON 权威存储共用同一份「带稳定 id」的持久化形状，
        // 否则从镜像重建的会话会丢掉消息 id。
        let values: Vec<Value> = data
            .messages
            .iter()
            .map(super::persisted_message_value)
            .collect::<Result<_, _>>()
            .map_err(CoreError::SerializationError)?;
        let current_hashes: Vec<u64> = values.iter().map(hash_value).collect();
        let meta = meta_value(data)?;

        // 无头 / 无 meta → 整体重写（原子替换）
        let need_rewrite = !state.header_present || !state.meta_present;
        if need_rewrite {
            self.write_mirror_full(&path, data, &values, &meta).await?;
        } else if state.count > values.len() {
            // 消息数减少（rewind / 压缩回退）→ 整段重置，保留镜像里的历史审计记录
            let mut out = record_to_line(&MirrorRecord::Reset {
                messages: values.clone(),
            })?;
            out.push_str(&record_to_line(&MirrorRecord::Meta { data: meta })?);
            self.append_mirror(&path, &out).await?;
        } else {
            // 对比已镜像消息的全部指纹，定位第一个发生变化的旧下标。
            // 只比 count-1 会把「中间插入 k 条新消息」误判成「原末尾消息被改写」，
            // 从而对后移后的原末尾发 replace、再重复追加后续项，永久漏掉中间插入项
            // （2026-12-28 会话实证：repair 补 2 条 tool_result 后 44/45 在 JSONL 中丢失）。
            let first_diff = (0..state.count)
                .find(|&i| state.msg_hashes.get(i).copied() != current_hashes.get(i).copied());
            // 只有最后一条被改写（原地更新最后一条）时才发单条 replace；其它任何
            // 前缀变化（中间插入、非末尾改写）统一走 reset，保证回放与内存逐条一致。
            let only_last_changed =
                first_diff == Some(values.len().saturating_sub(1)) && state.count == values.len();
            let prefix_changed = first_diff.is_some() && !only_last_changed;
            let mut out = String::new();
            if prefix_changed {
                out.push_str(&record_to_line(&MirrorRecord::Reset {
                    messages: values.clone(),
                })?);
            } else if only_last_changed {
                out.push_str(&record_to_line(&MirrorRecord::Replace {
                    index: state.count - 1,
                    message: values[state.count - 1].clone(),
                })?);
            } else if state.count < values.len() {
                out.push_str(&record_to_line(&MirrorRecord::Messages {
                    from: state.count,
                    entries: values[state.count..].to_vec(),
                })?);
            }
            out.push_str(&record_to_line(&MirrorRecord::Meta { data: meta })?);
            self.append_mirror(&path, &out).await?;
        }

        self.mirror_states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                data.id.clone(),
                MirrorState {
                    header_present: true,
                    meta_present: true,
                    count: values.len(),
                    msg_hashes: current_hashes,
                },
            );
        debug!("JSONL 镜像已同步: {}", data.id);
        Ok(())
    }

    /// 读取（或初始化）进程内镜像进度。磁盘上的镜像不可信时返回空进度，触发重写。
    async fn mirror_state(&self, id: &str, path: &Path) -> CoreResult<MirrorState> {
        if let Some(state) = self
            .mirror_states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
        {
            return Ok(state);
        }

        let state = if path.exists() {
            match tokio::fs::read_to_string(path).await {
                Ok(text) => match scan_mirror(&text, false) {
                    // 尾部半行（崩溃截断）不能直接续写：append 会把新记录粘到
                    // 半行之后形成坏行，后续所有 scan/verify 都失败。
                    // 返回默认状态即触发 `write_mirror_full` 整体重写。
                    Ok(scan) if scan.header_present && scan.truncated_tail_bytes == 0 => {
                        MirrorState {
                            header_present: true,
                            meta_present: scan.meta_present,
                            count: scan.count,
                            msg_hashes: scan.msg_hashes,
                        }
                    }
                    Ok(_) => MirrorState::default(),
                    Err(e) => {
                        debug!("已有 JSONL 镜像不可用，将整体重写: {}", e);
                        MirrorState::default()
                    }
                },
                Err(e) => {
                    debug!("读取已有 JSONL 镜像失败，将整体重写: {}", e);
                    MirrorState::default()
                }
            }
        } else {
            MirrorState::default()
        };

        self.mirror_states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), state.clone());
        Ok(state)
    }

    /// 整体重写镜像：头 + 全量消息 + meta，先写临时文件再 rename，避免半截文件
    async fn write_mirror_full(
        &self,
        path: &Path,
        data: &SessionData,
        values: &[Value],
        meta: &Value,
    ) -> CoreResult<()> {
        let mut out = String::new();
        out.push_str(&record_to_line(&MirrorRecord::Session {
            version: MIRROR_VERSION,
            id: data.id.clone(),
            timestamp: data.created_at.to_rfc3339(),
            title: data.title.clone(),
            cwd: data.config.working_dir.clone(),
            parent_session_id: data.parent_session_id.clone(),
        })?);
        if !values.is_empty() {
            out.push_str(&record_to_line(&MirrorRecord::Messages {
                from: 0,
                entries: values.to_vec(),
            })?);
        }
        out.push_str(&record_to_line(&MirrorRecord::Meta { data: meta.clone() })?);

        use tokio::io::AsyncWriteExt;
        let unique = super::TMP_WRITE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let tmp = path.with_extension(format!("jsonl.tmp.{}.{}", std::process::id(), unique));
        let write_result = async {
            let mut file = tokio::fs::File::create(&tmp).await?;
            file.write_all(out.as_bytes()).await?;
            file.flush().await?;
            // 与 sync_all 保证 rename 前数据已落盘，断电/崩溃不会留下空文件
            file.sync_all().await?;
            tokio::fs::rename(&tmp, path).await
        }
        .await;
        if let Err(e) = write_result {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(CoreError::Internal(format!(
                "写入 JSONL 镜像 {:?} 失败: {}",
                path, e
            )));
        }
        Ok(())
    }

    /// 追加写入镜像（异步 IO，不阻塞执行器）
    async fn append_mirror(&self, path: &Path, content: &str) -> CoreResult<()> {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await
            .map_err(|e| CoreError::Internal(format!("打开 JSONL 镜像 {:?} 失败: {}", path, e)))?;
        file.write_all(content.as_bytes())
            .await
            .map_err(|e| CoreError::Internal(format!("追加 JSONL 镜像 {:?} 失败: {}", path, e)))?;
        file.flush()
            .await
            .map_err(|e| CoreError::Internal(format!("刷新 JSONL 镜像 {:?} 失败: {}", path, e)))?;
        Ok(())
    }

    /// 从 JSONL 镜像重建会话数据（不读 JSON 权威文件）。
    ///
    /// 用途：JSON 文件损坏时的条目级恢复、外部审计、增量导出。
    /// 注意：镜像不保存 UI 事件流、快照栈与 undo 快照，重建结果在这几个字段上为空。
    pub async fn load_from_mirror(&self, id: &str) -> CoreResult<SessionData> {
        let path = self.mirror_path_for(id)?;
        if !path.exists() {
            return Err(CoreError::SessionError(format!("会话镜像不存在: {}", id)));
        }
        let text = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| CoreError::Internal(format!("读取会话镜像 {:?} 失败: {}", path, e)))?;
        let scan = scan_mirror(&text, true)?;

        if !scan.header_present {
            return Err(CoreError::SessionError(format!(
                "会话镜像缺少会话头: {}",
                id
            )));
        }
        if let Some(header_id) = scan.header_id.as_deref() {
            if header_id != id {
                return Err(CoreError::SessionError(format!(
                    "会话镜像 ID 不匹配: 期望 {}，实际 {}",
                    id, header_id
                )));
            }
        }
        let meta = scan.meta.ok_or_else(|| {
            CoreError::SessionError(format!(
                "会话镜像缺少 meta 记录（可能上次写入未完成）: {}",
                id
            ))
        })?;

        let mut data: SessionData = serde_json::from_value(meta)
            .map_err(|e| CoreError::SessionError(format!("会话镜像 meta 解析失败: {}", e)))?;
        data.id = id.to_string();
        data.messages = super::messages_from_persisted_values(scan.messages)
            .map_err(|e| CoreError::SessionError(format!("会话镜像消息解析失败: {}", e)))?;
        // 旧镜像记录没有 id：与 JSON 主存储同一套确定性回填。
        super::ensure_message_ids(&data.id, &mut data.messages);
        Ok(data)
    }

    /// 审计镜像：记录数、消息数、是否有崩溃截断
    pub async fn mirror_audit(&self, id: &str) -> CoreResult<MirrorAudit> {
        let path = self.mirror_path_for(id)?;
        if !path.exists() {
            return Err(CoreError::SessionError(format!("会话镜像不存在: {}", id)));
        }
        let text = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| CoreError::Internal(format!("读取会话镜像 {:?} 失败: {}", path, e)))?;
        let scan = scan_mirror(&text, false)?;
        Ok(MirrorAudit {
            records: scan.records,
            message_records: scan.message_records,
            replace_records: scan.replace_records,
            reset_records: scan.reset_records,
            meta_records: scan.meta_records,
            messages: scan.count,
            truncated_tail_bytes: scan.truncated_tail_bytes,
            complete: scan.header_present && scan.meta_present && scan.truncated_tail_bytes == 0,
        })
    }
}
