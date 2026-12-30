# 安全政策

> 本文件描述 SinoCode 的漏洞报告方式、安全边界与供应链约束。
> 它是工程约定，不是安全认证或审计结论；集成本项目到生产环境前请自行评估。

## 1. 受支持的版本

只对**最新发布版本**提供安全修复。版本号唯一源是根 `Cargo.toml` 的
`[workspace.package].version`，由 `scripts/sync-version.ps1` 同步到各处，
发版流程见 `AGENTS.md` §3。旧版本请升级后再报告。

## 2. 报告漏洞

请通过 Gitee 仓库（`chydroid/sinocode`）的**私有渠道**（站内信或私有 Issue）
联系维护者。**不要**在公开 Issue、讨论区或提交信息里贴 PoC、密钥、令牌或
可利用细节；这类信息会先被移除再转到私有渠道处理。

一份有用的报告应包含：受影响版本、复现步骤、实际与预期行为、影响面判断，
以及（可选）建议的修复方向。维护者确认后会在非公开分支修复，随下一个
发布版本一起提供；本项目不承诺固定响应时限。

## 3. 安全模型与边界

| 主题 | 现状 |
|---|---|
| 数据外发 | 默认不发送遥测。早期 `telemetry` 模块因从未接线已删除；会话轨迹 `trajectory.rs` 是**本地** JSONL 审计流，当前无对外读取 API。 |
| 权限与执行 | 工具执行受沙箱与审批约束，危险命令需确认；具体档位以 CLI / GUI 权限设置呈现，见 `docs/sdk.md` 与 `docs/rpc.md` 的接口边界。Pi 参考实现无内置权限系统，本项目的权限面是有意保留的能力，不应为对齐而削弱。 |
| 密钥 | API Key 来自环境变量或本地配置文件（见 `AGENTS.md` §3 的配置分层），不写入会话消息；日志落盘前由 `RedactingWriter` 抹掉 URL 的整段 query，避免带签名的链接泄漏。 |
| MCP | HTTP 传输只支持静态 header，**OAuth 未实现**（评估结论见 `docs/mcp-oauth-assessment.md`）。连接远程 MCP 时不要把长期令牌写进可共享的配置文件。 |
| 扩展 | `extension-wasm` feature 有意默认关闭（体积与安全边界，见 `AGENTS.md` §2），发布二进制不含 WASM 扩展。 |
| 本地服务 | `sinocode-server` 是本地控制面，契约见 `docs/rpc.md`。如需让它监听非回环地址，必须自行加认证与访问控制——该服务器不提供公网部署所需的鉴权体系。 |

## 4. 依赖与供应链

- `Cargo.lock` 与 `gui/package-lock.json` 均纳入版本库。依赖声明使用 caret
  范围以便接收兼容的安全补丁，**精确版本由锁文件固定**，不逐项 exact-pin。
- CI 的 `Reproducible Dependencies` job 校验锁文件入库、
  `cargo metadata --locked`（**不带 `--no-deps`**：实测 `--no-deps` 会跳过
  锁文件校验，工作区版本漂移仍返回 0）与 `cargo check --locked`。
  GUI 侧由 `gui-checks` 的 `npm ci` 保证 manifest 与锁文件一致。
- 另有 `Security Audit`（rustsec）、`MSRV`、`Clippy -D warnings`、
  `Wiring Contracts`、`GUI E2E` 与 MCP 一致性基线等门禁。
- GitHub Actions 使用官方 action 的大版本 tag（如 `@v4`），由维护者跟进升级；
  如需逐提交 SHA 固定，应作为独立供应链立项并配套自动更新机制。

### 4.1 审计门禁（RUSTSEC）

`Security Audit` job 用 `rustsec/audit-check@v2` 跑 `cargo audit`，判定口径：

- **漏洞（vulnerabilities）必须为 0**，否则 job 失败；不允许用 ignore 清单掩盖。
- `unmaintained` / `unsound` / `yanked` 属于 warning，`audit-check` 不会因它们
  失败，但维护者仍需逐条确认并在本节留档。

