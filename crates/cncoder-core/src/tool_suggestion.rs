// =============================================================================
// CnCoder Core - 工具推荐引擎
// =============================================================================
// 基于当前任务上下文，智能推荐 Agent 可能需要的工具。
//
// 设计要点：
// - 任务描述关键词匹配：根据用户的任务描述推荐相关工具
// - 上下文感知：根据当前工作区文件类型、已有工具调用历史推荐
// - 工具依赖链：推荐工具的同时推荐相关配套工具
// - 使用频率加权：常用工具排名更高
// - 评分排序：多维度评分后排序推荐
//
// 借鉴 jcode 的设计理念，但做了增强：
// - 支持工具依赖链推荐（推荐 A 工具时同时推荐配套的 B/C 工具）
// - 支持文件类型感知推荐
// - 支持使用频率加权
// =============================================================================

use std::collections::HashMap;
use tracing::debug;

// =============================================================================
// 推荐上下文
// =============================================================================

/// 工具推荐上下文
#[derive(Debug, Clone)]
pub struct SuggestionContext {
    /// 用户任务描述
    pub task_description: String,
    /// 当前工作区文件类型（扩展名列表）
    pub file_extensions: Vec<String>,
    /// 最近使用的工具（工具名列表）
    pub recent_tools: Vec<String>,
    /// 当前项目类型（如 "rust", "python", "web"）
    pub project_type: Option<String>,
}

/// 工具候选项
#[derive(Debug, Clone)]
pub struct ToolCandidate {
    /// 工具名
    pub name: String,
    /// 工具描述
    pub description: String,
    /// 推荐分数（0.0-1.0）
    pub score: f64,
    /// 推荐理由
    pub reason: String,
    /// 是否为核心推荐
    pub is_primary: bool,
    /// 配套工具（依赖链）
    pub companion_tools: Vec<String>,
}

/// 推荐结果
#[derive(Debug, Clone)]
pub struct SuggestionResult {
    /// 推荐的工具列表（按分数排序）
    pub tools: Vec<ToolCandidate>,
    /// 推荐摘要
    pub summary: String,
}

// =============================================================================
// 工具推荐引擎
// =============================================================================

/// 工具推荐引擎
pub struct ToolSuggestionEngine {
    /// 工具知识库：工具名 → (描述, 关键词, 依赖工具)
    tool_knowledge: HashMap<String, (String, Vec<String>, Vec<String>)>,
    /// 工具使用频率统计
    tool_usage_frequency: HashMap<String, u64>,
    /// 文件类型 → 推荐工具映射
    file_type_tools: HashMap<String, Vec<String>>,
    /// 任务关键词 → 推荐工具映射
    task_keyword_tools: HashMap<String, Vec<String>>,
}

impl ToolSuggestionEngine {
    /// 创建推荐引擎
    pub fn new() -> Self {
        let mut engine = Self {
            tool_knowledge: HashMap::new(),
            tool_usage_frequency: HashMap::new(),
            file_type_tools: HashMap::new(),
            task_keyword_tools: HashMap::new(),
        };
        engine.initialize_knowledge_base();
        engine
    }

