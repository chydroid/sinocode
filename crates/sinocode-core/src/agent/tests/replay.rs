// =============================================================================
// SinoCode Core - 会话级重放快照（keyless）
// =============================================================================
//
// 目标（对照 DSH 的 `snapshots/` + `test:snapshot`）：
// 用**预先录制的模型响应**驱动真实 AgentLoop，断言最终消息链、工具结果、
// 请求次数与「模型可见面」（system prompt / 工具名）没有漂移。
//
// 与 DSH 的边界（诚实说明）：
// - 本模块的响应来自夹具（手写或由真实会话提取），**不发起网络请求**；
// - `SINOCODE_SNAPSHOT=update` 只刷新夹具里 `messages` / `tool_results` 的
//   断言片段（用于有意改变行为后人工复核），不是「连真实模型重新录制」；
//   真实录制需要 API key，单独立项；
// - 工具仍然真实执行（read_file/todo_write），夹具使用临时工作目录，
//   不依赖仓库里的真实文件。
//
// 夹具位置：`crates/sinocode-core/tests/fixtures/replay/*.json`
// 运行：`cargo test -p sinocode-core --lib replay`
// 调试：`SINOCODE_REPLAY_DEBUG=1` 打印每个夹具的实际消息链
// 刷新：`SINOCODE_SNAPSHOT=update` 重写 `messages` / `tool_results` 断言片段

use super::*;
use sinocode_models::error::ModelError;
use sinocode_models::types::{ContentBlock, MessageContent};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// =============================================================================
// 夹具结构
// =============================================================================

