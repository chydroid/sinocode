# 收尾计划：Fork 测试验证 + 前端测试覆盖 + SessionHistory 字段补齐 + v0.1.17 发布

## Summary

承接上一会话已批准并部分实施的 `subagent-fork-test-coverage-plan.md`。Fork 进程隔离的核心实现（provider_factory.rs / subagent_worker.rs / process_tree 扩展 / run_agent_loop_fork）已完成，但测试尚未验证。本计划聚焦剩余 9 项任务：测试验证、前端纯函数抽取与覆盖提升、SessionHistory 字段映射、版本 bump 至 0.1.17、文档更新、Tauri 打包与 Gitee 推送。

## Current State Analysis（基于 Phase 1 探查结果）

### 已完成（上一会话）
- **Task #151 (0A)** `crates/cncoder-cli/src/provider_factory.rs` 已创建，导出 `BuiltRuntime` / `build_provider_and_executor` / `load_config`
- **Task #154 (1A-1)** `crates/cncoder-tools/src/process_tree.rs` 已加 `stdin()` / `terminate_tree()`
- **Task #155 (1A-2)** `crates/cncoder-cli/src/subagent_worker.rs` 已创建；`main.rs` 已加 `SubagentWorker` 隐藏子命令
- **Task #156 (1A-3)** `crates/cncoder-core/src/subagent.rs` 已加 `worker_command` 字段 + `with_worker_command` builder + `run_agent_loop_fork` 实现（L695-823）

### 待验证
- **Task #157 (1A-4)** `crates/cncoder-core/tests/subagent_fork_test.rs` 已写 5 用例并修复 3 个失败断言，**尚未重跑验证**

### 探查确认的当前状态
- 前端 `setup.ts` 仅 1 行 `import "@testing-library/jest-dom/vitest";`（无 mock 基建）
- 前端共 **8 个测试**（a11y.test.ts 5 个 + Toast.test.tsx 3 个），目标 ≥30，需新增 ≥22 个
- 7 个纯函数未导出，可抽取：
  - SessionHistory.tsx: `formatDate` (L29), `extractUsedModel` (L44)
  - ChatPanel.tsx: `ChatDisplayItem` 类型 (L47-53) + `getItemId` (L64) + `displayItemsFromMessages` (L72) + `rebuildDisplayItemsFromEvents` (L80) + `appendEvents` (L178)
  - Settings.tsx: `parseOutputStyle` (L114)
- `get_session` 在 `gui/src-tauri/src/lib.rs:2233-2363`，messages 映射在 L2244-2256，**缺 timestamp/model/tokensUsed**
- `SessionData` 有 `model: Option<String>` (L91) 和 `updated_at: DateTime<Utc>` (L67)
- `ChatMessage` **无原生** timestamp/model/tokens_used 字段 → 必须从 SessionData 派生
- 前端 `SessionMessage` 类型（gui/src/types/index.ts:156-163）：`{role, content, timestamp: string, model: string|null, tokensUsed: number|null, toolCalls}` — **不含** toolCallId/name（后端当前发了但前端忽略）
- 11 个文件版本号统一为 0.1.16；根 Cargo.toml 仅注释 `# 版本: 0.1.16`，无 `[package]` section

## Proposed Changes

### 阶段 1：Fork 测试验证（Task #157）

**文件**：`e:\develop\cncoder\crates\cncoder-core\tests\subagent_fork_test.rs`

**操作**：执行 `cargo test -p cncoder-core --test subagent_fork_test -- --nocapture`，确认 5 个用例全部通过：
- `test_subagent_config_serde_roundtrip`
- `test_with_worker_command_injection`
- `test_fork_worker_not_found`（已修复：断言 `!sr.success` + error 含 "启动"/"失败"/"subagent-worker"）
- `test_inline_mode_unaffected_by_worker_command`（已修复：立即 `cancel.cancel()` 避免 60s 等待）
- `test_fork_cancellation_propagates`（已修复：接受 Ok(失败) 或 Err，断言 elapsed < 10s）

**通过后**：TaskUpdate #157 → completed。若失败：根据错误信息修复（不重新设计）。

### 阶段 2：前端纯函数抽取（Task #152 / 0B）

