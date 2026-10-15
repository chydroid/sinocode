// =============================================================================
// 集成测试：自定义斜杠命令与自定义 Agent 加载链路验证
// =============================================================================
// 本测试验证从磁盘文件加载自定义命令和 Agent 的完整链路，
// 确保不是占位代码，每个环节都真实工作。

use sinocode_plugins::commands::{load_all_custom_commands, CustomCommand};
use sinocode_plugins::subagents::{load_all_custom_agents, CustomAgent};

#[test]
fn test_scenario_load_custom_commands() {
    let scenario_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("tests")
        .join("scenario");

    if !scenario_dir.exists() {
        eprintln!("测试场景目录不存在，跳过: {}", scenario_dir.display());
        return;
    }

    let commands = load_all_custom_commands(&scenario_dir);

    // 应该加载了至少 2 个命令
    assert!(
        commands.len() >= 2,
        "期望至少加载 2 个自定义命令，实际: {} 个",
        commands.len()
    );

    // 验证 greet 命令
    let greet = commands.iter().find(|c| c.name == "greet");
    assert!(greet.is_some(), "未找到 greet 命令");
    let greet = greet.unwrap();
    assert_eq!(greet.description, "问候命令，向指定名称打招呼");
    assert_eq!(greet.argument_hint.as_deref(), Some("[name]"));
    assert!(greet.prompt.contains("$ARGUMENTS"));

    // 验证 render_prompt 真实替换
    let rendered = greet.render_prompt("世界");
    assert!(rendered.contains("世界"));
    assert!(!rendered.contains("$ARGUMENTS"));

    // 验证 review 命令
    let review = commands.iter().find(|c| c.name == "review");
    assert!(review.is_some(), "未找到 review 命令");
    let review = review.unwrap();
    assert_eq!(
        review.allowed_tools,
        Some(vec![
            "read_file".to_string(),
            "grep".to_string(),
            "glob".to_string()
        ])
    );

    println!("✓ 自定义命令加载测试通过 ({} 个命令)", commands.len());
}

#[test]
fn test_scenario_load_custom_agents() {
    let scenario_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("tests")
        .join("scenario");

    if !scenario_dir.exists() {
        eprintln!("测试场景目录不存在，跳过: {}", scenario_dir.display());
        return;
    }

    let agents = load_all_custom_agents(&scenario_dir);

    // 应该加载了至少 2 个 Agent
    assert!(
        agents.len() >= 2,
        "期望至少加载 2 个自定义 Agent，实际: {} 个",
        agents.len()
    );

    // 验证 reviewer Agent
    let reviewer = agents.iter().find(|a| a.name == "reviewer");
    assert!(reviewer.is_some(), "未找到 reviewer Agent");
    let reviewer = reviewer.unwrap();
    assert_eq!(
        reviewer.description,
        "资深代码审查专家，关注代码质量与最佳实践"
    );
    assert_eq!(
        reviewer.allowed_tools,
        Some(vec![
            "read_file".to_string(),
            "grep".to_string(),
            "glob".to_string()
        ])
    );
    assert_eq!(reviewer.model.as_deref(), Some("deepseek-chat"));
    assert!(reviewer.system_prompt.contains("代码审查专家"));
    assert!(reviewer.system_prompt.contains("$ARGUMENTS"));

    // 验证 render_prompt
    let rendered = reviewer.render_prompt("src/main.rs");
    assert!(rendered.contains("src/main.rs"));
    assert!(!rendered.contains("$ARGUMENTS"));

    // 验证 translator Agent
    let translator = agents.iter().find(|a| a.name == "translator");
    assert!(translator.is_some(), "未找到 translator Agent");
    let translator = translator.unwrap();
    assert_eq!(translator.description, "专业翻译 Agent，支持中英互译");
    assert!(translator.model.is_none());
    assert!(translator.allowed_tools.is_none());

    println!("✓ 自定义 Agent 加载测试通过 ({} 个 Agent)", agents.len());
}

#[test]
fn test_scenario_command_frontmatter_parsing() {
    let scenario_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("tests")
        .join("scenario");

    if !scenario_dir.exists() {
        return;
    }

    let greet_file = scenario_dir
        .join(".sinocode")
        .join("commands")
        .join("greet.md");
    assert!(greet_file.exists(), "greet.md 文件不存在");

    // 直接从文件加载，验证 frontmatter 解析
    let cmd = CustomCommand::from_file(&greet_file).unwrap();
    assert_eq!(cmd.name, "greet");
    assert!(!cmd.description.is_empty());
    assert!(!cmd.prompt.is_empty());
    assert!(cmd.prompt.contains("$ARGUMENTS"));

    println!("✓ Frontmatter 解析测试通过");
}

#[test]
fn test_scenario_agent_frontmatter_parsing() {
    let scenario_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("tests")
        .join("scenario");

    if !scenario_dir.exists() {
        return;
    }

    let reviewer_file = scenario_dir
        .join(".sinocode")
        .join("agents")
        .join("reviewer.md");
    assert!(reviewer_file.exists(), "reviewer.md 文件不存在");

    // 直接从文件加载
    let agent = CustomAgent::from_file(&reviewer_file).unwrap();
    assert_eq!(agent.name, "reviewer");
    assert_eq!(agent.model.as_deref(), Some("deepseek-chat"));
    assert!(agent.allowed_tools.is_some());
    assert!(agent.system_prompt.contains("代码审查专家"));

    println!("✓ Agent Frontmatter 解析测试通过");
}
