// =============================================================================
// CnCoder Tools - 代码片段管理工具
// =============================================================================
// 借鉴 jcode 的代码片段管理能力，帮助用户管理、搜索和组织代码片段。
// 支持从项目中提取代码片段，按标签分类，全文搜索。
//
// 核心能力：
// 1. 代码片段的增删改查
// 2. 全文搜索与标签过滤
// 3. 从源文件自动提取函数/类作为片段
// 4. JSON 文件的导入/导出
// 5. 持久化存储（自动加载与保存）
// 6. 使用频率统计
// 7. 生成 AI 上下文提示词
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// =============================================================================
// 类型定义
// =============================================================================

/// 代码片段
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeSnippet {
    /// 唯一标识符
    pub id: String,
    /// 片段标题
    pub title: String,
    /// 片段描述
    pub description: String,
    /// 代码内容
    pub code: String,
    /// 编程语言
    pub language: String,
    /// 标签列表
    pub tags: Vec<String>,
    /// 来源文件路径
    pub source_file: Option<String>,
    /// 创建时间（ISO 8601 格式）
    pub created_at: String,
    /// 更新时间（ISO 8601 格式）
    pub updated_at: String,
    /// 使用次数
    pub usage_count: u64,
}

impl CodeSnippet {
    /// 创建新的代码片段
    pub fn new(
        id: String,
        title: String,
        description: String,
        code: String,
        language: String,
        tags: Vec<String>,
        source_file: Option<String>,
    ) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            id,
            title,
            description,
            code,
            language,
            tags,
            source_file,
            created_at: now.clone(),
            updated_at: now,
            usage_count: 0,
        }
    }

    /// 记录一次使用
    pub fn record_usage(&mut self) {
        self.usage_count += 1;
        self.updated_at = chrono::Utc::now().to_rfc3339();
    }

    /// 检查片段是否包含关键词（全文搜索）
    pub fn matches_keyword(&self, keyword: &str) -> bool {
        let kw = keyword.to_lowercase();
        self.title.to_lowercase().contains(&kw)
            || self.description.to_lowercase().contains(&kw)
            || self.code.to_lowercase().contains(&kw)
            || self.tags.iter().any(|t| t.to_lowercase().contains(&kw))
    }

    /// 检查片段是否匹配语言过滤
    pub fn matches_language(&self, language: &str) -> bool {
        if language.is_empty() {
            return true;
        }
        self.language.to_lowercase() == language.to_lowercase()
    }

    /// 检查片段是否包含所有指定标签
    pub fn matches_all_tags(&self, tags: &[String]) -> bool {
        if tags.is_empty() {
            return true;
        }
        tags.iter().all(|t| {
            self.tags
                .iter()
                .any(|st| st.to_lowercase() == t.to_lowercase())
        })
    }

    /// 检查片段是否包含任一指定标签
    pub fn matches_any_tag(&self, tags: &[String]) -> bool {
        if tags.is_empty() {
            return true;
        }
        tags.iter().any(|t| {
            self.tags
                .iter()
                .any(|st| st.to_lowercase() == t.to_lowercase())
        })
    }
}

/// 片段集
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnippetCollection {
    /// 集合名称
    pub name: String,
    /// 集合描述
    pub description: String,
    /// 片段列表
    pub snippets: Vec<CodeSnippet>,
}

impl SnippetCollection {
    /// 创建新的片段集
    pub fn new(name: String, description: String) -> Self {
        Self {
            name,
            description,
            snippets: Vec::new(),
        }
    }

    /// 向集合中添加片段
    pub fn add(&mut self, snippet: CodeSnippet) {
        self.snippets.push(snippet);
    }

    /// 从集合中移除片段
    pub fn remove(&mut self, id: &str) -> Option<CodeSnippet> {
        if let Some(pos) = self.snippets.iter().position(|s| s.id == id) {
            Some(self.snippets.remove(pos))
        } else {
            None
        }
    }

    /// 获取集合中的片段数量
    pub fn len(&self) -> usize {
        self.snippets.len()
    }

    /// 集合是否为空
    pub fn is_empty(&self) -> bool {
        self.snippets.is_empty()
    }
}

/// 排序方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortOrder {
    /// 按标题字母序
    Title,
    /// 按创建时间（最新在前）
    CreatedAt,
    /// 按更新时间（最新在前）
    UpdatedAt,
    /// 按使用次数（最多在前）
    UsageCount,
    /// 按语言
    Language,
}

impl SortOrder {
    /// 从字符串解析排序方式
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "title" => SortOrder::Title,
            "created" | "created_at" => SortOrder::CreatedAt,
            "updated" | "updated_at" => SortOrder::UpdatedAt,
            "usage" | "usage_count" | "popular" => SortOrder::UsageCount,
            "language" | "lang" => SortOrder::Language,
            _ => SortOrder::UpdatedAt,
        }
    }

    /// 获取排序方式名称
    pub fn as_str(&self) -> &'static str {
        match self {
            SortOrder::Title => "title",
            SortOrder::CreatedAt => "created_at",
            SortOrder::UpdatedAt => "updated_at",
            SortOrder::UsageCount => "usage_count",
            SortOrder::Language => "language",
        }
    }
}

/// 片段搜索查询
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnippetSearchQuery {
    /// 搜索关键词
    pub keyword: String,
    /// 语言过滤（空字符串表示不过滤）
    pub language: String,
    /// 标签过滤（AND 逻辑，空列表表示不过滤）
    pub tags: Vec<String>,
    /// 排序方式
    pub sort_order: SortOrder,
    /// 返回结果数量上限（0 表示不限制）
    pub limit: usize,
}

impl SnippetSearchQuery {
    /// 创建新的搜索查询
    pub fn new(keyword: String) -> Self {
        Self {
            keyword,
            language: String::new(),
            tags: Vec::new(),
            sort_order: SortOrder::UpdatedAt,
            limit: 0,
        }
    }

    /// 设置语言过滤
    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = language.into();
        self
    }

    /// 设置标签过滤
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    /// 设置排序方式
    pub fn with_sort_order(mut self, sort_order: SortOrder) -> Self {
        self.sort_order = sort_order;
        self
    }

    /// 设置结果数量上限
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }
}

/// 片段管理器配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnippetManagerConfig {
    /// 存储文件路径（JSON 文件）
    pub storage_path: PathBuf,
    /// 最大片段数（0 表示不限制）
    pub max_snippets: usize,
    /// 是否启用自动提取
    pub auto_extract: bool,
    /// 自动提取的语言列表（空表示所有）
    pub auto_extract_languages: Vec<String>,
    /// 自动提取的最小代码行数
    pub auto_extract_min_lines: usize,
}

impl Default for SnippetManagerConfig {
    fn default() -> Self {
        Self {
            storage_path: PathBuf::from(".cncoder/snippets.json"),
            max_snippets: 10000,
            auto_extract: false,
            auto_extract_languages: Vec::new(),
            auto_extract_min_lines: 3,
        }
    }
}

impl SnippetManagerConfig {
    /// 创建新的配置
    pub fn new(storage_path: PathBuf) -> Self {
        Self {
            storage_path,
            ..Default::default()
        }
    }
}

// =============================================================================
// 片段管理器
// =============================================================================

/// 代码片段管理器
///
/// 负责代码片段的增删改查、搜索、导入导出、持久化存储。
/// 所有片段保存在内存中，通过 `save` 方法持久化到 JSON 文件。
pub struct SnippetManager {
    /// 配置
    config: SnippetManagerConfig,
    /// 由 id 索引的片段映射表
    snippets: HashMap<String, CodeSnippet>,
    /// 片段集列表
    collections: Vec<SnippetCollection>,
}