#### 2.1 新建 `gui/src/utils/chatTransformers.ts`
- 迁移 `ChatDisplayItem` 类型（ChatPanel.tsx L47-53）
- 迁移 4 个纯函数：`getItemId` / `displayItemsFromMessages` / `rebuildDisplayItemsFromEvents` / `appendEvents`
- 全部 `export`，**保持函数体原样**（仅去掉组件内的 inline 定义）
- 必要时 import `SessionMessage` from `../types` 和 `AgentStreamEvent` from `../types`

#### 2.2 新建 `gui/src/utils/settingsParsers.ts`
- 迁移 `parseOutputStyle`（Settings.tsx L114-126），`export`

#### 2.3 修改 `gui/src/components/SessionHistory.tsx`
- `formatDate` / `extractUsedModel` 加 `export` 关键字（不迁移文件，仅导出以便测试）
- 改为从 `../utils/chatTransformers` import（无 — 这两个函数留在 SessionHistory.tsx，仅 export）

#### 2.4 修改 `gui/src/components/ChatPanel.tsx`
- 删除 5 处内联定义（类型 + 4 函数）
- 改为 `import { ChatDisplayItem, getItemId, displayItemsFromMessages, rebuildDisplayItemsFromEvents, appendEvents } from "../utils/chatTransformers"`
- 行为不变（仅文件位置变更）

#### 2.5 修改 `gui/src/components/Settings.tsx`
- 删除 `parseOutputStyle` 内联定义
- 改为 `import { parseOutputStyle } from "../utils/settingsParsers"`

**验证**：`npx tsc --noEmit` 无错误

### 阶段 3：后端 map_session_messages 抽取 + 字段补齐（Task #153 / 0C + Task #160 / 1C）

**文件**：`e:\develop\cncoder\gui\src-tauri\src\lib.rs`

**操作**：
1. 在 `lib.rs` 顶部（适当位置，建议靠近其他 helper 函数）新增：
   ```rust
   /// 将 SessionData 的 messages 映射为前端 SessionMessage JSON 数组。
   ///
   /// 补齐前端 `SessionMessage` 类型声明的 timestamp/model/tokensUsed 字段。
   /// ChatMessage 无原生 timestamp/model/tokens_used，故从 SessionData 派生：
   /// - timestamp: 使用 data.updated_at（会话最后更新时间，所有消息共享）
   /// - model: 使用 data.model（会话最近一次推理使用的模型）
   /// - tokensUsed: null（无 per-message token 统计，前端按需后续计算）
   fn map_session_messages(data: &SessionData) -> Vec<serde_json::Value> {
       let timestamp = data.updated_at.to_rfc3339();
       let model = data.model.clone();
       data.messages.iter().map(|msg| {
           serde_json::json!({
               "role": msg.role,
               "content": msg.content,
               "toolCalls": msg.tool_calls,
               "toolCallId": msg.tool_call_id,
               "name": msg.name,
               "timestamp": timestamp,
               "model": model,
               "tokensUsed": serde_json::Value::Null,
           })
       }).collect()
   }
   ```
   注意：保留 `toolCallId` / `name` 字段以维持向后兼容（前端忽略但无害）。

2. 修改 `get_session` (L2244-2256)：用 `let messages = map_session_messages(&data);` 替换内联 `.map()` 链。

3. 在 `lib.rs` 末尾加 `#[cfg(test)] mod tests` 验证三字段：
   ```rust
   #[cfg(test)]
   mod session_field_tests {
       use super::*;
       use crate::session_store::SessionData;
       use chrono::Utc;
       use cncoder_models::types::ChatMessage;

       fn make_test_data() -> SessionData {
           // 构造最小 SessionData，包含 1 条 user 消息
           // ...
       }

       #[test]
       fn test_map_session_messages_includes_timestamp() { /* assert timestamp 非空 */ }
       #[test]
       fn test_map_session_messages_includes_model() { /* assert model 字段存在 */ }
       #[test]
       fn test_map_session_messages_tokens_used_null() { /* assert tokensUsed null */ }
   }
   ```
   若 `SessionData` 字段过多不便构造，可用 `Default::default()` 然后仅设置 messages/updated_at/model。

**验证**：`cargo test -p cncoder-gui session_field_tests -- --nocapture`

### 阶段 4：强化 setup.ts mock 基建（Task #158 / 1B-1）

**文件**：`e:\develop\cncoder\gui\src\test\setup.ts`

