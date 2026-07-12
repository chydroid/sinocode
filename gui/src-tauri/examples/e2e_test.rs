//! E2E 端到端测试：模拟用户发送任务的完整流程
//!
//! 使用方法：
//!   cargo run --example e2e_test --package cncoder-gui
//!   cargo run --example e2e_test --package cncoder-gui -- "你的测试消息"
//!
//! 此二进制会：
//! 1. 初始化日志系统（输出到 stderr）
//! 2. 加载用户配置 (~/.cncoder/config.toml)
//! 3. 根据配置创建提供商和路由器
//! 4. 创建 AgentLoop 并发送测试消息
//! 5. 实时打印所有事件（Token/Error/Done 等）
//! 6. 报告成功/失败及耗时

use cncoder_core::agent::{AgentLoop, AgentStreamEvent};
use cncoder_core::config::CnCoderConfig;
use cncoder_models::provider::{create_provider, ProviderConfig};
use cncoder_models::router::ModelRouter;
use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::types::ToolContext;
use std::sync::Arc;
use std::time::Instant;
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() {
    // ── 1. 初始化日志 ──
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("info,cncoder_core=debug,cncoder_models=debug")
            }),
        )
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr).with_target(true))
        .init();

    println!("=== CnCoder E2E 端到端测试 ===\n");
    let start = Instant::now();

    // ── 2. 加载配置 ──
    println!("[1/5] 加载配置...");
    let config = CnCoderConfig::load();
    println!("  默认提供商: {:?}", config.general.default_provider);
    println!("  默认模型: {:?}", config.general.default_model);
    println!("  已配置提供商数量: {}", config.general.providers.len());
    for p in &config.general.providers {
        let has_key = config.get_api_key(&p.name).is_some();
        println!(
            "    - {} (type={}, model={}, base_url={:?}, api_key={})",
            p.name,
            p.provider_type,
            p.model,
            p.base_url,
            if has_key { "已设置" } else { "未设置" }
        );
    }

    if config.general.providers.is_empty() && config.general.default_provider.is_empty() {
        eprintln!("\n[错误] 未配置任何提供商，请在 GUI 设置中配置一个模型提供商后重试。");
        std::process::exit(1);
    }

    // ── 3. 创建提供商和路由器 ──
    println!("\n[2/5] 创建提供商和路由器...");
    let mut router = ModelRouter::new();
    let mut provider_count = 0;

    // 收集所有需要注册的提供商条目
    let mut entries: Vec<(String, String, String, Option<String>)> = config
        .general
        .providers
        .iter()
        .map(|e| {
            (
                e.name.clone(),
                e.provider_type.clone(),
                e.model.clone(),
                e.base_url.clone(),
            )
        })
        .collect();

    // 如果 default_provider 不在 providers 列表中，添加它
    let default_provider = config.general.default_provider.clone();
    if !default_provider.is_empty()
        && !entries
            .iter()
            .any(|(name, _, _, _)| name.to_lowercase() == default_provider.to_lowercase())
    {
        let ptype = match default_provider.to_lowercase().as_str() {
            "openai" | "anthropic" | "deepseek" | "qwen" | "zhipu" | "wenxin" | "ollama"
            | "openrouter" | "groq" | "mistral" | "together" | "fireworks" | "cohere"
            | "moonshot" | "minimax" | "baichuan" | "stepfun" | "vllm" => {
                default_provider.to_lowercase()
            }
            "lmstudio" | "custom_openai" | "custom" => "openai".to_string(),
            "custom_anthropic" => "anthropic".to_string(),
            other => other.to_lowercase(),
        };
        entries.push((
            default_provider.clone(),
            ptype,
            config.general.default_model.clone(),
            None,
        ));
    }

    for (name, provider_type, model, base_url) in &entries {
        let api_key = config.get_api_key(name);
        let secret_key = config.api_keys.get(&format!("{}_secret", name)).cloned();

        let ptype_lower = provider_type.to_lowercase();
        let api_key_str = api_key.clone().unwrap_or_default();
        let secret_key_str = secret_key.unwrap_or_default();

        let provider_config = match ptype_lower.as_str() {
            "openai" => Some(ProviderConfig::openai(api_key_str)),
            "anthropic" => Some(ProviderConfig::anthropic(api_key_str)),
            "deepseek" => Some(ProviderConfig::deepseek(api_key_str)),
            "qwen" => Some(ProviderConfig::qwen(api_key_str)),
            "zhipu" => Some(ProviderConfig::zhipu(api_key_str)),
            "wenxin" => Some(ProviderConfig::wenxin(api_key_str, secret_key_str)),
            "ollama" => Some(ProviderConfig::ollama(model)),
            "openrouter" => Some(ProviderConfig::openrouter(api_key_str)),
            "groq" => Some(ProviderConfig::groq(api_key_str)),
            "mistral" => Some(ProviderConfig::mistral(api_key_str)),
            "together" => Some(ProviderConfig::together(api_key_str)),
            "fireworks" => Some(ProviderConfig::fireworks(api_key_str)),
            "cohere" => Some(ProviderConfig::cohere(api_key_str)),
            "moonshot" => Some(ProviderConfig::moonshot(api_key_str)),
            "minimax" => Some(ProviderConfig::minimax(api_key_str)),
            "baichuan" => Some(ProviderConfig::baichuan(api_key_str)),
            "stepfun" => Some(ProviderConfig::stepfun(api_key_str)),
            "vllm" => Some(ProviderConfig::vllm(model)),
            _ => None,
        };

        if let Some(mut pc) = provider_config {
            pc.default_model = model.clone();
            if let Some(url) = base_url {
                pc.base_url = url.clone();
            }

            println!(
                "  创建提供商: {} (type={}, model={}, base_url={})",
                name, ptype_lower, pc.default_model, pc.base_url
            );
            println!(
                "    api_key={} available_models={:?}",
                if pc.api_key.as_ref().map(|k| !k.is_empty()).unwrap_or(false) {
                    "已设置"
                } else {
                    "未设置"
                },
                pc.available_models
            );

            match create_provider(pc) {
                Ok(provider) => {
                    router.add_provider(name, provider, None);
                    provider_count += 1;
                    println!("    -> 注册成功");
                }
                Err(e) => {
                    println!("    -> 注册失败: {}", e);
                }
            }
        } else {
            println!("  跳过未知提供商类型: {} ({})", name, provider_type);
        }
    }

    // 设置默认提供商
    if !config.general.default_provider.is_empty() {
        router.set_default_provider(config.general.default_provider.clone());
        println!("  默认提供商: {}", config.general.default_provider);
    } else if provider_count > 0 {
        let first = router.list_providers()[0].to_string();
        router.set_default_provider(first.clone());
        println!("  默认提供商（自动）: {}", first);
    }

    if provider_count == 0 {
        eprintln!("\n[错误] 没有成功注册任何提供商");
        std::process::exit(1);
    }

    // 设置 RouterConfig（基于实际已注册的模型）
    {
        let default_name = router.default_provider_name().map(|s| s.to_string());
        if let Some(ref name) = default_name {
            if let Some(p) = router.get_provider(name) {
                let models = &p.config().available_models;
                if !models.is_empty() {
                    let primary = models[0].clone();
                    let simple = models
                        .iter()
                        .find(|m| {
                            let ml = m.to_lowercase();
                            ml.contains("flash")
                                || ml.contains("mini")
                                || ml.contains("turbo")
                                || ml.contains("haiku")
                                || ml.contains("speed")
                                || ml.contains("air")
                        })
                        .cloned()
                        .unwrap_or_else(|| primary.clone());
                    let route_cfg = cncoder_models::router::RouterConfig {
                        simple_model: simple,
                        medium_model: primary.clone(),
                        complex_model: primary.clone(),
                        exploration_model: primary.clone(),
                        user_override: None,
                    };
                    router.set_router_config(route_cfg);
                    println!("  RouterConfig 已设置");
                }
            }
        }
    }

    // ── 4. 创建 AgentLoop ──
    println!("\n[3/5] 创建 AgentLoop...");

    // 获取默认提供商
    let default_name = router
        .default_provider_name()
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            let names = router.list_providers();
            names[0].to_string()
        });
    let provider = router
        .get_provider(&default_name)
        .cloned()
        .expect("默认提供商应存在");

    println!(
        "  使用提供商: {} (model={})",
        default_name,
        provider.config().default_model
    );

    let agent_config = cncoder_core::agent::AgentLoopConfig::default();

    // 创建最小化的 ToolExecutor
    let registry = Arc::new(cncoder_tools::registry::ToolRegistry::default());
    let tool_context = ToolContext {
        working_dir: std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".".to_string()),
        plan_mode: false,
        skip_approval: true, // E2E 测试中跳过审批
        timeout_ms: 30_000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 120,
        os_sandbox_config: None,
        checkpoint_callback: None,
        edit_transaction_callback: None,
        skill_loader: None,
        output_callback: None,
        allowed_commands: None,
        tool_timeouts: Default::default(),
        permission_rules: Default::default(),
        protected_files: Default::default(),
    };
    let executor = Arc::new(ToolExecutor::new(registry, tool_context));

    let mut agent = AgentLoop::new(agent_config, provider, executor);
    agent.set_router(router);

    // 订阅事件
    let event_rx = agent.subscribe();

    // ── 5. 发送测试消息 ──
    let test_message = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "你好，请用一句话介绍你自己".to_string());

    println!("\n[4/5] 发送测试消息:");
    println!("  \"{}\"", test_message);
    println!("\n[5/5] 等待响应...\n");
    println!("--- 事件流开始 ---");

    // 在后台运行 agent
    let agent_handle = tokio::spawn(async move { agent.run(test_message).await });

    // 消费事件流
    let mut token_count = 0;
    let mut has_error = false;
    let mut error_msg = String::new();
    let mut has_done = false;
    let mut full_content = String::new();

    if let Some(mut rx) = event_rx {
        while let Some(event) = rx.recv().await {
            match &event {
                AgentStreamEvent::User { content } => {
                    println!("[事件] User: {:?}", content);
                }
                AgentStreamEvent::Token(token) => {
                    print!("{}", token);
                    token_count += 1;
                    full_content.push_str(token);
                    if token_count % 100 == 0 {
                        println!("\n[统计] 已收到 {} 个 token", token_count);
                    }
                }
                AgentStreamEvent::Thinking { content } => {
                    eprint!("\u{1b}[90m{}\u{1b}[0m", content);
                }
                AgentStreamEvent::StateChanged { from, to } => {
                    println!("\n[事件] StateChanged: {:?} -> {:?}", from, to);
                }
                AgentStreamEvent::InferenceComplete {
                    content,
                    has_tool_calls,
                    prompt_tokens,
                    completion_tokens,
                    model_name,
                    ..
                } => {
                    println!("\n[事件] InferenceComplete:");
                    println!("  模型: {:?}", model_name);
                    println!(
                        "  prompt_tokens={:?}, completion_tokens={:?}",
                        prompt_tokens, completion_tokens
                    );
                    println!("  has_tool_calls={}", has_tool_calls);
                    if !content.is_empty() {
                        println!("  内容长度: {} 字符", content.len());
                    }
                }
                AgentStreamEvent::Done { output } => {
                    println!("\n[事件] Done: {:?}", output);
                    has_done = true;
                }
                AgentStreamEvent::Error(msg) => {
                    println!("\n[事件] Error: {}", msg);
                    has_error = true;
                    error_msg = msg.clone();
                }
                AgentStreamEvent::ToolCallStarted {
                    call_id,
                    tool_name,
                    ..
                } => {
                    println!("\n[事件] ToolCallStarted: id={}, name={}", call_id, tool_name);
                }
                AgentStreamEvent::ToolCallFinished {
                    call_id,
                    tool_name,
                    success,
                    ..
                } => {
                    println!(
                        "[事件] ToolCallFinished: id={}, name={}, success={}",
                        call_id, tool_name, success
                    );
                }
                AgentStreamEvent::SessionStats {
                    total_input_tokens,
                    total_output_tokens,
                    total_cost_usd,
                    tool_call_count,
                    iteration_count,
                } => {
                    println!("\n[事件] SessionStats:");
                    println!(
                        "  input_tokens={}, output_tokens={}",
                        total_input_tokens, total_output_tokens
                    );
                    println!(
                        "  cost=${:.6}, tool_calls={}, iterations={}",
                        total_cost_usd, tool_call_count, iteration_count
                    );
                }
                _ => {
                    println!("[事件] {:?}", event);
                }
            }
        }
    }

    println!("\n--- 事件流结束 ---\n");

    // 等待 agent 完成
    let result = agent_handle.await;

    let elapsed = start.elapsed();
    println!("=== 测试结果 ===");
    println!("  耗时: {:.2}s", elapsed.as_secs_f64());
    println!("  Token 数: {}", token_count);
    println!("  有错误: {}", has_error);
    println!("  有 Done 事件: {}", has_done);

    if let Ok(Ok(output)) = &result {
        println!("  Agent 返回: {:?}", output);
        println!("\n[成功] 任务响应正常！");
        if !full_content.is_empty() {
            println!("\n--- 响应内容预览 ---");
            let preview: String = full_content.chars().take(500).collect();
            println!("{}", preview);
            if full_content.len() > 500 {
                println!("... (共 {} 字符)", full_content.len());
            }
        }
        std::process::exit(0);
    } else if let Ok(Err(e)) = &result {
        println!("  Agent 返回错误: {}", e);
        println!("\n[失败] Agent 运行返回错误");
        if has_error {
            println!("  错误事件: {}", error_msg);
        }
        std::process::exit(1);
    } else if let Err(e) = &result {
        println!("  Agent 任务异常: {}", e);
        println!("\n[失败] Agent 任务 panic 或被取消");
        std::process::exit(2);
    }
}
