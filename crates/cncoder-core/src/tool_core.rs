// =============================================================================
// CnCoder Core - Tool Core 工具基础设施增强
// =============================================================================
// 借鉴 jcode `jcode-tool-core` / `jcode-tool-types`：
// - 工具验证：结构化输入/输出验证，类型安全
// - 工具元数据：增强元数据（依赖、权限、类别、版本）
// - 工具发现：工具搜索、过滤、排序
// - 工具编排：工具组合、依赖分析、执行计划
// - 工具安全：权限控制、沙箱策略、调用审计
// - 工具性能：工具热度统计、缓存策略、并行执行
//
// ⚠️ 模块状态：孤岛模块（island）
//    - 工具增强层已完整实现，但尚未接入 cncoder-tools 的工具注册/执行流程
//    - 接入前不应在 UI 或文档中宣称支持
//    - 接入计划：将 ToolCore 接入 ToolRegistry 的注册和执行流程
//
// 与现有 cncoder-tools 的关系：
//   - cncoder-tools 提供底层的 ToolDefinition、ToolExecutor、ToolRegistry
//   - 本模块在其之上提供增强层：验证、编排、安全、性能分析
//   - 不替代 cncoder-tools，而是增强其能力
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};

// =============================================================================
// 工具验证
// =============================================================================

/// 工具参数验证规则
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolValidationRule {
    /// 参数名称
    pub param_name: String,
    /// 是否必填
    pub required: bool,
    /// 参数类型
    pub param_type: ToolParamType,
    /// 允许的值（可选）
    #[serde(default)]
    pub allowed_values: Option<Vec<String>>,
    /// 正则模式（可选）
    #[serde(default)]
    pub pattern: Option<String>,
    /// 最小值（数值类型）
    #[serde(default)]
    pub min: Option<f64>,
    /// 最大值（数值类型）
    #[serde(default)]
    pub max: Option<f64>,
    /// 最小长度（字符串类型）
    #[serde(default)]
    pub min_length: Option<usize>,
    /// 最大长度（字符串类型）
    #[serde(default)]
    pub max_length: Option<usize>,
    /// 自定义错误消息
    #[serde(default)]
    pub error_message: Option<String>,
}

/// 工具参数类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolParamType {
    String,
    Number,
    Boolean,
    Array,
    Object,
    FilePath,
    Json,
}

/// 验证结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationResult {
    /// 是否通过验证
    pub valid: bool,
    /// 验证错误列表
    pub errors: Vec<ValidationError>,
    /// 验证警告列表
    pub warnings: Vec<String>,
}

/// 验证错误
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationError {
    /// 参数名称
    pub param_name: String,
    /// 错误消息
    pub message: String,
    /// 错误代码
    pub code: ValidationErrorCode,
}

/// 验证错误代码
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationErrorCode {
    MissingRequired,
    TypeMismatch,
    ValueNotAllowed,
    PatternMismatch,
    OutOfRange,
    LengthOutOfRange,
    Custom,
}

/// 工具验证器
pub struct ToolValidator {
    rules: Vec<ToolValidationRule>,
}

impl ToolValidator {
    /// 创建验证器
    pub fn new(_tool_name: impl Into<String>, rules: Vec<ToolValidationRule>) -> Self {
        Self {
            rules,
        }
    }

    /// 验证参数
    pub fn validate(&self, arguments: &serde_json::Value) -> ValidationResult {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        for rule in &self.rules {
            match arguments.get(&rule.param_name) {
                Some(value) => {
                    // 类型检查
                    if !self.check_type(value, &rule.param_type) {
                        errors.push(ValidationError {
                            param_name: rule.param_name.clone(),
                            message: format!(
                                "参数 '{}' 类型错误: 期望 {:?}",
                                rule.param_name, rule.param_type
                            ),
                            code: ValidationErrorCode::TypeMismatch,
                        });
                        continue;
                    }
                    // 值检查
                    if let Some(ref allowed) = rule.allowed_values {
                        let value_str = self.value_to_string(value);
                        if !allowed.contains(&value_str) {
                            errors.push(ValidationError {
                                param_name: rule.param_name.clone(),
                                message: format!(
                                    "参数 '{}' 值不在允许范围内: {}",
                                    rule.param_name,
                                    allowed.join(", ")
                                ),
                                code: ValidationErrorCode::ValueNotAllowed,
                            });
                        }
                    }
                    // 正则检查
                    if let Some(ref pattern) = rule.pattern {
                        let value_str = self.value_to_string(value);
                        if let Ok(re) = regex::Regex::new(pattern) {
                            if !re.is_match(&value_str) {
                                errors.push(ValidationError {
                                    param_name: rule.param_name.clone(),
                                    message: format!(
                                        "参数 '{}' 不匹配模式: {}",
                                        rule.param_name, pattern
                                    ),
                                    code: ValidationErrorCode::PatternMismatch,
                                });
                            }
                        }
                    }
                    // 范围检查
                    if let Some(min) = rule.min {
                        if let Some(num) = value.as_f64() {
                            if num < min {
                                errors.push(ValidationError {
                                    param_name: rule.param_name.clone(),
                                    message: format!(
                                        "参数 '{}' 值 {} 小于最小值 {}",
                                        rule.param_name, num, min
                                    ),
                                    code: ValidationErrorCode::OutOfRange,
                                });
                            }
                        }
                    }
                    if let Some(max) = rule.max {
                        if let Some(num) = value.as_f64() {
                            if num > max {
                                errors.push(ValidationError {
                                    param_name: rule.param_name.clone(),
                                    message: format!(
                                        "参数 '{}' 值 {} 大于最大值 {}",
                                        rule.param_name, num, max
                                    ),
                                    code: ValidationErrorCode::OutOfRange,
                                });
                            }
                        }
                    }
                    // 长度检查
                    if let Some(min_len) = rule.min_length {
                        if let Some(s) = value.as_str() {
                            if s.len() < min_len {
                                errors.push(ValidationError {
                                    param_name: rule.param_name.clone(),
                                    message: format!(
                                        "参数 '{}' 长度 {} 小于最小长度 {}",
                                        rule.param_name,
                                        s.len(),
                                        min_len
                                    ),
                                    code: ValidationErrorCode::LengthOutOfRange,
                                });
                            }
                        }
                    }
                    if let Some(max_len) = rule.max_length {
                        if let Some(s) = value.as_str() {
                            if s.len() > max_len {
                                errors.push(ValidationError {
                                    param_name: rule.param_name.clone(),
                                    message: format!(
                                        "参数 '{}' 长度 {} 大于最大长度 {}",
                                        rule.param_name,
                                        s.len(),
                                        max_len
                                    ),
                                    code: ValidationErrorCode::LengthOutOfRange,
                                });
                            }
                        }
                    }
                }
                None => {
                    if rule.required {
                        let msg = rule
                            .error_message
                            .clone()
                            .unwrap_or_else(|| format!("缺少必填参数: {}", rule.param_name));
                        errors.push(ValidationError {
                            param_name: rule.param_name.clone(),
                            message: msg,
                            code: ValidationErrorCode::MissingRequired,
                        });
                    }
                }
            }
        }

        // 检查未定义的参数
        if let Some(obj) = arguments.as_object() {
            for key in obj.keys() {
                if !self.rules.iter().any(|r| r.param_name == *key) {
                    warnings.push(format!("未知参数: {}", key));
                }
            }
        }

        ValidationResult {
            valid: errors.is_empty(),
            errors,
            warnings,
        }
    }