#[derive(Debug, Clone, serde::Deserialize)]
struct Fixture {
    name: String,
    prompt: String,
    /// 运行前写入临时工作目录的文件（相对路径）
    #[serde(default)]
    working_files: Vec<WorkingFile>,
    /// 覆盖 `AgentLoopConfig.max_inline_images`（默认 4）
    #[serde(default)]
    max_inline_images: Option<usize>,
    /// 覆盖 `AgentLoopConfig.max_inline_image_bytes`（默认 2MB）
    #[serde(default)]
    max_inline_image_bytes: Option<usize>,
    responses: Vec<ResponseSpec>,
    expect: Expect,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct WorkingFile {
    path: String,
    content: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ResponseSpec {
    Text {
        text: String,
    },
    ToolCall {
        call_id: String,
        name: String,
        arguments: serde_json::Value,
    },
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, Default)]
struct Expect {
    request_count: usize,
    #[serde(default)]
    messages: Vec<MessageExpect>,
    #[serde(default)]
    tool_results: Vec<ToolResultExpect>,
    #[serde(default)]
    system_prompt_contains: Vec<String>,
    #[serde(default)]
    tool_names_contains: Vec<String>,
    /// 每次请求里内联图片的**张数**（用于验证图片卸载投影）
    #[serde(default)]
    request_image_counts: Vec<usize>,
    /// 所有请求的可见文本里必须出现的片段（用于验证占位符/提示确实进入请求）
    #[serde(default)]
    request_text_contains: Vec<String>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct MessageExpect {
    role: String,
    contains: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct ToolResultExpect {
    tool_call_id: String,
    contains: String,
}

// =============================================================================
// 录制请求的重放器
// =============================================================================

#[derive(Debug, Default, Clone)]
struct RecordedRequest {
    system_prompt: String,
    message_roles: Vec<String>,
    tool_names: Vec<String>,
    image_count: usize,
    /// 本次请求所有消息的可见文本（拼接，用于片段断言）
    text: String,
}

/// 统计一组消息里的图片块数量
fn count_images(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .map(|m| match &m.content {
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter(|b| matches!(b, ContentBlock::Image { .. }))
                .count(),
            MessageContent::Text(_) => 0,
        })
        .sum()
}

struct ReplayProvider {
    config: ProviderConfig,
    responses: Mutex<VecDeque<ChatResponse>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl ReplayProvider {
    fn new(specs: &[ResponseSpec]) -> Self {
        Self {
            config: ProviderConfig::openai("replay-key"),
            responses: Mutex::new(specs.iter().map(to_response).collect()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn record(&self, request: &ChatRequest) {
        let system_prompt = request
            .messages
            .iter()
            .find(|m| m.role == "system")
            .map(|m| m.content.as_text())
            .unwrap_or_default();
        let tool_names = request
            .tools
            .as_ref()
            .map(|tools| tools.iter().map(|t| t.function.name.clone()).collect())
            .unwrap_or_default();
        let recorded = RecordedRequest {
            system_prompt,
            message_roles: request.messages.iter().map(|m| m.role.clone()).collect(),
            tool_names,
            image_count: count_images(&request.messages),
            text: request
                .messages
                .iter()
                .map(|m| m.content.as_text())
                .collect::<Vec<_>>()
                .join("\n"),
        };
        self.requests.lock().unwrap().push(recorded);
    }

    fn take_requests(&self) -> Vec<RecordedRequest> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

#[async_trait::async_trait]
impl ModelProvider for ReplayProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        self.record(&request);
        let mut queue = self.responses.lock().unwrap();
        queue.pop_front().ok_or_else(|| {
            ModelError::ApiError("重放队列已耗尽：夹具的 responses 少于实际请求次数".to_string())
        })
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

fn to_response(spec: &ResponseSpec) -> ChatResponse {
    let usage = Usage {
        cache_fields_reported: true,
        prompt_tokens: 10,
        completion_tokens: 20,
        total_tokens: 30,
        ..Default::default()
    };
    match spec {
        ResponseSpec::Text { text } => ChatResponse {
            capture: Default::default(),
            id: "replay".to_string(),
            model: "replay-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant(text),
                finish_reason: "stop".to_string(),
            }],
            usage,
            thinking: None,
        },
        ResponseSpec::ToolCall {
            call_id,
            name,
            arguments,
        } => ChatResponse {
            capture: Default::default(),
            id: "replay".to_string(),
            model: "replay-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant_with_tools(
                    "",
                    vec![ToolCall {
                        id: call_id.clone(),
                        call_type: "function".to_string(),
                        function: FunctionCall {
                            name: name.clone(),
                            arguments: arguments.to_string(),
                        },
                    }],
                ),
                finish_reason: "tool_calls".to_string(),
            }],
            usage,
            thinking: None,
        },
    }
}

// =============================================================================
// 实际观测面
// =============================================================================

#[derive(Debug, Default)]
struct Observed {
    request_count: usize,
    /// 每次请求的消息角色序列（用于验证「模型可见 == 已记录」的前缀不变量）
    request_roles: Vec<Vec<String>>,
    /// 每次请求的内联图片张数（验证图片卸载）
    request_image_counts: Vec<usize>,
    /// 所有请求的可见文本拼接（验证占位符等确实进入请求）
    request_text: String,
    message_roles: Vec<String>,
    message_texts: Vec<String>,
    /// (tool_call_id, 内容)
    tool_results: Vec<(String, String)>,
    system_prompt: String,
    tool_names: Vec<String>,
}

impl Observed {
    /// `messages` 必须从**真实用户轮**开始截取：`agent.run` 返回的历史包含
    /// 会话上下文 / 环境信息 / Git 快照 / few-shot 示例，这些随工作区变化，
    /// 不属于快照断言面。
    fn from_run(messages: &[ChatMessage], requests: &[RecordedRequest]) -> Self {
        let first = requests.first();
        Self {
            request_count: requests.len(),
            request_roles: requests.iter().map(|r| r.message_roles.clone()).collect(),
            request_image_counts: requests.iter().map(|r| r.image_count).collect(),
            request_text: requests
                .iter()
                .map(|r| r.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            message_roles: messages.iter().map(|m| m.role.clone()).collect(),
            message_texts: messages.iter().map(|m| m.content.as_text()).collect(),
            tool_results: messages
                .iter()
                .filter(|m| m.role == "tool")
                .map(|m| {
                    (
                        m.tool_call_id.clone().unwrap_or_default(),
                        m.content.as_text(),
                    )
                })
                .collect(),
            system_prompt: first.map(|r| r.system_prompt.clone()).unwrap_or_default(),
            tool_names: first.map(|r| r.tool_names.clone()).unwrap_or_default(),
        }
    }
}

// =============================================================================
// 执行与断言
// =============================================================================

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("replay")
}

fn load_fixtures() -> Vec<(PathBuf, Fixture)> {
    let dir = fixtures_dir();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("读取夹具目录失败 {}: {e}", dir.display()))
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    if let Ok(only) = std::env::var("SINOCODE_REPLAY_ONLY") {
        let only = only.trim().to_string();
        paths.retain(|p| {
            p.file_stem()
                .map(|s| s.to_string_lossy() == only)
                .unwrap_or(false)
        });
        assert!(
            !paths.is_empty(),
            "SINOCODE_REPLAY_ONLY={only} 没有匹配的夹具"
        );
    }
    assert!(!paths.is_empty(), "{} 下没有任何重放夹具", dir.display());

    paths
        .into_iter()
        .map(|path| {
            let raw = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("读取 {} 失败: {e}", path.display()));
            let fixture: Fixture = serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("解析 {} 失败: {e}", path.display()));
            (path, fixture)
        })
        .collect()
}

/// 把夹具里的 `${WORKDIR}` 替换成临时目录，便于工具参数引用真实绝对路径
fn substitute_workdir(value: &serde_json::Value, workdir: &Path) -> serde_json::Value {
    let encoded = workdir.to_string_lossy().replace('\\', "\\\\");
    let text = value.to_string().replace("${WORKDIR}", &encoded);
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("替换 ${{WORKDIR}} 后不是合法 JSON: {e}\n原文: {text}"))
}