截至本仓库当前锁文件：vulnerabilities = 0，warning = 11。能通过兼容升级消除的问题一律
升级（该版本：rusqlite 0.32→0.43 修 SQLite CVE、tract 0.21→0.22 修整数溢出、
锁定 h2 0.4.21；serde/serde_core/serde_derive 1.0.229→1.0.230 消除 3 条 yanked
warning，即 v1.0.681 CI「16 warnings」与本文档基线 13 的差值）；上游固定旧依赖且
无修复版本的，用 `third_party/` 本地补丁并在根 `Cargo.toml` `[patch.crates-io]`
写明摘除条件（如
`wecom-aibot-rust-sdk` 的 reqwest 0.11→0.12，消除无修复版本的 h2 0.3）。

v1.0.699：RUSTSEC-2026-0724（zbus ≤5.19.0 D-Bus DoS，修复版仅 >=6.9.0，5.x 无
backport release）经 tauri-plugin-notification 2.8.x 的 `zbus ^5` 引入。上游迁移
PR（plugins-workspace#3792）未发版，按同一模式 vendor
`third_party/tauri-plugin-notification-patched`（套用该 PR，zbus 下限收紧到 6.9、
notify-rust 4.18→4.19），顺带消除 zvariant / zvariant_derive / zbus_names 3 条
unmaintained warning（RUSTSEC-2026-0370/0371/0372），基线 13 → 10。

v1.0.705：RUSTSEC-2026-0740（zbus < 6.10.0 单条 D-Bus 消息可致 3 GiB 内存耗尽、
断连或 panic，2026-12-29 披露）为 v1.0.704 发布当天新出现的漏洞公告，同一条
zbus 链。经 `cargo update -p zbus --precise 6.11.0` 把 zbus 6.9.0 → 6.11.0
（连带 zbus_macros 6.11.0、zbus_utils 6.2.1、zocket 0.3.0、zruntime 0.3.1），
并把 `third_party/tauri-plugin-notification-patched` 的 zbus 下限 6.9 → 6.10
（公告 patched 为 `^5.19.2` / `>= 6.10.0`）；`cargo audit` 0 vulnerabilities。
同日 cargo-audit 新增 1 条 yanked warning（`field-offset 0.3.6`，来自 gtk
0.18.2 ← muda ← tauri，仅 Linux GTK 构建），基线 10 → 11。

关键基线变更记录：v1.0.705 后待观察。

剩余 11 条 warning 来自直接/间接依赖，暂不阻塞发布：

| 依赖 | 来源 | 现状 |
| --- | --- | --- |
| `lru 0.12.5`（2 条 unsound） | ratatui 0.29 → lru | 修复需 ratatui 0.30 大版本升级，影响 CLI 渲染层，另行立项 |
| `glib 0.18.5`（unsound） | Linux GTK 栈（tauri） | 仅 Linux 构建；修复需 GTK 0.20 链整体升级 |
| `field-offset 0.3.6`（yanked） | Linux GTK 栈（tauri → muda → gtk 0.18.2） | 仅 Linux GTK 构建；上游 yanked 无可用替代版本，待 gtk 链升级后消除 |
| `chrono`、`paste`、`proc-macro-error`、`rustls-pemfile`、`unsafe-libyaml`、`anymap2`、`number_prefix` | 各直接/间接依赖 | unmaintained，暂无可用替代版本；无已知可利用路径 |

## 5. 已知限制（不构成承诺）

- MCP OAuth 未实现；stdio MCP 客户端无常驻 reader，`tools/list_changed`
  在空闲时段不保证实时（见 `docs/mcp-conformance.md` §6）。
- 官方 `@modelcontextprotocol/conformance` 未接入，CI 跑的是离线自建的
  协议回归基线；两者覆盖面不同，不能互相替代（同文档 §3-4）。
- `trajectory` 无对外读取端点；`--mode rpc` 与 HTTP 控制面的能力边界见
  `docs/rpc.md`、`docs/json.md`。