    fn check_type(&self, value: &serde_json::Value, expected: &ToolParamType) -> bool {
        match expected {
            ToolParamType::String => value.is_string(),
            ToolParamType::Number => value.is_number(),
            ToolParamType::Boolean => value.is_boolean(),
            ToolParamType::Array => value.is_array(),
            ToolParamType::Object => value.is_object(),
            ToolParamType::FilePath => value.is_string(),
            ToolParamType::Json => value.is_object() || value.is_array(),
        }
    }

    fn value_to_string(&self, value: &serde_json::Value) -> String {
        match value {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Bool(b) => b.to_string(),
            other => other.to_string(),
        }
    }
}

// =============================================================================
// 工具元数据增强
// =============================================================================

/// 工具元数据（增强版）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnhancedToolMetadata {
    /// 工具名称
    pub name: String,
    /// 工具描述
    pub description: String,
    /// 工具版本
    #[serde(default = "default_version")]
    pub version: String,
    /// 作者
    #[serde(default)]
    pub author: Option<String>,
    /// 工具类别
    #[serde(default)]
    pub categories: Vec<ToolCategory>,
    /// 依赖的其他工具
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// 所需权限
    #[serde(default)]
    pub required_permissions: Vec<ToolPermission>,
    /// 是否可并行执行
    #[serde(default)]
    pub parallelizable: bool,
    /// 是否幂等
    #[serde(default)]
    pub idempotent: bool,
    /// 是否只读
    #[serde(default)]
    pub read_only: bool,
    /// 平均执行时间（毫秒）
    #[serde(default)]
    pub avg_execution_ms: Option<u64>,
    /// 验证规则
    #[serde(default)]
    pub validation_rules: Vec<ToolValidationRule>,
    /// 示例用法
    #[serde(default)]
    pub examples: Vec<ToolExample>,
    /// 标签
    #[serde(default)]
    pub tags: Vec<String>,
    /// 废弃警告
    #[serde(default)]
    pub deprecated: bool,
    /// 替代工具
    #[serde(default)]
    pub replaced_by: Option<String>,
    /// 最低 Agent 版本要求
    #[serde(default)]
    pub min_agent_version: Option<String>,
}

fn default_version() -> String {
    "1.0.0".to_string()
}

/// 工具类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCategory {
    FileSystem,
    CodeSearch,
    CodeEdit,
    Git,
    Build,
    Test,
    Network,
    System,
    AI,
    Custom,
}

impl std::fmt::Display for ToolCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FileSystem => write!(f, "文件系统"),
            Self::CodeSearch => write!(f, "代码搜索"),
            Self::CodeEdit => write!(f, "代码编辑"),
            Self::Git => write!(f, "版本控制"),
            Self::Build => write!(f, "构建"),
            Self::Test => write!(f, "测试"),
            Self::Network => write!(f, "网络"),
            Self::System => write!(f, "系统"),
            Self::AI => write!(f, "AI"),
            Self::Custom => write!(f, "自定义"),
        }
    }
}

/// 工具权限
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPermission {
    ReadFile,
    WriteFile,
    DeleteFile,
    ExecuteCommand,
    CodeSearch,
    NetworkAccess,
    GitRead,
    GitWrite,
    SystemInfo,
    ProcessManagement,
    AIInference,
}

