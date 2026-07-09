# Round 4-6 完善计划：补齐 GUI 最后一公里

## 上下文与现状

经过 Round 1-3 的实施，本项目已具备强大的后端能力：87+ 工具、21 个斜杠命令、37 个核心模块、@file/@symbol/@docs/@url 引用展开（`context_reference.rs`）、CodeGraph（14 个 MCP 工具 + 重构工具）、Skills、Outcomes、Headless 模式、Session 分支后端（`Session::branch()`）、`auto_commit_after_task`、`test_affected`、`rename_symbol`、`extract_function`。

**Round 4 已完成的基建**：
- `gui/src-tauri/src/lib.rs`：已添加 `list_project_files`、`search_symbols`、`branch_session` 三个 Tauri 命令，并在 `generate_handler!` 中注册
- `gui/src-tauri/Cargo.toml`：已添加 `cncoder-codegraph` workspace 依赖
- `gui/src/types/index.ts`：已添加 `parentSessionId?: string`、`SymbolInfo`、`RefCandidate` 接口
- `gui/src/hooks/useSessions.ts`：已添加 `branchSession(id)` 方法
- `gui/src/utils/refAutocomplete.ts`：已实现 `detectAtReference()` + `getTypeCandidates()` 纯函数

**Round 4 待完成**：
- 任务 #210：`refAutocomplete.test.ts` 测试文件（7+ 用例）
- 任务 #211：ChatPanel.tsx 集成 @ 引用补全（状态机 + 输入检测 + 键盘导航 + 弹窗 JSX）
- 任务 #212：SessionHistory.tsx 会话分支 UI（按钮 + 上下文菜单 + 分支图标）
- 任务 #213：测试补强（`useSessions.test.ts` 增 `branchSession` 用例；`lib.rs` 增 `test_branch_session_data_preserves_messages` Rust 测试）
- 任务 #214：版本 0.1.19 → 0.1.20、CHANGELOG、质量门禁、Tauri 打包

## 对照主流 Code Agent 的差距分析

| 能力 | Claude Code | Cursor | Aider | Cline | 本项目 |
|------|------------|--------|-------|-------|--------|
| @file 引用 | ✅ | ✅ | ✅ | ✅ | 后端✅ / GUI❌（Round 4 补齐）|
| @symbol 引用 | ✅ | ✅ | ❌ | ❌ | 后端✅ / GUI❌（Round 4 补齐）|
| 会话分支 | ✅ | ❌ | ❌ | ❌ | 后端✅ / GUI❌（Round 4 补齐）|
| Inline Diff accept/reject | ❌ | ✅ | ✅ | ✅ | 后端✅（stream_diff）/ GUI❌（Round 5）|
| Tool call history replay | ✅ | ❌ | ❌ | ✅ | 后端✅（events 持久化）/ GUI❌（Round 5）|
| i18n 中英文 | ❌ | ✅ | ❌ | ✅ | 仅中文（Round 6）|
| Extended Thinking 控制 | ✅ | ❌ | ❌ | ❌ | 后端❌ / GUI❌（Round 6）|
| 错误恢复可视化 | 部分 | ✅ | ❌ | ✅ | 仅 toast（Round 6）|

## Round 4 详细实施步骤（本轮重点完成）

### 步骤 4.1 — 创建 `gui/src/utils/refAutocomplete.test.ts`（任务 #210）

**文件**：`e:\develop\cncoder\gui\src\utils\refAutocomplete.test.ts`（新建）

参照 `settingsParsers.test.ts` 的 `describe/it/expect` vitest 风格，覆盖以下用例：

