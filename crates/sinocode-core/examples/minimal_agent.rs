// =============================================================================
// SinoCode Core SDK 示例 - 最小 Agent Loop
// =============================================================================
// 演示如何将 sinocode-core 作为库嵌入到自己的应用中，
// 创建一个最小的 AI Agent 循环。
//
// 运行方式：
//   cargo run --example minimal_agent --features "sinocode-core"
// =============================================================================

use sinocode_core::agent::AgentLoopConfig;
use sinocode_core::config::SinoCodeConfig;
use sinocode_core::session_store::SessionStore;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. 加载配置
    let config = SinoCodeConfig::load();
    println!("项目根目录: {:?}", config.general.project_root);

    // 2. 创建会话存储
    let _session_store = SessionStore::default_path()?;
    println!("会话存储已创建");

    // 3. 配置 Agent Loop
    let agent_config = AgentLoopConfig {
        max_iterations: 30,
        inference_timeout_secs: 60,
        auto_approve_low_risk: true,
        ..Default::default()
    };
    println!(
        "Agent Loop 配置: 最大迭代={}, 超时={}s",
        agent_config.max_iterations, agent_config.inference_timeout_secs
    );

    // 4. 展示状态机
    use sinocode_core::agent::AgentState;
    println!("\nAgent 状态机:");
    println!(
        "  初始状态: {} ({})",
        AgentState::Idle,
        AgentState::Idle.is_terminal()
    );
    println!(
        "  推理状态: {} (活跃: {})",
        AgentState::Inferring,
        AgentState::Inferring.is_active()
    );

    Ok(())
}
