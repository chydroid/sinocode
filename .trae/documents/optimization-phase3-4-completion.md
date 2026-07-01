# 综合优化 v2 — 阶段三功能补齐 + 阶段四验证收尾

## Context

阶段一（后端健壮性 8 项）和阶段二（前端质量 8 项）已完成并通过编译验证。本计划覆盖剩余的阶段三（5 项功能补齐）和阶段四（验证与收尾），将版本从 `0.1.14-alpha` 升级到 `0.1.15-alpha`。

---

## Current State Analysis

### 已完成
- **阶段一**：checkpoint 文件读取、Mutex 中毒恢复、SSE 断连取消、记忆数据保护、Hook 序列化、dev_data 上限、clipboard 平台处理、工具注册错误日志 — 8 项全部完成，`cargo check --workspace` 通过
- **阶段二**：ConfirmDialog 替换、ChatPanel 卸载保护、AgentEvent 类型安全、SessionHistory 虚拟化、disabled tooltip、useMemo/memo 优化、正则预编译、switch default — 8 项全部完成，`npx tsc --noEmit` 0 错误

### 待完成（本计划范围）

**阶段三探索发现的关键事实：**

1. **斜杠命令系统是双轨制**：
   - `slash_commands.rs` 的 `SlashCommand` 枚举（16 个 prompt 模板命令：Tests/Docs/Fix/Explain/Review/Refactor/Optimize/Commit/Security/Memory/Tasks/Mode/Max/Distill/Compose/Goal）— 供 agent prompt 构建
   - `main.rs:3436` 的 `handle_slash_command` 字符串匹配（/help, /exit, /sessions, /export 等 REPL 操作命令）— CLI 专用
   - GUI 的 `slash_commands_list` Tauri 命令（`lib.rs:3974`）调用 `list_commands()` 返回 16 个 prompt 命令，ChatPanel 用这些做自动补全
   - **结论**：GUI 只需要 prompt 命令（操作命令是 CLI 专用的），但当前描述可以更完善

2. **缺失工具确认**：`registry.rs` 注册了 60 个内置工具，但 `note`、`output_style`、`release_notes`、`version` 均不存在

3. **会话搜索不存在**：`SessionStore` 没有 `search` 方法，只有 `list()` 返回全部会话。`/sessions` 命令也是全量列出

4. **Git 功能极度精简**：Tauri 后端仅暴露 4 个 git 命令（status/diff/commit/branch），GitPanel UI 仅支持查看状态+暂存+提交。缺少 push/pull/checkout/stash/log

5. **/export 仅 Markdown**：`main.rs:3765` 的 `/export` 是内联实现，只导出当前会话为 Markdown，未复用 `SessionStore::export_json`

6. **版本号不一致**：8 个 Cargo.toml + package.json 都是 `0.1.14-alpha`，但 `tauri.conf.json` 是 `0.1.14`（缺 `-alpha` 后缀）

---

## Proposed Changes

### 阶段三：功能补齐（5 项）

#### 3.1 斜杠命令描述完善 + GUI 补全增强
**问题**：GUI 的斜杠命令补全只显示命令名和简短描述，缺少分类和用法提示。

**文件**：
- `crates/cncoder-core/src/slash_commands.rs` — 在 `list_commands()` 旁新增 `list_commands_with_category()` 返回 `(name, description, category)` 三元组
- `gui/src-tauri/src/lib.rs:3974` — `slash_commands_list` 改用新方法，返回包含分类的结构
- `gui/src/components/ChatPanel.tsx:686-710` — 补全下拉显示分类标签和用法提示

**方案**：
```rust
// slash_commands.rs 新增
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    pub category: String, // "prompt" | "workflow" | "mode"
}

pub fn list_commands_with_category() -> Vec<CommandInfo> {
    // 16 个命令分 3 类：
    // prompt: Tests, Docs, Fix, Explain, Review, Refactor, Optimize, Commit, Security
    // workflow: Memory, Tasks, Distill, Compose, Goal
    // mode: Mode, Max
}
```

GUI 端补全列表添加分类色标和用法示例。

#### 3.2 缺失工具注册：note, output_style, release_notes, version
**文件**：`crates/cncoder-tools/src/registry.rs`（在 `register_builtin_tools()` 末尾 line 1527 前添加）

**实现**：

