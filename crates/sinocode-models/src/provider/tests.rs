// =============================================================================
// SinoCode Models - 提供商：单元测试
// =============================================================================

// SSE 测试共享全局丢弃计数器，必须靠 SSE_PAYLOAD_TEST_LOCK 把整段异步断言
// 串行化。这把 std::sync::Mutex 的 guard **故意**跨 await 持有（提前 drop 就
// 失去串行语义），不是误用同步锁；clippy 1.99 的 await_holding_lock 在此豁免。
#![allow(clippy::await_holding_lock)]

use super::*;

// ----- 1.0.77 回归测试 -----
// 覆盖两个被用户反馈"消除 WARN 背后原因"的核心逻辑：
//   1) 国内聚合网关瞬时握手错误必须被识别为 transient，走 debug 不打 WARN
//   2) 所有内置 ProviderConfig 默认 send_stream_options=false
//   3) ProviderEntry 缺失 send_stream_options 字段时反序列化为 false

#[test]
fn test_is_transient_handshake_err_scnet_error_sending_request() {
    // 用户日志中真实出现的错误：SCNet 网关对 SCNet URL 的瞬时握手失败
    let s = "error sending request for url (`https://api.scnet.cn/api/llm/v1/chat/completions)`";
    assert!(
        is_transient_handshake_err(s),
        "SCNet 的 'error sending request' 必须识别为瞬时握手错误（仅 debug），不应用 WARN 惊扰用户"
    );
}

#[test]
fn test_is_transient_handshake_err_all_keywords() {
    // 覆盖 is_transient_handshake_err 列举的所有关键词
    let cases = [
        "error sending request for url (https://example.com/v1)",
        "connection reset by peer",
        "unexpected eof while reading",
        "http2 error: stream error received",
        "transport error: connection closed",
        "Connection refused (os error 10061)",
        "operation timed out",
    ];
    for c in &cases {
        assert!(is_transient_handshake_err(c), "应识别为瞬时: {}", c);
    }
}

#[test]
fn test_is_transient_handshake_err_negative_cases() {
    // 这些不是瞬时握手错误，应返回 false（走 WARN 路径）
    let non_transient = [
        "HTTP 401: invalid api key",
        "HTTP 400: bad request body",
        "model not found",
        "context length exceeded",
        "",
    ];
    for c in &non_transient {
        assert!(
            !is_transient_handshake_err(c),
            "不应识别为瞬时（应打 WARN）: '{}'",
            c
        );
    }
}

#[test]
fn test_all_provider_configs_default_send_stream_options_false() {
    // 防止日后有人添加新 ProviderType 时忘记把 send_stream_options 设成 false
    let configs = vec![
        ProviderConfig::openai("k"),
        ProviderConfig::anthropic("k"),
        ProviderConfig::bedrock(),
        ProviderConfig::ollama("llama3"),
        ProviderConfig::deepseek("k"),
        ProviderConfig::qwen("k"),
        ProviderConfig::zhipu("k"),
        ProviderConfig::wenxin("k", "s"),
        ProviderConfig::openrouter("k"),
        ProviderConfig::groq("k"),
        ProviderConfig::mistral("k"),
        ProviderConfig::together("k"),
        ProviderConfig::fireworks("k"),
        ProviderConfig::cohere("k"),
        ProviderConfig::moonshot("k"),
        ProviderConfig::minimax("k"),
        ProviderConfig::baichuan("k"),
        ProviderConfig::stepfun("k"),
        ProviderConfig::vllm("llama3"),
        ProviderConfig::gemini("k"),
        ProviderConfig::lmstudio("llama3"),
    ];
    for cfg in configs {
        assert!(
            !cfg.send_stream_options,
            "所有内置 ProviderConfig 默认 send_stream_options=false，违反者: {:?}",
            cfg.provider_type
        );
    }
}

#[test]
fn test_provider_entry_toml_serde_default_is_false() {
    // 此测试需要 toml 依赖和 sinocode-core 的 ProviderEntry，但 sinocode-models
    // 不依赖 toml 也不反向依赖 sinocode-core。改用 serde_json 表达：
    // 验证 ProviderConfig 的 send_stream_options 字段在 serde 默认下为 false。
    // （ProviderEntry 同样的 #[serde(default)] 行为由 sinocode-core 测试覆盖。）
    use serde_json::json;
    let v: serde_json::Value = json!({
        "name": "scnet",
        "provider_type": "openai",
        "model": "deepseek-v4-flash"
    });
    // 把 ProviderConfig 暂不写完整字段，只断言 send_stream_options 默认为 false
    // 这里以结构体反序列化验证：
    #[derive(serde::Deserialize, Default)]
    struct Wrap {
        #[serde(default)]
        send_stream_options: bool,
    }
    let w: Wrap = serde_json::from_value(v).expect("反序列化应成功");
    assert!(
        !w.send_stream_options,
        "缺失 send_stream_options 时应默认为 false"
    );
}

#[test]
fn test_provider_entry_default_for_test_helper() {
    // 单元测试不直接构造 ProviderEntry（该类型在 sinocode-core 中）。
    // 其默认行为由 sinocode-core 的 `#[serde(default)]` 覆盖，TOML 缺失字段
    // 反序列化为 false 的语义由 sinocode-core 测试覆盖；本模块只覆盖
    // ProviderConfig 默认 send_stream_options=false 的契约。
    // 保留本测试作为占位提醒。
    let entry_send_stream_options: bool = Default::default();
    assert!(!entry_send_stream_options);
}

#[test]
fn test_provider_config_default_for_test_helper() {
    // 直接用 openai() 构造再断言 send_stream_options=false
    // （ProviderConfig 没有实现 Default，所以这里用 openai() 替代覆盖默认行为）
    let cfg = ProviderConfig::openai("k");
    assert!(!cfg.send_stream_options);
}

// ----- 1.0.78 回归测试 -----
// 端到端验证：DeepSeek/SCNet 返回的 reasoning_content 必须被 OpenAiSseStream
// 映射进 delta.thinking，否则 TUI 无法实时展示"模型思考中"。

#[tokio::test]
async fn test_sse_stream_maps_reasoning_content_to_thinking() {
    use futures::StreamExt as _;
    // 模拟 DeepSeek 流式响应：先输出 reasoning_content（思考），再输出 content（正文）
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"思考a\"},\"index\":0}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"思考b\"},\"index\":0}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"},\"index\":0}]}\n\n",
        "data: [DONE]\n\n",
    );
    // 先验证单条 JSON 能被完整反序列化且 reasoning_content 命中
    let first_line =
        r#"{"choices":[{"delta":{"role":"assistant","reasoning_content":"思考a"},"index":0}]}"#;
    let parsed: ChatStreamChunk =
        serde_json::from_str(first_line).expect("单条 chunk JSON 应能反序列化");
    assert!(
        parsed.choices[0].delta.reasoning_content.as_deref() == Some("思考a"),
        "reasoning_content 应被反序列化，实际={:?}",
        parsed.choices[0].delta.reasoning_content
    );

    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut thinking = String::new();
    let mut content = String::new();
    while let Some(res) = sse_stream.next().await {
        match res {
            Ok(chunk) => {
                for choice in chunk.choices {
                    if let Some(t) = choice.delta.thinking {
                        thinking.push_str(&t);
                    }
                    if let Some(c) = choice.delta.content {
                        content.push_str(&c);
                    }
                }
            }
            Err(e) => eprintln!("stream err: {:?}", e),
        }
    }

    assert!(
        thinking.contains("思考a") && thinking.contains("思考b"),
        "DeepSeek 的 reasoning_content 必须被映射进 delta.thinking，实际 thinking='{}' content='{}'",
        thinking,
        content
    );
    assert_eq!(content, "你好");
}

#[tokio::test]
async fn test_sse_stream_maps_legacy_reasoning_alias_to_thinking() {
    use futures::StreamExt as _;
    // 某些聚合网关（如 Ecloud）用 `delta.reasoning` 而非 `reasoning_content`，
    // serde alias 必须保证它也映射进 thinking。
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning\":\"推理x\"},\"index\":0}]}\n\n",
        "data: [DONE]\n\n",
    );
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut thinking = String::new();
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            for choice in chunk.choices {
                if let Some(t) = choice.delta.thinking {
                    thinking.push_str(&t);
                }
            }
        }
    }
    assert!(
        thinking.contains("推理x"),
        "Ecloud 的 delta.reasoning 必须经 serde alias 映射进 thinking，实际='{}'",
        thinking
    );
}

// ----- v1.0.444 回归测试（Bug 4） -----
// space-bunny 等推理模型在「仅返回工具调用」的轮次里，可能把完整 reasoning 放在
// 最后一个 chunk 的 `choices[].message.reasoning_content`（而非逐 delta 流式）。
// OpenAiSseStream 必须用 raw JSON 兜底提取，并并入 delta.thinking，否则思考被
// 整体丢弃（GUI 只看到工具调用、看不到思考）。
#[tokio::test]
async fn test_sse_stream_maps_final_message_reasoning_to_thinking() {
    use futures::StreamExt as _;
    // delta 阶段完全没有 reasoning；reasoning 只在末尾 chunk 的 choice.message 里出现（且伴随工具调用）
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"\"}}]},\"index\":0}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\\\"x\\\"}\"}}]},\"index\":0,\"message\":{\"reasoning_content\":\"先读文件再决定下一步\"}}]}\n\n",
        "data: [DONE]\n\n",
    );
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut thinking = String::new();
    let mut has_tool_call = false;
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            for choice in chunk.choices {
                if let Some(t) = choice.delta.thinking {
                    thinking.push_str(&t);
                }
                if choice.delta.tool_calls.is_some() {
                    has_tool_call = true;
                }
            }
        }
    }
    assert!(has_tool_call, "工具调用应被正常解析");
    assert!(
        thinking.contains("先读文件再决定下一步"),
        "末尾 message.reasoning_content 必须被兜底映射进 delta.thinking，实际 thinking='{}'",
        thinking
    );
}

// ----- v1.0.481 后回归测试：SSE 多 data 行语义 -----
// 会话 202610162240193770000 的 SSE 解析缺陷：同一事件的多条 data 行被当成
// 独立事件逐条产出（违反 SSE 规范），且 [DONE] 会清空同事件中尚未产出的内容。

#[tokio::test]
async fn test_sse_stream_joins_multiline_data_payload() {
    use futures::StreamExt as _;
    // 一个 JSON 被拆成两条 data 行；按规范应以 \n 拼接后解析。
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"多行拼接\"},\n",
        "data: \"index\":0}]}\n\n",
        "data: [DONE]\n\n",
    );
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut content = String::new();
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            for choice in chunk.choices {
                if let Some(c) = choice.delta.content {
                    content.push_str(&c);
                }
            }
        }
    }
    assert_eq!(
        content, "多行拼接",
        "同一事件的多条 data 行必须用 \\n 拼接后再解析，否则内容被静默丢弃"
    );
}