impl std::fmt::Display for ToolPermission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadFile => write!(f, "读取文件"),
            Self::WriteFile => write!(f, "写入文件"),
            Self::DeleteFile => write!(f, "删除文件"),
            Self::ExecuteCommand => write!(f, "执行命令"),
            Self::CodeSearch => write!(f, "代码搜索"),
            Self::NetworkAccess => write!(f, "网络访问"),
            Self::GitRead => write!(f, "Git 读取"),
            Self::GitWrite => write!(f, "Git 写入"),
            Self::SystemInfo => write!(f, "系统信息"),
            Self::ProcessManagement => write!(f, "进程管理"),
            Self::AIInference => write!(f, "AI 推理"),
        }
    }
}

/// 工具示例
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolExample {
    /// 示例描述
    pub description: String,
    /// 输入参数
    pub input: serde_json::Value,
    /// 预期输出
    #[serde(default)]
    pub expected_output: Option<String>,
}

impl EnhancedToolMetadata {
    /// 创建元数据构建器
    pub fn builder(name: impl Into<String>, description: impl Into<String>) -> ToolMetadataBuilder {
        ToolMetadataBuilder::new(name, description)
    }

    /// 检查是否需要某个权限
    pub fn requires_permission(&self, permission: ToolPermission) -> bool {
        self.required_permissions.contains(&permission)
    }

    /// 获取验证器
    pub fn validator(&self) -> ToolValidator {
        ToolValidator::new(&self.name, self.validation_rules.clone())
    }
}

/// 元数据构建器
pub struct ToolMetadataBuilder {
    metadata: EnhancedToolMetadata,
}

impl ToolMetadataBuilder {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            metadata: EnhancedToolMetadata {
                name: name.into(),
                description: description.into(),
                version: "1.0.0".to_string(),
                author: None,
                categories: Vec::new(),
                dependencies: Vec::new(),
                required_permissions: Vec::new(),
                parallelizable: false,
                idempotent: false,
                read_only: false,
                avg_execution_ms: None,
                validation_rules: Vec::new(),
                examples: Vec::new(),
                tags: Vec::new(),
                deprecated: false,
                replaced_by: None,
                min_agent_version: None,
            },
        }
    }

    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.metadata.version = version.into();
        self
    }

    pub fn author(mut self, author: impl Into<String>) -> Self {
        self.metadata.author = Some(author.into());
        self
    }

    pub fn category(mut self, category: ToolCategory) -> Self {
        self.metadata.categories.push(category);
        self
    }

    pub fn categories(mut self, categories: Vec<ToolCategory>) -> Self {
        self.metadata.categories = categories;
        self
    }

    pub fn dependency(mut self, dep: impl Into<String>) -> Self {
        self.metadata.dependencies.push(dep.into());
        self
    }

    pub fn permission(mut self, perm: ToolPermission) -> Self {
        self.metadata.required_permissions.push(perm);
        self
    }

    pub fn parallelizable(mut self) -> Self {
        self.metadata.parallelizable = true;
        self
    }

    pub fn idempotent(mut self) -> Self {
        self.metadata.idempotent = true;
        self
    }

    pub fn read_only(mut self) -> Self {
        self.metadata.read_only = true;
        self
    }

    pub fn avg_execution_ms(mut self, ms: u64) -> Self {
        self.metadata.avg_execution_ms = Some(ms);
        self
    }

    pub fn validation_rules(mut self, rules: Vec<ToolValidationRule>) -> Self {
        self.metadata.validation_rules = rules;
        self
    }

    pub fn example(mut self, example: ToolExample) -> Self {
        self.metadata.examples.push(example);
        self
    }

    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.metadata.tags.push(tag.into());
        self
    }

    pub fn deprecated(mut self, replaced_by: Option<String>) -> Self {
        self.metadata.deprecated = true;
        self.metadata.replaced_by = replaced_by;
        self
    }

    pub fn build(self) -> EnhancedToolMetadata {
        self.metadata
    }
}

// =============================================================================
// 工具发现与搜索
// =============================================================================

/// 工具搜索查询
#[derive(Debug, Clone, Default)]
pub struct ToolSearchQuery {
    /// 搜索关键词
    pub keyword: Option<String>,
    /// 按类别过滤
    pub categories: Vec<ToolCategory>,
    /// 按标签过滤
    pub tags: Vec<String>,
    /// 是否只返回只读工具
    pub read_only: Option<bool>,
    /// 是否只返回可并行工具
    pub parallelizable: Option<bool>,
    /// 排序方式
    pub sort_by: Option<ToolSortBy>,
    /// 最大结果数
    pub limit: Option<usize>,
}

/// 工具排序方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSortBy {
    /// 按名称
    Name,
    /// 按使用频率
    Popularity,
    /// 按平均执行时间
    ExecutionTime,
    /// 按类别
    Category,
}

/// 工具发现器
pub struct ToolDiscoverer {
    /// 注册的工具元数据
    tools: Vec<EnhancedToolMetadata>,
    /// 工具使用统计
    usage_stats: HashMap<String, ToolUsageStats>,
}

/// 工具使用统计
#[derive(Debug, Clone, Default)]
pub struct ToolUsageStats {
    /// 调用次数
    pub call_count: u64,
    /// 成功次数
    pub success_count: u64,
    /// 失败次数
    pub failure_count: u64,
    /// 总执行时间（毫秒）
    pub total_execution_ms: u64,
    /// 最后一次调用时间
    pub last_used_at: Option<String>,
}

impl ToolDiscoverer {
    /// 创建发现器
    pub fn new() -> Self {
        Self {
            tools: Vec::new(),
            usage_stats: HashMap::new(),
        }
    }

    /// 注册工具
    pub fn register(&mut self, metadata: EnhancedToolMetadata) {
        self.tools.push(metadata);
    }

