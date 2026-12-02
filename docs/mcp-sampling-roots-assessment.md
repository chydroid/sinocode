# 立项：MCP 客户端 sampling/roots 能力声明与反向请求处理

- 状态：方案 A 已实施（2026-12-02）；方案 B/C 待独立立项
- 日期：2026-12-02
- 关联代码：`crates/sinocode-tools/src/mcp/mod.rs:731-744`、`:1419-1432`
- 既有记录：`docs/bug-audit-2026-11-29.md:29`（观察项 B，原结论「不修」）

## 1. 结论

客户端在 stdio 与 HTTP 两条 `initialize` 路径都声明了 `sampling`、`roots.listChanged`、`logging`。其中 `logging` 有真实处理（`notifications/message`，`mod.rs:438-454`）；`sampling` 与 `roots` 没有任何反向请求处理入口：

- stdio：常驻 reader 把任何带 `method` 的入站消息（包括带 `id` 的 server→client 请求）一律交给 `handle_stdio_notification`（`stdio_reader.rs:181-182`）。该函数只处理 4 类通知，未知方法走 `_ => {}`（`mod.rs:464`），且从不写回 JSON-RPC 响应。
- HTTP：POST 响应体与 SSE 事件里的 `method` 只用于 `observe_notification`（`mod.rs:1550-1552`、`:1607-1618`），同样不响应。

因此声明这些能力会诱导 server 发起 `sampling/createMessage`、`roots/list` 反向请求，而客户端会静默丢弃，server 侧只能等待超时。推荐：先移除 `sampling`/`roots` 声明（协议诚实、零功能损失），把完整实现作为独立特性立项。

## 2. 证据

| # | 位置 | 内容 |
|---|---|---|
| 1 | `crates/sinocode-tools/src/mcp/mod.rs:731-744` | stdio `initialize` 声明 `sampling: {}`、`roots: { listChanged: true }`、`logging: {}` |
| 2 | `crates/sinocode-tools/src/mcp/mod.rs:1419-1432` | HTTP `initialize` 同样的三项能力声明 |
| 3 | `crates/sinocode-tools/src/mcp/stdio_reader.rs:181-182` | 入站消息判定：`id` 为空 **或** 带 `method` 即走通知通道——带 `id` 的 server→client 请求也被归入通知 |
| 4 | `crates/sinocode-tools/src/mcp/mod.rs:377-467` | `handle_stdio_notification` 只处理 `notifications/cancelled`、`notifications/progress`、`notifications/message`、`notifications/tools/list_changed`，其余 `_ => {}`；全程无 stdout 写响应 |
| 5 | `crates/sinocode-tools/src/mcp/mod.rs:438-454` | `notifications/message` 有实际处理（日志级别映射），故 `logging` 声明是真实能力 |
| 6 | `crates/sinocode-tools/src/mcp/mod.rs:1550-1552`、`:1607-1618` | HTTP 入站 `method` 仅记录工具表代次，不处理反向请求 |
| 7 | `docs/bug-audit-2026-11-29.md:29` | 原审计已记录该问题，结论「不修」 |
| 8 | `scripts/integration_test_skill.ps1:130-140` | 集成脚本中的能力声明来自 mock 客户端自身，不校验本客户端的声明 |
| 9 | `scripts/check-wiring.ps1:167-168` | 接线 needle `"listChanged": true` 指向 MCP **server 侧** `tools.listChanged`（`mcp_server.rs:414`），与客户端 `roots.listChanged` 无关 |

## 3. 影响评估

- 协议正确性：`capabilities` 是客户端对 server 的契约。声明未实现的能力属于虚报，会让 server 走不可用路径。
- 具体表现：
  - 支持 roots 的 server（典型如 filesystem MCP）可能先调 `roots/list` 选择根目录，等待客户端响应直到超时，再回退到自身配置，表现为启动/首次工具调用变慢。
  - 支持 sampling 的 server 可能请求客户端代跑推理，同样等待超时。
- 现有测试不受影响：集成脚本是 mock 客户端自行声明能力；接线门禁的 needle 在 server 侧，与本次改动不相交。

## 4. 方案对比

