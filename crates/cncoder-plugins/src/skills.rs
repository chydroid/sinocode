// =============================================================================
// CnCoder Plugins - Skills 系统
// =============================================================================
// Skills 是按需加载的工作流知识。
// 借鉴 Claude Code 的 Progressive Disclosure 设计：
//   - SKILL.md: 描述符常驻上下文（精简为"何时使用我"）
//   - supporting files: 完整内容按需加载
//   - scripts: 确定性脚本，不依赖模型判断
// =============================================================================

use serde::{Deserialize, Serialize};

/// Skill 元数据（常驻上下文）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillMetadata {
    /// Skill 名称（唯一标识）
    pub name: String,

    /// Skill 描述（精简为"何时使用我"）
    pub description: String,

    /// Skill 版本
    pub version: String,

    /// 是否禁止模型自动调用（有副作用的 Skill 应设为 true）
    pub disable_model_invocation: bool,

    /// 分类标签
    pub tags: Vec<String>,

    /// 作者
    pub author: Option<String>,
}

/// Skill 完整定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skill {
    /// 元数据
    pub metadata: SkillMetadata,

    /// SKILL.md 内容（工作流定义）
    pub content: String,

    /// 支持文件路径列表
    pub supporting_files: Vec<String>,

    /// 脚本路径列表
    pub scripts: Vec<String>,
}

impl Skill {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            metadata: SkillMetadata {
                name: name.into(),
                description: description.into(),
                version: "1.0.0".to_string(),
                disable_model_invocation: false,
                tags: Vec::new(),
                author: None,
            },
            content: String::new(),
            supporting_files: Vec::new(),
            scripts: Vec::new(),
        }
    }

    pub fn with_content(mut self, content: impl Into<String>) -> Self {
        self.content = content.into();
        self
    }
}

/// Skill 类型
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillType {
    /// 检查清单型（质量门禁）
    Checklist,
    /// 工作流型（标准化操作）
    Workflow,
    /// 领域专家型（封装决策框架）
    DomainExpert,
}