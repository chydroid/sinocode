// Regression guard: the greeting baseline (system prompt + tool schemas) must not
// balloon again. v1.0.477 was 5028 API tokens; a 2026-11 regression pushed it to
// ~13700 (see CHANGELOG). This test locks the local-estimate components so a future
// addition to the default prompt, guidelines, or active tool schemas fails loudly.
use sinocode_core::context::{PromptBuilder, TokenBudget};
use sinocode_core::session_context;
use sinocode_core::token_counter::TokenCounter;
use sinocode_core::tool_to_definition;
use sinocode_tools::registry::ToolRegistry;

fn tc(s: &str) -> usize {
    TokenCounter::count_tokens(s)
}

#[test]
fn greeting_baseline_stays_within_budget() {
    let registry = ToolRegistry::new();
    registry.register_builtin_tools().unwrap();

    let tools: Vec<_> = registry
        .visible_to_llm()
        .iter()
        .map(tool_to_definition)
        .collect();

    let guidelines = registry.system_prompt_section();
    let deferred = registry.deferred_tools_section();
    let mcp = registry.mcp_servers_section();
    let mut section = guidelines.clone();
    if !deferred.is_empty() {
        if !section.is_empty() {
            section.push_str("\n\n");
        }
        section.push_str(&deferred);
    }
    if !mcp.is_empty() {
        if !section.is_empty() {
            section.push_str("\n\n");
        }
        section.push_str(&mcp);
    }

    let mut builder = PromptBuilder::new(TokenBudget::default(), 200000);
    builder.set_tools_prompt_section(section);
    let names: std::collections::HashSet<String> = registry
        .names()
        .into_iter()
        .chain(registry.deferred_catalog().into_iter().map(|(n, _)| n))
        .collect();
    builder.set_available_tools(names);
    let (static_p, _, _) = builder.build_system_message_split();

    let policy = session_context::policy_block();
    let few_shot: usize = builder
        .build_few_shot_messages()
        .iter()
        .map(|m| tc(&m.content.as_text()))
        .sum();
    let tools_json = serde_json::to_string(&tools).unwrap();

    let subtotal = tc(&policy) + tc(&static_p) + few_shot + tc(&tools_json);
    eprintln!(
        "greeting baseline local estimate: {subtotal} tokens (policy {}, static {}, fewshot {}, tools {})",
        tc(&policy),
        tc(&static_p),
        few_shot,
        tc(&tools_json)
    );

    // Local counter underestimates API prompt_tokens by ~1.3-1.6x. Keep the local
    // subtotal bounded so the real greeting input stays well below the old 13700.
    // 2026-11-26：新增 8 个延迟工具名（MCP 资源 2 + ask_user + schedule 5）进入
    // available-tools 清单，本地估算 +25 token（8400 → 8425）；同日再加入
    // 3 个 worktree 工具名（+75 → 8500）与 6 个 terminal 工具名（+128 → 8628）。
    // 均为有意的能力扩展，非基础提示词膨胀，故把护栏抬到 8650，仍严防数量级回归。
    // 2026-12-02：定时任务 5 个工具名与媒体生成的 2 个延迟工具名进入
    // available-tools 清单，本地估算 +112 → 8762；同样属于有意能力扩展，
    // 护栏抬到 8800，仍严防数量级回归。
    assert!(
        subtotal <= 8_800,
        "greeting baseline grew to {subtotal} local tokens; base prompt/tool schemas are ballooning again"
    );
    // MCP must be off in this baseline; a connected MCP server would blow the budget.
    assert!(
        mcp.is_empty(),
        "baseline test must run with no MCP servers connected"
    );
}
