// =============================================================================
// SinoCode Plugins - Skills 系统
// =============================================================================
// Skills 是按需加载的工作流知识。
// Progressive Disclosure 设计：
//   - SKILL.md: 描述符常驻上下文（精简为"何时使用我"）
//   - supporting files: 完整内容按需加载
//   - scripts: 确定性脚本，不依赖模型判断
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Skill 元数据（常驻上下文，轻量级）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillMetadata {
    /// Skill 名称（唯一标识）
    pub name: String,

    /// Skill 描述（精简为"何时使用我"）
    pub description: String,

    /// Skill 版本
    #[serde(default = "default_version")]
    pub version: String,

    /// 是否禁止模型自动调用（有副作用的 Skill 应设为 true）
    ///
    /// 兼容 Claude Code 前端的连字符写法 `disable-model-invocation`：
    /// 未加 alias 时该键会被 serde 静默忽略，导致「声明了禁止自动调用却仍被调用」。
    #[serde(default, alias = "disable-model-invocation")]
    pub disable_model_invocation: bool,

    /// 分类标签
    #[serde(default)]
    pub tags: Vec<String>,

    /// 作者
    #[serde(default)]
    pub author: Option<String>,

    /// 触发条件（用户输入包含这些关键词时触发该 Skill）
    #[serde(default)]
    pub triggers: Vec<String>,

    /// SKILL.md 文件路径（用于按需加载完整内容）
    #[serde(skip)]
    pub file_path: PathBuf,
}

/// 默认版本号
fn default_version() -> String {
    "1.0.0".to_string()
}

/// Skill 名称长度上限（超出保留但告警——影响列表展示与模型判断，不影响寻址）
const NAME_MAX_CHARS: usize = 64;
/// 描述长度上限（同上，告警不截断——截断会静默改写用户内容）
const DESCRIPTION_MAX_CHARS: usize = 1024;

/// 校验 Skill 元数据（§7.5 补齐项：名称/描述校验）
///
/// 两档处理：
/// - `Err(原因)`：**拒绝加载**（warn + 跳过）——name 为空、含路径分隔符或
///   空白（无法寻址，或可被拼进 `skill://` 路径做注入）；
/// - `Ok(warnings)`：**保留加载**但逐条告警——描述为空（模型按需加载靠
///   description 判断「何时使用我」，空描述的 skill 只能被显式点名）、
///   名字/描述超长（影响常驻上下文的质量）。
///
/// 刻意**不做**字符集/大小写强校验：Pi 校验 kebab-case（`skills.ts`），
/// 但 SinoCode 的 skill 名允许中文——生态差异，照抄会误伤中文 skill。
pub fn validate_metadata(meta: &SkillMetadata) -> Result<Vec<&'static str>, String> {
    let name = meta.name.trim();
    if name.is_empty() {
        return Err("name 为空（无法寻址）".to_string());
    }
    if meta.name.contains('/') || meta.name.contains('\\') {
        return Err(format!("name 含路径分隔符: {:?}", meta.name));
    }
    if meta.name.chars().any(char::is_whitespace) {
        return Err(format!("name 含空白字符: {:?}", meta.name));
    }

    let mut warnings = Vec::new();
    if meta.name.chars().count() > NAME_MAX_CHARS {
        warnings.push("name 超过 64 字符（影响列表展示与模型判断）");
    }
    if meta.description.trim().is_empty() {
        warnings.push("description 为空（模型按需加载无法判断何时使用，只能被显式点名）");
    } else if meta.description.chars().count() > DESCRIPTION_MAX_CHARS {
        warnings.push("description 超过 1024 字符（常驻上下文过大）");
    }
    Ok(warnings)
}

impl Default for SkillMetadata {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            version: default_version(),
            disable_model_invocation: false,
            tags: Vec::new(),
            author: None,
            triggers: Vec::new(),
            file_path: PathBuf::new(),
        }
    }
}

/// Skill 完整内容（按需加载）
#[derive(Debug, Clone)]
pub struct SkillContent {
    /// 元数据
    pub metadata: SkillMetadata,
    /// SKILL.md 正文内容（去除 front matter 后的部分）
    pub body: String,
}

