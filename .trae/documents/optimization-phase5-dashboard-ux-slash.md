# 综合优化 v2 阶段五：Dashboard 真实数据 + UX 反馈与无障碍 + 统一斜杠命令源

## 1. Summary（摘要）

本轮聚焦用户可感知的三大短板：

1. **Dashboard 数据失真**：`get_dashboard_stats` 中 Token/成本全部返回 0，影响用户对产品活跃度和预算的感知。
2. **前端错误反馈与无障碍不完整**：部分面板仍用原生 `confirm()`、异步失败静默吞掉、`aria-label` 缺失、思考态缺少 skeleton。
3. **斜杠命令双轨制不一致**：CLI 在 `main.rs` 内联处理的 `/clear`、`/save`、`/export` 等命令未进入 `slash_commands.rs` 枚举，导致 GUI 自动补全列表不完整。

本轮将补齐以上三点，并完成版本 bump（0.1.15-alpha → 0.1.16）、三绿验证、Git 提交与 Tauri 安装包构建。

## 2. Current State Analysis（现状分析）

### 2.1 Dashboard 假数据
- **文件**：`gui/src-tauri/src/lib.rs:3499-3517`
- **问题**：`DashboardStats` 的 `token_usage` 与 `cost` 字段硬编码为 0，comments 已说明"Token/成本数据暂未持久化，返回零值"。
- **可行方案**：会话消息中每条模型回复都包含 token 统计（`usage` 字段），`session_store` 中的会话已持久化。可以从最近 30 天的会话消息累计 `input_tokens` / `output_tokens`，并按模型分组；成本用固定单价估算（输入 ¥0.015/1K tokens、输出 ¥0.06/1K tokens，可覆盖常见国产模型近似值）。

### 2.2 UX 错误反馈与无障碍
- **文件**：`gui/src/components/DiffViewer.tsx:95,118`
  - 仍用 `confirm()` 做回滚确认，应替换为 `ConfirmDialog`。
- **文件**：`gui/src/components/MemoryPanel.tsx:124`
  - 删除记忆仍用 `confirm()`，应替换为 `ConfirmDialog`。
- **文件**：`gui/src/components/SearchPanel.tsx:85-89`
  - 搜索失败仅 `console.error`，应 toast 报错并展示空状态提示。
- **文件**：`gui/src/components/GitPanel.tsx:69`、`MemoryPanel.tsx:58`、`TaskTreeView.tsx:148`
  - 后端失败被 `.catch(() => [])` 静默吞掉，应 toast 错误。
- **文件**：`gui/src/components/ChatPanel.tsx:886-892`
  - "思考中..." 纯文本，应使用带 `aria-live` 的 spinner/skeleton。
- **全局**：除 `Settings.tsx` 外，关键按钮普遍缺少 `aria-label`/`role`。

### 2.3 斜杠命令双轨不一致
- **文件**：`crates/cncoder-core/src/slash_commands.rs`
  - 枚举仅 16 个 prompt/workflow/mode 命令。
- **文件**：`crates/cncoder-cli/src/main.rs`
  - 内联处理 `/clear`、`/save`、`/export` 等 REPL 操作命令，未进入 `SlashCommand`。
- **影响**：GUI 通过 `slash_commands_list` 调 `list_commands_with_category()`，用户看不到 `/clear` 等命令。
- **方案**：在 `slash_commands.rs` 新增 `Clear`、`Save`、`Export` 三个枚举变体（category 为 `utility`），并在 `build_prompt` 中返回明确提示；CLI `handle_slash_command` 中将这些命令的解析改走 `SlashCommand::parse`，提示构建复用 `build_prompt`。

## 3. Proposed Changes（变更计划）

### 3.1 Dashboard 真实数据接入

#### 3.1.1 新增 `compute_token_cost` 辅助函数
- **文件**：`gui/src-tauri/src/lib.rs`（在 `get_dashboard_stats` 附近）
- **内容**：
  ```rust
  fn estimate_cost(input_tokens: u64, output_tokens: u64) -> f64 {
      // 近似单价：输入 0.015 CNY / 1K tokens，输出 0.06 CNY / 1K tokens
      (input_tokens as f64) * 0.000015 + (output_tokens as f64) * 0.00006
  }
  ```