**操作**：从 1 行扩展为完整 mock 基建：
```ts
import "@testing-library/jest-dom/vitest";
import { vi } from "vitest";

// Mock @tauri-apps/api/core 的 invoke，默认返回 undefined
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn().mockResolvedValue(undefined),
}));

// Mock @tauri-apps/api/event 的 listen，返回 unlisten 函数
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => Promise.resolve()),
  emit: vi.fn().mockResolvedValue(undefined),
}));

// 全局 helper：在测试中重置 invoke mock 并指定返回值
export const mockInvoke = (handler: (cmd: string, args?: unknown) => unknown) => {
  const { invoke } = require("@tauri-apps/api/core");
  (invoke as ReturnType<typeof vi.fn>).mockImplementation(handler);
};

// 渲染包装器：注入最小 Provider 值（若被测组件依赖 Context）
export const renderWithProviders = (ui: React.ReactElement) => {
  return render(ui);
};
```

**注意**：
- 不 mock `react-virtuoso`（仅在用到 Virtuosa 的组件测试时局部 mock）
- 不 mock 整个 `@tauri-apps/api`，仅 mock 实际被调用的子模块

### 阶段 5：新增 4 个测试文件（Task #159 / 1B-2）

目标：从 8 个测试提升至 ≥30 个，新增 ≥22 个。

#### 5.1 `gui/src/utils/chatTransformers.test.ts`（≥10 用例）
覆盖：
1. `displayItemsFromMessages([])` → 空数组
2. `displayItemsFromMessages` 单条 user 消息 → 1 个 user item
3. `displayItemsFromMessages` 单条 assistant 消息 → 1 个 assistant item
4. `displayItemsFromMessages` 含 toolCalls → tool_call item 正确配对
5. `rebuildDisplayItemsFromEvents([])` → 空数组
6. `rebuildDisplayItemsFromEvents` 含 `inference_complete` → assistant item
7. `rebuildDisplayItemsFromEvents` 含 `tool_call` → tool_call item
8. `rebuildDisplayItemsFromEvents` 含 `tool_result` success → 配对 approval
9. `rebuildDisplayItemsFromEvents` 含 `error` → error item
10. `appendEvents` 增量追加：初始 items + 新事件 → 正确合并
11. `appendEvents` toolCallIndex 稳定性：相同 call_id 不重复
12. `getItemId` 返回稳定 ID（同 item 同 index → 同 ID）

#### 5.2 `gui/src/utils/settingsParsers.test.ts`（≥6 用例）
覆盖：
1. 空串 → Default
2. "Default ..." → Default dropdown
3. "Explanatory ..." → Explanatory dropdown
4. "Learning ..." → Learning dropdown
5. `Custom { instructions: "..." }` → Custom dropdown + customText
6. 无法识别的串 → 回退为 Custom，原文进 customText

#### 5.3 `gui/src/components/SessionHistory.test.tsx`（≥6 用例）
覆盖：
1. `formatDate` 有效 ISO → 友好字符串
2. `formatDate` 无效输入 → fallback 字符串
3. `extractUsedModel` events 含 inference_complete → 返回 model 名
4. `extractUsedModel` events 为空 → 返回 null/默认
5. `SessionPreview` detail=null → 渲染空占位
6. `SessionPreview` detail.loading → 渲染 spinner
7. `SessionPreview` detail.error → 渲染错误信息
8. `SessionPreview` detail 正常 → 渲染 overview + recent messages

**注意**：若 SessionHistory 内部使用了 Tauri invoke（如加载会话详情），用 setup.ts 的 mockInvoke 注入测试数据。

#### 5.4 扩展 `gui/src/components/Toast.test.tsx`（新增 ≥2，总 5）
新增：
1. 多 toast 堆叠：连续 toast() 调用 → 多条同时显示
2. 不同 variant（info/success/error）颜色/图标区分

**验证**：`cd gui && npm run test`（vitest run）≥30 用例全过

### 阶段 6：质量门禁四绿验证（Task #161 / 阶段2）

并行执行（无依赖）：
1. `cargo test --workspace` — 含 5 个 fork 测试 + 3 个 session_field_tests
2. `cargo clippy --workspace -- -D warnings` — 0 警告
3. `cd gui && npx tsc --noEmit` — 无错误
4. `cd gui && npm run test` — ≥30 用例全过

任一失败：回到对应阶段修复。**禁止**用 `#[ignore]` 或 `// @ts-expect-error` 绕过。

