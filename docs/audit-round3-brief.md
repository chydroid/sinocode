# SinoCode 第三轮 Bug 审计任务书（新会话首条消息，全文粘贴）

## 目标
对 D:/develop/sinocode（Rust workspace + Tauri GUI）做第三轮全面 bug 审计：发现并记录 bug/潜在 bug → 逐项定性 → **只修确认是 bug 的项**（每项修复配能证明旧行为错误的回归测试）→ 自检全绿 → 用 scripts/publish.ps1 提交并打包发布新版本。

## 当前基线（2026-12-14）
- master @ 15309097「release v1.0.656」，工作树干净；Gitee release id=1450470（5 附件）与 GitHub release（200/draft=false/6 附件含 SHA256SUMS.txt）均已回读核对通过。
- 第一轮修复已随 v1.0.655 发布：C1/C1'（受限模式沙箱漏拦）、A1、GUI#5、A7、C3-C4、fs-1/fs-2、cli-A/cli-B、GUI#3/GUI#9。
- 第二轮修复已随 v1.0.656 发布：
  - A5：SSE ToolCallResult/ToolExecuted 缺 tool_name → server `handlers/chat.rs` 用 `pending_calls: VecDeque<(id,name)>` 从 Started 反查（对齐 CLI engine_adapter 口径）。
  - cli-D：`plugins/dsh.rs` `--profile` 吞子命令/选项 → 仅消费纯值（非 `-` 开头、非 `add`）。
  - GUI#10：同名并行工具卡互串 → `chatTransformers.ts` 去重/finished 改按 call_id（空 id 退回 name+running）。
  - GUI#11：`ChatPanel.tsx` 卸载不清 flushTimer → 卸载 useEffect 清理。
  - fs-3/4：GUI fs.rs 4 处遍历跟随目录符号链接 + grep 无大小上限 → `entry.file_type()` 不跟随 + 2 MiB 上限。
  - fs-5：rename 全路径 canonicalize 解析链接致越界 → `util.rs::validate_rename_source`（canonicalize 父目录 + 保留最后一段 + symlink_metadata）。
- 取证记录：docs/bug-audit-2026-11-29.md ~ docs/bug-audit-2026-12-14.md。**动手前先读这些文档**，已修/已定性项不重复立项。注意 `docs/bug-audit-*.md` 被 .gitignore 忽略，属本地取证文档，不随发布提交。

## 已定性「非 bug / 设计如此」（不要再立项）
- context 缓存签名混入 len+mtime：保存后必然失配触发重载，设计自洽。
- openai 非流式超时：由 `BODY_READ_TIMEOUT_SECS` 包裹（openai.rs:523-525 注释明确），设计如此。
- cli-C：`split_row("|  |").is_none()` 是既有契约，非 bug。
- 沙箱「全权」模式放行属设计（维护者确认）；只有**受限模式**下的漏拦才算 bug。
- AGENTS.md §6 已知技术债表全部项：MCP OAuth 挂起、task graph 阻塞回调、script 会话隔离、extension-wasm 有意默认关、模型元数据双源、deferred_tools 静态索引、`HookEvent::default_mode()` 零生产调用、Scheduler 只读派生视图等——动之前先读该表，别重复立项。

## 本轮建议审计区域（前两轮未覆盖或只浅覆盖，按优先级）
1. **provider 层**：路由/failover/重试/熔断/流式与非流式回退的边界（sinocode-models + core `stream_inference.rs` / `run_single.rs` 四分支）。
2. **会话持久化与条目树**：消息稳定 id 回填/整段重写继承、/resume、检查点 rewind、分支边界（`session_tree.rs`、会话存储、`carry_over_message_ids`）。
3. **MCP client/server**：stdio 单流常驻 reader、握手时序、list_changed 代次刷新、HTTP 传输、超时与取消。
4. **沙箱与审批**：受限模式权限判定、路径规范化、命令解析（CmdRaw 等）的绕过面。
5. **CLI TUI 与 GUI 状态**：渲染/输入/steering/斜杠命令边界；GUI 事件监听器清理、Tauri 命令错误处理、并发会话切换。
6. **updater 双源合并、watchdog、plugins hooks 生命周期**。
- ⚠️ **core 压缩路径（compaction）属 AGENTS.md 事故阈值区**：若发现确认 bug，独立立项 + 独立全量回归，不与本轮其它修复捆绑发布。

## 方法论（硬性要求）
- 用 run_subagents_parallel 派 explore 子代理按区域取证（一批 3-4 个，区域不重叠）；**主会话必须按 文件:行号 独立复核每一条**，不盲信子代理结论；子代理无写盘，声称「已修复」一律视为未落盘。
- **确定是 bug 才修**；存疑/设计取舍项只记录定性，零行为变更。
- 每项修复配回归测试：旧代码下失败、新代码下通过；Windows 无特权建符号链接等场景用条件跳过。
- 用 todo_write 跟踪多步任务；改前先读文件；验证后才宣称完成。

## 验证与发布（遵循 AGENTS.md §2/§3，此处只列要点）
- 分层验证：`cargo check -p <crate>` → `cargo test -p <crate> --lib <过滤>` → 全量；同一 target 不要并发两个 cargo 编译/测试（抢 build lock）。
- 注意 server 是二进制 crate：测试过滤要用真实模块路径（上轮 `chat::tests` 过滤命中 0 的教训，先 grep 测试模块名）。
- 提交前必跑：`pwsh ./scripts/preflight.ps1`（含 WSL Linux cfg clippy）、`cargo fmt --all -- --check`、`pwsh ./scripts/check-wiring.ps1`、`cd gui && npm run typecheck && npm run test`（禁止裸 vitest run）。
- 发布：`pwsh scripts/publish.ps1 -Version <下一版本>`（当前 1.0.656，预计 1.0.657，以根 Cargo.toml 为准）；先 `-WhatIf` 核对待提交清单；默认全量提交所有改动不论作者；**禁止 git add -A**（脚本精确暂存）。
- CHANGELOG.md 顶部新开 `## [X.Y.Z] — 日期` 段，写根因/证据/验证结果；版本号唯一源是根 Cargo.toml，其余由脚本同步。
- 发布后回读：Gitee 附件复核脚本内置；GitHub 用 `Invoke-WebRequest` 查 `https://api.github.com/repos/chydroid/sinocode/releases/tags/vX.Y.Z`（本机 curl 被拦截返回 000），应 200/draft=false/6 附件含 SHA256SUMS.txt；CI 异步，404 需每 2 分钟轮询（上轮约 35 分钟后命中）。PowerShell 命令在 Git Bash 里用单引号包裹防 $ 展开。
- 安全红线：禁 `git reset --hard` / `git checkout .` / `git clean -fd` / `git stash` / force push / `--no-verify`；删源码走 git rm 或回收站；只改自己文件用 `rustfmt --edition 2021 <file>`，避免 `cargo fmt --all` 带走他人未提交改动。

## 交付物
1. `docs/bug-audit-<日期>.md`：发现清单（文件:行号 + 证据 + 定性 + 修复状态），含存疑项定性表。
2. 确认 bug 的修复 + 回归测试，分层验证与完整质量门全绿。
3. CHANGELOG 新版本段 + 新版本发布 + Gitee/GitHub 双源回读通过。
4. 最终总结：逐项回答审计发现、修复清单、验证数据、发布回读结果、遗留风险与建议。
