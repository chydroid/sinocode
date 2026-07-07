//! 上下文构建模块
//!
//! 对应 codegraph 的 src/context/
//!
//! 结合 FTS5 全文搜索与图遍历，为任务构建丰富的代码上下文。
//!
//! ## 模块结构
//!
//! - [`index`]：ContextBuilder —— 上下文构建核心
//! - [`formatter`]：格式化器 —— Markdown / JSON / 树形输出

pub mod index;
pub mod formatter;

pub use index::{ContextBuilder, extract_symbols_from_query};
pub use formatter::{format_context_as_json, format_context_as_markdown, format_subgraph_tree};