### 阶段 7：版本 bump 0.1.16 → 0.1.17（Task #162 / 阶段3-1）

修改 11 个文件（根 Cargo.toml 仅更新注释）：
1. `Cargo.toml`（根）— 注释 `# 版本: 0.1.16` → `# 版本: 0.1.17`
2. `crates/cncoder-core/Cargo.toml`
3. `crates/cncoder-models/Cargo.toml`
4. `crates/cncoder-tools/Cargo.toml`
5. `crates/cncoder-sandbox/Cargo.toml`
6. `crates/cncoder-plugins/Cargo.toml`
7. `crates/cncoder-cli/Cargo.toml`
8. `crates/cncoder-server/Cargo.toml`
9. `gui/package.json`
10. `gui/src-tauri/Cargo.toml`
11. `gui/src-tauri/tauri.conf.json`

**验证**：`grep -r "0.1.16" --include="Cargo.toml" --include="package.json" --include="tauri.conf.json"` 应无残留（仅 CHANGELOG 历史记录除外）

### 阶段 8：文档与记忆更新（Task #163 / 阶段3-2）

#### 8.1 README.md
在 "特性" 或 "近期变更" 段落新增：
- Fork 模式真实进程隔离实现（cncoder subagent-worker 子命令 + Job Object 进程树回收）
- 前端测试覆盖提升：8 → ≥30 个用例
- SessionHistory 字段映射补齐（timestamp/model/tokensUsed）
- 版本号更新至 0.1.17

#### 8.2 CHANGELOG.md
新增 0.1.17 条目：
```markdown
## [0.1.17] - 2026-07-02

### Added
- Subagent Fork 模式真实进程隔离：`cncoder subagent-worker` 子命令、Job Object 进程树回收、超时/取消传播
- 前端测试基建强化：setup.ts mock @tauri-apps/api/core 与 event
- 新增 chatTransformers.test.ts / settingsParsers.test.ts / SessionHistory.test.tsx
- SessionHistory 字段补齐：get_session 返回 timestamp/model/tokensUsed

### Changed
- 抽取 ChatPanel/Settings/SessionHistory 纯函数到 utils/
- 抽取 map_session_messages 到 lib.rs 独立函数

### Fixed
- Fork 模式此前静默降级为 Inline（已修复）
```

#### 8.3 项目记忆更新
文件：`c:\Users\CHY\.trae-cn\memory\projects\-e-develop-cncoder\project_memory.md`
- **移除**：`- Fork process isolation mode in subagent.rs is currently degraded to Inline mode (documented as framework phase)`
- **移除**：`- Session preview in SessionHistory.tsx shows 'preview unavailable' (pre-stored feature gap, with functional recovery/export/delete buttons)`
- **新增**：`- Fork 模式实现：cncoder subagent-worker <config.json> <task> 子命令；IPC 协议=config 文件 + 命令行 task / stdout 末行 JSON SubagentResult；父进程通过 Job Object terminate_tree 回收`
- **新增**：`- 前端测试基建：setup.ts mock @tauri-apps/api/core (invoke) 与 event (listen/emit)；导出 mockInvoke 辅助函数`
- **新增**：`- map_session_messages 函数位于 gui/src-tauri/src/lib.rs，从 SessionData 派生 timestamp(=updated_at) / model(=data.model) / tokensUsed(=null)`

### 阶段 9：Tauri 打包 + Git 提交推送（Task #164 / 阶段3-3）

#### 9.1 Tauri 打包
`cd gui && npm run tauri build` — 生成 MSI + NSIS
- 预期产物：
  - `target/release/bundle/msi/CnCoder_0.1.17_x64_en-US.msi`
  - `target/release/bundle/nsis/CnCoder_0.1.17_x64-setup.exe`

#### 9.2 Git 提交
```bash
git add -A
git status  # 确认无遗漏
git commit -m "feat: Fork 进程隔离 + 前端测试覆盖提升 + SessionHistory 字段补齐 (0.1.17)

- Subagent Fork 模式真实进程隔离 (subagent-worker 子命令 + Job Object 进程树回收)
- 前端测试 8 → ≥30 用例 (chatTransformers/settingsParsers/SessionHistory)
- get_session 补齐 timestamp/model/tokensUsed 字段
- 抽取纯函数到 utils/ (chatTransformers.ts/settingsParsers.ts)
- 抽取 map_session_messages 到 lib.rs 独立函数
- 强化 setup.ts mock 基建 (@tauri-apps/api/core + event)
- 版本号 0.1.16 → 0.1.17"
```

