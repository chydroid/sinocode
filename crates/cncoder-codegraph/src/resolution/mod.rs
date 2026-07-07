//! 引用解析模块
//!
//! 对应 codegraph 的 src/resolution/index.ts
//!
//! 将提取阶段产生的未解析引用（`UnresolvedReference`）解析为实际的图边。
//! 解析策略（按优先级）：
//!
//! 1. **限定名精确匹配** — `Type::method` 直接与 `qualified_name` 比较
//! 2. **方法调用模式** — `Type.method` / `Type::method` 匹配 `Type::method` 限定名
//! 3. **精确名称匹配** — `reference_name` 与节点 `name` 比较（排除 Import 节点）
//!
//! 解析成功后创建对应的边（Calls/References/Imports/Extends/Implements），
//! 并从 `unresolved_refs` 表中删除已解析的引用。

mod resolver;

pub use resolver::{ReferenceResolver, ResolutionStats};