    /// 初始化知识库
    fn initialize_knowledge_base(&mut self) {
        // ── 工具知识库 ──
        // 格式：(描述, 关键词, 配套工具)

        // 文件操作
        self.add_tool(
            "read",
            "读取文件内容",
            vec!["读取".to_string(), "查看".to_string(), "打开".to_string(), "读".to_string(), "文件".to_string(), "read".to_string(), "view".to_string(), "open".to_string()],
            vec!["grep".to_string(), "glob".to_string()],
        );
        self.add_tool(
            "write",
            "写入文件内容",
            vec!["写入".to_string(), "创建".to_string(), "保存".to_string(), "写".to_string(), "write".to_string(), "create".to_string(), "save".to_string()],
            vec!["read".to_string()],
        );
        self.add_tool(
            "edit",
            "编辑文件内容（SEARCH/REPLACE）",
            vec!["编辑".to_string(), "修改".to_string(), "替换".to_string(), "修改".to_string(), "edit".to_string(), "modify".to_string(), "replace".to_string()],
            vec!["read".to_string(), "grep".to_string()],
        );
        self.add_tool(
            "delete_file",
            "删除文件",
            vec!["删除".to_string(), "移除".to_string(), "delete".to_string(), "remove".to_string()],
            vec![],
        );

        // 搜索
        self.add_tool(
            "grep",
            "在文件中搜索文本（正则表达式）",
            vec!["搜索".to_string(), "查找".to_string(), "grep".to_string(), "search".to_string(), "find".to_string(), "正则".to_string()],
            vec!["read".to_string()],
        );
        self.add_tool(
            "glob",
            "按文件名模式查找文件",
            vec!["查找".to_string(), "文件".to_string(), "匹配".to_string(), "glob".to_string(), "find".to_string(), "pattern".to_string()],
            vec!["read".to_string()],
        );
        self.add_tool(
            "search_codebase",
            "语义搜索代码库",
            vec!["搜索".to_string(), "语义".to_string(), "代码".to_string(), "search".to_string(), "semantic".to_string(), "code".to_string()],
            vec!["read".to_string()],
        );

        // Git
        self.add_tool(
            "git_diff",
            "查看 Git 差异",
            vec!["git".to_string(), "diff".to_string(), "差异".to_string(), "变更".to_string(), "change".to_string()],
            vec!["git_log".to_string(), "git_status".to_string()],
        );
        self.add_tool(
            "git_status",
            "查看 Git 状态",
            vec!["git".to_string(), "status".to_string(), "状态".to_string(), "status".to_string()],
            vec!["git_diff".to_string()],
        );
        self.add_tool(
            "git_commit",
            "提交 Git 更改",
            vec!["git".to_string(), "commit".to_string(), "提交".to_string(), "commit".to_string()],
            vec!["git_diff".to_string(), "git_status".to_string()],
        );
        self.add_tool(
            "git_log",
            "查看 Git 日志",
            vec!["git".to_string(), "log".to_string(), "日志".to_string(), "历史".to_string(), "history".to_string()],
            vec![],
        );
        self.add_tool(
            "git_pull",
            "拉取远程更改",
            vec!["git".to_string(), "pull".to_string(), "拉取".to_string(), "更新".to_string(), "pull".to_string(), "update".to_string()],
            vec!["git_status".to_string()],
        );
        self.add_tool(
            "git_push",
            "推送本地更改",
            vec!["git".to_string(), "push".to_string(), "推送".to_string(), "上传".to_string(), "push".to_string()],
            vec!["git_status".to_string(), "git_diff".to_string()],
        );

        // 代码分析
        self.add_tool(
            "get_symbol",
            "获取代码符号信息",
            vec!["符号".to_string(), "symbol".to_string(), "函数".to_string(), "类".to_string(), "定义".to_string(), "function".to_string(), "class".to_string(), "definition".to_string()],
            vec!["find_references".to_string()],
        );
        self.add_tool(
            "find_references",
            "查找代码引用",
            vec!["引用".to_string(), "reference".to_string(), "调用".to_string(), "usage".to_string(), "call".to_string()],
            vec!["get_symbol".to_string(), "get_definition".to_string()],
        );
        self.add_tool(
            "get_definition",
            "跳转到定义",
            vec!["定义".to_string(), "definition".to_string(), "goto".to_string(), "跳转".to_string()],
            vec!["find_references".to_string()],
        );

        // 代码图谱
        self.add_tool(
            "//REMOVED_CODEGRAPH//codegraph_query",
            "查询代码知识图谱",
            vec!["图谱".to_string(), "graph".to_string(), "关系".to_string(), "依赖".to_string(), "dependency".to_string(), "relation".to_string()],
            vec!["//REMOVED_CODEGRAPH//codegraph_search".to_string()],
        );
        self.add_tool(
            "//REMOVED_CODEGRAPH//codegraph_search",
            "搜索代码知识图谱",
            vec!["图谱".to_string(), "graph".to_string(), "搜索".to_string(), "search".to_string()],
            vec!["//REMOVED_CODEGRAPH//codegraph_query".to_string()],
        );

        // 测试
        self.add_tool(
            "test_gen",
            "生成测试代码",
            vec!["测试".to_string(), "test".to_string(), "单元测试".to_string(), "unit test".to_string(), "生成测试".to_string()],
            vec!["read".to_string()],
        );

        // 运行命令
        self.add_tool(
            "run_command",
            "执行终端命令",
            vec!["运行".to_string(), "执行".to_string(), "命令".to_string(), "run".to_string(), "execute".to_string(), "command".to_string(), "终端".to_string(), "terminal".to_string()],
            vec![],
        );

        // —— 文件类型 → 推荐工具映射 ——
        self.file_type_tools.insert(
            "rs".to_string(),
            vec!["cargo_check".to_string(), "cargo_test".to_string(), "cargo_build".to_string(), "test_gen".to_string()],
        );
        self.file_type_tools.insert(
            "py".to_string(),
            vec!["run_command".to_string(), "test_gen".to_string()],
        );
        self.file_type_tools.insert(
            "ts".to_string(),
            vec!["run_command".to_string(), "test_gen".to_string()],
        );
        self.file_type_tools.insert(
            "tsx".to_string(),
            vec!["run_command".to_string(), "test_gen".to_string()],
        );
        self.file_type_tools.insert(
            "js".to_string(),
            vec!["run_command".to_string(), "test_gen".to_string()],
        );
        self.file_type_tools.insert(
            "jsx".to_string(),
            vec!["run_command".to_string(), "test_gen".to_string()],
        );
        self.file_type_tools.insert(
            "go".to_string(),
            vec!["run_command".to_string(), "test_gen".to_string()],
        );
        self.file_type_tools.insert(
            "java".to_string(),
            vec!["run_command".to_string(), "test_gen".to_string()],
        );
        self.file_type_tools.insert(
            "toml".to_string(),
            vec!["read".to_string(), "edit".to_string()],
        );
        self.file_type_tools.insert(
            "json".to_string(),
            vec!["read".to_string(), "edit".to_string()],
        );
        self.file_type_tools.insert(
            "yaml".to_string(),
            vec!["read".to_string(), "edit".to_string()],
        );
        self.file_type_tools.insert(
            "yml".to_string(),
            vec!["read".to_string(), "edit".to_string()],
        );
        self.file_type_tools.insert(
            "md".to_string(),
            vec!["read".to_string(), "edit".to_string(), "write".to_string()],
        );

        // —— 任务关键词 → 推荐工具映射 ——
        self.task_keyword_tools.insert(
            "bug".to_string(),
            vec!["grep".to_string(), "read".to_string(), "edit".to_string(), "git_diff".to_string(), "test_gen".to_string()],
        );
        self.task_keyword_tools.insert(
            "修复".to_string(),
            vec!["grep".to_string(), "read".to_string(), "edit".to_string(), "git_diff".to_string(), "test_gen".to_string()],
        );
        self.task_keyword_tools.insert(
            "fix".to_string(),
            vec!["grep".to_string(), "read".to_string(), "edit".to_string(), "git_diff".to_string(), "test_gen".to_string()],
        );
        self.task_keyword_tools.insert(
            "实现".to_string(),
            vec!["read".to_string(), "write".to_string(), "edit".to_string(), "test_gen".to_string(), "get_symbol".to_string()],
        );
        self.task_keyword_tools.insert(
            "implement".to_string(),
            vec!["read".to_string(), "write".to_string(), "edit".to_string(), "test_gen".to_string(), "get_symbol".to_string()],
        );
        self.task_keyword_tools.insert(
            "重构".to_string(),
            vec!["grep".to_string(), "read".to_string(), "edit".to_string(), "find_references".to_string(), "get_symbol".to_string(), "test_gen".to_string()],
        );
        self.task_keyword_tools.insert(
            "refactor".to_string(),
            vec!["grep".to_string(), "read".to_string(), "edit".to_string(), "find_references".to_string(), "get_symbol".to_string(), "test_gen".to_string()],
        );
        self.task_keyword_tools.insert(
            "测试".to_string(),
            vec!["test_gen".to_string(), "read".to_string(), "run_command".to_string()],
        );
        self.task_keyword_tools.insert(
            "test".to_string(),
            vec!["test_gen".to_string(), "read".to_string(), "run_command".to_string()],
        );
        self.task_keyword_tools.insert(
            "搜索".to_string(),
            vec!["grep".to_string(), "glob".to_string(), "search_codebase".to_string(), "//REMOVED_CODEGRAPH//codegraph_search".to_string()],
        );
        self.task_keyword_tools.insert(
            "search".to_string(),
            vec!["grep".to_string(), "glob".to_string(), "search_codebase".to_string(), "//REMOVED_CODEGRAPH//codegraph_search".to_string()],
        );
        self.task_keyword_tools.insert(
            "查找".to_string(),
            vec!["grep".to_string(), "glob".to_string(), "search_codebase".to_string(), "find_references".to_string()],
        );
        self.task_keyword_tools.insert(
            "find".to_string(),
            vec!["grep".to_string(), "glob".to_string(), "search_codebase".to_string(), "find_references".to_string()],
        );
        self.task_keyword_tools.insert(
            "git".to_string(),
            vec!["git_status".to_string(), "git_diff".to_string(), "git_commit".to_string(), "git_log".to_string(), "git_pull".to_string(), "git_push".to_string()],
        );
        self.task_keyword_tools.insert(
            "提交".to_string(),
            vec!["git_status".to_string(), "git_diff".to_string(), "git_commit".to_string()],
        );
        self.task_keyword_tools.insert(
            "commit".to_string(),
            vec!["git_status".to_string(), "git_diff".to_string(), "git_commit".to_string()],
        );
        self.task_keyword_tools.insert(
            "分析".to_string(),
            vec!["read".to_string(), "grep".to_string(), "get_symbol".to_string(), "find_references".to_string(), "//REMOVED_CODEGRAPH//codegraph_query".to_string()],
        );
        self.task_keyword_tools.insert(
            "analyze".to_string(),
            vec!["read".to_string(), "grep".to_string(), "get_symbol".to_string(), "find_references".to_string(), "//REMOVED_CODEGRAPH//codegraph_query".to_string()],
        );
        self.task_keyword_tools.insert(
            "理解".to_string(),
            vec!["read".to_string(), "grep".to_string(), "get_symbol".to_string(), "find_references".to_string(), "//REMOVED_CODEGRAPH//codegraph_query".to_string()],
        );
        self.task_keyword_tools.insert(
            "understand".to_string(),
            vec!["read".to_string(), "grep".to_string(), "get_symbol".to_string(), "find_references".to_string(), "//REMOVED_CODEGRAPH//codegraph_query".to_string()],
        );
        self.task_keyword_tools.insert(
            "文档".to_string(),
            vec!["read".to_string(), "write".to_string(), "edit".to_string()],
        );
        self.task_keyword_tools.insert(
            "document".to_string(),
            vec!["read".to_string(), "write".to_string(), "edit".to_string()],
        );
        self.task_keyword_tools.insert(
            "构建".to_string(),
            vec!["run_command".to_string()],
        );
        self.task_keyword_tools.insert(
            "build".to_string(),
            vec!["run_command".to_string()],
        );
        self.task_keyword_tools.insert(
            "部署".to_string(),
            vec!["run_command".to_string(), "read".to_string(), "edit".to_string()],
        );
        self.task_keyword_tools.insert(
            "deploy".to_string(),
            vec!["run_command".to_string(), "read".to_string(), "edit".to_string()],
        );
    }

