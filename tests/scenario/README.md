# SinoCode 测试场景

本目录用于测试自定义斜杠命令和后台命令的实际执行效果。

## 测试步骤

### 1. 自定义斜杠命令测试
- 启动 sinocode CLI，工作目录设为本目录
- 输入 `/help` 查看是否列出了 greet 和 review 命令
- 输入 `/greet 世界` 测试命令执行
- 输入 `/review src/` 测试带工具限制的命令

### 2. 自定义 Agent 测试
- 输入 `/agents` 查看是否列出了 reviewer 和 translator
- 输入 `/agent reviewer main.rs` 测试 Agent 调用
- 输入 `/agent translator 你好世界` 测试翻译 Agent

### 3. 后台命令测试
在 AI 对话中要求模型：
- "在后台运行 echo hello 命令"
- "查看后台命令列表"
- "检查后台命令的输出"
- "终止后台命令"