1. `detectAtReference("@file:src/main", 14)` 返回 `{ mode: "file", query: "src/main", atPos: 0 }`
2. `detectAtReference("@symbol:foo", 13)` 返回 `{ mode: "symbol", query: "foo", atPos: 0 }`
3. `detectAtReference("@", 1)` 返回 `{ mode: "type", query: "", atPos: 0 }`（空类型选择）
4. `detectAtReference("@fi", 3)` 返回 `{ mode: "type", query: "fi", atPos: 0 }`（部分前缀）
5. `detectAtReference("@docs:自由文本", 12)` 返回 `null`（docs 不触发补全）
6. `detectAtReference("@url:https://x", 14)` 返回 `null`（url 不触发补全）
7. `detectAtReference("联系我 abc@example.com", 22)` 返回 `null`（邮箱 @ 不触发）
8. `detectAtReference("普通文本", 4)` 返回 `null`（无 @ 不触发）
9. `detectAtReference(" 前缀 @file:a", 12)` 返回 `{ mode: "file", query: "a", atPos: 6 }`（行中 @ 前有空格也触发）
10. `detectAtReference("前缀@file:a", 10)` 返回 `null`（@ 前非空白不触发，避免误判变量名 `foo@bar`）
11. `getTypeCandidates("")` 返回 4 项
12. `getTypeCandidates("fi")` 返回仅 `file` 项
13. `getTypeCandidates("xyz")` 返回空数组

### 步骤 4.2 — ChatPanel.tsx 集成 @ 引用补全（任务 #211）

**文件**：`e:\develop\cncoder\gui\src\components\ChatPanel.tsx`（修改）

**4.2.1 顶部导入**：
```typescript
import { detectAtReference, getTypeCandidates } from "../utils/refAutocomplete";
import type { SymbolInfo, RefCandidate } from "../types";
```

**4.2.2 新增状态**（在 line 222 `slashIndex` 之后）：
```typescript
const [refOpen, setRefOpen] = useState(false);
const [refMode, setRefMode] = useState<"type" | "file" | "symbol" | null>(null);
const [refIndex, setRefIndex] = useState(0);
const [refCandidates, setRefCandidates] = useState<RefCandidate[]>([]);
const projectFilesRef = useRef<RefCandidate[] | null>(null);  // 缓存 list_project_files 结果
```

**4.2.3 修改 `handleInputChange`**（line 484）：在斜杠命令分支 `else { setSlashOpen(false); }` 之后插入 @ 引用检测分支。逻辑：
- 调用 `detectAtReference(value, e.target.selectionStart)` 
- 若返回 `null`：`setRefOpen(false)`
- 若 `mode === "type"`：用 `getTypeCandidates(query)` 生成候选项，`setRefOpen(true)`
- 若 `mode === "file"`：异步调用 `invoke<{path,name}[]>("list_project_files")`（首次加载缓存到 `projectFilesRef.current`），按 `query` 过滤 `path` 字段，前 50 项映射为 `{ label: name, detail: path, insertText: "@file:" + path + " " }`
- 若 `mode === "symbol"`：异步调用 `invoke<SymbolInfo[]>("search_symbols", { query })`，映射为 `{ label: name, detail: kind + " · " + filePath + ":" + startLine, insertText: "@symbol:" + qualifiedName + " " }`
- 每次更新候选项时重置 `refIndex=0`

**4.2.4 修改 `handleKeyDown`**（line 408）：在斜杠命令键盘导航分支之前插入 @ 引用键盘导航分支。优先级：@ 引用 > 斜杠命令。处理 ArrowUp/ArrowDown/Tab/Enter/Escape，行为与斜杠命令一致（调用 `insertRefCandidate`）。

**4.2.5 新增 `insertRefCandidate` 函数**：
```typescript
const insertRefCandidate = (candidate: RefCandidate) => {
  const detection = detectAtReference(input, textareaRef.current?.selectionStart ?? input.length);
  if (!detection) return;
  const before = input.slice(0, detection.atPos);
  const after = input.slice(textareaRef.current?.selectionStart ?? input.length);
  const next = before + candidate.insertText + after;
  setInput(next);
  setRefOpen(false);
  // 光标移到插入文本之后
  requestAnimationFrame(() => {
    if (textareaRef.current) {
      const pos = before.length + candidate.insertText.length;
      textareaRef.current.selectionStart = pos;
      textareaRef.current.selectionEnd = pos;
      textareaRef.current.focus();
    }
  });
};
```

