# 代码地图 / Repo Map：Pi 对照结论与决策记录

> 日期：2026-11-05 · 触发：用户要求「研究 Pi 的代码 map 功能，看本项目借鉴情况并补齐相关功能」
> 结论一句话：**Pi 没有代码地图功能可借鉴；本项目 v1.0.455 已刻意撤回静态 repo_map 注入。
> 本次的「补齐」是让遗留的 GUI 死桩真正可用（按需 `search_symbols`），并清理过时文档，
> 而不是重新引入预建索引。**

---

## 1. Pi（`D:\develop\pi`）实证：不存在 code map 特性

对 `packages/coding-agent`、`packages/agent`、`packages/ai`、`packages/mcp`、
`packages/codemode`、`packages/tui`、`apps/p2`、`AGENTS.md`、`README.md`、
`.pi/` 做了穷举式检索，结论：

| 检索项 | 结果 |
|---|---|
| `/map` / `/codemap` / `/repomap` / `/outline` / `/symbols` / `/structure` 命令 | **零** |
| `code map` / `codemap` / `repo map` / `repository map` / `codebase map` / `repomap` 运行时代码 | **零**；仅 `packages/coding-agent/CHANGELOG.md:6141` 一句历史文档说明、`packages/env/docs/semantics.md:12` 的「错误码映射」（无关） |
| tree-sitter / ctags / LSP / AST / `textDocument/documentSymbol` / 符号索引 / 依赖图 / import 图 | **零**；无相关 npm 依赖，无 LSP client |
| 注入系统提示的「压缩结构概览」 | **零**；`system-prompt.ts:128-192` 枚举了全部 section，只有 `cwd`（路径字符串）与 `AGENTS.md` 文本 |
| 缓存/增量的仓库结构构建器 | **零**；`ls.ts`（单目录 `readdir`）、`find.ts`（`fd` glob）、`grep.ts`（`rg`）全部每次打盘 |

Pi 的取向在 `README.md:19` 写得很直白：

> "Pi ships with powerful defaults but **skips features like sub-agents and plan mode**.
> Ask Pi to build what you want, or install a package that does it your way."

模型定位靠**按需工具调用**（`ls` / `find` / `grep` / `read` / `bash`），
加上人类写进 `AGENTS.md` 的说明；没有预计算的地图。

两个容易误判的近似物，精确区分：

- **`/tree`**（`slash-commands.ts:22`）= **会话/对话树**导航（`SessionTreeNode`），
  不是文件树；`docs/images/tree-view.png` 是会话树截图。
- **`apps/p2` 的 `FileIndex`**（`apps/p2/src/runtime/file-index.ts:27-33`、
  `plugins/file-index/worker.ts:10-120`）= **另一个 app** 的 `@`/Tab 文件名补全，
  元素只有 `{ path, dir }`，无符号/签名，从不喂给模型，1 秒惰性重建一次。
- **历史文档**：commit `0c1a9c309` 曾往 `AGENTS.md` 加过一段手写 ASCII 目录树
  `## coding-agent Code Map`，配套的 `DEVELOPMENT.md` 已删除，当前 checkout 里
  连这段文档都不存在了。它从来不是运行时特性。
- **示例扩展**：`examples/extensions/subagent/agents/scout.md`（让模型用 grep/find
  写一份侦察报告）与 `examples/extensions/dynamic-resources/dynamic.md`
  （提示词「Summarize the current repository structure」）都在 `examples/`，
  不随 `src/` 分发，且是 LLM 生成的散文，没有索引/缓存。

**结论：Pi 侧没有可「借鉴」或「补齐」的 code map 实现。**

---

## 2. 本项目（`D:\develop\sinocode`）现状：曾经有，刻意撤回

| 版本 | 事件 |
|---|---|
| ≤ v1.0.383 | `sinocode-codegraph` crate：符号索引 / 依赖解析；`repo_map` 工具与 `<repo_map>` 系统提示段 |
| v1.0.384 | tree-sitter 全家桶随 CodeGraph 移除（`Cargo.toml:145-147`）；`<repo_map>` 段自此恒为空 |
| v1.0.454 | 短暂加回 `generate_repo_map_summary()`（有界目录树，深度 5 / 400 条目 / 6000 字符，**只有目录名，无符号**）并注入 Tier2 |
| **v1.0.455** | **撤回**：`CHANGELOG.md:3045-3080`。理由：① GUI 每条消息重生成约 2k token；② agent 干活增删文件导致地图漂移、**系统性击穿前缀缓存**；③ 快照不完整且不可追问。替代方案定为 `list_directory(recursive=true)`（永远新鲜、可对子目录追问） |

撤回后遗留的**死桩**（本次修复的对象）：

