# Round 10 提升计划（v0.1.24 → v0.1.25）

## 概述

基于第三轮对照 Claude Code / Codex / MiMo Code / OpenCode / QCode 等主流 code-agent 的分析，
本轮聚焦于**工具系统补全**与**编辑器体验对齐**两个方向，填补以下三类真实缺口：

1. **工具缺口**：缺少 `archive`（压缩包创建/解压）、`symlink`（符号链接）、`file_permissions`（chmod）三个主流 agent 普遍具备的文件系统工具。
2. **编辑器缺口**：缺少面包屑导航（Breadcrumb）与字体缩放（Zoom），这两项是 VS Code / Cursor / Codex IDE 等编辑器的基础体验。
3. **会话导出缺口**：现有 `export_session` 仅支持 JSON，缺少人类可读的 Markdown 格式。

## 现状分析（Phase 1 探索结论）

### 工具系统
- `registry.rs` 中 `Tool::new(` 出现 85 次（含测试构造），实际注册的内置工具约 83 个。
- **已确认不存在**：`archive`、`symlink`、`file_permissions`（`grep symlink|archive|chmod` 零命中）。
- **已存在**：`read_file`、`write_file`、`edit_file`、`multi_edit`、`move_file`、`delete_file`、`list_files`、`search_files`、`file_info`、`http_request`、`web_fetch` 等。
- 工具注册模式：`Tool::new(name, desc, category, risk_level).with_parallelizable(bool).with_parameters(json)`。
- 分发模式：`executor.rs` 中 `match_tool_and_execute` 的 match 臂 `"tool_name" => execute_tool_name(args, context).await`。

### 编辑器
- `Editor.tsx` 使用 Monaco Editor，`fontSize: 14` 硬编码于两处（普通 Editor + DiffEditor，行 589/610）。
- 无 breadcrumb 组件，无路径段导航。
- Monaco 已通过 `onMount` 暴露 `editor.IStandaloneCodeEditor` 实例（`handleEditorMount`）。

### 会话导出
- `useSessions.ts` 第 113 行 `exportSession(id, format)` 调用后端 `export_session` 命令。
- `SessionHistory.tsx` 第 401 行 `handleExport` 固定使用 `"json"` 格式，下载 `.json` 文件。
- 后端 `export_session` 命令存在于 `lib.rs`（需确认是否已支持 markdown 分支）。

## 提议变更

### 变更 1：新增 `archive` 工具（压缩包创建/解压）

**文件**：
- `crates/cncoder-tools/src/registry.rs` — 注册工具
- `crates/cncoder-tools/src/executor.rs` — 实现 + 分发

**设计**：
- 工具名：`archive`
- 类别：`ToolCategory::FileSystem`
- 风险：`RiskLevel::Medium`
- 参数：
  - `action: "create" | "extract"`（必填）
  - `path: string`（必填，create 时为输出压缩包路径，extract 时为输入压缩包路径）
  - `format: "zip" | "tar" | "tar_gz"`（必填）
  - `source?: string`（create 时必填，被压缩的目录或文件路径）
  - `dest?: string`（extract 时必填，解压目标目录）
- 实现要点：
  - **zip**：使用 `zip` crate（workspace 已有依赖则复用，否则在 `cncoder-tools/Cargo.toml` 添加 `zip = "2"`）
  - **tar/tar_gz**：使用 `tar` + `flate2` crate
  - create：递归遍历 source 目录，保留相对路径写入压缩包
  - extract：在 dest 目录下解压（自动创建 dest 目录）
  - 路径安全：`canonicalize` 校验 source/dest 在工作目录内（防路径穿越）
  - Windows 隐藏控制台：无需（纯 Rust 库操作）
- 并行安全：`is_parallelizable = false`（文件系统写操作）
- 返回：`{ success: true, files_processed: N, path: "..." }`

### 变更 2：新增 `symlink` 工具（符号链接创建）

**文件**：
- `crates/cncoder-tools/src/registry.rs` — 注册工具
- `crates/cncoder-tools/src/executor.rs` — 实现 + 分发

