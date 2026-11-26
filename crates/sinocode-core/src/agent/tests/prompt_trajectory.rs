// =============================================================================
// P2-3 提示词轨迹回归：锁定分层装配契约
// =============================================================================
// 契约文档：docs/system-prompt-contract.md
//
// 这里不校验具体文案措辞（那由 context::tests 的断言负责），而是校验**结构**：
//   1. 每轮恰好三条系统消息：Tier1 静态前缀 / Tier2 半动态 / Tier3 动态（带标记）
//   2. Tier1 在轮次之间字节稳定；只影响 Tier3 的状态变化不得改动 Tier1
//   3. 条件段落只落在约定层，不串层
//   4. 动态内容（Git 快照 / 压缩提示 / session-context 信封）只出现在 Tier3，
//      不以独立消息形式插入历史中部（否则会击穿历史前缀缓存）
// =============================================================================

use super::*;
use sinocode_models::types::DYNAMIC_SYSTEM_NAME;

/// 模拟一次用户轮次：追加用户消息后构建 Prompt。
async fn build_once(agent: &mut AgentLoop, user: &str) {
    agent.messages.push(ChatMessage::user(user));
    agent.step_build_prompt().await.unwrap();
}

/// 取当前消息列表中的全部系统消息（Tier1/2/3）。
fn system_msgs(agent: &AgentLoop) -> Vec<&ChatMessage> {
    agent
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .collect()
}

/// 取三层系统消息并要求恰好三层，返回 `(tier1, tier2, tier3)` 文本。
fn tiers(agent: &AgentLoop) -> (String, String, String) {
    let systems = system_msgs(agent);
    assert_eq!(
        systems.len(),
        3,
        "每轮应恰好三条系统消息（Tier1/2/3），实际 {} 条",
        systems.len()
    );
    (
        systems[0].content.as_text().to_string(),
        systems[1].content.as_text().to_string(),
        systems[2].content.as_text().to_string(),
    )
}

#[tokio::test]
async fn prompt_assembly_layers_follow_contract() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("好"));
    build_once(&mut agent, "你好").await;

    let systems = system_msgs(&agent);
    assert_eq!(systems.len(), 3, "应恰好三条系统消息（Tier1/2/3）");
    let (tier1, tier2, tier3) = tiers(&agent);

    // Tier1：PolicyBlock + 默认系统提示词
    assert!(
        tier1.starts_with("# Session context"),
        "Tier1 应以 host 生成的 PolicyBlock 开头"
    );
    assert!(
        tier1.contains("You are SinoCode"),
        "Tier1 应含默认系统提示词"
    );

    // Tier3 必须打动态标记，供 provider 发送层重定位
    assert_eq!(
        systems[2].name.as_deref(),
        Some(DYNAMIC_SYSTEM_NAME),
        "Tier3 必须带 sinocode_dynamic 标记"
    );

    // 各层承载的段落
    assert!(
        tier2.contains("=== 环境信息（权威，禁止臆造路径）==="),
        "环境信息应落在 Tier2"
    );
    assert!(tier3.contains("[[当前模型]]"), "模型名应落在 Tier3");
    assert!(
        tier3.contains("<session-context version=\"1\">"),
        "session-context 信封应并入 Tier3 动态后缀"
    );

    // 不串层
    assert!(!tier1.contains("[[当前模型]]"), "模型名不得进入 Tier1");
    assert!(!tier1.contains("=== 环境信息"), "环境信息不得进入 Tier1");
    assert!(!tier2.contains("[[当前模型]]"), "模型名不得进入 Tier2");
    assert!(
        !tier3.contains("You are SinoCode, a professional AI coding assistant"),
        "动态后缀不得重复静态默认提示词"
    );

    // few-shot 示例存在，且信封没有作为独立 user 消息留在历史里
    assert!(
        agent
            .messages
            .iter()
            .any(|m| m.name.as_deref() == Some("fewshot")),
        "应注入 few-shot 示例消息"
    );
    assert!(
        !agent.messages.iter().any(|m| {
            m.role == "user" && crate::session_context::is_content(&m.content.as_text())
        }),
        "session-context 信封不应作为独立历史消息存在"
    );
}

#[tokio::test]
async fn tier1_bytes_stable_across_turns_while_tier3_changes() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("好"));
    build_once(&mut agent, "第一轮").await;
    let (tier1_first, _, tier3_first) = tiers(&agent);

    // 该状态只应影响 Tier3：计划模式段在动态后缀中注入
    agent.config.plan_mode = true;
    build_once(&mut agent, "第二轮").await;
    let (tier1_second, _, tier3_second) = tiers(&agent);

    assert_eq!(tier1_first, tier1_second, "Tier1 必须逐轮字节稳定");
    assert_ne!(tier3_first, tier3_second, "计划模式应改变 Tier3");
    assert!(
        tier3_second.contains("=== Plan Mode ==="),
        "计划模式说明应在 Tier3"
    );
    assert!(
        !tier1_second.contains("Plan Mode"),
        "计划模式说明不得进入 Tier1"
    );

    // 两轮用户消息都保留在历史中
    let user_texts: Vec<String> = agent
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_text())
        .collect();
    assert!(
        user_texts.iter().any(|t| t == "第一轮"),
        "历史应保留第一轮用户消息"
    );
    assert!(
        user_texts.iter().any(|t| t == "第二轮"),
        "历史应保留第二轮用户消息"
    );
}