#### 3.1.2 改造 `get_dashboard_stats`
- **文件**：`gui/src-tauri/src/lib.rs:3452-3518`
- **What**：
  - 加载所有会话元数据后，遍历每个会话，读取完整 `SessionData`。
  - 从 `messages` 中汇总每条 assistant/tool 消息携带的 `usage.input_tokens` / `usage.output_tokens`（字段路径以实际 `ModelChatMessage` 为准；若消息结构未暴露 usage，则改从会话级 `token_usage` 字段读取，如不存在则跳过）。
  - 按 `created_at` 判断 today / week / month；按 `model` 字段分组。
  - 将 `tasks` 和 `recent_activities` 中的 `tokens_used` 填为该会话实际累计值。
- **How**：
  - 引入 `chrono::Duration` 计算 today/week/month 边界。
  - 聚合逻辑完成后，调用 `estimate_cost` 生成 `CostEstimate`。
  - 保留 budget 字段为 `None`（预算配置后续版本支持）。
- **Fallback**：若读取单个会话失败，记录 warn 并跳过，不中断整体统计。

#### 3.1.3 新增 `ModelChatMessage` usage 访问
- **文件**：`crates/cncoder-models/src/chat.rs` 或 `crates/cncoder-core/src/session.rs`
- **What**：若当前消息结构未将 `usage` 序列化到 `SessionData.messages`，需确认序列化字段。若缺失，在反序列化时增加 `usage: Option<TokenUsage>` 字段，并在保存时写入。
- **验证**：通过读取一个已有会话的 JSON 文件确认字段存在性；若不存在，优先在保存路径补齐（影响 `send_message` 中保存 assistant 完成消息的位置）。

### 3.2 UX 错误反馈与无障碍

#### 3.2.1 替换剩余原生 `confirm()`
- **DiffViewer.tsx**
  - 引入 `ConfirmDialog`。
  - 新增状态：`confirmAction: { type: 'rewind'; checkpointId: string } | { type: 'rewindLast' } | null`。
  - `handleRewind` / `handleRewindLast` 改为设置 `confirmAction`。
  - `executeConfirmedAction` switch 后调用原 invoke。
- **MemoryPanel.tsx**
  - 删除记忆前使用 `ConfirmDialog`。
  - 新增 `confirmAction: { type: 'delete'; id: string; content: string } | null`。

#### 3.2.2 SearchPanel 错误提示
- **文件**：`gui/src/components/SearchPanel.tsx:85-89`
- **What**：catch 分支调用 `toast('error', String(e))`，并在结果区展示"搜索失败，请重试"空状态。

#### 3.2.3 静默 catch 改为 toast
- **文件**：`gui/src/components/GitPanel.tsx:69`、`MemoryPanel.tsx:58`、`TaskTreeView.tsx:148`
- **What**：将 `.catch(() => setX([]))` 改为 `.catch((e) => { toast('error', ...); setX([]); })`。

#### 3.2.4 ChatPanel 思考态 skeleton
- **文件**：`gui/src/components/ChatPanel.tsx:886-892`
- **What**：将纯文本 "思考中..." 替换为带 `role="status"`、`aria-live="polite"` 的 spinner + 文本；spinner 使用 Tailwind animate-spin 圆环。

#### 3.2.5 关键按钮补 `aria-label`
- **文件**：`gui/src/components/ChatPanel.tsx`、`GitPanel.tsx`、`MemoryPanel.tsx`、`TaskTreeView.tsx`、`SearchPanel.tsx`、`Editor.tsx`
- **What**：为无文本图标按钮、文件操作按钮、发送按钮等添加 `aria-label`；为 tabs / listbox 添加 `role`。
- **范围**：至少覆盖 20+ 个关键交互点。

### 3.3 统一斜杠命令源

#### 3.3.1 扩展 `SlashCommand` 枚举
- **文件**：`crates/cncoder-core/src/slash_commands.rs:25-60`
- **新增变体**：
  ```rust
  /// 清空当前会话上下文
  Clear,
  /// 立即保存当前会话
  Save,
  /// 导出当前会话（默认 Markdown，--json 导出 JSON）
  Export,
  ```
- **解析规则**：
  - `clear` | `cls` | `reset` → `Clear`
  - `save` | `persist` → `Save`
  - `export` | `dump` → `Export`

#### 3.3.2 更新枚举方法
- **文件**：`crates/cncoder-core/src/slash_commands.rs:101-167`
- **What**：
  - `name()` 新增分支。
  - `description()` 新增分支。
  - `builtin_commands()` 加入三个新命令。
  - `list_commands()` 和 `list_commands_with_category()` 中 `category` 新增 `utility` 分支。