**设计**：
- 工具名：`symlink`
- 类别：`ToolCategory::FileSystem`
- 风险：`RiskLevel::Medium`
- 参数：
  - `link_path: string`（必填，符号链接路径）
  - `target_path: string`（必填，链接指向的真实路径）
  - `overwrite: boolean`（可选，默认 false）
- 实现要点：
  - 使用 `std::os::unix::fs::symlink`（Unix）/ `std::os::windows::fs::symlink_file` + `symlink_dir`（Windows）
  - Windows 需根据 target 类型选择 `symlink_file` 或 `symlink_dir`（先 `fs::metadata` 判断）
  - overwrite=true 时先删除已存在的 link_path
  - 路径安全：link_path 必须在工作目录内
  - Windows 无管理员权限时可能失败，返回友好错误提示
- 并行安全：`is_parallelizable = false`
- 返回：`{ success: true, link_path: "...", target_path: "..." }`

### 变更 3：新增 `file_permissions` 工具（chmod）

**文件**：
- `crates/cncoder-tools/src/registry.rs` — 注册工具
- `crates/cncoder-tools/src/executor.rs` — 实现 + 分发

**设计**：
- 工具名：`file_permissions`
- 类别：`ToolCategory::FileSystem`
- 风险：`RiskLevel::Medium`
- 参数：
  - `action: "get" | "set"`（必填）
  - `path: string`（必填）
  - `mode: string`（set 时必填，Unix 八进制权限字符串如 "755"、"644"）
- 实现要点：
  - **get**：跨平台返回当前权限信息
    - Unix：`fs::metadata` + `PermissionsExt::mode()` → 返回八进制字符串 + 符号表示（如 "rwxr-xr-x"）
    - Windows：返回只读属性（`permissions().readonly()`）
  - **set**：
    - Unix：解析八进制字符串 → `PermissionsExt::set_mode()`
    - Windows：仅支持设置只读属性（mode=="444" 或 "555" → readonly=true，其他 → readonly=false），并在返回信息中说明 Windows 限制
  - 路径安全：`canonicalize` 校验 path 存在
- 并行安全：`is_parallelizable = false`
- 返回：
  - get：`{ path, mode: "755", symbolic: "rwxr-xr-x", readonly: false }`
  - set：`{ success: true, path, old_mode: "644", new_mode: "755" }`

### 变更 4：编辑器面包屑导航（Breadcrumb）

**文件**：
- `gui/src/components/Editor.tsx` — 新增 BreadcrumbBar 子组件 + 集成

**设计**：
- 在 Monaco Editor 上方添加一行面包屑栏，显示当前激活 tab 的文件路径分段。
- 路径分段以 `/` 或 `\` 分割，每段可点击：
  - 点击中间段：通过 `window.dispatchEvent(new CustomEvent("open-folder", { detail: path }))` 触发文件树导航（如文件树未实现可降级为仅显示）。
  - 点击文件名段：无操作（已在编辑）。
- 末段显示当前光标位置（行:列），格式 `file.rs : 42 : 5`，随光标移动更新（监听 Monaco `onDidChangeCursorPosition`）。
- 样式：`bg-surface-secondary border-b border-border text-xs text-text-secondary`，每段间用 `›` 分隔符。
- 当无激活 tab 时显示空状态提示。

### 变更 5：编辑器字体缩放（Zoom）

**文件**：
- `gui/src/components/Editor.tsx` — 添加 fontSize 状态 + 快捷键
- `gui/src/i18n/locales/zh-CN.ts` + `en.ts` — 添加翻译键

**设计**：
- 新增状态 `const [fontSize, setFontSize] = useState(14)`
- 快捷键（在 Editor 容器内监听 keydown，不影响全局）：
  - `Ctrl+=` 或 `Ctrl++`：放大（+1，上限 32）
  - `Ctrl+-`：缩小（-1，下限 8）
  - `Ctrl+0`：重置为 14
- 将 Editor 与 DiffEditor 的 `fontSize: 14` 替换为 `fontSize` 状态变量。
- 在 Editor 工具栏右侧显示当前字号（如 `14px`），点击可重置。
- 翻译键：
  - `editor.zoom_in` = "放大字体" / "Zoom In"
  - `editor.zoom_out` = "缩小字体" / "Zoom Out"
  - `editor.zoom_reset` = "重置字体" / "Reset Zoom"

### 变更 6：会话导出支持 Markdown 格式

**文件**：
- `gui/src/components/SessionHistory.tsx` — 修改 handleExport 支持格式选择
- `gui/src-tauri/src/lib.rs` — `export_session` 命令增加 markdown 分支（如未实现）

**设计**：
- 前端：`handleExport` 改为接受 `format: "json" | "markdown"` 参数。
- UI：在导出按钮处提供下拉菜单（两个选项：JSON / Markdown），或改为弹出小菜单。
- 后端 `export_session`：
  - `format == "json"`：维持现状，序列化 `SessionData` 为 JSON。
  - `format == "markdown"`：生成人类可读的 Markdown 文档：
    ```
    # 会话：{title}
    
    - **会话 ID**：{id}
    - **创建时间**：{created_at}
    - **模型**：{model}
    - **状态**：{status}
    
    ## 对话记录
    
    ### 用户
    {user_message}
    
    ### 助手
    {assistant_message}
    
    ...
    ```
  - 遍历 `data.messages`，按 role 分段，代码块用 ` ``` ` 包裹。