    /// 添加工具到知识库
    fn add_tool(
        &mut self,
        name: &str,
        description: &str,
        keywords: Vec<String>,
        companions: Vec<String>,
    ) {
        self.tool_knowledge.insert(
            name.to_string(),
            (
                description.to_string(),
                keywords,
                companions,
            ),
        );
    }

    /// 记录工具使用
    pub fn record_tool_usage(&mut self, tool_name: &str) {
        *self.tool_usage_frequency.entry(tool_name.to_string()).or_insert(0) += 1;
    }

    /// 获取工具描述
    pub fn get_tool_description(&self, tool_name: &str) -> Option<&str> {
        self.tool_knowledge
            .get(tool_name)
            .map(|(desc, _, _)| desc.as_str())
    }

    /// 获取工具的配套工具
    pub fn get_companion_tools(&self, tool_name: &str) -> Vec<String> {
        self.tool_knowledge
            .get(tool_name)
            .map(|(_, _, companions)| companions.clone())
            .unwrap_or_default()
    }

    /// 推荐工具
    ///
    /// 根据上下文多维度评分，返回排序后的推荐列表。
    pub fn suggest(&self, context: &SuggestionContext) -> SuggestionResult {
        let mut scores: HashMap<String, f64> = HashMap::new();
        let mut reasons: HashMap<String, Vec<String>> = HashMap::new();

        // 维度 1：任务描述关键词匹配（权重 0.40）
        let task_lower = context.task_description.to_lowercase();
        for (keyword, tools) in &self.task_keyword_tools {
            if task_lower.contains(keyword.as_str()) {
                for tool in tools {
                    let score = scores.entry(tool.clone()).or_insert(0.0);
                    *score += 0.40;
                    reasons
                        .entry(tool.clone())
                        .or_default()
                        .push(format!("任务关键词匹配: \"{}\"", keyword));
                }
            }
        }

        // 维度 2：工具描述关键词匹配（权重 0.30）
        for (tool_name, (_desc, keywords, _)) in &self.tool_knowledge {
            for keyword in keywords {
                if task_lower.contains(keyword.as_str()) {
                    let score = scores.entry(tool_name.clone()).or_insert(0.0);
                    *score += 0.30 / keywords.len() as f64;
                    reasons
                        .entry(tool_name.clone())
                        .or_default()
                        .push(format!("工具描述匹配: \"{}\"", keyword));
                    break;
                }
            }
        }

        // 维度 3：文件类型匹配（权重 0.15）
        for ext in &context.file_extensions {
            if let Some(tools) = self.file_type_tools.get(ext.as_str()) {
                for tool in tools {
                    let score = scores.entry(tool.clone()).or_insert(0.0);
                    *score += 0.15;
                    reasons
                        .entry(tool.clone())
                        .or_default()
                        .push(format!("文件类型匹配: .{}", ext));
                }
            }
        }

        // 维度 4：使用频率加权（权重 0.10）
        let max_freq = self
            .tool_usage_frequency
            .values()
            .max()
            .copied()
            .unwrap_or(1)
            .max(1);
        for (tool_name, freq) in &self.tool_usage_frequency {
            let normalized = *freq as f64 / max_freq as f64;
            let score = scores.entry(tool_name.clone()).or_insert(0.0);
            *score += normalized * 0.10;
            reasons
                .entry(tool_name.clone())
                .or_default()
                .push(format!("使用频率: {} 次", freq));
        }

        // 维度 5：最近使用工具的相关工具（权重 0.05）
        for recent_tool in &context.recent_tools {
            let companions = self.get_companion_tools(recent_tool);
            for companion in &companions {
                let score = scores.entry(companion.clone()).or_insert(0.0);
                *score += 0.05;
                reasons
                    .entry(companion.clone())
                    .or_default()
                    .push(format!("与最近使用的 {} 配套", recent_tool));
            }
        }

        // 收集并排序
        let mut candidates: Vec<ToolCandidate> = scores
            .into_iter()
            .filter(|(_, score)| *score >= 0.05) // 过滤低分
            .map(|(name, score)| {
                let (desc, _, companions) = self.tool_knowledge.get(&name).cloned().unwrap_or_else(|| {
                    (name.clone(), vec![], vec![])
                });
                let reason = reasons
                    .get(&name)
                    .map(|r| r.join("; "))
                    .unwrap_or_default();
                let is_primary = score >= 0.3;
                ToolCandidate {
                    name: name.clone(),
                    description: desc,
                    score: (score * 100.0).round() / 100.0, // 保留两位小数
                    reason,
                    is_primary,
                    companion_tools: companions,
                }
            })
            .collect();

        // 按分数降序排序
        candidates.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));

        // 生成摘要
        let primary_count = candidates.iter().filter(|c| c.is_primary).count();
        let summary = if candidates.is_empty() {
            "未找到匹配的工具推荐，请尝试更具体的任务描述。".to_string()
        } else {
            format!(
                "基于当前任务，推荐 {} 个工具（其中 {} 个核心推荐）",
                candidates.len(),
                primary_count
            )
        };

        debug!(
            "工具推荐: {} 个候选 (任务: \"{}\")",
            candidates.len(),
            &context.task_description.chars().take(50).collect::<String>()
        );

        SuggestionResult {
            tools: candidates,
            summary,
        }
    }

    /// 快速推荐：仅返回工具名列表
    pub fn suggest_tool_names(&self, context: &SuggestionContext) -> Vec<String> {
        self.suggest(context)
            .tools
            .into_iter()
            .filter(|c| c.is_primary)
            .map(|c| c.name)
            .collect()
    }

    /// 获取所有已知工具名
    pub fn known_tools(&self) -> Vec<String> {
        self.tool_knowledge.keys().cloned().collect()
    }
}

