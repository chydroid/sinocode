// =============================================================================
// CnCoder Plugins - Subagents 系统
// =============================================================================

use serde::{Deserialize, Serialize};

/// Subagent 类型
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubagentType {
    Explore,
    Plan,
    GeneralPurpose,
    Review,
    Test,
    Translate,
    Custom(String),
}

/// Subagent 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentConfig {
    pub name: String,
    pub subagent_type: SubagentType,
    pub description: String,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub model: Option<String>,
    pub max_iterations: Option<usize>,
}