impl SkillContent {
    /// 从文件加载完整技能内容
    ///
    /// 根据 metadata.file_path 读取 SKILL.md，解析 front matter 和正文。
    pub fn load(metadata: &SkillMetadata) -> std::io::Result<Self> {
        // SKILL.md 是用户手写的 Markdown；中文 Windows 编辑器可能存成 GBK，
        // 直接 read_to_string 会整份失败，技能被静默加载不到。
        let bytes = std::fs::read(&metadata.file_path)?;
        let content = sinocode_tools::decode_output(&bytes);
        let (front_matter, body) = parse_front_matter(&content);

        // 尝试从 front matter 解析元数据（覆盖传入的 metadata）
        let mut loaded_metadata = metadata.clone();
        if let Some(fm) = front_matter {
            if let Ok(parsed) = serde_yaml::from_str::<SkillMetadataPartial>(&fm) {
                if let Some(name) = parsed.name {
                    loaded_metadata.name = name;
                }
                if let Some(description) = parsed.description {
                    loaded_metadata.description = description;
                }
                if let Some(version) = parsed.version {
                    loaded_metadata.version = version;
                }
                if let Some(disable) = parsed.disable_model_invocation {
                    loaded_metadata.disable_model_invocation = disable;
                }
                if let Some(tags) = parsed.tags {
                    loaded_metadata.tags = tags;
                }
                if let Some(author) = parsed.author {
                    loaded_metadata.author = Some(author);
                }
                if let Some(triggers) = parsed.triggers {
                    loaded_metadata.triggers = triggers;
                }
            }
        }

        Ok(Self {
            metadata: loaded_metadata,
            body,
        })
    }
}

/// YAML front matter 的部分解析结构（所有字段可选）
///
/// 用于按需加载时从 SKILL.md 重新解析元数据。
#[derive(Debug, Clone, Deserialize)]
struct SkillMetadataPartial {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default, alias = "disable-model-invocation")]
    disable_model_invocation: Option<bool>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    triggers: Option<Vec<String>>,
}

/// 解析 YAML front matter 和正文
///
/// 返回 (front_matter, body)。
/// front_matter 为 Some(String) 当且仅当内容以 `---` 开头。
pub fn parse_front_matter(content: &str) -> (Option<String>, String) {
    // Windows 编辑器（记事本/PowerShell 5.1）保存的 UTF-8 常带 BOM（U+FEFF），
    // `trim_start` 不把它当空白：`\u{FEFF}---` 不以 `---` 开头，front matter
    // 被整体当成正文，技能元数据（name/description/triggers）全部解析失败。
    let trimmed = content.trim_start_matches('\u{FEFF}').trim_start();
    if !trimmed.starts_with("---") {
        return (None, content.to_string());
    }

    let rest = &trimmed[3..];
    // 跳过开头的换行
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    if let Some(end) = rest.find("\n---") {
        let front_matter = rest[..end].trim().to_string();
        // 跳过结束的 --- 和后续换行
        let after = &rest[end + 4..];
        let body = after.strip_prefix('\n').unwrap_or(after).to_string();
        (Some(front_matter), body)
    } else {
        (None, content.to_string())
    }
}

/// Skill 完整定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skill {
    /// 元数据
    pub metadata: SkillMetadata,

    /// SKILL.md 内容（工作流定义）
    ///
    /// 注意：按需加载模式下，此字段在初始加载时为空字符串，
    /// 完整内容通过 `PluginRuntime::load_skill_content` 按需加载。
    /// 测试代码或直接构造的 Skill 仍可设置此字段。
    #[serde(default)]
    pub content: String,

    /// 支持文件路径列表
    #[serde(default)]
    pub supporting_files: Vec<String>,

    /// 脚本路径列表
    #[serde(default)]
    pub scripts: Vec<String>,
}

impl Skill {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            metadata: SkillMetadata {
                name: name.into(),
                description: description.into(),
                ..Default::default()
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

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_skill_metadata_default() {
        let meta = SkillMetadata::default();
        assert_eq!(meta.version, "1.0.0");
        assert!(meta.triggers.is_empty());
        assert!(meta.file_path.as_os_str().is_empty());
    }

    #[test]
    fn test_parse_front_matter_with_fm() {
        let content = "---\nname: test\ndescription: Test skill\n---\n# Content\nBody text";
        let (fm, body) = parse_front_matter(content);
        assert!(fm.is_some());
        assert!(fm.unwrap().contains("name: test"));
        assert!(body.contains("# Content"));
        assert!(body.contains("Body text"));
    }

