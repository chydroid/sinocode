# 立项：Bearer Token 常量时间比较的长度侧信道

- 状态：已实施（2026-12-02）
- 日期：2026-12-02
- 关联代码：`crates/sinocode-server/src/main.rs:36-43`
- 关联调用：`crates/sinocode-server/src/main.rs:108`

## 1. 结论

`constant_time_eq` 的注释承诺「避免在长度不匹配时提前返回，从而不泄露密钥长度」，但 `subtle 2.6.1` 的切片实现明确在长度不等时提前返回。实际行为会通过响应时间泄露 `server_api_key` 的长度。

推荐方案：两侧先做 SHA-256 定长摘要，再对 32 字节摘要做 `ct_eq`。改动小、语义不变、长度不再泄露。

## 2. 证据

- 实现：`crates/sinocode-server/src/main.rs:40-43`

  ```rust
  fn constant_time_eq(a: &str, b: &str) -> bool {
      use subtle::ConstantTimeEq;
      a.as_bytes().ct_eq(b.as_bytes()).into()
  }
  ```

- 注释：同文件 `:36-39` 声称「避免在长度不匹配时提前返回」。
- 调用点：`crates/sinocode-server/src/main.rs:108`，比较请求 `Authorization: Bearer <token>` 与配置的 `server_api_key`。
- 认证启用条件：仅当配置了 `server_api_key`（`crates/sinocode-server/src/state.rs:38-39`，`crates/sinocode-server/src/main.rs:297`）。
- `subtle` 源码（锁定版本 2.6.1，见 `Cargo.lock`）：
  `C:\Users\CY\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\subtle-2.6.1\src\lib.rs:289-320`
  - `:294-296` 文档原文：`This function short-circuits if the lengths of the input slices are different.`
  - `:318-320` 实现：

    ```rust
    if len != _rhs.len() {
        return Choice::from(0);
    }
    ```

  即：长度不等时 O(1) 返回；长度相等时才逐字节常量时间比较。攻击者可区分「长度不对」与「长度对但内容不对」。

## 3. 影响评估

- 默认监听地址为 `127.0.0.1`（`crates/sinocode-core/src/config.rs:735-755` 的 `default_server_host`，`crates/sinocode-server/src/main.rs:276` 拼接、`:427` 绑定），本地攻击面有限。
- 若用户把 `server.host` 改为 `0.0.0.0` 或把服务暴露到不可信网络，长度侧信道会缩小在线爆破空间。在线爆破 Bearer Token 本身仍不现实，故定级 low。
- 真正的缺陷是「安全承诺与实现不符」：注释声称不泄露长度，实际泄露。正确性（等值判断）不受影响。

## 4. 方案对比

| 方案 | 做法 | 优点 | 缺点 | 结论 |
|---|---|---|---|---|
| A. 定长摘要 + ct_eq | 两侧 SHA-256，比较 32 字节摘要 | 不泄露长度；标准做法；改动小 | 每请求多两次 SHA-256（微秒级，可忽略） | **推荐** |
| B. 保持现状 + 改注释 | 承认长度泄露 | 零改动 | 安全承诺降级；token 长度可变时仍有侧信道 | 次选 |
| C. 填充到固定长度 | pad 到 max(len) 再 ct_eq | 不泄露长度 | 额外分配与长度处理，复杂且无优势 | 不采用 |
| D. 双 HMAC | keyed hash 比较 | 更强 | 需要密钥管理，过度设计 | 不采用 |

## 5. 实施步骤

1. `crates/sinocode-server/Cargo.toml` 增加 `sha2 = { workspace = true }`（根 `Cargo.toml:137` 已有 `sha2 = "0.10"`）。
2. 改写 `constant_time_eq`：

   ```rust
   fn constant_time_eq(a: &str, b: &str) -> bool {
       use sha2::{Digest, Sha256};
       use subtle::ConstantTimeEq;
       // subtle 的切片 ct_eq 在长度不等时提前返回
       // （subtle-2.6.1/src/lib.rs:294-320），直接比较原文会泄露长度。
       // 先做定长摘要，再对 32 字节做常量时间比较。
       let a_hash: [u8; 32] = Sha256::digest(a.as_bytes()).into();
       let b_hash: [u8; 32] = Sha256::digest(b.as_bytes()).into();
       a_hash.ct_eq(&b_hash).into()
   }
   ```

3. 单测（`crates/sinocode-server/src/main.rs` 现有 `#[cfg(test)]` 模块内）：
   - 相同字符串 → `true`
   - 相同长度、不同内容 → `false`
   - 不同长度（含相同前缀） → `false`
4. 文档：若 `SECURITY.md` 或 `docs/rpc.md` 描述认证时序，补充一句「先做定长摘要，不泄露 token 长度」。

## 6. 验收标准

- `cargo test -p sinocode-server` 全绿（含新增单测）
- `cargo clippy -p sinocode-server --all-targets -- -D warnings` 零告警
- 代码评审确认不再对原文直接调用 `ct_eq`

## 7. 风险与回滚

- 风险：SHA-256 碰撞在实际中不可行；性能开销为每请求两次哈希，可忽略。
- 回滚：还原函数与依赖即可，不影响协议或状态。

## 8. 实施记录（2026-12-02）

- `crates/sinocode-server/Cargo.toml` 增加 `sha2 = { workspace = true }`。
- `crates/sinocode-server/src/main.rs:36-47`：`constant_time_eq` 改为 SHA-256 定长摘要后比较。
- `crates/sinocode-server/src/main.rs:711`：新增 `test_constant_time_eq`，覆盖相等、同长不同内容、不同长度（含相同前缀）与空串。
- 验证：`cargo test -p sinocode-server` 46 passed；`cargo clippy -p sinocode-server -p sinocode-tools --all-targets --no-deps -- -D warnings` 通过。