fn build_agent(provider: Arc<ReplayProvider>, workdir: &Path, fixture: &Fixture) -> AgentLoop {
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        working_dir: workdir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));
    let mut config = AgentLoopConfig::default();
    if let Some(max_images) = fixture.max_inline_images {
        config.max_inline_images = max_images;
    }
    if let Some(max_bytes) = fixture.max_inline_image_bytes {
        config.max_inline_image_bytes = max_bytes;
    }
    AgentLoop::new(config, provider, executor)
}

fn preview(text: &str) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = one_line.chars().take(120).collect();
    if one_line.chars().count() > 120 {
        out.push('…');
    }
    out
}

async fn run_fixture(path: &Path, fixture: &Fixture) {
    let workdir = tempfile::tempdir().expect("创建临时工作目录失败");
    for file in &fixture.working_files {
        let target = workdir.path().join(&file.path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("创建夹具子目录失败");
        }
        std::fs::write(&target, &file.content).expect("写入夹具文件失败");
    }

    let resolved: Vec<ResponseSpec> = fixture
        .responses
        .iter()
        .map(|spec| match spec {
            ResponseSpec::ToolCall {
                call_id,
                name,
                arguments,
            } => ResponseSpec::ToolCall {
                call_id: call_id.clone(),
                name: name.clone(),
                arguments: substitute_workdir(arguments, workdir.path()),
            },
            other => other.clone(),
        })
        .collect();

    let provider = Arc::new(ReplayProvider::new(&resolved));
    let handle = Arc::clone(&provider);
    let agent = build_agent(provider, workdir.path(), fixture);

    let run = tokio::time::timeout(Duration::from_secs(60), agent.run(fixture.prompt.clone()))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "[{}] 重放超过 60s 未结束（疑似模型响应不足导致多轮重试/空转）",
                fixture.name
            )
        });
    let (_output, messages) =
        run.unwrap_or_else(|e| panic!("[{}] agent.run 失败: {e}", fixture.name));

    let requests = handle.take_requests();

    // 从真实用户轮开始截取；前面的会话上下文/环境/Git 快照/few-shot 示例
    // 随工作区变化，不应进入快照断言。
    let conversation_start = messages
        .iter()
        .position(|m| m.role == "user" && m.content.as_text().contains(&fixture.prompt))
        .unwrap_or_else(|| {
            panic!(
                "[{}] 返回的历史里找不到用户输入 {:?}",
                fixture.name, fixture.prompt
            )
        });
    let conversation = &messages[conversation_start..];
    let observed = Observed::from_run(conversation, &requests);

    if std::env::var("SINOCODE_REPLAY_DEBUG").as_deref() == Ok("1") {
        eprintln!(
            "=== [{}] requests={} ===",
            fixture.name, observed.request_count
        );
        for (i, (role, text)) in observed
            .message_roles
            .iter()
            .zip(observed.message_texts.iter())
            .enumerate()
        {
            eprintln!("[{i}] {role}: {}", preview(text));
        }
    }

    if std::env::var("SINOCODE_SNAPSHOT").as_deref() == Ok("update") {
        update_expect(path, fixture, &observed);
        return;
    }

    assert_fixture(fixture, &observed);
}