impl Default for ToolSuggestionEngine {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 全局推荐引擎
// =============================================================================

use std::sync::{LazyLock, Mutex};

static GLOBAL_SUGGESTION_ENGINE: LazyLock<Mutex<ToolSuggestionEngine>> =
    LazyLock::new(|| {
        Mutex::new(ToolSuggestionEngine::new())
    });

/// 获取全局工具推荐引擎
pub fn global_tool_suggestion_engine() -> &'static Mutex<ToolSuggestionEngine> {
    &GLOBAL_SUGGESTION_ENGINE
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_context(task: &str, exts: Vec<String>) -> SuggestionContext {
        SuggestionContext {
            task_description: task.to_string(),
            file_extensions: exts,
            recent_tools: vec![],
            project_type: None,
        }
    }

    #[test]
    fn test_suggest_for_bug_fix() {
        let engine = ToolSuggestionEngine::new();
        let ctx = make_context("修复一个bug，文件读取失败", vec!["rs".to_string()]);
        let result = engine.suggest(&ctx);

        assert!(!result.tools.is_empty());
        // 修复 bug 应该推荐 grep, read, edit 等
        let tool_names: Vec<String> = result.tools.iter().map(|t| t.name.clone()).collect();
        assert!(tool_names.contains(&"grep".to_string()));
        assert!(tool_names.contains(&"read".to_string()));
        assert!(tool_names.contains(&"edit".to_string()));
    }

