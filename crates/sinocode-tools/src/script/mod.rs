//! script 工具：受限脚本求值，让模型在沙箱内完成过滤/聚合，只把摘要交给模型。
//!
//! 移植自 pi `packages/codemode` 的思想，实现栈按 Rust 生态重构。
//! 两阶段反向控制流：脚本内批量调用工具，只把过滤后的摘要回给模型。
//!
//! 现状：
//! - Phase 1：求值内核 + 资源上限 + 输出封顶（20 测试）
//! - Phase 2：`tools.invoke` 桥接，两阶段反向控制流（17 测试）
//! - Phase 3：宿主函数 `execute_script`，串起两阶段 + 白名单 + 输出封顶

pub mod bridge;
pub mod declarations;
pub mod engine;
pub mod host;
pub mod store;

pub use bridge::{OutputSink, ScriptTools};
pub use engine::{
    finalize_output, CallOutcome, ScriptEngine, ScriptError, ScriptLimits, ScriptOutcome,
};
pub use host::{execute_script, ScriptArgs};
pub use store::{ScriptStore, ScriptStoreView};

#[cfg(test)]
#[path = "engine_tests.rs"]
mod engine_tests;

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod bridge_tests;

#[cfg(test)]
#[path = "host_tests.rs"]
mod host_tests;

#[cfg(test)]
#[path = "store_tests.rs"]
mod store_tests;