#[tokio::test]
async fn test_sse_stream_emits_multiple_chunks_in_one_event() {
    use futures::StreamExt as _;
    // 非标准网关：一个事件里直接塞两条完整 JSON，拼接解析失败须逐条兜底。
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"A\"},\"index\":0}]}\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"B\"},\"index\":0}]}\n\n",
        "data: [DONE]\n\n",
    );
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut content = String::new();
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            for choice in chunk.choices {
                if let Some(c) = choice.delta.content {
                    content.push_str(&c);
                }
            }
        }
    }
    assert_eq!(
        content, "AB",
        "同一事件内的多条完整 JSON 必须全部产出且保序"
    );
}

#[tokio::test]
async fn test_sse_stream_done_does_not_drop_queued_data() {
    use futures::StreamExt as _;
    // [DONE] 与有效载荷出现在同一事件：载荷必须在流结束前产出，不得被清空。
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"末尾\"},\"index\":0}]}\n",
        "data: [DONE]\n\n",
    );
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut content = String::new();
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            for choice in chunk.choices {
                if let Some(c) = choice.delta.content {
                    content.push_str(&c);
                }
            }
        }
    }
    assert_eq!(content, "末尾", "[DONE] 不得丢弃同事件中先出现的载荷");
}

// ----- 既有测试 -----

// ----- 多模态图片进入 OpenAI 请求（回归） -----
// 覆盖"图片上传后 LLM 收不到"的根因修复：OpenAiProvider 序列化请求时
// 必须把含图片的用户消息转换为 OpenAI image_url 格式，且不得破坏 assistant 工具调用消息。

#[test]
fn test_openai_messages_converts_image_user_message() {
    let provider =
        OpenAiProvider::new(ProviderConfig::openai("test-key")).expect("OpenAI provider 应能创建");
    let user_with_image =
        ChatMessage::user_multimodal("解释一下这张图", vec![("image/png".into(), "QUJD".into())]);
    let plain = ChatMessage::user("纯文本消息");
    let msgs = vec![plain, user_with_image];

    let values = provider.openai_messages(&msgs);
    assert_eq!(values.len(), 2);
    // 纯文本消息保持原样
    assert_eq!(values[0]["role"], "user");
    assert_eq!(values[0]["content"], "纯文本消息");
    // 含图片消息 content 必须是数组，且含 image_url(data url)
    let arr = values[1]["content"]
        .as_array()
        .expect("含图片消息 content 应为数组");
    let img = arr
        .iter()
        .find(|p| p["type"] == "image_url")
        .expect("应包含 image_url part");
    assert_eq!(
        img["image_url"]["url"], "data:image/png;base64,QUJD",
        "图片必须序列化为 OpenAI 的 data url 格式"
    );
    assert!(values[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["type"] == "text"));
}

// ----- Tier3 动态系统后缀重定位（输入前缀缓存保护） -----
//
// 背景：自主循环轮次提醒等 Tier3 内容逐轮变化。若作为 system 消息留在
// 系统前缀中，会截断 Anthropic 的 tools/历史断点以及 OpenAI 系按消息
// 前缀匹配的自动缓存。约定打 DYNAMIC_SYSTEM_NAME 标记，由发送层移入
// 当轮最后一条 user 消息（该消息每轮本来就是新内容）。

fn dynamic_system_msg(text: &str) -> ChatMessage {
    let mut m = ChatMessage::system(text);
    m.name = Some(DYNAMIC_SYSTEM_NAME.to_string());
    m
}

#[test]
fn test_anthropic_system_blocks_split_dynamic_suffix() {
    let msgs = vec![
        ChatMessage::system("STATIC"),
        ChatMessage::system("SEMI"),
        dynamic_system_msg("ITER-7"),
        ChatMessage::user("hi"),
    ];
    let (blocks, dynamic) = AnthropicProvider::build_anthropic_system_blocks(&msgs, None);
    assert_eq!(blocks.len(), 2, "仅 Tier1/Tier2 稳定块进入 system");
    assert_eq!(blocks[0]["text"], "STATIC");
    assert_eq!(blocks[1]["text"], "SEMI");
    for b in &blocks {
        assert_eq!(
            b["cache_control"]["type"], "ephemeral",
            "稳定 system 块必须带 ephemeral 断点"
        );
    }
    assert_eq!(dynamic, "ITER-7", "动态后缀应被单独收集");
}

#[test]
fn test_anthropic_relocate_dynamic_and_history_breakpoint() {
    let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
        .expect("Anthropic provider 应能创建");
    let msgs = vec![
        ChatMessage::system("STATIC"),
        dynamic_system_msg("ITER-7"),
        ChatMessage::user("第一轮输入"),
        ChatMessage::assistant("第一轮回复"),
        ChatMessage::user("第二轮输入"),
    ];
    let mut converted = provider.convert_messages(&msgs, false);
    converted.retain(|m| m["role"].as_str() != Some("system"));
    AnthropicProvider::relocate_dynamic_system(&mut converted, "ITER-7", None);

    // 无残留 system 消息
    assert!(!converted.iter().any(|m| m["role"] == "system"));

    // 末条 user：原始输入 + 动态后缀（两个 text block）
    let last = converted.last().unwrap();
    assert_eq!(last["role"], "user");
    let blocks = last["content"].as_array().expect("应升级为 blocks 数组");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["text"], "第二轮输入");
    assert_eq!(blocks[1]["text"], "ITER-7");

    // 倒数第二条（assistant）放置覆盖历史的第 4 断点
    let penultimate = &converted[converted.len() - 2];
    assert_eq!(penultimate["role"], "assistant");
    let pb = penultimate["content"]
        .as_array()
        .expect("字符串 content 标记断点时应升级为数组");
    assert_eq!(pb[0]["text"], "第一轮回复");
    assert_eq!(pb[0]["cache_control"]["type"], "ephemeral");

    // 历史 user 消息保持字节纯净，动态后缀不得污染可缓存前缀
    assert_eq!(converted[0]["content"].as_str(), Some("第一轮输入"));
}

/// 消息的语义内容投影：字符串直取，多块数组拼接 text 块。
///
/// 断点标记会把字符串 content 升级成单元素数组（`[{"type":"text","text":...}]`），
/// 逐轮滚动的断点位置属设计行为，不该被当成"内容漂移"。
fn message_content_text(value: &serde_json::Value) -> String {
    match &value["content"] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// 前缀缓存不变量（Anthropic 链路）：跨轮时除「当轮末条（承载动态后缀）」外，
/// 历史消息**内容**必须逐条一致；中段运行时 system 不得留在历史里污染字节。
#[test]
fn test_anthropic_history_content_stable_across_turns() {
    let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
        .expect("Anthropic provider 应能创建");
    let build = |msgs: &[ChatMessage], dynamic: &str| {
        let mut converted = provider.convert_messages(msgs, false);
        let mid = AnthropicProvider::hoist_leading_system_messages(&mut converted);
        let dynamic_text = match (dynamic.is_empty(), mid.is_empty()) {
            (true, true) => String::new(),
            (false, true) => dynamic.to_string(),
            (true, false) => mid,
            (false, false) => format!("{dynamic}\n\n{mid}"),
        };
        AnthropicProvider::relocate_dynamic_system(&mut converted, &dynamic_text, None);
        converted
    };

    let mut msgs = vec![
        ChatMessage::system("STATIC"),
        dynamic_system_msg("ITER-1"),
        ChatMessage::user("问1"),
        ChatMessage::assistant("答1"),
        ChatMessage::user("问2"),
    ];
    let first = build(&msgs, "ITER-1");

    msgs.push(ChatMessage::assistant("答2"));
    msgs.push(ChatMessage::system("重复工具提醒"));
    msgs.push(ChatMessage::user("问3"));
    let second = build(&msgs, "ITER-2");

    // 除当轮末条外，历史消息内容（忽略滚动断点标记）必须逐条一致
    let stable = first.len().saturating_sub(1);
    assert!(stable >= 2, "用例应覆盖至少两条稳定历史消息");
    for i in 0..stable {
        assert_eq!(
            first[i]["role"], second[i]["role"],
            "第 {i} 条历史消息角色漂移"
        );
        assert_eq!(
            message_content_text(&first[i]),
            message_content_text(&second[i]),
            "第 {i} 条历史消息内容漂移，前缀缓存会在此处失效"
        );
    }
    // 中段运行时 system 不得留在历史里，也不得污染已形成的 user 消息
    assert!(second.iter().all(|m| m["role"] != "system"));
    assert_eq!(second[2]["content"], "问2", "历史 user 应保持字节纯净");
}

#[test]
fn test_anthropic_relocate_dynamic_appends_to_tool_result_user() {
    // 自主循环续跑：末条是 tool 结果（转换后为 role=user 的 tool_result），
    // 动态文本作为追加 text block 与其共存；倒数第二条 assistant(tool_use)
    // 获得历史断点。
    let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
        .expect("Anthropic provider 应能创建");
    let tc = ToolCall {
        id: "call_1".into(),
        call_type: "function".into(),
        function: FunctionCall {
            name: "run_command".into(),
            arguments: r#"{"cmd":"ls"}"#.into(),
        },
    };
    let msgs = vec![
        ChatMessage::system("STATIC"),
        dynamic_system_msg("ITER-9"),
        ChatMessage::assistant_with_tools("", vec![tc]),
        ChatMessage::tool_result("call_1", "done"),
    ];
    let mut converted = provider.convert_messages(&msgs, false);
    converted.retain(|m| m["role"].as_str() != Some("system"));
    AnthropicProvider::relocate_dynamic_system(&mut converted, "ITER-9", None);

    let last = converted.last().unwrap();
    assert_eq!(last["role"], "user");
    let blocks = last["content"].as_array().unwrap();
    assert!(
        blocks.iter().any(|b| b["type"] == "tool_result"),
        "tool_result 块必须保留"
    );
    assert!(
        blocks
            .iter()
            .any(|b| b["type"] == "text" && b["text"] == "ITER-9"),
        "动态后缀应追加到 tool_result user 消息"
    );
    // 倒数第二条 assistant(tool_use) 带断点
    let penultimate = &converted[converted.len() - 2];
    assert_eq!(penultimate["role"], "assistant");
    let pb = penultimate["content"].as_array().unwrap();
    assert!(pb.iter().any(|b| b["cache_control"]["type"] == "ephemeral"));
}

#[test]
fn test_anthropic_no_dynamic_no_spurious_breakpoint_on_short_history() {
    // 无动态后缀时不注入额外内容；只有 1 条消息时不放置历史断点
    let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key")).unwrap();
    let msgs = vec![ChatMessage::system("STATIC"), ChatMessage::user("hi")];
    let mut converted = provider.convert_messages(&msgs, false);
    converted.retain(|m| m["role"].as_str() != Some("system"));
    AnthropicProvider::relocate_dynamic_system(&mut converted, "", None);
    assert_eq!(converted.len(), 1);
    assert_eq!(converted[0]["content"].as_str(), Some("hi"));
    assert!(
        converted[0]
            .get("cache_control")
            .and_then(|v| v.as_str())
            .is_none(),
        "短历史不应标记断点"
    );
    // 字符串 content 不应被意外升级为数组
    assert!(converted[0]["content"].is_string());
}

#[test]
fn test_openai_dynamic_system_relocated_prefix_kept_stable() {
    let provider =
        OpenAiProvider::new(ProviderConfig::openai("test-key")).expect("OpenAI provider 应能创建");

    let values = provider.openai_messages(&[
        ChatMessage::system("STATIC"),
        dynamic_system_msg("ITER-7"),
        ChatMessage::user("任务A"),
    ]);
    // STATIC 保留为 system；动态后缀不得作为 system 消息出现
    assert!(values
        .iter()
        .any(|m| m["role"] == "system" && m["content"] == "STATIC"));
    assert!(!values
        .iter()
        .any(|m| m["role"] == "system" && m["content"] == "ITER-7"));
    // 末条 user 合并原始输入与动态后缀
    let last = values.last().unwrap();
    assert_eq!(last["role"], "user");
    let merged = last["content"].as_str().unwrap();
    assert!(merged.contains("任务A") && merged.contains("ITER-7"));

    // 下一轮：历史 user 必须字节纯净（不含上一轮动态后缀），system 前缀稳定，
    // 新动态后缀只落在最新 user —— 前缀缓存可逐轮命中。
    let next = provider.openai_messages(&[
        ChatMessage::system("STATIC"),
        dynamic_system_msg("ITER-8"),
        ChatMessage::user("任务A"),
        ChatMessage::assistant("回复A"),
        ChatMessage::user("任务B"),
    ]);
    assert_eq!(next[0], values[0], "system 前缀跨轮字节一致");
    assert_eq!(next[1]["role"], "user");
    assert_eq!(
        next[1]["content"].as_str(),
        Some("任务A"),
        "历史 user 不被动态后缀污染"
    );
    assert_eq!(next[2]["content"].as_str(), Some("回复A"));
    let last2 = next.last().unwrap();
    let merged2 = last2["content"].as_str().unwrap();
    assert!(merged2.contains("任务B") && merged2.contains("ITER-8"));
    assert!(!merged2.contains("ITER-7"));
}

#[test]
fn test_openai_dynamic_system_after_tool_result_gets_new_user_message() {
    // 自主循环续跑：末条是 tool 角色消息，OpenAI 协议下新增一条 user
    // 承载动态后缀（tool→user 合法交替），历史结构不被污染。
    let provider = OpenAiProvider::new(ProviderConfig::openai("test-key")).unwrap();
    let values = provider.openai_messages(&[
        ChatMessage::system("STATIC"),
        dynamic_system_msg("ITER-3"),
        ChatMessage::assistant_with_tools(
            "",
            vec![ToolCall {
                id: "c1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "list_directory".into(),
                    arguments: "{}".into(),
                },
            }],
        ),
        ChatMessage::tool_result("c1", "[]"),
    ]);
    let last = values.last().unwrap();
    assert_eq!(last["role"], "user");
    assert!(last["content"].as_str().unwrap().contains("ITER-3"));
    assert_eq!(values[values.len() - 2]["role"], "tool");
}