- 下载文件名：`session-{id}.md`。

### 变更 7：版本号统一升级

**文件**：
- 根 `Cargo.toml`（workspace 版本）
- 9 个 crate 的 `Cargo.toml`
- `gui/src-tauri/tauri.conf.json`（`version` 字段）
- `gui/package.json`（`version` 字段）

**变更**：`0.1.24` → `0.1.25`

## 假设与决策

1. **zip crate 版本**：使用 `zip = "2"`（最新稳定版），如 workspace 已有则复用。
2. **tar/flate2**：使用 `tar = "0.4"` + `flate2 = "1"`。
3. **Windows symlink 限制**：Windows 创建符号链接默认需要管理员权限或开发者模式。工具会返回友好错误提示，不尝试自动提权。
4. **Windows chmod 限制**：Windows 文件系统不支持 Unix 权限位，仅映射 readonly 属性。工具在 Windows 上仅支持 readonly 切换。
5. **面包屑导航的文件夹点击**：由于文件树组件的导航 API 未明确，采用 `CustomEvent` 分发，文件树可后续订阅；本轮不强制实现文件树联动。
6. **字体缩放持久化**：本轮不持久化字号到后端配置（避免引入额外 Tauri 命令变更），仅在组件内 state；如需持久化可后续扩展。
7. **Markdown 导出格式**：采用简单的 role + content 拼接，不处理 tool_call 等复杂结构（仅显示文本消息）。

## 验证步骤

### Rust 验证
1. `cargo check --workspace` — 编译通过
2. `cargo clippy --workspace -- -D warnings` — 无 warning
3. `cargo test --package cncoder-tools` — 新增工具的单元测试通过：
   - `test_archive_create_and_extract_zip`
   - `test_archive_invalid_format`
   - `test_symlink_create`
   - `test_symlink_overwrite`
   - `test_file_permissions_get`
   - `test_file_permissions_set_unix`（`#[cfg(unix)]`）
4. 手动验证：在 Windows 上测试 zip 创建/解压、symlink（需开发者模式）、file_permissions get

### 前端验证
1. `npx tsc --noEmit` — 0 错误
2. `npx vitest run` — 全部通过
3. 手动验证：
   - 打开文件 → 面包屑显示路径分段，点击末段无报错，光标移动更新行:列
   - `Ctrl+=` / `Ctrl+-` / `Ctrl+0` 字号缩放生效，DiffEditor 同步
   - 会话历史 → 导出 → 选择 Markdown → 下载 `.md` 文件内容正确

### 构建验证
1. `npm run tauri build` — 生成 MSI + NSIS
2. 确认产物路径：
   - `target/release/bundle/msi/CnCoder_0.1.25_x64_en-US.msi`
   - `target/release/bundle/nsis/CnCoder_0.1.25_x64-setup.exe`

### Git 提交
- 提交信息：`feat(tools+gui): add archive/symlink/file_permissions tools, editor breadcrumb & zoom, markdown session export (v0.1.25)`
- 包含所有变更文件
