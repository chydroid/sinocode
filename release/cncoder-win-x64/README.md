# CnCoder — 开源 AI 代码编程 Agent

## 下载地址

本文件为 Windows 10/11 x64 预编译版本。

可执行文件：
- `cncoder.exe` — CLI 交互式终端客户端
- `cncoder-server.exe` — HTTP API 服务端 + Tauri GUI

## 快速开始

### 1. 配置 API Key

创建 `.cncoder/config.toml` 文件：

```toml
[general]
default_model = "gpt-4o"
default_provider = "openai"
project_root = "."

[[general.providers]]
name = "openai"
provider_type = "openai"
api_key_env = "OPENAI_API_KEY"
default_model = "gpt-4o"
base_url = "https://api.openai.com/v1"
```

### 2. 设置环境变量

```powershell
$env:OPENAI_API_KEY = "your-api-key-here"
```

其他 Provider 参考：

#### OpenRouter
```toml
[[general.providers]]
name = "openrouter"
provider_type = "openrouter"
api_key_env = "OPENROUTER_API_KEY"
default_model = "anthropic/claude-sonnet-4"
```
环境变量：`OPENROUTER_API_KEY`

#### Groq
```toml
[[general.providers]]
name = "groq"
provider_type = "groq"
api_key_env = "GROQ_API_KEY"
default_model = "llama-4-maverick"
```
环境变量：`GROQ_API_KEY`

#### Ollama (本地模型)
```toml
[[general.providers]]
name = "ollama"
provider_type = "ollama"
default_model = "qwen3-coder"
base_url = "http://localhost:11434"
```

#### 国产模型
```toml
[[general.providers]]
name = "deepseek"
provider_type = "deepseek"
api_key_env = "DEEPSEEK_API_KEY"
default_model = "deepseek-chat"
```
环境变量：`DEEPSEEK_API_KEY`

更多国产模型支持：`qwen` / `zhipu` / `wenxin`

### 3. 运行

```powershell
# 交互式终端模式
.\cncoder.exe

# 非交互式模式（CI/CD 管道）
.\cncoder.exe -p "修复所有 clippy 警告"
.\cncoder.exe --stdin < changes.diff
.\cncoder.exe -e fast -p "解释这个函数"
.\cncoder.exe -o json -p "审查代码安全"
```

### 4. 交互模式命令

在 `cncoder>` 提示符下使用：

| 命令 | 功能 |
|------|------|
| `/help` | 帮助 |
| `/fast` | 切换到快速模式（更快、更便宜） |
| `/normal` | 切换到标准模式 |
| `/high` | 切换到高级模式（更强、更全面） |
| `/ultra` | 切换到超级模式（动态工作流） |
| `/recap` | 生成当前会话回顾 |
| `/review` | 审查当前会话 |
| `/compact` | 压缩上下文 |
| `/status` | 显示当前状态 |
| `/exit` | 退出 |

### 5. 项目指令

在项目根目录创建 `CNCODER.md` 文件，其中可以包含：
- 项目编码规范
- 依赖列表和版本约束
- 测试命令
- 提交规范
- 架构约束

每次会话开始时都会自动读取。

## 功能特性

| 功能 | 说明 |
|------|------|
| **三主题 UI** | 深色 / 浅色 / 高对比度 |
| **Effort Levels** | 快速 / 标准 / 高级 / 超级 |
| **CNCODER.md** | 项目持久指令 |
| **Headless** | 非交互式支持 CI/CD |
| **Git Worktree** | 隔离工作区，并行子任务 |
| **OpenRouter/Groq/Ollama** | 三大新增 Provider |
| **Dreaming 记忆** | 自动提炼长期记忆 |
| **Outcomes 评分** | 结构化成功标准评分 |
| **MCP HTTP+SSE** | 远程 MCP 服务器支持 |
| **结构化 Patch** | apply patch 四种操作 |
| **Plan Mode** | 计划审批模式 |
| **动态模型选择** | 根据任务难度选模型 |
| **OS 级沙箱** | Linux bubblewrap / macOS Seatbelt |
| **API 重试** | 指数退避，最多 3 次重试 |
| **命令黑名单** | 危险命令拦截 |

## 系统要求

- Windows 10 版本 1903+ 或 Windows 11
- 64 位操作系统
- 网络连接（API 请求需要）

## 许可证

MIT 许可证