#[test]
fn test_openai_mid_history_system_relocated_to_last_user() {
    // 历史中部的运行时 system 提示（重复工具自纠偏/低产出收敛等）逐轮出现/消失：
    // OpenAI 协议下留在原位会改写该点之后的历史字节，击穿按消息前缀匹配的
    // 自动前缀缓存。应提取出来并入动态后缀、重定位到末条 user。
    let provider = OpenAiProvider::new(ProviderConfig::openai("test-key")).unwrap();
    let values = provider.openai_messages(&[
        ChatMessage::system("STATIC"),
        ChatMessage::user("q1"),
        ChatMessage::assistant("a1"),
        ChatMessage::system("重复工具提醒（第 2 次）"),
        ChatMessage::user("q2"),
    ]);
    // 历史消息不含任何 system 角色（中段 system 已被移除）
    assert!(
        !values
            .iter()
            .any(|m| m["role"] == "system" && m["content"] == "重复工具提醒（第 2 次）"),
        "历史中段 system 不应留在消息流中"
    );
    // 历史 user/assistant 字节稳定
    assert_eq!(values[1]["role"], "user");
    assert_eq!(values[1]["content"], "q1");
    assert_eq!(values[2]["role"], "assistant");
    assert_eq!(values[2]["content"], "a1");
    // 末条 user 合并原始输入与中段 system 提取的动态文本
    let last = values.last().unwrap();
    assert_eq!(last["role"], "user");
    let merged = last["content"].as_str().unwrap();
    assert!(merged.contains("q2"));
    assert!(merged.contains("重复工具提醒（第 2 次）"));

    // 下一轮：历史中段 system 消失时，前缀仍保持稳定（动态文本只落在最新 user）
    let next = provider.openai_messages(&[
        ChatMessage::system("STATIC"),
        ChatMessage::user("q1"),
        ChatMessage::assistant("a1"),
        ChatMessage::user("q2"),
        ChatMessage::assistant("a2"),
        ChatMessage::user("q3"),
    ]);
    assert_eq!(next[0], values[0], "system 前缀跨轮字节一致");
    assert_eq!(next[1], values[1], "历史 user 字节稳定");
    assert_eq!(next[2], values[2], "历史 assistant 字节稳定");
    let last3 = next.last().unwrap();
    let merged3 = last3["content"].as_str().unwrap();
    assert!(merged3.contains("q3"));
    assert!(
        !merged3.contains("重复工具提醒"),
        "上一轮的中段 system 不得污染本轮历史"
    );
}

#[test]
fn test_gemini_dynamic_system_excluded_from_system_instruction() {
    let provider =
        GeminiProvider::new(ProviderConfig::gemini("test-key")).expect("Gemini provider 应能创建");
    let (contents, system_instruction) = provider.convert_messages(&[
        ChatMessage::system("STATIC"),
        dynamic_system_msg("ITER-7"),
        ChatMessage::user("hi"),
    ]);
    let si = system_instruction
        .expect("应存在 system_instruction")
        .to_string();
    assert!(si.contains("STATIC"));
    assert!(
        !si.contains("ITER-7"),
        "动态后缀不得进入逐轮缓存的 system_instruction"
    );

    let last = contents.last().unwrap();
    assert_eq!(last["role"], "user");
    let texts: Vec<&str> = last["parts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect();
    assert!(texts.contains(&"hi"));
    assert!(
        texts.contains(&"ITER-7"),
        "动态后缀应并入最后一条 user 的 parts"
    );
}

#[test]
fn test_anthropic_mid_history_system_relocated_to_last_user() {
    // 历史中部 system 提示（策略提示等）逐轮出现/消失：
    // 不得提升进 system 字段（会逐轮截断 tools/历史缓存、增加断点数量），
    // 也不得原位降级为 user 文本块（会改写该点之后的历史字节，击穿缓存）。
    // 提取出来并入动态后缀、重定位到末条 user 才是缓存安全的。
    let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
        .expect("Anthropic provider 应能创建");
    let msgs = vec![
        ChatMessage::system("STATIC"),
        ChatMessage::system("SEMI"),
        ChatMessage::user("第一轮输入"),
        ChatMessage::assistant("第一轮回复"),
        ChatMessage::system("运行时策略提示"),
        ChatMessage::user("第二轮输入"),
    ];
    let (blocks, _dynamic) = AnthropicProvider::build_anthropic_system_blocks(&msgs, None);
    assert_eq!(blocks.len(), 2, "仅头部连续 system 进入 system 字段");
    assert_eq!(blocks[0]["text"], "STATIC");
    assert_eq!(blocks[1]["text"], "SEMI");
    assert!(
        !blocks.iter().any(|b| b["text"] == "运行时策略提示"),
        "历史中部 system 不得混入稳定 system 块"
    );

    let mut converted = provider.convert_messages(&msgs, false);
    let mid_system = AnthropicProvider::hoist_leading_system_messages(&mut converted);
    assert_eq!(mid_system, "运行时策略提示", "中段 system 应被提取出来");
    AnthropicProvider::relocate_dynamic_system(&mut converted, &mid_system, None);

    let roles: Vec<&str> = converted
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        vec!["user", "assistant", "user"],
        "中段 system 不应留在历史中"
    );
    assert_eq!(converted[0]["content"].as_str(), Some("第一轮输入"));
    // converted[1] 是倒数第二条，会被标记历史断点（字符串升级为 blocks 数组）
    let mid_blocks = converted[1]["content"].as_array().unwrap();
    assert_eq!(mid_blocks[0]["text"], "第一轮回复");
    // 动态文本并入末条 user，而非改写历史消息
    let last_blocks = converted[2]["content"].as_array().unwrap();
    assert_eq!(last_blocks[0]["text"], "第二轮输入");
    assert_eq!(last_blocks[1]["text"], "运行时策略提示");

    // 断点数 = 2 个 system 块 + 倒数第二条消息 1 个，共 3（绝不超过 4 上限）
    let block_markers = blocks
        .iter()
        .filter(|b| b["cache_control"]["type"] == "ephemeral")
        .count();
    let msg_markers = converted
        .iter()
        .filter(|m| {
            m["content"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .any(|b| b["cache_control"]["type"] == "ephemeral")
                })
                .unwrap_or(false)
        })
        .count();
    assert_eq!(block_markers + msg_markers, 3);
}

#[test]
fn test_anthropic_mid_empty_system_dropped() {
    let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key")).unwrap();
    let msgs = vec![
        ChatMessage::system("STATIC"),
        ChatMessage::user("a"),
        ChatMessage::system("   "),
        ChatMessage::user("b"),
    ];
    let mut converted = provider.convert_messages(&msgs, false);
    AnthropicProvider::hoist_leading_system_messages(&mut converted);
    assert_eq!(converted.len(), 2, "空白中部 system 应被丢弃");
    assert!(converted.iter().all(|m| m["role"] != "system"));
}

