//! 图遍历与查询层
//!
//! 对应 codegraph 的 src/graph/
//!
//! 提供两种图操作组件：
//! - [`GraphTraverser`]：底层图遍历算法（BFS/DFS、callers/callees、影响半径、最短路径）
//! - [`GraphQueryManager`]：高层查询（节点上下文、文件依赖、循环依赖、死代码检测）

pub mod queries;
pub mod traversal;

pub use queries::GraphQueryManager;
pub use traversal::GraphTraverser;
