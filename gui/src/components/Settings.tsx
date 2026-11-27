import { useState, useEffect, useCallback, useRef, useMemo } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { toast } from "./Toast";
import { ConfirmDialog } from "./ConfirmDialog";
import { UpdateSettings } from "./UpdateSettings";
import PluginSettingsSection from "./PluginSettingsSection";
import {
  FiX,
  FiLoader,
  FiAlertCircle,
  FiCheck,
  FiCpu,
  FiZap,
  FiShield,
  FiServer,
  FiEye,
  FiFolder,
  FiKey,
  FiPlus,
  FiTrash2,
  FiRefreshCw,
  FiEdit,
  FiCircle,
  FiStar,
  FiCommand,
  FiSave,
  FiWifi,
  FiChevronUp,
  FiChevronDown,
  FiTool,
  FiPlay,
  FiArrowDown,
  FiMessageCircle,
  FiSettings,
  FiGitMerge,
  FiPackage,
  FiMenu,
} from "react-icons/fi";
import { invoke } from "@tauri-apps/api/core";
import type { AppConfig, ToolInfo } from "../types";
import { SETTINGS_TAB_STORAGE_KEY } from "../types";
import { useTheme } from "../hooks/useTheme";
import { parseOutputStyle } from "../utils/settingsParsers";
import { buildSelectModelGroups } from "../utils/modelGroups";
import { useI18n, type Language, type TranslationKey } from "../i18n";
import MessageChannelsSettingsSection from "./MessageChannelsSettingsSection";
import { applyAccentColor, DEFAULT_ACCENT, normalizeAccent } from "../services/accentColor";
import { ProviderKeyPool, AddKeyButton, keyPoolOf, withFirstKey } from "./ProviderKeyPool";
import { HotkeysPanel } from "./HotkeysPanel";
import type { HotkeyBindings } from "../utils/hotkeys";

interface SettingsProps {
  onClose: () => void;
}

type SettingKey =
  | "default_model"
  | "default_provider"
  | "base_url"
  | "context_window"
  | "inference_timeout_secs"
  | "compaction_threshold"
  | "plan_mode"
  | "auto_approve_low_risk"
  | "max_iterations"
  | "auto_review"
  | "stream_idle_timeout_secs"
  | "command_idle_timeout_secs"
  | "thinking_only_timeout_secs"
  | "no_content_wall_clock_timeout_secs"
  | "output_style"
  | "custom_instructions"
  | "agent_effort_level"
  | "trusted_tools"
  | "tool_permissions"
  | "allowed_commands"
  | "network_enabled"
  | "strict_mode"
  | "server_host"
  | "server_port"
  | "theme"
  | "language"
  | "project_root"
  | "auto_lint_after_edit"
  | "auto_test_after_edit"
  | "auto_commit_after_task"
  | "auto_fix_after_edit"
  | "permission_mode"
  | "show_international_models"
  | "reasoning_preview_len"
  | "collapse_completed_process"
  | "accent_color"
  | "send_enter_mode"
  | "gui_hotkeys";

type TabId = "model" | "agent" | "security" | "tools" | "server" | "appearance" | "project" | "mcp" | "plugins" | "hooks" | "update" | "channels" | "shortcuts" | "environment";

interface TabDef {
  id: TabId;
  labelKey: TranslationKey;
  icon: React.ReactNode;
}

const TABS: TabDef[] = [
  { id: "model", labelKey: "settings.tab.model", icon: <FiCpu className="w-4 h-4" /> },
  { id: "agent", labelKey: "settings.tab.agent", icon: <FiZap className="w-4 h-4" /> },
  { id: "security", labelKey: "settings.tab.security", icon: <FiShield className="w-4 h-4" /> },
  { id: "tools", labelKey: "settings.tab.tools", icon: <FiTool className="w-4 h-4" /> },
  { id: "mcp", labelKey: "settings.tab.mcp", icon: <FiServer className="w-4 h-4" /> },
  { id: "plugins", labelKey: "settings.tab.plugins", icon: <FiPackage className="w-4 h-4" /> },
  { id: "hooks", labelKey: "settings.tab.hooks", icon: <FiCommand className="w-4 h-4" /> },
  { id: "server", labelKey: "settings.tab.server", icon: <FiServer className="w-4 h-4" /> },
  { id: "appearance", labelKey: "settings.tab.appearance", icon: <FiEye className="w-4 h-4" /> },
  { id: "project", labelKey: "settings.tab.project", icon: <FiFolder className="w-4 h-4" /> },
  { id: "update", labelKey: "settings.tab.update", icon: <FiArrowDown className="w-4 h-4" /> },
  { id: "channels", labelKey: "settings.tab.channels", icon: <FiMessageCircle className="w-4 h-4" /> },
  { id: "shortcuts", labelKey: "settings.tab.shortcuts", icon: <FiKey className="w-4 h-4" /> },
  { id: "environment", labelKey: "settings.tab.environment", icon: <FiSettings className="w-4 h-4" /> },
];

// 提供商分组结构（国内/国际/本地/自定义）
interface ProviderInfo {
  value: string;
  label: string;
  baseUrl: string;
  models: string[];
  needsApiKey: boolean;
}

/** Magpie 本地网关状态（后端 magpie_status 返回） */
interface MagpieStatusInfo {
  detected: boolean;
  version?: string | null;
  port: number;
  base_url: string;
  configured: boolean;
  is_default: boolean;
  default_model: string;
  models: string[];
  error?: string | null;
}

interface ProviderGroup {
  label: string;
  providers: ProviderInfo[];
}

const PROVIDER_GROUPS: ProviderGroup[] = [
  {
    label: "国际",
    providers: [
      {
        value: "openai", label: "OpenAI", baseUrl: "https://api.openai.com/v1", needsApiKey: true,
        models: ["gpt-5.4", "gpt-5.3-instant", "gpt-5.3-codex", "gpt-5", "gpt-5-mini", "o4", "o4-mini"],
      },
      {
        value: "anthropic", label: "Anthropic", baseUrl: "https://api.anthropic.com/v1", needsApiKey: true,
        models: ["claude-opus-4-20250514", "claude-sonnet-4-20250514", "claude-haiku-4-20250514"],
      },
      {
        value: "openrouter", label: "OpenRouter", baseUrl: "https://openrouter.ai/api/v1", needsApiKey: true,
        models: ["anthropic/claude-sonnet-4", "anthropic/claude-opus-4", "openai/gpt-5.4", "deepseek/deepseek-v4-pro", "google/gemini-2.5-pro", "qwen/qwen3.7-max"],
      },
      {
        value: "groq", label: "Groq", baseUrl: "https://api.groq.com/openai/v1", needsApiKey: true,
        models: ["llama-4-maverick", "llama-4-scout", "mixtral-8x7b-32768"],
      },
      {
        value: "mistral", label: "Mistral AI", baseUrl: "https://api.mistral.ai/v1", needsApiKey: true,
        models: ["mistral-large-latest", "mistral-medium-latest", "codestral-latest", "open-mistral-nemo"],
      },
      {
        value: "together", label: "Together AI", baseUrl: "https://api.together.xyz/v1", needsApiKey: true,
        models: ["meta-llama/Llama-4-70B-Chat", "Qwen/Qwen2.5-72B-Instruct"],
      },
      {
        value: "fireworks", label: "Fireworks AI", baseUrl: "https://api.fireworks.ai/inference/v1", needsApiKey: true,
        models: ["accounts/fireworks/models/llama4-scout-instruct-basic", "accounts/fireworks/models/qwen2p5-72b-instruct"],
      },
      {
        value: "cohere", label: "Cohere", baseUrl: "https://api.cohere.ai/compatibility/v1", needsApiKey: true,
        models: ["command-r-plus", "command-r", "command-r7b-12-2024"],
      },
    ],
  },
  {
    label: "国内",
    providers: [
      {
        value: "deepseek", label: "DeepSeek", baseUrl: "https://api.deepseek.com/v1", needsApiKey: true,
        models: ["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-v3.2-exp", "deepseek-chat", "deepseek-reasoner"],
      },
      {
        value: "qwen", label: "通义千问 (Qwen)", baseUrl: "https://dashscope.aliyuncs.com/compatible-mode/v1", needsApiKey: true,
        models: ["qwen3.7-max", "qwen3-max-thinking", "qwen3-max-preview", "qwen-plus", "qwen-turbo", "qwen-coder-plus"],
      },
      {
        value: "zhipu", label: "智谱 (Zhipu)", baseUrl: "https://open.bigmodel.cn/api/paas/v4", needsApiKey: true,
        models: ["glm-5.2", "glm-5.1", "glm-5", "glm-4-plus", "glm-4-flash", "codegeex-4"],
      },
      {
        value: "wenxin", label: "文心一言 (Wenxin)", baseUrl: "https://aip.baidubce.com", needsApiKey: true,
        models: ["ernie-4.0-8k", "ernie-4.0-turbo-8k", "ernie-speed-128k"],
      },
      {
        value: "moonshot", label: "月之暗面 (Kimi)", baseUrl: "https://api.moonshot.cn/v1", needsApiKey: true,
        models: ["kimi-k2.5", "kimi-k2-0905-preview", "moonshot-v1-128k", "moonshot-v1-32k", "moonshot-v1-8k"],
      },
      {
        value: "minimax", label: "MiniMax", baseUrl: "https://api.minimax.chat/v1", needsApiKey: true,
        models: ["MiniMax-Text-01", "abab6.5s-chat", "abab6.5-chat"],
      },
      {
        value: "baichuan", label: "百川 (Baichuan)", baseUrl: "https://api.baichuan-ai.com/v1", needsApiKey: true,
        models: ["Baichuan4-Turbo", "Baichuan4-Air", "Baichuan3-Turbo"],
      },
      {
        value: "stepfun", label: "阶跃 (StepFun)", baseUrl: "https://api.stepfun.com/v1", needsApiKey: true,
        models: ["step-2-16k", "step-1-8k", "step-1v-8k", "step-2-mini"],
      },
      {
        value: "mimo", label: "小米 Mimo", baseUrl: "https://api.xiaomimimo.com/v1", needsApiKey: true,
        models: ["mimo-v2.5", "mimo-v2.5-pro"],
      },
    ],
  },
  {
    label: "本地",
    providers: [
      {
        value: "ollama", label: "Ollama", baseUrl: "http://localhost:11434/v1", needsApiKey: false,
        models: ["llama3.2", "qwen2.5", "deepseek-r1"],
      },
      {
        value: "lmstudio", label: "LM Studio", baseUrl: "http://localhost:1234/v1", needsApiKey: false,
        models: [],
      },
      {
        value: "vllm", label: "vLLM", baseUrl: "http://localhost:8000/v1", needsApiKey: false,
        models: [],
      },
    ],
  },
  // 注：自定义 OpenAI 提供商通过下方「自定义 OpenAI 提供商管理」面板添加，
  // 添加后会出现在提供商下拉框的「已添加的自定义提供商」分组中。
];

// 扁平化提供商列表（用于查找）
const PROVIDERS: ProviderInfo[] = PROVIDER_GROUPS.flatMap(g => g.providers);

// 根据提供商 value 查找信息
function findProvider(value: string): ProviderInfo | undefined {
  return PROVIDERS.find(p => p.value === value);
}

const OUTPUT_STYLES = [
  { value: "Default", label: "默认 (Default)" },
  { value: "Explanatory", label: "解释性 (Explanatory)" },
  { value: "Learning", label: "学习 (Learning)" },
  { value: "Custom", label: "自定义 (Custom)" },
];

const EFFORT_LEVELS = [
  { value: "fast", label: "快速 (Fast) - 便宜模型，跳过验证" },
  { value: "normal", label: "标准 (Normal) - 默认平衡模式" },
  { value: "high", label: "高级 (High) - 最强模型，全面验证" },
  { value: "ultra", label: "超级 (Ultra) - 多子代理并行" },
];

const THEMES = [
  { value: "dark", label: "深色 (Dark)" },
  { value: "light", label: "浅色 (Light)" },
  { value: "high-contrast", label: "高对比度 (High Contrast)" },
];

const LANGUAGES = [
  { value: "zh-CN", label: "简体中文" },
  { value: "en", label: "English" },
];

// parseOutputStyle 已抽取到 utils/settingsParsers.ts

// MCP 服务器信息
interface McpServerInfo {
  name: string;
  command: string;
  args: string[];
  env: Record<string, string>;
  status: "online" | "offline" | "unknown";
  toolCount: number;
  // 是否为持久化配置（false 表示来自插件兼容列表，不显示停用开关）
  persisted?: boolean;
  // 启动时是否自动连接；停用时工具不进入提示词
  autoConnect: boolean;
  // 是否为用户按需 MCP（启用但空闲时无子进程，模型首次调用时冷启动）
  onDemand?: boolean;
}

// Hook 条目（与后端 sinocode_plugins::Hook 对应）
// R11-F7: 补全 timeout/async_run/agent_config 字段，与后端 Hook 结构体一致
interface HookEntry {
  name: string;
  event: string;
  hook_type: "command" | "prompt" | "agent";
  command: string | null;
  prompt: string | null;
  agent_config: {
    max_iterations: number;
    system_prompt: string;
    read_only: boolean;
  } | null;
  matcher: string | null;
  enabled: boolean;
  status_message: string | null;
  timeout: number | null;
  async_run: boolean;
  // HookMode：Observer/Gate 显式分层
  // - "gate" 阻塞审批，可拒绝操作；"observer" 非阻塞 fire-and-forget
  // - 为 null 时由 async_run 推导（true→observer, false→gate）
  mode: "gate" | "observer" | null;
}

const HOOK_EVENTS = [
  "PreToolUse",
  "PostToolUse",
  "UserPromptSubmit",
  "Stop",
  "SessionStart",
  "SessionStop",
  "Notification",
  "SubagentStart",
  "SubagentStop",
  "TaskCompleted",
  "PreCompact",
  "PreCheckpoint",
  "PostRewind",
];

