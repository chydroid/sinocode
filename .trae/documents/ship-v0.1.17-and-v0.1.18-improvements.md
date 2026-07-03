# 计划：发布 v0.1.17 + v0.1.18 四向提升（前端测试 / Bundle 优化 / E2E / 文档）

## Summary

v0.1.17 的全部代码改动（Fork 进程隔离 + 前端测试 8→58 + SessionHistory 字段补齐）已完成且通过四绿质量门禁，但尚未打包安装包、也未 Git 提交。本计划分两大阶段：**阶段一**立即发布 v0.1.17（Tauri 打包 + Git 提交推送 Gitee）；**阶段二**在 v0.1.17 基础上启动 v0.1.18 四向提升——前端测试覆盖扩展（58→≥80 用例）、Bundle 体积优化（1.16MB→<500KB 主包）、E2E 测试基建（Playwright + 烟雾测试）、文档与开发者体验（crate rustdoc + ARCHITECTURE.md）。

## Current State Analysis（Phase 1 探查确认）

### v0.1.17 待发布状态
- **Git**：最新提交 `f809cb0`（0.1.16 timeout 修复），v0.1.17 全部改动未提交（23 个 M + 10 个 ??）
- **构建产物**：`target/release/bundle/` 仅有 0.1.16 及更早版本，**无 0.1.17 安装包**
- **质量门禁**：上一会话已验证全绿（cargo test / clippy / tsc / vitest 58 用例）
- **5 个后台任务**：均已结束（2 个因 `tail` 命令在 Windows 不存在而失败的旧任务、1 个 fork 测试 5/5 通过、2 个旧版 Tauri 构建完成）——系统提醒为陈旧状态
- **build.rs**：已含 `catch_unwind` 重试逻辑，可处理 `embed-resource` v3.0.9 竞态

### v0.1.18 提升方向探查
- **前端测试覆盖**：当前 5 个测试文件 / 58 用例，覆盖 Toast/SessionHistory/chatTransformers/settingsParsers/a11y；**22 个组件中仅 2 个有测试**（Toast、SessionHistory），ConfirmDialog/Dashboard/StatusBar/ErrorBoundary 等 10+ 组件未测；6 个 hooks（useAgent/useSessions/useTheme/usePlugins/useTerminal/useInlineCompletion）全未测
- **Bundle 体积**：`vite.config.ts` 无 `manualChunks` 配置；主包 `index-DDPLvw15.js` 1,165.90 KB（gzip 385.90 KB）超 500KB 阈值；大依赖：Monaco Editor、react-syntax-highlighter、react-markdown、react-virtuoso、react-icons
- **E2E 测试**：无 Playwright 配置；`package.json` 无 `@playwright/test` 依赖；Tauri 应用 E2E 需针对 Vite dev server + mock Tauri API 方案（非 tauri-driver）
- **文档**：5 个 crate 的 `lib.rs` 缺模块级 `//!` rustdoc；`cncoder-core/Cargo.toml:13` 有 `# readme = "README.md"  # TODO` 注释；无 `ARCHITECTURE.md`

## Proposed Changes

### 阶段一：发布 v0.1.17（Task #163 收尾 + Task #164）

#### 1.1 标记 Task #163 完成
TaskUpdate #163 → completed（README/CHANGELOG/项目记忆已更新完毕）

#### 1.2 Tauri 打包 0.1.17
```bash
cd gui && npm run tauri build
```
- build.rs 已有 `catch_unwind` 重试逻辑，无需额外处理
- 预期产物：
  - `target/release/bundle/msi/CnCoder_0.1.17_x64_en-US.msi`
  - `target/release/bundle/nsis/CnCoder_0.1.17_x64-setup.exe`
- 若构建失败：检查错误信息，不绕过（不加 `--no-verify` 等）

#### 1.3 Git 提交
```bash
git add -A
git status  # 确认无遗漏、无误加 .env 等
git commit -m "feat: Fork 进程隔离 + 前端测试覆盖提升 + SessionHistory 字段补齐 (0.1.17)

- Subagent Fork 模式真实进程隔离 (subagent-worker 子命令 + Job Object 进程树回收)
- 前端测试 8 → 58 用例 (chatTransformers/settingsParsers/SessionHistory)
- get_session 补齐 timestamp/model/tokensUsed 字段
- 抽取纯函数到 utils/ (chatTransformers.ts/settingsParsers.ts)
- 抽取 map_session_messages 到 lib.rs 独立函数
- 强化 setup.ts mock 基建 (@tauri-apps/api/core + event)
- 版本号 0.1.16 → 0.1.17"
```