impl SnippetManager {
    /// 创建新的片段管理器
    ///
    /// 如果存储文件存在，自动加载已有片段。
    pub fn new(config: SnippetManagerConfig) -> Self {
        let mut manager = Self {
            config,
            snippets: HashMap::new(),
            collections: Vec::new(),
        };
        manager.load_from_disk();
        manager
    }

    /// 添加代码片段
    ///
    /// # 参数
    /// - `snippet`: 要添加的片段
    ///
    /// # 返回
    /// 添加成功返回 `Ok(())`，如果超过最大片段数限制则返回错误消息。
    pub fn add_snippet(&mut self, snippet: CodeSnippet) -> Result<(), String> {
        if self.config.max_snippets > 0 && self.snippets.len() >= self.config.max_snippets {
            return Err(format!(
                "已达到最大片段数限制: {}",
                self.config.max_snippets
            ));
        }
        self.snippets.insert(snippet.id.clone(), snippet);
        Ok(())
    }

    /// 删除代码片段
    ///
    /// # 参数
    /// - `id`: 片段 ID
    ///
    /// # 返回
    /// 删除成功返回 `Some(CodeSnippet)`，片段不存在返回 `None`。
    pub fn remove_snippet(&mut self, id: &str) -> Option<CodeSnippet> {
        // 同时从集合中移除
        for collection in &mut self.collections {
            collection.remove(id);
        }
        self.snippets.remove(id)
    }

    /// 获取代码片段
    ///
    /// # 参数
    /// - `id`: 片段 ID
    pub fn get_snippet(&self, id: &str) -> Option<&CodeSnippet> {
        self.snippets.get(id)
    }

    /// 获取代码片段（可变引用），并记录使用
    pub fn get_snippet_mut(&mut self, id: &str) -> Option<&mut CodeSnippet> {
        if let Some(snippet) = self.snippets.get_mut(id) {
            snippet.record_usage();
            Some(snippet)
        } else {
            None
        }
    }

    /// 更新代码片段
    ///
    /// # 参数
    /// - `id`: 片段 ID
    /// - `updater`: 更新函数，接收可变引用
    pub fn update_snippet<F>(&mut self, id: &str, updater: F) -> Result<(), String>
    where
        F: FnOnce(&mut CodeSnippet),
    {
        if let Some(snippet) = self.snippets.get_mut(id) {
            updater(snippet);
            snippet.updated_at = chrono::Utc::now().to_rfc3339();
            Ok(())
        } else {
            Err(format!("片段不存在: {}", id))
        }
    }

    /// 搜索代码片段
    ///
    /// 支持全文搜索（标题、描述、代码内容、标签）、语言过滤、标签过滤。
    ///
    /// # 参数
    /// - `query`: 搜索查询
    ///
    /// # 返回
    /// 匹配的片段列表（已排序）
    pub fn search_snippets(&self, query: &SnippetSearchQuery) -> Vec<&CodeSnippet> {
        let mut results: Vec<&CodeSnippet> = self
            .snippets
            .values()
            .filter(|s| {
                // 关键词过滤
                if !query.keyword.is_empty() && !s.matches_keyword(&query.keyword) {
                    return false;
                }
                // 语言过滤
                if !query.language.is_empty() && !s.matches_language(&query.language) {
                    return false;
                }
                // 标签过滤（AND 逻辑）
                if !query.tags.is_empty() && !s.matches_all_tags(&query.tags) {
                    return false;
                }
                true
            })
            .collect();

        // 排序
        match query.sort_order {
            SortOrder::Title => {
                results.sort_by_key(|a| a.title.to_lowercase());
            }
            SortOrder::CreatedAt => {
                results.sort_by(|a, b| b.created_at.cmp(&a.created_at));
            }
            SortOrder::UpdatedAt => {
                results.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            }
            SortOrder::UsageCount => {
                results.sort_by_key(|b| std::cmp::Reverse(b.usage_count));
            }
            SortOrder::Language => {
                results.sort_by_key(|a| a.language.to_lowercase());
            }
        }

        // 限制结果数量
        if query.limit > 0 && results.len() > query.limit {
            results.truncate(query.limit);
        }

        results
    }

    /// 列出所有片段（支持过滤）
    ///
    /// # 参数
    /// - `language`: 语言过滤（空字符串表示不过滤）
    /// - `tags`: 标签过滤（AND 逻辑，空列表表示不过滤）
    pub fn list_snippets(&self, language: &str, tags: &[String]) -> Vec<&CodeSnippet> {
        let query = SnippetSearchQuery::new(String::new())
            .with_language(language)
            .with_tags(tags.to_vec());
        self.search_snippets(&query)
    }

    /// 获取所有片段
    pub fn all_snippets(&self) -> Vec<&CodeSnippet> {
        self.snippets.values().collect()
    }

    /// 获取片段总数
    pub fn snippet_count(&self) -> usize {
        self.snippets.len()
    }

    /// 从文件中提取代码片段
    ///
    /// 自动识别文件中的函数、类、结构体等定义，提取为代码片段。
    /// 支持 Rust、Python、JavaScript/TypeScript、Go 等语言。
    ///
    /// # 参数
    /// - `path`: 源文件路径
    ///
    /// # 返回
    /// 提取到的片段列表
    pub fn extract_snippets_from_file(&self, path: &Path) -> Vec<CodeSnippet> {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };

        let language = detect_snippet_language(path);
        let file_path = path.to_string_lossy().to_string();

        let mut snippets = Vec::new();

        match language.as_str() {
            "rust" => {
                snippets.extend(extract_rust_definitions(&content, &file_path));
            }
            "python" => {
                snippets.extend(extract_python_definitions(&content, &file_path));
            }
            "javascript" | "typescript" => {
                snippets.extend(extract_js_ts_definitions(&content, &file_path, &language));
            }
            "go" => {
                snippets.extend(extract_go_definitions(&content, &file_path));
            }
            _ => {}
        }