    /// 批量注册
    pub fn register_batch(&mut self, metadatas: Vec<EnhancedToolMetadata>) {
        self.tools.extend(metadatas);
    }

    /// 搜索工具
    pub fn search(&self, query: &ToolSearchQuery) -> Vec<&EnhancedToolMetadata> {
        let mut results: Vec<&EnhancedToolMetadata> = self
            .tools
            .iter()
            .filter(|tool| {
                // 关键词过滤
                if let Some(ref keyword) = query.keyword {
                    let kw = keyword.to_lowercase();
                    let name_match = tool.name.to_lowercase().contains(&kw);
                    let desc_match = tool.description.to_lowercase().contains(&kw);
                    let tag_match = tool.tags.iter().any(|t| t.to_lowercase().contains(&kw));
                    if !name_match && !desc_match && !tag_match {
                        return false;
                    }
                }
                // 类别过滤
                if !query.categories.is_empty()
                    && !query
                        .categories
                        .iter()
                        .any(|c| tool.categories.contains(c))
                    {
                        return false;
                    }
                // 标签过滤
                if !query.tags.is_empty()
                    && !query.tags.iter().any(|t| tool.tags.contains(t)) {
                        return false;
                    }
                // 只读过滤
                if let Some(read_only) = query.read_only {
                    if tool.read_only != read_only {
                        return false;
                    }
                }
                // 可并行过滤
                if let Some(parallelizable) = query.parallelizable {
                    if tool.parallelizable != parallelizable {
                        return false;
                    }
                }
                true
            })
            .collect();

        // 排序
        if let Some(sort_by) = query.sort_by {
            match sort_by {
                ToolSortBy::Name => {
                    results.sort_by(|a, b| a.name.cmp(&b.name));
                }
                ToolSortBy::Popularity => {
                    results.sort_by(|a, b| {
                        let a_count = self
                            .usage_stats
                            .get(&a.name)
                            .map(|s| s.call_count)
                            .unwrap_or(0);
                        let b_count = self
                            .usage_stats
                            .get(&b.name)
                            .map(|s| s.call_count)
                            .unwrap_or(0);
                        b_count.cmp(&a_count)
                    });
                }
                ToolSortBy::ExecutionTime => {
                    results.sort_by(|a, b| {
                        let a_time = a.avg_execution_ms.unwrap_or(0);
                        let b_time = b.avg_execution_ms.unwrap_or(0);
                        a_time.cmp(&b_time)
                    });
                }
                ToolSortBy::Category => {
                    results.sort_by(|a, b| {
                        let a_cat = a.categories.first().map(|c| c.to_string());
                        let b_cat = b.categories.first().map(|c| c.to_string());
                        a_cat.cmp(&b_cat)
                    });
                }
            }
        }

        // 限制数量
        if let Some(limit) = query.limit {
            results.truncate(limit);
        }

        results
    }

    /// 获取工具元数据
    pub fn get(&self, name: &str) -> Option<&EnhancedToolMetadata> {
        self.tools.iter().find(|t| t.name == name)
    }

    /// 记录工具调用
    pub fn record_call(&mut self, tool_name: &str, success: bool, execution_ms: u64) {
        let stats = self
            .usage_stats
            .entry(tool_name.to_string())
            .or_default();
        stats.call_count += 1;
        if success {
            stats.success_count += 1;
        } else {
            stats.failure_count += 1;
        }
        stats.total_execution_ms += execution_ms;
        stats.last_used_at = Some(chrono::Utc::now().to_rfc3339());
    }

    /// 获取使用统计
    pub fn get_usage_stats(&self, tool_name: &str) -> Option<&ToolUsageStats> {
        self.usage_stats.get(tool_name)
    }

    /// 获取所有工具
    pub fn all_tools(&self) -> &[EnhancedToolMetadata] {
        &self.tools
    }

    /// 获取热门工具（按调用次数）
    pub fn popular_tools(&self, top_n: usize) -> Vec<(&EnhancedToolMetadata, &ToolUsageStats)> {
        let mut pairs: Vec<_> = self
            .tools
            .iter()
            .filter_map(|t| {
                self.usage_stats
                    .get(&t.name)
                    .map(|s| (t, s))
            })
            .collect();
        pairs.sort_by_key(|b| std::cmp::Reverse(b.1.call_count));
        pairs.truncate(top_n);
        pairs
    }
}