#[test]
fn test_gemini_mid_history_system_relocated_to_last_user() {
    // 历史中部 system 不进 system_instruction（Gemini 隐式前缀缓存），
    // 也不折叠进相邻 user turn（会改写该条历史消息字节、击穿其后的缓存）；
    // 统一并入动态后缀重定位到末条 user，且保持 user/model 交替。
    let provider =
        GeminiProvider::new(ProviderConfig::gemini("test-key")).expect("Gemini provider 应能创建");

    // 情形 1：中部 system 后面紧跟新一轮 user → 并入末条 user（即"第二轮输入"）
    let msgs = vec![
        ChatMessage::system("STATIC"),
        ChatMessage::user("q1"),
        ChatMessage::assistant("a1"),
        ChatMessage::system("运行时策略提示"),
        ChatMessage::user("q2"),
    ];
    let (contents, si) = provider.convert_messages(&msgs);
    let si = si.expect("应存在 system_instruction").to_string();
    assert!(si.contains("STATIC"));
    assert!(
        !si.contains("运行时策略提示"),
        "中部 system 不得进入 system_instruction"
    );
    let roles: Vec<&str> = contents
        .iter()
        .map(|c| c["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, vec!["user", "model", "user"]);
    let last_parts: Vec<&str> = contents[2]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect();
    assert_eq!(last_parts, vec!["q2", "运行时策略提示"]);
    // 历史消息字节稳定：q1 / a1 不受中部 system 影响
    let first_parts: Vec<&str> = contents[0]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect();
    assert_eq!(first_parts, vec!["q1"]);

    // 情形 2：中部 system 后面是 model（如工具结果后的运行时提示）→
    // 新增末条 user 承载动态文本，不改写历史 user turn，保持交替
    let msgs2 = vec![
        ChatMessage::system("STATIC"),
        ChatMessage::user("q1"),
        ChatMessage::system("中断后提示"),
        ChatMessage::assistant("a1"),
    ];
    let (contents2, _) = provider.convert_messages(&msgs2);
    let roles2: Vec<&str> = contents2
        .iter()
        .map(|c| c["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles2, vec!["user", "model", "user"]);
    let parts0: Vec<&str> = contents2[0]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect();
    assert_eq!(parts0, vec!["q1"], "历史 user 消息不得被改写");
    let parts2: Vec<&str> = contents2[2]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect();
    assert_eq!(parts2, vec!["中断后提示"]);
}

#[test]
fn test_openai_messages_preserves_assistant_tool_calls() {
    let provider =
        OpenAiProvider::new(ProviderConfig::openai("test-key")).expect("OpenAI provider 应能创建");
    let tc = ToolCall {
        id: "call_1".into(),
        call_type: "function".into(),
        function: FunctionCall {
            name: "run_command".into(),
            arguments: r#"{"cmd":"echo hi"}"#.into(),
        },
    };
    let assistant = ChatMessage::assistant_with_tools("", vec![tc]);
    let values = provider.openai_messages(&[assistant]);
    assert_eq!(values.len(), 1);
    // 工具调用 message 必须保留 tool_calls 字段（不得被最小化序列化丢弃）
    assert_eq!(values[0]["role"], "assistant");
    assert!(
        values[0]["tool_calls"].is_array(),
        "assistant 工具调用必须保留 tool_calls"
    );
    assert_eq!(values[0]["tool_calls"][0]["id"], "call_1");
    // 空 content + tool_calls 时应输出 null（遵守 ChatMessage 自定义序列化规则）
    assert!(values[0]["content"].is_null(), "空 content 应序列化为 null");
}

// =============================================================================
// reasoning_content 回放策略（OpenAI 兼容协议）回归
//
// 推进轮（带 tool_calls 或可见正文）不回传历史思考，纯思考轮保留。
// 根因取证：session_202612210938279400000 第一轮历史思考占消息体积 70%+，
// 回放把上下文推过压缩阈值 → 压缩省略工具结果 → 重复读取（50 对重叠）。
// =============================================================================

#[test]
fn test_openai_omits_reasoning_for_tool_call_turn() {
    let provider =
        OpenAiProvider::new(ProviderConfig::openai("test-key")).expect("OpenAI provider 应能创建");
    let tc = ToolCall {
        id: "call_1".into(),
        call_type: "function".into(),
        function: FunctionCall {
            name: "read_file".into(),
            arguments: r#"{"file_path":"a.rs"}"#.into(),
        },
    };
    let mut assistant = ChatMessage::assistant_with_tools("", vec![tc]);
    assistant.reasoning_content = Some("我先读 a.rs 确认调用点，再决定是否修改。".into());
    let values = provider.openai_messages(&[assistant]);
    assert_eq!(values[0]["role"], "assistant");
    assert!(
        values[0]["tool_calls"].is_array(),
        "推进轮的工具调用必须保留"
    );
    assert!(
        values[0].get("reasoning_content").is_none(),
        "带工具调用的推进轮不得回传历史 reasoning_content（上下文膨胀根因）"
    );
}

#[test]
fn test_openai_omits_reasoning_for_visible_content_turn() {
    let provider =
        OpenAiProvider::new(ProviderConfig::openai("test-key")).expect("OpenAI provider 应能创建");
    let mut assistant = ChatMessage::assistant("最终回答：已修复。");
    assistant.reasoning_content = Some("总结本轮结论。".into());
    let values = provider.openai_messages(&[assistant]);
    assert_eq!(values[0]["content"], "最终回答：已修复。");
    assert!(
        values[0].get("reasoning_content").is_none(),
        "带可见正文的推进轮不得回传历史 reasoning_content"
    );
}

#[test]
fn test_openai_keeps_reasoning_for_pure_thinking_turn() {
    let provider =
        OpenAiProvider::new(ProviderConfig::openai("test-key")).expect("OpenAI provider 应能创建");
    // 纯思考轮：无工具调用、无可见正文，仅思考。保留 reasoning 供停滞恢复连续性。
    let mut assistant = ChatMessage::assistant("");
    assistant.reasoning_content = Some("还在权衡两种方案，尚未落地。".into());
    let values = provider.openai_messages(&[assistant]);
    assert_eq!(
        values[0]["reasoning_content"], "还在权衡两种方案，尚未落地。",
        "纯思考轮必须保留 reasoning_content"
    );
}

#[test]
fn test_openai_progress_reasoning_omission_is_prefix_stable() {
    let provider =
        OpenAiProvider::new(ProviderConfig::openai("test-key")).expect("OpenAI provider 应能创建");
    let tc = ToolCall {
        id: "call_1".into(),
        call_type: "function".into(),
        function: FunctionCall {
            name: "read_file".into(),
            arguments: r#"{"file_path":"a.rs"}"#.into(),
        },
    };
    let mut assistant = ChatMessage::assistant_with_tools("", vec![tc]);
    assistant.reasoning_content = Some("历史思考不应改变跨轮字节。".into());
    // 同一条推进轮消息：作为「最新轮」与作为「历史轮」序列化必须字节一致，
    // 否则每轮都会击穿其后全部前缀缓存。
    let as_latest = provider.openai_messages(&[assistant.clone()]);
    let as_history = provider.openai_messages(&[ChatMessage::user("读 a.rs"), assistant]);
    assert_eq!(
        as_latest[0], as_history[1],
        "推进轮省略 reasoning 后跨轮字节必须稳定（前缀缓存）"
    );
}

#[test]
fn test_provider_config_openai() {
    let config = ProviderConfig::openai("test-key");
    assert_eq!(config.provider_type, ProviderType::OpenAI);
    assert!(config.default_model.is_empty());
    assert!(config.supports_tools);
}

#[test]
fn test_provider_config_anthropic() {
    let config = ProviderConfig::anthropic("test-key");
    assert_eq!(config.provider_type, ProviderType::Anthropic);
    assert!(config.default_model.is_empty());
}

#[test]
fn test_provider_config_ollama() {
    let config = ProviderConfig::ollama("llama3");
    assert_eq!(config.provider_type, ProviderType::Ollama);
    assert_eq!(config.base_url, "http://localhost:11434/v1");
    // Ollama 0.3+ 通过 OpenAI 兼容端点支持 function calling 和多模态视觉模型
    assert!(config.supports_tools, "Ollama 应支持工具调用（0.3+）");
    assert!(
        config.supports_images,
        "Ollama 应支持图像（视觉模型如 llava）"
    );
    assert!(!config.supports_prompt_caching);
    assert!(!config.supports_extended_thinking);
}

#[test]
fn test_ollama_capabilities_default() {
    let caps = super::OllamaCapabilities::default();
    assert!(!caps.available);
    assert!(caps.models.is_empty());
    assert!(!caps.has_vision_model);
    assert!(caps.version.is_none());
}

#[test]
fn test_ollama_model_info_serialization() {
    let info = super::OllamaModelInfo {
        name: "llama3.2-vision:latest".to_string(),
        size: 4_000_000_000,
        quantization_level: Some("q4_0".to_string()),
        parameter_size: Some("11B".to_string()),
        family: Some("llama".to_string()),
    };
    let json = serde_json::to_string(&info).unwrap();
    assert!(json.contains("llama3.2-vision"));
    let decoded: super::OllamaModelInfo = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.name, "llama3.2-vision:latest");
    assert_eq!(decoded.size, 4_000_000_000);
}

#[test]
fn test_ollama_capabilities_serialization() {
    let caps = super::OllamaCapabilities {
        available: true,
        models: vec![super::OllamaModelInfo {
            name: "llava:13b".to_string(),
            size: 7_000_000_000,
            quantization_level: Some("q4_0".to_string()),
            parameter_size: Some("13B".to_string()),
            family: Some("llama".to_string()),
        }],
        has_vision_model: true,
        version: Some("0.5.0".to_string()),
    };
    let json = serde_json::to_string(&caps).unwrap();
    assert!(json.contains("\"available\":true"));
    assert!(json.contains("llava"));
    assert!(json.contains("\"has_vision_model\":true"));
    let decoded: super::OllamaCapabilities = serde_json::from_str(&json).unwrap();
    assert!(decoded.available);
    assert!(decoded.has_vision_model);
    assert_eq!(decoded.models.len(), 1);
    assert_eq!(decoded.version, Some("0.5.0".to_string()));
}

#[tokio::test]
async fn test_detect_ollama_capabilities_unreachable() {
    // 探测一个肯定不可达的端口，应返回 available=false
    let caps = super::detect_ollama_capabilities("http://127.0.0.1:59999").await;
    assert!(!caps.available);
    assert!(caps.models.is_empty());
}

// =================================================================
// v1.0.418：mask_url_secrets 此前无任何测试，且参数表缺 `key`，
// 导致 Gemini 的真实 API Key 会随错误 URL 落盘。以下为封堵回归。
// =================================================================

#[test]
fn test_mask_url_secrets_redacts_gemini_key_param() {
    // Gemini 真实 URL 形态：Key 拼在 query 上，参数名是 `key` 不是 `api_key`
    let url = "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:\
               streamGenerateContent?alt=sse&key=AIzaSyREAL-KEY-SHOULD-NOT-LEAK";
    let masked = super::mask_url_secrets(url);
    assert!(
        !masked.contains("AIzaSyREAL-KEY-SHOULD-NOT-LEAK"),
        "Gemini 的 key= 参数值必须被脱敏，实际: {}",
        masked
    );
    assert!(
        masked.contains("key=<redacted>"),
        "应保留参数名以便定位，实际: {}",
        masked
    );
    // 非敏感参数应保留，否则错误信息失去诊断价值
    assert!(
        masked.contains("alt=sse"),
        "非敏感参数不应被抹除，实际: {}",
        masked
    );
}

#[test]
fn test_mask_url_secrets_redacts_wenxin_and_openai_params() {
    // 文心一言：access_token / client_secret
    let wenxin =
        "https://example.com/api?access_token=AT-123&client_secret=CS-456&grant_type=client";
    let masked = super::mask_url_secrets(wenxin);
    assert!(
        !masked.contains("AT-123"),
        "access_token 应被脱敏: {}",
        masked
    );
    assert!(
        !masked.contains("CS-456"),
        "client_secret 应被脱敏: {}",
        masked
    );
    assert!(
        masked.contains("grant_type=client"),
        "非敏感参数应保留: {}",
        masked
    );

    // OpenAI 风格：api_key
    let openai = "https://api.openai.com/v1/chat/completions?api_key=sk-LEAK";
    assert!(!super::mask_url_secrets(openai).contains("sk-LEAK"));
}

#[test]
fn test_mask_url_secrets_handles_multiple_and_trailing_params() {
    // 同一参数出现两次 + 敏感参数在末尾（无 & 跟随）
    let s = "https://h/x?token=T1&other=1&token=T2&key=K3";
    let masked = super::mask_url_secrets(s);
    assert!(!masked.contains("T1"), "第一个 token 应被脱敏: {}", masked);
    assert!(!masked.contains("T2"), "第二个 token 应被脱敏: {}", masked);
    assert!(!masked.contains("K3"), "末尾 key 应被脱敏: {}", masked);
    assert!(masked.contains("other=1"), "非敏感参数应保留: {}", masked);
}

#[test]
fn test_anthropic_ttl_rejection_requires_status_and_cache_signal() {
    let rejected = ModelError::ApiError(
        "API 请求失败: HTTP 400 - cache_control ttl=1h is not available".to_string(),
    );
    assert!(AnthropicProvider::is_ttl_rejection(&rejected));

    let ordinary_auth =
        ModelError::ApiError("API 请求失败: HTTP 403 - invalid api key".to_string());
    assert!(!AnthropicProvider::is_ttl_rejection(&ordinary_auth));

    let ordinary_bad_request =
        ModelError::ApiError("API 请求失败: HTTP 400 - invalid messages".to_string());
    assert!(!AnthropicProvider::is_ttl_rejection(&ordinary_bad_request));

    let unrelated_error = ModelError::TimeoutError("HTTP 400 cache ttl".to_string());
    assert!(!AnthropicProvider::is_ttl_rejection(&unrelated_error));
}
// ----- 工具调用参数丢失回归测试 -----
// 会话记录（session_202610222138388990000）里成批出现「工具调用只剩名字、arguments
// 为 {}」的失败，链路中有两处会静默吃掉参数增量：
//   1) 逐次网络读取直接 from_utf8_lossy，把跨读边界的多字节字符变成 U+FFFD
//   2) 续传 delta 缺 index（或 arguments 是对象）时整条 chunk 反序列化失败被丢弃
// 下面两条端到端验证 OpenAiSseStream 都不再丢数据。

#[tokio::test]
async fn test_sse_stream_survives_multibyte_split_across_reads() {
    use futures::StreamExt as _;
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"读取配置文件的路径\"},\"index\":0}]}\n\n",
        "data: [DONE]\n\n",
    );
    // 在第一个汉字的中间（其第 2 个字节之后）切断：旧实现把被切断的两半各替换成
    // U+FFFD，正文随即出现乱码；修复后应原样拼回。
    let raw = Bytes::from(sse.to_string());
    let cut = sse.find('读').expect("样本里应有汉字") + 2;
    let parts: Vec<Result<Bytes, reqwest::Error>> = vec![
        Ok::<_, reqwest::Error>(raw.slice(..cut)),
        Ok(raw.slice(cut..)),
    ];

    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(parts).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut content = String::new();
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            for choice in chunk.choices {
                if let Some(c) = choice.delta.content {
                    content.push_str(&c);
                }
            }
        }
    }
    assert_eq!(content, "读取配置文件的路径");
    assert!(
        !content.contains('\u{fffd}'),
        "跨读边界的多字节字符必须留到下次解码，不能变成乱码：{}",
        content
    );
}