**4.2.6 新增弹窗 JSX**（在斜杠弹窗 `<div>` 之后，`<textarea>` 之前）：
- 样式参照斜杠弹窗（`absolute bottom-full left-0 right-0 mb-1 max-h-48 overflow-auto bg-surface border border-border rounded shadow-lg z-50`）
- `role="listbox"`、`aria-label="@ 引用候选"`
- 每项 `role="option"`、`aria-selected={i === refIndex}`
- `onMouseEnter={() => setRefIndex(i)}`、`onMouseDown={(e) => { e.preventDefault(); insertRefCandidate(c); }}`
- 显示 `label`（粗体）+ `detail`（淡色截断）

**4.2.7 关闭联动**：当 `slashOpen` 打开时强制 `setRefOpen(false)`，反之亦然（互斥）。

### 步骤 4.3 — SessionHistory.tsx 会话分支 UI（任务 #212）

**文件**：`e:\develop\cncoder\gui\src\components\SessionHistory.tsx`（修改）

**4.3.1 图标导入**（line 3-15）：追加 `FiGitBranch`。

**4.3.2 解构 `branchSession`**（line 177-188）：在 `exportSession` 后追加 `branchSession`。

**4.3.3 新增 `handleBranch` 函数**（在 `handleExport` 之后）：
```typescript
const handleBranch = async (session: SessionMetadata) => {
  if (session.status === "active" || session.status === "running") {
    setBranchError("运行中的会话无法分支，请先停止 Agent");
    return;
  }
  const newId = await branchSession(session.id);
  if (newId) {
    // 自动加载新分支详情
    const detail = await getSession(newId);
    if (detail) onSelectSession(detail);
  }
};
```

**4.3.4 新增 `branchError` 状态**：`const [branchError, setBranchError] = useState<string | null>(null);`，在 ConfirmDialog 之后渲染简短错误提示（3 秒后自动清除，用 `useEffect`）。

**4.3.5 按钮行追加"分支"按钮**（line 492-523 区域）：在"导出"与"删除"之间插入：
```tsx
<button
  onClick={(e) => { e.stopPropagation(); handleBranch(session); }}
  className="flex items-center gap-1 text-xs text-text-secondary hover:text-text transition-colors"
  title="从此会话创建分支"
  aria-label={`分支会话 ${session.title || "未命名会话"}`}
>
  <FiGitBranch className="w-3 h-3" />
  分支
</button>
```

**4.3.6 右键菜单追加"从此点分支"**（line 670-680 区域）：在"导出会话"与分隔线之间插入：
```tsx
<button
  onClick={() => { handleBranch(contextMenu.session); setContextMenu(null); }}
  className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-text hover:bg-surface-hover transition-colors"
>
  <FiGitBranch className="w-3 h-3" />
  从此点分支
</button>
```

**4.3.7 分支会话视觉标识**：在会话列表项标题旁，若 `session.parentSessionId` 存在，渲染小号 `<FiGitBranch className="w-3 h-3 text-accent" />` 图标 + `title="分支自 {parentSessionId.slice(0,8)}"`。

### 步骤 4.4 — 测试补强（任务 #213）

**4.4.1 `gui/src/hooks/useSessions.test.ts`**：在现有 `mockSessions` 中给 `session-1` 添加 `parentSessionId: undefined`（覆盖新字段）。新增测试用例：
- `branchSession 调用 invoke(branch_session) 并返回新 ID`：mock `branch_session` 返回 `"new-id"`，调用 `result.current.branchSession("session-1")`，断言返回值 === `"new-id"`，并触发 `loadSessions` 二次调用。
- `branchSession 失败时返回 null`：mock 抛错，断言返回 `null`。