| 方案 | 做法 | 优点 | 缺点 | 结论 |
|---|---|---|---|---|
| A. 移除 `sampling`/`roots` | 两条 `initialize` 只保留 `logging` | 两处各删几行；协议诚实；server 不再走不可用路径；零功能损失（本就不支持） | 失去 server 主动请求的可能（本也未实现） | **推荐，立即** |
| B. 实现 `roots/list` | 处理反向请求，返回工作区根；目录变化时发 `notifications/roots/list_changed` | 对 filesystem 类 server 更友好 | 需要反向请求通道与 stdin 写句柄；需定义根集合语义；stdio 单流下要避免与请求侧写竞争 | 独立特性，按需 |
| C. 实现 `sampling/createMessage` | 把 server 请求路由到 AgentLoop/模型 | 支持 server 驱动的推理 | 成本、权限、递归调用风险；需模型选择与审批策略；改动大 | 不急于做 |
| D. 保持现状 + 文档注明 | 只补文档 | 零改动 | 虚报仍在，server 仍会超时；相比 A 无优势 | 不采用 |

推荐路径：**A 立即执行；B/C 分别作为独立特性，按真实需求排期。**

## 5. 实施步骤（方案 A）

1. `crates/sinocode-tools/src/mcp/mod.rs:733-739`：删除 `sampling`、`roots`，只保留 `logging`。
2. `crates/sinocode-tools/src/mcp/mod.rs:1421-1427`：同样处理。
3. 单测：对两条 `initialize` 的 params 断言 `capabilities` 不含 `sampling`/`roots`（理想为恰好 `{"logging": {}}`）。stdio 侧可复用现有 duplex 测试基建（`crates/sinocode-tools/src/mcp/tests.rs`）；HTTP 侧断言构造的请求体字段。
4. 文档：`docs/mcp-conformance.md` 增加「客户端能力声明」小节，明确当前只支持 `logging` 通知；在 `docs/bug-audit-2026-11-29.md` 观察项 B 旁标注本立项结论。
5. 可选加固（独立小项）：对未知的 server→client 请求回 `-32601 Method not found`，避免不守规矩的 server 静默挂起。该改动需要 reader 侧拿到 stdin 写句柄，必须遵循「stdio 只允许一个常驻 reader 独占 stdout」契约，并避免与请求侧写 stdin 竞争；建议在 A 合入后单独评估。

## 6. 验收标准

- `cargo test -p sinocode-tools --lib` 全绿
- `cargo test -p sinocode-tools --test mcp_conformance` 通过
- `cargo test -p sinocode-tools --test mcp_server_protocol` 通过（server 侧时序契约不受影响）
- `cargo clippy -p sinocode-tools --all-targets -- -D warnings` 零告警
- `pwsh ./scripts/check-wiring.ps1` 通过（server 侧 `listChanged` needle 不受影响）

## 7. 风险与回滚

- 风险：个别 server 依赖客户端 roots 才能工作；移除声明后它们会回退到自身配置，这是标准行为，不会破坏协议。
- 回滚：恢复两条 `initialize` 字段即可，无持久化/协议版本影响。

## 8. 与既有「不修」结论的关系

`docs/bug-audit-2026-11-29.md:29` 的「不修」理由是 stdio 单流限制。该理由约束的是**完整实现反向请求**；而「移除虚报」不涉及反向请求通道，成本极低且能消除 server 超时。因此建议把原结论细化为：

- **移除虚报：做**（方案 A，已实施）
- **完整实现 sampling/roots：暂不做**（B/C 独立立项）

## 9. 实施记录（2026-12-02）

- `crates/sinocode-tools/src/mcp/mod.rs:102-118`：新增 `client_initialize_params()`，stdio 与 HTTP 共用。
- `crates/sinocode-tools/src/mcp/mod.rs:749`、`:1422`：两条 `initialize` 改用该函数，`capabilities` 只保留 `logging`。
- `crates/sinocode-tools/src/mcp/tests.rs:16-27`：新增 `test_client_initialize_capabilities_only_logging`，断言能力表恰为 `{"logging": {}}`。
- 验证：目标测试通过；`cargo test -p sinocode-tools --test mcp_conformance` 1 passed；`cargo test -p sinocode-tools --test mcp_server_protocol` 3 passed。