export default function Settings({ onClose }: SettingsProps) {
  const { setTheme: applyTheme } = useTheme();
  const { t, language, setLanguage } = useI18n();
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [isLoading, setIsLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reloadKey, setReloadKey] = useState(0);
  const [savingKey, setSavingKey] = useState<SettingKey | null>(null);
  const [savedKey, setSavedKey] = useState<SettingKey | null>(null);
  const [activeTab, setActiveTab] = useState<TabId>("model");

  // 斜杠命令要求停在某个标签：挂载时消费 Layout 记下的待切标签，面板已经开着时走
  // 事件当场切。名单外的标签 id 一律忽略——后端拼错常量最多是「停在当前标签」，
  // 不会跳到一个不存在的标签上。
  useEffect(() => {
    const jump = (tab: string) => {
      if (TABS.some((def) => def.id === tab)) setActiveTab(tab as TabId);
    };
    try {
      const stored = sessionStorage.getItem(SETTINGS_TAB_STORAGE_KEY);
      if (stored) {
        sessionStorage.removeItem(SETTINGS_TAB_STORAGE_KEY);
        jump(stored);
      }
    } catch {
      // sessionStorage 不可用（隐私模式等）就跳过，面板照常打开在默认标签
    }
    const handler = (e: Event) => {
      const tab = (e as CustomEvent<string>).detail;
      if (typeof tab === "string") jump(tab);
    };
    window.addEventListener("sinocode:settings-tab", handler);
    return () => window.removeEventListener("sinocode:settings-tab", handler);
  }, []);

  // 编辑器：保存时自动格式化（纯前端 localStorage，不走后端 config）
  const [autoFormat, setAutoFormat] = useState(() => {
    try {
      return typeof localStorage !== "undefined" && localStorage.getItem("sinocode:autoFormat") === "true";
    } catch {
      return false;
    }
  });

  // Derived state for output_style parsing
  const [outputStyleDropdown, setOutputStyleDropdown] = useState("Default");
  const [customInstructionsText, setCustomInstructionsText] = useState("");

  // API Key management state
  const [newApiKeyName, setNewApiKeyName] = useState("");
  const [showApiKey, setShowApiKey] = useState<Record<string, boolean>>({});

  // 模型配置 draft 状态（显式保存按钮，保存时测试连接）
  const [modelDraft, setModelDraft] = useState({
    default_provider: "",
    api_key: "",
    base_url: "",
    default_model: "",
    context_window: 200000,
    inference_timeout_secs: 120,
    agent_timeout_secs: 1800,
    compaction_threshold: 150000,
  });
  const [testingConnection, setTestingConnection] = useState(false);
  const [modelDirty, setModelDirty] = useState(false);
  // 「让AI自行选择」顺序模型列表 + 兜底模型（独立保存）
  const [autoSelectModels, setAutoSelectModels] = useState<string[]>([]);
  const [autoFallbackModel, setAutoFallbackModel] = useState("");
  const [autoSelectDirty, setAutoSelectDirty] = useState(false);
  // 拖动排序中的行下标（-1 表示没有拖动）
  const [draggingModelIndex, setDraggingModelIndex] = useState(-1);
  const [dragOverModelIndex, setDragOverModelIndex] = useState(-1);
  const [providerModels, setProviderModels] = useState<string[]>([]);
  const [fetchingModels, setFetchingModels] = useState(false);
  // 国际模型开关：默认隐藏国外提供商（国内无法直接访问）
  const [showInternationalModels, setShowInternationalModels] = useState(false);
  // 首次配置向导：当无已配置提供商时引导用户 3 步完成配置
  // step 1=选择提供商, 2=输入密钥, 3=测试并选择模型
  const [wizardStep, setWizardStep] = useState<1 | 2 | 3>(1);
  // 向导步骤 3 的内联连接测试结果（null=未测试, {type, message}=测试结果）
  const [wizardTestResult, setWizardTestResult] = useState<{ type: "success" | "error"; message: string } | null>(null);
  // 自定义 OpenAI 提供商列表（用户可添加多个）
  const [customProviders, setCustomProviders] = useState<Array<{ name: string; baseUrl: string; models: string[] }>>([]);
  // Magpie 本地网关：状态 / 操作中标记 / 说明折叠
  const [magpieStatus, setMagpieStatus] = useState<MagpieStatusInfo | null>(null);
  const [magpieLoading, setMagpieLoading] = useState(false);
  const [magpieAction, setMagpieAction] = useState<"connect" | "disconnect" | "refresh" | "model" | null>(null);
  const [magpieError, setMagpieError] = useState<string | null>(null);
  const [showMagpieGuide, setShowMagpieGuide] = useState(false);
  const [magpieSettingsPath, setMagpieSettingsPath] = useState("");
  // 已配置的提供商列表（含是否验证可用状态）
  const [configuredProviders, setConfiguredProviders] = useState<Array<{
    name: string;
    provider_type: string;
    model: string;
    available_models: string[];
    is_active: boolean;
    base_url?: string;
    api_key_env?: string;
  }>>([]);

  // 自动选择模型链/兜底模型下拉：按提供商分组（customProviders 是 configuredProviders 的子集，不重复计入）；
  // Magpie 的二级分组展开为「magpie › anthropic」等单层 optgroup
  const providerModelGroups = useMemo(
    () => buildSelectModelGroups(configuredProviders),
    [configuredProviders],
  );

  // 下拉选项的合法值集合（`provider/model`，区分不同提供商的同名模型）。
  // 旧配置存的是裸模型名，不在集合里时补渲染一个原值选项，避免行显示成未选择。
  const autoSelectOptionValues = useMemo(
    () => new Set(providerModelGroups.flatMap((g) => g.models.map((m) => `${g.provider}/${m}`))),
    [providerModelGroups],
  );

  const [reordering, setReordering] = useState(false);
  // 新建自定义提供商表单
  const [showCustomForm, setShowCustomForm] = useState(false);
  const [newCustomName, setNewCustomName] = useState("");
  const [newCustomBaseUrl, setNewCustomBaseUrl] = useState("");
  const [newCustomModels, setNewCustomModels] = useState("");
  const [newCustomApiKey, setNewCustomApiKey] = useState("");
  const [addingCustom, setAddingCustom] = useState(false);

  // 提供商管理对话框状态
  const [showProviderDialog, setShowProviderDialog] = useState(false);
  const [editingProvider, setEditingProvider] = useState<{
    name: string;
    provider_type: string;
    model: string;
    available_models: string[];
    is_active: boolean;
    base_url?: string;
    api_key_env?: string;
    api_key_envs?: string[];
  } | null>(null);
  const [providerDialogForm, setProviderDialogForm] = useState({
    provider_type: "mimo",
    name: "",
    base_url: "",
    model: "",
    api_key: "",
    use_env: true,
    api_key_env: "",
    available_models: [] as string[],
    // 多把凭据的「第 2..N 把」（第 1 把就是上面的 api_key / api_key_env）。
    // 顺序即优先级：运行期第一把返回 429/配额错误时，按此顺序无缝换下一把。
    extra_keys: [] as string[],
    extra_envs: [] as string[],
  });
  const [providerDialogTesting, setProviderDialogTesting] = useState(false);
  const [providerDialogTestResult, setProviderDialogTestResult] = useState<{ type: "success" | "error"; message: string } | null>(null);
  const [providerDialogFetchingModels, setProviderDialogFetchingModels] = useState(false);
  const [providerDialogFetchError, setProviderDialogFetchError] = useState<string | null>(null);
  // v1.0.442：环境变量即时检查结果。
  //
  // 【为什么需要】此前只有点「获取模型列表」或「测试连接」时才会去读环境变量，
  // 用户无法在填表过程中确认「这个变量到底存不存在」—— 最常见的卡点是
  // 变量名拼错或压根没设，等到点测试才报「环境变量 X 未设置」，
  // 反馈链路太长。改成输入即检查，问题当场可见。
  // null = 未检查；true = 已设置；false = 不存在或为空串
  const [providerDialogEnvStatus, setProviderDialogEnvStatus] = useState<boolean | null>(null);
  const [providerDialogEnvCheckedName, setProviderDialogEnvCheckedName] = useState<string>("");
  // 对话框中手动添加模型名的输入框
  const [newDialogModel, setNewDialogModel] = useState("");

  // MCP server management state
  const [mcpServers, setMcpServers] = useState<McpServerInfo[]>([]);
  const [builtinMcpServers, setBuiltinMcpServers] = useState<McpServerInfo[]>([]);
  const [mcpLoading, setMcpLoading] = useState(false);
  const [newMcpName, setNewMcpName] = useState("");
  const [newMcpCommand, setNewMcpCommand] = useState("");
  const [newMcpArgs, setNewMcpArgs] = useState("");
  const [newMcpEnvKey, setNewMcpEnvKey] = useState("");
  const [newMcpEnvValue, setNewMcpEnvValue] = useState("");
  const [mcpConfigs, setMcpConfigs] = useState<Record<string, Record<string, string>>>({});

  // Hooks management state
  const [hooksList, setHooksList] = useState<HookEntry[]>([]);
  const [hooksLoading, setHooksLoading] = useState(false);
  const [newHookEvent, setNewHookEvent] = useState("PreToolUse");
  const [newHookType, setNewHookType] = useState<"command" | "prompt" | "agent">("command");
  const [newHookCommand, setNewHookCommand] = useState("");

  // 每个 Hook 事件对应的命令示例（供用户参考和快速填充）
  const HOOK_COMMAND_EXAMPLES: Record<string, string> = {
    PreToolUse: `# 拦截工具调用，记录到日志并可修改参数
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[PreToolUse] 即将调用工具: $($json.tool_name)"
Write-Host "[PreToolUse] 参数: $(($json.arguments | ConvertTo-Json -Compress))"
# 输出 JSON 格式结果（可修改 arguments）
$json | ConvertTo-Json -Compress`,
    PostToolUse: `# 工具执行后处理，记录结果
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[PostToolUse] 工具 $($json.tool_name) 执行完成"
Write-Host "[PostToolUse] 结果: $(($json.result | ConvertTo-Json -Compress))"
# 可在这里做结果验证或格式化
$json | ConvertTo-Json -Compress`,
    UserPromptSubmit: `# 用户提交消息时触发，可做内容审查或增强
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[UserPromptSubmit] 用户消息: $($json.prompt)"
# 可实现敏感词过滤、自动补充等功能
$json | ConvertTo-Json -Compress`,
    Stop: `# 会话停止时触发（正常结束或超时）
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[Stop] 会话结束，原因: $($json.reason)"
# 可用于自动保存、通知等
Write-Host "会话已结束：$($json.reason)"`,
    SessionStart: `# 新会话启动时触发，做初始化
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[SessionStart] 新会话 ID: $($json.session_id)"
# 可设置环境变量、创建临时文件等
Write-Host "欢迎开始新会话！"`,
    SessionStop: `# 会话彻底停止时触发
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[SessionStop] 会话 $($json.session_id) 已停止"
# 可做清理工作（删除临时文件、关闭连接等）
Write-Host "会话清理完成"`,
    Notification: `# 系统通知时触发
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[Notification] $($json.level): $($json.message)"
# 可转发通知到邮件/IM
$json | ConvertTo-Json -Compress`,
    SubagentStart: `# 子智能体启动时触发
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[SubagentStart] 子智能体: $($json.agent_name)"
# 可监控子智能体生命周期
Write-Host "子智能体已启动: $($json.agent_name)"`,
    SubagentStop: `# 子智能体停止时触发
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[SubagentStop] 子智能体: $($json.agent_name)"
Write-Host "[SubagentStop] 结果: $($json.result)"
Write-Host "子智能体已停止: $($json.agent_name)"`,
    TaskCompleted: `# 任务完成时触发
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[TaskCompleted] 任务: $($json.task_name)"
Write-Host "[TaskCompleted] 状态: $($json.status)"
# 可触发后续流程、发送完成通知
Write-Host "任务完成: $($json.task_name) ($($json.status))"`,
    PreCompact: `# 消息压缩前触发（防止上下文溢出）
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[PreCompact] 即将压缩 $($json.message_count) 条消息"
# 可在压缩前做备份或重要信息提取
Write-Host "压缩前快照已保存"`,
    PreCheckpoint: `# 创建检查点前触发
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[PreCheckpoint] 即将创建检查点"
# 可做额外的状态保存
Write-Host "准备创建检查点"`,
    PostRewind: `# 会话回滚后触发
$json = Get-Content -Raw | ConvertFrom-Json
Write-Host "[PostRewind] 回滚到检查点: $($json.checkpoint_id)"
# 可在回滚后恢复某些外部状态
Write-Host "已回滚到检查点 $($json.checkpoint_id)"`,
  };

  // 切换事件类型时自动填充对应的命令示例（仅当输入框为空或仍为上一个事件的示例时）
  useEffect(() => {
    const example = HOOK_COMMAND_EXAMPLES[newHookEvent];
    if (!example) return;
    // 如果输入框为空，或输入框内容与当前事件的示例不匹配（说明用户还没手动改过），则自动填充
    if (!newHookCommand || newHookCommand.trim() === "" || newHookCommand === HOOK_COMMAND_EXAMPLES[prevEventRef.current] || newHookCommand.startsWith("# 命令，如：")) {
      setNewHookCommand(example);
    }
    prevEventRef.current = newHookEvent;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [newHookEvent]);

  // 记录上一个事件类型，用于判断是否需要自动填充示例
  const prevEventRef = useRef(newHookEvent);

  // Available tools for permission settings
  const [availableTools, setAvailableTools] = useState<ToolInfo[]>([]);
  const [toolsLoading, setToolsLoading] = useState(false);
  // 已信任命令列表（持久化"始终允许"规则，跨项目）
  const [approvalRules, setApprovalRules] = useState<
    Array<{ pattern: string; operation: string; project_path: string }>
  >([]);
  const [approvalRulesLoading, setApprovalRulesLoading] = useState(false);
  // 删除确认对话框状态
  const [deleteConfirm, setDeleteConfirm] = useState<{
    type: "mcp" | "apiKey";
    name: string;
  } | null>(null);

  // 组件挂载状态与定时器引用，防止卸载后 setState 导致内存泄漏
  const mountedRef = useRef(true);
  const savedKeyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Load config
  useEffect(() => {
    mountedRef.current = true;
    let cancelled = false;
    const loadConfig = async () => {
      try {
        const result = await invoke<AppConfig>("get_config");
        if (!cancelled) {
          setConfig(result);
          setError(null);
          // 加载国际模型开关状态
          setShowInternationalModels((result as AppConfig & { show_international_models?: boolean }).show_international_models ?? false);
          // Parse output_style
          const parsed = parseOutputStyle(result.output_style ?? "");
          setOutputStyleDropdown(parsed.dropdown);
          setCustomInstructionsText(parsed.customText);
          // 初始化模型配置 draft
          const providerKey = result.default_provider ?? "openai";
          const providerInfo = findProvider(providerKey);
          // 聊天框持久化的默认模型带提供商前缀（provider/model）；本卡片按提供商
          // 展示裸模型名，前缀与当前提供商一致时剥掉
          const rawDefaultModel = result.default_model ?? "";
          const cardDefaultModel = result.default_model != null
            ? (rawDefaultModel.startsWith(`${providerKey}/`)
              ? rawDefaultModel.slice(providerKey.length + 1)
              : rawDefaultModel)
            : (providerInfo?.models?.[0] ?? "");
          setModelDraft({
            default_provider: providerKey,
            api_key: keyPoolOf(result.api_keys, providerKey)[0] ?? "",
            base_url: result.base_url ?? providerInfo?.baseUrl ?? "",
            default_model: cardDefaultModel,
            context_window: result.context_window ?? 200000,
            inference_timeout_secs: result.inference_timeout_secs ?? 120,
            agent_timeout_secs: result.agent_timeout_secs ?? 1800,
            compaction_threshold: result.compaction_threshold ?? 150000,
          });
          setAutoSelectModels(result.auto_select_models ?? []);
          setAutoFallbackModel(result.auto_fallback_model ?? "");
          setAutoSelectDirty(false);
          setProviderModels(providerInfo?.models ?? []);
          setModelDirty(false);
          // v1.0.462 修复：立即结束加载态。此前「实时模型列表拉取」
          // （fetch_provider_models → provider /models 端点的网络请求）被 await 在
          // setLoading(false) 之前，每次打开设置都要等一轮网络往返（国内访问境外
          // 端点动辄数秒甚至超时），表现为长时间「加载配置中...」。现在配置读取
          // 完成即展示页面，模型列表改为后台异步刷新、回来后自动更新下拉框。
          setIsLoading(false);
          (async () => {
            try {
              const plainKey = keyPoolOf(result.api_keys, providerKey)[0] ?? "";
              const models = await invoke<string[]>("fetch_provider_models", {
                providerType: providerKey,
                apiKey: plainKey,
                baseUrl: result.base_url ?? providerInfo?.baseUrl ?? "",
                // v1.0.324：无明文 key 时尝试标准环境变量 {PROVIDER}_API_KEY
                apiKeyEnv: plainKey ? null : `${providerKey.toUpperCase()}_API_KEY`,
              });
              if (!cancelled && models.length > 0) setProviderModels(models);
            } catch {
              // 使用内置列表
            }
          })();
        }
      } catch (err) {
        if (!cancelled) {
          setError(String(err));
          setIsLoading(false);
        }
      }
    };
    loadConfig();
    return () => {
      cancelled = true;
      mountedRef.current = false;
      if (savedKeyTimerRef.current) {
        clearTimeout(savedKeyTimerRef.current);
      }
    };
  }, [reloadKey]);

  // Save a single config key
  const saveConfig = useCallback(async (key: SettingKey, value: string) => {
    setSavingKey(key);
    try {
      await invoke("set_config", { key, value });
      if (!mountedRef.current) return;
      setSavedKey(key);
      if (savedKeyTimerRef.current) clearTimeout(savedKeyTimerRef.current);
      const timer = setTimeout(() => {
        if (mountedRef.current) setSavedKey(null);
      }, 1500);
      savedKeyTimerRef.current = timer;
    } catch (err) {
      if (mountedRef.current) {
        toast("error", `保存配置 ${key} 失败: ${err}`, 4000);
      }
    } finally {
      if (mountedRef.current) setSavingKey(null);
    }
  }, []);

  // Update config and save
  const updateConfig = useCallback(
    (key: SettingKey, value: string | boolean | number | string[] | Record<string, string>) => {
      const strValue = typeof value === "string" ? value : JSON.stringify(value);
      setConfig(prev => prev ? { ...prev, [key]: value } : prev);
      // GUI 快捷键相关配置同步写 localStorage（ChatPanel 热同步依赖）
      if (key === "send_enter_mode" || key === "gui_hotkeys") {
        try { localStorage.setItem(`sinocode:${key}`, strValue); } catch { /* ignore */ }
        // 派发对应事件让各组件立即生效
        if (key === "send_enter_mode") {
          window.dispatchEvent(new CustomEvent("sinocode:config-changed"));
        } else {
          window.dispatchEvent(new CustomEvent("sinocode:hotkeys-changed"));
        }
      }
      saveConfig(key, strValue);
    },
    [saveConfig]
  );

  // Special save for output_style
  const saveOutputStyle = useCallback(
    (dropdown: string, customText: string) => {
      let valueToSend: string;
      if (dropdown === "Custom") {
        // v1.0.459：自定义文本为空时回落到 default，而不是把字面量 "Custom"
        // 当作指令注入提示词（审计发现的设置项小瑕疵）
        valueToSend = customText.trim() || "default";
      } else {
        valueToSend = dropdown;
      }
      setConfig(prev => prev ? { ...prev, output_style: valueToSend } : prev);
      saveConfig("output_style", valueToSend);
    },
    [saveConfig]
  );

  // Special save for trusted_tools (string[] → comma-separated string)
  const saveTrustedTools = useCallback(
    (toolsString: string) => {
      const tools = toolsString
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      setConfig(prev => prev ? { ...prev, trusted_tools: tools } : prev);
      saveConfig("trusted_tools", tools.join(","));
    },
    [saveConfig]
  );

  // Open folder dialog for project root
  const openFolderDialog = useCallback(async () => {
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: "选择项目文件夹",
      });
      if (selected && typeof selected === "string") {
        updateConfig("project_root", selected);
      }
    } catch (err) {
      const message = `打开文件夹失败: ${err}`;
      console.error(message);
      toast("error", message, 5000);
    }
  }, [updateConfig]);

  // Save API Key (with debounce)
  const apiKeyTimerRef = useRef<Record<string, ReturnType<typeof setTimeout>>>({});
  const customInstructionsTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pendingApiKeysRef = useRef<Record<string, string>>({});
  const saveApiKey = useCallback(async (provider: string, value: string) => {
    // 立即更新本地状态：只替换第 1 把，保留 2..N（与后端 api_key.<provider> 同语义，
    // 否则在密钥管理里改一次密钥就把整个轮换池压成了一把）
    setConfig(prev => prev ? { ...prev, api_keys: { ...prev.api_keys, [provider]: withFirstKey(prev.api_keys?.[provider], value) } } : prev);
    // 防抖保存到后端
    if (apiKeyTimerRef.current[provider]) {
      clearTimeout(apiKeyTimerRef.current[provider]!);
    }
    pendingApiKeysRef.current[provider] = value;
    apiKeyTimerRef.current[provider] = setTimeout(async () => {
      try {
        await invoke("set_config", { key: `api_key.${provider}`, value });
        delete pendingApiKeysRef.current[provider];
        if (mountedRef.current) {
          toast("success", `${provider} API 密钥已保存`, 2000);
          // 通知其他组件（如 Layout 状态栏）刷新连接状态：
          // 若修改的是当前默认提供商的密钥，health_check 需重新检测
          window.dispatchEvent(new CustomEvent("config-changed"));
        }
      } catch (err) {
        if (mountedRef.current) {
          toast("error", `保存 ${provider} API 密钥失败: ${err}`, 4000);
        }
      }
    }, 500);
  }, []);

  // Delete API Key（显示确认对话框）
  const deleteApiKey = useCallback((provider: string) => {
    setDeleteConfirm({ type: "apiKey", name: provider });
  }, []);

  // 保存模型配置（先测试连接，成功才保存）
  // 返回 true=保存成功, false=测试或保存失败（错误已通过 toast 反馈）
  const saveModelConfig = useCallback(async (): Promise<boolean> => {
    if (!config) return false;
    setTestingConnection(true);
    toast("info", "正在测试连接...", 2000);
    try {
      // 自定义提供商使用 "openai" 类型
      const isCustom = customProviders.some(p => p.name === modelDraft.default_provider);
      const providerType = isCustom ? "openai" : modelDraft.default_provider;
      // 调用后端 test_connection 测试连接
      const testResult = await invoke<string>("test_connection", {
        providerType,
        apiKey: modelDraft.api_key,
        baseUrl: modelDraft.base_url,
        model: modelDraft.default_model,
        secretKey: null,
      });
      // 连接测试成功
      toast("success", `连接测试成功：${testResult}`, 4000);

      // 保存所有模型配置 — 使用 Promise.allSettled 确保所有请求都被发出，避免部分保存
      const providerKey = modelDraft.default_provider;
      const configEntries: Array<[string, string]> = [
        ["default_provider", providerKey],
        [`api_key.${providerKey}`, modelDraft.api_key],
        ["base_url", modelDraft.base_url],
        ["default_model", modelDraft.default_model],
        ["context_window", String(modelDraft.context_window)],
        ["inference_timeout_secs", String(modelDraft.inference_timeout_secs)],
        ["agent_timeout_secs", String(modelDraft.agent_timeout_secs)],
        ["compaction_threshold", String(modelDraft.compaction_threshold)],
      ];
      const results = await Promise.allSettled(
        configEntries.map(([key, value]) => invoke("set_config", { key, value }))
      );
      const failures = results.filter(r => r.status === "rejected");
      if (failures.length > 0) {
        throw new Error(`${failures.length}/${configEntries.length} 项配置保存失败`);
      }

      // 更新本地 config state（检查组件是否仍挂载）
      if (!mountedRef.current) return false;
      setConfig(prev => prev ? {
        ...prev,
        default_provider: modelDraft.default_provider,
        api_keys: { ...prev.api_keys, [providerKey]: withFirstKey(prev.api_keys?.[providerKey], modelDraft.api_key) },
        base_url: modelDraft.base_url,
        default_model: modelDraft.default_model,
        context_window: modelDraft.context_window,
        inference_timeout_secs: modelDraft.inference_timeout_secs,
        agent_timeout_secs: modelDraft.agent_timeout_secs,
        compaction_threshold: modelDraft.compaction_threshold,
      } : prev);
      setModelDirty(false);
      // 通知其他组件（如 ChatPanel）重新加载模型列表
      window.dispatchEvent(new CustomEvent("config-changed"));
      // 刷新已配置提供商列表
      loadConfiguredProviders();
      toast("success", "模型配置已保存", 3000);
      return true;
    } catch (err) {
      const errMsg = String(err);
      // 部分配置可能已保存（set_config 是逐个执行的），重新加载配置以同步本地状态
      toast("error", `保存失败：${errMsg}（部分配置可能已保存，正在重新加载）`, 6000);
      try {
        const freshConfig = await invoke<AppConfig>("get_config");
        if (mountedRef.current && freshConfig) {
          setConfig(freshConfig);
        }
      } catch {
        // 重新加载也失败，用户需手动检查
      }
      return false;
    } finally {
      if (mountedRef.current) setTestingConnection(false);
    }
  }, [config, modelDraft, customProviders]);

  // 自动选择顺序链的本地操作（保存前只改 draft）
  const addAutoSelectModel = useCallback(() => {
    // 新行默认空，用户从下拉里选；保存时会过滤空值
    setAutoSelectModels(prev => [...prev, ""]);
    setAutoSelectDirty(true);
  }, []);

  const removeAutoSelectModel = useCallback((index: number) => {
    setAutoSelectModels(prev => prev.filter((_, i) => i !== index));
    setAutoSelectDirty(true);
  }, []);

  const changeAutoSelectModel = useCallback((index: number, model: string) => {
    setAutoSelectModels(prev => prev.map((m, i) => (i === index ? model : m)));
    setAutoSelectDirty(true);
  }, []);

  const moveAutoSelectModel = useCallback((from: number, to: number) => {
    if (from === to) return;
    setAutoSelectModels(prev => {
      if (from < 0 || from >= prev.length || to < 0 || to >= prev.length) return prev;
      const next = [...prev];
      const [moved] = next.splice(from, 1);
      next.splice(to, 0, moved);
      return next;
    });
    setAutoSelectDirty(true);
  }, []);

  // 保存「让AI自行选择」顺序链 + 兜底模型（无需测试连接）
  const saveAutoSelectModels = useCallback(async () => {
    if (!config) return;
    // 去空值、去重，避免把未选完的空行写进配置
    const models: string[] = [];
    for (const raw of autoSelectModels) {
      const model = raw.trim();
      if (!model || models.includes(model)) continue;
      models.push(model);
    }
    try {
      await invoke("set_auto_select_models", {
        models,
        fallbackModel: autoFallbackModel.trim(),
      });
      if (!mountedRef.current) return;
      setAutoSelectModels(models);
      setAutoFallbackModel(autoFallbackModel.trim());
      setConfig(prev => prev ? {
        ...prev,
        auto_select_models: models,
        auto_fallback_model: autoFallbackModel.trim(),
      } : prev);
      setAutoSelectDirty(false);
      toast("success", "自动选择模型已保存", 2000);
      // 通知其他组件（如 ChatPanel）重新加载模型列表
      window.dispatchEvent(new CustomEvent("config-changed"));
    } catch (err) {
      toast("error", `保存失败：${String(err)}`, 4000);
    }
  }, [config, autoSelectModels, autoFallbackModel]);

  // 保存全局 Agent 设置（上下文窗口、超时等，无需测试连接）
  const saveGlobalSettings = useCallback(async () => {
    if (!config) return;
    try {
      const configEntries: Array<[string, string]> = [
        ["context_window", String(modelDraft.context_window)],
        ["inference_timeout_secs", String(modelDraft.inference_timeout_secs)],
        ["agent_timeout_secs", String(modelDraft.agent_timeout_secs)],
        ["compaction_threshold", String(modelDraft.compaction_threshold)],
      ];
      const results = await Promise.allSettled(
        configEntries.map(([key, value]) => invoke("set_config", { key, value }))
      );
      const failures = results.filter(r => r.status === "rejected");
      if (failures.length > 0) {
        throw new Error(`${failures.length}/${configEntries.length} 项配置保存失败`);
      }

      if (!mountedRef.current) return;
      setConfig(prev => prev ? {
        ...prev,
        context_window: modelDraft.context_window,
        inference_timeout_secs: modelDraft.inference_timeout_secs,
        agent_timeout_secs: modelDraft.agent_timeout_secs,
        compaction_threshold: modelDraft.compaction_threshold,
      } : prev);
      setModelDirty(false);
      toast("success", "全局设置已保存", 2000);
      window.dispatchEvent(new CustomEvent("config-changed"));
    } catch (err) {
      toast("error", `保存失败：${String(err)}`, 4000);
    }
  }, [config, modelDraft]);

  // 更新 model draft 字段
  const updateModelDraft = useCallback(<K extends keyof typeof modelDraft>(
    key: K,
    value: typeof modelDraft[K]
  ) => {
    setModelDraft(prev => ({ ...prev, [key]: value }));
    setModelDirty(true);
  }, []);

  // 切换 provider 时同步 api_key 和 base_url，并拉取模型列表
  const switchProvider = useCallback((provider: string) => {
    const info = findProvider(provider);
    // 检查是否为用户添加的自定义提供商
    const customInfo = customProviders.find(p => p.name === provider);
    const baseUrl = customInfo?.baseUrl || info?.baseUrl || "";
    // 自定义提供商不预置模型，切换时清空 default_model
    const defaultModel = customInfo ? "" : (info?.models?.[0] ?? "");
    setModelDraft(prev => ({
      ...prev,
      default_provider: provider,
      // v1.0.375: api_keys 键后端统一用小写，前端也需 toLowerCase 匹配
      // 多把池只回填第 1 把：这张快捷卡片改的是首把，2..N 由后端按原样保留
      api_key: keyPoolOf(config?.api_keys, provider)[0] ?? "",
      base_url: baseUrl,
      default_model: defaultModel,
    }));
    // 自定义提供商使用其用户输入的模型列表
    setProviderModels(customInfo?.models ?? info?.models ?? []);
    setModelDirty(true);

    // 拉取提供商的实时模型列表（仅对内置提供商）
    if (customInfo) {
      return;
    }
    const fetchModels = async () => {
      if (!mountedRef.current) return;
      setFetchingModels(true);
      try {
        const plainKey = keyPoolOf(config?.api_keys, provider)[0] ?? "";
        const models = await invoke<string[]>("fetch_provider_models", {
          providerType: provider,
          apiKey: plainKey,
          baseUrl: baseUrl,
          // v1.0.324：无明文 key 时尝试标准环境变量 {PROVIDER}_API_KEY
          apiKeyEnv: plainKey ? null : `${provider.toUpperCase()}_API_KEY`,
        });
        if (!mountedRef.current) return;
        if (models.length > 0) {
          setProviderModels(models);
        } else {
          setProviderModels(info?.models ?? []);
        }
      } catch {
        if (!mountedRef.current) return;
        setProviderModels(info?.models ?? []);
      } finally {
        if (mountedRef.current) setFetchingModels(false);
      }
    };
    fetchModels();
  }, [config, customProviders]);

  // 实际执行删除 API Key
  const doDeleteApiKey = async (provider: string) => {
    if (apiKeyTimerRef.current[provider]) {
      clearTimeout(apiKeyTimerRef.current[provider]!);
      delete apiKeyTimerRef.current[provider];
    }
    try {
      await invoke("set_config", { key: `api_key.${provider}`, value: "" });
      setConfig(prev => {
        if (!prev) return prev;
        const newKeys = { ...prev.api_keys };
        delete newKeys[provider];
        return { ...prev, api_keys: newKeys };
      });
      toast("success", `已删除 ${provider} 的 API Key`);
      // 删除密钥可能影响连接状态，通知 Layout 重新检测
      window.dispatchEvent(new CustomEvent("config-changed"));
    } catch (err) {
      toast("error", `删除 API Key 失败: ${err}`);
    }
  };

  // Load MCP servers from mcp.json
  const loadMcpServers = useCallback(async () => {
    setMcpLoading(true);
    try {
      // 1. 获取 MCP 服务器真实状态（包含已安装的 MCP 服务器）
      let statuses: Array<{
        name: string;
        connected: boolean;
        tool_count: number;
        transport: string;
        latency_ms: number | null;
        on_demand?: boolean;
      }> = [];
      try {
        statuses = await invoke<Array<{
          name: string;
          connected: boolean;
          tool_count: number;
          transport: string;
          latency_ms: number | null;
          on_demand?: boolean;
        }>>("get_mcp_server_status");
      } catch (err) {
        console.error("Failed to get MCP server status:", err);
      }

      // 2. 获取插件列表（用于内置 MCP 服务器过滤）
      const plugins = await invoke<Array<{ name: string; description: string; enabled: boolean }>>("list_plugins");
      const mcpPlugins = plugins.filter(p => p.name.startsWith("mcp:"));

      if (!mountedRef.current) return;

      // 3. 先加载持久化配置（含 env 与 auto_connect；停用的服务器不在状态列表里，
      //    必须以配置为准构建行，否则停用后会从面板消失、无法重新启用）
      let persistedConfigs: Array<{
        name: string;
        command: string;
        args: string[];
        env: Record<string, string>;
        auto_connect?: boolean;
      }> = [];
      try {
        persistedConfigs = await invoke<typeof persistedConfigs>("get_mcp_configs");
      } catch (err) {
        console.error("Failed to load MCP configs:", err);
      }
      if (!mountedRef.current) return;

      const configMap: Record<string, Record<string, string>> = {};
      for (const cfg of persistedConfigs) {
        configMap[cfg.name] = cfg.env;
      }
      setMcpConfigs(configMap);

      // 4. 构建所有 MCP 服务器列表
      const statusMap = new Map(statuses.map(s => [s.name, s]));

      // 先从插件列表获取 MCP 服务器（兼容旧格式，非持久化，不显示停用开关）
      const servers: McpServerInfo[] = mcpPlugins.map(p => {
        const name = p.name.replace("mcp:", "");
        const cmdMatch = p.description.match(/\(([^)]+)\)/);
        const command = cmdMatch ? cmdMatch[1] : "unknown";
        const realStatus = statusMap.get(name);
        return {
          name,
          command,
          args: [],
          env: {},
          status: realStatus ? (realStatus.connected ? "online" as const : "offline" as const) : (p.enabled ? "unknown" as const : "offline" as const),
          toolCount: realStatus?.tool_count ?? 0,
          persisted: false,
          autoConnect: true,
        };
      });

      // 已加入列表的服务器名（插件兼容行）
      const installedNames = new Set(servers.map(s => s.name));

      // 持久化的外部 MCP 服务器（含停用态）：以配置为准，状态从实时连接映射补齐
      for (const cfg of persistedConfigs) {
        if (installedNames.has(cfg.name)) continue;
        const realStatus = statusMap.get(cfg.name);
        const autoConnect = cfg.auto_connect !== false;
        servers.push({
          name: cfg.name,
          command: cfg.command,
          args: cfg.args ?? [],
          env: cfg.env ?? {},
          // 停用且未连接时显示离线灰点；实时状态优先
          status: realStatus ? (realStatus.connected ? "online" as const : "offline" as const) : (autoConnect ? "unknown" as const : "offline" as const),
          toolCount: realStatus?.tool_count ?? 0,
          persisted: true,
          autoConnect,
          onDemand: realStatus?.on_demand ?? false,
        });
        installedNames.add(cfg.name);
      }

      // 已连接但既不在插件列表、也无持久化配置的服务器（兜底）
      for (const status of statuses) {
        if (!installedNames.has(status.name) && status.transport !== "builtin") {
          servers.push({
            name: status.name,
            command: status.transport === "stdio" ? "npx" : status.transport,
            args: [],
            env: {},
            status: status.connected ? "online" as const : "offline" as const,
            toolCount: status.tool_count,
            persisted: false,
            autoConnect: true,
            onDemand: status.on_demand ?? false,
          });
        }
      }

      setMcpServers(servers);

      // 提取内置 MCP 服务器（transport 为 "builtin"）
      const builtinStatuses = statuses.filter(s => s.transport === "builtin");
      const builtinServers: McpServerInfo[] = builtinStatuses.map(s => ({
        name: s.name,
        command: "内置",
        args: [],
        env: {},
        status: "online" as const,
        toolCount: s.tool_count,
        autoConnect: true,
      }));
      setBuiltinMcpServers(builtinServers);
    } catch (err) {
      console.error("Failed to load MCP servers:", err);
      toast("error", `加载 MCP 服务器列表失败: ${err}`);
      if (!mountedRef.current) return;
      setMcpServers([]);
    } finally {
      if (mountedRef.current) {
        setMcpLoading(false);
      }
    }
  }, []);

  // Load MCP servers when MCP tab is active
  useEffect(() => {
    if (activeTab === "mcp") {
      loadMcpServers();
    }
  }, [activeTab, loadMcpServers]);

  // 加载已配置的提供商列表
  const loadConfiguredProviders = useCallback(async () => {
    try {
      const providers = await invoke<Array<{
        name: string;
        provider_type: string;
        model: string;
        available_models: string[];
        is_active: boolean;
        base_url?: string;
        api_key_env?: string;
        api_key_envs?: string[];
      }>>("list_configured_providers");
      if (!mountedRef.current) return;
      setConfiguredProviders(providers);
      // 从已配置提供商中提取自定义提供商（非内置名称且 provider_type 为 openai）
      const builtinNames = new Set(PROVIDERS.map(p => p.value));
      const custom = providers
        // Magpie 有独立卡片管理，不在「自定义 OpenAI 提供商」里重复出现
        .filter(p => p.name !== "magpie" && !builtinNames.has(p.name))
        .map(p => ({
          name: p.name,
          baseUrl: p.base_url || "",
          models: p.available_models,
        }));
      setCustomProviders(custom);
    } catch (e) {
      console.error("加载已配置提供商失败:", e);
      if (mountedRef.current) toast("error", `加载已配置提供商失败: ${e}`, 4000);
    }
  }, []);

  // 调整提供商顺序
  const handleReorderProviders = useCallback(async (orderedNames: string[]) => {
    setReordering(true);
    try {
      await invoke("reorder_providers", { orderedNames });
      if (!mountedRef.current) return;
      await loadConfiguredProviders();
      // 通知其他组件配置已变更
      window.dispatchEvent(new CustomEvent("config-changed"));
      toast("success", "提供商顺序已更新", 2000);
    } catch (e) {
      toast("error", `排序失败：${String(e)}`, 4000);
    } finally {
      if (mountedRef.current) setReordering(false);
    }
  }, [loadConfiguredProviders]);

  // 将提供商上移
  const moveProviderUp = useCallback((index: number) => {
    if (index === 0) return;
    const names = configuredProviders.map(p => p.name);
    [names[index - 1], names[index]] = [names[index], names[index - 1]];
    handleReorderProviders(names);
  }, [configuredProviders, handleReorderProviders]);

  // 将提供商下移
  const moveProviderDown = useCallback((index: number) => {
    if (index === configuredProviders.length - 1) return;
    const names = configuredProviders.map(p => p.name);
    [names[index], names[index + 1]] = [names[index + 1], names[index]];
    handleReorderProviders(names);
  }, [configuredProviders, handleReorderProviders]);

  // 添加自定义 OpenAI 提供商
  const handleAddCustomProvider = useCallback(async () => {
    const name = newCustomName.trim();
    const baseUrl = newCustomBaseUrl.trim();
    const models = newCustomModels
      .split(/[\n,，]/)
      .map(m => m.trim())
      .filter(m => m.length > 0);
    if (!name) {
      toast("error", "提供商名称不能为空");
      return;
    }
    if (!baseUrl) {
      toast("error", "API 端点不能为空");
      return;
    }
    if (models.length === 0) {
      toast("error", "请至少输入一个模型名称");
      return;
    }
    setAddingCustom(true);
    try {
      await invoke("add_custom_provider", {
        name,
        baseUrl,
        models,
        apiKey: newCustomApiKey.trim() || null,
      });
      if (!mountedRef.current) return;
      toast("success", `自定义提供商「${name}」已添加`);
      // 清空表单
      setNewCustomName("");
      setNewCustomBaseUrl("");
      setNewCustomModels("");
      setNewCustomApiKey("");
      setShowCustomForm(false);
      // 刷新列表
      await loadConfiguredProviders();
      // 通知其他组件配置已变更
      window.dispatchEvent(new CustomEvent("config-changed"));
    } catch (e) {
      toast("error", `添加失败：${String(e)}`, 4000);
    } finally {
      if (mountedRef.current) setAddingCustom(false);
    }
  }, [newCustomName, newCustomBaseUrl, newCustomModels, newCustomApiKey, loadConfiguredProviders]);

  // 删除自定义提供商
  const handleRemoveCustomProvider = useCallback(async (name: string) => {
    try {
      await invoke("remove_custom_provider", { name });
      if (!mountedRef.current) return;
      toast("success", `已删除提供商「${name}」`);
      await loadConfiguredProviders();
      window.dispatchEvent(new CustomEvent("config-changed"));
    } catch (e) {
      toast("error", `删除失败：${String(e)}`, 4000);
    }
  }, [loadConfiguredProviders]);

  // ── Magpie 本地网关 ──────────────────────────────────────────────────
  // 加载状态（探测 Magpie + 读取已保存的接入信息）
  const loadMagpieStatus = useCallback(async () => {
    setMagpieLoading(true);
    try {
      const status = await invoke<MagpieStatusInfo>("magpie_status");
      if (!mountedRef.current) return;
      setMagpieStatus(status);
      setMagpieError(null);
    } catch (e) {
      console.error("加载 Magpie 状态失败:", e);
      if (!mountedRef.current) return;
      setMagpieStatus(null);
      setMagpieError(String(e));
    } finally {
      if (mountedRef.current) setMagpieLoading(false);
    }
  }, []);

  // 读取 Magpie 配置文件路径（仅提示，不会写入）
  useEffect(() => {
    invoke<string | null>("magpie_settings_path")
      .then(p => { if (mountedRef.current && p) setMagpieSettingsPath(p); })
      .catch(() => {});
  }, []);

  // 接入 Magpie：自动探测 + 拉取模型目录 + 新增 provider 并设为默认
  const handleMagpieConnect = useCallback(async () => {
    setMagpieAction("connect");
    setMagpieError(null);
    try {
      const status = await invoke<MagpieStatusInfo>("magpie_connect", { models: null });
      if (!mountedRef.current) return;
      setMagpieStatus(status);
      toast("success", `已接入 Magpie（${status.models.length} 个模型）`);
      await loadConfiguredProviders();
      window.dispatchEvent(new CustomEvent("config-changed"));
    } catch (e) {
      if (mountedRef.current) {
        setMagpieError(String(e));
        toast("error", `接入 Magpie 失败：${String(e)}`, 5000);
      }
    } finally {
      if (mountedRef.current) setMagpieAction(null);
    }
  }, [loadConfiguredProviders]);

  // 断开 Magpie：删除该 provider 并恢复接入前的默认 provider / 模型
  const handleMagpieDisconnect = useCallback(async () => {
    setMagpieAction("disconnect");
    setMagpieError(null);
    try {
      const status = await invoke<MagpieStatusInfo>("magpie_disconnect");
      if (!mountedRef.current) return;
      setMagpieStatus(status);
      toast("success", "已断开 Magpie，并恢复原来的默认提供商");
      await loadConfiguredProviders();
      window.dispatchEvent(new CustomEvent("config-changed"));
    } catch (e) {
      if (mountedRef.current) {
        setMagpieError(String(e));
        toast("error", `断开 Magpie 失败：${String(e)}`, 5000);
      }
    } finally {
      if (mountedRef.current) setMagpieAction(null);
    }
  }, [loadConfiguredProviders]);

  // 刷新 Magpie 模型目录（保留当前选中模型，除非它已被移除）
  const handleMagpieRefresh = useCallback(async () => {
    setMagpieAction("refresh");
    setMagpieError(null);
    try {
      const models = await invoke<string[]>("magpie_refresh_models");
      if (!mountedRef.current) return;
      setMagpieStatus(prev => prev ? { ...prev, models } : prev);
      toast("success", `已刷新模型目录（${models.length} 个模型）`);
      await loadConfiguredProviders();
      window.dispatchEvent(new CustomEvent("config-changed"));
    } catch (e) {
      if (mountedRef.current) {
        setMagpieError(String(e));
        toast("error", `刷新模型失败：${String(e)}`, 5000);
      }
    } finally {
      if (mountedRef.current) setMagpieAction(null);
    }
  }, [loadConfiguredProviders]);

  // 切换 Magpie 下的默认模型（同时把 Magpie 设为默认 provider）
  const handleMagpieSelectModel = useCallback(async (model: string) => {
    if (!model) return;
    setMagpieAction("model");
    setMagpieError(null);
    try {
      await invoke("magpie_select_model", { model });
      if (!mountedRef.current) return;
      setMagpieStatus(prev => prev ? { ...prev, default_model: model, is_default: true } : prev);
      toast("success", `默认模型已切换为 ${model}`);
      await loadConfiguredProviders();
      window.dispatchEvent(new CustomEvent("config-changed"));
    } catch (e) {
      if (mountedRef.current) {
        setMagpieError(String(e));
        toast("error", `切换模型失败：${String(e)}`, 5000);
      }
    } finally {
      if (mountedRef.current) setMagpieAction(null);
    }
  }, [loadConfiguredProviders]);

  // 打开添加提供商对话框
  const openAddProviderDialog = useCallback(() => {
    setEditingProvider(null);
    const defaultProvider = findProvider("mimo");
    setProviderDialogForm({
      provider_type: "mimo",
      name: "",
      base_url: defaultProvider?.baseUrl ?? "",
      model: "",
      api_key: "",
      use_env: true,
      api_key_env: "",
      available_models: defaultProvider?.models ?? [],
      extra_keys: [],
      extra_envs: [],
    });
    setProviderDialogTestResult(null);
    setProviderDialogFetchError(null);
    setNewDialogModel("");
    setShowProviderDialog(true);
  }, []);

  // 打开编辑提供商对话框
  const openEditProviderDialog = useCallback((provider: {
    name: string;
    provider_type: string;
    model: string;
    available_models: string[];
    is_active: boolean;
    base_url?: string;
    api_key_env?: string;
    api_key_envs?: string[];
  }) => {
    setEditingProvider(provider);
    // 清洗可能被污染的模型数据：默认模型不能是内部标记 __sinocode_auto__，
    // 若为空或为标记则回退到列表第一个；同时过滤掉列表中的内部标记
    const cleanModels = (provider.available_models || []).filter(m => m !== "__sinocode_auto__");
    let cleanModel = provider.model;
    if (cleanModel === "__sinocode_auto__" || !cleanModel) {
      cleanModel = cleanModels[0] || "";
    }
    // v1.0.284 修复：编辑自定义 OpenAI 提供商时，提供商类型下拉框应显示「自定义 OpenAI 兼容」，
    // 而不是错误地显示为内置提供商（历史数据中自定义提供商的 provider_type 可能是
    // custom / custom_openai / lmstudio / openai，均视为「自定义 OpenAI 兼容」）。
    const builtinNames = new Set(PROVIDERS.map(p => p.value));
    const isBuiltinName = builtinNames.has(provider.name);
    const dropdownValues = new Set([...builtinNames, "custom"]);
    const rawType = isBuiltinName ? (provider.provider_type || "custom") : "custom";
    const providerType = dropdownValues.has(rawType) ? rawType : "custom";
    const envFromProvider = provider.api_key_env || "";
    // v1.0.375: api_keys 键后端统一用小写，前端也需 toLowerCase 匹配
    // 取值时按「非空」判断：历史数据里可能存在键存在但值为空串的情况，
    // 直接判真会把空串当成「没有 key」，导致默认错误切到环境变量模式、
    // 且切回明文模式时 API Key 框为空（v1.0.463 修复）。
    const plainPool = keyPoolOf(config?.api_keys, provider.name).map(k => k.trim()).filter(Boolean);
    const extraEnvPool = (provider.api_key_envs ?? []).map(n => n.trim()).filter(Boolean);
    setProviderDialogForm({
      provider_type: providerType,
      name: provider.name,
      base_url: provider.base_url || "",
      model: cleanModel,
      // 有明文 key 时回填第一把，避免用户切到明文模式后框为空、被迫重输一遍
      api_key: plainPool[0] ?? "",
      // 有明文 key 且未配置 env → 默认明文模式；否则默认环境变量模式
      use_env: !!envFromProvider || plainPool.length === 0,
      api_key_env: envFromProvider,
      available_models: cleanModels,
      // 第 2..N 把：明文池剩余部分、追加的环境变量名（顺序即优先级）
      extra_keys: plainPool.slice(1),
      extra_envs: extraEnvPool,
    });
    setProviderDialogTestResult(null);
    setProviderDialogFetchError(null);
    setNewDialogModel("");
    setShowProviderDialog(true);
  }, [config]);

  // 关闭提供商对话框
  const closeProviderDialog = useCallback(() => {
    setShowProviderDialog(false);
    setEditingProvider(null);
    setProviderDialogTestResult(null);
    setProviderDialogFetchError(null);
    setNewDialogModel("");
    // v1.0.442：清掉环境变量检查结果，避免下次打开时显示上一次的结论
    setProviderDialogEnvStatus(null);
    setProviderDialogEnvCheckedName("");
  }, []);

  // v1.0.442：检查环境变量是否存在（输入即检查，反馈链路最短）
  //
  // 复用后端 `get_env_var`（内部走 `env_var_current`，带 Windows 注册表兜底，
  // 因此**已运行的进程也能读到刚 setx 的变量**，无需重开终端 —— 这点很关键，
  // 否则用户明明设了却以为没生效）。
  const checkProviderDialogEnv = useCallback(async (envName: string) => {
    const name = envName.trim();
    if (!name) {
      setProviderDialogEnvStatus(null);
      setProviderDialogEnvCheckedName("");
      return;
    }
    try {
      const value = await invoke<string | null>("get_env_var", { key: name });
      setProviderDialogEnvStatus(!!value && value.trim().length > 0);
      setProviderDialogEnvCheckedName(name);
    } catch (e) {
      // 读不到不等于不存在（可能是权限问题），不谎报「未设置」
      console.warn("检查环境变量失败:", e);
      setProviderDialogEnvStatus(null);
      setProviderDialogEnvCheckedName(name);
    }
  }, []);

  // 供 ProviderKeyPool 逐行使用的存在性检查：只看这一行，不写父组件的单行状态
  const envVarExists = useCallback(async (name: string) => {
    try {
      const value = await invoke<string | null>("get_env_var", { key: name.trim() });
      return !!value && value.trim().length > 0;
    } catch {
      // 读不到不等于不存在（可能是权限问题），不谎报「未设置」
      return true;
    }
  }, []);

  // 把「第 1 把 + 追加行」合成后端要的完整凭据池（顺序即优先级，空白行剔除）
  //
  // env 模式不下发明文池：对话框打开时明文框里回填的是**已保存的真 key**，
  // 若一并提交就等于把它重新落盘一遍。
  // 明文池为空时传 null —— 后端据此「不改动已有值」，避免一次普通保存
  // 把用户没重新输入的密钥清掉。
  // env 名池则**始终下发**（含空数组）：它是配置条目里的字段，对话框打开时
  // 已回填整组，空数组就代表用户真的把追加行都删了；传 null 会让「删掉最后一把
  // 环境变量」静默失效。
  const dialogCredentialPool = useCallback(() => {
    const { use_env, api_key, extra_keys, extra_envs } = providerDialogForm;
    if (use_env) {
      return { apiKeys: null, apiKeyEnvs: extra_envs.map((n) => n.trim()).filter(Boolean) };
    }
    const pool = [api_key, ...extra_keys].map((k) => k.trim()).filter(Boolean);
    return { apiKeys: pool.length > 0 ? pool : null, apiKeyEnvs: null };
  }, [providerDialogForm]);

  // 变量名或模式变化时自动检查（防抖 300ms，避免逐字输入时反复 invoke）
  useEffect(() => {
    if (!providerDialogForm.use_env) {
      setProviderDialogEnvStatus(null);
      setProviderDialogEnvCheckedName("");
      return;
    }
    const fallback = `${providerDialogForm.provider_type.toUpperCase()}_API_KEY`;
    const name = providerDialogForm.api_key_env.trim() || fallback;
    const timer = setTimeout(() => {
      void checkProviderDialogEnv(name);
    }, 300);
    return () => clearTimeout(timer);
  }, [
    providerDialogForm.use_env,
    providerDialogForm.api_key_env,
    providerDialogForm.provider_type,
    checkProviderDialogEnv,
  ]);

  // 从提供商官网获取模型列表
  const fetchProviderDialogModels = useCallback(async () => {
    const { provider_type, base_url, api_key, use_env, api_key_env } = providerDialogForm;
    if (use_env) {
      if (!base_url.trim()) {
        setProviderDialogFetchError("请先填写 API 端点 (Base URL)");
        return;
      }
      // When using env var, try to get key from process env via Tauri command
      const env_key = api_key_env.trim() || `${provider_type.toUpperCase()}_API_KEY`;
      const key_from_env: string | null = await invoke('get_env_var', { key: env_key });
      if (!key_from_env) {
        setProviderDialogFetchError(`环境变量 ${env_key} 未设置或为空。请先在系统环境变量中配置，或临时切换到明文模式。`);
        return;
      }
    } else {
      if (!api_key.trim() || !base_url.trim()) {
        setProviderDialogFetchError("请先填写 API Key 和 API 端点");
        return;
      }
    }
    setProviderDialogFetchingModels(true);
    setProviderDialogFetchError(null);
    try {
      const models = await invoke<string[]>("fetch_provider_models", {
        providerType: provider_type,
        apiKey: use_env ? "" : api_key,
        baseUrl: base_url,
        // v1.0.324：env 模式传环境变量名（上面已校验存在）
        apiKeyEnv: use_env ? (api_key_env.trim() || `${provider_type.toUpperCase()}_API_KEY`) : null,
      });
      if (models.length > 0) {
        setProviderDialogForm(prev => {
          // 拉取到新模型列表：若当前默认模型不在新列表中，则自动改用第一个模型
          const currentModel = prev.model;
          const nextModel = models.includes(currentModel) ? currentModel : models[0];
          return {
            ...prev,
            available_models: models,
            model: nextModel,
          };
        });
        setProviderDialogFetchError(null);
      } else {
        setProviderDialogFetchError("未获取到模型列表，请检查 API Key 和端点");
      }
    } catch (err) {
      setProviderDialogFetchError(`获取模型列表失败: ${String(err)}`);
    } finally {
      setProviderDialogFetchingModels(false);
    }
  }, [providerDialogForm]);

  // 在对话框中手动添加一个模型
  const addDialogModel = useCallback(() => {
    const m = newDialogModel.trim();
    if (!m) return;
    if (m === "__sinocode_auto__") {
      setProviderDialogFetchError("不允许添加内部标记模型 __sinocode_auto__");
      return;
    }
    setProviderDialogForm(prev => {
      if (prev.available_models.includes(m)) return prev;
      const available_models = [...prev.available_models, m];
      // 若尚无默认模型，自动把新添加的模型设为默认
      const model = prev.model || m;
      return { ...prev, available_models, model };
    });
    setNewDialogModel("");
    setProviderDialogFetchError(null);
  }, [newDialogModel]);

  // 从对话框中移除一个模型
  const removeDialogModel = useCallback((m: string) => {
    setProviderDialogForm(prev => {
      const available_models = prev.available_models.filter(x => x !== m);
      const model = prev.model === m ? (available_models[0] || "") : prev.model;
      return { ...prev, available_models, model };
    });
  }, []);

  // 测试对话框中的连接
  const testProviderDialogConnection = useCallback(async () => {
    setProviderDialogTesting(true);
    setProviderDialogTestResult(null);
    try {
      const { provider_type, api_key, base_url, model, use_env, api_key_env } = providerDialogForm;
      const result = await invoke<string>("test_connection", {
        providerType: provider_type,
        apiKey: use_env ? "" : api_key,
        baseUrl: base_url,
        model,
        secretKey: null,
        // v1.0.324：env 模式传环境变量名（留空回退到 {TYPE}_API_KEY），后端从进程环境读取
        apiKeyEnv: use_env ? (api_key_env.trim() || `${provider_type.toUpperCase()}_API_KEY`) : null,
        // 多把凭据：整池下发，后端据此组轮换池并逐把探活 —— 第一把已超额时
        // 仍应测通（运行期本来就会换到下一把），否则界面会误报「连接失败」。
        ...dialogCredentialPool(),
      });
      setProviderDialogTestResult({ type: "success", message: result });
    } catch (err) {
      setProviderDialogTestResult({ type: "error", message: String(err) });
    } finally {
      setProviderDialogTesting(false);
    }
  }, [providerDialogForm, dialogCredentialPool]);

  // 保存对话框中的提供商配置（一次可保存多个模型，其中一个是默认模型）
  const saveProviderDialog = useCallback(async () => {
    const { provider_type, name, base_url, model, api_key, available_models, use_env, api_key_env } = providerDialogForm;
    if (!name.trim()) {
      toast("error", "提供商名称不能为空");
      return;
    }
    const modelNormalized = (model || "").trim();
    if (!modelNormalized) {
      toast("error", "请指定一个默认模型");
      return;
    }
    // v1.0.443：自定义 provider 的默认模型未必在 available_models 中（模型名为自由文本，
    // 或 available_models 仅保留已验证真实模型而 model 字段为旧值）。保存时若默认模型不在
    // 列表中则自动并入，避免「默认模型必须在模型列表中」导致无法保存；连接测试也改用真实
    // 可用模型，防止用不存在的模型去测试而误判保存失败。
    const effectiveModels = available_models.includes(modelNormalized)
      ? available_models
      : [...available_models, modelNormalized];
    const testModel = available_models.includes(modelNormalized)
      ? modelNormalized
      : (available_models[0] || modelNormalized);

    // 先测试连接（编辑模式 + API Key 留空时跳过——使用原有密钥无法在前端获取）
    const keyIsEmpty = !api_key.trim();
    const needsKey = ["openai", "anthropic", "openrouter", "groq", "mistral", "together", "fireworks", "cohere", "deepseek", "qwen", "zhipu", "wenxin", "moonshot", "minimax", "baichuan", "stepfun", "mimo"].includes(provider_type);
    const shouldTest = !(editingProvider && keyIsEmpty && needsKey);

    if (shouldTest) {
      setProviderDialogTesting(true);
      setProviderDialogTestResult(null);
      try {
        const testResult = await invoke<string>("test_connection", {
          providerType: provider_type,
          apiKey: use_env ? "" : api_key,
          baseUrl: base_url,
          model: testModel,
          secretKey: null,
          // v1.0.324：env 模式传环境变量名（留空回退到 {TYPE}_API_KEY）
          apiKeyEnv: use_env ? (api_key_env.trim() || `${provider_type.toUpperCase()}_API_KEY`) : null,
          ...dialogCredentialPool(),
        });
        setProviderDialogTestResult({ type: "success", message: testResult });
      } catch (err) {
        setProviderDialogTestResult({ type: "error", message: String(err) });
        toast("error", `连接测试失败：${String(err)}（保存已取消）`, 4000);
        setProviderDialogTesting(false);
        return;
      } finally {
        setProviderDialogTesting(false);
      }
    } else {
      setProviderDialogTestResult({ type: "success", message: "（编辑模式，保留原有 API Key，跳过连接测试）" });
    }

    // 测试成功后保存（新增或更新提供商，保存完整模型列表）
    await invoke("save_provider", {
      name: name.trim(),
      // v1.0.284 修复：编辑时允许改名，需传入原始名称，后端据此更新而非新增
      originalName: editingProvider?.name ?? null,
      providerType: provider_type,
      baseUrl: base_url,
      model,
      availableModels: effectiveModels,
      apiKey: use_env ? null : (api_key.trim() || null),
      apiKeyEnv: use_env ? api_key_env.trim() : null,
      // 多把凭据池（第 2..N 把）；null 表示「这次没碰这一项」，后端保持原值
      ...dialogCredentialPool(),
    });

    toast("success", editingProvider ? `提供商「${name.trim()}」已更新` : `提供商「${name.trim()}」已添加`);

    // 刷新列表
    await loadConfiguredProviders();
    window.dispatchEvent(new CustomEvent("config-changed"));
    closeProviderDialog();
  }, [providerDialogForm, dialogCredentialPool, editingProvider, loadConfiguredProviders, closeProviderDialog]);

  // 设置提供商为默认
  const setProviderAsDefault = useCallback(async (name: string) => {
    try {
      await invoke("set_config", { key: "default_provider", value: name });
      await invoke("reorder_providers", { orderedNames: [name, ...configuredProviders.filter(p => p.name !== name).map(p => p.name)] });
      await loadConfiguredProviders();
      window.dispatchEvent(new CustomEvent("config-changed"));
      toast("success", `已将「${name}」设为默认提供商`);
    } catch (err) {
      toast("error", `设置失败：${String(err)}`, 4000);
    }
  }, [configuredProviders, loadConfiguredProviders]);

  // 组件挂载或模型tab激活时加载已配置提供商
  useEffect(() => {
    if (activeTab === "model") {
      loadConfiguredProviders();
      loadMagpieStatus();
      // 重置向导到第一步（仅在无已配置提供商时生效）
      setWizardStep(1);
      setWizardTestResult(null);
    }
  }, [activeTab, loadConfiguredProviders, loadMagpieStatus]);

  // 向导步骤 3：当模型列表拉取完成且当前 default_model 不在列表中时，自动选中第一个
  useEffect(() => {
    if (wizardStep !== 3) return;
    if (fetchingModels || providerModels.length === 0) return;
    const currentModel = modelDraft.default_model.trim();
    if (!currentModel || !providerModels.includes(currentModel)) {
      setModelDraft(prev => ({ ...prev, default_model: providerModels[0] }));
    }
  }, [wizardStep, fetchingModels, providerModels, modelDraft.default_model]);

  // Hooks 管理
  const loadHooks = useCallback(async () => {
    setHooksLoading(true);
    try {
      const hooks = await invoke<HookEntry[]>("list_hooks");
      if (!mountedRef.current) return;
      setHooksList(hooks);
    } catch (err) {
      console.error("Failed to load hooks:", err);
      toast("error", `加载 Hooks 失败: ${err}`);
      if (!mountedRef.current) return;
      setHooksList([]);
    } finally {
      if (mountedRef.current) {
        setHooksLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    if (activeTab === "hooks") {
      loadHooks();
    }
  }, [activeTab, loadHooks]);

  const addHook = useCallback(async () => {
    if (!newHookCommand.trim()) {
      toast("error", "Hook 命令不能为空");
      return;
    }
    const hook: HookEntry = {
      name: `${newHookEvent}-${Date.now()}`,
      event: newHookEvent,
      hook_type: newHookType,
      command: newHookType === "command" ? newHookCommand.trim() : null,
      prompt: newHookType === "prompt" ? newHookCommand.trim() : null,
      agent_config: newHookType === "agent" ? {
        max_iterations: 5,
        system_prompt: newHookCommand.trim(),
        read_only: false,
      } : null,
      matcher: null,
      enabled: true,
      status_message: null,
      timeout: null,
      async_run: false,
      mode: null,
    };
    const prev = hooksList;
    const updated = [...hooksList, hook];
    setHooksList(updated);
    setNewHookCommand("");
    try {
      await invoke("save_hooks", { hooks: updated });
      toast("success", "Hook 已添加");
    } catch (err) {
      setHooksList(prev); // 回滚乐观更新
      toast("error", `保存 Hook 失败: ${err}`);
    }
  }, [newHookEvent, newHookType, newHookCommand, hooksList]);

  const deleteHook = useCallback(async (index: number) => {
    const prev = hooksList;
    const updated = hooksList.filter((_, i) => i !== index);
    setHooksList(updated);
    try {
      await invoke("save_hooks", { hooks: updated });
      toast("success", "Hook 已删除");
    } catch (err) {
      setHooksList(prev); // 回滚乐观更新
      toast("error", `保存 Hook 失败: ${err}`);
    }
  }, [hooksList]);

  const toggleHook = useCallback(async (index: number) => {
    const prev = hooksList;
    const updated = hooksList.map((h, i) =>
      i === index ? { ...h, enabled: !h.enabled } : h
    );
    setHooksList(updated);
    try {
      await invoke("save_hooks", { hooks: updated });
    } catch (err) {
      setHooksList(prev); // 回滚乐观更新
      toast("error", `保存 Hook 失败: ${err}`);
    }
  }, [hooksList]);

  // Load available tools when security tab is active
  const loadAvailableTools = useCallback(async () => {
    setToolsLoading(true);
    try {
      const tools = await invoke<ToolInfo[]>("list_available_tools");
      if (!mountedRef.current) return;
      setAvailableTools(tools);
    } catch (err) {
      console.error("Failed to load available tools:", err);
      if (!mountedRef.current) return;
      setAvailableTools([]);
      toast("error", `加载工具列表失败: ${err}`, 4000);
    } finally {
      if (mountedRef.current) {
        setToolsLoading(false);
      }
    }
  }, []);

  // 加载"已信任命令列表"（持久化审批规则）
  const loadApprovalRules = useCallback(async () => {
    setApprovalRulesLoading(true);
    try {
      const rules = await invoke<
        Array<{ pattern: string; operation: string; project_path: string }>
      >("get_approval_rules");
      if (!mountedRef.current) return;
      setApprovalRules(rules || []);
    } catch (err) {
      console.error("Failed to load approval rules:", err);
      if (!mountedRef.current) return;
      setApprovalRules([]);
    } finally {
      if (mountedRef.current) {
        setApprovalRulesLoading(false);
      }
    }
  }, []);

  // 移除一条已信任命令
  const removeApprovalRule = useCallback(
    async (pattern: string) => {
      try {
        await invoke("remove_approval_rule", { pattern });
        setApprovalRules((prev) => prev.filter((r) => r.pattern !== pattern));
        toast("success", `已移除信任命令: ${pattern}`);
      } catch (err) {
        toast("error", `移除信任命令失败: ${err}`, 4000);
      }
    },
    []
  );

  useEffect(() => {
    if (activeTab === "security") {
      loadAvailableTools();
      loadApprovalRules();
    }
  }, [activeTab, loadAvailableTools, loadApprovalRules]);

  // 清理防抖定时器，避免卸载后 setState；同步 flush 挂起的保存避免丢失
  useEffect(() => {
    return () => {
      Object.values(apiKeyTimerRef.current).forEach(timer => {
        if (timer) clearTimeout(timer);
      });
      if (customInstructionsTimerRef.current) {
        clearTimeout(customInstructionsTimerRef.current);
      }
      Object.entries(pendingApiKeysRef.current).forEach(([provider, value]) => {
        // R14-F11: 记录 API Key 持久化失败，便于排查
        invoke("set_config", { key: `api_key.${provider}`, value }).catch((e) => {
          console.error(`API Key 持久化失败 (provider=${provider}):`, e);
        });
      });
    };
  }, []);

  //=enh: 一键填充内置推荐 MCP 服务器表单（参数经真实握手验证，见添加说明）
  const fillRecommendedMcp = (
    preset: "tavily" | "playwright" | "docker" | "fetch" | "npms",
  ) => {
    // 无 Key 预设的统一填充
    const fillNoKey = (name: string, command: string, args: string) => {
      setNewMcpName(name);
      setNewMcpCommand(command);
      setNewMcpArgs(args);
      setNewMcpEnvKey("");
      setNewMcpEnvValue("");
    };
    switch (preset) {
      case "tavily":
        setNewMcpName("Tavily Search");
        setNewMcpCommand("npx");
        setNewMcpArgs("-y tavily-mcp");
        setNewMcpEnvKey("TAVILY_API_KEY");
        setNewMcpEnvValue("");
        toast("info", "已填充 Tavily 参数；TAVILY_BASE_URL 将自动指向国内镜像 api.tavily.cn，只需填写 API Key 即可安装", 4000);
        break;
      case "playwright":
        fillNoKey("Playwright", "npx", "-y @playwright/mcp");
        toast("info", "已填充 Playwright 参数；首次启动会下载浏览器内核，无需 API Key", 4000);
        break;
      case "docker":
        fillNoKey("Docker", "npx", "-y mcp-server-docker");
        toast("info", "已填充 Docker 参数（社区第三方实现）；请确认 Docker Desktop 已安装并启动", 4000);
        break;
      case "fetch":
        fillNoKey("Fetch", "uvx", "mcp-server-fetch");
        toast("info", "已填充 Fetch 参数（官方 Python 包，uvx 运行）；若报命令不存在请先 pip install uv 并重启 SinoCode", 6000);
        break;
      case "npms":
        fillNoKey("npm Search", "npx", "-y mcp-server-npms");
        toast("info", "已填充 npm 搜索参数，无需 API Key", 4000);
        break;
    }
  };

  // Add MCP server
  const addMcpServer = useCallback(async () => {
    if (!newMcpName.trim() || !newMcpCommand.trim()) return;
    try {
      const args = newMcpArgs.trim() ? newMcpArgs.trim().split(/\s+/) : [];
      const env: Record<string, string> = {};
      if (newMcpEnvKey.trim() && newMcpEnvValue.trim()) {
        env[newMcpEnvKey.trim()] = newMcpEnvValue.trim();
      }
      await invoke("install_mcp_skill", {
        name: newMcpName.trim(),
        command: newMcpCommand.trim(),
        args,
        env,
      });
      setNewMcpName("");
      setNewMcpCommand("");
      setNewMcpArgs("");
      setNewMcpEnvKey("");
      setNewMcpEnvValue("");
      loadMcpServers();
      toast("success", `MCP 服务器 '${newMcpName.trim()}' 安装成功`, 3000);
    } catch (err) {
      console.error("Failed to add MCP server:", err);
      toast("error", `添加 MCP 服务器失败: ${err}`, 15000);
    }
  }, [newMcpName, newMcpCommand, newMcpArgs, newMcpEnvKey, newMcpEnvValue, loadMcpServers]);

  // Delete MCP server（显示确认对话框）
  const deleteMcpServer = useCallback((name: string) => {
    setDeleteConfirm({ type: "mcp", name });
  }, []);

  // 实际执行删除 MCP 服务器
  const doDeleteMcpServer = async (name: string) => {
    try {
      await invoke("uninstall_mcp_server", { name });
      loadMcpServers();
      toast("success", `已删除 MCP 服务器: ${name}`);
    } catch (err) {
      toast("error", `删除 MCP 服务器失败: ${err}`);
    }
  };

  // 确认删除
  const handleDeleteConfirm = async () => {
    if (!deleteConfirm) return;
    const { type, name } = deleteConfirm;
    setDeleteConfirm(null);
    if (type === "mcp") {
      await doDeleteMcpServer(name);
    } else if (type === "apiKey") {
      await doDeleteApiKey(name);
    }
  };

  // Reload MCP servers
  const reloadMcpServers = useCallback(async () => {
    try {
      await invoke("reload_mcp_servers");
      loadMcpServers();
    } catch (err) {
      console.error("Failed to reload MCP servers:", err);
      toast("error", `重新加载 MCP 服务器失败: ${err}`);
    }
  }, [loadMcpServers]);

  // 启用/停用 MCP 服务器（停用后启动不连接、工具不进入提示词；启用即时连接）
  const [mcpToggling, setMcpToggling] = useState<string | null>(null);
  const toggleMcpServer = useCallback(async (name: string, enabled: boolean) => {
    setMcpToggling(name);
    try {
      await invoke("set_mcp_enabled", { name, enabled });
      await loadMcpServers();
      toast(
        "success",
        enabled
          ? `MCP 服务器 '${name}' 已启用并连接，工具已加入提示词`
          : `MCP 服务器 '${name}' 已停用，工具不再进入提示词（配置已保留）`,
        3500
      );
    } catch (err) {
      console.error("Failed to toggle MCP server:", err);
      toast("error", `${enabled ? "启用" : "停用"} MCP 服务器失败: ${err}`, 5000);
      await loadMcpServers();
    } finally {
      setMcpToggling(null);
    }
  }, [loadMcpServers]);

  // Close on Esc (但在输入框中不关闭，避免编辑时意外丢失；确认对话框打开时优先关闭对话框)
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (deleteConfirm) {
        setDeleteConfirm(null);
        return;
      }
      const target = e.target as HTMLElement;
      if (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable) {
        return;
      }
      onClose();
    };
    document.addEventListener("keydown", handleKeyDown);
    return () => document.removeEventListener("keydown", handleKeyDown);
  }, [onClose, deleteConfirm]);

  const renderTabContent = () => {
    if (!config) return null;

    switch (activeTab) {
      case "model":
        return (
          <div className="space-y-5">
            {/* 提示信息 */}
            <div className="flex items-start gap-2 p-3 bg-accent/10 border border-accent/20 rounded-lg">
              <FiAlertCircle className="w-4 h-4 text-accent flex-shrink-0 mt-0.5" />
              <p className="text-xs text-text-secondary">
                {configuredProviders.length === 0
                  ? "欢迎使用 SinoCode！请通过下方向导完成首次模型配置（仅需 3 步）。"
                  : "修改配置后点击底部「保存」按钮，系统会先测试连接，连接成功才会保存配置。"}
              </p>
            </div>

            {/* 已验证的提供商列表（可排序，排在最上面的为默认使用的模型） */}
            {configuredProviders.length > 0 && (
              <div className="border border-border rounded-lg overflow-hidden">
                <div className="flex items-center justify-between px-4 py-2.5 bg-surface-hover border-b border-border">
                  <div className="flex items-center gap-2">
                    <FiCpu className="w-4 h-4 text-accent" />
                    <span className="text-sm font-medium">已配置提供商</span>
                    <span className="text-xs text-text-tertiary">
                      （排在前面的优先使用，第一个为默认模型，后续为回退模型）
                    </span>
                  </div>
                  <div className="flex items-center gap-2">
                    {reordering && <span className="text-xs text-accent">排序中...</span>}
                    <button
                      type="button"
                      onClick={openAddProviderDialog}
                      className="flex items-center gap-1 px-2 py-1 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors"
                    >
                      <FiPlus className="w-3 h-3" />
                      添加提供商
                    </button>
                  </div>
                </div>
                <div className="divide-y divide-border">
                  {configuredProviders.map((p, idx) => (
                    <div
                      key={p.name}
                      className={`flex items-center gap-3 px-4 py-2.5 ${
                        idx === 0 ? "bg-accent/5" : ""
                      } ${!p.is_active ? "opacity-50" : ""}`}
                    >
                      {/* 排序按钮 */}
                      <div className="flex flex-col gap-0.5">
                        <button
                          type="button"
                          onClick={() => moveProviderUp(idx)}
                          disabled={idx === 0 || reordering}
                          className="p-0.5 rounded text-text-tertiary hover:text-text hover:bg-surface-hover disabled:opacity-30 disabled:cursor-not-allowed transition-colors"
                          title="上移"
                          aria-label="上移"
                        >
                          <FiChevronUp className="w-3.5 h-3.5" />
                        </button>
                        <button
                          type="button"
                          onClick={() => moveProviderDown(idx)}
                          disabled={idx === configuredProviders.length - 1 || reordering}
                          className="p-0.5 rounded text-text-tertiary hover:text-text hover:bg-surface-hover disabled:opacity-30 disabled:cursor-not-allowed transition-colors"
                          title="下移"
                          aria-label="下移"
                        >
                          <FiChevronDown className="w-3.5 h-3.5" />
                        </button>
                      </div>
                      {/* 序号 */}
                      <span className="text-xs text-text-tertiary w-6 text-center">
                        {idx === 0 ? "★" : idx + 1}
                      </span>
                      {/* 提供商信息 */}
                      <div className="flex-1 min-w-0">
                        <div className="flex items-center gap-2">
                          <span className="text-sm font-medium truncate">{p.name}</span>
                          {idx === 0 && (
                            <span className="text-xs px-1.5 py-0.5 rounded bg-accent/20 text-accent">默认</span>
                          )}
                          {p.is_active ? (
                            /* 已验证用对号图标表达；回退次序由左侧序号与表头/底部说明承载，不再单列徽章 */
                            <span
                              className="flex items-center justify-center w-5 h-5 rounded bg-success/20 text-success"
                              title="已验证"
                              aria-label="已验证"
                            >
                              <FiCheck className="w-3.5 h-3.5" />
                            </span>
                          ) : (
                            <span className="text-xs px-1.5 py-0.5 rounded bg-error/20 text-error">未验证</span>
                          )}
                        </div>
                        <div className="text-xs text-text-tertiary truncate">
                          {p.model} · {p.provider_type}
                        </div>
                      </div>
                      {/* 可用模型数量 */}
                      {p.available_models.length > 0 && (
                        <span className="text-xs text-text-tertiary whitespace-nowrap">
                          {p.available_models.length} 个模型
                        </span>
                      )}
                      {/* 操作按钮 */}
                      <div className="flex items-center gap-1">
                        {idx !== 0 && (
                          <button
                            type="button"
                            onClick={() => setProviderAsDefault(p.name)}
                            className="p-1 rounded text-text-tertiary hover:text-accent hover:bg-accent/10 transition-colors"
                            title="设为默认"
                          >
                            <FiStar className="w-3.5 h-3.5" />
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => openEditProviderDialog(p)}
                          className="p-1 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
                          title="编辑"
                        >
                          <FiEdit className="w-3.5 h-3.5" />
                        </button>
                        <button
                          type="button"
                          onClick={() => handleRemoveCustomProvider(p.name)}
                          className="p-1 rounded text-text-tertiary hover:text-error hover:bg-error/10 transition-colors"
                          title="删除"
                        >
                          <FiTrash2 className="w-3.5 h-3.5" />
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
                {configuredProviders.length > 1 && (
                  <div className="px-4 py-2 bg-surface-hover border-t border-border">
                    <p className="text-xs text-text-tertiary">
                      提示：第一个（★）为默认使用的模型，后续为回退模型。如果默认模型出错，将自动尝试后续模型。
                    </p>
                  </div>
                )}
              </div>
            )}

            {/* 无已配置提供商时显示添加按钮 */}
            {configuredProviders.length === 0 && (
              <div className="border border-dashed border-border rounded-lg p-6 text-center">
                <FiServer className="w-8 h-8 text-text-tertiary mx-auto mb-2" />
                <p className="text-sm text-text-secondary mb-3">暂无已配置的大模型提供商</p>
                <button
                  type="button"
                  onClick={openAddProviderDialog}
                  className="inline-flex items-center gap-1.5 px-4 py-2 text-sm bg-accent/20 text-accent rounded-lg hover:bg-accent/30 transition-colors"
                >
                  <FiPlus className="w-4 h-4" />
                  添加第一个大模型提供商
                </button>
              </div>
            )}

            {/* 国际模型开关 */}
            <SettingField
              label="显示国际模型提供商"
              description="国外提供商（OpenAI/Anthropic/Groq等）在国内默认隐藏，需要时打开此开关"
              saving={savingKey === "show_international_models"}
              saved={savedKey === "show_international_models"}
              inline
            >
              <ToggleSwitch
                checked={showInternationalModels}
                onChange={(v) => {
                  setShowInternationalModels(v);
                  saveConfig("show_international_models", String(v));
                }}
                label="显示国际模型提供商"
              />
            </SettingField>

            {/* Magpie 本地网关（一等公民 provider） */}
            <div className="border border-border rounded-lg overflow-hidden">
              <div className="flex items-center justify-between px-4 py-2.5 bg-surface-hover border-b border-border">
                <div className="flex items-center gap-2 min-w-0">
                  <FiWifi className="w-4 h-4 text-accent shrink-0" />
                  <span className="text-sm font-medium">Magpie 本地网关</span>
                  <span className="text-xs px-1.5 py-0.5 rounded bg-accent/10 text-accent">
                    OpenAI 兼容
                  </span>
                </div>
                <div className="flex items-center gap-1.5 shrink-0">
                  {magpieLoading ? (
                    <>
                      <FiLoader className="w-3 h-3 animate-spin text-text-tertiary" />
                      <span className="text-xs text-text-tertiary">检测中…</span>
                    </>
                  ) : magpieStatus?.detected ? (
                    <>
                      <FiCheck className="w-3 h-3 text-success" />
                      <span className="text-xs text-success">
                        已检测到{magpieStatus.version ? ` v${magpieStatus.version}` : ""}
                      </span>
                    </>
                  ) : (
                    <>
                      <FiAlertCircle className="w-3 h-3 text-warning" />
                      <span className="text-xs text-warning">未检测到</span>
                    </>
                  )}
                  <button
                    type="button"
                    onClick={loadMagpieStatus}
                    disabled={magpieLoading}
                    className="p-1 rounded text-text-tertiary hover:text-text hover:bg-surface-active transition-colors disabled:opacity-50"
                    title="重新检测 Magpie"
                    aria-label="重新检测 Magpie"
                  >
                    <FiRefreshCw className={`w-3 h-3 ${magpieLoading ? "animate-spin" : ""}`} />
                  </button>
                </div>
              </div>

              <div className="p-4 space-y-3">
                <p className="text-xs text-text-tertiary leading-relaxed">
                  把 Magpie 作为<strong className="text-text-secondary">一个</strong> OpenAI 兼容 provider
                  接入：Magpie 里已连接的订阅、API Key、本地模型和路由组会统一出现在模型列表中。
                  连接只新增 provider 并设为默认，<strong className="text-text-secondary">不会替换或删除</strong>你已有的任何提供商。
                </p>

                {magpieStatus && (
                  <div className="text-xs text-text-tertiary space-y-1">
                    <div>
                      探测地址：
                      <span className="font-mono text-text-secondary ml-1">
                        http://127.0.0.1:{magpieStatus.port}
                      </span>
                    </div>
                    {magpieStatus.configured && (
                      <div>
                        已接入端点：
                        <span className="font-mono text-text-secondary ml-1">{magpieStatus.base_url}</span>
                      </div>
                    )}
                    {magpieSettingsPath && (
                      <div className="truncate" title={magpieSettingsPath}>
                        端口来源（只读）：
                        <span className="font-mono text-text-secondary ml-1">{magpieSettingsPath}</span>
                      </div>
                    )}
                  </div>
                )}

                {magpieError && (
                  <div className="rounded border border-error/40 bg-error/10 px-3 py-2 text-xs text-error leading-relaxed break-words">
                    {magpieError}
                  </div>
                )}

                {magpieStatus?.configured ? (
                  <div className="space-y-3">
                    <div>
                      <label className="block text-xs text-text-secondary mb-1">
                        默认模型（{magpieStatus.models.length} 个可用模型）
                      </label>
                      <select
                        value={magpieStatus.default_model}
                        onChange={(e) => handleMagpieSelectModel(e.target.value)}
                        disabled={magpieAction !== null}
                        className="input w-full text-xs font-mono"
                      >
                        {magpieStatus.models.map(m => (
                          <option key={m} value={m}>{m}</option>
                        ))}
                        {magpieStatus.default_model && !magpieStatus.models.includes(magpieStatus.default_model) && (
                          <option value={magpieStatus.default_model}>
                            {magpieStatus.default_model}（已不在目录中）
                          </option>
                        )}
                      </select>
                      <p className="mt-1 text-xs text-text-tertiary">
                        选择后会同时把 Magpie 设为默认提供商。模型列表来自 Magpie 的
                        <span className="font-mono mx-1">GET /v1/models</span>，增减模型请在 Magpie 中操作后点「刷新模型」。
                      </p>
                    </div>
                    <div className="flex items-center gap-2 flex-wrap">
                      <button
                        type="button"
                        onClick={handleMagpieRefresh}
                        disabled={magpieAction !== null}
                        className="flex items-center gap-1 px-3 py-1.5 text-xs rounded bg-surface-hover text-text-secondary hover:bg-surface-active transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                      >
                        {magpieAction === "refresh"
                          ? <FiLoader className="w-3 h-3 animate-spin" />
                          : <FiRefreshCw className="w-3 h-3" />}
                        刷新模型
                      </button>
                      {!magpieStatus.is_default && (
                        <button
                          type="button"
                          onClick={() => handleMagpieSelectModel(magpieStatus.default_model)}
                          disabled={magpieAction !== null || !magpieStatus.default_model}
                          className="flex items-center gap-1 px-3 py-1.5 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                        >
                          <FiStar className="w-3 h-3" />
                          设为默认
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={handleMagpieDisconnect}
                        disabled={magpieAction !== null}
                        className="flex items-center gap-1 px-3 py-1.5 text-xs rounded bg-error/10 text-error hover:bg-error/20 transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                      >
                        {magpieAction === "disconnect"
                          ? <FiLoader className="w-3 h-3 animate-spin" />
                          : <FiTrash2 className="w-3 h-3" />}
                        断开并恢复
                      </button>
                      {magpieStatus.is_default && (
                        <span className="text-xs text-success">当前默认提供商</span>
                      )}
                    </div>
                  </div>
                ) : (
                  <div className="space-y-2">
                    <button
                      type="button"
                      onClick={handleMagpieConnect}
                      disabled={magpieAction !== null || magpieLoading || !magpieStatus?.detected}
                      className="flex items-center gap-1 px-3 py-1.5 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                    >
                      {magpieAction === "connect"
                        ? <FiLoader className="w-3 h-3 animate-spin" />
                        : <FiPlus className="w-3 h-3" />}
                      连接 Magpie
                    </button>
                    <p className="text-xs text-text-tertiary leading-relaxed">
                      {magpieStatus?.detected
                        ? "点击后会自动拉取模型目录，写入名为 magpie 的 provider（OpenAI 兼容），并设为默认。"
                        : "未检测到 Magpie。请先安装并启动 Magpie（桌面端或 magpie serve），再点右上角刷新图标重新检测。"}
                    </p>
                  </div>
                )}

                {/* 使用说明（常驻可折叠） */}
                <div className="border-t border-border pt-2">
                  <button
                    type="button"
                    onClick={() => setShowMagpieGuide(v => !v)}
                    className="w-full flex items-center justify-between py-1 text-xs text-text-secondary hover:text-text transition-colors"
                  >
                    <span>使用说明：安装、连接、切换与排障</span>
                    {showMagpieGuide
                      ? <FiChevronUp className="w-3.5 h-3.5" />
                      : <FiChevronDown className="w-3.5 h-3.5" />}
                  </button>
                  {showMagpieGuide && (
                    <div className="mt-2 rounded bg-surface-active/30 p-3 text-xs text-text-secondary leading-relaxed space-y-2">
                      <ol className="list-decimal pl-4 space-y-1.5">
                        <li>
                          <strong className="text-text">安装并启动 Magpie</strong>：从
                          <span className="font-mono mx-1">github.com/yetone/magpie</span>
                          安装桌面端或 CLI，然后启动（桌面端保持运行，或执行
                          <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">magpie serve</code>）。
                          默认监听 <code className="px-1 py-0.5 bg-surface-active rounded font-mono">127.0.0.1:3425</code>；
                          改过端口时 Magpie 会写入
                          <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">~/.config/magpie/settings.json</code>
                          的 <code className="px-1 py-0.5 bg-surface-active rounded font-mono">port</code>，SinoCode 只读取该文件，绝不修改。
                        </li>
                        <li>
                          <strong className="text-text">连接</strong>：点上方「连接 Magpie」。SinoCode 先请求
                          <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">GET /api/hello</code>
                          确认对端确实是 Magpie，再从
                          <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">GET /v1/models</code>
                          拉取你已启用的模型。写入的 provider 名为
                          <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">magpie</code>，
                          端点 <code className="px-1 py-0.5 bg-surface-active rounded font-mono">http://127.0.0.1:&lt;port&gt;/v1</code>，
                          客户端 key 固定为
                          <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">magpie-sinocode</code>
                          （本机免鉴权，这个 key 只用于在 Magpie 的 Usage / 请求日志里标明调用来自 SinoCode）。
                        </li>
                        <li>
                          <strong className="text-text">选择模型</strong>：下拉框里是 Magpie 已启用的模型
                          （形如 <code className="px-1 py-0.5 bg-surface-active rounded font-mono">provider/model</code>
                          或路由组名）。想增加/隐藏模型请到 Magpie 里操作，然后回来点「刷新模型」——
                          刷新会保留你当前选中的模型，只有它被移除时才回退到第一个。
                        </li>
                        <li>
                          <strong className="text-text">共存与切回</strong>：Magpie 只是多出来的一个 provider，
                          你原有的 DeepSeek / OpenAI 等条目完全保留。想切回去，在「模型与提供商」里把默认提供商
                          改成原来的那个，或直接在 Magpie 卡片点「断开并恢复」——后者会删除
                          <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">magpie</code>
                          条目并把默认提供商/模型精确还原到接入前的状态。
                        </li>
                        <li>
                          <strong className="text-text">排障</strong>：
                          <ul className="list-disc pl-4 mt-1 space-y-0.5">
                            <li>卡片显示「未检测到」：确认 Magpie 进程在运行；刚启动可点「重新检测」。</li>
                            <li>端口被改过：以 settings.json 的 port 为准；文件读不到时回退到 3425。</li>
                            <li>本机访问不走系统代理（SinoCode 对 loopback 显式禁用代理），代理开着也不影响检测。</li>
                            <li>模型目录为空：先在 Magpie 里连接至少一个上游并启用模型。</li>
                            <li>想临时停用 Magpie：断开即可；Magpie 没装/没启动也不影响其它 provider。</li>
                          </ul>
                        </li>
                      </ol>
                      <p className="text-text-tertiary">
                        等价 CLI：
                        <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">sinocode provider magpie status</code>
                        /
                        <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">on</code>
                        /
                        <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">off</code>
                        /
                        <code className="mx-1 px-1 py-0.5 bg-surface-active rounded font-mono">models</code>
                      </p>
                    </div>
                  )}
                </div>
              </div>
            </div>

            {/* 自定义 OpenAI 提供商管理 */}
            <div className="border border-border rounded-lg overflow-hidden">
              <div className="flex items-center justify-between px-4 py-2.5 bg-surface-hover border-b border-border">
                <div className="flex items-center gap-2">
                  <FiServer className="w-4 h-4 text-accent" />
                  <span className="text-sm font-medium">自定义 OpenAI 提供商</span>
                  <span className="text-xs text-text-tertiary">
                    （可添加多个 OpenAI 兼容的提供商，模型完全由用户输入）
                  </span>
                </div>
                {!showCustomForm && (
                  <button
                    type="button"
                    onClick={() => setShowCustomForm(true)}
                    className="flex items-center gap-1 px-2 py-1 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors"
                  >
                    <FiPlus className="w-3 h-3" />
                    添加
                  </button>
                )}
              </div>

              {/* 已添加的自定义提供商列表 */}
              {customProviders.length > 0 && (
                <div className="divide-y divide-border">
                  {customProviders.map((p) => (
                    <div key={p.name} className="flex items-center gap-3 px-4 py-2.5">
                      <div className="flex-1 min-w-0">
                        <div className="flex items-center gap-2">
                          <span className="text-sm font-medium truncate">{p.name}</span>
                          <span className="text-xs px-1.5 py-0.5 rounded bg-surface-hover text-text-tertiary">
                            OpenAI 格式
                          </span>
                        </div>
                        <div className="text-xs text-text-tertiary truncate">
                          {p.baseUrl || "未设置端点"}
                        </div>
                        <div className="text-xs text-text-tertiary truncate">
                          {p.models.length > 0 ? `${p.models.length} 个模型: ${p.models.join(", ")}` : "无模型"}
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => handleRemoveCustomProvider(p.name)}
                        className="p-1 rounded text-error hover:bg-error/10 transition-colors"
                        title="删除"
                        aria-label={`删除 ${p.name}`}
                      >
                        <FiTrash2 className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  ))}
                </div>
              )}

              {/* 新建自定义提供商表单 */}
              {showCustomForm && (
                <div className="p-4 space-y-3 bg-surface-active/30">
                  <div>
                    <label className="block text-xs text-text-secondary mb-1">提供商名称 *</label>
                    <input
                      type="text"
                      value={newCustomName}
                      onChange={(e) => setNewCustomName(e.target.value)}
                      placeholder="例如: ecloud"
                      className="input w-full"
                    />
                  </div>
                  <div>
                    <label className="block text-xs text-text-secondary mb-1">API 端点 (Base URL) *</label>
                    <input
                      type="text"
                      value={newCustomBaseUrl}
                      onChange={(e) => setNewCustomBaseUrl(e.target.value)}
                      placeholder="https://your-endpoint.com/v1"
                      className="input w-full"
                    />
                  </div>
                  <div>
                    <label className="block text-xs text-text-secondary mb-1">
                      模型列表 *（每行一个或用逗号分隔，不预置任何模型）
                    </label>
                    <textarea
                      value={newCustomModels}
                      onChange={(e) => setNewCustomModels(e.target.value)}
                      placeholder={"例如:\ncm-code-latest\ndeepseek-chat\nqwen-plus"}
                      rows={4}
                      className="input w-full font-mono text-xs"
                    />
                    <p className="mt-1 text-xs text-text-tertiary">
                      模型名称需与提供商实际支持的模型完全一致
                    </p>
                  </div>
                  <div>
                    <label className="block text-xs text-text-secondary mb-1">API Key（可选）</label>
                    <input
                      type="password"
                      value={newCustomApiKey}
                      onChange={(e) => setNewCustomApiKey(e.target.value)}
                      placeholder="留空表示无需 API Key"
                      className="input w-full"
                    />
                  </div>
                  <div className="flex items-center gap-2 pt-1">
                    <button
                      type="button"
                      onClick={handleAddCustomProvider}
                      disabled={addingCustom}
                      className="flex items-center gap-1 px-3 py-1.5 text-xs rounded bg-success/20 text-success hover:bg-success/30 transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                    >
                      {addingCustom ? <FiLoader className="w-3 h-3 animate-spin" /> : <FiPlus className="w-3 h-3" />}
                      保存提供商
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setShowCustomForm(false);
                        setNewCustomName("");
                        setNewCustomBaseUrl("");
                        setNewCustomModels("");
                        setNewCustomApiKey("");
                      }}
                      disabled={addingCustom}
                      className="px-3 py-1.5 text-xs rounded bg-surface-hover text-text-secondary hover:bg-surface-active transition-colors"
                    >
                      取消
                    </button>
                  </div>
                </div>
              )}

              {customProviders.length === 0 && !showCustomForm && (
                <div className="px-4 py-3 text-xs text-text-tertiary text-center">
                  暂无自定义提供商，点击上方「添加」按钮创建
                </div>
              )}
            </div>

            {/* 首次配置向导：无已配置提供商时引导用户 3 步完成配置 */}
            {configuredProviders.length === 0 && (
              <div className="border border-accent/30 rounded-lg overflow-hidden bg-accent/5">
                {/* 向导标题 */}
                <div className="flex items-center gap-2 px-4 py-3 bg-accent/10 border-b border-accent/20">
                  <FiZap className="w-4 h-4 text-accent" />
                  <span className="text-sm font-medium text-text">快速配置向导</span>
                  <span className="text-xs text-text-tertiary">（3 步完成首次配置）</span>
                </div>

                {/* 步骤指示器 */}
                <div className="flex items-center px-4 py-2.5 border-b border-border bg-surface/50">
                  {[
                    { n: 1, label: "选择提供商" },
                    { n: 2, label: "输入密钥" },
                    { n: 3, label: "测试并保存" },
                  ].map((s, i) => (
                    <div key={s.n} className="flex items-center flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className={`flex items-center justify-center w-5 h-5 rounded-full text-2xs font-bold ${
                          wizardStep >= s.n ? "bg-accent text-white" : "bg-surface-active text-text-tertiary"
                        }`}>
                          {wizardStep > s.n ? <FiCheck className="w-3 h-3" /> : s.n}
                        </span>
                        <span className={`text-xs ${wizardStep >= s.n ? "text-text" : "text-text-tertiary"}`}>
                          {s.label}
                        </span>
                      </div>
                      {i < 2 && (
                        <div className={`flex-1 h-px mx-2 ${wizardStep > s.n ? "bg-accent" : "bg-border"}`} />
                      )}
                    </div>
                  ))}
                </div>

                {/* Step 1: 选择提供商 */}
                {wizardStep === 1 && (
                  <div className="p-4 space-y-3">
                    <p className="text-xs text-text-secondary">
                      选择你要使用的 AI 模型提供商。国内提供商推荐 DeepSeek、通义千问；本地运行可选 Ollama。
                    </p>
                    <div className="grid grid-cols-2 gap-2">
                      {PROVIDER_GROUPS.filter(g => g.label !== "国际" || showInternationalModels).flatMap(g =>
                        g.providers.map(p => (
                          <button
                            key={p.value}
                            type="button"
                            onClick={() => {
                              switchProvider(p.value);
                              setWizardStep(2);
                            }}
                            className={`flex flex-col items-start gap-1 p-3 rounded-lg border text-left transition-all ${
                              modelDraft.default_provider === p.value
                                ? "border-accent bg-accent/15"
                                : "border-border bg-surface hover:border-accent/50 hover:bg-surface-hover"
                            }`}
                          >
                            <div className="flex items-center gap-2">
                              <span className="text-sm font-medium text-text">{p.label}</span>
                              {!p.needsApiKey && (
                                <span className="text-2xs px-1 py-0.5 rounded bg-success/15 text-success">免密钥</span>
                              )}
                            </div>
                            <span className="text-2xs text-text-tertiary">
                              {p.models.length > 0 ? `${p.models.length} 个模型` : "自定义模型"}
                            </span>
                            <span className="text-2xs text-text-tertiary truncate w-full">
                              {g.label}
                            </span>
                          </button>
                        ))
                      )}
                    </div>
                    {!showInternationalModels && (
                      <button
                        type="button"
                        onClick={() => {
                          setShowInternationalModels(true);
                          saveConfig("show_international_models", "true");
                        }}
                        className="text-xs text-accent hover:underline"
                      >
                        显示国际模型提供商（OpenAI/Anthropic 等）
                      </button>
                    )}
                  </div>
                )}

                {/* Step 2: 输入 API 密钥 */}
                {wizardStep === 2 && (
                  <div className="p-4 space-y-3">
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        onClick={() => setWizardStep(1)}
                        className="text-xs text-text-tertiary hover:text-text"
                      >
                        ← 返回
                      </button>
                      <span className="text-sm font-medium text-text">
                        {findProvider(modelDraft.default_provider)?.label || modelDraft.default_provider}
                      </span>
                    </div>
                    {findProvider(modelDraft.default_provider)?.needsApiKey !== false ? (
                      <>
                        <div>
                          <label className="block text-xs text-text-secondary mb-1">API 密钥 *</label>
                          <div className="relative">
                            <input
                              type={showApiKey[modelDraft.default_provider] ? "text" : "password"}
                              value={modelDraft.api_key}
                              onChange={(e) => updateModelDraft("api_key", e.target.value)}
                              className="input w-full pr-8"
                              placeholder={`输入 ${modelDraft.default_provider} API Key...`}
                              autoFocus
                            />
                            <button
                              type="button"
                              onClick={() => setShowApiKey(prev => ({ ...prev, [modelDraft.default_provider]: !prev[modelDraft.default_provider] }))}
                              className="absolute right-2 top-1/2 -translate-y-1/2 text-text-tertiary hover:text-text"
                              title={showApiKey[modelDraft.default_provider] ? "隐藏" : "显示"}
                            >
                              <FiEye className="w-3.5 h-3.5" />
                            </button>
                          </div>
                        </div>
                        <div>
                          <label className="block text-xs text-text-secondary mb-1">API 端点（可选）</label>
                          <input
                            type="text"
                            value={modelDraft.base_url}
                            onChange={(e) => updateModelDraft("base_url", e.target.value)}
                            className="input w-full"
                            placeholder={findProvider(modelDraft.default_provider)?.baseUrl || "https://..."}
                          />
                        </div>
                        <button
                          type="button"
                          onClick={() => setWizardStep(3)}
                          disabled={!modelDraft.api_key.trim()}
                          className="btn-primary w-full disabled:opacity-50 disabled:cursor-not-allowed"
                        >
                          下一步 →
                        </button>
                      </>
                    ) : (
                      <>
                        <p className="text-xs text-text-tertiary">
                          本地模型通常无需 API Key，可直接进入下一步。
                        </p>
                        <button
                          type="button"
                          onClick={() => setWizardStep(3)}
                          className="btn-primary w-full"
                        >
                          下一步 →
                        </button>
                      </>
                    )}
                  </div>
                )}

                {/* Step 3: 测试并选择模型 */}
                {wizardStep === 3 && (
                  <div className="p-4 space-y-3">
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        onClick={() => { setWizardStep(2); setWizardTestResult(null); }}
                        className="text-xs text-text-tertiary hover:text-text"
                      >
                        ← 返回
                      </button>
                      <span className="text-sm font-medium text-text">选择模型并测试</span>
                    </div>
                    <div>
                      <label className="block text-xs text-text-secondary mb-1">
                        默认模型 {fetchingModels && <span className="text-text-tertiary">（正在获取可用模型列表...）</span>}
                      </label>
                      <input
                        type="text"
                        value={modelDraft.default_model}
                        onChange={(e) => { updateModelDraft("default_model", e.target.value); setWizardTestResult(null); }}
                        className="input w-full"
                        placeholder="选择或输入模型名称"
                        list="wizard-models-list"
                      />
                      <datalist id="wizard-models-list">
                        {providerModels.map((m) => (
                          <option key={m} value={m} />
                        ))}
                      </datalist>
                      {providerModels.length > 0 && (
                        <div className="mt-1.5 flex flex-wrap gap-1">
                          {providerModels.slice(0, 8).map((m) => (
                            <button
                              key={m}
                              type="button"
                              onClick={() => { updateModelDraft("default_model", m); setWizardTestResult(null); }}
                              className={`px-2 py-0.5 text-xs rounded transition-colors ${
                                modelDraft.default_model === m
                                  ? "bg-accent/30 text-accent"
                                  : "bg-surface-hover text-text-secondary hover:bg-surface-active"
                              }`}
                            >
                              {m}
                            </button>
                          ))}
                        </div>
                      )}
                      {providerModels.length === 0 && !fetchingModels && (
                        <p className="mt-1 text-xs text-text-tertiary">
                          未获取到模型列表，请手动输入模型名称（如 <code className="text-accent">gpt-4o</code>、<code className="text-accent">deepseek-chat</code> 等）
                        </p>
                      )}
                    </div>
                    {/* 内联连接测试结果 */}
                    {wizardTestResult && (
                      <div className={`flex items-start gap-2 p-2.5 rounded-lg text-xs ${
                        wizardTestResult.type === "success"
                          ? "bg-success/15 text-success border border-success/30"
                          : "bg-error/15 text-error border border-error/30"
                      }`}>
                        {wizardTestResult.type === "success"
                          ? <FiCheck className="w-3.5 h-3.5 flex-shrink-0 mt-0.5" />
                          : <FiAlertCircle className="w-3.5 h-3.5 flex-shrink-0 mt-0.5" />}
                        <span className="break-all">{wizardTestResult.message}</span>
                      </div>
                    )}
                    <button
                      type="button"
                      onClick={async () => {
                        setWizardTestResult(null);
                        // 直接调用 saveModelConfig：内部已先测试连接再保存，
                        // 无需在此重复调用 test_connection（避免双重网络请求与误导性成功消息）。
                        const success = await saveModelConfig();
                        if (!mountedRef.current) return;
                        setWizardTestResult(
                          success
                            ? { type: "success", message: "配置已保存，可关闭设置开始使用" }
                            : { type: "error", message: "保存失败，请查看上方提示信息" }
                        );
                      }}
                      disabled={testingConnection || !modelDraft.default_model.trim()}
                      className="w-full px-4 py-2 text-sm bg-success/20 text-success rounded-lg hover:bg-success/30 transition-colors flex items-center justify-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed"
                    >
                      {testingConnection ? <FiLoader className="w-4 h-4 animate-spin" /> : <FiCheck className="w-4 h-4" />}
                      {testingConnection ? "测试连接中..." : "测试连接并完成配置"}
                    </button>
                  </div>
                )}
              </div>
            )}

            {/* 全局 Agent 运行设置 */}
            <div className="pt-4 border-t border-border">
              <div className="text-sm font-medium text-text mb-3">Agent 运行设置</div>
              <SettingField
                label="上下文窗口"
                description="模型上下文窗口大小（token 数）"
              >
                <input
                  type="number"
                  value={modelDraft.context_window}
                  onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateModelDraft("context_window", n); }}
                  min={1024}
                  step={1024}
                  className="input w-full"
                />
              </SettingField>

              <SettingField
                label="推理超时"
                description="单次模型推理超时时间（秒），默认 120"
              >
                <input
                  type="number"
                  value={modelDraft.inference_timeout_secs}
                  onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateModelDraft("inference_timeout_secs", n); }}
                  min={10}
                  step={10}
                  className="input w-full"
                />
              </SettingField>

              <SettingField
                label="Agent 总超时"
                description="整个 Agent 运行（多轮推理+工具调用）的总超时时间（秒），默认 1800（30 分钟）"
              >
                <input
                  type="number"
                  value={modelDraft.agent_timeout_secs}
                  onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateModelDraft("agent_timeout_secs", n); }}
                  min={60}
                  step={60}
                  className="input w-full"
                />
              </SettingField>

              <SettingField
                label="压缩阈值"
                description="上下文压缩触发的 token 阈值"
              >
                <input
                  type="number"
                  value={modelDraft.compaction_threshold}
                  onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateModelDraft("compaction_threshold", n); }}
                  min={10000}
                  step={10000}
                  className="input w-full"
                />
              </SettingField>
              {/* 保存全局设置按钮 */}
              <div className="flex items-center gap-2 mt-3">
                <button
                  onClick={saveGlobalSettings}
                  disabled={!modelDirty}
                  className="px-3 py-1.5 text-xs bg-success/20 text-success rounded-lg hover:bg-success/30 transition-colors flex items-center gap-1.5 disabled:opacity-50 disabled:cursor-not-allowed"
                  title={modelDirty ? "保存全局设置" : "无未保存的更改"}
                >
                  <FiSave className="w-3 h-3" />
                  保存全局设置
                  {modelDirty && <span className="w-1.5 h-1.5 bg-yellow-400 rounded-full" />}
                </button>
              </div>
            </div>

            {/* AI 自动选择模型配置 */}
            <div className="pt-4 border-t border-border mt-4">
              <div className="text-sm font-medium text-text mb-2">AI 自动选择模型</div>
              <div className="text-xs text-text-secondary mb-3">
                当聊天框选择"让AI自行选择"时，按下面的顺序从上到下尝试模型：前一个不可用或请求失败时自动换下一个；全部不可用后使用兜底模型。拖动行可调整顺序。
              </div>

              {autoSelectModels.length === 0 ? (
                <p className="text-xs text-text-tertiary mb-2">
                  尚未添加模型，选择"让AI自行选择"时会回退到默认提供商的默认模型。
                </p>
              ) : (
                <div className="space-y-2">
                  {autoSelectModels.map((model, index) => (
                    <div
                      key={`auto-model-${index}`}
                      onDragOver={(e) => {
                        e.preventDefault();
                        if (draggingModelIndex !== -1 && dragOverModelIndex !== index) {
                          setDragOverModelIndex(index);
                        }
                      }}
                      onDragLeave={() =>
                        setDragOverModelIndex(prev => (prev === index ? -1 : prev))
                      }
                      onDrop={(e) => {
                        e.preventDefault();
                        if (draggingModelIndex !== -1) {
                          moveAutoSelectModel(draggingModelIndex, index);
                        }
                        setDraggingModelIndex(-1);
                        setDragOverModelIndex(-1);
                      }}
                      className={`flex items-center gap-1.5 rounded-lg border px-2 py-1.5 transition-colors ${
                        dragOverModelIndex === index && draggingModelIndex !== -1
                          ? "border-accent bg-accent/5"
                          : "border-border"
                      } ${draggingModelIndex === index ? "opacity-50" : ""}`}
                    >
                      <button
                        type="button"
                        draggable
                        onDragStart={(e) => {
                          setDraggingModelIndex(index);
                          e.dataTransfer.effectAllowed = "move";
                        }}
                        onDragEnd={() => {
                          setDraggingModelIndex(-1);
                          setDragOverModelIndex(-1);
                        }}
                        className="cursor-grab active:cursor-grabbing text-text-tertiary hover:text-text p-0.5"
                        title="拖动调整顺序"
                        aria-label="拖动调整顺序"
                      >
                        <FiMenu className="w-3.5 h-3.5" />
                      </button>
                      <span className="w-5 text-center text-xs text-text-tertiary">{index + 1}</span>
                      <select
                        value={model}
                        onChange={(e) => changeAutoSelectModel(index, e.target.value)}
                        className="input flex-1 min-w-0"
                      >
                        <option value="">选择模型…</option>
                        {model && !autoSelectOptionValues.has(model) && (
                          <option value={model}>{model}</option>
                        )}
                        {providerModelGroups.map((group) => (
                          <optgroup key={`${group.key}-${index}`} label={group.label}>
                            {group.models.map((m) => {
                              const value = `${group.provider}/${m}`;
                              // v1.0.536：分组标题已标明提供商，选项文本只显示裸模型名
                              //（value 保持 provider/model 口径，路由识别不受影响）
                              return (
                                <option key={`${group.key}:${value}`} value={value} title={value}>{m}</option>
                              );
                            })}
                          </optgroup>
                        ))}
                      </select>
                      <button
                        type="button"
                        onClick={() => moveAutoSelectModel(index, index - 1)}
                        disabled={index === 0}
                        className="p-1 text-text-tertiary hover:text-text disabled:opacity-30 disabled:cursor-not-allowed"
                        title="上移"
                        aria-label="上移"
                      >
                        <FiChevronUp className="w-3.5 h-3.5" />
                      </button>
                      <button
                        type="button"
                        onClick={() => moveAutoSelectModel(index, index + 1)}
                        disabled={index === autoSelectModels.length - 1}
                        className="p-1 text-text-tertiary hover:text-text disabled:opacity-30 disabled:cursor-not-allowed"
                        title="下移"
                        aria-label="下移"
                      >
                        <FiChevronDown className="w-3.5 h-3.5" />
                      </button>
                      <button
                        type="button"
                        onClick={() => removeAutoSelectModel(index)}
                        className="p-1 text-text-tertiary hover:text-error"
                        title="移除"
                        aria-label="移除"
                      >
                        <FiTrash2 className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  ))}
                </div>
              )}

              <button
                type="button"
                onClick={addAutoSelectModel}
                className="mt-2 text-xs text-accent hover:underline flex items-center gap-1"
              >
                <FiPlus className="w-3 h-3" />
                添加模型
              </button>

              <div className="mt-3">
                <SettingField
                  label="兜底模型"
                  description="以上模型都不可用时使用；未设置则回退到默认提供商的默认模型"
                >
                  <select
                    value={autoFallbackModel}
                    onChange={(e) => {
                      setAutoFallbackModel(e.target.value);
                      setAutoSelectDirty(true);
                    }}
                    className="input w-full"
                  >
                    <option value="">未设置（使用默认）</option>
                    {autoFallbackModel && !autoSelectOptionValues.has(autoFallbackModel) && (
                      <option value={autoFallbackModel}>{autoFallbackModel}</option>
                    )}
                    {providerModelGroups.map((group) => (
                      <optgroup key={`fallback-${group.key}`} label={group.label}>
                        {group.models.map((m) => {
                          const value = `${group.provider}/${m}`;
                          // v1.0.536：同链编辑器——选项文本只显示裸模型名，value 口径不变
                          return (
                            <option key={`fallback-${group.key}:${value}`} value={value} title={value}>{m}</option>
                          );
                        })}
                      </optgroup>
                    ))}
                  </select>
                </SettingField>
              </div>

              {providerModelGroups.length === 0 && (
                <p className="mt-2 text-xs text-text-tertiary">
                  暂无可用模型，请先在上方添加模型提供商
                </p>
              )}

              {/* 保存自动选择设置按钮（独立保存，无需测试连接） */}
              <div className="flex items-center gap-2 mt-3">
                <button
                  onClick={saveAutoSelectModels}
                  disabled={!autoSelectDirty}
                  className="px-3 py-1.5 text-xs bg-success/20 text-success rounded-lg hover:bg-success/30 transition-colors flex items-center gap-1.5 disabled:opacity-50 disabled:cursor-not-allowed"
                  title={autoSelectDirty ? "保存自动选择设置" : "无未保存的更改"}
                >
                  <FiSave className="w-3 h-3" />
                  保存自动选择设置
                  {autoSelectDirty && <span className="w-1.5 h-1.5 bg-yellow-400 rounded-full" />}
                </button>
              </div>
            </div>

            {/* API 密钥管理 */}
            <div className="pt-4 border-t border-border">
              <div className="flex items-center gap-2 mb-3">
                <FiKey className="w-4 h-4 text-text-secondary" />
                <h4 className="text-sm font-medium text-text">API 密钥管理</h4>
              </div>
              <p className="text-xs text-text-tertiary mb-3">
                管理各提供商的 API 密钥。密钥将安全存储在配置文件中，也可通过环境变量设置。
                每行编辑的是该提供商的第 1 把密钥；要给同一个提供商配多把（额度耗尽时自动轮换），
                请在上方提供商卡片的「编辑」里添加。
              </p>

              <div className="space-y-2">
                {Object.entries(config.api_keys || {}).map(([key, pool]) => (
                  <div key={key} className="flex items-center gap-2">
                    {/* 每行是一个提供商：编辑的是池里的第 1 把，后面的把原样保留
                        （增删整池在「编辑提供商」对话框里做） */}
                    <label
                      className="text-xs text-text-tertiary w-32 flex-shrink-0 truncate"
                      title={pool.length > 1 ? `${key}（共 ${pool.length} 把，顺序即优先级；在提供商编辑页管理整池）` : key}
                    >
                      {key}
                      {pool.length > 1 && (
                        <span className="ml-1 text-2xs text-accent">×{pool.length}</span>
                      )}
                    </label>
                    <div className="relative flex-1">
                      <input
                        type={showApiKey[key] ? "text" : "password"}
                        value={pool[0] ?? ''}
                        onChange={e => saveApiKey(key, e.target.value)}
                        className="input w-full pr-8"
                        placeholder={`输入 ${key} 密钥...`}
                      />
                      <button
                        type="button"
                        onClick={() => setShowApiKey(prev => ({ ...prev, [key]: !prev[key] }))}
                        className="absolute right-2 top-1/2 -translate-y-1/2 text-text-tertiary hover:text-text transition-colors"
                        title={showApiKey[key] ? "隐藏" : "显示"}
                      >
                        <FiEye className="w-3.5 h-3.5" />
                      </button>
                    </div>
                    <button
                      onClick={() => deleteApiKey(key)}
                      className="p-1 text-text-tertiary hover:text-error transition-colors"
                      title="删除"
                    >
                      <FiTrash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                ))}
              </div>

              {/* 添加新密钥 */}
              <div className="flex items-center gap-2 mt-3 pt-3 border-t border-border/50">
                <input
                  type="text"
                  value={newApiKeyName}
                  onChange={e => setNewApiKeyName(e.target.value)}
                  placeholder="提供商名称 (如 ecloud)"
                  className="input flex-1"
                  onKeyDown={e => {
                    if (e.key === 'Enter' && newApiKeyName.trim()) {
                      saveApiKey(newApiKeyName.trim(), '');
                      setNewApiKeyName('');
                    }
                  }}
                />
                <button
                  onClick={() => {
                    if (newApiKeyName.trim()) {
                      saveApiKey(newApiKeyName.trim(), '');
                      setNewApiKeyName('');
                    }
                  }}
                  className="px-2 py-1.5 text-xs bg-accent/20 text-accent rounded hover:bg-accent/30 transition-colors flex items-center gap-1"
                >
                  <FiPlus className="w-3 h-3" />
                  添加
                </button>
              </div>
            </div>
          </div>
        );

      case "agent":
        return (
          <div className="space-y-5">
            <SettingField
              label="计划模式"
              description="启用后，AI 会先制定计划再执行操作"
              saving={savingKey === "plan_mode"}
              saved={savedKey === "plan_mode"}
            >
              <ToggleSwitch
                checked={config.plan_mode ?? false}
                onChange={(v) => updateConfig("plan_mode", v)}
                label="计划模式"
              />
            </SettingField>

            <SettingField
              label="自动审批低风险"
              description="开启时低风险读写自动放行；关闭后文件写入等中等风险操作也会请求确认（全权模式除外）"
              saving={savingKey === "auto_approve_low_risk"}
              saved={savedKey === "auto_approve_low_risk"}
            >
              <ToggleSwitch
                checked={config.auto_approve_low_risk ?? true}
                onChange={(v) => updateConfig("auto_approve_low_risk", v)}
                label="自动审批低风险"
              />
            </SettingField>

            <SettingField
              label="最大迭代次数"
              description="AI 单次任务的最大迭代轮数"
              saving={savingKey === "max_iterations"}
              saved={savedKey === "max_iterations"}
            >
              <input
                type="number"
                value={config.max_iterations ?? 200}
                onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateConfig("max_iterations", n); }}
                min={1}
                step={1}
                className="input w-full"
              />
            </SettingField>

            <SettingField
              label="自动代码审查 (auto_review)"
              description="任务产生最终答复前自动触发 repo_map + review 子代理校验并回写小结（默认关闭，避免额外模型成本，需配置子智能体管理系统）"
              saving={savingKey === "auto_review"}
              saved={savedKey === "auto_review"}
            >
              <ToggleSwitch
                checked={config.auto_review ?? false}
                onChange={(v) => updateConfig("auto_review", v)}
                label="自动代码审查"
              />
            </SettingField>

            <SettingField
              label="流式响应空闲超时（秒）"
              description="两个流式事件之间的最大间隔时间（0=禁用），默认 60 秒"
              saving={savingKey === "stream_idle_timeout_secs"}
              saved={savedKey === "stream_idle_timeout_secs"}
            >
              <input
                type="number"
                value={config.stream_idle_timeout_secs ?? 60}
                onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateConfig("stream_idle_timeout_secs", n); }}
                min={0}
                step={1}
                className="input w-full"
              />
            </SettingField>

            <SettingField
              label="命令空闲超时（秒）"
              description="执行命令（打包/编译/装环境等）连续无任何输出的最大间隔，超过后自动转入后台并看护；有输出就一直等。默认 180，合法范围 60–900 秒"
              saving={savingKey === "command_idle_timeout_secs"}
              saved={savedKey === "command_idle_timeout_secs"}
            >
              <input
                type="number"
                value={config.command_idle_timeout_secs ?? 180}
                onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateConfig("command_idle_timeout_secs", n); }}
                min={60}
                max={900}
                step={1}
                className="input w-full"
              />
            </SettingField>

            <SettingField
              label="思考超时（秒）"
              description="模型连续仅输出思考/工具调用的最大时间（0=禁用），默认 180 秒"
              saving={savingKey === "thinking_only_timeout_secs"}
              saved={savedKey === "thinking_only_timeout_secs"}
            >
              <input
                type="number"
                value={config.thinking_only_timeout_secs ?? 180}
                onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateConfig("thinking_only_timeout_secs", n); }}
                min={0}
                step={1}
                className="input w-full"
              />
            </SettingField>

            <SettingField
              label="全程无有效产出超时（秒）"
              description="既无正文、也无有效工具产出（工具成功执行/后台任务推进）持续超过该时长，才判定模型卡死并切换模型（0=禁用）。长编译、打包等正常工具调用不会触发，默认 600 秒"
              saving={savingKey === "no_content_wall_clock_timeout_secs"}
              saved={savedKey === "no_content_wall_clock_timeout_secs"}
            >
              <input
                type="number"
                value={config.no_content_wall_clock_timeout_secs ?? 600}
                onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateConfig("no_content_wall_clock_timeout_secs", n); }}
                min={0}
                max={3600}
                step={1}
                className="input w-full"
              />
            </SettingField>

            <SettingField
              label="输出风格"
              description="AI 回复的输出风格"
              saving={savingKey === "output_style"}
              saved={savedKey === "output_style"}
            >
              <select
                value={outputStyleDropdown}
                onChange={(e) => {
                  const val = e.target.value;
                  setOutputStyleDropdown(val);
                  saveOutputStyle(val, customInstructionsText);
                }}
                className="input w-full"
              >
                {OUTPUT_STYLES.map((s) => (
                  <option key={s.value} value={s.value}>
                    {s.label}
                  </option>
                ))}
              </select>
            </SettingField>

            {outputStyleDropdown === "Custom" && (
              <SettingField
                label="自定义指令"
                description="用自然语言描述你期望的回复方式（风格 / 格式 / 语言 / 结构均可），按行书写、每行一条；留空等同于「默认」风格。保存后对当前会话的新回复生效"
                saving={savingKey === "custom_instructions"}
                saved={savedKey === "custom_instructions"}
              >
                <textarea
                  value={customInstructionsText}
                  onChange={(e) => {
                    setCustomInstructionsText(e.target.value);
                    if (customInstructionsTimerRef.current) {
                      clearTimeout(customInstructionsTimerRef.current);
                    }
                    customInstructionsTimerRef.current = setTimeout(() => {
                      saveOutputStyle("Custom", e.target.value);
                    }, 500);
                  }}
                  placeholder={"用自然语言描述你希望 AI 怎么回复，每行一条。例如：\n\n回答保持简洁，先给结论再给要点，每条不超过两行\n代码块必须标注语言；操作步骤用有序列表\n默认使用中文，语气专业直接，不要客套话\n修改代码后附一句话说明改动原因\n\n可自由组合、增删；写清楚「要什么」即可，无需固定模板。留空则等同默认风格。"}
                  rows={6}
                  className="input w-full resize-y"
                />
              </SettingField>
            )}

            <SettingField
              label="努力级别"
              description="AI 执行任务时的努力程度"
              saving={savingKey === "agent_effort_level"}
              saved={savedKey === "agent_effort_level"}
            >
              <select
                value={config.agent_effort_level ?? "normal"}
                onChange={(e) => updateConfig("agent_effort_level", e.target.value)}
                className="input w-full"
              >
                {EFFORT_LEVELS.map((l) => (
                  <option key={l.value} value={l.value}>
                    {l.label}
                  </option>
                ))}
              </select>
            </SettingField>

            <SettingField
              label={t("settings.agent.auto_lint")}
              description={t("settings.agent.auto_lint_desc")}
              saving={savingKey === "auto_lint_after_edit"}
              saved={savedKey === "auto_lint_after_edit"}
            >
              <ToggleSwitch
                checked={config.auto_lint_after_edit ?? false}
                onChange={(v) => updateConfig("auto_lint_after_edit", v)}
                label={t("settings.agent.auto_lint")}
              />
            </SettingField>

            <SettingField
              label={t("settings.agent.auto_test")}
              description={t("settings.agent.auto_test_desc")}
              saving={savingKey === "auto_test_after_edit"}
              saved={savedKey === "auto_test_after_edit"}
            >
              <ToggleSwitch
                checked={config.auto_test_after_edit ?? false}
                onChange={(v) => updateConfig("auto_test_after_edit", v)}
                label={t("settings.agent.auto_test")}
              />
            </SettingField>

            <SettingField
              label={t("settings.agent.auto_commit")}
              description={t("settings.agent.auto_commit_desc")}
              saving={savingKey === "auto_commit_after_task"}
              saved={savedKey === "auto_commit_after_task"}
            >
              <ToggleSwitch
                checked={config.auto_commit_after_task ?? false}
                onChange={(v) => updateConfig("auto_commit_after_task", v)}
                label={t("settings.agent.auto_commit")}
              />
            </SettingField>

            <SettingField
              label={t("settings.agent.auto_fix")}
              description={t("settings.agent.auto_fix_desc")}
              saving={savingKey === "auto_fix_after_edit"}
              saved={savedKey === "auto_fix_after_edit"}
            >
              <ToggleSwitch
                checked={config.auto_fix_after_edit ?? false}
                onChange={(v) => updateConfig("auto_fix_after_edit", v)}
                label={t("settings.agent.auto_fix")}
              />
            </SettingField>

            <SettingField
              label="信任工具"
              description="自动信任的工具列表（逗号分隔，如 read_file,write_file,list_directory）"
              saving={savingKey === "trusted_tools"}
              saved={savedKey === "trusted_tools"}
            >
              <input
                type="text"
                value={(config.trusted_tools ?? []).join(", ")}
                onChange={(e) => saveTrustedTools(e.target.value)}
                placeholder="read_file, write_file, list_directory"
                className="input w-full"
              />
            </SettingField>
          </div>
        );

      case "security":
        return (
          <div className="space-y-5">
            {/* 权限模式选择器 */}
            <SettingField
              label="权限模式"
              description="控制 Agent 工具调用的审批严格程度"
              saving={savingKey === "permission_mode"}
              saved={savedKey === "permission_mode"}
            >
              <div className="space-y-2">
                {[
                  {
                    value: "strict",
                    label: "严格",
                    desc: "所有工具调用均需用户确认审批",
                  },
                  {
                    value: "recommended",
                    label: "推荐",
                    desc: "基本工具（低/中风险）自动允许，敏感操作（高风险及以上）需确认",
                  },
                  {
                    value: "relaxed",
                    label: "宽松",
                    desc: "仅危险操作（Dangerous 级别）需确认，其余自动允许",
                  },
                  {
                    value: "full",
                    label: "全权",
                    desc: "所有工具自动允许，无需审批",
                  },
                ].map((mode) => (
                  <label
                    key={mode.value}
                    className={`flex items-start gap-2 p-2.5 rounded-lg border cursor-pointer transition-colors ${
                      (config.permission_mode ?? "recommended") === mode.value
                        ? "border-accent bg-accent/10"
                        : "border-border hover:bg-surface-hover"
                    }`}
                  >
                    <input
                      type="radio"
                      name="permission_mode"
                      value={mode.value}
                      checked={(config.permission_mode ?? "recommended") === mode.value}
                      onChange={(e) => {
                        const mode = e.target.value;
                        // 权限模式只同步 auto_approve_low_risk（Agent 审批用）
                        // strict_mode 是沙箱严格模式（Linux bwrap 不可用时拒绝执行），独立于权限模式
                        if (mode === "strict") {
                          updateConfig("auto_approve_low_risk", false);
                        } else {
                          updateConfig("auto_approve_low_risk", true);
                        }
                        // 根据权限模式自动设置所有工具的权限策略
                        const newPermissions: Record<string, string> = {};
                        for (const tool of availableTools) {
                          const risk = tool.risk_level?.toLowerCase() ?? "low";
                          switch (mode) {
                            case "full":
                              // 全权：所有工具自动允许
                              newPermissions[tool.name] = "auto";
                              break;
                            case "strict":
                              // 严格：所有工具需要确认
                              newPermissions[tool.name] = "confirm";
                              break;
                            case "recommended":
                              // 推荐：基本工具自动允许，敏感工具（High/Dangerous）需要确认
                              newPermissions[tool.name] =
                                risk === "high" || risk === "dangerous" ? "confirm" : "auto";
                              break;
                            case "relaxed":
                              // 宽松：仅危险操作（Dangerous）需要确认，其余自动允许
                              newPermissions[tool.name] =
                                risk === "dangerous" ? "confirm" : "auto";
                              break;
                            default:
                              newPermissions[tool.name] = "confirm";
                          }
                        }
                        updateConfig("tool_permissions", newPermissions);
                        updateConfig("permission_mode", mode);
                      }}
                      className="mt-0.5"
                    />
                    <div className="flex-1">
                      <div className="text-sm font-medium">{mode.label}</div>
                      <div className="text-xs text-text-secondary mt-0.5">{mode.desc}</div>
                    </div>
                  </label>
                ))}
              </div>
            </SettingField>

            <SettingField
              label="网络访问"
              description="允许沙箱环境访问网络"
              saving={savingKey === "network_enabled"}
              saved={savedKey === "network_enabled"}
            >
              <ToggleSwitch
                checked={config.network_enabled ?? true}
                onChange={(v) => updateConfig("network_enabled", v)}
                label="网络访问"
              />
            </SettingField>

            <SettingField
              label="沙箱严格模式"
              description="Linux 下沙箱不可用时拒绝执行（独立于权限模式）"
              saving={savingKey === "strict_mode"}
              saved={savedKey === "strict_mode"}
            >
              <ToggleSwitch
                checked={config.strict_mode ?? false}
                onChange={(v) => updateConfig("strict_mode", v)}
                label="沙箱严格模式"
              />
            </SettingField>

            {/* 工具权限策略 */}
            <div className="space-y-2">
              <h4 className="text-sm font-medium text-text-secondary">工具权限策略</h4>
              {toolsLoading && (
                <div className="flex items-center gap-2 text-text-tertiary py-2">
                  <FiLoader className="w-4 h-4 animate-spin" />
                  <span className="text-xs">加载工具列表...</span>
                </div>
              )}
              {!toolsLoading && availableTools.length === 0 && (
                <div className="text-xs text-text-tertiary py-1">暂无可用工具</div>
              )}
              {!toolsLoading && availableTools.map(tool => (
                <div key={tool.name} className="flex items-center justify-between py-1">
                  <div>
                    <div className="text-sm text-text">{tool.name}</div>
                    <div className="text-xs text-text-tertiary">{tool.description}</div>
                  </div>
                  <select
                    value={config.tool_permissions?.[tool.name] || 'confirm'}
                    onChange={e => {
                      const newPermissions = { ...(config.tool_permissions || {}), [tool.name]: e.target.value };
                      updateConfig('tool_permissions', newPermissions);
                    }}
                    className="bg-surface-secondary border border-border rounded px-2 py-1 text-sm text-text focus:border-accent outline-none"
                  >
                    <option value="auto">自动允许</option>
                    <option value="confirm">需要确认</option>
                    <option value="deny">禁止</option>
                  </select>
                </div>
              ))}
            </div>

            {/* 命令白名单 */}
            <div className="space-y-2">
              <h4 className="text-sm font-medium text-text-secondary">命令白名单</h4>
              <textarea
                value={(config.allowed_commands || []).join('\n')}
                onChange={e => {
                  const commands = e.target.value.split('\n').map(s => s.trim()).filter(Boolean);
                  updateConfig('allowed_commands', commands);
                }}
                className="w-full h-24 bg-surface-secondary border border-border rounded px-2 py-1 text-sm text-text focus:border-accent outline-none"
                placeholder={`每行一个命令，支持 * 通配符\n例如：cargo*\n      git`}
              />
            </div>

            {/* 已信任命令列表（审批时选择"始终允许"产生的持久化规则，跨项目） */}
            <div className="space-y-2">
              <h4 className="text-sm font-medium text-text-secondary">
                已信任命令列表
              </h4>
              <p className="text-xs text-text-tertiary">
                你在命令审批中点击"始终允许"后，命令会自动加入此列表并持久生效（跨项目）。如需撤销信任，可在此移除。
              </p>
              {approvalRulesLoading && (
                <div className="flex items-center gap-2 text-text-tertiary py-2">
                  <FiLoader className="w-4 h-4 animate-spin" />
                  <span className="text-xs">加载已信任命令...</span>
                </div>
              )}
              {!approvalRulesLoading && approvalRules.length === 0 && (
                <div className="text-xs text-text-tertiary py-1">
                  暂无已信任命令。收到命令审批请求时点击"始终允许"即可添加。
                </div>
              )}
              {!approvalRulesLoading &&
                approvalRules.map((rule) => (
                  <div
                    key={`${rule.pattern}|${rule.operation}`}
                    className="flex items-center justify-between py-1"
                  >
                    <div className="flex-1 min-w-0 mr-2">
                      <div className="text-sm text-text truncate font-mono">
                        {rule.pattern}
                      </div>
                      <div className="text-xs text-text-tertiary">
                        操作: {rule.operation}
                        {rule.project_path ? ` · ${rule.project_path}` : ""}
                      </div>
                    </div>
                    <button
                      onClick={() => removeApprovalRule(rule.pattern)}
                      className="text-text-tertiary hover:text-danger text-xs shrink-0"
                      title="移除信任"
                    >
                      移除
                    </button>
                  </div>
                ))}
            </div>
          </div>
        );

      case "tools":
        return <ToolBrowserTab />;

      case "server":
        return (
          <div className="space-y-5">
            <div className="rounded border border-warning/40 bg-warning/10 px-3 py-2 text-xs text-text-secondary leading-relaxed">
              此地址/端口仅对独立的 <code className="px-1 py-0.5 rounded bg-border/30">sinocode-server</code> 进程生效，
              GUI 桌面应用本身不内置也不启动 HTTP 服务。修改后需自行运行
              <code className="px-1 py-0.5 rounded bg-border/30 mx-1">sinocode-server</code>
              并重启该进程，配置不会影响当前 GUI 窗口。
            </div>
            <SettingField
              label="监听地址"
              description="服务器监听的地址"
              saving={savingKey === "server_host"}
              saved={savedKey === "server_host"}
            >
              <input
                type="text"
                value={config.server_host ?? "127.0.0.1"}
                onChange={(e) => updateConfig("server_host", e.target.value)}
                placeholder="127.0.0.1"
                className="input w-full"
              />
            </SettingField>

            <SettingField
              label="监听端口"
              description="服务器监听的端口号"
              saving={savingKey === "server_port"}
              saved={savedKey === "server_port"}
            >
              <input
                type="number"
                value={config.server_port ?? 9876}
                onChange={(e) => { const n = Number(e.target.value); if (!isNaN(n)) updateConfig("server_port", n); }}
                min={1}
                max={65535}
                step={1}
                className="input w-full"
              />
            </SettingField>
          </div>
        );

      case "shortcuts":
        return (
          <div className="space-y-5">
            {/* 发送消息快捷键 */}
            <SettingField
              label="发送消息快捷键"
              description="聊天输入框中按下该组合键发送消息；「Enter 发送」模式下 Enter 发送、Shift+Enter 换行，「Ctrl+Enter 发送」模式下 Ctrl+Enter（Mac 为 Cmd+Enter）发送、Enter 换行"
              saving={savingKey === "send_enter_mode"}
              saved={savedKey === "send_enter_mode"}
            >
              <select
                value={config.send_enter_mode ?? "enter"}
                onChange={(e) => updateConfig("send_enter_mode", e.target.value)}
                className="input w-full"
              >
                <option value="enter">Enter 发送（Shift+Enter 换行）</option>
                <option value="ctrl_enter">Ctrl+Enter 发送（Enter 换行）</option>
              </select>
            </SettingField>

            {/* 全局快捷键 */}
            <SettingField
              label="全局快捷键"
              description="点击右侧组合键可录制新绑定；点击 ✕ 删除绑定恢复默认；「恢复默认」清空全部自定义。修改即时生效"
            >
              <HotkeysPanel
                initialBindings={config.gui_hotkeys}
                onPersist={(bindings: HotkeyBindings) => updateConfig("gui_hotkeys", bindings)}
              />
            </SettingField>
          </div>
        );

      case "appearance":
        return (
          <div className="space-y-5">
            <SettingField
              label={t("settings.appearance.theme")}
              description={t("settings.appearance.theme_desc")}
              saving={savingKey === "theme"}
              saved={savedKey === "theme"}
            >
              <select
                value={config.theme ?? "dark"}
                onChange={(e) => {
                  const themeValue = e.target.value;
                  applyTheme(themeValue as "dark" | "light" | "high-contrast");
                  updateConfig("theme", themeValue);
                }}
                className="input w-full"
              >
                {THEMES.map((th) => (
                  <option key={th.value} value={th.value}>
                    {th.value === "dark"
                      ? t("theme.dark")
                      : th.value === "light"
                      ? t("theme.light")
                      : t("theme.high_contrast")}
                  </option>
                ))}
              </select>
            </SettingField>

            <SettingField
              label={t("settings.appearance.accent")}
              description={t("settings.appearance.accent_desc")}
              saving={savingKey === "accent_color"}
              saved={savedKey === "accent_color"}
            >
              <div className="flex items-center gap-2">
                <input
                  type="color"
                  aria-label={t("settings.appearance.accent")}
                  value={normalizeAccent(config.accent_color) || DEFAULT_ACCENT}
                  onChange={(e) => {
                    const color = normalizeAccent(e.target.value);
                    applyAccentColor(color);
                    updateConfig("accent_color", color);
                  }}
                  className="h-9 w-12 cursor-pointer rounded border border-border bg-transparent p-0.5"
                />
                <code className="flex-1 rounded border border-border bg-surface-active px-3 py-1.5 text-sm text-text">
                  {normalizeAccent(config.accent_color) || DEFAULT_ACCENT}
                </code>
                <button
                  type="button"
                  className="px-3 py-1.5 text-xs rounded border border-border text-text-secondary hover:text-text hover:bg-surface-hover transition-colors"
                  onClick={() => {
                    applyAccentColor("");
                    updateConfig("accent_color", "");
                  }}
                >
                  {t("settings.appearance.accent_reset")}
                </button>
              </div>
            </SettingField>

            <SettingField
              label={t("settings.appearance.language")}
              description={t("settings.appearance.language_desc")}
              saving={savingKey === "language"}
              saved={savedKey === "language"}
            >
              <select
                value={language}
                onChange={(e) => setLanguage(e.target.value as Language)}
                className="input w-full"
              >
                {LANGUAGES.map((l) => (
                  <option key={l.value} value={l.value}>
                    {l.value === "zh-CN" ? t("language.zh-CN") : t("language.en")}
                  </option>
                ))}
              </select>
            </SettingField>

            <SettingField
              label={t("settings.appearance.reasoning_preview_len")}
              description={t("settings.appearance.reasoning_preview_len_desc")}
              saving={savingKey === "reasoning_preview_len"}
              saved={savedKey === "reasoning_preview_len"}
            >
              <div className="flex items-center gap-2">
                <input
                  type="range"
                  min={0}
                  max={1000}
                  step={10}
                  value={config.reasoning_preview_len ?? 150}
                  onChange={(e) => {
                    const val = Number(e.target.value);
                    // R-v1.0.384：传数字而非 String(val)——updateConfig 会自行
                    // JSON.stringify 序列化到后端，传字符串会让本地 config 状态
                    // 中该字段变成 string（与 AppConfig 类型及其他数字项不一致）。
                    updateConfig("reasoning_preview_len", val);
                  }}
                  className="flex-1 h-2 bg-surface-active rounded-lg appearance-none cursor-pointer accent-accent"
                />
                <span className="text-sm text-text-secondary w-16 text-right">
                  {config.reasoning_preview_len ?? 150}
                </span>
              </div>
              <div className="flex justify-between text-xs text-text-tertiary mt-1">
                <span>{t("settings.appearance.reasoning_preview_len_zero")}</span>
                <span>1000</span>
              </div>
            </SettingField>

            <SettingField
              label={t("settings.appearance.collapse_completed_process")}
              description={t("settings.appearance.collapse_completed_process_desc")}
              saving={savingKey === "collapse_completed_process"}
              saved={savedKey === "collapse_completed_process"}
            >
              <ToggleSwitch
                checked={config.collapse_completed_process ?? false}
                onChange={(v) => updateConfig("collapse_completed_process", v)}
                label={t("settings.appearance.collapse_completed_process")}
              />
            </SettingField>

            <SettingField
              label="保存时自动格式化"
              description="Ctrl+S 保存文件时自动运行对应 formatter（rustfmt/prettier/black/gofmt）"
            >
              <ToggleSwitch
                checked={autoFormat}
                onChange={(v) => {
                  setAutoFormat(v);
                  try { localStorage.setItem("sinocode:autoFormat", String(v)); } catch { /* ignore */ }
                }}
                label="保存时自动格式化"
              />
            </SettingField>
          </div>
        );

      case "mcp":
        return (
          <div className="space-y-5">
            <div className="flex items-center justify-between">
              <div>
                <h4 className="text-sm font-medium text-text">MCP 服务器</h4>
                <p className="text-xs text-text-tertiary mt-1">
                  管理已配置的 MCP (Model Context Protocol) 服务器
                </p>
              </div>
              <button
                onClick={reloadMcpServers}
                className="flex items-center gap-1 px-2 py-1.5 text-xs bg-surface-active text-text-secondary rounded hover:bg-surface-hover transition-colors"
                title="重新加载"
              >
                <FiRefreshCw className="w-3 h-3" />
                重新加载
              </button>
            </div>

            {/* 已配置的服务器列表 */}
            {mcpLoading && (
              <div className="flex items-center justify-center py-8 text-text-tertiary">
                <FiLoader className="w-5 h-5 animate-spin mr-2" />
                <span className="text-sm">加载中...</span>
              </div>
            )}

            {!mcpLoading && mcpServers.length === 0 && (
              <div className="text-center py-8 text-text-tertiary">
                <FiServer className="w-8 h-8 mx-auto mb-2" />
                <p className="text-sm">暂无 MCP 服务器</p>
                <p className="text-xs mt-1">在下方添加 MCP 服务器以扩展工具能力</p>
              </div>
            )}

            {!mcpLoading && mcpServers.length > 0 && (
              <div className="space-y-2">
                {mcpServers.map((server) => (
                  <div
                    key={server.name}
                    className="flex items-center gap-3 p-3 rounded border border-border bg-surface-secondary"
                  >
                    {/* 状态指示器 */}
                    <div className="flex-shrink-0" title={
                      server.status === "online"
                        ? (server.onDemand ? "按需·运行中（空闲后自动停用）" : "在线")
                        : server.status === "offline"
                        ? (server.onDemand && server.autoConnect ? "按需·空闲：模型调用工具时冷启动" : "离线")
                        : "未知"
                    }>
                      <FiCircle
                        className={`w-3 h-3 ${
                          server.status === "online"
                            ? "text-success fill-success"
                            : server.status === "offline"
                            ? (server.onDemand && server.autoConnect ? "text-accent" : "text-text-tertiary")
                            : "text-warning"
                        }`}
                      />
                    </div>

                    {/* 服务器信息 */}
                    <div className="flex-1 min-w-0">
                      <div className="flex items-center gap-2">
                        <span className="text-sm text-text font-medium truncate">
                          {server.name}
                        </span>
                        {server.onDemand && server.autoConnect && server.status === "online" && (
                          <span
                            className="text-xs px-1.5 py-0.5 rounded bg-success/20 text-success font-medium"
                            title="按需模式：本次工具调用冷启动，空闲 5 分钟后自动停用"
                          >
                            按需·运行中
                          </span>
                        )}
                        {server.onDemand && server.autoConnect && server.status !== "online" && (
                          <span
                            className="text-xs px-1.5 py-0.5 rounded bg-accent/15 text-accent font-medium"
                            title="按需模式：启动不拉起进程，模型首次调用其工具时冷启动，空闲 5 分钟自动停用"
                          >
                            按需·空闲
                          </span>
                        )}
                        {server.persisted && !server.autoConnect && (
                          <span
                            className="text-xs px-1.5 py-0.5 rounded bg-surface-active text-text-tertiary font-medium"
                            title="不进入模型工具清单；重新启用后按需冷启动"
                          >
                            已停用
                          </span>
                        )}
                        <span className="text-xs text-text-tertiary">
                          {server.command}
                        </span>
                      </div>
                      {server.args.length > 0 && (
                        <div className="text-xs text-text-tertiary mt-0.5 font-mono truncate">
                          {server.args.join(" ")}
                        </div>
                      )}
                      {/* 显示已配置的环境变量 */}
                      {mcpConfigs[server.name] && Object.keys(mcpConfigs[server.name]).length > 0 && (
                        <div className="flex items-center gap-1.5 mt-1">
                          <span className="text-xs px-1.5 py-0.5 rounded bg-success/20 text-success font-medium">已配置</span>
                          {Object.keys(mcpConfigs[server.name]).map(key => (
                            <span key={key} className="text-xs text-text-tertiary font-mono">{key}=****</span>
                          ))}
                        </div>
                      )}
                    </div>

                    {/* 启用/停用开关（仅持久化的外部 MCP 服务器） */}
                    {server.persisted && (
                      <button
                        onClick={() => toggleMcpServer(server.name, !server.autoConnect)}
                        disabled={mcpToggling === server.name}
                        className={`px-2 py-1 text-xs rounded flex-shrink-0 transition-colors disabled:opacity-50 ${
                          server.autoConnect
                            ? "bg-surface-active text-text-secondary hover:bg-surface-hover"
                            : "bg-accent/15 text-accent hover:bg-accent/25"
                        }`}
                        title={
                          server.autoConnect
                            ? "停用：工具不再进入模型清单（配置保留，可随时重新启用）"
                            : "启用：验证连接并预热工具缓存，之后按需冷启动、空闲自动停用"
                        }
                      >
                        {mcpToggling === server.name
                          ? "处理中…"
                          : server.autoConnect
                          ? "停用"
                          : "启用"}
                      </button>
                    )}

                    {/* 删除按钮 */}
                    <button
                      onClick={() => deleteMcpServer(server.name)}
                      className="p-1.5 text-text-tertiary hover:text-error transition-colors flex-shrink-0"
                      title="删除服务器（同时删除配置）"
                    >
                      <FiTrash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                ))}
              </div>
            )}

            {/* 内置 MCP 服务器 */}
            {!mcpLoading && builtinMcpServers.length > 0 && (
              <div className="mt-6">
                <h4 className="text-sm font-medium text-text mb-2 flex items-center gap-2">
                  <FiStar className="w-3.5 h-3.5 text-accent" />
                  内置 MCP 服务器
                  <span className="text-xs text-text-tertiary font-normal">（原生实现，无需配置，始终可用）</span>
                </h4>
                <div className="space-y-2">
                  {builtinMcpServers.map((server) => (
                    <div
                      key={server.name}
                      className="flex items-center gap-3 p-3 rounded border border-accent/30 bg-accent/5"
                    >
                      {/* 状态指示器 */}
                      <div className="flex-shrink-0" title="在线">
                        <FiCircle className="w-3 h-3 text-success fill-success" />
                      </div>

                      {/* 服务器信息 */}
                      <div className="flex-1 min-w-0">
                        <div className="flex items-center gap-2">
                          <span className="text-sm text-text font-medium truncate">
                            {server.name.replace("builtin_", "")}
                          </span>
                          <span className="text-xs px-1.5 py-0.5 rounded bg-accent/20 text-accent font-medium">
                            内置
                          </span>
                          <span className="text-xs text-text-tertiary">
                            {server.toolCount} 个工具
                          </span>
                        </div>
                        <div className="text-xs text-text-tertiary mt-0.5">
                          {server.name === "builtin_memory" && "跨会话持久化记忆系统，支持存取键值知识"}
                          {server.name === "builtin_github" && "GitHub API 集成，可浏览仓库、Issue、PR 和搜索代码"}
                          {server.name === "builtin_sqlite" && "SQLite 数据库查询与 Schema 检查，支持只读查询"}
                        </div>
                        {server.name === "builtin_github" && (
                          <div className="mt-0.5 text-xs text-warning flex items-center gap-1">
                            <span>⚠ 需配置</span>
                            <code className="text-text-secondary">GITHUB_TOKEN</code>
                            <span>环境变量（见项目根目录</span>
                            <code className="text-text-secondary">.env.example</code>
                            <span>），否则有速率限制</span>
                          </div>
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* 添加新服务器 */}
            <div className="pt-4 border-t border-border">
              <h4 className="text-sm font-medium text-text mb-3">添加 MCP 服务器</h4>
              <div className="space-y-2">
                <div className="flex items-center gap-2">
                  <label className="text-xs text-text-tertiary w-16 flex-shrink-0">名称</label>
                  <input
                    type="text"
                    value={newMcpName}
                    onChange={e => setNewMcpName(e.target.value)}
                    placeholder="server-name"
                    className="input flex-1"
                  />
                </div>
                <div className="flex items-center gap-2">
                  <label className="text-xs text-text-tertiary w-16 flex-shrink-0">命令</label>
                  <input
                    type="text"
                    value={newMcpCommand}
                    onChange={e => setNewMcpCommand(e.target.value)}
                    placeholder="npx / uvx / node"
                    className="input flex-1"
                  />
                </div>
                <div className="flex items-center gap-2">
                  <label className="text-xs text-text-tertiary w-16 flex-shrink-0">参数</label>
                  <input
                    type="text"
                    value={newMcpArgs}
                    onChange={e => setNewMcpArgs(e.target.value)}
                    placeholder="-y @modelcontextprotocol/server-filesystem"
                    className="input flex-1"
                  />
                </div>
                <div className="flex items-center gap-2">
                  <label className="text-xs text-text-tertiary w-16 flex-shrink-0">API Key</label>
                  <input
                    type="text"
                    value={newMcpEnvKey}
                    onChange={e => setNewMcpEnvKey(e.target.value)}
                    placeholder="TAVILY_API_KEY"
                    className="input flex-1"
                  />
                  <input
                    type="password"
                    value={newMcpEnvValue}
                    onChange={e => setNewMcpEnvValue(e.target.value)}
                    placeholder="tvly-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
                    className="input flex-1"
                  />
                </div>
                <div className="flex justify-end">
                  <button
                    onClick={addMcpServer}
                    disabled={!newMcpName.trim() || !newMcpCommand.trim()}
                    className="px-3 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent-hover transition-colors disabled:opacity-50 disabled:cursor-not-allowed flex items-center gap-1"
                  >
                    <FiPlus className="w-3 h-3" />
                    添加服务器
                  </button>
                </div>
              </div>

              {/* 添加提示 */}
              <div className="mt-3 p-3 rounded bg-surface-active/50 border border-border text-xs text-text-tertiary space-y-1.5">
                <div className="flex items-center gap-1 text-text-secondary font-medium">
                  <FiAlertCircle className="w-3 h-3" />
                  <span>添加说明</span>
                </div>
                <p>常见 MCP 服务器安装示例：</p>
                <div className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1">
                  <span className="text-accent">Playwright</span>
                  <span>命令: <code className="text-text-secondary">npx</code> 参数: <code className="text-text-secondary">-y @playwright/mcp</code>（浏览器自动化，首次启动会下载浏览器内核）
                    <button
                      type="button"
                      onClick={() => fillRecommendedMcp("playwright")}
                      className="ml-2 px-2 py-0.5 text-2xs bg-accent/15 text-accent border border-accent/30 rounded hover:bg-accent/25 transition-colors"
                    >
                      一键填充
                    </button>
                  </span>
                  <span className="text-accent">Docker</span>
                  <span>命令: <code className="text-text-secondary">npx</code> 参数: <code className="text-text-secondary">-y mcp-server-docker</code>（社区第三方实现，需安装并启动 Docker Desktop）
                    <button
                      type="button"
                      onClick={() => fillRecommendedMcp("docker")}
                      className="ml-2 px-2 py-0.5 text-2xs bg-accent/15 text-accent border border-accent/30 rounded hover:bg-accent/25 transition-colors"
                    >
                      一键填充
                    </button>
                  </span>
                  <span className="text-accent">Fetch</span>
                  <span>命令: <code className="text-text-secondary">uvx</code> 参数: <code className="text-text-secondary">mcp-server-fetch</code>（官方 Python 包；需先装 uv：终端执行 <code className="text-text-secondary">pip install uv</code>，装完重启 SinoCode）
                    <button
                      type="button"
                      onClick={() => fillRecommendedMcp("fetch")}
                      className="ml-2 px-2 py-0.5 text-2xs bg-accent/15 text-accent border border-accent/30 rounded hover:bg-accent/25 transition-colors"
                    >
                      一键填充
                    </button>
                  </span>
                  <span className="text-accent">Tavily Search</span>
                  <span>命令: <code className="text-text-secondary">npx</code> 参数: <code className="text-text-secondary">-y tavily-mcp</code>（注意官方包名是 <code className="text-text-secondary">tavily-mcp</code>，没有 @tavily/ 前缀；API Key 填在下方"API Key"字段，自动内置国内镜像 <code className="text-text-secondary">api.tavily.cn</code>，国内可直接使用）
                    <button
                      type="button"
                      onClick={() => fillRecommendedMcp("tavily")}
                      className="ml-2 px-2 py-0.5 text-2xs bg-accent/15 text-accent border border-accent/30 rounded hover:bg-accent/25 transition-colors"
                    >
                      一键填充
                    </button>
                  </span>
                  <span className="text-accent">npm 搜索</span>
                  <span>命令: <code className="text-text-secondary">npx</code> 参数: <code className="text-text-secondary">-y mcp-server-npms</code>（无需 API Key）
                    <button
                      type="button"
                      onClick={() => fillRecommendedMcp("npms")}
                      className="ml-2 px-2 py-0.5 text-2xs bg-accent/15 text-accent border border-accent/30 rounded hover:bg-accent/25 transition-colors"
                    >
                      一键填充
                    </button>
                  </span>
                </div>
                <div className="pt-1 border-t border-border/50">
                  <p className="font-medium text-text-secondary">⚠ 如果添加失败：</p>
                  <ol className="list-decimal list-inside mt-1 space-y-0.5">
                    <li>失败提示现在会附带子进程退出码与 stderr 尾部，先按其中"排查建议"处理</li>
                    <li>超时报"包名/404"：核对参数里的包名是否与官方一致（如 Tavily 是 <code className="text-text-secondary">tavily-mcp</code>）</li>
                    <li>首次通过 npx/uvx 拉取服务器可能要几十秒，网络较慢时可重试一次</li>
                    <li>确认已安装对应运行时：npm 类需 Node.js（<code className="text-text-secondary">where npx</code>），Python 类需 uv（<code className="text-text-secondary">pip install uv</code>）</li>
                    <li>如果报 "program not found"，在终端执行 <code className="text-text-secondary">where npx</code> 确认命令所在路径，填入"命令"字段</li>
                    <li>如果报 "不是有效的 Win32 应用程序"，在"命令"字段填入 <code className="text-text-secondary">cmd.exe</code>，参数开头加 <code className="text-text-secondary">/c</code> 和原命令路径（如 <code className="text-text-secondary">/c C:\Users\用户名\AppData\Roaming\npm\npx.cmd</code>）</li>
                    <li>安装运行时或修改 PATH 后，需重启 SinoCode 才能生效</li>
                  </ol>
                </div>
              </div>
            </div>
          </div>
        );

      case "plugins":
        return <PluginSettingsSection />;

      case "hooks":
        return (
          <div className="space-y-5">
            <SettingField
              label="Hooks 管理"
              description={
                <div className="space-y-1.5">
                  <p>
                    Hooks 允许你在 Agent 生命周期的特定事件触发时执行自定义逻辑。每次事件触发后，Hook 命令会通过 <code className="px-1 py-0.5 bg-surface-active rounded text-2xs font-mono">stdin</code> 接收包含上下文信息的 JSON，执行结果通过 <code className="px-1 py-0.5 bg-surface-active rounded text-2xs font-mono">stdout</code> 返回。
                  </p>
                  <p>
                    <strong>三种 Hook 类型：</strong>
                  </p>
                  <ul className="list-disc list-inside space-y-0.5 pl-1 text-xs">
                    <li><strong className="text-accent">command</strong> — 执行外部 shell 命令，适合日志记录、外部通知、API 调用等场景</li>
                    <li><strong className="text-accent">prompt</strong> — 注入额外的系统提示词，适合修改 Agent 行为、添加约束等场景</li>
                    <li><strong className="text-accent">agent</strong> — 启动子智能体处理，适合复杂自动化任务</li>
                  </ul>
                  <p>
                    <strong>可用事件：</strong>PreToolUse（工具调用前）、PostToolUse（工具调用后）、UserPromptSubmit（用户提交）、SessionStart/Stop（会话启停/切换）、Stop（本轮响应结束）、SubagentStart/Stop（子智能体启停）、TaskCompleted（任务完成）、PreCompact（压缩前）、PostRewind（回滚后）、Notification（等待审批等通知）
                  </p>
                  <p className="text-text-tertiary text-2xs">
                    注：PreCheckpoint（检查点前）事件当前版本暂未触发，配置后不会执行；其余事件均已在对应时机真实触发。
                  </p>
                  <p className="text-text-tertiary text-2xs">
                    提示：切换下方的事件类型时，命令输入框会自动填充对应的 PowerShell 示例，你可以直接修改使用。
                  </p>
                </div>
              }
            />
            {/* 添加 Hook — 三行布局 */}
            <div className="space-y-3 p-3 bg-surface-active/50 rounded border border-border">
              <div className="text-xs font-semibold text-text-secondary">添加新 Hook</div>

              {/* 第一行：Hook 类型选择 */}
              <div className="flex items-center gap-2">
                <label className="text-xs text-text-secondary w-24 flex-shrink-0">Hook 类型</label>
                <select
                  value={newHookType}
                  onChange={(e) => setNewHookType(e.target.value as "command" | "prompt" | "agent")}
                  className="flex-1 bg-surface-active text-xs text-text border border-border rounded px-2 py-1.5 outline-none focus:border-accent"
                >
                  <option value="command">command — 执行 Shell 命令</option>
                  <option value="prompt">prompt — 注入提示词</option>
                  <option value="agent">agent — 启动子智能体</option>
                </select>
              </div>

              {/* 第二行：事件类型选择 */}
              <div className="flex items-center gap-2">
                <label className="text-xs text-text-secondary w-24 flex-shrink-0">事件类型</label>
                <select
                  value={newHookEvent}
                  onChange={(e) => setNewHookEvent(e.target.value)}
                  className="flex-1 bg-surface-active text-xs text-text border border-border rounded px-2 py-1.5 outline-none focus:border-accent"
                >
                  {HOOK_EVENTS.map((ev) => (
                    <option key={ev} value={ev}>{ev}</option>
                  ))}
                </select>
              </div>

              {/* 第三行：命令/提示词输入 */}
              <div className="flex gap-2">
                <label className="text-xs text-text-secondary w-24 flex-shrink-0 pt-1.5">
                  {newHookType === "command" ? "命令脚本" : newHookType === "prompt" ? "提示词" : "系统提示词"}
                </label>
                <textarea
                  value={newHookCommand}
                  onChange={(e) => setNewHookCommand(e.target.value)}
                  rows={6}
                  className="input flex-1 text-xs font-mono resize-none"
                  spellCheck={false}
                  placeholder={
                    newHookType === "command"
                      ? "# 在此输入要执行的命令脚本，PowerShell 5/7 语法"
                      : newHookType === "prompt"
                      ? "# 在此输入要注入的提示词"
                      : "# 在此输入子智能体的系统提示词"
                  }
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) addHook();
                  }}
                />
              </div>

              {/* 添加按钮 */}
              <div className="flex justify-end">
                <button
                  onClick={addHook}
                  className="flex items-center gap-1 px-4 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent-hover"
                >
                  <FiPlus className="w-3 h-3" />
                  添加 Hook
                </button>
              </div>
            </div>
            {/* Hook 列表 */}
            {hooksLoading ? (
              <div className="flex items-center gap-2 text-xs text-text-secondary">
                <FiRefreshCw className="w-3 h-3 animate-spin" />
                加载中...
              </div>
            ) : hooksList.length === 0 ? (
              <div className="text-xs text-text-tertiary text-center py-4">
                暂无 Hooks，在上方添加第一个
              </div>
            ) : (
              <div className="space-y-1.5">
                {hooksList.map((hook, index) => {
                  const hookContent = hook.command || hook.prompt || hook.agent_config?.system_prompt || "(无内容)";
                  const typeColor = hook.hook_type === "command" ? "text-info" : hook.hook_type === "prompt" ? "text-warning" : "text-accent";
                  const typeLabel = hook.hook_type === "command" ? "cmd" : hook.hook_type === "prompt" ? "prmpt" : "agent";
                  return (
                    <div
                      key={`${hook.name}-${hook.matcher}-${index}`}
                      className="flex items-center gap-2 p-2 bg-surface-active/50 rounded border border-border"
                    >
                      <button
                        onClick={() => toggleHook(index)}
                        className={`w-2 h-2 rounded-full ${hook.enabled ? "bg-success" : "bg-text-tertiary"}`}
                        title={hook.enabled ? "已启用" : "已禁用"}
                      />
                      <span className="text-2xs px-1.5 py-0.5 rounded bg-surface-active text-text-secondary flex-shrink-0">
                        <span className={`font-mono ${typeColor}`}>{typeLabel}</span>
                      </span>
                      <span className="text-xs font-mono text-warning min-w-[130px]">
                        {hook.event}
                      </span>
                      <span className={`text-xs font-mono flex-1 truncate ${hook.enabled ? "text-text" : "text-text-tertiary"}`} title={hookContent}>
                        {hookContent}
                      </span>
                      <button
                        onClick={() => deleteHook(index)}
                        className="text-text-tertiary hover:text-error"
                        title="删除"
                      >
                        <FiTrash2 className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        );

      case "project":
        return (
          <div className="space-y-5">
            <SettingField
              label="项目根目录"
              description="项目的根目录路径"
              saving={savingKey === "project_root"}
              saved={savedKey === "project_root"}
            >
              <div className="flex gap-2">
                <input
                  type="text"
                  value={config.project_root ?? ""}
                  onChange={(e) => updateConfig("project_root", e.target.value)}
                  placeholder="/path/to/project"
                  className="input flex-1"
                />
                <button
                  type="button"
                  onClick={openFolderDialog}
                  className="px-3 py-1.5 text-xs font-medium rounded bg-accent text-white hover:bg-accent-hover transition-colors whitespace-nowrap"
                >
                  浏览
                </button>
              </div>
            </SettingField>
          </div>
        );
      case "update":
        return <UpdateSettings />;
      case "channels":
        return (
          <div className="space-y-4">
            <div className="border border-border rounded-lg p-4 space-y-4">
              <div className="flex items-center gap-2 pb-3 border-b border-border">
                <FiMessageCircle className="w-4 h-4 text-accent" />
                <h3 className="text-sm font-medium text-text">{t("settings.channels.title")}</h3>
              </div>
              <MessageChannelsSettingsSection
                config={config}
                onFieldChange={(key, value) => {
                  void invoke("set_config", { key, value: String(value) });
                  setConfig((prev) => prev ? { ...prev, [key]: value } : prev);
                }}
                onSave={async () => {
                  // 字段已通过 onFieldChange → set_config 即时持久化，保留接口供测试按钮等待。
                }}
              />
            </div>
          </div>
        );
      case "environment":
        return (
          <div className="space-y-4">
            {/* API Key environment variables section */}
            <div className="border border-border rounded-lg p-4 space-y-3">
              <div className="flex items-center gap-2 pb-3 border-b border-border">
                <FiKey className="w-4 h-4 text-accent" />
                <h3 className="text-sm font-medium text-text">API Key 环境变量（推荐）</h3>
              </div>
              <p className="text-xs text-text-secondary leading-relaxed">
                SinoCode 已内置从环境变量读取 API Key 的能力。为避免密钥明文写入配置文件（有泄露风险），
                强烈推荐以下两种方式之一：
              </p>
              <div className="space-y-2 pl-2">
                <div className="text-xs text-text-secondary">
                  <b>方式 A：通用提供商变量</b>（已自动识别）
                  <div className="mt-1 grid grid-cols-2 gap-x-4 gap-y-0.5 text-2xs text-text-tertiary font-mono">
                    <span>OPENAI_API_KEY</span><span>ANTHROPIC_API_KEY</span>
                    <span>DEEPSEEK_API_KEY</span><span>GOOGLE_API_KEY</span>
                    <span>ZHIPU_API_KEY</span><span>MOONSHOT_API_KEY</span>
                    <span>DASHSCOPE_API_KEY</span><span>WENXIN_API_KEY</span>
                  </div>
                </div>
                <div className="text-xs text-text-secondary">
                  <b>方式 B：在提供商编辑对话框中</b> → 打开某个提供商 → 「使用环境变量」开关 → 填入变量名（如 <code className="bg-surface-active px-1 rounded">MY_AI_KEY</code>）
                </div>
              </div>
              <div className="mt-2 p-2 bg-accent/10 border border-accent/20 rounded text-2xs text-text-secondary">
                💡 设置系统环境变量：Windows 搜索「环境变量」→ 编辑用户变量 → 新建 → 变量名如 <code>OPENAI_API_KEY</code>，值粘贴你的 key → 重启 SinoCode 生效。
              </div>
            </div>

            {/* Git PAT section */}
            <div className="border border-border rounded-lg p-4 space-y-3">
              <div className="flex items-center gap-2 pb-3 border-b border-border">
                <FiGitMerge className="w-4 h-4 text-accent" />
                <h3 className="text-sm font-medium text-text">Git 仓库访问令牌（PAT）</h3>
              </div>
              <p className="text-xs text-text-secondary leading-relaxed">
                SinoCode 内置打包上传、Gitee/GitHub Release 等功能需要仓库写权限。
                请在系统环境变量中设置以下令牌之一（或多个），SinoCode 启动时会自动读取：
              </p>
              <div className="space-y-1.5">
                <div className="flex items-center gap-3 text-xs">
                  <code className="bg-surface-active px-2 py-0.5 rounded font-mono w-36">GITEE_PAT</code>
                  <span className="text-text-secondary">Gitee 个人访问令牌（推荐）— 前往 <a className="text-accent hover:underline" href="https://gitee.com/profile/personal_access_tokens" target="_blank">gitee.com → 设置 → 私人令牌</a> 生成，权限选 projects + user_info</span>
                </div>
                <div className="flex items-center gap-3 text-xs">
                  <code className="bg-surface-active px-2 py-0.5 rounded font-mono w-36">GITHUB_PAT</code>
                  <span className="text-text-secondary">GitHub 个人访问令牌 — 前往 <a className="text-accent hover:underline" href="https://github.com/settings/tokens" target="_blank">github.com → Settings → Developer settings → Personal access tokens</a> 生成，勾选 repo 范围</span>
                </div>
              </div>
              <div className="p-2 bg-accent/10 border border-accent/20 rounded text-2xs text-text-secondary">
                💡 Windows 设置环境变量后，需<b>重启 SinoCode</b>才能生效。可在 PowerShell 临时验证：<code className="ml-1 bg-surface-active px-1 rounded">[Environment]::GetEnvironmentVariable('GITEE_PAT','User')</code>
              </div>
            </div>
          </div>
        );
    }
  };

  return (
    <div className="h-full w-full flex flex-col bg-surface">
      {/* Body: sidebar + content */}
      <div className="flex-1 flex overflow-hidden">
          {/* Left sidebar tabs */}
          <nav className="w-[140px] flex-shrink-0 border-r border-border py-2 overflow-y-auto">
            {TABS.map((tab) => (
              <button
                key={tab.id}
                onClick={() => setActiveTab(tab.id)}
                className={`w-full flex items-center gap-2 px-3 py-2 text-xs text-left transition-colors ${
                  activeTab === tab.id
                    ? "bg-accent/10 text-accent font-medium"
                    : "text-text-secondary hover:bg-surface-hover hover:text-text"
                }`}
              >
                {tab.icon}
                <span>{t(tab.labelKey)}</span>
              </button>
            ))}
          </nav>

          {/* Right content area */}
          <div className="flex-1 overflow-y-auto px-5 py-4">
            {isLoading && (
              <div className="flex flex-col items-center justify-center py-12 text-text-tertiary" role="status" aria-live="polite">
                <FiLoader className="w-6 h-6 animate-spin mb-2" />
                <span className="text-sm">加载配置中...</span>
              </div>
            )}

            {error && !isLoading && (
              <div className="flex flex-col items-center justify-center py-12" role="alert">
                <FiAlertCircle className="w-8 h-8 text-error mb-2" />
                <span className="text-sm text-error mb-1">加载配置失败</span>
                <span className="text-xs text-text-tertiary mb-3">{error}</span>
                <button
                  onClick={() => { setIsLoading(true); setError(null); setReloadKey(k => k + 1); }}
                  className="px-3 py-1.5 text-xs rounded bg-accent text-white hover:bg-accent/90 transition-colors"
                >
                  重试
                </button>
              </div>
            )}

            {config && !isLoading && renderTabContent()}
          </div>
        </div>

      {/* 提供商管理对话框
          v1.0.442：**遮罩层不可点击关闭**。

          此前遮罩 div 直接绑了关闭回调，用户点对话框外的遮罩就整个弹窗消失，
          编辑到一半的 provider 表单（地址、密钥、模型列表）全部丢失且没有任何确认。
          这是数据丢失级的交互缺陷，不是风格偏好。

          用户明确要求：**唯一关闭方式是右上角的关闭按钮**。
          故遮罩层不带任何 onClick；内容区的 stopPropagation 也一并移除
          （父层没有点击处理时它已无意义，留着会让人误以为遮罩可点）。 */}
      {showProviderDialog && (
        <div className="fixed inset-0 bg-black/50 flex items-center justify-center z-50">
          <div className="bg-surface border border-border rounded-lg w-full max-w-md mx-4 shadow-xl">
            <div className="flex items-center justify-between px-4 py-3 border-b border-border">
              <h3 className="text-sm font-medium text-text">
                {editingProvider ? "编辑提供商" : "添加提供商"}
              </h3>
              <button
                type="button"
                onClick={closeProviderDialog}
                className="p-1 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
              >
                <FiX className="w-4 h-4" />
              </button>
            </div>
            <div className="p-4 space-y-4">
              {/* 提供商类型 */}
              <div>
                <label className="block text-xs text-text-secondary mb-1">提供商类型</label>
                <select
                  value={providerDialogForm.provider_type}
                  onChange={(e) => {
                    const providerType = e.target.value;
                    const providerInfo = findProvider(providerType);
                    // v1.0.284 修复：编辑模式下切换提供商类型时，保留已填写的名称/端点/模型/Key，
                    // 绝不误清空——这是「编辑」不是「新建」，否则会丢失用户原有配置。
                    const isEditing = editingProvider !== null;
                    if (isEditing) {
                      setProviderDialogForm(prev => ({ ...prev, provider_type: providerType }));
                      return;
                    }
                    setProviderDialogForm(prev => ({
                      ...prev,
                      provider_type: providerType,
                      // 自动填充提供商名称（选择类型后，名称默认为提供商名称）
                      name: providerInfo?.label ?? (providerType === "custom" ? "" : prev.name),
                      available_models: providerInfo?.models ?? [],
                      base_url: providerInfo?.baseUrl ?? (providerType === "custom" ? "" : prev.base_url),
                    }));
                  }}
                  className="input w-full"
                >
                  {PROVIDER_GROUPS.filter(g => g.label !== "国际" || showInternationalModels).map(group => (
                    <optgroup key={group.label} label={group.label}>
                      {group.providers.map(p => (
                        <option key={p.value} value={p.value}>{p.label}</option>
                      ))}
                    </optgroup>
                  ))}
                  <optgroup label="自定义">
                    <option value="custom">自定义 OpenAI 兼容</option>
                  </optgroup>
                </select>
              </div>

              {/* 提供商名称 */}
              <div>
                <label className="block text-xs text-text-secondary mb-1">提供商名称 *</label>
                <input
                  type="text"
                  value={providerDialogForm.name}
                  onChange={(e) => setProviderDialogForm(prev => ({ ...prev, name: e.target.value }))}
                  placeholder="例如: mimo"
                  className="input w-full"
                  disabled={false}
                />
              </div>

              {/* API 端点 */}
              <div>
                <label className="block text-xs text-text-secondary mb-1">API 端点 (Base URL)</label>
                <input
                  type="text"
                  value={providerDialogForm.base_url}
                  onChange={(e) => setProviderDialogForm(prev => ({ ...prev, base_url: e.target.value }))}
                  placeholder="https://api.example.com/v1"
                  className="input w-full"
                />
              </div>

              {/* API Key */}
              <div>
                <div className="flex items-center justify-between mb-1">
                  <label className="block text-xs text-text-secondary">API Key</label>
                  <label className="flex items-center gap-1.5 text-2xs cursor-pointer select-none">
                    <input
                      type="checkbox"
                      checked={providerDialogForm.use_env}
                      onChange={(e) => setProviderDialogForm(prev => ({ ...prev, use_env: e.target.checked }))}
                      className="w-3 h-3 accent-accent"
                    />
                    <span className="text-text-secondary">使用环境变量</span>
                  </label>
                </div>
                {providerDialogForm.use_env ? (
                  <div className="space-y-1">
                    <input
                      type="text"
                      value={providerDialogForm.api_key_env}
                      onChange={(e) => setProviderDialogForm(prev => ({ ...prev, api_key_env: e.target.value }))}
                      placeholder="例如: DEEPSEEK_API_KEY 或 MY_CUSTOM_KEY"
                      className="input w-full font-mono"
                    />
                    {/* v1.0.442：即时状态反馈。
                        留空时会用「{PROVIDER_TYPE}_API_KEY」的标准名，
                        这里显式说明「实际检查的是哪个变量名」，
                        避免用户填了 A 却以为系统读的是 B。 */}
                    {providerDialogEnvStatus !== null && (
                      <p
                        className={`text-2xs flex items-center gap-1 ${
                          providerDialogEnvStatus ? "text-success" : "text-warning"
                        }`}
                      >
                        {providerDialogEnvStatus ? (
                          <>
                            <FiCheck className="w-3 h-3 flex-shrink-0" />
                            环境变量 {providerDialogEnvCheckedName} 已设置
                          </>
                        ) : (
                          <>
                            <FiAlertCircle className="w-3 h-3 flex-shrink-0" />
                            环境变量 {providerDialogEnvCheckedName} 未设置或为空 —— 请在系统环境变量中配置
                          </>
                        )}
                      </p>
                    )}
                    {!providerDialogForm.api_key_env.trim() && (
                      <p className="text-2xs text-text-tertiary">
                        留空则使用标准名称{" "}
                        <code className="font-mono text-text-secondary">
                          {providerDialogForm.provider_type.toUpperCase()}_API_KEY
                        </code>
                      </p>
                    )}
                    <p className="text-2xs text-text-tertiary">
                      SinoCode 启动时会自动从系统环境变量读取该值。推荐设置 Windows 系统环境变量，
                      避免明文写入配置文件。
                      {providerDialogForm.use_env && providerDialogEnvStatus === false && (
                        <>
                          {" "}
                          <span className="text-warning">
                            Windows 上设完需<strong>重开终端</strong>；但本窗口经注册表读取，通常无需重开。
                          </span>
                        </>
                      )}
                    </p>
                    <ProviderKeyPool
                      kind="env"
                      values={providerDialogForm.extra_envs}
                      onChange={(next) => setProviderDialogForm(prev => ({ ...prev, extra_envs: next }))}
                      placeholder="追加的环境变量名，例如 DEEPSEEK_API_KEY_2"
                      check={envVarExists}
                    />
                    <AddKeyButton
                      onClick={() => setProviderDialogForm(prev => ({ ...prev, extra_envs: [...prev.extra_envs, ""] }))}
                      label="再加一把环境变量"
                    />
                  </div>
                ) : (
                  <div className="space-y-1.5">
                    <div className="relative">
                      <input
                        type={showApiKey[providerDialogForm.name] ? "text" : "password"}
                        value={providerDialogForm.api_key}
                        onChange={(e) => setProviderDialogForm(prev => ({ ...prev, api_key: e.target.value }))}
                        placeholder="输入 API Key...（不推荐，有泄露风险）"
                        className="input w-full pr-8"
                      />
                      <button
                        type="button"
                        onClick={() => setShowApiKey(prev => ({ ...prev, [providerDialogForm.name]: !prev[providerDialogForm.name] }))}
                        className="absolute right-2 top-1/2 -translate-y-1/2 text-text-tertiary hover:text-text transition-colors"
                      >
                        <FiEye className="w-3.5 h-3.5" />
                      </button>
                    </div>
                    <ProviderKeyPool
                      kind="secret"
                      values={providerDialogForm.extra_keys}
                      onChange={(next) => setProviderDialogForm(prev => ({ ...prev, extra_keys: next }))}
                      placeholder="追加一把 API Key（第 2..N 把）"
                    />
                    <AddKeyButton
                      onClick={() => setProviderDialogForm(prev => ({ ...prev, extra_keys: [...prev.extra_keys, ""] }))}
                      label="再加一把 API Key"
                    />
                  </div>
                )}
                {(providerDialogForm.extra_keys.length > 0 || providerDialogForm.extra_envs.length > 0) && (
                  <p className="mt-1 text-2xs text-text-tertiary">
                    多把凭据按顺序使用：只有当前这把返回 429 / 额度耗尽才无缝换下一把，
                    来回两轮全部失败才会切到其它提供商。
                  </p>
                )}
                {editingProvider && !providerDialogForm.use_env && (
                  <p className="mt-1 text-xs text-text-tertiary">留空则保留原有 API Key</p>
                )}
                <button
                  type="button"
                  onClick={fetchProviderDialogModels}
                  disabled={
                    providerDialogFetchingModels ||
                    !providerDialogForm.base_url.trim() ||
                    // 环境变量模式下明文 key 必为空，不能据此禁用；仅在明文模式才要求填 key
                    (!providerDialogForm.use_env && !providerDialogForm.api_key.trim())
                  }
                  className="mt-2 w-full py-1.5 text-xs rounded border border-border hover:bg-surface-hover transition-colors disabled:opacity-50 disabled:cursor-not-allowed flex items-center justify-center gap-1"
                >
                  {providerDialogFetchingModels ? (
                    <>
                      <FiLoader className="w-3 h-3 animate-spin" />
                      正在获取模型列表...
                    </>
                  ) : (
                    <>
                      <FiRefreshCw className="w-3 h-3" />
                      从官网获取可用模型
                    </>
                  )}
                </button>
                {providerDialogFetchError && (
                  <p className="mt-1 text-xs text-error">{providerDialogFetchError}</p>
                )}
              </div>

              {/* 模型列表（支持多选，其中一个为默认） */}
              <div>
                <div className="flex items-center justify-between mb-1">
                  <label className="block text-xs text-text-secondary">模型列表（可添加多个）</label>
                  {providerDialogFetchingModels && (
                    <span className="text-xs text-text-tertiary flex items-center gap-1">
                      <FiLoader className="w-3 h-3 animate-spin" />
                      加载中...
                    </span>
                  )}
                </div>
                <p className="text-2xs text-text-tertiary mb-1.5">
                  点击"设为默认"指定默认模型；该提供商将同时支持列表中全部模型。
                </p>
                {providerDialogForm.available_models.length > 0 ? (
                  <div className="space-y-1 max-h-44 overflow-y-auto border border-border rounded p-1.5">
                    {providerDialogForm.available_models.map(m => (
                      <div
                        key={m}
                        className="flex items-center justify-between gap-2 py-0.5 px-1.5 rounded hover:bg-surface-hover transition-colors"
                      >
                        <span className={`text-xs truncate flex-1 ${providerDialogForm.model === m ? "text-accent font-medium" : "text-text"}`}>
                          {m}
                          {providerDialogForm.model === m && (
                            <span className="ml-1 text-2xs bg-accent/20 text-accent px-1 py-0.5 rounded">默认</span>
                          )}
                        </span>
                        <div className="flex items-center gap-1 flex-shrink-0">
                          <button
                            type="button"
                            onClick={() => setProviderDialogForm(prev => ({ ...prev, model: m }))}
                            disabled={providerDialogForm.model === m}
                            className={`px-1.5 py-0.5 text-2xs rounded transition-colors disabled:opacity-40 ${
                              providerDialogForm.model === m
                                ? "bg-accent/20 text-accent"
                                : "bg-surface-hover text-text-secondary hover:bg-surface-active"
                            }`}
                          >
                            设为默认
                          </button>
                          <button
                            type="button"
                            onClick={() => removeDialogModel(m)}
                            className="p-1 rounded text-text-tertiary hover:text-error transition-colors"
                            title="移除该模型"
                          >
                            <FiX className="w-3 h-3" />
                          </button>
                        </div>
                      </div>
                    ))}
                  </div>
                ) : (
                  <p className="text-xs text-text-tertiary border border-dashed border-border rounded p-2">
                    点击上方"从官网获取可用模型"拉取模型列表，或在下方手动输入模型名称后点击"添加"。
                  </p>
                )}
                {/* 手动添加模型 */}
                <div className="mt-1.5 flex items-center gap-1.5">
                  <input
                    type="text"
                    value={newDialogModel}
                    onChange={(e) => setNewDialogModel(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        addDialogModel();
                      }
                    }}
                    placeholder="输入模型名称后回车添加"
                    className="input flex-1"
                  />
                  <button
                    type="button"
                    onClick={addDialogModel}
                    className="px-2.5 py-1.5 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors flex-shrink-0 flex items-center gap-1"
                  >
                    <FiPlus className="w-3 h-3" />
                    添加
                  </button>
                </div>
              </div>

              {/* 连接测试结果 */}
              {providerDialogTestResult && (
                <div className={`flex items-start gap-2 p-2.5 rounded-lg text-xs ${
                  providerDialogTestResult.type === "success"
                    ? "bg-success/15 text-success border border-success/30"
                    : "bg-error/15 text-error border border-error/30"
                }`}>
                  {providerDialogTestResult.type === "success"
                    ? <FiCheck className="w-3.5 h-3.5 flex-shrink-0 mt-0.5" />
                    : <FiAlertCircle className="w-3.5 h-3.5 flex-shrink-0 mt-0.5" />}
                  <span className="break-all">{providerDialogTestResult.message}</span>
                </div>
              )}
            </div>
            <div className="flex items-center justify-end gap-2 px-4 py-3 border-t border-border bg-surface-hover">
              <button
                type="button"
                onClick={closeProviderDialog}
                className="px-3 py-1.5 text-xs rounded bg-surface text-text-secondary hover:bg-surface-active transition-colors"
              >
                取消
              </button>
              <button
                type="button"
                onClick={testProviderDialogConnection}
                disabled={providerDialogTesting || !providerDialogForm.model.trim()}
                className="px-3 py-1.5 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors flex items-center gap-1 disabled:opacity-50 disabled:cursor-not-allowed"
              >
                {providerDialogTesting ? <FiLoader className="w-3 h-3 animate-spin" /> : <FiWifi className="w-3 h-3" />}
                测试连接
              </button>
              <button
                type="button"
                onClick={saveProviderDialog}
                disabled={providerDialogTesting}
                className="px-3 py-1.5 text-xs rounded bg-success/20 text-success hover:bg-success/30 transition-colors flex items-center gap-1 disabled:opacity-50 disabled:cursor-not-allowed"
              >
                {providerDialogTesting ? <FiLoader className="w-3 h-3 animate-spin" /> : <FiSave className="w-3 h-3" />}
                {editingProvider ? "保存修改" : "添加"}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 删除确认对话框 */}
      <ConfirmDialog
        open={deleteConfirm !== null}
        title={deleteConfirm?.type === "mcp" ? "删除 MCP 服务器" : "删除 API Key"}
        message={
          deleteConfirm?.type === "mcp"
            ? `确定要删除 MCP 服务器「${deleteConfirm?.name}」吗？此操作不可撤销。`
            : `确定要删除「${deleteConfirm?.name}」的 API Key 吗？此操作不可撤销。`
        }
        confirmLabel="删除"
        cancelLabel="取消"
        variant="danger"
        onConfirm={handleDeleteConfirm}
        onCancel={() => setDeleteConfirm(null)}
      />


    </div>
  );
}

// Setting field layout component
function SettingField({
  label,
  description,
  saving,
  saved,
  inline,
  children,
}: {
  label: string;
  description: React.ReactNode;
  saving?: boolean;
  saved?: boolean;
  inline?: boolean;
  children?: React.ReactNode;
}) {
  const labelRow = (
    <div className={`flex items-center gap-2 ${inline ? "" : "mb-1"}`}>
      <label className="text-sm font-medium text-text" htmlFor={`setting-${label}`}>{label}</label>
      {saving && (
        <FiLoader className="w-3 h-3 text-text-tertiary animate-spin" />
      )}
      {saved && !saving && (
        <FiCheck className="w-3 h-3 text-success" />
      )}
    </div>
  );

  if (inline) {
    return (
      <div>
        <div className="flex items-center justify-between gap-4 mb-1">
          {labelRow}
          {children && <div className="shrink-0">{children}</div>}
        </div>
        <p className="text-xs text-text-tertiary">{description}</p>
      </div>
    );
  }

  return (
    <div>
      {labelRow}
      <p className="text-xs text-text-tertiary mb-2">{description}</p>
      {children}
    </div>
  );
}

// Toggle switch component
function ToggleSwitch({
  checked,
  onChange,
  label,
}: {
  checked: boolean;
  onChange: (value: boolean) => void;
  label?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      onClick={() => onChange(!checked)}
      className={`relative w-9 h-5 rounded-full transition-colors ${
        checked ? "bg-accent" : "bg-surface-active"
      }`}
    >
      <span
        className={`absolute top-0.5 w-4 h-4 rounded-full bg-white transition-transform ${
          checked ? "left-[18px]" : "left-0.5"
        }`}
      />
    </button>
  );
}

// =============================================================================
// 工具浏览器标签页
//   - list_tools: 列出所有工具（含 risk_level / category / permission_policy）
//   - execute_tool: 手动执行工具（受 AgentMode 白名单限制）
// =============================================================================

interface ToolBrowserEntry {
  name: string;
  description: string;
  parameters: unknown;
  risk_level: string;
  category: string;
  permission_policy: string;
}

const RISK_COLORS: Record<string, string> = {
  High: "text-error",
  Medium: "text-warning",
  Low: "text-success",
};

function ToolBrowserTab() {
  const [tools, setTools] = useState<ToolBrowserEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [selectedTool, setSelectedTool] = useState<ToolBrowserEntry | null>(null);
  const [argsText, setArgsText] = useState("{}");
  const [executing, setExecuting] = useState(false);
  const [execResult, setExecResult] = useState<{ success: boolean; result: string } | null>(null);
  const [filter, setFilter] = useState("");
  const isMountedRef = useRef(true);

  useEffect(() => {
    isMountedRef.current = true;
    return () => { isMountedRef.current = false; };
  }, []);

  const loadTools = useCallback(async () => {
    setLoading(true);
    try {
      const result = await invoke<ToolBrowserEntry[]>("list_tools");
      if (!isMountedRef.current) return;
      setTools(result);
    } catch (e) {
      toast("error", `加载工具列表失败: ${e}`);
    } finally {
      if (isMountedRef.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadTools();
  }, [loadTools]);

  // 选中工具时，根据 parameters schema 生成默认参数模板
  const handleSelectTool = useCallback((tool: ToolBrowserEntry) => {
    setSelectedTool(tool);
    setExecResult(null);
    // 尝试从 parameters.properties 生成默认值模板
    try {
      const params = tool.parameters as {
        properties?: Record<string, { type?: string; default?: unknown }>;
        required?: string[];
      } | null;
      if (params?.properties) {
        const template: Record<string, unknown> = {};
        for (const [key, schema] of Object.entries(params.properties)) {
          if (schema.default !== undefined) {
            template[key] = schema.default;
          } else if (schema.type === "string") {
            template[key] = "";
          } else if (schema.type === "number" || schema.type === "integer") {
            template[key] = 0;
          } else if (schema.type === "boolean") {
            template[key] = false;
          } else if (schema.type === "array") {
            template[key] = [];
          } else if (schema.type === "object") {
            template[key] = {};
          }
        }
        setArgsText(JSON.stringify(template, null, 2));
      } else {
        setArgsText("{}");
      }
    } catch {
      setArgsText("{}");
    }
  }, []);

  const handleExecute = useCallback(async () => {
    if (!selectedTool) return;
    setExecuting(true);
    setExecResult(null);
    let args: unknown;
    try {
      args = JSON.parse(argsText);
    } catch (e) {
      if (!isMountedRef.current) return;
      const parseErr = e instanceof Error ? e.message : String(e);
      setExecResult({ success: false, result: `参数 JSON 格式无效: ${parseErr}` });
      toast("error", `参数 JSON 格式无效: ${parseErr}`);
      if (isMountedRef.current) setExecuting(false);
      return;
    }
    try {
      // 利用 execute_tool 命令（之前未被前端调用，受 AgentMode 白名单限制）
      const result = await invoke<{ success: boolean; result: unknown }>("execute_tool", {
        request: { tool_name: selectedTool.name, arguments: args },
      });
      if (!isMountedRef.current) return;
      setExecResult({
        success: result.success,
        result: typeof result.result === "string"
          ? result.result
          : JSON.stringify(result.result, null, 2),
      });
      if (result.success) {
        toast("success", `工具 ${selectedTool.name} 执行成功`);
      } else {
        toast("warning", `工具 ${selectedTool.name} 执行返回失败状态`);
      }
    } catch (e) {
      if (!isMountedRef.current) return;
      const errMsg = String(e);
      setExecResult({ success: false, result: errMsg });
      toast("error", `执行失败: ${errMsg}`);
    } finally {
      if (isMountedRef.current) setExecuting(false);
    }
  }, [selectedTool, argsText]);

  const filteredTools = filter.trim()
    ? tools.filter((t) =>
        t.name.toLowerCase().includes(filter.toLowerCase()) ||
        t.description.toLowerCase().includes(filter.toLowerCase()) ||
        t.category.toLowerCase().includes(filter.toLowerCase())
      )
    : tools;

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <div>
          <h3 className="text-sm font-medium text-text">工具浏览器</h3>
          <p className="text-xs text-text-tertiary mt-0.5">
            查看所有已注册工具的定义，手动执行工具用于测试（受当前 AgentMode 白名单限制）
          </p>
        </div>
        <button
          onClick={loadTools}
          disabled={loading}
          className="flex items-center gap-1 px-3 py-1 text-xs bg-accent hover:bg-accent-hover disabled:opacity-50 rounded text-white"
        >
          {loading ? <FiLoader className="w-3 h-3 animate-spin" /> : <FiRefreshCw className="w-3 h-3" />}
          刷新
        </button>
      </div>

      <div className="flex gap-3" style={{ minHeight: "400px" }}>
        {/* 左侧：工具列表 */}
        <div className="w-72 flex flex-col border border-border rounded">
          <div className="p-2 border-b border-border">
            <input
              type="text"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              placeholder="搜索工具名称/描述/分类..."
              className="input w-full text-xs"
            />
          </div>
          <div className="flex-1 overflow-y-auto">
            {loading && tools.length === 0 ? (
              <div className="p-3 text-xs text-text-tertiary text-center">加载中...</div>
            ) : filteredTools.length === 0 ? (
              <div className="p-3 text-xs text-text-tertiary text-center">
                {filter ? "无匹配工具" : "暂无工具"}
              </div>
            ) : (
              <ul>
                {filteredTools.map((tool) => (
                  <li
                    key={tool.name}
                    onClick={() => handleSelectTool(tool)}
                    className={`px-3 py-2 cursor-pointer border-b border-border/50 text-xs ${
                      selectedTool?.name === tool.name
                        ? "bg-accent/10"
                        : "hover:bg-surface-hover"
                    }`}
                  >
                    <div className="flex items-center gap-2">
                      <span className="font-mono font-medium text-text truncate flex-1">
                        {tool.name}
                      </span>
                      {tool.risk_level && RISK_COLORS[tool.risk_level] && (
                        <span className={`text-2xs font-semibold ${RISK_COLORS[tool.risk_level]}`}>
                          {tool.risk_level}
                        </span>
                      )}
                    </div>
                    <div className="text-text-tertiary truncate mt-0.5">{tool.description}</div>
                    {tool.category && (
                      <span className="inline-block mt-0.5 px-1 py-0.5 bg-surface-active rounded text-2xs text-text-tertiary">
                        {tool.category}
                      </span>
                    )}
                  </li>
                ))}
              </ul>
            )}
          </div>
        </div>

        {/* 右侧：工具详情和执行 */}
        <div className="flex-1 flex flex-col border border-border rounded">
          {selectedTool ? (
            <>
              <div className="p-3 border-b border-border">
                <div className="flex items-center gap-2 mb-1">
                  <FiTool className="w-4 h-4 text-accent" />
                  <span className="font-mono text-sm font-medium text-text">
                    {selectedTool.name}
                  </span>
                  {selectedTool.risk_level && (
                    <span className={`text-2xs px-1.5 py-0.5 rounded ${
                      selectedTool.risk_level === "High"
                        ? "bg-error/15 text-error"
                        : selectedTool.risk_level === "Medium"
                        ? "bg-warning/15 text-warning"
                        : "bg-success/15 text-success"
                    }`}>
                      风险: {selectedTool.risk_level}
                    </span>
                  )}
                </div>
                <p className="text-xs text-text-secondary">{selectedTool.description}</p>
                <div className="flex gap-3 mt-1 text-2xs text-text-tertiary">
                  {selectedTool.category && <span>分类: {selectedTool.category}</span>}
                  {selectedTool.permission_policy && <span>权限: {selectedTool.permission_policy}</span>}
                </div>
              </div>

              <div className="p-3 border-b border-border">
                <div className="text-xs text-text-tertiary mb-1">参数 (JSON)</div>
                <textarea
                  value={argsText}
                  onChange={(e) => setArgsText(e.target.value)}
                  rows={8}
                  className="input w-full font-mono text-xs resize-none"
                  spellCheck={false}
                />
              </div>

              <div className="p-3 border-b border-border">
                <button
                  onClick={handleExecute}
                  disabled={executing}
                  className="flex items-center gap-1 px-3 py-1.5 text-xs bg-accent hover:bg-accent-hover disabled:opacity-50 rounded text-white"
                >
                  {executing ? (
                    <FiLoader className="w-3 h-3 animate-spin" />
                  ) : (
                    <FiPlay className="w-3 h-3" />
                  )}
                  执行工具
                </button>
              </div>

              {execResult && (
                <div className="flex-1 p-3 overflow-auto">
                  <div className="text-xs text-text-tertiary mb-1">
                    执行结果 ({execResult.success ? "成功" : "失败"})
                  </div>
                  <pre className={`text-xs p-2 rounded overflow-auto ${
                    execResult.success
                      ? "bg-success/10 text-text"
                      : "bg-error/10 text-error"
                  }`}>
                    <code>{execResult.result}</code>
                  </pre>
                </div>
              )}
            </>
          ) : (
            <div className="flex-1 flex items-center justify-center text-xs text-text-tertiary">
              ← 选择一个工具查看详情并手动执行
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