        snippets
    }

    /// 从 JSON 文件导入片段
    ///
    /// # 参数
    /// - `path`: JSON 文件路径
    ///
    /// # 返回
    /// 导入的片段数量，或错误消息
    pub fn import_snippets(&mut self, path: &Path) -> Result<usize, String> {
        let content = std::fs::read_to_string(path).map_err(|e| format!("读取文件失败: {}", e))?;

        let imported: Vec<CodeSnippet> =
            serde_json::from_str(&content).map_err(|e| format!("JSON 解析失败: {}", e))?;

        let count = imported.len();
        for snippet in imported {
            // 如果 ID 已存在则跳过
            if self.snippets.contains_key(&snippet.id) {
                continue;
            }
            if self.config.max_snippets > 0 && self.snippets.len() >= self.config.max_snippets {
                break;
            }
            self.snippets.insert(snippet.id.clone(), snippet);
        }

        Ok(count)
    }

    /// 导出片段到 JSON 文件
    ///
    /// # 参数
    /// - `path`: 目标 JSON 文件路径
    /// - `filter`: 可选的过滤函数，返回 true 表示导出该片段
    ///
    /// # 返回
    /// 导出的片段数量，或错误消息
    pub fn export_snippets<F>(&self, path: &Path, filter: Option<F>) -> Result<usize, String>
    where
        F: Fn(&CodeSnippet) -> bool,
    {
        let snippets: Vec<&CodeSnippet> = if let Some(ref f) = filter {
            self.snippets.values().filter(|s| f(s)).collect()
        } else {
            self.snippets.values().collect()
        };

        let json = serde_json::to_string_pretty(&snippets)
            .map_err(|e| format!("JSON 序列化失败: {}", e))?;

        // 确保父目录存在
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
        }

        std::fs::write(path, &json).map_err(|e| format!("写入文件失败: {}", e))?;

        Ok(snippets.len())
    }

    /// 获取最常用的片段
    ///
    /// # 参数
    /// - `limit`: 返回数量上限
    pub fn get_popular_snippets(&self, limit: usize) -> Vec<&CodeSnippet> {
        let mut snippets: Vec<&CodeSnippet> = self.snippets.values().collect();
        snippets.sort_by_key(|b| std::cmp::Reverse(b.usage_count));
        if limit > 0 && snippets.len() > limit {
            snippets.truncate(limit);
        }
        snippets
    }

    /// 生成片段提示词（用于 AI 上下文）
    ///
    /// 将相关片段格式化为适合注入 AI 对话上下文的文本。
    ///
    /// # 参数
    /// - `context`: 描述当前上下文的字符串（如 "正在编写 Rust 后端代码"），
    ///   管理器会根据上下文自动选择相关片段。
    pub fn generate_snippet_prompt(&self, context: &str) -> String {
        if context.trim().is_empty() {
            return String::new();
        }
        let ctx_lower = context.to_lowercase();

        // 根据上下文智能选择相关片段
        let relevant: Vec<&CodeSnippet> = self
            .snippets
            .values()
            .filter(|s| {
                // 匹配语言
                let lang_match = s.language.to_lowercase().contains(&ctx_lower)
                    || ctx_lower.contains(&s.language.to_lowercase());
                // 匹配标签
                let tag_match = s.tags.iter().any(|t| ctx_lower.contains(&t.to_lowercase()));
                // 匹配标题/描述关键词
                let title_match = s
                    .title
                    .to_lowercase()
                    .split_whitespace()
                    .any(|w| w.len() > 2 && ctx_lower.contains(w));
                lang_match || tag_match || title_match
            })
            .collect();

        if relevant.is_empty() {
            return String::new();
        }

        let mut prompt = String::from("## 相关代码片段\n\n");
        prompt.push_str(&format!(
            "以下是与当前上下文相关的 {} 个代码片段：\n\n",
            relevant.len()
        ));

        for (i, snippet) in relevant.iter().enumerate() {
            prompt.push_str(&format!("### 片段 {}: {}\n", i + 1, snippet.title));
            if !snippet.description.is_empty() {
                prompt.push_str(&format!("**描述**: {}\n", snippet.description));
            }
            prompt.push_str(&format!("**语言**: {}\n", snippet.language));
            if !snippet.tags.is_empty() {
                prompt.push_str(&format!("**标签**: {}\n", snippet.tags.join(", ")));
            }
            prompt.push_str(&format!(
                "```{}\n{}\n```\n\n",
                snippet.language, snippet.code
            ));
        }

        prompt
    }

    /// 创建片段集
    pub fn create_collection(&mut self, name: String, description: String) -> &SnippetCollection {
        let collection = SnippetCollection::new(name, description);
        self.collections.push(collection);
        self.collections.last().unwrap()
    }

    /// 向片段集中添加片段
    pub fn add_to_collection(
        &mut self,
        collection_name: &str,
        snippet_id: &str,
    ) -> Result<(), String> {
        let snippet = self
            .snippets
            .get(snippet_id)
            .cloned()
            .ok_or_else(|| format!("片段不存在: {}", snippet_id))?;

        let collection = self
            .collections
            .iter_mut()
            .find(|c| c.name == collection_name)
            .ok_or_else(|| format!("集合不存在: {}", collection_name))?;

        collection.add(snippet);
        Ok(())
    }

    /// 从片段集中移除片段
    pub fn remove_from_collection(
        &mut self,
        collection_name: &str,
        snippet_id: &str,
    ) -> Result<(), String> {
        let collection = self
            .collections
            .iter_mut()
            .find(|c| c.name == collection_name)
            .ok_or_else(|| format!("集合不存在: {}", collection_name))?;

        collection
            .remove(snippet_id)
            .map(|_| ())
            .ok_or_else(|| format!("片段不在集合中: {}", snippet_id))
    }

    /// 获取所有片段集
    pub fn list_collections(&self) -> &[SnippetCollection] {
        &self.collections
    }

    /// 持久化保存到磁盘
    ///
    /// 将所有片段保存到配置的存储路径（JSON 格式）。
    pub fn save(&self) -> Result<(), String> {
        let snippets: Vec<&CodeSnippet> = self.snippets.values().collect();
        let json = serde_json::to_string_pretty(&snippets)
            .map_err(|e| format!("JSON 序列化失败: {}", e))?;

        if let Some(parent) = self.config.storage_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
        }

        std::fs::write(&self.config.storage_path, &json)
            .map_err(|e| format!("写入文件失败: {}", e))?;

        tracing::debug!(
            "已保存 {} 个片段到 {:?}",
            self.snippets.len(),
            self.config.storage_path
        );
        Ok(())
    }

    /// 从磁盘加载片段
    fn load_from_disk(&mut self) {
        if !self.config.storage_path.exists() {
            return;
        }

        match std::fs::read_to_string(&self.config.storage_path) {
            Ok(content) => match serde_json::from_str::<Vec<CodeSnippet>>(&content) {
                Ok(snippets) => {
                    for snippet in snippets {
                        self.snippets.insert(snippet.id.clone(), snippet);
                    }
                    tracing::info!(
                        "从 {:?} 加载了 {} 个片段",
                        self.config.storage_path,
                        self.snippets.len()
                    );
                }
                Err(e) => {
                    tracing::warn!("解析片段文件失败: {}", e);
                }
            },
            Err(e) => {
                tracing::warn!("读取片段文件失败: {}", e);
            }
        }
    }

    /// 获取所有标签
    pub fn all_tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = self
            .snippets
            .values()
            .flat_map(|s| s.tags.clone())
            .collect();
        tags.sort();
        tags.dedup();
        tags
    }

    /// 获取所有语言
    pub fn all_languages(&self) -> Vec<String> {
        let mut languages: Vec<String> =
            self.snippets.values().map(|s| s.language.clone()).collect();
        languages.sort();
        languages.dedup();
        languages
    }

    /// 清除所有片段
    pub fn clear(&mut self) {
        self.snippets.clear();
        self.collections.clear();
    }
}

// =============================================================================
// 代码提取辅助函数
// =============================================================================

/// 从文件路径检测语言
fn detect_snippet_language(path: &Path) -> String {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => "rust",
        Some("py") => "python",
        Some("js") | Some("mjs") => "javascript",
        Some("ts") => "typescript",
        Some("jsx") => "javascript",
        Some("tsx") => "typescript",
        Some("go") => "go",
        _ => "unknown",
    }
    .to_string()
}