#### 3.3.3 新增提示模板
- **文件**：`crates/cncoder-core/src/slash_commands.rs:197-219`
- **What**：在 `build_prompt` match 中新增三个分支：
  - `Clear` → 提示用户"当前会话上下文已清空，可继续输入新问题"。
  - `Save` → 提示"请立即保存当前会话状态到持久化存储"。
  - `Export` → 提示"请将当前会话导出为 Markdown 或 JSON 格式"。

#### 3.3.4 CLI 复用 `SlashCommand`
- **文件**：`crates/cncoder-cli/src/main.rs`
- **What**：
  - `/clear`、`/save`、`/export` 分支不再直接字符串匹配，而是先尝试 `SlashCommand::parse(input)`。
  - 如果是 `Clear` / `Save` / `Export`，执行对应 REPL 操作。
  - `/help` 文本更新为引用 `SlashCommand::builtin_commands()` 动态生成，避免遗漏。

#### 3.3.5 GUI 自动补全同步
- **文件**：`gui/src/components/ChatPanel.tsx`
- **What**：无需额外修改，`slash_commands_list` 已调用 `list_commands_with_category()`，扩展枚举后自动可见。
- **补充**：为 `utility` 类别增加色标（灰色/secondary）。

## 4. Assumptions & Decisions（假设与决策）

1. **成本估算采用固定近似单价**：不引入模型配置价格表，避免本轮范围膨胀。单价取国产模型常见中间值，后续可配置化。
2. **Dashboard 统计基于会话持久化数据**：不新增独立埋点表，复用现有 `session_store`。若某条消息无 usage 字段，则按 0 统计。
3. **不拆分巨型文件**：`main.rs` / `lib.rs` / `executor.rs` 拆分纯重构风险高、回归测试代价大，留作后续独立专题。
4. **不处理 Fork 子代理隔离**：已知为框架阶段降级，本轮不碰。
5. **无障碍改进聚焦关键交互**：优先修复 `confirm()` 替换、错误 toast、思考态反馈、图标按钮 aria-label；不强制要求 100% 覆盖。
6. **版本 bump 到 0.1.16**：统一更新 13 个文件 + CHANGELOG。

## 5. Verification Steps（验证步骤）

### 5.1 单元/集成验证
1. `cargo clippy --workspace --all-targets -- -D warnings` → 0 警告
2. `cargo test --workspace` → 全部通过
3. `cd gui && npx tsc --noEmit` → 0 错误

### 5.2 功能验证
4. 启动 GUI dev 模式，打开 Dashboard，确认 Token/成本卡片显示非零真实累计值。
5. 在 ChatPanel 输入 `/clear`、`/save`、`/export`，确认自动补全列表出现 utility 类别命令。
6. 在 DiffViewer 点击"回滚"，确认弹出 `ConfirmDialog` 而非原生 `confirm()`。
7. 在 SearchPanel 输入非法正则触发搜索失败，确认出现 toast 错误提示。
8. 触发一次模型回复，确认"思考中..."为 spinner + 文本且带有 `aria-live`。

### 5.3 收尾
9. 版本号统一检查：9 个 `Cargo.toml` + `package.json` + `tauri.conf.json` + `README.md` → `0.1.16`。
10. 更新 `CHANGELOG.md` 新增 0.1.16 条目。
11. Git 提交：`feat: 综合优化v2阶段五-Dashboard真实数据+UX反馈+统一斜杠命令 (0.1.16)`
12. Tauri 构建：`cd gui && npm run tauri build`，生成 MSI + NSIS 安装包。
13. 报告安装包路径与 SHA256（可选）。

## 6. Task Breakdown

| ID | 任务 | 状态 | 负责人 |
|----|------|------|--------|
| 1 | Dashboard 真实数据：`get_dashboard_stats` 改造 + `estimate_cost` | pending | - |
| 2 | UX：`DiffViewer` / `MemoryPanel` `confirm()` → `ConfirmDialog` | pending | - |
| 3 | UX：`SearchPanel` / `GitPanel` / `MemoryPanel` / `TaskTreeView` 静默 catch → toast | pending | - |
| 4 | UX：`ChatPanel` 思考态 skeleton + 关键按钮 aria-label | pending | - |
| 5 | 统一斜杠命令：扩展 `SlashCommand` + CLI 复用 + GUI 色标 | pending | - |
| 6 | 三绿验证（clippy / test / tsc） | pending | - |
| 7 | 版本 bump 0.1.15-alpha → 0.1.16 + CHANGELOG | pending | - |
| 8 | Git 提交 + Tauri 构建安装包 | pending | - |