    #[test]
    fn test_suggest_for_testing() {
        let engine = ToolSuggestionEngine::new();
        let ctx = make_context("为这个函数生成单元测试", vec!["py".to_string()]);
        let result = engine.suggest(&ctx);

        let tool_names: Vec<String> = result.tools.iter().map(|t| t.name.clone()).collect();
        assert!(tool_names.contains(&"test_gen".to_string()));
    }

    #[test]
    fn test_suggest_for_git() {
        let engine = ToolSuggestionEngine::new();
        let ctx = make_context("提交代码到git", vec![]);
        let result = engine.suggest(&ctx);

        let tool_names: Vec<String> = result.tools.iter().map(|t| t.name.clone()).collect();
        assert!(tool_names.contains(&"git_commit".to_string()));
        assert!(tool_names.contains(&"git_diff".to_string()));
    }

    #[test]
    fn test_suggest_for_search() {
        let engine = ToolSuggestionEngine::new();
        let ctx = make_context("搜索所有调用 authenticate 函数的地方", vec!["rs".to_string()]);
        let result = engine.suggest(&ctx);

        let tool_names: Vec<String> = result.tools.iter().map(|t| t.name.clone()).collect();
        assert!(tool_names.contains(&"grep".to_string()));
        assert!(tool_names.contains(&"find_references".to_string()));
    }