#### 1.4 推送 Gitee
```bash
git push origin main
```

---

### 阶段二：v0.1.18 四向提升

#### 2.1 前端测试覆盖扩展（58 → ≥80 用例）

**目标**：新增 ≥22 用例，覆盖 6 个未测组件 + 2 个 hooks

**文件清单**（新建测试文件）：

1. **`gui/src/components/ConfirmDialog.test.tsx`**（≥4 用例）
   - open=false → 返回 null（不渲染）
   - open=true → 渲染 title + message
   - 点击确认按钮 → 调用 onConfirm
   - 点击取消按钮 / 背景遮罩 → 调用 onCancel
   - variant=danger → 渲染警告图标 + btn-danger 类
   - 自定义 confirmLabel/cancelLabel 显示

2. **`gui/src/components/Dashboard.test.tsx`**（≥5 用例）
   - 抽取 `formatTokens` / `formatCost` 为可导出纯函数（或直接测试组件渲染）
   - formatTokens: 999 → "999"、1500 → "1.5K"、1_500_000 → "1.5M"
   - formatCost: 3.1415 → "$3.14"
   - Dashboard 渲染：invoke mock 返回 stats → 显示 token 数 / 成本
   - Dashboard 加载态：loading → spinner
   - Dashboard 错误态：invoke reject → 错误提示

3. **`gui/src/components/StatusBar.test.tsx`**（≥3 用例）
   - 渲染当前模型名 / token 用量
   - 渲染连接状态指示器
   - props 更新 → 重新渲染

4. **`gui/src/components/ErrorBoundary.test.tsx`**（≥3 用例）
   - 子组件正常 → 透传渲染
   - 子组件抛错 → 渲染 fallback UI + 错误信息
   - reset 按钮点击 → 重置状态

5. **`gui/src/hooks/useTheme.test.ts`**（≥4 用例）
   - 初始主题：light
   - toggleTheme → dark
   - 持久化到 localStorage
   - 从 localStorage 恢复

6. **`gui/src/hooks/useSessions.test.ts`**（≥4 用例）
   - loadSessions 调用 invoke("list_sessions")
   - loadSessions 失败 → 错误状态
   - deleteSession 调用 invoke("delete_session")
   - 列表排序：按 updated_at 降序

**实现策略**：
- 纯展示组件（ConfirmDialog/StatusBar）直接 render + assert
- 数据组件（Dashboard/ErrorBoundary）用 `mockInvoke` 注入返回值
- Hooks 用 `@testing-library/react` 的 `renderHook`
- 不测的组件（ChatPanel/GitPanel/Editor/Terminal）因复杂度高暂跳过，留给后续迭代

**验证**：`cd gui && npm run test` ≥80 用例全过

#### 2.2 Bundle 体积优化（1.16MB → <500KB 主包）

**文件**：`gui/vite.config.ts`

**改动**：在 `defineConfig` 内新增 `build.rollupOptions.output.manualChunks`：

```ts
build: {
  rollupOptions: {
    output: {
      manualChunks: {
        // React 核心
        "react-vendor": ["react", "react-dom"],
        // Monaco Editor（最大依赖）
        "monaco": ["@monaco-editor/react", "monaco-editor"],
        // 代码高亮
        "syntax": ["react-syntax-highlighter"],
        // Markdown 渲染
        "markdown": ["react-markdown", "remark-gfm", "rehype-raw"],
        // 图标库
        "icons": ["react-icons/fi"],
        // 虚拟列表
        "virtuoso": ["react-virtuoso"],
      },
    },
  },
  chunkSizeWarningLimit: 600,
},
```

**预期效果**：
- 主包（index-*.js）降至 <300KB（React + app code）
- monaco chunk ~350KB（按需加载）
- syntax chunk ~250KB
- 其他 vendor chunks 各 <100KB
- 首屏加载只需 react-vendor + index，Monaco/syntax 延迟加载

