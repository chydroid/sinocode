// =============================================================================
// live 冒烟（默认永不触网）
// =============================================================================
// 仅当 SINOCODE_EVAL_LIVE=1 且配置了真实端点时才运行：
//   SINOCODE_EVAL_LIVE=1
//   SINOCODE_EVAL_API_KEY=...
//   SINOCODE_EVAL_BASE_URL=https://api.example.com/v1   (OpenAI 兼容)
//   SINOCODE_EVAL_MODEL=model-name
// CI 通过 workflow_dispatch 手动触发 evals-live job。
// =============================================================================

use sinocode_core::agent::{AgentLoop, AgentLoopConfig};
use sinocode_models::provider::{ModelProvider, OpenAiProvider, ProviderConfig};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;
use sinocode_tools::validation::AdditionalPropertiesPolicy;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::var("SINOCODE_EVAL_LIVE").as_deref() != Ok("1") {
        println!("跳过 live 冒烟：未设置 SINOCODE_EVAL_LIVE=1（默认不触网）");
        return Ok(());
    }

    let api_key = std::env::var("SINOCODE_EVAL_API_KEY")
        .map_err(|_| anyhow::anyhow!("缺少 SINOCODE_EVAL_API_KEY"))?;
    let base_url = std::env::var("SINOCODE_EVAL_BASE_URL")
        .map_err(|_| anyhow::anyhow!("缺少 SINOCODE_EVAL_BASE_URL"))?;
    let model = std::env::var("SINOCODE_EVAL_MODEL")
        .map_err(|_| anyhow::anyhow!("缺少 SINOCODE_EVAL_MODEL"))?;

    let mut pc = ProviderConfig::openai(&api_key);
    pc.base_url = base_url;
    pc.default_model = model.clone();
    pc.supports_tools = true;
    let provider: Arc<dyn ModelProvider> = Arc::new(OpenAiProvider::new(pc)?);

    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        skip_approval: true,
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new_with_policy(
        registry,
        context,
        AdditionalPropertiesPolicy::Lenient,
    ));

    let config = AgentLoopConfig {
        max_iterations: 1,
        ..Default::default()
    };
    let mut agent = AgentLoop::new(config, provider, executor);
    let mut receiver = agent.subscribe().expect("事件接收器");
    let handle = tokio::spawn(async move {
        agent
            .run("只回复两个字：OK（不要调用任何工具）".to_string())
            .await
    });

    let mut got_done = false;
    while let Some(event) = receiver.recv().await {
        if let sinocode_core::agent::AgentStreamEvent::Done { .. }
        | sinocode_core::agent::AgentStreamEvent::Error(_) = event
        {
            got_done = true;
            break;
        }
    }

    let (output, _messages) = handle.await??;
    println!("live 冒烟结束，终态事件收到: {got_done}，输出: {output:?}");
    Ok(())
}
