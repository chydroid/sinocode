// =============================================================================
// CnCoder Plugins - Slash Commands
// =============================================================================

use serde::{Deserialize, Serialize};

/// 斜杠命令定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub args: Vec<CommandArg>,
    pub handler: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandArg {
    pub name: String,
    pub description: String,
    pub required: bool,
}