**注意**：
- Monaco 已通过 `@monaco-editor/react` 懒加载，manualChunks 不会破坏懒加载
- react-syntax-highlighter 若被 ChatPanel 同步导入，需改为 `React.lazy(() => import(...))`
- 验证 `npm run build` 后检查各 chunk 体积

**验证**：`cd gui && npm run build` 输出中主包 <500KB，无 chunk 超过 600KB 警告

#### 2.3 E2E 测试基建（Playwright + 烟雾测试）

**挑战**：Tauri 应用非浏览器应用，Playwright 无法直接驱动 Tauri webview。采用 **Vite dev server + mock Tauri API** 方案：Playwright 驱动 Vite dev server（`http://localhost:1420`），在页面加载前注入 mock 替换 `@tauri-apps/api/core` 的 `invoke` 和 `event` 的 `listen`。

**新增文件**：

1. **`gui/package.json`** — 新增 devDependency：
   ```json
   "@playwright/test": "^1.40.0"
   ```
   新增 script：
   ```json
   "test:e2e": "playwright test",
   "test:e2e:ui": "playwright test --ui"
   ```

2. **`gui/playwright.config.ts`** — Playwright 配置：
   - `webServer`: 启动 `npm run dev`，等待 `http://localhost:1420`
   - `testDir`: `./e2e`
   - `use.baseUrl`: `http://localhost:1420`
   - `projects`: Chromium only（桌面应用仅需 Chromium）

3. **`gui/e2e/mock-tauri.ts`** — Tauri API mock 注入器：
   ```ts
   import { Page } from "@playwright/test";

   export async function mockTauriAPI(page: Page) {
     await page.addInitScript(() => {
       // @ts-ignore
       window.__TAURI_INTERNALS__ = {
         invoke: (cmd: string, args?: unknown) => {
           // 返回 mock 数据
           const mocks: Record<string, unknown> = {
             list_sessions: [],
             get_dashboard_stats: { /* ... */ },
             // ...
           };
           return Promise.resolve(mocks[cmd] ?? null);
         },
       };
     });
   }
   ```

4. **`gui/e2e/smoke.spec.ts`** — 烟雾测试（≥4 用例）：
   - 应用启动 → 标题栏显示 "CnCoder"
   - 侧边栏导航 → 4 个面板按钮可见（Chat/Files/Git/Memory）
   - 切换到 Settings 面板 → 显示模型选择器
   - 切换到 Dashboard 面板 → 显示统计卡片
   - 发送消息（mock invoke）→ 消息出现在聊天面板

**验证**：`cd gui && npx playwright test` 全过

**注意**：
- Playwright 安装浏览器需 `npx playwright install chromium`（~150MB）
- 若环境无网络或浏览器下载失败，标记 E2E 为可选阶段，不阻塞发布
- Vite dev server mock 方案不测 Tauri 后端，仅测前端 UI 流程

#### 2.4 文档与开发者体验

**文件清单**：

1. **`crates/cncoder-core/src/lib.rs`** — 顶部新增模块级 rustdoc：
   ```rust
   //! # CnCoder Core
   //!
   //! CnCoder 的核心引擎，包含：
   //! - **Agent Loop 状态机**：4 层上下文压缩、检查点回退、连续超时熔断
   //! - **会话管理**：JSON 权威源 + SQLite 元数据索引
   //! - **上下文管理**：Token 预算、智能选择、强制压缩
   //! - **记忆系统**：持久化记忆（FTS5）+ 检查点 + 上下文重建
   //! - **Subagent**：Fork 进程隔离 / Inline 模式
   ```

2. **`crates/cncoder-models/src/lib.rs`** — 模块 rustdoc（模型抽象层说明）

3. **`crates/cncoder-tools/src/lib.rs`** — 模块 rustdoc（工具系统说明）

4. **`crates/cncoder-sandbox/src/lib.rs`** — 模块 rustdoc（安全沙箱说明）

5. **`crates/cncoder-plugins/src/lib.rs`** — 模块 rustdoc（插件系统说明）

6. **`crates/cncoder-core/Cargo.toml`** — 取消注释 `readme = "README.md"` 并新建 `crates/cncoder-core/README.md`（简短说明 + 链接到根 README）