fn assert_fixture(fixture: &Fixture, observed: &Observed) {
    let label = &fixture.name;
    let expect = &fixture.expect;

    assert_eq!(
        observed.request_count, expect.request_count,
        "[{label}] 模型请求次数漂移：实际 {}，期望 {}",
        observed.request_count, expect.request_count
    );

    // 「模型可见 == 已记录」：每次请求都必须以 system 开头并带用户输入；
    // 第二次及以后的请求必须已经带上工具结果历史（否则说明工具结果没有回填）。
    for (i, roles) in observed.request_roles.iter().enumerate() {
        assert_eq!(
            roles.first().map(String::as_str),
            Some("system"),
            "[{label}] 第 {i} 次请求缺少 system 前缀，角色序列：{roles:?}"
        );
        assert!(
            roles.iter().any(|r| r == "user"),
            "[{label}] 第 {i} 次请求没有 user 消息，角色序列：{roles:?}"
        );
        if i > 0
            && matches!(
                fixture.responses.get(i - 1),
                Some(ResponseSpec::ToolCall { .. })
            )
        {
            assert!(
                roles.iter().any(|r| r == "tool"),
                "[{label}] 第 {i} 次请求没有带工具结果历史，角色序列：{roles:?}"
            );
        }
    }

    if !expect.messages.is_empty() {
        assert_eq!(
            observed.message_roles.len(),
            expect.messages.len(),
            "[{label}] 消息条数漂移：实际 {:?}",
            observed.message_roles
        );
        for (i, (actual_role, expected)) in observed
            .message_roles
            .iter()
            .zip(expect.messages.iter())
            .enumerate()
        {
            assert_eq!(
                actual_role, &expected.role,
                "[{label}] 第 {i} 条消息角色不符（实际全部角色：{:?}）",
                observed.message_roles
            );
            let text = &observed.message_texts[i];
            assert!(
                text.contains(&expected.contains),
                "[{label}] 第 {i} 条 {} 消息缺少片段 {:?}\n实际内容：{}",
                expected.role,
                expected.contains,
                preview(text)
            );
        }
    }

    if !expect.request_image_counts.is_empty() {
        assert_eq!(
            observed.request_image_counts, expect.request_image_counts,
            "[{label}] 每次请求的内联图片张数漂移（图片卸载投影可能失效）"
        );
    }

    for marker in &expect.request_text_contains {
        assert!(
            observed.request_text.contains(marker),
            "[{label}] 请求文本里缺少片段 {marker:?}（占位符/提示没有进入请求）"
        );
    }

    for expected in &expect.tool_results {
        let actual = observed
            .tool_results
            .iter()
            .find(|(id, _)| id == &expected.tool_call_id)
            .unwrap_or_else(|| {
                panic!(
                    "[{label}] 找不到 tool_call_id={} 的工具结果；实际：{:?}",
                    expected.tool_call_id,
                    observed
                        .tool_results
                        .iter()
                        .map(|(id, _)| id.clone())
                        .collect::<Vec<_>>()
                )
            });
        assert!(
            actual.1.contains(&expected.contains),
            "[{label}] 工具结果 {} 缺少片段 {:?}\n实际内容：{}",
            expected.tool_call_id,
            expected.contains,
            preview(&actual.1)
        );
    }

    for marker in &expect.system_prompt_contains {
        assert!(
            observed.system_prompt.contains(marker),
            "[{label}] system prompt 缺少标记 {:?}\n开头：{}",
            marker,
            preview(&observed.system_prompt)
        );
    }

    for name in &expect.tool_names_contains {
        assert!(
            observed.tool_names.iter().any(|n| n == name),
            "[{label}] 首个请求的工具 schema 缺少 {name}；实际：{:?}",
            observed.tool_names
        );
    }
}

/// `SINOCODE_SNAPSHOT=update`：把实际观测到的消息/工具结果写回夹具，供人工复核。
///
/// 只更新 `messages` / `tool_results` 两段（它们随行为变化），
/// `system_prompt_contains` / `tool_names_contains` 由人维护，避免把整段
/// system prompt 固化进夹具。
fn update_expect(path: &Path, fixture: &Fixture, observed: &Observed) {
    let messages: Vec<MessageExpect> = observed
        .message_roles
        .iter()
        .zip(observed.message_texts.iter())
        .map(|(role, text)| MessageExpect {
            role: role.clone(),
            contains: preview(text),
        })
        .collect();
    let tool_results: Vec<ToolResultExpect> = observed
        .tool_results
        .iter()
        .map(|(id, text)| ToolResultExpect {
            tool_call_id: id.clone(),
            contains: preview(text),
        })
        .collect();
    let updated = Expect {
        request_count: observed.request_count,
        messages,
        tool_results,
        system_prompt_contains: fixture.expect.system_prompt_contains.clone(),
        tool_names_contains: fixture.expect.tool_names_contains.clone(),
        request_image_counts: observed.request_image_counts.clone(),
        request_text_contains: fixture.expect.request_text_contains.clone(),
    };

    let raw = std::fs::read_to_string(path).expect("读取夹具失败");
    let mut value: serde_json::Value = serde_json::from_str(&raw).expect("夹具不是合法 JSON");
    value["expect"] = serde_json::to_value(&updated).expect("序列化 expect 失败");
    let pretty = serde_json::to_string_pretty(&value).expect("格式化夹具失败");
    std::fs::write(path, format!("{pretty}\n")).expect("写回夹具失败");
    eprintln!("[snapshot] 已更新 {}，请人工复核 diff", path.display());
}

#[test]
fn fixtures_are_parseable() {
    for (path, fixture) in load_fixtures() {
        assert!(!fixture.name.is_empty(), "{} 缺少 name", path.display());
        assert_eq!(
            fixture.name,
            path.file_stem().unwrap().to_string_lossy(),
            "{} 的 name 与文件名不一致（便于定位失败）",
            path.display()
        );
        assert!(
            !fixture.responses.is_empty(),
            "[{}] 至少要有一条 responses",
            fixture.name
        );
    }
}

#[tokio::test]
async fn replay_snapshots_match() {
    let fixtures = load_fixtures();
    for (path, fixture) in fixtures {
        run_fixture(&path, &fixture).await;
    }
}