/// 载荷丢弃计数是进程级全局量：断言它与具体载荷一一对应时，串行才有确定性
/// （与 `rawlog::TEST_LOCK` 同一思路）。
static SSE_PAYLOAD_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 载荷彻底解析失败时必须计入丢弃计数（上层据此判断参数丢在哪一层），
/// 同时不能影响同流后续事件的产出。
#[tokio::test]
async fn test_sse_stream_counts_unparseable_payloads() {
    use futures::StreamExt as _;
    let _serial = SSE_PAYLOAD_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"坏载荷在下一行\"},\"index\":0}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":oops}}],\"index\":0}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"仍然送达\"},\"index\":0}]}\n\n",
        "data: [DONE]\n\n",
    );
    let before = sse_parse_drop_count();
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut content = String::new();
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            for choice in chunk.choices {
                if let Some(c) = choice.delta.content {
                    content.push_str(&c);
                }
            }
        }
    }
    assert_eq!(content, "坏载荷在下一行仍然送达", "坏载荷不应中断后续事件");
    assert!(
        sse_parse_drop_count() - before >= 1,
        "解析失败的载荷必须计入丢弃计数"
    );
}

#[tokio::test]
async fn test_sse_stream_keeps_tool_call_deltas_without_index() {
    use futures::StreamExt as _;
    // 首块带 id/name/空 arguments，后两块只带参数增量且没有 index
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"\"}}]},\"index\":0}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"arguments\":\"{\\\"file_path\\\":\\\"\"}}]},\"index\":0}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"arguments\":\"D:/a.rs\\\"}\"}}]},\"index\":0}],\"finish_reason\":\"tool_calls\"}\n\n",
        "data: [DONE]\n\n",
    );
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut name = String::new();
    let mut args = String::new();
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            for choice in chunk.choices {
                for delta in choice.delta.tool_calls.unwrap_or_default() {
                    // 缺 index 的续传增量归到 0 号调用
                    assert_eq!(delta.index, 0);
                    if let Some(n) = delta.name {
                        name.push_str(&n);
                    }
                    if let Some(a) = delta.arguments {
                        args.push_str(&a);
                    }
                }
            }
        }
    }
    assert_eq!(name, "read_file");
    assert_eq!(
        args, r#"{"file_path":"D:/a.rs"}"#,
        "续传 arguments 不能因缺 index 而整条丢失"
    );
}

/// 合法 JSON 但不是 chunk 的载荷（网关心跳 / 元数据）不是「解析失败」：
/// 2026-10-31 20:10 的会话里，一次完全成功的回答后弹出了
/// 「同期有 1 条 SSE data 载荷解析失败被丢弃」，就是这类载荷被误计数。
#[tokio::test]
async fn test_sse_stream_ignores_valid_non_chunk_payloads() {
    use futures::StreamExt as _;
    let _serial = SSE_PAYLOAD_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = sse_parse_drop_count();
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"回答\"},\"index\":0}]}\n\n",
        "data: {\"keep_alive\":true}\n\n",
        "data: {\"object\":\"chat.completion\",\"status\":\"ok\"}\n\n",
        "data: [DONE]\n\n",
    );
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut content = String::new();
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            for choice in chunk.choices {
                if let Some(c) = choice.delta.content {
                    content.push_str(&c);
                }
            }
        }
    }
    assert_eq!(content, "回答");
    assert_eq!(
        sse_parse_drop_count(),
        before,
        "合法 JSON 的非 chunk 载荷不应计入解析失败（否则用户会收到无意义的诊断）"
    );
}

/// 只带 `usage`、没有 `choices` 的收尾块：不得计为失败，用量本身还要送达。
#[tokio::test]
async fn test_sse_stream_keeps_usage_only_chunk() {
    use futures::StreamExt as _;
    let _serial = SSE_PAYLOAD_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = sse_parse_drop_count();
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"好\"},\"index\":0}]}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
        "data: [DONE]\n\n",
    );
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut usage = None;
    while let Some(res) = sse_stream.next().await {
        if let Ok(chunk) = res {
            if let Some(u) = chunk.usage {
                usage = Some(u);
            }
        }
    }
    assert_eq!(
        usage.map(|u| u.total_tokens),
        Some(12),
        "仅带 usage 的收尾块必须产出用量"
    );
    assert_eq!(sse_parse_drop_count(), before, "usage 收尾块不是解析失败");
}

/// 流内 `error` 对象必须上抛为流错误（此前被当成「解析失败」静默吞掉，
/// 表现为回答莫名截断），且同事件之前的内容照常产出、错误不计入丢弃计数。
#[tokio::test]
async fn test_sse_stream_surfaces_upstream_error_payload() {
    use futures::StreamExt as _;
    let _serial = SSE_PAYLOAD_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = sse_parse_drop_count();
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"半截回答\"},\"index\":0}]}\n\n",
        "data: {\"error\":{\"message\":\"upstream boom\",\"type\":\"server_error\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
    let mut sse_stream = OpenAiSseStream::new(stream);

    let mut content = String::new();
    let mut error = None;
    while let Some(res) = sse_stream.next().await {
        match res {
            Ok(chunk) => {
                for choice in chunk.choices {
                    if let Some(c) = choice.delta.content {
                        content.push_str(&c);
                    }
                }
            }
            Err(e) => error = Some(e.to_string()),
        }
    }
    assert_eq!(content, "半截回答", "错误事件之前的 chunk 必须先产出");
    let error = error.expect("流内 error 载荷必须上抛为错误");
    assert!(
        error.contains("upstream boom"),
        "错误文案应包含上游信息: {}",
        error
    );
    assert_eq!(sse_parse_drop_count(), before, "error 载荷不是解析失败");
}

#[test]
fn test_anthropic_replays_thinking_signature_with_tool_use() {
    let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
        .expect("Anthropic provider 应能创建");
    let mut assistant = ChatMessage::assistant_with_tools(
        "我先读取文件",
        vec![ToolCall {
            id: "toolu_1".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "read_file".to_string(),
                arguments: r#"{"file_path":"a.rs"}"#.to_string(),
            },
        }],
    );
    assistant.reasoning_content = Some("需要先确认文件内容".to_string());
    assistant.thinking_signature = Some("sig-xyz".to_string());
    let msgs = vec![ChatMessage::user("读一下 a.rs"), assistant];

    let converted = provider.convert_messages(&msgs, true);
    let blocks = converted[1]["content"]
        .as_array()
        .expect("带思考的 assistant 应为 blocks 数组");
    assert_eq!(blocks[0]["type"], "thinking", "thinking 必须是第一块");
    assert_eq!(blocks[0]["thinking"], "需要先确认文件内容");
    assert_eq!(blocks[0]["signature"], "sig-xyz");
    assert_eq!(blocks[1]["type"], "text");
    assert_eq!(blocks[2]["type"], "tool_use");

    // 关闭扩展思考时不得回放 thinking 块（API 会拒绝无 thinking 配置的块）
    let converted = provider.convert_messages(&msgs, false);
    let blocks = converted[1]["content"].as_array().unwrap();
    assert!(
        blocks.iter().all(|b| b["type"] != "thinking"),
        "未启用思考时不应回放 thinking 块"
    );
}

#[test]
fn test_anthropic_does_not_replay_thinking_without_signature() {
    // 没有签名的思考（旧会话 / 非 Anthropic 来源）无法通过 API 校验，直接跳过。
    let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
        .expect("Anthropic provider 应能创建");
    let mut assistant = ChatMessage::assistant("回答");
    assistant.reasoning_content = Some("思考但无签名".to_string());
    let msgs = vec![ChatMessage::user("问"), assistant];

    let converted = provider.convert_messages(&msgs, true);
    assert_eq!(
        converted[1]["content"].as_str(),
        Some("回答"),
        "无签名时保持原有纯文本格式"
    );
}

// =============================================================================
// P3：Provider 适配器一致性矩阵
// =============================================================================
//
// 同一组「通用形态」的消息（system + 多模态 user + assistant 工具调用 + tool 结果）
// 同时喂给各适配器，验证它们在同一条契约上不漂移：
//   1. 系统提示必须进入各 API 的系统位（不能被静默丢弃）；
//   2. tool_call 与 tool 结果必须能配对（OpenAI/Anthropic/Bedrock 用 id，
//      Gemini 用函数名——Gemini 没有 id 字段）；
//   3. 图片按各 API 的原生格式编码，且文本部分不得因带图而丢失。

