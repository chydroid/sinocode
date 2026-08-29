// =============================================================================
// CnCoder Server - 会话管理 Handler
// =============================================================================
// 处理会话的创建、查询、删除等操作。
// =============================================================================

use crate::error::ApiError;
use crate::state::AppState;
use crate::types::{CreateSessionRequest, SessionDetail, SessionInfo};
use axum::extract::{Path, State};
use axum::Json;

/// 创建新会话
///
/// POST /api/sessions
pub async fn create_session(
    State(state): State<AppState>,
    Json(req): Json<CreateSessionRequest>,
) -> Result<Json<SessionInfo>, ApiError> {
    // 生成会话 ID
    let session_id = cncoder_core::generate_session_id(None);
    let now = chrono::Utc::now();

    // 获取当前配置中的默认模型
    let config = state.config.read().await;
    let model = config.general.default_model.clone();
    let root_path = req
        .root_path
        .or_else(|| config.general.project_root.clone());
    drop(config);

    // R12-F3: 校验 root_path 必须是绝对路径且为有效目录
    // 防止 LLM 设置 root_path 为项目外路径后利用工具操作影响项目外文件
    if let Some(ref rp) = root_path {
        let p = std::path::Path::new(rp);
        if !p.is_absolute() {
            return Err(ApiError::bad_request(format!(
                "root_path 必须是绝对路径: {}",
                rp
            )));
        }
        if !p.is_dir() {
            return Err(ApiError::bad_request(format!(
                "root_path 不是有效目录: {}",
                rp
            )));
        }
    }

    // 构建会话数据并保存
    let session_data = cncoder_core::session_store::SessionData {
        id: session_id.clone(),
        title: req.title.clone(),
        created_at: now,
        updated_at: now,
        status: cncoder_core::session::SessionStatus::New,
        config: cncoder_core::session::SessionConfig {
            plan_mode: req.plan_mode,
            root_path,
            ..Default::default()
        },
        messages: Vec::new(),
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: std::collections::HashMap::new(),
    };

    // 序列化并保存到文件
    let json = serde_json::to_string_pretty(&session_data)
        .map_err(|e| ApiError::session_create_failed(e.to_string()))?;

    // 确保存储目录存在
    let home = dirs::home_dir().ok_or_else(|| ApiError::internal("无法确定用户主目录"))?;
    let dir = home.join(".cncoder").join("sessions");
    tokio::fs::create_dir_all(&dir).await?;
    let file_path = dir.join(format!("{}.json", session_id));
    // R2.3h: 使用 temp file + rename 实现原子写入
    // 防止进程在写入过程中崩溃导致 session 文件损坏为半截 JSON
    let temp_path = dir.join(format!("{}.json.tmp", session_id));
    tokio::fs::write(&temp_path, &json).await?;
    tokio::fs::rename(&temp_path, &file_path).await?;

    tracing::info!("创建会话: {}", session_id);

    Ok(Json(SessionInfo {
        id: session_id,
        title: req.title,
        created_at: now.to_rfc3339(),
        updated_at: now.to_rfc3339(),
        status: cncoder_core::session::SessionStatus::New,
        message_count: 0,
        model,
    }))
}

/// 列出所有会话
///
/// GET /api/sessions
pub async fn list_sessions(
    State(state): State<AppState>,
) -> Result<Json<Vec<SessionInfo>>, ApiError> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let sessions: Vec<SessionInfo> = metadata_list
        .into_iter()
        .map(|m| SessionInfo {
            id: m.id,
            title: m.title,
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: m.status,
            message_count: m.message_count,
            model: m.model,
        })
        .collect();

    Ok(Json(sessions))
}

/// 获取会话详情
///
/// GET /api/sessions/:id
pub async fn get_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SessionDetail>, ApiError> {
    let data = state
        .session_store
        .load(&id)
        .await
        .map_err(|_| ApiError::session_not_found(&id))?;

    // 估算会话已有消息的 Token 占用：文本 + 工具调用参数 + 工具结果 + 推理内容，
    // 作为打开软件时初始化 Ctx 进度的依据（否则无推理前恒为 0%）。
    let mut token_count = 0usize;
    for msg in &data.messages {
        token_count +=
            cncoder_core::token_counter::TokenCounter::count_tokens(&msg.content.as_text());
        if let Some(rc) = &msg.reasoning_content {
            token_count += cncoder_core::token_counter::TokenCounter::count_tokens(rc);
        }
        if let Some(calls) = &msg.tool_calls {
            for tc in calls {
                token_count +=
                    cncoder_core::token_counter::TokenCounter::count_tokens(&tc.function.name);
                token_count += cncoder_core::token_counter::TokenCounter::count_tokens(
                    &tc.function.arguments,
                );
            }
        }
    }

    Ok(Json(SessionDetail {
        id: data.id,
        title: data.title,
        created_at: data.created_at.to_rfc3339(),
        updated_at: data.updated_at.to_rfc3339(),
        status: data.status,
        message_count: data.messages.len(),
        model: data.model.clone().unwrap_or_else(|| "unknown".to_string()),
        plan_mode: data.config.plan_mode,
        root_path: data.config.root_path,
        token_count,
    }))
}

/// 删除会话
///
/// DELETE /api/sessions/:id
pub async fn delete_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .session_store
        .delete(&id)
        .await
        .map_err(|_| ApiError::session_not_found(&id))?;

    // R3b-2: 清理 session_save_locks 条目，防止内存泄漏
    state.remove_save_lock(&id).await;

    tracing::info!("删除会话: {}", id);

    Ok(Json(serde_json::json!({
        "success": true,
        "message": format!("会话 {} 已删除", id)
    })))
}
