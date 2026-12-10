// =============================================================================
// SinoCode CLI - 会话名 AI 概括（REPL / TUI 共用，与 GUI 同一套 core 口径）
// =============================================================================
//
// 需求（2026-11-30）：CLI/TUI 的会话命名与 GUI 保持一致——
// 首条用户指令超过 30 汉字 / 60 英文字符时，在**首轮回复完成后**用模型
// 概括成 15~25 汉字 / 30~50 英文字符的短名；短指令保持原文截取命名
// （截取上限 27 汉字 / 52 英文字母，与 GUI 同一 core 口径）。
//
// 判定/提示词/清洗全部复用 core 的 `session_title_ai`（与 GUI 同源），
// 本模块只做 CLI 侧的编排：
// - `auto_title_after_first_turn`：REPL 在 run_turn 成功收尾后调用（同步等待，
//   带 30s 预算）；TUI 在首轮 InferenceComplete 后 spawn 调用（不阻塞渲染），
//   结果经 `AppEvent::SessionAutoTitled` 回投主循环。
// - 落盘走「重读最新 → 只改 title」：不覆盖用户 /name 命名，也不冲掉
//   模型调用期间新写入的正文；会话文件尚不存在（CLI 惰性落盘）时跳过，
//   留给 /save 与退出保存的既有命名路径。
// - best-effort：失败/超时/空输出一律返回 None，保留既有截取标题。

use sinocode_models::router::ModelRouter;
use sinocode_models::types::{ChatMessage, ChatRequest};

/// 首轮收尾后尝试 AI 概括会话名；成功落盘则返回新名字（调用方负责刷新
/// 各自的标题展示：REPL 终端标题 / TUI session_title）。
///
/// `first_user_message`：本轮用户输入原文（内部剥离注入的检索上下文）。
/// `had_prior_history`：本轮开始前会话是否已有正文（true → 非首轮，跳过）。
#[allow(clippy::too_many_arguments)] // 与 GUI maybe_auto_title_session 同参数面：router/hook/会话定位/模型/首轮判定缺一不可
pub(crate) async fn auto_title_after_first_turn(
    router: &ModelRouter,
    hook_manager: Option<
        &std::sync::Arc<tokio::sync::RwLock<sinocode_plugins::hooks::HookManager>>,
    >,
    session_id: Option<&str>,
    model: &str,
    first_user_message: &str,
    had_prior_history: bool,
) -> Option<String> {
    if had_prior_history {
        return None;
    }
    let session_id = session_id?;
    let cleaned = sinocode_core::session_store::strip_retrieved_context_blocks(first_user_message);
    if !sinocode_core::session_title_ai::needs_ai_summary(&cleaned) {
        return None;
    }
    let store = sinocode_core::session_store::SessionStore::default_path().ok()?;
    // 会话文件必须已存在：REPL/TUI 均在首轮收尾先落盘再调用本函数；
    // 不存在时不抢建（避免绕过宿主的空壳/防覆盖护栏），保留截取标题。
    let data = store.load_existing(session_id).await.ok()??;
    if !sinocode_core::session_title_ai::title_is_auto(
        data.title.as_deref(),
        first_user_message,
        &cleaned,
    ) {
        return None;
    }
    let title_before = data.title.clone();

    let (system, user) = sinocode_core::session_title_ai::summary_messages(&cleaned);
    // 发给 API 必须是裸模型名：调用方传入的可能是 `provider/model`（REPL 的
    // current_model 就是配置口径的限定名），部分网关不认前缀会拒答，命名
    // 静默失败。统一走路由的前缀归一化（与 GUI/TUI 同口径）。
    let model = if model.trim().is_empty() {
        "default".to_string()
    } else {
        router.api_model_name(model)
    };
    let request = ChatRequest::new(
        &model,
        vec![ChatMessage::system(&system), ChatMessage::user(&user)],
    )
    .with_max_tokens(512);

    const TITLE_BUDGET_SECS: u64 = 30;
    let response = match tokio::time::timeout(
        std::time::Duration::from_secs(TITLE_BUDGET_SECS),
        sinocode_core::gated_lightweight_chat(router, hook_manager, Some(session_id), request),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            tracing::warn!("AI 概括会话名失败（保留截取标题）: {e}");
            return None;
        }
        Err(_) => {
            tracing::warn!("AI 概括会话名超时（{TITLE_BUDGET_SECS}s，保留截取标题）");
            return None;
        }
    };
    let raw = response
        .choices
        .first()
        .map(|c| c.message.content.as_text())
        .unwrap_or_default();
    let title = sinocode_core::session_title_ai::sanitize_ai_title(&raw)?;

    // 落盘前重读 + 只改标题：模型调用期间用户可能已 /name（标题变了→放弃），
    // 也可能已发下一条消息（正文变了→保留最新正文，只覆盖 title 字段）。
    let mut latest = store.load_existing(session_id).await.ok()??;
    if latest.title != title_before {
        return None;
    }
    latest.title = Some(title.clone());
    if let Err(e) = store.save_data(&latest).await {
        tracing::warn!("AI 会话名落盘失败（保留截取标题）: {e}");
        return None;
    }
    tracing::info!("AI 概括会话名已确定: {title}");
    Some(title)
}

// 自动标题识别已统一到 core 的 `session_title_ai::title_is_auto`（三端共用，
// 覆盖 raw 截断/折叠截断/折叠截断+…/旧扁平 take(50)、take(48)/随机名全部形态），
// 本模块不再维护第二份实现——重复实现在重构时容易分叉。

#[cfg(test)]
mod tests {
    use sinocode_core::session_title_ai::title_is_auto;

    const LONG: &str =
        "请帮我修复登录接口在并发场景下偶发的空指针崩溃问题，并补充完整的回归测试用例";

    #[test]
    fn none_title_is_auto() {
        assert!(title_is_auto(None, LONG, LONG));
    }

    #[test]
    fn raw_and_folded_truncations_are_auto() {
        use sinocode_core::session_title_ai::{
            title_weight, truncate_title, truncate_title_with_ellipsis, TITLE_MAX_CJK_CHARS,
        };
        let long = format!("{LONG}，覆盖会话恢复与多窗口并发场景");
        let cleaned = long.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(title_weight(&cleaned) > TITLE_MAX_CJK_CHARS);
        // 现行形态：REPL 写折叠截断（无省略号），存储层写截断 + …
        assert!(title_is_auto(
            Some(&truncate_title(&cleaned)),
            &long,
            &cleaned
        ));
        assert!(title_is_auto(
            Some(&truncate_title_with_ellipsis(&cleaned)),
            &long,
            &cleaned
        ));
        assert!(title_is_auto(Some(&truncate_title(&long)), &long, &cleaned));
        // 旧版本扁平 take(50) / take(48)+… 仍认（历史会话可改名）
        let raw: String = long.chars().take(50).collect();
        assert!(title_is_auto(Some(&raw), &long, &cleaned));
        assert!(cleaned.chars().count() > 48);
        let mut folded: String = cleaned.chars().take(48).collect();
        folded.push('…');
        assert!(title_is_auto(Some(&folded), &long, &cleaned));
        let folded50: String = cleaned.chars().take(50).collect();
        assert!(title_is_auto(Some(&folded50), &long, &cleaned));
    }

    #[test]
    fn memorable_name_is_auto() {
        let name = sinocode_core::memorable_name::memorable_name_from_session_id("session_test");
        assert!(title_is_auto(Some(&name), LONG, LONG));
    }

    #[test]
    fn user_named_title_is_not_auto() {
        assert!(!title_is_auto(Some("我的登录修复任务"), LONG, LONG));
    }
}