impl Default for ToolDiscoverer {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 工具编排
// =============================================================================

/// 工具编排计划
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOrchestrationPlan {
    /// 步骤列表
    pub steps: Vec<OrchestrationStep>,
    /// 计划描述
    pub description: String,
    /// 预估总耗时（毫秒）
    pub estimated_total_ms: u64,
}

/// 编排步骤
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationStep {
    /// 步骤 ID
    pub id: String,
    /// 工具名称
    pub tool_name: String,
    /// 参数
    pub arguments: serde_json::Value,
    /// 依赖的步骤 ID
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// 是否可并行
    #[serde(default)]
    pub parallel: bool,
    /// 步骤描述
    #[serde(default)]
    pub description: Option<String>,
    /// 重试次数
    #[serde(default)]
    pub max_retries: u32,
    /// 超时（毫秒）
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// 工具编排器
pub struct ToolOrchestrator {
    discoverer: ToolDiscoverer,
}

impl ToolOrchestrator {
    /// 创建编排器
    pub fn new(discoverer: ToolDiscoverer) -> Self {
        Self { discoverer }
    }

    /// 创建简单的顺序执行计划
    pub fn sequential_plan(
        &self,
        description: impl Into<String>,
        steps: Vec<(&str, serde_json::Value)>,
    ) -> ToolOrchestrationPlan {
        let mut orchestration_steps = Vec::new();
        let mut prev_id: Option<String> = None;
        let mut total_ms = 0u64;

        for (i, (tool_name, args)) in steps.into_iter().enumerate() {
            let step_id = format!("step_{}", i + 1);
            let mut depends = Vec::new();
            if let Some(ref prev) = prev_id {
                depends.push(prev.clone());
            }

            if let Some(meta) = self.discoverer.get(tool_name) {
                total_ms += meta.avg_execution_ms.unwrap_or(100);
            }

            orchestration_steps.push(OrchestrationStep {
                id: step_id.clone(),
                tool_name: tool_name.to_string(),
                arguments: args,
                depends_on: depends,
                parallel: false,
                description: None,
                max_retries: 0,
                timeout_ms: None,
            });
            prev_id = Some(step_id);
        }

        ToolOrchestrationPlan {
            steps: orchestration_steps,
            description: description.into(),
            estimated_total_ms: total_ms,
        }
    }

    /// 创建并行执行计划
    pub fn parallel_plan(
        &self,
        description: impl Into<String>,
        parallel_steps: Vec<Vec<(&str, serde_json::Value)>>,
    ) -> ToolOrchestrationPlan {
        let mut orchestration_steps = Vec::new();
        let mut total_ms = 0u64;
        let mut step_counter = 0usize;

        for (batch_idx, batch) in parallel_steps.into_iter().enumerate() {
            let mut batch_max_ms = 0u64;
            // R12-TOOL-001 修复：本批开始前已生成的步数（即"上一批结束"），
            // 本批每一步应依赖 1..=prev_end（所有更早批次的步）。
            // 原实现在 batch_idx>0 时用 `1..=step_counter` 生成依赖，step_counter 已经
            // 把当前步自身算进去，导致：① 依赖包含自己（自环）；② 同批步互相依赖；
            // ③ (0..batch_idx) 重复生成 batch_idx 遍。自环会让 resolve_execution_order
            // 中该步入度永不归零而被静默丢弃（步骤漏跑）。
            let prev_end = step_counter;
            for (tool_name, args) in batch {
                step_counter += 1;
                let step_id = format!("step_{}", step_counter);

                if let Some(meta) = self.discoverer.get(tool_name) {
                    let ms = meta.avg_execution_ms.unwrap_or(100);
                    if ms > batch_max_ms {
                        batch_max_ms = ms;
                    }
                }

                orchestration_steps.push(OrchestrationStep {
                    id: step_id,
                    tool_name: tool_name.to_string(),
                    arguments: args,
                    depends_on: if batch_idx > 0 {
                        (1..=prev_end).map(|j| format!("step_{}", j)).collect()
                    } else {
                        Vec::new()
                    },
                    parallel: true,
                    description: None,
                    max_retries: 0,
                    timeout_ms: None,
                });
            }
            total_ms += batch_max_ms;
        }

        ToolOrchestrationPlan {
            steps: orchestration_steps,
            description: description.into(),
            estimated_total_ms: total_ms,
        }
    }

    /// 解析依赖关系，生成拓扑排序的执行顺序
    pub fn resolve_execution_order(&self, plan: &ToolOrchestrationPlan) -> Vec<Vec<String>> {
        let mut in_degree: HashMap<&str, usize> = HashMap::new();
        let mut graph: HashMap<&str, Vec<&str>> = HashMap::new();

        for step in &plan.steps {
            in_degree.entry(&step.id).or_insert(0);
            graph.entry(&step.id).or_default();
            for dep in &step.depends_on {
                graph.entry(dep).or_default().push(&step.id);
                *in_degree.entry(&step.id).or_insert(0) += 1;
            }
        }

        let mut order = Vec::new();
        let mut current_batch: Vec<&str> = in_degree
            .iter()
            .filter(|(_, &deg)| deg == 0)
            .map(|(&id, _)| id)
            .collect();

        while !current_batch.is_empty() {
            order.push(current_batch.iter().map(|s| s.to_string()).collect());
            let mut next_batch = Vec::new();
            for &id in &current_batch {
                if let Some(neighbors) = graph.get(id) {
                    for &neighbor in neighbors {
                        if let Some(deg) = in_degree.get_mut(neighbor) {
                            *deg -= 1;
                            if *deg == 0 {
                                next_batch.push(neighbor);
                            }
                        }
                    }
                }
            }
            current_batch = next_batch;
        }

        order
    }

    /// 获取发现器引用
    pub fn discoverer(&self) -> &ToolDiscoverer {
        &self.discoverer
    }

    /// 获取发现器可变引用
    pub fn discoverer_mut(&mut self) -> &mut ToolDiscoverer {
        &mut self.discoverer
    }
}

// =============================================================================
// 工具安全
// =============================================================================

/// 工具安全策略
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSecurityPolicy {
    /// 策略名称
    pub name: String,
    /// 允许的工具列表（空表示全部允许）
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// 禁止的工具列表
    #[serde(default)]
    pub denied_tools: Vec<String>,
    /// 允许的权限
    #[serde(default)]
    pub allowed_permissions: Vec<ToolPermission>,
    /// 禁止的权限
    #[serde(default)]
    pub denied_permissions: Vec<ToolPermission>,
    /// 是否需要用户确认
    #[serde(default)]
    pub require_confirmation: bool,
    /// 确认条件（工具名称模式）
    #[serde(default)]
    pub confirmation_patterns: Vec<String>,
    /// 最大调用频率（次/分钟）
    #[serde(default)]
    pub max_calls_per_minute: Option<u64>,
    /// 工作目录限制
    #[serde(default)]
    pub allowed_directories: Vec<String>,
}

impl Default for ToolSecurityPolicy {
    fn default() -> Self {
        Self {
            name: "default".to_string(),
            allowed_tools: Vec::new(),
            denied_tools: Vec::new(),
            allowed_permissions: vec![
                ToolPermission::ReadFile,
                ToolPermission::CodeSearch,
            ],
            denied_permissions: vec![
                ToolPermission::DeleteFile,
                ToolPermission::ProcessManagement,
            ],
            require_confirmation: true,
            confirmation_patterns: vec![
                "delete".to_string(),
                "rm".to_string(),
                "force".to_string(),
                "sudo".to_string(),
            ],
            max_calls_per_minute: Some(60),
            allowed_directories: Vec::new(),
        }
    }
}

/// 工具安全审计器
pub struct ToolSecurityAuditor {
    policy: ToolSecurityPolicy,
    /// 调用计数器（工具名 -> 时间戳列表）
    call_history: HashMap<String, Vec<Instant>>,
}

impl ToolSecurityAuditor {
    /// 创建审计器
    pub fn new(policy: ToolSecurityPolicy) -> Self {
        Self {
            policy,
            call_history: HashMap::new(),
        }
    }

    /// 检查工具是否允许执行
    pub fn check_tool(&self, tool_name: &str, _tool_meta: &EnhancedToolMetadata) -> SecurityCheckResult {
        // 检查禁止列表
        if !self.policy.denied_tools.is_empty()
            && self.policy.denied_tools.iter().any(|t| t == tool_name)
        {
            return SecurityCheckResult::Denied(format!(
                "工具 '{}' 在禁止列表中",
                tool_name
            ));
        }

        // 检查允许列表（如果配置了允许列表）
        if !self.policy.allowed_tools.is_empty()
            && !self.policy.allowed_tools.iter().any(|t| t == tool_name)
        {
            return SecurityCheckResult::Denied(format!(
                "工具 '{}' 不在允许列表中",
                tool_name
            ));
        }

        SecurityCheckResult::Allowed
    }

    /// 检查权限
    pub fn check_permission(&self, permission: ToolPermission) -> SecurityCheckResult {
        if self.policy.denied_permissions.contains(&permission) {
            return SecurityCheckResult::Denied(format!(
                "权限 '{}' 被禁止",
                permission
            ));
        }

        if !self.policy.allowed_permissions.is_empty()
            && !self.policy.allowed_permissions.contains(&permission)
        {
            return SecurityCheckResult::Denied(format!(
                "权限 '{}' 不在允许列表中",
                permission
            ));
        }

        SecurityCheckResult::Allowed
    }

    /// 是否需要用户确认
    pub fn needs_confirmation(&self, tool_name: &str) -> bool {
        if !self.policy.require_confirmation {
            return false;
        }
        let name_lower = tool_name.to_lowercase();
        self.policy
            .confirmation_patterns
            .iter()
            .any(|pattern| name_lower.contains(&pattern.to_lowercase()))
    }

    /// 记录调用并检查频率限制
    pub fn record_call_and_check_rate(&mut self, tool_name: &str) -> SecurityCheckResult {
        let now = Instant::now();
        let history = self.call_history.entry(tool_name.to_string()).or_default();

        // 清理过期记录（1分钟前）
        history.retain(|t| now.duration_since(*t) < Duration::from_secs(60));

        if let Some(max_calls) = self.policy.max_calls_per_minute {
            if history.len() as u64 >= max_calls {
                return SecurityCheckResult::Denied(format!(
                    "工具 '{}' 调用频率超限（{} 次/分钟）",
                    tool_name, max_calls
                ));
            }
        }

        history.push(now);
        SecurityCheckResult::Allowed
    }

    /// 获取调用历史
    pub fn get_call_history(&self, tool_name: &str) -> Option<&Vec<Instant>> {
        self.call_history.get(tool_name)
    }
}

/// 安全检查结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityCheckResult {
    Allowed,
    Denied(String),
    NeedsConfirmation(String),
}

impl SecurityCheckResult {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ── 验证器测试 ──