7. **`ARCHITECTURE.md`**（新建，根目录）— 架构文档：
   - 系统概览图（crates 依赖关系）
   - 各 crate 职责说明
   - GUI 前端架构（组件树 + 状态流）
   - 关键设计决策（Fork 进程隔离 / 上下文压缩管线 / 插件兼容层）

**验证**：`cargo doc --workspace --no-deps` 无错误，生成文档含模块说明

#### 2.5 阶段二收尾：版本 bump 0.1.17 → 0.1.18 + 质量门禁 + 提交

1. 11 个文件版本号 0.1.17 → 0.1.18
2. README.md 更新 v0.1.18 变更说明
3. CHANGELOG.md 新增 `[0.1.18]` 条目
4. 项目记忆更新（新增约束 / 移除已完成项）
5. 质量门禁四绿：
   - `cargo test --workspace`
   - `cargo clippy --workspace -- -D warnings`
   - `cd gui && npx tsc --noEmit`
   - `cd gui && npm run test`（≥80 用例）
6. Tauri 打包 0.1.18
7. Git 提交 + 推送 Gitee

## Assumptions & Decisions

1. **先发布 v0.1.17 再做 v0.1.18**：用户明确选择"先发布再提升"，锁定 v0.1.17 成果后再迭代
2. **前端测试不覆盖 ChatPanel/GitPanel/Editor/Terminal**：这 4 个组件复杂度高（大量 Tauri invoke + 异步状态机），测试成本远高于收益，留给后续迭代
3. **Bundle 优化用 manualChunks 而非动态 import 重构**：manualChunks 是零代码改动的配置级优化，动态 import 需重构组件导入方式风险更高
4. **E2E 用 Vite dev server + mock 方案**：tauri-driver 方案需额外安装 WebDriver、配置复杂且平台兼容性差；Vite dev server 方案可在 5 分钟内启动且覆盖 UI 流程
5. **Playwright 浏览器下载可能失败**：若 `npx playwright install chromium` 因网络失败，E2E 阶段标记为跳过，不阻塞 v0.1.18 发布
6. **rustdoc 仅补 crate 级 `//!`**：不逐模块补文档（工作量过大），仅补 5 个 lib.rs 顶部说明 + ARCHITECTURE.md
7. **Git 提交策略**：v0.1.17 一次提交（含全部未提交改动），v0.1.18 一次提交（四向提升 + 版本 bump）
8. **后台任务陈旧提醒忽略**：5 个 job 均已结束，系统提醒为陈旧状态，无需处理

## Verification Steps

### v0.1.17 发布验证
- [ ] `target/release/bundle/msi/CnCoder_0.1.17_x64_en-US.msi` 存在
- [ ] `target/release/bundle/nsis/CnCoder_0.1.17_x64-setup.exe` 存在
- [ ] `git log -1` 显示 v0.1.17 提交
- [ ] `git push` 成功推送到 Gitee

### v0.1.18 提升验证
- [ ] `cd gui && npm run test` ≥80 用例全过
- [ ] `cd gui && npm run build` 主包 <500KB
- [ ] `cd gui && npx playwright test` E2E 烟雾测试全过（或标记跳过）
- [ ] `cargo doc --workspace --no-deps` 无错误
- [ ] `ARCHITECTURE.md` 存在且含 crates 依赖说明
- [ ] `cargo test --workspace` 全绿
- [ ] `cargo clippy --workspace -- -D warnings` 0 警告
- [ ] `cd gui && npx tsc --noEmit` 无错误
- [ ] `target/release/bundle/` 含 0.1.18 安装包
- [ ] `git push` 成功推送 v0.1.18 到 Gitee

## 依赖关系与执行顺序

```
阶段一（发布 v0.1.17）──┐
                        ├──> 阶段二.1（前端测试）──┐
                        ├──> 阶段二.2（Bundle 优化）─┤
                        ├──> 阶段二.3（E2E 基建）───┼──> 阶段二.5（收尾：版本+门禁+打包+提交）
                        └──> 阶段二.4（文档）───────┘
```

- **阶段一必须先完成**：v0.1.17 提交推送后再开始 v0.1.18
- **阶段二.1/.2/.3/.4 可并行**：无相互依赖（测试 / 配置 / E2E / 文档独立）
- **阶段二.5 串行收尾**：依赖前 4 项完成