1. **`note` 工具**（System 类别，Low 风险）
   - 参数：`{ content: String, category?: String }`
   - 实现：调用 `PersistentMemoryStore::add` 写入持久化记忆
   - 描述：快速记录笔记到持久化记忆

2. **`output_style` 工具**（System 类别，Low 风险）
   - 参数：`{ action: "get" | "set", style?: String }`
   - 实现：读取/设置 agent 的 output style 配置（存储在 SessionConfig 或独立配置文件）
   - 描述：读取或设置输出风格

3. **`release_notes` 工具**（System 类别，Low 风险）
   - 参数：`{ version?: String }`（无参数时返回最新版本）
   - 实现：解析 `CHANGELOG.md` 提取指定版本或最新版本的变更条目
   - 描述：查看发布说明

4. **`version` 工具**（System 类别，Low 风险）
   - 参数：无
   - 实现：读取 `env!("CARGO_PKG_VERSION")` 返回当前版本号
   - 描述：查看当前 CnCoder 版本

**注意**：每个工具需要在 `executor.rs` 中实现对应的执行逻辑（匹配工具名分支）。`note` 工具需要访问 `PersistentMemoryStore`，可能需要通过 `ToolExecutionContext` 传递。`release_notes` 需要定位项目根目录的 `CHANGELOG.md`。

#### 3.3 CLI 会话搜索
**文件**：
- `crates/cncoder-core/src/session_store.rs` — 新增 `search` 方法
- `crates/cncoder-cli/src/main.rs:3637` — `/sessions` 命令添加 `search` 子命令

**方案**：
```rust
// session_store.rs 新增
pub async fn search(&self, query: &str) -> CoreResult<Vec<SessionMetadata>> {
    let all = self.list().await?;
    let query_lower = query.to_lowercase();
    Ok(all.into_iter()
        .filter(|m| {
            m.title.as_deref()
                .map(|t| t.to_lowercase().contains(&query_lower))
                .unwrap_or(false)
            || m.id.to_lowercase().contains(&query_lower)
            || m.model.to_lowercase().contains(&query_lower)
        })
        .collect())
}
```

```rust
// main.rs /sessions 命令改造
"/sessions" => {
    if args.starts_with("search ") {
        let query = args["search ".len()..].trim();
        // 调用 store.search(query)
        // 显示匹配结果
    } else {
        // 原有全量列表逻辑
    }
}
```

#### 3.4 GitPanel 功能补齐
**文件**：
- `gui/src-tauri/src/lib.rs` — 新增 5 个 Tauri 命令
- `gui/src/components/GitPanel.tsx` — 添加操作按钮和 log 视图

**新增 Tauri 命令**：
```rust
#[tauri::command]
async fn git_push(state) -> Result<(), String>
// 执行 git push，需要 remote 已配置

#[tauri::command]
async fn git_pull(state) -> Result<(), String>
// 执行 git pull

#[tauri::command]
async fn git_checkout(state, branch: String) -> Result<(), String>
// 执行 git checkout <branch>

#[tauri::command]
async fn git_stash(state, action: String) -> Result<String, String>
// action: "list" | "push" | "pop" | "drop"
// 返回 stash 列表或操作结果

#[tauri::command]
async fn git_log(state, max_count: Option<usize>) -> Result<Vec<GitLogEntry>, String>
// 返回最近 N 条提交记录（默认 50）
// GitLogEntry { hash, author, date, message }
```

**GitPanel UI 改造**：
- 头部添加 push/pull 按钮（带确认对话框，因为涉及远程操作）
- 添加分支切换下拉（checkout）
- 添加 stash 管理区域（list/pop/drop）
- 底部添加提交历史列表（git_log 结果）

**注意**：push/checkout 等写操作需在执行前显示确认对话框。stash drop 是危险操作需二次确认。

#### 3.5 /export JSON 格式
**文件**：`crates/cncoder-cli/src/main.rs:3765`