- `gui/src/components/SymbolSearch.tsx:79` 与
  `gui/src/components/ChatPanel.tsx:2891` 调用 `invoke("search_symbols", …)`，
  但 `gui/src-tauri/src/` 里**没有**对应 `#[tauri::command]`，也不在
  `generate_handler!` 列表中 → 用户一用就报错。
- `gui/src-tauri/src/fs_watch.rs:1-13` 仍自称「repo map 索引失效」并 emit
  `repo_map_invalidated`，但已无索引可失效。
- `DEVELOPMENT.md:17` 列着不存在的 `sinocode-codegraph/` crate；
  `Cargo.toml:241` 注释仍写「CodeGraph 存储」。
- `docs/pi-benchmark-deep-dive-2026-10-24.md` **完全没有** code map / repo map
  章节或待办（269KB 全文检索为零）——所以本项不属于既有对标差距。

---

## 3. 本次「补齐」的口径与落地

遵循 Pi 的「给工具、不给预建地图」与本项目 v1.0.455 的决策，**不重新引入**
静态索引 / 系统提示注入 / 前缀缓存破坏。实际补齐的是让遗留 UI 真正可用：

### 3.1 新增按需 `search_symbols`（`gui/src-tauri/src/commands/fs.rs`）

- 每次查询**现场**遍历项目源码（`spawn_blocking`，不阻塞 tokio）；
- 有界：最多 2000 文件 / 单文件 256KB / 200 条结果；跳过隐藏目录与
  `node_modules`/`target`/`dist`/`build`/`__pycache__`/`vendor`；
- 轻量定义式识别（`parse_definition`，无正则/AST）：Rust `fn/struct/enum/trait/impl/mod`、
  TS-JS `function/class/interface/const`、Python `def/class`、Go `func/type`、
  以及可叠加修饰符（`export async function` / `pub unsafe fn`）；
- 返回 `SymbolInfo { name, qualifiedName, filePath, kind, startLine }`，
  与前端 `gui/src/types/index.ts:371` 完全对齐；
- **不缓存、不写盘、不注入系统提示**——这正是与已撤回的静态 repo_map 的区别；
- 已注册进 `generate_handler!`（`lib.rs`），两处 GUI 死桩恢复可用；
- 门禁：`symbol_search_tests` 3 项（15 种声明形态 / 非定义拒绝 / 扩展名边界）。

已知边界（刻意记录）：轻量行级识别不是语义索引，Go 带 receiver 的方法、
跨行声明、宏展开不保证覆盖；这是**补全**，不替代 LSP。

### 3.2 文档与注释订正

- `DEVELOPMENT.md`：目录树去掉不存在的 `sinocode-codegraph/`，补 `sinocode-watchdog/`，
  增加「关于代码地图 / Repo Map」说明段（含 Pi 对照结论）。
- `Cargo.toml:241`：SQLite 注释去掉「CodeGraph 存储」。
- `gui/src-tauri/src/fs_watch.rs`：模块头改为「项目文件变更通知」，保留
  `repo_map_invalidated` 事件名（前端 wire 契约，不重命名），明确当前无索引可失效。

### 3.3 刻意不做

| 不做 | 理由 |
|---|---|
| 恢复 `<repo_map>` 系统提示注入 | v1.0.455 已实证前缀缓存击穿；Pi 也无此特性 |
| 重建 tree-sitter / codegraph crate | 无需求牵引，且与 Pi 取向相反 |
| 给 `search_symbols` 加持久索引/缓存 | 会重新引入「快照漂移」；按需即可 |
| 重命名 `repo_map_invalidated` | 前端已有监听，纯破坏性变更 |
| 改 `docs/pi-benchmark-deep-dive-2026-10-24.md` | 该报告是唯一对标依据，但本就不含此主题，无需凭空补章节 |

---

## 4. 复核命令

```bash
# Pi 侧零命中的复现
cd /d/develop/pi
grep -rniE "code ?map|codemap|repo ?map|repomap|tree-?sitter|ctags" \
  packages/coding-agent/src packages/agent/src packages/ai/src --include='*.ts'
grep -n "skips features" README.md

# 本项目侧
cd /d/develop/sinocode
grep -rn "search_symbols" gui/src-tauri/src/lib.rs gui/src-tauri/src/commands/fs.rs
cargo test -p sinocode-gui --lib symbol_search_tests
```

## 5. 与同批改造的关系

本记录属于「参考 Pi 细心统筹」后的**口径修正**之一。同一批还修正了：
阶段 3（Pi 不做 per-message token 缓存，本项目 `ContextTokenAnchor` 已是同一口径）、
`set_project_root`（Pi 不 watch 指令文件，改显式 reload 快照）。详见
`performance-analysis.md` §9 与本报告开头的计划说明。