/// 从 Rust 源码中提取函数和结构体定义
fn extract_rust_definitions(content: &str, file_path: &str) -> Vec<CodeSnippet> {
    let mut snippets = Vec::new();
    let lines = content.lines().enumerate().peekable();

    // 收集前面的文档注释
    let mut doc_comment = String::new();

    for (line_num, line) in lines {
        let trimmed = line.trim();

        // 收集文档注释
        if trimmed.starts_with("///") {
            let doc = trimmed.trim_start_matches("///").trim();
            if !doc_comment.is_empty() {
                doc_comment.push(' ');
            }
            doc_comment.push_str(doc);
            continue;
        }
        if trimmed.starts_with("//!") {
            // 模块级文档注释，跳过
            doc_comment.clear();
            continue;
        }

        // 检查是否是函数定义
        if let Some(name) = extract_rust_fn_name(trimmed) {
            let code = extract_block_content(content, line_num);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} 函数", name)
                } else {
                    doc_comment.clone()
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    format!("{}\n{}", line, code),
                    "rust".to_string(),
                    vec!["function".to_string(), "rust".to_string()],
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
            continue;
        }

        // 检查是否是结构体定义
        if let Some(name) = extract_rust_struct_name(trimmed) {
            let code = extract_block_content(content, line_num);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} 结构体", name)
                } else {
                    doc_comment.clone()
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    format!("{}\n{}", line, code),
                    "rust".to_string(),
                    vec!["struct".to_string(), "rust".to_string()],
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
            continue;
        }

        // 检查是否是枚举定义
        if let Some(name) = extract_rust_enum_name(trimmed) {
            let code = extract_block_content(content, line_num);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} 枚举", name)
                } else {
                    doc_comment.clone()
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    format!("{}\n{}", line, code),
                    "rust".to_string(),
                    vec!["enum".to_string(), "rust".to_string()],
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
            continue;
        }

        // 检查是否是 trait 定义
        if let Some(name) = extract_rust_trait_name(trimmed) {
            let code = extract_block_content(content, line_num);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} trait", name)
                } else {
                    doc_comment.clone()
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    format!("{}\n{}", line, code),
                    "rust".to_string(),
                    vec!["trait".to_string(), "rust".to_string()],
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
            continue;
        }

        // 非文档注释行，清除收集的注释
        if !trimmed.is_empty() && !trimmed.starts_with("//") {
            doc_comment.clear();
        }
    }

    snippets
}

fn extract_rust_fn_name(line: &str) -> Option<String> {
    let re = regex::Regex::new(
        r"(?:pub(?:\s*\(\s*crate\s*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(\w+)",
    )
    .ok()?;
    re.captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_rust_struct_name(line: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?:pub(?:\s*\(\s*crate\s*\))?\s+)?struct\s+(\w+)").ok()?;
    re.captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_rust_enum_name(line: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?:pub(?:\s*\(\s*crate\s*\))?\s+)?enum\s+(\w+)").ok()?;
    re.captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_rust_trait_name(line: &str) -> Option<String> {
    let re =
        regex::Regex::new(r"(?:pub(?:\s*\(\s*crate\s*\))?\s+)?(?:unsafe\s+)?trait\s+(\w+)").ok()?;
    re.captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

/// 从 Python 源码中提取函数和类定义
fn extract_python_definitions(content: &str, file_path: &str) -> Vec<CodeSnippet> {
    let mut snippets = Vec::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut i = 0;
    let mut doc_comment = String::new();

    while i < lines.len() {
        let line = lines[i].trim();

        // 收集文档字符串
        if line.starts_with("\"\"\"") || line.starts_with("'''") {
            let quote = if line.starts_with("\"\"\"") {
                "\"\"\""
            } else {
                "'''"
            };
            doc_comment = line
                .trim_start_matches(quote)
                .trim_end_matches(quote)
                .to_string();
            i += 1;
            continue;
        }

        // 检查函数定义
        if let Some(name) = extract_python_fn_name(line) {
            let code = extract_python_block(&lines, i);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} 函数", name)
                } else {
                    std::mem::take(&mut doc_comment)
                };
                let tags = if line.contains("async def") {
                    vec![
                        "async".to_string(),
                        "function".to_string(),
                        "python".to_string(),
                    ]
                } else {
                    vec!["function".to_string(), "python".to_string()]
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    code,
                    "python".to_string(),
                    tags,
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
            i += 1;
            continue;
        }

        // 检查类定义
        if let Some(name) = extract_python_class_name(line) {
            let code = extract_python_block(&lines, i);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} 类", name)
                } else {
                    std::mem::take(&mut doc_comment)
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    code,
                    "python".to_string(),
                    vec!["class".to_string(), "python".to_string()],
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
        }

        if !line.is_empty() && !line.starts_with('#') {
            doc_comment.clear();
        }
        i += 1;
    }

    snippets
}