    #[test]
    fn test_validator_basic() {
        let rules = vec![
            ToolValidationRule {
                param_name: "file_path".to_string(),
                required: true,
                param_type: ToolParamType::String,
                allowed_values: None,
                pattern: None,
                min: None,
                max: None,
                min_length: Some(1),
                max_length: None,
                error_message: None,
            },
        ];

        let validator = ToolValidator::new("test_tool", rules);

        // 有效参数
        let args = serde_json::json!({"file_path": "/tmp/test.rs"});
        let result = validator.validate(&args);
        assert!(result.valid);

        // 缺少必填参数
        let args = serde_json::json!({});
        let result = validator.validate(&args);
        assert!(!result.valid);
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].code, ValidationErrorCode::MissingRequired);
    }

    #[test]
    fn test_validator_type_check() {
        let rules = vec![ToolValidationRule {
            param_name: "count".to_string(),
            required: true,
            param_type: ToolParamType::Number,
            allowed_values: None,
            pattern: None,
            min: Some(0.0),
            max: Some(100.0),
            min_length: None,
            max_length: None,
            error_message: None,
        }];

        let validator = ToolValidator::new("test", rules);

        // 类型错误
        let args = serde_json::json!({"count": "not_a_number"});
        let result = validator.validate(&args);
        assert!(!result.valid);
        assert_eq!(result.errors[0].code, ValidationErrorCode::TypeMismatch);

        // 超出范围
        let args = serde_json::json!({"count": 150});
        let result = validator.validate(&args);
        assert!(!result.valid);
        assert_eq!(result.errors[0].code, ValidationErrorCode::OutOfRange);

        // 有效
        let args = serde_json::json!({"count": 50});
        let result = validator.validate(&args);
        assert!(result.valid);
    }

    #[test]
    fn test_validator_unknown_params() {
        let rules = vec![ToolValidationRule {
            param_name: "path".to_string(),
            required: true,
            param_type: ToolParamType::String,
            allowed_values: None,
            pattern: None,
            min: None,
            max: None,
            min_length: None,
            max_length: None,
            error_message: None,
        }];

        let validator = ToolValidator::new("test", rules);
        let args = serde_json::json!({"path": "/tmp", "unknown": "value"});
        let result = validator.validate(&args);
        assert!(result.valid);
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("unknown"));
    }

    // ── 元数据测试 ──

    #[test]
    fn test_metadata_builder() {
        let meta = EnhancedToolMetadata::builder("read_file", "读取文件内容")
            .version("2.0.0")
            .author("CnCoder Team")
            .category(ToolCategory::FileSystem)
            .permission(ToolPermission::ReadFile)
            .read_only()
            .idempotent()
            .tag("file")
            .tag("io")
            .build();

        assert_eq!(meta.name, "read_file");
        assert_eq!(meta.version, "2.0.0");
        assert_eq!(meta.author, Some("CnCoder Team".to_string()));
        assert!(meta.read_only);
        assert!(meta.idempotent);
        assert_eq!(meta.tags.len(), 2);
        assert!(meta.requires_permission(ToolPermission::ReadFile));
    }

    #[test]
    fn test_metadata_deprecated() {
        let meta = EnhancedToolMetadata::builder("old_tool", "旧工具")
            .deprecated(Some("new_tool".to_string()))
            .build();

        assert!(meta.deprecated);
        assert_eq!(meta.replaced_by, Some("new_tool".to_string()));
    }

    // ── 发现器测试 ──

    #[test]
    fn test_discoverer_search() {
        let mut discoverer = ToolDiscoverer::new();
        discoverer.register(
            EnhancedToolMetadata::builder("read_file", "读取文件")
                .category(ToolCategory::FileSystem)
                .read_only()
                .tag("file")
                .build(),
        );
        discoverer.register(
            EnhancedToolMetadata::builder("write_file", "写入文件")
                .category(ToolCategory::FileSystem)
                .permission(ToolPermission::WriteFile)
                .build(),
        );
        discoverer.register(
            EnhancedToolMetadata::builder("search_code", "搜索代码")
                .category(ToolCategory::CodeSearch)
                .read_only()
                .tag("search")
                .build(),
        );

        // 按类别搜索
        let query = ToolSearchQuery {
            categories: vec![ToolCategory::FileSystem],
            ..Default::default()
        };
        let results = discoverer.search(&query);
        assert_eq!(results.len(), 2);

        // 只读过滤
        let query = ToolSearchQuery {
            read_only: Some(true),
            ..Default::default()
        };
        let results = discoverer.search(&query);
        assert_eq!(results.len(), 2);

        // 关键词搜索
        let query = ToolSearchQuery {
            keyword: Some("搜索".to_string()),
            ..Default::default()
        };
        let results = discoverer.search(&query);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "search_code");
    }

    #[test]
    fn test_discoverer_usage_stats() {
        let mut discoverer = ToolDiscoverer::new();
        discoverer.register(
            EnhancedToolMetadata::builder("test_tool", "测试工具").build(),
        );

        discoverer.record_call("test_tool", true, 100);
        discoverer.record_call("test_tool", true, 200);
        discoverer.record_call("test_tool", false, 50);

        let stats = discoverer.get_usage_stats("test_tool").unwrap();
        assert_eq!(stats.call_count, 3);
        assert_eq!(stats.success_count, 2);
        assert_eq!(stats.failure_count, 1);
        assert_eq!(stats.total_execution_ms, 350);
    }

    // ── 编排器测试 ──

    #[test]
    fn test_sequential_plan() {
        let mut discoverer = ToolDiscoverer::new();
        discoverer.register(
            EnhancedToolMetadata::builder("tool_a", "工具A")
                .avg_execution_ms(100)
                .build(),
        );
        discoverer.register(
            EnhancedToolMetadata::builder("tool_b", "工具B")
                .avg_execution_ms(200)
                .build(),
        );

        let orchestrator = ToolOrchestrator::new(discoverer);
        let plan = orchestrator.sequential_plan(
            "测试顺序执行",
            vec![
                ("tool_a", serde_json::json!({"arg": 1})),
                ("tool_b", serde_json::json!({"arg": 2})),
            ],
        );

        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[1].depends_on, vec!["step_1"]);
    }

    #[test]
    fn test_execution_order_resolution() {
        let mut discoverer = ToolDiscoverer::new();
        discoverer.register(
            EnhancedToolMetadata::builder("tool_a", "工具A").build(),
        );
        discoverer.register(
            EnhancedToolMetadata::builder("tool_b", "工具B").build(),
        );
        discoverer.register(
            EnhancedToolMetadata::builder("tool_c", "工具C").build(),
        );

        let orchestrator = ToolOrchestrator::new(discoverer);
        let plan = ToolOrchestrationPlan {
            steps: vec![
                OrchestrationStep {
                    id: "step_1".to_string(),
                    tool_name: "tool_a".to_string(),
                    arguments: serde_json::json!({}),
                    depends_on: vec![],
                    parallel: false,
                    description: None,
                    max_retries: 0,
                    timeout_ms: None,
                },
                OrchestrationStep {
                    id: "step_2".to_string(),
                    tool_name: "tool_b".to_string(),
                    arguments: serde_json::json!({}),
                    depends_on: vec!["step_1".to_string()],
                    parallel: false,
                    description: None,
                    max_retries: 0,
                    timeout_ms: None,
                },
                OrchestrationStep {
                    id: "step_3".to_string(),
                    tool_name: "tool_c".to_string(),
                    arguments: serde_json::json!({}),
                    depends_on: vec!["step_1".to_string()],
                    parallel: false,
                    description: None,
                    max_retries: 0,
                    timeout_ms: None,
                },
            ],
            description: "测试".to_string(),
            estimated_total_ms: 0,
        };

        let order = orchestrator.resolve_execution_order(&plan);
        assert_eq!(order.len(), 2);
        assert_eq!(order[0].len(), 1); // step_1
        assert_eq!(order[1].len(), 2); // step_2, step_3
    }

    /// R12-TOOL-001 回归测试：parallel_plan 跨批依赖不得包含自身、不得重复、
    /// 不得造成自环；且 resolve_execution_order 不应静默丢弃任何步骤。
    #[test]
    fn test_parallel_plan_cross_batch_dependencies() {
        let mut discoverer = ToolDiscoverer::new();
        for name in ["tool_a", "tool_b", "tool_c"] {
            discoverer.register(EnhancedToolMetadata::builder(name, name).build());
        }
        let orchestrator = ToolOrchestrator::new(discoverer);
        let plan = orchestrator.parallel_plan(
            "测试并行计划",
            vec![
                vec![("tool_a", serde_json::json!({}))],
                vec![("tool_b", serde_json::json!({}))],
                vec![("tool_c", serde_json::json!({}))],
            ],
        );

        // 结构：step_1(a) / step_2(b) / step_3(c)
        assert!(plan.steps[0].depends_on.is_empty());
        // b 只依赖更早批次的 step_1，不得包含自身 step_2 或重复
        assert_eq!(plan.steps[1].depends_on, vec!["step_1"]);
        // c 依赖 step_1、step_2，不得包含自身 step_3 或重复
        assert_eq!(plan.steps[2].depends_on, vec!["step_1", "step_2"]);

        // 依赖无自环，拓扑解析必须输出全部 3 步（不静默丢弃）
        let order = orchestrator.resolve_execution_order(&plan);
        let total_steps: usize = order.iter().map(|b| b.len()).sum();
        assert_eq!(total_steps, 3);
        assert_eq!(order[0], vec!["step_1"]);
    }

    // ── 安全审计器测试 ──

    #[test]
    fn test_security_auditor_deny_tool() {
        let policy = ToolSecurityPolicy {
            denied_tools: vec!["dangerous_tool".to_string()],
            ..Default::default()
        };
        let auditor = ToolSecurityAuditor::new(policy);
        let meta = EnhancedToolMetadata::builder("dangerous_tool", "危险工具").build();

        let result = auditor.check_tool("dangerous_tool", &meta);
        assert!(!result.is_allowed());
    }

    #[test]
    fn test_security_auditor_needs_confirmation() {
        let policy = ToolSecurityPolicy::default();
        let auditor = ToolSecurityAuditor::new(policy);

        assert!(auditor.needs_confirmation("delete_file"));
        assert!(auditor.needs_confirmation("rm_rf"));
        assert!(!auditor.needs_confirmation("read_file"));
        assert!(!auditor.needs_confirmation("search_code"));
    }

    #[test]
    fn test_security_auditor_rate_limit() {
        let policy = ToolSecurityPolicy {
            max_calls_per_minute: Some(2),
            require_confirmation: false,
            ..Default::default()
        };
        let mut auditor = ToolSecurityAuditor::new(policy);

        assert!(auditor.record_call_and_check_rate("test_tool").is_allowed());
        assert!(auditor.record_call_and_check_rate("test_tool").is_allowed());
        assert!(!auditor.record_call_and_check_rate("test_tool").is_allowed());
    }

    #[test]
    fn test_tool_category_display() {
        assert_eq!(ToolCategory::FileSystem.to_string(), "文件系统");
        assert_eq!(ToolCategory::Git.to_string(), "版本控制");
        assert_eq!(ToolCategory::AI.to_string(), "AI");
    }

    #[test]
    fn test_tool_permission_display() {
        assert_eq!(ToolPermission::ReadFile.to_string(), "读取文件");
        assert_eq!(ToolPermission::ExecuteCommand.to_string(), "执行命令");
    }

    #[test]
    fn test_validation_result_serialization() {
        let result = ValidationResult {
            valid: true,
            errors: vec![],
            warnings: vec!["test warning".to_string()],
        };

        let json = serde_json::to_string(&result).unwrap();
        let deserialized: ValidationResult = serde_json::from_str(&json).unwrap();
        assert!(deserialized.valid);
        assert_eq!(deserialized.warnings.len(), 1);
    }

    #[test]
    fn test_tool_metadata_serialization() {
        let meta = EnhancedToolMetadata::builder("test", "测试工具")
            .version("1.0.0")
            .category(ToolCategory::FileSystem)
            .build();

        let json = serde_json::to_string(&meta).unwrap();
        let deserialized: EnhancedToolMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "test");
        assert_eq!(deserialized.version, "1.0.0");
    }
}