**方案**：解析 `--json` 标志，有则调用 `SessionStore::export_json`，无则保持原有 Markdown 行为。
```rust
"/export" => {
    let (format, filename) = if args.starts_with("--json") {
        let rest = args["--json".len()..].trim();
        let fname = if rest.is_empty() {
            format!("cncoder_session_{}.json", chrono::Utc::now().format("%Y%m%d_%H%M%S"))
        } else {
            rest.to_string()
        };
        ("json", fname)
    } else {
        let fname = if args.is_empty() {
            format!("cncoder_session_{}.md", chrono::Utc::now().format("%Y%m%d_%H%M%S"))
        } else {
            args.to_string()
        };
        ("markdown", fname)
    };
    
    if format == "json" {
        // 构造 SessionData 并调用 export_json
        let session_data = SessionData { /* 从 session 构建 */ };
        match SessionStore::export_json(&session_data) {
            Ok(json) => match std::fs::write(&filename, &json) { ... },
            Err(e) => println!("[错误] JSON 导出失败: {}", e),
        }
    } else {
        // 原有 Markdown 逻辑
    }
}
```

**优化**：Markdown 导出也改用 `SessionStore::export_markdown` 复用已有逻辑（包含工具调用详情），而非当前的内联实现。

---

### 阶段四：验证与收尾

#### 4.1 三绿验证
```bash
# 1. Rust clippy 严格模式
cargo clippy --workspace --all-targets -- -D warnings

# 2. Rust 测试
cargo test --workspace

# 3. TypeScript 类型检查
cd gui && npx tsc --noEmit
```

#### 4.2 版本 bump 0.1.14-alpha → 0.1.15-alpha
需更新以下文件：
- `Cargo.toml`（8 个 crate 的 Cargo.toml）
  - `crates/cncoder-cli/Cargo.toml`
  - `crates/cncoder-core/Cargo.toml`
  - `crates/cncoder-models/Cargo.toml`
  - `crates/cncoder-plugins/Cargo.toml`
  - `crates/cncoder-sandbox/Cargo.toml`
  - `crates/cncoder-server/Cargo.toml`
  - `crates/cncoder-tools/Cargo.toml`
  - `gui/src-tauri/Cargo.toml`
- `gui/package.json`
- `gui/src-tauri/tauri.conf.json`（同时修复缺失的 `-alpha` 后缀）
- `README.md`（如有版本引用）
- `CHANGELOG.md`（追加 0.1.15-alpha 条目）

#### 4.3 Git 提交 + Tauri 构建
- 提交信息：`feat: 综合优化v2阶段三-功能补齐+验证收尾 (0.1.15-alpha)`
- Tauri 构建生成 MSI + NSIS 安装包

---

## Assumptions & Decisions

1. **不混入 REPL 操作命令到 GUI**：GUI 的斜杠命令补全只展示 prompt 模板命令（16 个），不展示 CLI 专用的操作命令（/sessions, /export 等），因为它们在 GUI 中无意义
2. **note 工具需要持久化记忆访问**：通过 `ToolExecutionContext` 传递 `PersistentMemoryStore` 引用；若当前 context 不支持，降级为写入项目根目录的 `.notes.md` 文件
3. **GitPanel push/pull 需要确认**：远程操作通过前端 ConfirmDialog 确认，不依赖后端权限系统（因为 GUI 用户已通过身份验证）
4. **版本号统一修复**：`tauri.conf.json` 从 `0.1.14` 修正为 `0.1.15-alpha`，与其他文件保持一致
5. **`/export` 向后兼容**：不加 `--json` 标志时保持原有 Markdown 行为，但改用 `SessionStore::export_markdown` 获得更丰富的输出（含工具调用）

## Verification Steps

### 后端验证
- `cargo clippy --workspace --all-targets -- -D warnings`：0 警告
- `cargo test --workspace`：全部通过
- 手动测试 `/export --json test.json` 生成有效 JSON
- 手动测试 `/sessions search test` 返回过滤结果
- Agent 调用 `version` 工具返回 `0.1.15-alpha`
- Agent 调用 `note` 工具后检查持久化记忆文件

### 前端验证
- `npx tsc --noEmit`：0 锟误
- 启动 `npm run tauri dev`，手动验证：
  - 输入 `/` 后下拉列表显示 16 个命令，带分类标签
  - GitPanel 出现 push/pull/checkout/stash 按钮
  - 点击 push 弹出确认对话框
  - 提交历史列表正确显示
  - stash 操作正常工作

### 版本一致性验证
- 所有 10 个文件的版本号均为 `0.1.15-alpha`
- `tauri.conf.json` 不再缺失 `-alpha` 后缀