#### 9.3 推送 Gitee
`git push origin main`（或对应分支）

## Assumptions & Decisions

1. **保留 toolCallId/name 字段**：前端 SessionMessage 类型未声明，但后端当前发送且无害（向后兼容），不删除。
2. **timestamp 派生策略**：所有消息共享 `data.updated_at`（会话级时间戳），因 ChatMessage 无 per-message timestamp 字段。这是已知妥协，未来若加 per-message timestamp 再细化。
3. **tokensUsed = null**：无 per-message token 统计，前端类型声明允许 null。
4. **根 Cargo.toml 仅注释**：无 `[package]` section，版本号仅出现在注释 `# 版本: 0.1.16`，更新注释即可。
5. **Fork 测试不依赖真实 LLM**：5 个用例聚焦 IPC 协议与异常路径（worker 不存在/取消/Inline 回归），不调用真实 API。
6. **setup.ts 不 mock react-virtuoso**：仅在用到 Virtuosa 的组件测试中局部 `vi.mock`，避免全局副作用。
7. **Git 单次大提交**：避免分阶段提交的复杂历史，单次提交涵盖所有变更（与上一会话风格一致）。

## Verification Steps

最终交付前依次确认：
- [ ] `cargo test -p cncoder-core --test subagent_fork_test` 5 用例全过
- [ ] `cargo test --workspace` 全绿（含 5 fork + 3 session_field_tests）
- [ ] `cargo clippy --workspace -- -D warnings` 0 警告
- [ ] `cd gui && npx tsc --noEmit` 无错误
- [ ] `cd gui && npm run test` ≥30 用例全过
- [ ] `grep -r "0.1.16"` 仅在 CHANGELOG 历史中残留
- [ ] `target/release/bundle/msi/CnCoder_0.1.17_x64_en-US.msi` 存在
- [ ] `target/release/bundle/nsis/CnCoder_0.1.17_x64-setup.exe` 存在
- [ ] `git log -1` 显示新提交
- [ ] `git push` 成功推送到 Gitee

## 关键文件清单

- `e:\develop\cncoder\crates\cncoder-core\tests\subagent_fork_test.rs`（验证）
- `e:\develop\cncoder\gui\src\utils\chatTransformers.ts`（新建）
- `e:\develop\cncoder\gui\src\utils\settingsParsers.ts`（新建）
- `e:\develop\cncoder\gui\src\utils\chatTransformers.test.ts`（新建）
- `e:\develop\cncoder\gui\src\utils\settingsParsers.test.ts`（新建）
- `e:\develop\cncoder\gui\src\components\SessionHistory.test.tsx`（新建）
- `e:\develop\cncoder\gui\src\components\SessionHistory.tsx`（导出 formatDate/extractUsedModel）
- `e:\develop\cncoder\gui\src\components\ChatPanel.tsx`（改为 import）
- `e:\develop\cncoder\gui\src\components\Settings.tsx`（改为 import）
- `e:\develop\cncoder\gui\src\components\Toast.test.tsx`（扩展 2 用例）
- `e:\develop\cncoder\gui\src\test\setup.ts`（强化 mock）
- `e:\develop\cncoder\gui\src-tauri\src\lib.rs`（map_session_messages + 测试）
- 11 个版本号文件（0.1.16 → 0.1.17）
- `e:\develop\cncoder\README.md`
- `e:\develop\cncoder\CHANGELOG.md`
- `c:\Users\CHY\.trae-cn\memory\projects\-e-develop-cncoder\project_memory.md`

## 依赖关系与执行顺序

```
阶段1（验证 Fork 测试）──┐
阶段2（前端纯函数抽取）──┼──> 阶段5（新增测试文件）
阶段3（后端字段补齐）────┼──> 阶段6（质量门禁）──> 阶段7（版本 bump）──> 阶段8（文档）──> 阶段9（打包+提交）
阶段4（setup.ts 强化）──┘
```

阶段 1/2/3/4 可并行启动（无相互依赖）；阶段 5 依赖 2/3/4 完成；阶段 6 依赖 1/5 完成；阶段 7-9 严格串行。
