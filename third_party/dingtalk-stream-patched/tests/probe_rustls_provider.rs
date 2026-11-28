//! 回归说明（vendored 包不在 workspace，构建时不参与 `cargo test`）：
//!
//! 本 crate 的 reqwest 被补丁成 `rustls-no-provider`（见 SinoCode-PATCH.diff）。
//! reqwest 0.13 在该 feature 下若进程未装 provider，构建 Client 会
//! `panic!("No rustls crypto provider is configured...")`，而 `HttpClient` 又
//! `.expect("Failed to build HTTP client")` —— 钉钉渠道会一启动就崩。
//!
//! 修复位于 `src/transport/http.rs::ensure_rustls_provider()`。
//! 可执行断言在宿主侧：`gui/src-tauri/src/channel_connectors.rs` 的
//! `tests::dingtalk_http_client_build_does_not_panic` 与
//! `tests::dingtalk_client_build_installs_rustls_provider`（已做过删除修复后的
//! 负向验证：两条都会真实 FAILED 并打印 panic 文本）。
//!
//! 若将来把本包加入 workspace members，可在此处补 `#[test]` 直接构造 HttpClient。