    #[test]
    fn test_suggest_with_recent_tools() {
        let engine = ToolSuggestionEngine::new();
        let ctx = SuggestionContext {
            task_description: "实现新功能".to_string(),
            file_extensions: vec!["rs".to_string()],
            recent_tools: vec!["read".to_string()],
            project_type: None,
        };
        let result = engine.suggest(&ctx);

        let tool_names: Vec<String> = result.tools.iter().map(|t| t.name.clone()).collect();
        // read 的配套工具 grep 和 glob 应该被推荐
        let has_grep = tool_names.contains(&"grep".to_string());
        let has_glob = tool_names.contains(&"glob".to_string());
        assert!(has_grep || has_glob, "应推荐 read 的配套工具");
    }

    #[test]
    fn test_suggest_empty() {
        let engine = ToolSuggestionEngine::new();
        let ctx = make_context("xyzzy123_nonexistent_task", vec![]);
        let result = engine.suggest(&ctx);
        // 可能为空或很少
        assert!(result.tools.len() <= 2, "不匹配的任务应返回很少的推荐");
    }

    #[test]
    fn test_record_usage() {
        let mut engine = ToolSuggestionEngine::new();
        engine.record_tool_usage("read");
        engine.record_tool_usage("read");
        engine.record_tool_usage("grep");

        let ctx = make_context("查看文件", vec![]);
        let result = engine.suggest(&ctx);
        // read 应该因为使用频率高而排名靠前
        if let Some(_first) = result.tools.first() {
            // read 应该排名靠前
            let read_tool = result.tools.iter().find(|t| t.name == "read");
            let grep_tool = result.tools.iter().find(|t| t.name == "grep");
            if let (Some(r), Some(g)) = (read_tool, grep_tool) {
                assert!(r.score >= g.score, "read 使用频率更高，应排名更靠前");
            }
        }
    }

    #[test]
    fn test_companion_tools() {
        let engine = ToolSuggestionEngine::new();
        let companions = engine.get_companion_tools("read");
        // read 的配套工具应包含 grep 和 glob
        assert!(companions.contains(&"grep".to_string()));
        assert!(companions.contains(&"glob".to_string()));
    }

    #[test]
    fn test_privacy_hardening() {
        // 空输入保护
        let engine = ToolSuggestionEngine::new();
        let ctx = SuggestionContext {
            task_description: String::new(),
            file_extensions: vec![],
            recent_tools: vec![],
            project_type: None,
        };
        let result = engine.suggest(&ctx);
        // 空输入不应 panic
        assert!(result.tools.is_empty());
    }
}