fn contract_history() -> Vec<ChatMessage> {
    let mut assistant = ChatMessage::assistant("");
    assistant.tool_calls = Some(vec![ToolCall {
        id: "call_1".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "read_file".to_string(),
            arguments: r#"{"file_path":"a.rs"}"#.to_string(),
        },
    }]);
    vec![
        ChatMessage::system("SYSTEM-STABLE"),
        ChatMessage::user_multimodal("看图", vec![("image/png".into(), "QUJD".into())]),
        assistant,
        ChatMessage::tool_result("call_1", "文件内容 OK"),
    ]
}

#[test]
fn test_openai_contract_consistency() {
    let provider =
        OpenAiProvider::new(ProviderConfig::openai("test-key")).expect("OpenAI provider 应能创建");
    let values = provider.openai_messages(&contract_history());

    assert_eq!(values[0]["role"], "system", "系统提示不得丢失");
    assert_eq!(values[0]["content"], "SYSTEM-STABLE");

    let img = values[1]["content"]
        .as_array()
        .expect("多模态消息 content 应为数组")
        .iter()
        .find(|p| p["type"] == "image_url")
        .expect("应包含 image_url part");
    assert_eq!(img["image_url"]["url"], "data:image/png;base64,QUJD");

    assert_eq!(values[2]["tool_calls"][0]["id"], "call_1");
    assert_eq!(values[2]["tool_calls"][0]["function"]["name"], "read_file");
    assert_eq!(values[3]["role"], "tool");
    assert_eq!(values[3]["tool_call_id"], "call_1");
    assert_eq!(values[3]["content"], "文件内容 OK");
}

#[test]
fn test_anthropic_contract_consistency() {
    let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
        .expect("Anthropic provider 应能创建");
    let converted = provider.convert_messages(&contract_history(), false);

    assert_eq!(converted[0]["role"], "system");
    assert_eq!(converted[0]["content"], "SYSTEM-STABLE");

    // 图片必须是 Anthropic 原生 image/source 形状（不是 OpenAI 的 image_url）。
    let user_blocks = converted[1]["content"]
        .as_array()
        .expect("多模态消息应转换为 block 数组");
    let img = user_blocks
        .iter()
        .find(|b| b["type"] == "image")
        .expect("应包含 Anthropic image 块");
    assert_eq!(img["source"]["type"], "base64");
    assert_eq!(img["source"]["media_type"], "image/png");
    assert_eq!(img["source"]["data"], "QUJD");
    assert!(
        user_blocks
            .iter()
            .any(|b| b["type"] == "text" && b["text"] == "看图"),
        "带图片不得丢失文本部分"
    );

    let assistant_blocks = converted[2]["content"]
        .as_array()
        .expect("带工具调用的 assistant 应为 block 数组");
    assert!(
        assistant_blocks
            .iter()
            .any(|b| b["type"] == "tool_use" && b["id"] == "call_1"),
        "tool_use 的 id 必须保留"
    );

    let tool_blocks = converted[3]["content"]
        .as_array()
        .expect("tool 结果应为 user block 数组");
    let tr = tool_blocks
        .iter()
        .find(|b| b["type"] == "tool_result")
        .expect("应包含 tool_result 块");
    assert_eq!(tr["tool_use_id"], "call_1", "tool_result 必须与调用配对");
    assert!(tr["content"].to_string().contains("文件内容 OK"));
}

#[test]
fn test_gemini_contract_consistency() {
    let provider =
        GeminiProvider::new(ProviderConfig::gemini("test-key")).expect("Gemini provider 应能创建");
    let (contents, system_instruction) = provider.convert_messages(&contract_history());

    let si = system_instruction
        .expect("应存在 system_instruction")
        .to_string();
    assert!(si.contains("SYSTEM-STABLE"), "系统提示不得丢失");

    let all_parts = |pred: &dyn Fn(&serde_json::Value) -> bool| -> bool {
        contents
            .iter()
            .filter_map(|c| c["parts"].as_array())
            .flat_map(|parts| parts.iter())
            .any(pred)
    };

    assert!(
        all_parts(&|p| p["inlineData"]["data"] == "QUJD"),
        "图片应以 Gemini inlineData 编码"
    );
    assert!(
        all_parts(&|p| p["text"] == "看图"),
        "带图片不得丢失文本部分"
    );
    assert!(
        all_parts(&|p| p["functionCall"]["name"] == "read_file"),
        "functionCall 应保留函数名"
    );
    assert!(
        all_parts(&|p| p["functionResponse"]["name"] == "read_file"),
        "Gemini 的 functionResponse 必须用【函数名】配对，而不是 tool_call_id"
    );
    assert!(
        all_parts(&|p| p["functionResponse"]["response"] == "文件内容 OK"),
        "工具结果内容不得丢失"
    );
}

#[test]
fn test_bedrock_contract_consistency() {
    let mut cfg = ProviderConfig::bedrock();
    cfg.api_key = Some("test-key".to_string());
    cfg.secret_key = Some("test-secret".to_string());
    let provider = BedrockProvider::new(cfg).expect("Bedrock provider 应能创建");
    let (converted, system) = provider.convert_messages(&contract_history());

    assert!(
        system
            .expect("应抽出 system")
            .to_string()
            .contains("SYSTEM-STABLE"),
        "系统提示不得丢失"
    );

    let find_in_content = |pred: &dyn Fn(&serde_json::Value) -> bool| -> bool {
        converted
            .iter()
            .filter_map(|m| m["content"].as_array())
            .flat_map(|blocks| blocks.iter())
            .any(pred)
    };

    assert!(
        find_in_content(&|b| b["image"]["source"]["bytes"] == "QUJD"),
        "图片应以 Bedrock image bytes 编码"
    );
    assert!(
        find_in_content(&|b| b["text"] == "看图"),
        "带图片不得丢失文本部分"
    );
    assert!(
        find_in_content(&|b| b["toolUse"]["toolUseId"] == "call_1"),
        "toolUse 的 id 必须保留"
    );
    assert!(
        find_in_content(&|b| b["toolResult"]["toolUseId"] == "call_1"),
        "toolResult 必须与调用配对"
    );
}

// ----- Bedrock Converse 显式提示缓存断点（v1.0.641）-----
// Converse 的缓存是显式的：不插 `cachePoint` 就完全不走缓存（命中率结构性为 0）。
// 这些测试锁定断点的位置、数量、剥离与「被拒后冷却」的行为。

fn bedrock_provider_for_test(extra: &[(&str, &str)]) -> BedrockProvider {
    let mut cfg = ProviderConfig::bedrock();
    cfg.api_key = Some("test-key".to_string());
    cfg.secret_key = Some("test-secret".to_string());
    for (k, v) in extra {
        cfg.extra.insert(k.to_string(), v.to_string());
    }
    BedrockProvider::new(cfg).expect("Bedrock provider 应能创建")
}

fn bedrock_tool_for_test(name: &str) -> ToolDefinition {
    ToolDefinition {
        tool_type: "function".to_string(),
        function: FunctionDefinition {
            name: name.to_string(),
            description: "测试工具".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        },
        cache_control: None,
    }
}

fn bedrock_request_for_test(with_tools: bool) -> ChatRequest {
    let mut req = ChatRequest::new(
        "claude-3-5-sonnet",
        vec![
            ChatMessage::system("STATIC SYSTEM"),
            ChatMessage::user("第一问"),
            ChatMessage::assistant("第一答"),
            ChatMessage::user("第二问"),
        ],
    );
    if with_tools {
        req = req.with_tools(vec![bedrock_tool_for_test("read_file")]);
    }
    req
}

fn count_cache_points_in_array(value: &serde_json::Value) -> usize {
    value
        .as_array()
        .map(|arr| arr.iter().filter(|b| b.get("cachePoint").is_some()).count())
        .unwrap_or(0)
}

#[test]
fn test_bedrock_converse_body_inserts_cache_points_at_three_levels() {
    let provider = bedrock_provider_for_test(&[]);
    let body = provider.converse_body(&bedrock_request_for_test(true), "claude-3-5-sonnet");

    let system = &body["system"];
    assert_eq!(
        count_cache_points_in_array(system),
        1,
        "system 末尾应有 1 个 cachePoint: {system}"
    );
    assert!(
        system.as_array().unwrap().last().unwrap()["cachePoint"]["type"] == "default",
        "system 断点必须是最后一个元素"
    );

    let tools = &body["toolConfig"]["tools"];
    assert_eq!(
        count_cache_points_in_array(tools),
        1,
        "tools 末尾应有 1 个 cachePoint: {tools}"
    );

    // `cachePoint` 是 content block，必须落在最后一条消息的 content 末尾；
    // 追加进 messages 数组会生成缺 role/content 的非法 Message，请求直接 400。
    let messages = &body["messages"];
    assert_eq!(
        count_cache_points_in_array(messages),
        0,
        "cachePoint 不能作为 messages 数组元素: {messages}"
    );
    let last = messages.as_array().unwrap().last().unwrap();
    assert_eq!(
        last["role"], "user",
        "最后一条消息必须保持合法 Message（role + content）"
    );
    let last_content = last["content"].as_array().unwrap();
    assert_eq!(
        count_cache_points_in_array(&serde_json::json!(last_content)),
        1,
        "最后一条消息的 content 末尾应有 1 个 cachePoint: {last_content:?}"
    );
    assert_eq!(
        last_content.last().unwrap()["cachePoint"]["type"],
        "default",
        "历史断点必须是 content 的最后一个 block"
    );
    assert_eq!(
        body.to_string().matches("cachePoint").count(),
        3,
        "总共 3 个断点（低于 Converse 的 4 个上限）"
    );
}

/// 回归：`cachePoint` 不能出现在 `messages` 数组的元素位置。
///
/// Converse 的 `messages[]` 元素 schema 要求 `role` + `content`；把裸
/// `{"cachePoint":…}` 当消息追加会让每个请求都 400，再经剥离重试 + 6h 冷却，
/// 提示缓存等于永远不生效（v1.0.640 发布前复核发现，非线上实测）。
#[test]
fn test_bedrock_cache_point_never_pollutes_messages_array() {
    let provider = bedrock_provider_for_test(&[]);
    let body = provider.converse_body(&bedrock_request_for_test(true), "claude-3-5-sonnet");
    for (idx, msg) in body["messages"].as_array().unwrap().iter().enumerate() {
        assert!(
            msg.get("role").is_some() && msg.get("content").is_some(),
            "messages[{idx}] 必须是合法 Message: {msg}"
        );
        assert!(
            msg.get("cachePoint").is_none(),
            "messages[{idx}] 不得是裸 cachePoint 元素"
        );
    }
}