#[tokio::test]
async fn conditional_sections_stay_in_their_tier() {
    use crate::persistent_memory::PersistentMemoryStore;

    let mut agent = create_test_agent(MockProvider::new_with_text_response("好"));
    agent.config.gui_surface = true;
    agent.config.plan_mode = true;
    agent.set_persistent_memory(Arc::new(tokio::sync::RwLock::new(
        PersistentMemoryStore::open_in_memory().expect("内存记忆库应可创建"),
    )));
    build_once(&mut agent, "全面检查一下").await;
    let (tier1, tier2, tier3) = tiers(&agent);

    // 条件段落都不得进入 Tier1（用段落标题判别，避免与工具索引里的同名词混淆）
    for section in [
        "=== 长期记忆（跨会话",
        "=== 渲染环境（桌面 GUI）",
        "=== 计划模式（Plan Mode）",
    ] {
        assert!(
            !tier1.contains(section),
            "条件段落「{section}」不得进入 Tier1"
        );
    }

    // 记忆契约与 GUI 能力段属于 Tier2
    assert!(
        tier2.contains("=== Long-term memory (cross-session"),
        "记忆契约应落在 Tier2"
    );
    assert!(
        tier2.contains("Rendering environment (desktop GUI)"),
        "GUI 段落应落在 Tier2"
    );
    assert!(
        !tier2.contains("=== Plan Mode ==="),
        "计划模式段不应出现在 Tier2"
    );

    // 计划模式段属于 Tier3
    assert!(
        tier3.contains("=== Plan Mode ==="),
        "计划模式段应落在 Tier3"
    );
    assert!(!tier3.contains("Long-term memory (cross-session"));
    assert!(!tier3.contains("Rendering environment (desktop GUI)"));
}

#[tokio::test]
async fn dynamic_only_sections_never_leak_into_tier1() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("好"));
    // 注入确定性内容，避免依赖测试工作区是否为 Git 仓库
    agent.git_snapshot = Some("=== Git 快照（测试注入）===\n分支: test".to_string());
    agent.git_snapshot_loaded = true;
    agent.context.compaction_count = 1;
    build_once(&mut agent, "继续").await;
    let (tier1, tier2, tier3) = tiers(&agent);

    assert!(tier3.contains("Git 快照（测试注入）"), "Git 快照应在 Tier3");
    assert!(tier3.contains("上下文已压缩"), "压缩提示应在 Tier3");
    for text in [&tier1, &tier2] {
        assert!(!text.contains("Git 快照"), "Git 快照不得进入 Tier1/Tier2");
        assert!(
            !text.contains("上下文已压缩"),
            "压缩提示不得进入 Tier1/Tier2"
        );
    }
}

#[tokio::test]
async fn compaction_notice_carries_plan_file_path() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("好"));
    agent.context.compaction_count = 1;
    agent.plan_file_path = Some(".sinocode/plans/plan_20261029_120000.md".to_string());
    build_once(&mut agent, "继续执行").await;
    let (tier1, tier2, tier3) = tiers(&agent);

    assert!(
        tier3.contains(".sinocode/plans/plan_20261029_120000.md"),
        "压缩后应提示计划文件路径: {tier3}"
    );
    assert!(
        tier3.contains("上下文已压缩"),
        "计划路径应并入既有压缩提示，而不是新增独立段落"
    );
    for text in [&tier1, &tier2] {
        assert!(
            !text.contains("plan_20261029_120000"),
            "计划路径属于随轮变化内容，不得进入 Tier1/Tier2"
        );
    }
}

#[tokio::test]
async fn plan_generation_records_project_relative_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = create_test_agent(MockProvider::new_with_text_response("好"));
    agent.project_root = dir.path().to_path_buf();

    agent.generate_plan("分析内容").await.unwrap();
    let recorded = agent
        .plan_file_path
        .clone()
        .expect("生成计划后应记录计划文件路径");
    assert!(
        recorded.starts_with(".sinocode/plans/plan_"),
        "应记录项目相对路径: {recorded}"
    );
    assert!(
        !recorded.contains('\\'),
        "路径分隔符应归一化为 /: {recorded}"
    );
    assert!(
        dir.path().join(&recorded).exists(),
        "计划文件应真实落盘: {recorded}"
    );

    // 压缩后提示引用的必须是同一路径，模型才能 read_file 找回计划
    agent.context.compaction_count = 1;
    build_once(&mut agent, "继续").await;
    let (_, _, tier3) = tiers(&agent);
    assert!(tier3.contains(&recorded), "压缩提示应引用计划文件路径");

    agent.reject_plan().await.unwrap();
    assert!(agent.plan_file_path.is_none(), "拒绝计划后应清空路径");
}

#[tokio::test]
async fn subagent_section_tracks_tool_table() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("好"));
    build_once(&mut agent, "你好").await;
    let (tier1, tier2, tier3) = tiers(&agent);
    assert!(
        tier1.contains("## Parallel subagents"),
        "默认工具表含 run_subagents_parallel，应注入子代理指导段"
    );
    assert!(!tier2.contains("## Parallel subagents"));
    assert!(!tier3.contains("## Parallel subagents"));

    // 工具表收缩（如只读嵌入）：Tier1 重建后不再包含该段
    agent
        .context
        .builder_mut()
        .set_available_tools(std::collections::HashSet::new());
    build_once(&mut agent, "再问一次").await;
    let (tier1_shrunk, _, _) = tiers(&agent);
    assert!(
        !tier1_shrunk.contains("## Parallel subagents"),
        "工具表无子代理工具时不得注入该段"
    );
}