**4.4.2 `gui/src-tauri/src/lib.rs`**：在 `session_field_tests` 模块末尾追加：
```rust
#[tokio::test]
async fn test_branch_session_data_preserves_messages() {
    // 1. 构造源 SessionData，含 3 条 messages 与 parent_session_id=None
    // 2. 调用 SessionStore::save_data(&source)
    // 3. 复用 branch_session 命令的核心逻辑（或直接调用 Session::branch 等价路径）
    // 4. 断言新 id != 源 id，parent_session_id == 源 id，messages 长度 == 3
}
```
若 `branch_session` 命令逻辑不便直接单元测试，则提取一个 `pub(crate) fn branch_session_data(source: &SessionData) -> SessionData` 辅助函数供命令调用，并对该函数写测试。

### 步骤 4.5 — 版本统一与质量门禁（任务 #214）

**4.5.1 版本号 0.1.19 → 0.1.20**，统一更新以下文件：
- `Cargo.toml`（workspace 根，line 5 注释 + `[workspace.package]` version）
- `crates/cncoder-core/Cargo.toml`
- `crates/cncoder-models/Cargo.toml`
- `crates/cncoder-tools/Cargo.toml`
- `crates/cncoder-sandbox/Cargo.toml`
- `crates/cncoder-codegraph/Cargo.toml`
- `crates/cncoder-plugins/Cargo.toml`
- `crates/cncoder-cli/Cargo.toml`
- `crates/cncoder-tui/Cargo.toml`
- `crates/cncoder-mcp/Cargo.toml`
- `crates/cncoder-server/Cargo.toml`
- `gui/src-tauri/Cargo.toml`
- `gui/package.json`
- `gui/src-tauri/tauri.conf.json`

> 实施前用 `Grep "0.1.19"` 全仓扫描确认无遗漏；GUI 是否还有其他配置文件需核对。

**4.5.2 CHANGELOG.md**：追加 0.1.20 段落：
```
## [0.1.20] - 2026-07-07
### Added
- GUI: @file / @symbol 引用补全弹窗（ChatPanel textarea 内触发，支持键盘导航）
- GUI: 会话分支功能（SessionHistory 按钮与右键菜单，分支会话显示分支图标）
- Tauri 命令: list_project_files / search_symbols / branch_session
- 测试: refAutocomplete.test.ts (13 用例) / useSessions.test.ts branchSession 用例 / Rust test_branch_session_data_preserves_messages
```

**4.5.3 质量门禁**（按顺序）：
1. `cd gui && npx tsc --noEmit` — TypeScript 零错误
2. `cd gui && npx vitest run` — 前端测试全通过（含新增用例）
3. `cargo clippy --workspace --all-targets -- -D warnings` — Rust 零警告
4. `cargo test --workspace` — Rust 测试全通过
5. `cd gui && npm run build` — Vite 构建成功
6. `cargo build --release -p cncoder-gui` — Tauri 后端 release 构建成功
7. `cd gui && npm run tauri build` — 生成 MSI + NSIS 安装包

**4.5.4 Git 提交**：commit message `feat(gui): @file/@symbol 引用补全 + 会话分支 UI (Round 4)`，遵循仓库现有提交风格。

## Round 5 方向性规划（Round 4 完成后展开细化）

### 5.1 — Inline Diff accept/reject
- **后端现状**：`agent.rs` 已通过 `stream_diff` 事件推送 diff 预览，`post_edit.rs` 生成 unified diff。
- **GUI 缺口**：ChatPanel 收到 `diff_preview` 事件后仅显示文本，无 accept/reject 按钮。
- **实施方向**：
  - 新组件 `DiffViewer.tsx`：渲染 unified diff（左侧原文 / 右侧新文，增删行着色），底部 Accept / Reject 按钮
  - 新 Tauri 命令 `apply_diff_patch(path, diff)` 与 `revert_diff_patch(path, diff)`
  - ChatPanel 在收到 `diff_preview` 事件时插入 `<DiffViewer>`，Accept 调用 apply，Reject 调用 revert
- **依赖**：react-diff-viewer-continued 或自研简化版（避免重依赖）