fn extract_python_fn_name(line: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?:async\s+)?def\s+(\w+)\s*\(").ok()?;
    re.captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_python_class_name(line: &str) -> Option<String> {
    let re = regex::Regex::new(r"class\s+(\w+)").ok()?;
    re.captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_python_block(lines: &[&str], start: usize) -> String {
    if start >= lines.len() {
        return String::new();
    }
    let first_line = lines[start];
    let base_indent = first_line.len() - first_line.trim_start().len();
    let mut result = vec![first_line.to_string()];
    for line in lines.iter().skip(start + 1) {
        if line.trim().is_empty() {
            result.push(String::new());
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent <= base_indent {
            break;
        }
        result.push((*line).to_string());
    }
    result.join("\n")
}

/// 从 JavaScript/TypeScript 源码中提取函数和类定义
fn extract_js_ts_definitions(content: &str, file_path: &str, language: &str) -> Vec<CodeSnippet> {
    let mut snippets = Vec::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut i = 0;
    let mut doc_comment = String::new();

    while i < lines.len() {
        let line = lines[i].trim();

        // 收集 JSDoc 注释
        if line.starts_with("/**") {
            doc_comment.clear();
            let mut j = i;
            while j < lines.len() {
                let l = lines[j].trim();
                let cleaned = l
                    .trim_start_matches("/**")
                    .trim_start_matches('*')
                    .trim_start_matches(' ')
                    .trim_end_matches("*/")
                    .trim();
                if !cleaned.is_empty() && !cleaned.starts_with('@') {
                    if !doc_comment.is_empty() {
                        doc_comment.push(' ');
                    }
                    doc_comment.push_str(cleaned);
                }
                if l.ends_with("*/") {
                    break;
                }
                j += 1;
            }
            i = j + 1;
            continue;
        }

        // 检查函数定义
        if let Some(name) = extract_js_fn_name(line) {
            let code = extract_js_block(&lines, i);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} 函数", name)
                } else {
                    std::mem::take(&mut doc_comment)
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    code,
                    language.to_string(),
                    vec!["function".to_string(), language.to_string()],
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
            i += 1;
            continue;
        }

        // 检查类定义
        if let Some(name) = extract_js_class_name(line) {
            let code = extract_js_block(&lines, i);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} 类", name)
                } else {
                    std::mem::take(&mut doc_comment)
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    code,
                    language.to_string(),
                    vec!["class".to_string(), language.to_string()],
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
        }

        if !line.is_empty() && !line.starts_with("//") {
            doc_comment.clear();
        }
        i += 1;
    }

    snippets
}

fn extract_js_fn_name(line: &str) -> Option<String> {
    let re =
        regex::Regex::new(r"(?:export\s+(?:default\s+)?)?(?:async\s+)?function\s+(\w+)").ok()?;
    if let Some(caps) = re.captures(line) {
        return caps.get(1).map(|m| m.as_str().to_string());
    }
    // 箭头函数赋值: const/let/var name = (...) => {...} 或 const name = async (...) => {...}
    let arrow_re = regex::Regex::new(
        r"(?:export\s+)?(?:const|let|var)\s+(\w+)\s*=\s*(?:async\s+)?\s*\([^)]*\)\s*=>",
    )
    .ok()?;
    arrow_re
        .captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_js_class_name(line: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?:export\s+(?:default\s+)?)?class\s+(\w+)").ok()?;
    re.captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_js_block(lines: &[&str], start: usize) -> String {
    if start >= lines.len() {
        return String::new();
    }
    let mut result = vec![lines[start].to_string()];
    let mut brace_count = 0;
    // 统计起始行的括号
    for ch in lines[start].chars() {
        match ch {
            '{' => brace_count += 1,
            '}' => brace_count -= 1,
            _ => {}
        }
    }
    if brace_count == 0 && lines[start].contains("=>") {
        // 箭头函数可能没有显式大括号，尝试收集后续行
        for line in lines.iter().skip(start + 1) {
            if line.trim().is_empty() {
                result.push(String::new());
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            if indent == 0 && !result.is_empty() {
                break;
            }
            result.push((*line).to_string());
            if line.trim().ends_with(';') {
                break;
            }
        }
        return result.join("\n");
    }
    for line in lines.iter().skip(start + 1) {
        result.push((*line).to_string());
        for ch in line.chars() {
            match ch {
                '{' => brace_count += 1,
                '}' => brace_count -= 1,
                _ => {}
            }
        }
        if brace_count <= 0 {
            break;
        }
    }
    result.join("\n")
}

/// 从 Go 源码中提取函数和类型定义
fn extract_go_definitions(content: &str, file_path: &str) -> Vec<CodeSnippet> {
    let mut snippets = Vec::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut i = 0;
    let mut doc_comment = String::new();

    while i < lines.len() {
        let line = lines[i].trim();

        // 收集 Go 注释
        if line.starts_with("// ") || line == "//" {
            let comment = line.trim_start_matches("//").trim();
            if !comment.is_empty() {
                if !doc_comment.is_empty() {
                    doc_comment.push(' ');
                }
                doc_comment.push_str(comment);
            }
            i += 1;
            continue;
        }

        // 检查函数定义
        if let Some(name) = extract_go_fn_name(line) {
            let code = extract_go_block(&lines, i);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} 函数", name)
                } else {
                    std::mem::take(&mut doc_comment)
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    code,
                    "go".to_string(),
                    vec!["function".to_string(), "go".to_string()],
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
            i += 1;
            continue;
        }

        // 检查类型定义
        if let Some(name) = extract_go_type_name(line) {
            let code = extract_go_block(&lines, i);
            if !code.is_empty() {
                let id = uuid::Uuid::new_v4().to_string();
                let desc = if doc_comment.is_empty() {
                    format!("{} 类型", name)
                } else {
                    std::mem::take(&mut doc_comment)
                };
                let snippet = CodeSnippet::new(
                    id,
                    name.clone(),
                    desc,
                    code,
                    "go".to_string(),
                    vec!["type".to_string(), "go".to_string()],
                    Some(file_path.to_string()),
                );
                snippets.push(snippet);
            }
            doc_comment.clear();
        }

        if !line.is_empty() {
            doc_comment.clear();
        }
        i += 1;
    }

    snippets
}

fn extract_go_fn_name(line: &str) -> Option<String> {
    let re = regex::Regex::new(r"func\s+(?:\(\s*\w+\s+\*?\w+\s*\)\s+)?(\w+)\s*\(").ok()?;
    re.captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_go_type_name(line: &str) -> Option<String> {
    let re = regex::Regex::new(r"type\s+(\w+)\s+(?:struct|interface)").ok()?;
    re.captures(line)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_go_block(lines: &[&str], start: usize) -> String {
    if start >= lines.len() {
        return String::new();
    }
    let mut result = vec![lines[start].to_string()];
    let mut brace_count = 0;
    for ch in lines[start].chars() {
        match ch {
            '{' => brace_count += 1,
            '}' => brace_count -= 1,
            _ => {}
        }
    }
    for line in lines.iter().skip(start + 1) {
        result.push((*line).to_string());
        for ch in line.chars() {
            match ch {
                '{' => brace_count += 1,
                '}' => brace_count -= 1,
                _ => {}
            }
        }
        if brace_count <= 0 {
            break;
        }
    }
    result.join("\n")
}

/// 提取大括号块的内容
fn extract_block_content(content: &str, start_line: usize) -> String {
    let lines: Vec<&str> = content.lines().collect();
    if start_line >= lines.len() {
        return String::new();
    }
    let mut result = Vec::new();
    let mut brace_count = 0;
    let mut started = false;

    for (_i, line) in lines.iter().enumerate().skip(start_line) {
        if !started {
            for ch in line.chars() {
                match ch {
                    '{' => brace_count += 1,
                    '}' => brace_count -= 1,
                    _ => {}
                }
            }
            started = true;
            if brace_count == 0 && !line.contains('{') {
                // 单行定义（如 trait 只有声明）
                result.push((*line).to_string());
                break;
            }
            continue;
        }
        result.push((*line).to_string());
        for ch in line.chars() {
            match ch {
                '{' => brace_count += 1,
                '}' => brace_count -= 1,
                _ => {}
            }
        }
        if brace_count <= 0 {
            break;
        }
    }
    result.join("\n")
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    // ── CodeSnippet 测试 ──

    #[test]
    fn test_code_snippet_new() {
        let snippet = CodeSnippet::new(
            "test-1".to_string(),
            "Test Function".to_string(),
            "A test function".to_string(),
            "fn test() {}".to_string(),
            "rust".to_string(),
            vec!["test".to_string()],
            Some("src/main.rs".to_string()),
        );
        assert_eq!(snippet.id, "test-1");
        assert_eq!(snippet.title, "Test Function");
        assert_eq!(snippet.language, "rust");
        assert_eq!(snippet.tags.len(), 1);
        assert_eq!(snippet.usage_count, 0);
        assert!(!snippet.created_at.is_empty());
        assert_eq!(snippet.created_at, snippet.updated_at);
    }

    #[test]
    fn test_code_snippet_record_usage() {
        let mut snippet = CodeSnippet::new(
            "test-1".to_string(),
            "Test".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        snippet.record_usage();
        assert_eq!(snippet.usage_count, 1);
        // 更新时间可能会变（快速连续调用可能相同，所以只检查 usage_count）
        snippet.record_usage();
        assert_eq!(snippet.usage_count, 2);
    }

    #[test]
    fn test_code_snippet_matches_keyword_in_title() {
        let snippet = CodeSnippet::new(
            "id".to_string(),
            "Hello World".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        assert!(snippet.matches_keyword("hello"));
        assert!(snippet.matches_keyword("world"));
        assert!(!snippet.matches_keyword("nonexistent"));
    }

    #[test]
    fn test_code_snippet_matches_keyword_in_code() {
        let snippet = CodeSnippet::new(
            "id".to_string(),
            "Title".to_string(),
            "".to_string(),
            "fn calculate_sum() {}".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        assert!(snippet.matches_keyword("calculate"));
        assert!(snippet.matches_keyword("sum"));
    }

    #[test]
    fn test_code_snippet_matches_keyword_in_tags() {
        let snippet = CodeSnippet::new(
            "id".to_string(),
            "Title".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec!["algorithm".to_string(), "math".to_string()],
            None,
        );
        assert!(snippet.matches_keyword("algorithm"));
        assert!(!snippet.matches_keyword("physics"));
    }

    #[test]
    fn test_code_snippet_matches_keyword_case_insensitive() {
        let snippet = CodeSnippet::new(
            "id".to_string(),
            "HTTP Handler".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        assert!(snippet.matches_keyword("http"));
        assert!(snippet.matches_keyword("HTTP"));
        assert!(snippet.matches_keyword("handler"));
    }

    #[test]
    fn test_code_snippet_matches_language() {
        let snippet = CodeSnippet::new(
            "id".to_string(),
            "Title".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        assert!(snippet.matches_language("rust"));
        assert!(snippet.matches_language("Rust"));
        assert!(!snippet.matches_language("python"));
        assert!(snippet.matches_language(""));
    }

    #[test]
    fn test_code_snippet_matches_all_tags() {
        let snippet = CodeSnippet::new(
            "id".to_string(),
            "Title".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![
                "rust".to_string(),
                "async".to_string(),
                "network".to_string(),
            ],
            None,
        );
        assert!(snippet.matches_all_tags(&[]));
        assert!(snippet.matches_all_tags(&["rust".to_string()]));
        assert!(snippet.matches_all_tags(&["rust".to_string(), "async".to_string()]));
        assert!(!snippet.matches_all_tags(&["rust".to_string(), "python".to_string()]));
    }

    #[test]
    fn test_code_snippet_matches_any_tag() {
        let snippet = CodeSnippet::new(
            "id".to_string(),
            "Title".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec!["rust".to_string(), "async".to_string()],
            None,
        );
        assert!(snippet.matches_any_tag(&[]));
        assert!(snippet.matches_any_tag(&["python".to_string(), "rust".to_string()]));
        assert!(!snippet.matches_any_tag(&["python".to_string(), "go".to_string()]));
    }

    // ── SnippetCollection 测试 ──

    #[test]
    fn test_snippet_collection_add_remove() {
        let mut collection =
            SnippetCollection::new("Favorites".to_string(), "My favorites".to_string());
        assert!(collection.is_empty());
        assert_eq!(collection.len(), 0);

        let snippet = CodeSnippet::new(
            "s1".to_string(),
            "Test".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        collection.add(snippet.clone());
        assert_eq!(collection.len(), 1);
        assert!(!collection.is_empty());

        let removed = collection.remove("s1");
        assert!(removed.is_some());
        assert!(collection.is_empty());

        let not_found = collection.remove("nonexistent");
        assert!(not_found.is_none());
    }

    // ── SnippetSearchQuery 测试 ──

    #[test]
    fn test_search_query_builder() {
        let query = SnippetSearchQuery::new("sort".to_string())
            .with_language("rust")
            .with_tags(vec!["algorithm".to_string()])
            .with_sort_order(SortOrder::UsageCount)
            .with_limit(10);

        assert_eq!(query.keyword, "sort");
        assert_eq!(query.language, "rust");
        assert_eq!(query.tags, vec!["algorithm"]);
        assert_eq!(query.sort_order, SortOrder::UsageCount);
        assert_eq!(query.limit, 10);
    }

    #[test]
    fn test_sort_order_from_str() {
        assert_eq!(SortOrder::from_str("title"), SortOrder::Title);
        assert_eq!(SortOrder::from_str("created"), SortOrder::CreatedAt);
        assert_eq!(SortOrder::from_str("updated"), SortOrder::UpdatedAt);
        assert_eq!(SortOrder::from_str("popular"), SortOrder::UsageCount);
        assert_eq!(SortOrder::from_str("language"), SortOrder::Language);
        assert_eq!(SortOrder::from_str("unknown"), SortOrder::UpdatedAt);
    }

    // ── SnippetManager 测试 ──

    #[test]
    fn test_snippet_manager_new() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let manager = SnippetManager::new(config);
        assert_eq!(manager.snippet_count(), 0);
    }

    #[test]
    fn test_add_and_get_snippet() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        let snippet = CodeSnippet::new(
            "s1".to_string(),
            "Hello".to_string(),
            "A greeting function".to_string(),
            "fn hello() {}".to_string(),
            "rust".to_string(),
            vec!["greeting".to_string()],
            Some("src/main.rs".to_string()),
        );

        assert!(manager.add_snippet(snippet).is_ok());
        assert_eq!(manager.snippet_count(), 1);

        let found = manager.get_snippet("s1");
        assert!(found.is_some());
        assert_eq!(found.unwrap().title, "Hello");
    }

    #[test]
    fn test_add_duplicate_id_overwrites() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        let s1 = CodeSnippet::new(
            "s1".to_string(),
            "First".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        let s2 = CodeSnippet::new(
            "s1".to_string(),
            "Second".to_string(),
            "".to_string(),
            "code".to_string(),
            "python".to_string(),
            vec![],
            None,
        );

        manager.add_snippet(s1).unwrap();
        manager.add_snippet(s2).unwrap();
        assert_eq!(manager.snippet_count(), 1);
        assert_eq!(manager.get_snippet("s1").unwrap().title, "Second");
    }

    #[test]
    fn test_remove_snippet() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        let snippet = CodeSnippet::new(
            "s1".to_string(),
            "Test".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        manager.add_snippet(snippet).unwrap();
        assert_eq!(manager.snippet_count(), 1);

        let removed = manager.remove_snippet("s1");
        assert!(removed.is_some());
        assert_eq!(manager.snippet_count(), 0);

        let not_found = manager.remove_snippet("nonexistent");
        assert!(not_found.is_none());
    }

    #[test]
    fn test_remove_snippet_also_removes_from_collections() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        let snippet = CodeSnippet::new(
            "s1".to_string(),
            "Test".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        manager.add_snippet(snippet).unwrap();
        manager.create_collection("Favorites".to_string(), "My favorites".to_string());
        manager.add_to_collection("Favorites", "s1").unwrap();

        manager.remove_snippet("s1");
        assert_eq!(manager.snippet_count(), 0);
        assert_eq!(manager.list_collections()[0].len(), 0);
    }

    #[test]
    fn test_update_snippet() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        let snippet = CodeSnippet::new(
            "s1".to_string(),
            "Original".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        manager.add_snippet(snippet).unwrap();

        manager
            .update_snippet("s1", |s| {
                s.title = "Updated".to_string();
                s.tags.push("updated".to_string());
            })
            .unwrap();

        let updated = manager.get_snippet("s1").unwrap();
        assert_eq!(updated.title, "Updated");
        assert!(updated.tags.contains(&"updated".to_string()));
    }

    #[test]
    fn test_update_nonexistent_snippet() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        let result = manager.update_snippet("nonexistent", |_| {});
        assert!(result.is_err());
    }

    #[test]
    fn test_search_snippets_by_keyword() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Sort Algorithm".to_string(),
                "Quick sort implementation".to_string(),
                "fn quicksort() {}".to_string(),
                "rust".to_string(),
                vec!["algorithm".to_string()],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "HTTP Handler".to_string(),
                "Handle HTTP requests".to_string(),
                "fn handler() {}".to_string(),
                "rust".to_string(),
                vec!["web".to_string()],
                None,
            ))
            .unwrap();

        let query = SnippetSearchQuery::new("sort".to_string());
        let results = manager.search_snippets(&query);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "s1");
    }

    #[test]
    fn test_search_snippets_by_language() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Rust Func".to_string(),
                "".to_string(),
                "fn foo() {}".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "Python Func".to_string(),
                "".to_string(),
                "def foo(): pass".to_string(),
                "python".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        let query = SnippetSearchQuery::new("".to_string()).with_language("python");
        let results = manager.search_snippets(&query);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "s2");
    }

    #[test]
    fn test_search_snippets_by_tags() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Func A".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec!["algorithm".to_string(), "math".to_string()],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "Func B".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec!["algorithm".to_string()],
                None,
            ))
            .unwrap();

        let query = SnippetSearchQuery::new("".to_string())
            .with_tags(vec!["algorithm".to_string(), "math".to_string()]);
        let results = manager.search_snippets(&query);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "s1");
    }

    #[test]
    fn test_search_snippets_with_limit() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        for i in 0..5 {
            manager
                .add_snippet(CodeSnippet::new(
                    format!("s{}", i),
                    format!("Snippet {}", i),
                    "".to_string(),
                    "code".to_string(),
                    "rust".to_string(),
                    vec![],
                    None,
                ))
                .unwrap();
        }

        let query = SnippetSearchQuery::new("".to_string()).with_limit(3);
        let results = manager.search_snippets(&query);
        assert_eq!(results.len(), 3);
    }

    #[test]
    fn test_list_snippets_with_filters() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Rust Code".to_string(),
                "".to_string(),
                "fn foo() {}".to_string(),
                "rust".to_string(),
                vec!["web".to_string()],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "Python Code".to_string(),
                "".to_string(),
                "def foo(): pass".to_string(),
                "python".to_string(),
                vec!["web".to_string()],
                None,
            ))
            .unwrap();

        let results = manager.list_snippets("rust", &["web".to_string()]);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "s1");
    }

    #[test]
    fn test_get_popular_snippets() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "A".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "B".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        // Use snippet to increase count
        manager.get_snippet_mut("s1");
        manager.get_snippet_mut("s1");
        manager.get_snippet_mut("s2");

        let popular = manager.get_popular_snippets(2);
        assert_eq!(popular.len(), 2);
        assert_eq!(popular[0].id, "s1"); // s1 has 2 usages
        assert_eq!(popular[0].usage_count, 2);
        assert_eq!(popular[1].id, "s2");
        assert_eq!(popular[1].usage_count, 1);
    }

    #[test]
    fn test_max_snippets_limit() {
        let dir = TempDir::new().unwrap();
        let mut config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        config.max_snippets = 2;
        let mut manager = SnippetManager::new(config);

        assert!(manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "A".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .is_ok());
        assert!(manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "B".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .is_ok());
        let result = manager.add_snippet(CodeSnippet::new(
            "s3".to_string(),
            "C".to_string(),
            "".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        ));
        assert!(result.is_err());
    }

    #[test]
    fn test_all_tags_and_languages() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "A".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec!["web".to_string(), "async".to_string()],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "B".to_string(),
                "".to_string(),
                "code".to_string(),
                "python".to_string(),
                vec!["web".to_string(), "ml".to_string()],
                None,
            ))
            .unwrap();

        let mut tags = manager.all_tags();
        tags.sort();
        assert_eq!(tags, vec!["async", "ml", "web"]);

        let mut languages = manager.all_languages();
        languages.sort();
        assert_eq!(languages, vec!["python", "rust"]);
    }

    #[test]
    fn test_collections() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Test".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        manager.create_collection("Favorites".to_string(), "My favorite snippets".to_string());
        assert_eq!(manager.list_collections().len(), 1);

        manager.add_to_collection("Favorites", "s1").unwrap();
        assert_eq!(manager.list_collections()[0].len(), 1);

        // 尝试添加到不存在的集合
        let result = manager.add_to_collection("Nonexistent", "s1");
        assert!(result.is_err());

        // 尝试添加不存在的片段
        let result = manager.add_to_collection("Favorites", "nonexistent");
        assert!(result.is_err());

        // 从集合中移除
        manager.remove_from_collection("Favorites", "s1").unwrap();
        assert_eq!(manager.list_collections()[0].len(), 0);
    }

    #[test]
    fn test_save_and_load() {
        let dir = TempDir::new().unwrap();
        let storage_path = dir.path().join("snippets.json");
        let config = SnippetManagerConfig::new(storage_path.clone());
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Test Save".to_string(),
                "A snippet for testing save".to_string(),
                "fn test() {}".to_string(),
                "rust".to_string(),
                vec!["test".to_string()],
                Some("src/main.rs".to_string()),
            ))
            .unwrap();
        manager.save().unwrap();

        assert!(storage_path.exists());

        // 重新加载
        let config2 = SnippetManagerConfig::new(storage_path.clone());
        let manager2 = SnippetManager::new(config2);
        assert_eq!(manager2.snippet_count(), 1);

        let loaded = manager2.get_snippet("s1").unwrap();
        assert_eq!(loaded.title, "Test Save");
        assert_eq!(loaded.language, "rust");
        assert_eq!(loaded.tags, vec!["test"]);
    }

    #[test]
    fn test_export_import_snippets() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Export Test".to_string(),
                "".to_string(),
                "fn test() {}".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "Python Test".to_string(),
                "".to_string(),
                "def test(): pass".to_string(),
                "python".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        // 导出
        let export_path = dir.path().join("export.json");
        let count = manager
            .export_snippets(&export_path, None::<fn(&CodeSnippet) -> bool>)
            .unwrap();
        assert_eq!(count, 2);
        assert!(export_path.exists());

        // 导入到新管理器
        let config2 = SnippetManagerConfig::new(dir.path().join("snippets2.json"));
        let mut manager2 = SnippetManager::new(config2);
        let imported = manager2.import_snippets(&export_path).unwrap();
        assert_eq!(imported, 2);
        assert_eq!(manager2.snippet_count(), 2);
    }

    #[test]
    fn test_export_with_filter() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Rust".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "Python".to_string(),
                "".to_string(),
                "code".to_string(),
                "python".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        let export_path = dir.path().join("export_filtered.json");
        let count = manager
            .export_snippets(&export_path, Some(|s: &CodeSnippet| s.language == "rust"))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn test_generate_snippet_prompt() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "HTTP Request Handler".to_string(),
                "Handles incoming HTTP requests".to_string(),
                "async fn handle(req: Request) -> Response {}".to_string(),
                "rust".to_string(),
                vec!["web".to_string(), "http".to_string()],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "Database Connection".to_string(),
                "".to_string(),
                "fn connect() {}".to_string(),
                "rust".to_string(),
                vec!["database".to_string()],
                None,
            ))
            .unwrap();

        let prompt = manager.generate_snippet_prompt("正在编写 Rust web 后端");
        assert!(prompt.contains("HTTP Request Handler"));
        assert!(prompt.contains("Database Connection")); // 两个 Rust 片段都匹配
        assert!(prompt.contains("```rust"));
    }

    #[test]
    fn test_generate_snippet_prompt_empty_context() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Test".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        let prompt = manager.generate_snippet_prompt("");
        assert!(prompt.is_empty());
    }

    #[test]
    fn test_generate_snippet_prompt_no_relevant() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Rust Function".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec!["algorithm".to_string()],
                None,
            ))
            .unwrap();

        let prompt = manager.generate_snippet_prompt("Python Django web framework");
        assert!(prompt.is_empty());
    }

    #[test]
    fn test_clear() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Test".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();
        manager.create_collection("Test".to_string(), "Test collection".to_string());

        assert_eq!(manager.snippet_count(), 1);
        assert_eq!(manager.list_collections().len(), 1);

        manager.clear();
        assert_eq!(manager.snippet_count(), 0);
        assert_eq!(manager.list_collections().len(), 0);
    }

    // ── 代码提取测试 ──

    #[test]
    fn test_extract_snippets_from_rust_file() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.rs");
        std::fs::write(
            &file_path,
            r#"
/// This is a test function
pub fn test_function() -> bool {
    true
}

pub struct TestStruct {
    pub field: String,
}

fn private_fn() {}

pub enum Status {
    Active,
    Inactive,
}
"#,
        )
        .unwrap();

        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let manager = SnippetManager::new(config);
        let snippets = manager.extract_snippets_from_file(&file_path);

        assert!(snippets.len() >= 3); // test_function, TestStruct, Status
        let names: Vec<&str> = snippets.iter().map(|s| s.title.as_str()).collect();
        assert!(names.contains(&"test_function"));
        assert!(names.contains(&"TestStruct"));
        assert!(names.contains(&"Status"));
    }

    #[test]
    fn test_extract_snippets_from_python_file() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.py");
        std::fs::write(
            &file_path,
            r#"
def greet(name: str) -> str:
    """Greet a person."""
    return f"Hello, {name}"

class Calculator:
    def add(self, a, b):
        return a + b
"#,
        )
        .unwrap();

        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let manager = SnippetManager::new(config);
        let snippets = manager.extract_snippets_from_file(&file_path);

        assert!(snippets.len() >= 2);
        let names: Vec<&str> = snippets.iter().map(|s| s.title.as_str()).collect();
        assert!(names.contains(&"greet"));
        assert!(names.contains(&"Calculator"));
    }

    #[test]
    fn test_extract_snippets_from_js_file() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.js");
        std::fs::write(
            &file_path,
            r#"
function handleRequest(req) {
    return { status: 200 };
}

class UserService {
    constructor() {}
    getUser(id) { return {}; }
}
"#,
        )
        .unwrap();

        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let manager = SnippetManager::new(config);
        let snippets = manager.extract_snippets_from_file(&file_path);

        assert!(snippets.len() >= 2);
        let names: Vec<&str> = snippets.iter().map(|s| s.title.as_str()).collect();
        assert!(names.contains(&"handleRequest"));
        assert!(names.contains(&"UserService"));
    }

    #[test]
    fn test_extract_snippets_from_ts_file() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.ts");
        std::fs::write(
            &file_path,
            r#"
export async function fetchData(url: string): Promise<Data> {
    return {} as Data;
}

interface Config {
    port: number;
}

type UserId = string;
"#,
        )
        .unwrap();

        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let manager = SnippetManager::new(config);
        let snippets = manager.extract_snippets_from_file(&file_path);

        assert!(!snippets.is_empty());
        let names: Vec<&str> = snippets.iter().map(|s| s.title.as_str()).collect();
        assert!(names.contains(&"fetchData"));
    }

    #[test]
    fn test_extract_snippets_from_go_file() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.go");
        std::fs::write(
            &file_path,
            r#"
// Process handles the main logic
func Process(data string) error {
    return nil
}

type Config struct {
    Name string
    Port int
}
"#,
        )
        .unwrap();

        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let manager = SnippetManager::new(config);
        let snippets = manager.extract_snippets_from_file(&file_path);

        assert!(snippets.len() >= 2);
        let names: Vec<&str> = snippets.iter().map(|s| s.title.as_str()).collect();
        assert!(names.contains(&"Process"));
        assert!(names.contains(&"Config"));
    }

    #[test]
    fn test_extract_snippets_from_nonexistent_file() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let manager = SnippetManager::new(config);
        let snippets = manager.extract_snippets_from_file(&PathBuf::from("nonexistent.rs"));
        assert!(snippets.is_empty());
    }

    #[test]
    fn test_extract_snippets_from_empty_file() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("empty.rs");
        std::fs::write(&file_path, "").unwrap();

        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let manager = SnippetManager::new(config);
        let snippets = manager.extract_snippets_from_file(&file_path);
        assert!(snippets.is_empty());
    }

    #[test]
    fn test_detect_snippet_language() {
        assert_eq!(detect_snippet_language(Path::new("main.rs")), "rust");
        assert_eq!(detect_snippet_language(Path::new("app.py")), "python");
        assert_eq!(detect_snippet_language(Path::new("index.js")), "javascript");
        assert_eq!(detect_snippet_language(Path::new("App.tsx")), "typescript");
        assert_eq!(detect_snippet_language(Path::new("main.go")), "go");
        assert_eq!(detect_snippet_language(Path::new("README.md")), "unknown");
    }

    #[test]
    fn test_snippet_manager_all_snippets() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "A".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "B".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        let all = manager.all_snippets();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn test_snippet_manager_config_default() {
        let config = SnippetManagerConfig::default();
        assert_eq!(config.storage_path, PathBuf::from(".cncoder/snippets.json"));
        assert_eq!(config.max_snippets, 10000);
        assert!(!config.auto_extract);
        assert_eq!(config.auto_extract_min_lines, 3);
    }

    #[test]
    fn test_search_sort_by_title() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "Zebra".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Apple".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        let query = SnippetSearchQuery::new("".to_string()).with_sort_order(SortOrder::Title);
        let results = manager.search_snippets(&query);
        assert_eq!(results[0].title, "Apple");
        assert_eq!(results[1].title, "Zebra");
    }

    #[test]
    fn test_search_sort_by_usage_count() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Low".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();
        manager
            .add_snippet(CodeSnippet::new(
                "s2".to_string(),
                "High".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        manager.get_snippet_mut("s2");
        manager.get_snippet_mut("s2");
        manager.get_snippet_mut("s2");

        let query = SnippetSearchQuery::new("".to_string()).with_sort_order(SortOrder::UsageCount);
        let results = manager.search_snippets(&query);
        assert_eq!(results[0].title, "High");
        assert_eq!(results[0].usage_count, 3);
    }

    #[test]
    fn test_snippet_manager_get_snippet_mut_records_usage() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Test".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        let snippet = manager.get_snippet_mut("s1").unwrap();
        assert_eq!(snippet.usage_count, 1);

        // 再次获取
        let snippet = manager.get_snippet_mut("s1").unwrap();
        assert_eq!(snippet.usage_count, 2);
    }

    #[test]
    fn test_snippet_manager_get_snippet_mut_nonexistent() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        let result = manager.get_snippet_mut("nonexistent");
        assert!(result.is_none());
    }

    #[test]
    fn test_import_snippets_skip_duplicates() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        // 先添加一个片段
        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Original".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        // 导出
        let export_path = dir.path().join("export.json");
        manager
            .export_snippets(&export_path, None::<fn(&CodeSnippet) -> bool>)
            .unwrap();

        // 导入到同一个管理器（应该跳过重复）
        let imported = manager.import_snippets(&export_path).unwrap();
        assert_eq!(imported, 1); // 计数仍为 1（因为导入列表有 1 个）
        assert_eq!(manager.snippet_count(), 1); // 但实际只有 1 个
        assert_eq!(manager.get_snippet("s1").unwrap().title, "Original");
    }

    #[test]
    fn test_import_snippets_invalid_json() {
        let dir = TempDir::new().unwrap();
        let invalid_path = dir.path().join("invalid.json");
        std::fs::write(&invalid_path, "not valid json").unwrap();

        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);
        let result = manager.import_snippets(&invalid_path);
        assert!(result.is_err());
    }

    #[test]
    fn test_export_snippets_creates_parent_dirs() {
        let dir = TempDir::new().unwrap();
        let config = SnippetManagerConfig::new(dir.path().join("snippets.json"));
        let mut manager = SnippetManager::new(config);

        manager
            .add_snippet(CodeSnippet::new(
                "s1".to_string(),
                "Test".to_string(),
                "".to_string(),
                "code".to_string(),
                "rust".to_string(),
                vec![],
                None,
            ))
            .unwrap();

        let export_path = dir.path().join("sub").join("nested").join("export.json");
        let count = manager
            .export_snippets(&export_path, None::<fn(&CodeSnippet) -> bool>)
            .unwrap();
        assert_eq!(count, 1);
        assert!(export_path.exists());
    }

    #[test]
    fn test_description_matches_keyword() {
        let snippet = CodeSnippet::new(
            "id".to_string(),
            "Title".to_string(),
            "This is a fast sorting algorithm".to_string(),
            "code".to_string(),
            "rust".to_string(),
            vec![],
            None,
        );
        assert!(snippet.matches_keyword("sorting"));
        assert!(snippet.matches_keyword("algorithm"));
        assert!(!snippet.matches_keyword("graph"));
    }
}