    #[test]
    fn test_parse_front_matter_without_fm() {
        let content = "# No front matter\nJust content";
        let (fm, body) = parse_front_matter(content);
        assert!(fm.is_none());
        assert!(body.contains("No front matter"));
    }

    /// r3 回归：带 UTF-8 BOM 的 SKILL.md 必须正常解析 front matter。
    ///
    /// 记事本 / PowerShell 5.1 保存的 UTF-8 常带 BOM；`trim_start` 不把 U+FEFF
    /// 当空白，`\u{FEFF}---` 不以 `---` 开头 → front matter 整体当正文，
    /// 技能 name/description/triggers 全部解析失败。
    #[test]
    fn test_parse_front_matter_with_utf8_bom() {
        let content = "\u{FEFF}---\nname: bom-skill\ndescription: BOM skill\n---\n# Content\nBody";
        let (fm, body) = parse_front_matter(content);
        assert!(fm.is_some(), "带 BOM 的 front matter 必须被识别");
        assert!(fm.unwrap().contains("name: bom-skill"));
        assert!(body.contains("# Content"));
    }

    #[test]
    fn test_skill_new() {
        let skill = Skill::new("test", "Test description");
        assert_eq!(skill.metadata.name, "test");
        assert_eq!(skill.metadata.description, "Test description");
        assert!(skill.content.is_empty());
    }

    /// GBK 编码的 `SKILL.md` 不能被当成读失败而静默丢弃。
    #[test]
    fn test_skill_content_load_decodes_gbk_skill_md() {
        let dir = std::env::temp_dir().join("sinocode_test_skill_gbk");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("SKILL.md");

        // 真实 GBK 字节：「description: 中文描述」「# 说明」「帮助用户」
        let gbk: &[u8] = b"---\nname: gbk-skill\ndescription: \xD6\xD0\xCE\xC4\xC3\xE8\xCA\xF6\n---\n# \xCB\xB5\xC3\xF7\n\xB0\xEF\xD6\xFA\xD3\xC3\xBB\xA7";
        std::fs::write(&path, gbk).unwrap();

        let meta = SkillMetadata {
            file_path: path.clone(),
            ..Default::default()
        };
        let loaded = SkillContent::load(&meta).expect("GBK SKILL.md 应能加载");
        assert_eq!(loaded.metadata.name, "gbk-skill");
        assert!(loaded.body.contains("帮助用户"));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    /// Claude Code 前端使用连字符键 `disable-model-invocation`；
    /// 未加 `serde(alias)` 时该键被静默忽略，禁止自动调用的声明形同虚设。
    #[test]
    fn test_hyphenated_disable_model_invocation_is_parsed() {
        // 1) 完整 SkillMetadata（插件清单直接反序列化路径）
        let meta: SkillMetadata = serde_yaml::from_str(
            "name: dangerous\ndescription: 有副作用\ndisable-model-invocation: true\n",
        )
        .expect("连字符键应能被 SkillMetadata 解析");
        assert!(
            meta.disable_model_invocation,
            "disable-model-invocation: true 必须生效"
        );

        // 2) 下划线旧写法仍然生效（别名不取代原名）
        let legacy: SkillMetadata =
            serde_yaml::from_str("name: legacy\ndescription: d\ndisable_model_invocation: true\n")
                .expect("下划线键仍应可解析");
        assert!(legacy.disable_model_invocation);

        // 3) 按需加载路径：SkillContent::load 从 SKILL.md front matter 重新解析
        let dir = std::env::temp_dir().join("sinocode_test_skill_hyphen_key");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("SKILL.md");
        std::fs::write(
            &path,
            "---\nname: hyphen\ndescription: 连字符键\nversion: 2.0.0\ndisable-model-invocation: true\n---\n# Body\n",
        )
        .unwrap();

        let base = SkillMetadata {
            file_path: path.clone(),
            ..Default::default()
        };
        let loaded = SkillContent::load(&base).expect("带连字符键的 SKILL.md 应能加载");
        assert_eq!(loaded.metadata.name, "hyphen");
        assert_eq!(loaded.metadata.version, "2.0.0");
        assert!(
            loaded.metadata.disable_model_invocation,
            "SKILL.md 中的 disable-model-invocation 必须覆盖默认值"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }
}