### 5.2 — Tool call history replay
- **后端现状**：`SessionData.events` 已持久化全部 AgentStreamEvent（含 tool_call/tool_result）。
- **GUI 缺口**：恢复历史会话时仅显示消息文本，不重放工具调用过程。
- **实施方向**：
  - `useAgent` hook 新增 `replayEvents(events: AgentStreamEvent[])` 方法，按时间戳顺序逐条触发状态更新（可配速度：实时/2x/跳过）
  - ChatPanel 工具栏新增"回放"按钮，调用 `replayEvents`
  - 进度条显示回放进度（current/max）

## Round 6 方向性规划（Round 5 完成后展开细化）

### 6.1 — i18n 中英文切换
- 引入 `react-i18next`，提取所有中文字符串到 `gui/src/locales/zh-CN.json` 与 `en-US.json`
- Settings 页新增语言切换下拉，持久化到 `AppConfig.language`
- 影响：所有组件文案、toast 消息、placeholder、aria-label

### 6.2 — Extended Thinking 控制
- **后端缺口**：`AgentLoopConfig` 需新增 `extended_thinking: bool` 与 `thinking_budget: u32`
- **Provider 适配**：Claude / DeepSeek 等支持 thinking 的模型在请求体中注入 `thinking: { type: "enabled", budget_tokens: N }`
- **GUI**：Settings 新增"扩展思考"开关 + 预算滑块；ChatPanel 在 thinking 事件时显示折叠的"思考过程"区块

### 6.3 — 错误恢复可视化
- **现状**：错误仅 toast 提示，用户无法重试或查看详情
- **实施方向**：
  - 错误事件持久化到 `SessionData.errors: Vec<ErrorRecord>`
  - ChatPanel 错误消息卡片新增"重试"/"查看详情"按钮
  - 详情面板显示错误堆栈、相关工具调用、建议修复方案（基于错误类型映射）

## 假设与决策

1. **不复用旧 plan 文件**：之前的 `.trae/documents/round4-6-improvement-plan.md` 已不存在（Glob 确认），本文件为权威 plan。
2. **@ 引用与斜杠命令互斥**：同一时刻只允许一个弹窗打开，避免 UI 混乱。
3. **`branch_session` 命令逻辑可提取**：为支持单元测试，将命令核心逻辑提取为 `pub(crate) fn branch_session_data(source: &SessionData) -> SessionData`，命令本身仅做 I/O 与错误转换。
4. **CodeGraph 未初始化时静默降级**：`search_symbols` 在 `is_initialized == false` 时返回空数组（已实现），前端不报错。
5. **版本号统一**：通过 Grep 全仓扫描确保 0.1.19 全部替换为 0.1.20，避免 MSI 打包失败（0.1.19-alpha 教训）。
6. **测试覆盖目标**：vitest 用例数 ≥ 107（现有 94 + 新增 13），Rust workspace 测试数 ≥ 1371（现有 1370 + 新增 1）。
7. **Round 5-6 为方向性规划**：Round 4 完成后再细化 Round 5 plan，避免过度规划。

## 验证步骤

### Round 4 完成后验收清单
- [ ] `npx tsc --noEmit` 零错误
- [ ] `npx vitest run` 全通过，用例数 ≥ 107
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` 零警告
- [ ] `cargo test --workspace` 全通过，测试数 ≥ 1371
- [ ] `npm run build` 成功
- [ ] `cargo build --release -p cncoder-gui` 成功
- [ ] `npm run tauri build` 生成 MSI + NSIS
- [ ] 手动验证：在 ChatPanel 输入 `@file:` 弹出文件候选；`@symbol:foo` 弹出符号候选；`@` 弹出类型选择
- [ ] 手动验证：SessionHistory 右键会话出现"从此点分支"，点击后生成新会话且列表显示分支图标
- [ ] 手动验证：分支会话恢复后消息历史与源会话一致
- [ ] Git 工作树干净，提交包含所有改动
- [ ] 版本号全仓统一为 0.1.20
