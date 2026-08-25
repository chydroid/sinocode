# CnCoder CLI 使用说明（v1.0.69）

CnCoder CLI 是同一套核心引擎（`cncoder-core`）的终端版本。它**与你已安装的 GUI 共用同一份配置与技能**，但操作更轻、更省内存，适合脚本化、远程与快速任务。

本包内容：
- `cncoder.exe`：CLI 可执行文件（Windows x64），放到任意目录即可运行（推荐把所在目录加入 PATH）。
- 运行时会读取 `C:\Users\你的用户目录\.cncoder\config.toml`（与 GUI 相同，模型/提供商/Key 全共用）。

---

## 快速开始

```powershell
# 交互式提问（在当前项目目录）
.\cncoder.exe --project E:\develop\myproject

# 直接一条命令，执行完退出（常用）
.\cncoder.exe -p "给当前项目写一个 README，并说明如何运行"

# 从管道读取提示词
echo "列出这个仓库所有 Rust 源码文件" | .\cncoder.exe --stdin --project .

# 显式指定模型
.\cncoder.exe -m minimax-m2.5 --project . -p "帮我修这个 bug"
```

常用组合：
| 用途 | 命令 |
| --- | --- |
| 交互问答 | `cncoder` `（进入项目目录后）` 或 `cncoder --project 路径` |
| 一句话任务（退出） | `cncoder -p "……"` |
| 指定模型 | `cncoder -m <模型名> …` |
| 用本地 Ollama/LM Studio | `cncoder --oss …` |
| 全自动免确认 | `cncoder --yes -p "……"` |
| TUI 全屏界面 | `cncoder --tui` |
| 输出到文件 | `cncoder -o json --output out.json -p "……"` |

---

## 完整命令清单

顶层子命令：

```
config        配置管理（show / set / init）
plugin        插件管理（install / uninstall / list / search）
session       会话管理（list / resume 等）
doctor        诊断检查（配置、API Key、网络、Git 等）
models        列出可用模型
tools         列出已注册工具
version       显示版本信息
completions   生成 Shell 补全脚本（bash/zsh/fish/powershell）
help          显示帮助
```

常用参数（Options）：

```
-m,  --message <MSG>    用户消息（非交互式）
-p,  --prompt <PROMPT>  非交互式：执行后退出
     --stdin            从标准输入读取提示词（管道用）
     --model <MODEL>    指定模型（默认取配置里的默认模型）
     --oss              使用本地模型（Ollama / LM Studio）
-P,  --project <DIR>    指定项目目录
     --resume <ID>      恢复之前保存的会话
     --headless <MSG>   无界面执行（CI/CD 用）
     --permission-mode  权限模式：suggest / auto-edit / full-auto
-o,  --output-format    输出格式：text / json / quiet
-e,  --effort           努力级别：fast / normal / high / ultra
     --max-iterations   最大迭代次数
     --yes              自动确认所有操作（跳过权限提示）
     --no-save          退出时不自动保存会话
     --config <PATH>    指定配置文件路径
     --output <FILE>    把非交互输出写入文件
     --check-update / --auto-update  更新检查 / 自动更新
     --mcp-server        以 MCP Server 模式运行（通过 stdio 把工具暴露给外部 AI）
-v,  --verbose / --debug 详细 / 调试输出
```

---

## 技能（Skills）——与 GUI 完全共享

✅ **CLI 与 GUI 使用同一套技能系统**（同一个 `~/.cncoder/plugins` 插件目录与 `PluginRuntime`）。
在 GUI 里安装的 / 自定义的技能，CLI 启动时会自动注入到系统提示词，模型可直接调用。
技能元数据也会一并注入（列出技能名 + 描述）。

命令行管理技能：
```powershell
cncoder plugin list                          # 列出已安装技能
cncoder plugin search "web scraping"         # 在技能市场搜索
cncoder plugin install <name>                # 安装（本地路径 / git URL / 市场名）
cncoder plugin install ./utils --path        # 从本地路径安装
cncoder plugin install user/some-skill@market --scope user
cncoder plugin uninstall <name>              # 卸载
```

---

## MCP —— 需要手动在项目里声明（重点注意）

⚠️ **与 GUI 不同，CLI 的 MCP 服务器默认不会自动读取 GUI 里配置的全局 MCP。**
- GUI 的全局 MCP 存在 `%APPDATA%\cncoder\mcp_servers.json`（界面里配置的）。
- CLI 从**当前项目目录**读取：
  - `项目目录/.mcp.json`（Claude Code 标准格式）
  - `项目目录/.cncoder/mcp.json`（CnCoder 格式，字段均为 `mcpServers`）

所以，你想在 CLI 里使用某个 MCP 服务器（例如 Playwright、数据库、飞书等），
只需要在项目根目录建一个 `.mcp.json` 声明它即可，例如：

```json
{
  "mcpServers": {
    "playwright": {
      "command": "npx",
      "args": ["@playwright/mcp@latest"],
      "env": {}
    },
    "mysql": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-mysql"],
      "env": { "MYSQL_URI": "mysql://user:pass@localhost/db" }
    }
  }
}
```

> 同一份 `.mcp.json` 也可被 Claude Code / Cursor 等工具识别，符合生态标准。
> 如果你已经在 GUI 里能用某个 MCP，把它的启动命令复制到 `.mcp.json` 即可在 CLI 同样生效。

---

## 与 GUI 的关系 / 是否"更快"

- **模型推理速度两者完全一样**：底层都是同一个 `cncoder-core` 引擎与同一批模型服务，大模型出字速度由网络/模型决定，不因 CLI/GUI 而异。
- **感受上 CLI 通常更"轻快"**：没有 WebView/React 界面，内存占用明显更小、启动更快、半屏交互更省事，特别适合终端党、远程 ssh、CI、批量/脚本化任务。
- **GUI 的优势是可视化**：任务进度条、工具卡片 Diff、图表、文件浏览、设置界面等。两者互补。
- **代码是同一套**：GUI 与 CLI 一起在 `crates/`，共用 `cncoder-core / cncoder-tools / cncoder-plugins / cncoder-sandbox`。核心的新功能/修复（例如本次"模型思考中整体冻结"的看门狗修复）两者构建后都会包含。

---

## 与 GUI 完全同步吗？是否有 bug？

- 两者**引擎层完全同源**（同一个 workspace 共享 crates），GUI 的 UI 层与 CLI 的 TUI 层各自独立维护。
- CLI 版本号（v1.0.69）与 GUI（v1.0.145）各自独立计数，但核心能力是一致的。
- 本次已用当前代码成功构建 CLI，并通过 `doctor` 自检（131 个内置工具、配置/Key/默认模型正常），没有发现阻断性 bug。
- 免责：CLI 的 TUI 交互与部分 UI 特性（如文件 Diff 可视化）体验比 GUI 弱，但核心编程能力一致。