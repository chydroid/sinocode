# Round 8 改进计划：稳定性补全 + GUI 闭环 + 命令扩展

**版本**：0.1.22 → 0.1.23

## 回答：项目是否完美？

不完美。Round 7 完成了 8 个新工具 + auto_fix 循环 + 并行安全修复，但存在 5 类遗留问题：

1. **真实 Bug**：docker_run 容器名冲突、check_code 对 JS 无 eslint 配置时崩溃
2. **安全测试空白**：`validate_git_ref` 安全函数零单元测试
3. **GUI 闭环缺失**：后端 `AgentLoopConfig` 有 4 个 auto_* 字段，但前端 AppConfig + Settings 均未暴露
4. **i18n 缺失**：4 个 auto_* 开关无翻译键
5. **命令覆盖不足**：缺少 `/diagnostics`（check_code 快捷入口）和 `/compact`（手动上下文压缩）

---

## 变更 1：修复 docker_run 容器名冲突

**文件**：`crates/cncoder-tools/src/executor.rs` 第 6208 行

**当前代码**：
```rust
let container_label = format!("cncoder-{}", std::process::id());
```

**改为**：
```rust
static CONTAINER_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
let counter = CONTAINER_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
let container_label = format!("cncoder-{}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(), counter);
```

**原因**：PID 相同进程的并发调用，时间戳+计数器保证全局唯一。

---

## 变更 2：修复 check_code JS 无 eslint 配置时的优雅降级

**文件**：`crates/cncoder-tools/src/executor.rs` 第 6090-6098 行

**当前代码**：JS fix 模式直接调用 `npx eslint --fix .`，无配置时报错

**改为**：先检测 `.eslintrc.*` / `eslint.config.*` 是否存在；不存在则回退到 tsc --noEmit，并在输出中提示 "未检测到 ESLint 配置，仅执行类型检查。如需自动修复，请先安装 ESLint 并添加配置文件"

---

## 变更 3：添加 validate_git_ref + 新工具参数解析的单元测试

**文件**：`crates/cncoder-tools/src/executor.rs` 测试模块（第 8296 行起）

**新增测试**：
- `test_validate_git_ref_empty` — 空字符串拒绝
- `test_validate_git_ref_path_traversal` — `..` 拒绝
- `test_validate_git_ref_absolute_path` — `/` 开头拒绝
- `test_validate_git_ref_leading_dash` — `-` 开头拒绝
- `test_validate_git_ref_shell_chars` — `;|&\`$` 拒绝
- `test_validate_git_ref_valid` — 正常名称通过
- `test_git_push_param_parsing` — 参数提取
- `test_docker_run_param_parsing` — 参数提取
- `test_check_code_param_parsing` — 参数提取

---

## 变更 4：GUI Settings 添加 4 个 auto_* 开关

### 4a. 前端 AppConfig 类型
**文件**：`gui/src/types/index.ts` 第 32-59 行

在 `thinking_effort_level?: string;` 后追加：
```typescript
auto_lint_after_edit?: boolean;
auto_test_after_edit?: boolean;
auto_commit_after_task?: boolean;
auto_fix_after_edit?: boolean;
```

### 4b. SettingKey 类型
**文件**：`gui/src/components/Settings.tsx` 第 33-57 行

在 `"thinking_effort_level"` 后追加：
```typescript
| "auto_lint_after_edit"
| "auto_test_after_edit"
| "auto_commit_after_task"
| "auto_fix_after_edit"
```

### 4c. 后端 AppConfig 结构体
**文件**：`gui/src-tauri/src/lib.rs` 第 119-168 行

在 `thinking_effort_level` 后追加：
```rust
#[serde(default)]
auto_lint_after_edit: bool,
#[serde(default)]
auto_test_after_edit: bool,
#[serde(default)]
auto_commit_after_task: bool,
#[serde(default)]
auto_fix_after_edit: bool,
```

### 4d. Settings.tsx agent tab UI
**文件**：`gui/src/components/Settings.tsx` 第 927 行（extended_thinking 条件块之后）

在"信任工具"之前追加 4 个 SettingField + ToggleSwitch，使用 i18n 翻译键：
```tsx
<SettingField
  label={t("settings.agent.auto_lint")}
  description={t("settings.agent.auto_lint_desc")}
  saving={savingKey === "auto_lint_after_edit"}
  saved={savedKey === "auto_lint_after_edit"}
>
  <ToggleSwitch checked={config.auto_lint_after_edit ?? false} onChange={(v) => updateConfig("auto_lint_after_edit", v)} />
</SettingField>
```
（auto_test / auto_commit / auto_fix 同理）

---

## 变更 5：i18n 添加翻译键

**文件**：`gui/src/i18n/locales/zh-CN.ts` 和 `gui/src/i18n/locales/en.ts`

新增 8 个键（4 个 label + 4 个 description）：

| Key | zh-CN | en |
|-----|-------|----|
| settings.agent.auto_lint | 自动 Lint | Auto Lint |
| settings.agent.auto_lint_desc | 文件编辑后自动运行 lint 检查 | Automatically run lint after file edits |
| settings.agent.auto_test | 自动测试 | Auto Test |
| settings.agent.auto_test_desc | 文件编辑后自动运行测试 | Automatically run tests after file edits |
| settings.agent.auto_commit | 自动提交 | Auto Commit |
| settings.agent.auto_commit_desc | 任务完成后自动 git commit | Automatically git commit after task completion |
| settings.agent.auto_fix | 自动修复 | Auto Fix |
| settings.agent.auto_fix_desc | 编辑后自动格式化+lint+修复循环 | Auto format + lint + fix loop after edits |

---

## 变更 6：添加 /diagnostics 和 /compact 斜杠命令

### 6a. /diagnostics 命令
**文件**：`crates/cncoder-core/src/slash_commands.rs`

在 `SlashCommand` 枚举中添加 `Diagnostics`，匹配 `"diagnostics" | "diag" | "check_code"`。

在命令执行分支中，将用户消息改写为 `"请使用 check_code 工具对当前项目运行诊断检查"` 的 system prompt 注入。

### 6b. /compact 命令
**文件**：`crates/cncoder-core/src/slash_commands.rs`

在 `SlashCommand` 枚举中添加 `Compact`，匹配 `"compact" | "compress" | "distill_context"`。

在命令执行分支中，触发上下文压缩逻辑（调用 `ContextManager::compact_context`）。

---

## 变更 7：版本号更新 0.1.22 → 0.1.23

**文件列表**（与 Round 7 一致）：
- Root `Cargo.toml`（注释行）
- 9 个 crate `Cargo.toml`
- `gui/src-tauri/tauri.conf.json`
- `gui/package.json`

---

## 验证步骤

1. `cargo check` — 编译通过
2. `cargo clippy -- -D warnings` — 无警告
3. `cargo test` — 全部通过（含新增 9 个测试）
4. `cd gui && npx tsc --noEmit` — 0 错误
5. `cd gui && npx vitest run` — 全部通过
6. `npm run tauri build` — 构建成功，生成 MSI + NSIS
7. Git commit

---

## 假设与决策

- **docker_run 容器名**：使用 `AtomicU64` 静态计数器而非 UUID，因为容器名有长度限制且需要可读性
- **check_code 降级**：检测 `.eslintrc.*` 文件而非运行 eslint --print-config，因为后者可能卡住
- **auto_* 开关默认值**：全部 false，与 AgentLoopConfig 的 Default 一致
- **/compact 命令**：复用已有的 `compact_context` 逻辑，不做重新实现
- **/diagnostics 命令**：通过 system prompt 注入方式调用 check_code 工具，不绕过工具系统