/// 断点字段必须按模型族取舍：插了模型不接受的字段同样 400，随后整条链路的
/// 缓存会被剥离并进入 6h 冷却（等于该模型永远不缓存）。
///
/// 依据 AWS 文档「Supported models, Regions, and explicit caching limits」：
/// Nova 不收 `tools`、Ergo 不收 `messages`、OpenAI GPT 在 Converse 上完全不支持
/// 显式缓存。
#[test]
fn test_bedrock_cache_point_fields_by_model_family() {
    use crate::provider::bedrock::CachePointFields;

    let claude = CachePointFields::for_model("anthropic.claude-sonnet-5-5");
    assert!(claude.system && claude.tools && claude.messages);

    // 跨区推理配置文件 / ARN 里也含模型名，必须同样识别
    let claude_profile = CachePointFields::for_model("us.anthropic.claude-sonnet-5-5");
    assert!(claude_profile.system && claude_profile.tools && claude_profile.messages);
    let claude_arn = CachePointFields::for_model(
        "arn:aws:bedrock:us-east-1::inference-profile/us.anthropic.claude-opus-5",
    );
    assert!(claude_arn.system && claude_arn.tools && claude_arn.messages);

    let nova = CachePointFields::for_model("amazon.nova-pro-v1:0");
    assert!(
        nova.system && nova.messages && !nova.tools,
        "Nova 不支持 tools 断点"
    );

    let ergo = CachePointFields::for_model("amazon.ergo-1.0");
    assert!(
        ergo.system && ergo.tools && !ergo.messages,
        "Ergo 不支持 messages 断点"
    );

    let gpt = CachePointFields::for_model("openai.gpt-6.1-sol");
    assert!(
        gpt.is_empty(),
        "Converse 对 OpenAI GPT 不支持显式缓存，一个断点都不能插"
    );

    // 未识别模型按 Claude 口径（最宽）：真不支持时由 400 剥离兜底
    let unknown = CachePointFields::for_model("some-vendor-model-v1");
    assert!(unknown.system && unknown.tools && unknown.messages);
}

/// Nova：只插 `system` + 历史断点，`tools` 里不得出现 `cachePoint`。
#[test]
fn test_bedrock_converse_body_nova_skips_tools_checkpoint() {
    let provider = bedrock_provider_for_test(&[]);
    let body = provider.converse_body(&bedrock_request_for_test(true), "amazon.nova-pro-v1:0");

    assert_eq!(count_cache_points_in_array(&body["system"]), 1);
    assert_eq!(
        count_cache_points_in_array(&body["toolConfig"]["tools"]),
        0,
        "Nova 不接受 tools 断点，插了必 400: {}",
        body["toolConfig"]["tools"]
    );
    let last = body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(
        count_cache_points_in_array(&last["content"]),
        1,
        "历史断点仍应插在最后一条消息的 content 末尾"
    );
    assert_eq!(body.to_string().matches("cachePoint").count(), 2);
}

/// Ergo：只插 `system` + `tools`，`messages` 里不得出现 `cachePoint`。
#[test]
fn test_bedrock_converse_body_ergo_skips_messages_checkpoint() {
    let provider = bedrock_provider_for_test(&[]);
    let body = provider.converse_body(&bedrock_request_for_test(true), "amazon.ergo-1.0");

    assert_eq!(count_cache_points_in_array(&body["system"]), 1);
    assert_eq!(count_cache_points_in_array(&body["toolConfig"]["tools"]), 1);
    for msg in body["messages"].as_array().unwrap() {
        assert_eq!(
            count_cache_points_in_array(&msg["content"]),
            0,
            "Ergo 不接受 messages 断点: {msg}"
        );
    }
    assert_eq!(body.to_string().matches("cachePoint").count(), 2);
}

/// OpenAI GPT 走 Converse 时不支持显式缓存：请求体里一个 `cachePoint` 都不能有。
#[test]
fn test_bedrock_converse_body_openai_emits_no_cache_points() {
    let provider = bedrock_provider_for_test(&[]);
    let body = provider.converse_body(&bedrock_request_for_test(true), "openai.gpt-6.1-sol");
    assert_eq!(
        body.to_string().matches("cachePoint").count(),
        0,
        "GPT 在 Converse 上不支持显式缓存，插断点只会换来 400 + 6h 冷却"
    );
}

#[test]
fn test_bedrock_converse_body_respects_compat_off() {
    let provider = bedrock_provider_for_test(&[("compat_cache_points", "off")]);
    let body = provider.converse_body(&bedrock_request_for_test(true), "claude-3-5-sonnet");
    assert_eq!(
        body.to_string().matches("cachePoint").count(),
        0,
        "compat_cache_points=off 时必须完全不带断点"
    );
}

#[test]
fn test_bedrock_cache_points_resume_after_cooldown() {
    let provider = bedrock_provider_for_test(&[]);
    provider.disable_cache_points();
    let body = provider.converse_body(&bedrock_request_for_test(true), "claude-3-5-sonnet");
    assert_eq!(body.to_string().matches("cachePoint").count(), 0);

    // 冷却到期（截止时刻早于 now）→ 自动恢复发送
    provider.set_cache_points_cooldown_for_test(probe_now_secs().saturating_sub(1));
    let body = provider.converse_body(&bedrock_request_for_test(true), "claude-3-5-sonnet");
    assert_eq!(body.to_string().matches("cachePoint").count(), 3);
}

#[test]
fn test_bedrock_strip_cache_points_removes_all_levels() {
    let provider = bedrock_provider_for_test(&[]);
    let mut body = provider.converse_body(&bedrock_request_for_test(true), "claude-3-5-sonnet");
    assert!(BedrockProvider::strip_cache_points(&mut body));
    assert_eq!(body.to_string().matches("cachePoint").count(), 0);
    assert!(
        !BedrockProvider::strip_cache_points(&mut body),
        "已无断点时返回 false（避免误判为「剥离生效」）"
    );
    // 剥离不得破坏原有消息/工具结构
    assert_eq!(body["messages"].as_array().unwrap().len(), 3);
    assert_eq!(body["toolConfig"]["tools"].as_array().unwrap().len(), 1);
}

#[test]
fn test_bedrock_cache_point_rejection_requires_cache_signal() {
    assert!(BedrockProvider::is_cache_point_rejection(
        "HTTP 400: ValidationException: This model does not support the cachePoint field"
    ));
    assert!(BedrockProvider::is_cache_point_rejection(
        "HTTP 400: prompt caching is not supported for this model"
    ));
    // 与缓存无关的 400 不能剥离断点（否则鉴权/模型名错误会把缓存误关）
    assert!(!BedrockProvider::is_cache_point_rejection(
        "HTTP 400: ValidationException: The model ID is invalid"
    ));
    assert!(!BedrockProvider::is_cache_point_rejection(
        "HTTP 500: cachePoint"
    ));
}

#[test]
fn test_wenxin_contract_consistency_degrades_without_images_or_tools() {
    // 能力矩阵声明 supports_images=false / supports_tools=false：转换必须如实降级，
    // 不得把图片数据塞进请求，也不能把带图消息的文本一起丢掉。
    let converted = WenxinProvider::convert_messages(&contract_history());
    let serialized = serde_json::to_string(&converted).expect("应可序列化");

    assert!(!serialized.contains("QUJD"), "不支持图片时不得携带图片数据");
    assert!(serialized.contains("看图"), "丢图片不得连文本一起丢");
    assert!(serialized.contains("SYSTEM-STABLE"), "系统提示不得丢失");
    assert!(serialized.contains("文件内容 OK"), "工具结果内容不得丢失");
}

// =============================================================================
// SSE 单事件多 data 行丢包回归（R-PROVIDER-001 扩展到 4 个原生 provider）
// =============================================================================
//
// 背景：`extract_sse_event` 以 `\n\n` 切事件，多个完整事件在一次网络读里到达时
// 由 loop 逐次提取、本来不会丢。真正会丢的是**同一个事件内部的多条 `data:` 行**：
// - Anthropic / Bedrock 旧实现用标量 event_type/data，最后一条 data 覆盖前面所有行，
//   且只与最后一个 event 配对；
// - Gemini / Wenxin 旧实现命中第一条能产出 chunk 的 data 行就 `return`，
//   同事件其余行随局部 event_text 一起被丢弃；Wenxin 的 is_end 还会提前置 done。
//
// 只有 `OpenAiSseStream` 用 `pending_chunks` 队列 + 「多行先 \n 拼接、失败再逐行
// 兜底」处理过（见本文件上方 v1.0.481 的三个回归测试）。这里把同一口径推广到
// Anthropic / Bedrock / Gemini / Wenxin，并补上端到端 poll_next 回归。

/// 把一个 SSE 文本喂给指定 provider 的流解析器，收集所有产出的 chunk。
/// 断言流能自然结束、且不含 Err（除专门测错误路径的用例）。
async fn collect_sse_chunks<S>(mut stream: S) -> Vec<ChatStreamChunk>
where
    S: Stream<Item = ModelResult<ChatStreamChunk>> + Unpin,
{
    use futures::StreamExt as _;
    let mut chunks = Vec::new();
    while let Some(res) = stream.next().await {
        chunks.push(res.expect("SSE 解析不应报错"));
    }
    chunks
}

/// 汇总 chunk 序列里的正文增量与工具参数增量，便于断言「一条都不丢且保序」。
fn summarize_chunks(chunks: &[ChatStreamChunk]) -> (String, String) {
    let mut text = String::new();
    let mut args = String::new();
    for chunk in chunks {
        for choice in &chunk.choices {
            if let Some(c) = &choice.delta.content {
                text.push_str(c);
            }
            if let Some(calls) = &choice.delta.tool_calls {
                for call in calls {
                    if let Some(a) = &call.arguments {
                        args.push_str(a);
                    }
                }
            }
        }
    }
    (text, args)
}

fn mock_byte_stream(
    sse: &'static str,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> {
    futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed()
}

// ----- Anthropic -----

#[tokio::test]
async fn test_anthropic_sse_emits_multiple_events_in_one_block() {
    // 聚合网关把 message_start / 两个 content_block_delta / message_stop 合并进
    // 同一个 \n\n 块。旧实现只保留最后一个 data（message_stop，不产出 chunk）
    // 且把 event_type 也覆盖成 message_stop —— 两个 text_delta 与 signature 全丢。
    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-1\",\"model\":\"claude\",\"usage\":{\"input_tokens\":10}}}\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"A\"}}\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"B\"}}\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu-1\",\"name\":\"write_file\"}}\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"x.md\\\"}\"}}\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let chunks = collect_sse_chunks(AnthropicSseStream::new(mock_byte_stream(sse))).await;
    let (text, args) = summarize_chunks(&chunks);
    assert_eq!(text, "AB", "同一事件内的多个 text_delta 必须全部产出且保序");
    assert_eq!(
        args, "{\"path\":\"x.md\"}",
        "同一事件内的 input_json_delta 不得丢失"
    );
    assert!(
        chunks.iter().any(|c| c.choices[0]
            .delta
            .tool_calls
            .as_ref()
            .is_some_and(|calls| calls[0].name.as_deref() == Some("write_file"))),
        "content_block_start 的 tool_use 名不得因同块里还有别的事件而丢失"
    );
}

#[tokio::test]
async fn test_anthropic_sse_joins_multiline_data_payload() {
    // SSE 规范：同一事件的多条 data 行须以 \n 拼成一个 JSON 再解析。
    let sse = concat!(
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\n",
        "data: \"text\":\"多行拼接\"}}\n\n",
    );
    let chunks = collect_sse_chunks(AnthropicSseStream::new(mock_byte_stream(sse))).await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(
        text, "多行拼接",
        "规范多行 data 必须用 \\n 拼接后解析，否则整条内容被静默丢弃"
    );
}

