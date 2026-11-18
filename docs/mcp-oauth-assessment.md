# MCP OAuth 价值/成本评估（2026-10-02）

> 结论先行：**当前不值得做。** 用户举的两个未来用例（浏览器测试、网络搜索）**都不需要 MCP OAuth**。
> 数据来源：`crates/sinocode-tools/src/mcp/`（原单文件 `mcp.rs`，已拆为目录）、`registry.rs`、`on_demand_mcp.rs`、
> `gui/src-tauri/src/plugin_catalog.rs` 及 Pi `packages/coding-agent/src/extensions/mcp/`。

---

## 1. 先拆问题：OAuth 只属于哪一类 MCP 服务器

MCP 服务器按传输与认证分两类，**这是判断价值的关键分界线**：

| 类型 | 传输 | 认证 | 典型代表 | 是否需要 OAuth |
|---|---|---|---|---|
| **本地 stdio** | 启动子进程，stdin/stdout | 无 | Playwright、filesystem、memory、git、mock | **不需要** |
| **远程 HTTP** | HTTP POST + SSE | Bearer token | Linear、Sentry、GitHub、Notion | **需要**（除非手工粘贴长期 token） |

**OAuth 只对第二类有意义。** 第一类根本不涉及认证流程。

---

## 2. 用户举的两个用例，分别属于哪一类

### 2.1 网络搜索 —— **连 MCP 都不需要**

SinoCode **已内置**网络工具，注册表里就有（`registry.rs:700` / `:719`）：

```
web_search
web_fetch
```

零配置、零认证、零 MCP。**这条完全落在 MCP OAuth 之外。**

### 2.2 浏览器测试 —— 用 MCP，但**是 stdio，不需要 OAuth**

SinoCode 没有原生浏览器工具，浏览器能力明确走 MCP——注册表里对 Playwright 做了特判
（`registry.rs:330-331`）：

```rust
if server.contains("playwright") {
    if tool.starts_with("browser_") { … }
}
```

而 `@playwright/mcp` 是 **stdio 本地服务器**（`npx @playwright/mcp`），属第一类。
**所以浏览器测试也不需要 OAuth。**

---

## 3. 那 OAuth 到底服务谁？—— 远程 SaaS MCP

只有当用户想接 **Linear / Sentry / GitHub / Notion 这类远程 MCP** 时才需要。
这部分能力 SinoCode 现在到哪一步了：

| 能力 | 现状 | 证据 |
|---|---|---|
| HTTP 传输 | ✅ 已实现（含 SSE 响应解析） | `mcp.rs:55-63`（`McpTransportConfig::Http`）、`:1274-1311` |
| 自定义请求头 | ✅ 已支持，可手工塞 `Authorization: Bearer …` | `mcp.rs:61` |
| 按需 MCP 走远程 | ✅ 机制在（`set_table` 接受任意 transport） | `on_demand_mcp.rs:39/65/122` |
| 插件目录里的远程服务器 | ✅ 生产代码构造 Http transport | `gui/src-tauri/src/plugin_catalog.rs:45` |
| **OAuth 授权流程** | ❌ **完全没有** | `McpServerConfig`（`mcp.rs:72`）无任何 auth 字段；全仓 `mcp.*oauth` 零结果 |
| **凭证存储/刷新** | ❌ 无 | — |

**即**：远程 MCP **能连**，但用户必须自己想办法搞到 token 并手工填进 headers。
对 Linear/Sentry 这类 token 会过期的服务，几个月后必然要重填一次。

> 注：`sinocode-models/src/auth.rs` 已有 OAuth 工程能力（模型提供商登录用），
> **说明项目不缺 OAuth 经验，缺的是 MCP 场景的 PKCE / 动态客户端注册 / 浏览器回调这一套**。

---

## 4. 成本估算

Pi 侧实现规模（`packages/coding-agent/src/extensions/mcp/`）：

| 文件 | 行数 |
|---|---:|
| `oauth.ts` | 461 |
| `index.ts` | 1,181 |
| `runtime.ts` | 473 |
| `cli.ts` | 610 |
| `tools.ts` | 326 |
| 其余 | ~860 |

其中**纯 OAuth 部分约 461 行**，但要真正可用还需连带：

- OAuth 授权流程（PKCE + 动态客户端注册 + 本地回调端口）
- **凭证按服务器名+URL 存储**（Pi 5806068c2：同 URL 不同账号要能分别登录）
- **step-up 授权保留已授予 scope**（Pi e529a82c9：否则反复要求重新登录）
- 空/`null` 可选字段视为缺失（Pi 8ce69e9d2）
- `authServerMetadataUrl` + RFC 9207 `iss` 校验（Pi d850edee9）
- GUI 侧的登录入口与状态展示

SinoCode 侧还要额外做：Tauri 命令、设置面板、前端状态、凭证文件权限。

**保守估计 1,500–2,500 行改动**，且集中在「安全敏感 + 无测试先例」的区域。

---

## 5. 价值 / 成本对照

| 维度 | 评估 |
|---|---|
| **用户当前明确用例**（浏览器测试、网络搜索） | **用不上**。一个走 stdio MCP，一个连 MCP 都不需要 |
| 触发条件 | 仅当用户要接**远程 SaaS MCP** 时 |
| 缺失的严重性 | 中。用户可手工填 token 绕过，只是会过期 |
| 是否有替代方案 | **有**：① 手工 Bearer header（已支持）；② 让模型提供商 token 当 bearer（Pi 的 `"auth": {"provider": …}`）；③ 等该 MCP 提供长期 token |
| 实施风险 | 高。认证/凭证是安全敏感区，SinoCode 无先例、无一致性测试套件 |
| 机会成本 | 高。同样工时投在 §3 死代码接线 / `step_execute` 补漏上，收益更确定 |

---

## 6. 建议

**现在不做。** 理由：用户设想的两个用例都不落在 OAuth 覆盖范围内，而真正的受益方
（远程 SaaS MCP）目前没有明确需求信号。

**满足以下任一条件再启动**：

1. 有真实用户提出「要接某个远程 MCP（Linear/Sentry/GitHub…），手工填 token 太麻烦」
2. 决定把「远程 MCP 生态接入」作为产品卖点，那属于产品战略而非工程补强
3. 出现无法用静态 token 绕过的场景（如某服务强制 OAuth 且 token 生命周期极短）

**低成本先手（若想留个口子）**：先在 `McpServerConfig` 增加 `auth: Option<…>` 占位字段
与文档说明，让用户知道"目前只支持静态 header"。这比直接实现 OAuth 划算得多，
且未来加 OAuth 时不必改配置格式。

---

## 附：Pi 在这块的最近改动（供将来参考）

Oct 1 一天内 Pi 连做 4 个 MCP OAuth 加固提交，说明它是**活跃维护且踩坑多**的领域：

| 提交 | 内容 |
|---|---|
| `5806068c2` | 凭证按「服务器名 + URL」存储 |
| `e529a82c9` | step-up 授权保留已授予 scope |
| `8ce69e9d2` | 空/`null` 可选 OAuth 字段视为缺失 |
| `d850edee9` | `oauth.authServerMetadataUrl` + RFC 9207 `iss` 校验 |
| `a4715ec9b` | CI 跑官方 MCP 客户端一致性测试套件 |

**将来若要实现，建议先引入 Pi 那种「一致性测试套件」**（同一套测试约束多个后端/场景），
否则 OAuth 的边界条件（空字段、scope 合并、token 过期）很难靠手写用例覆盖全。