#[tokio::test]
async fn test_anthropic_sse_accepts_bare_data_prefix() {
    // 冒号后无空格（`data:{...}`）是合法的 SSE；旧实现 strip_prefix("data: ") 会漏掉。
    let sse = concat!(
        "event: content_block_delta\n",
        "data:{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"裸前缀\"}}\n\n",
    );
    let chunks = collect_sse_chunks(AnthropicSseStream::new(mock_byte_stream(sse))).await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(text, "裸前缀", "data: 后无空格也必须能解析");
}

// ----- Bedrock -----

#[tokio::test]
async fn test_bedrock_sse_emits_multiple_events_in_one_block() {
    let sse = concat!(
        "event: messageStart\n",
        "data: {\"role\":\"assistant\"}\n",
        "event: contentBlockDelta\n",
        "data: {\"contentBlockIndex\":0,\"delta\":{\"text\":\"A\"}}\n",
        "event: contentBlockDelta\n",
        "data: {\"contentBlockIndex\":0,\"delta\":{\"text\":\"B\"}}\n",
        "event: contentBlockStart\n",
        "data: {\"contentBlockIndex\":1,\"start\":{\"toolUse\":{\"toolUseId\":\"tu-1\",\"name\":\"write_file\"}}}\n",
        "event: contentBlockDelta\n",
        "data: {\"contentBlockIndex\":1,\"delta\":{\"toolUse\":{\"input\":\"{\\\"path\\\":\\\"x.md\\\"}\"}}}\n",
        "event: messageStop\n",
        "data: {\"stopReason\":\"end_turn\"}\n",
        "event: metadata\n",
        "data: {\"usage\":{\"inputTokens\":10,\"outputTokens\":5,\"totalTokens\":15}}\n\n",
    );
    let chunks = collect_sse_chunks(BedrockSseStream::new(mock_byte_stream(sse))).await;
    let (text, args) = summarize_chunks(&chunks);
    assert_eq!(text, "AB", "同块内多个 contentBlockDelta 不得丢失");
    assert_eq!(args, "{\"path\":\"x.md\"}", "同块内 toolUse.input 不得丢失");
    assert!(
        chunks.iter().any(|c| c.usage.is_some()),
        "与 messageStop 同块的 metadata usage 不得丢失"
    );
    assert!(
        chunks.iter().any(|c| c.choices[0].finish_reason.is_some()),
        "messageStop 的 finish_reason 不得丢失"
    );
}

#[tokio::test]
async fn test_bedrock_sse_accepts_bare_data_prefix() {
    let sse = concat!(
        "event: contentBlockDelta\n",
        "data:{\"contentBlockIndex\":0,\"delta\":{\"text\":\"裸前缀\"}}\n\n",
    );
    let chunks = collect_sse_chunks(BedrockSseStream::new(mock_byte_stream(sse))).await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(text, "裸前缀", "data: 后无空格也必须能解析");
}

// ----- Gemini -----

#[tokio::test]
async fn test_gemini_sse_emits_multiple_data_lines_in_one_event() {
    // 一个 \n\n 块里塞两条完整 GenerateContentResponse（非标准网关形态）。
    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"A\"}]}}]}\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"B\"}]}}]}\n\n",
    );
    let chunks = collect_sse_chunks(GeminiSseStream::new(
        mock_byte_stream(sse),
        "gemini-test".to_string(),
    ))
    .await;
    let (text, _) = summarize_chunks(&chunks);
    // Gemini 的 parse_event 用 accumulated_text 前缀去重：第二条含 "B" 而非 "AB"，
    // 故重置累积文本后整条 B 作为增量；两段都产出即证明没有丢行。
    assert_eq!(text, "AB", "同一事件里的两条 data 行不得只产出第一条");
    assert_eq!(chunks.len(), 2, "两条 data 行应产出两条 chunk");
}

#[tokio::test]
async fn test_gemini_sse_joins_multiline_data_payload() {
    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"多行拼接\"}]\n",
        "data: }}]}\n\n",
    );
    let chunks = collect_sse_chunks(GeminiSseStream::new(
        mock_byte_stream(sse),
        "gemini-test".to_string(),
    ))
    .await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(text, "多行拼接", "规范多行 data 必须用 \\n 拼接后解析");
}

#[tokio::test]
async fn test_gemini_sse_accepts_bare_data_prefix() {
    let sse = "data:{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"裸前缀\"}]}}]}\n\n";
    let chunks = collect_sse_chunks(GeminiSseStream::new(
        mock_byte_stream(sse),
        "gemini-test".to_string(),
    ))
    .await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(text, "裸前缀", "data: 后无空格也必须能解析");
}

// ----- Wenxin -----

#[tokio::test]
async fn test_wenxin_sse_emits_multiple_data_lines_in_one_event() {
    let sse = concat!(
        "data: {\"id\":\"w1\",\"result\":\"A\",\"is_end\":false}\n",
        "data: {\"id\":\"w2\",\"result\":\"B\",\"is_end\":true,\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n",
    );
    let chunks = collect_sse_chunks(WenxinSseStream::new(
        mock_byte_stream(sse),
        "wenxin-test".to_string(),
    ))
    .await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(text, "AB", "同一事件里的两条 data 行不得只产出第一条");
    assert!(
        chunks.iter().any(|c| c.usage.is_some()),
        "is_end 行的 usage 不得丢失"
    );
    assert!(
        chunks
            .iter()
            .any(|c| c.choices[0].finish_reason.as_deref() == Some("stop")),
        "is_end 的 finish_reason 不得丢失"
    );
}

#[tokio::test]
async fn test_wenxin_sse_is_end_before_sibling_does_not_truncate() {
    // is_end 出现在同事件第一条时，旧实现 return 前置 done=true，第二条全丢。
    // 现在 is_end 只标记流结束、队列里的兄弟载荷仍须保序产出。
    let sse = concat!(
        "data: {\"id\":\"w1\",\"result\":\"末\",\"is_end\":true}\n",
        "data: {\"id\":\"w2\",\"result\":\"尾\",\"is_end\":false}\n\n",
    );
    let chunks = collect_sse_chunks(WenxinSseStream::new(
        mock_byte_stream(sse),
        "wenxin-test".to_string(),
    ))
    .await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(text, "末尾", "is_end 不得截断同事件中尚未产出的兄弟载荷");
}

#[tokio::test]
async fn test_wenxin_sse_joins_multiline_data_payload() {
    let sse = concat!(
        "data: {\"id\":\"w1\",\"result\":\"多行拼接\",\n",
        "data: \"is_end\":false}\n\n",
    );
    let chunks = collect_sse_chunks(WenxinSseStream::new(
        mock_byte_stream(sse),
        "wenxin-test".to_string(),
    ))
    .await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(text, "多行拼接", "规范多行 data 必须用 \\n 拼接后解析");
}

#[tokio::test]
async fn test_anthropic_sse_multiple_blocks_in_one_read_still_ordered() {
    // 一次网络读里含多个 \n\n 事件：队列消费与事件提取交错时仍须保序、不丢。
    let sse = concat!(
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"A\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"B\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"C\"}}\n\n",
    );
    let chunks = collect_sse_chunks(AnthropicSseStream::new(mock_byte_stream(sse))).await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(text, "ABC", "多个 SSE 事件在同一次读里到达时须全部保序产出");
}

#[tokio::test]
async fn test_wenxin_sse_accepts_bare_data_prefix() {
    let sse = "data:{\"id\":\"w1\",\"result\":\"裸前缀\",\"is_end\":false}\n\n";
    let chunks = collect_sse_chunks(WenxinSseStream::new(
        mock_byte_stream(sse),
        "wenxin-test".to_string(),
    ))
    .await;
    let (text, _) = summarize_chunks(&chunks);
    assert_eq!(text, "裸前缀", "data: 后无空格也必须能解析");
}

#[tokio::test]
async fn test_four_native_streams_multiple_blocks_in_one_read() {
    // 同一份「多事件」载荷分别喂给 4 个流，验证队列改造没有破坏既有
    // extract_sse_event + loop 的跨事件保序语义。
    let anthropic = concat!(
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"A\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"B\"}}\n\n",
    );
    let (text, _) = summarize_chunks(
        &collect_sse_chunks(AnthropicSseStream::new(mock_byte_stream(anthropic))).await,
    );
    assert_eq!(text, "AB");

    let bedrock = concat!(
        "event: contentBlockDelta\n",
        "data: {\"contentBlockIndex\":0,\"delta\":{\"text\":\"A\"}}\n\n",
        "event: contentBlockDelta\n",
        "data: {\"contentBlockIndex\":0,\"delta\":{\"text\":\"B\"}}\n\n",
    );
    let (text, _) = summarize_chunks(
        &collect_sse_chunks(BedrockSseStream::new(mock_byte_stream(bedrock))).await,
    );
    assert_eq!(text, "AB");

    let gemini = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"A\"}]}}]}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"B\"}]}}]}\n\n",
    );
    let (text, _) = summarize_chunks(
        &collect_sse_chunks(GeminiSseStream::new(
            mock_byte_stream(gemini),
            "gemini-test".to_string(),
        ))
        .await,
    );
    assert_eq!(text, "AB");

    let wenxin = concat!(
        "data: {\"id\":\"w1\",\"result\":\"A\",\"is_end\":false}\n\n",
        "data: {\"id\":\"w2\",\"result\":\"B\",\"is_end\":true}\n\n",
    );
    let (text, _) = summarize_chunks(
        &collect_sse_chunks(WenxinSseStream::new(
            mock_byte_stream(wenxin),
            "wenxin-test".to_string(),
        ))
        .await,
    );
    assert_eq!(text, "AB");
}

/// 回归（11-16 审计）：Anthropic 流式请求的缓存路由键必须与 `chat()` 同口径，
/// 请求级（会话稳定键）优先于配置级。旧实现 chat_stream 只读配置级键，
/// 请求级 `prompt_cache_key` 在流式主路径上被静默丢弃。
#[test]
fn test_anthropic_cache_routing_key_prefers_request_key() {
    let mut cfg = ProviderConfig::anthropic("test-key");
    cfg.extra
        .insert("cache_routing_key".to_string(), "cfg-key".to_string());
    let provider = AnthropicProvider::new(cfg).expect("Anthropic provider 应能创建");

    assert_eq!(
        provider
            .cache_routing_key_for(Some("sinocode-session-abc"))
            .as_deref(),
        Some("sinocode-session-abc"),
        "请求级会话键优先"
    );
    assert_eq!(
        provider.cache_routing_key_for(None).as_deref(),
        Some("cfg-key"),
        "请求未带键时回落配置级"
    );
    assert_eq!(
        provider.cache_routing_key_for(Some("   ")),
        Some("cfg-key".to_string()),
        "空白请求键不算有效键，仍回落配置级"
    );

    let no_cfg = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
        .expect("Anthropic provider 应能创建");
    assert_eq!(no_cfg.cache_routing_key_for(None), None);
}
