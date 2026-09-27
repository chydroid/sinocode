// =============================================================================
// CnCoder - 提示词模板（借鉴 Pi packages/agent/src/harness/prompt-templates.ts）
// =============================================================================
//
// Pi 提供"用户可编辑的 .md 提示词模板"：YAML frontmatter（name/description）
// + 正文支持 $1/$2/$@/$ARGUMENTS/${@:N} 参数替换，模型/用户可显式调用模板
// 拼装上下文。本项目原先无此层。本模块按 Rust 精简实现其"前向声明 + 参数替换"
// 引擎，无第三方 YAML 依赖（用最小 frontmatter 解析器），供上层把模板渲染成
// 一条可直接发起的用户消息 / 上下文块。
// =============================================================================

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 提示词模板（对应 Pi 的 `PromptTemplate { name, description, content }`）
#[derive(Debug, Clone)]
pub struct PromptTemplate {
    /// 模板唯一名（来自 frontmatter 的 name，或文件名去掉 .md）
    pub name: String,
    /// 模板描述（来自 frontmatter description，供选择器展示）
    pub description: String,
    /// 声明参数名列表（位于 frontmatter arguments/params，用于校验与文档化）
    pub arguments: Vec<String>,
    /// 正文模板内容（含 $1/$@ 等占位符）
    pub content: String,
    /// 来源文件
    pub source_file: Option<PathBuf>,
}

/// 提示词模板仓库：扫描目录加载 `.md` 模板，按名字查询与渲染
#[derive(Debug, Clone, Default)]
pub struct PromptTemplateStore {
    templates: HashMap<String, PromptTemplate>,
    order: Vec<String>,
}

impl PromptTemplateStore {
    pub fn new() -> Self {
        Self {
            templates: HashMap::new(),
            order: Vec::new(),
        }
    }

    /// 从目录加载所有 `*.md` 提示词模板
    pub fn load_from_dir(&mut self, dir: &Path) -> usize {
        let mut count = 0usize;
        let Ok(entries) = std::fs::read_dir(dir) else {
            return 0;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().map(|e| e == "md").unwrap_or(false) && self.load_from_file(&path) {
                count += 1;
            }
        }
        count
    }

    /// 从单个文件加载模板，成功返回 true
    pub fn load_from_file(&mut self, path: &Path) -> bool {
        let Ok(content) = std::fs::read_to_string(path) else {
            return false;
        };
        let Some(mut tmpl) = parse_prompt_template(&content) else {
            return false;
        };
        if tmpl.name.is_empty() {
            // 无 frontmatter name 时用文件名兜底
            tmpl.name = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
        }
        tmpl.source_file = Some(path.to_path_buf());
        if !tmpl.name.is_empty() {
            if !self.templates.contains_key(&tmpl.name) {
                self.order.push(tmpl.name.clone());
            }
            self.templates.insert(tmpl.name.clone(), tmpl);
            true
        } else {
            false
        }
    }

    /// 按名字查询模板
    pub fn get(&self, name: &str) -> Option<&PromptTemplate> {
        self.templates.get(name)
    }

    /// 全部模板（保持加载顺序）
    pub fn all(&self) -> Vec<&PromptTemplate> {
        self.order
            .iter()
            .filter_map(|n| self.templates.get(n))
            .collect()
    }

    /// 模板数量
    pub fn len(&self) -> usize {
        self.templates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.templates.is_empty()
    }

    /// 渲染模板：把位置参数 / 命名参数替换进正文
    ///
    /// 支持的占位符（对齐 Pi）：
    /// - $1, $2, ... : 位置参数（1-based）
    /// - $@ / $ARGUMENTS : 全部位置参数（以空格拼接）
    /// - ${@:N} : 从第 N 个（1-based）起的所有参数
    /// - ${name} : 命名参数（形如 `key=value`）
    pub fn render(&self, name: &str, args: &[String]) -> Option<String> {
        let tmpl = self.templates.get(name)?;
        Some(substitute_args(&tmpl.content, args))
    }
}

/// 解析 .md 提示词模板：识别开头 `---` 包裹的 frontmatter 与正文
///
/// frontmatter 支持字段：
/// - name: 模板名
/// - description: 描述
/// - arguments: 以逗号分隔的参数名列表
pub fn parse_prompt_template(content: &str) -> Option<PromptTemplate> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---\n") && !trimmed.starts_with("---\r\n") {
        // 无 frontmatter：全文作为正文
        return Some(PromptTemplate {
            name: String::new(),
            description: String::new(),
            arguments: Vec::new(),
            content: content.to_string(),
            source_file: None,
        });
    }

    let lines: Vec<&str> = trimmed.lines().collect();
    let mut body_start = 0usize;
    let mut front = String::new();
    for (i, line) in lines.iter().enumerate().skip(1) {
        if line.trim() == "---" {
            body_start = i + 1;
            break;
        }
        front.push_str(line);
        front.push('\n');
    }
    if body_start == 0 {
        // 只有前导 --- 无闭合：视为无元数据模板
        return Some(PromptTemplate {
            name: String::new(),
            description: String::new(),
            arguments: Vec::new(),
            content: trimmed.to_string(),
            source_file: None,
        });
    }

    let meta = parse_frontmatter_kv(&front);
    let name = meta.get("name").cloned().unwrap_or_default();
    let description = meta.get("description").cloned().unwrap_or_default();
    let arguments = meta
        .get("arguments")
        .or_else(|| meta.get("params"))
        .cloned()
        .map(|s| {
            s.split(',')
                .map(|w| w.trim().to_string())
                .filter(|w| !w.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let body = lines[body_start..].join("\n");
    Some(PromptTemplate {
        name: name.trim().to_string(),
        description: description.trim().to_string(),
        arguments,
        content: body,
        source_file: None,
    })
}

/// 解析极简 frontmatter：每行 `key: value`（共享 parse_frontmatter_kv 逻辑）
fn parse_frontmatter_kv(front: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in front.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            map.insert(
                k.trim().to_string(),
                v.trim().trim_matches(|c| c == '"' || c == '\'').to_string(),
            );
        }
    }
    map
}

/// 参数替换（纯计算，独立可测）
///
/// 规则（对齐 Pi prompt-templates.ts `substituteArgs`）：
/// - `$1`..`$9`：位置参数（越界则保留原样）
/// - `$@` / `$ARGUMENTS` / `$*`：全部参数空格拼接
/// - `${@:N}`：从第 N 个（1-based）起的参数空格拼接
/// - `${name}`：命名参数 `name=value`；未传则替换为空
pub fn substitute_args(content: &str, args: &[String]) -> String {
    // 先做需要多字符匹配的 ${...} 形式
    let mut out = String::with_capacity(content.len());
    let chars: Vec<char> = content.chars().collect();
    let mut i = 0usize;

    // 解析命名参数表
    let mut named: HashMap<&str, &str> = HashMap::new();
    for a in args {
        if let Some((k, v)) = a.split_once('=') {
            named.insert(k, v);
        }
    }

    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // 处理 `${...}` 形式
        if i + 1 < chars.len() && chars[i + 1] == '{' {
            if let Some(close) = (i + 2..chars.len()).find(|&j| chars[j] == '}') {
                let inner: String = chars[i + 2..close].iter().collect();
                out.push_str(&expand(&inner, args, &named));
                i = close + 1;
                continue;
            }
        }
        // 处理 `$@` `$ARGUMENTS` `$*`
        let rest: String = chars[i + 1..].iter().collect();
        if let Some(range) = rest.strip_prefix("@:") {
            if let Some(end) = range.find(|c: char| c.is_alphanumeric() || c == '_') {
                // 提取数字 N
                let num: String = range[..end]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(n) = num.parse::<usize>() {
                    if n >= 1 {
                        out.push_str(&args[n.saturating_sub(1)..].join(" "));
                    }
                    i += 1 + 1 + "@:".len();
                    i += end;
                    continue;
                }
            } else {
                // `${@:N}` 单独处理：上面内层 branch 已覆盖；这里兜底
            }
        }
        if rest.starts_with('@') || rest.starts_with("ARGUMENTS ") || rest == "ARGUMENTS" {
            // 匹配 $@ 或 $ARGUMENTS
            let argv = args
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            out.push_str(&argv);
            if rest.starts_with('@') {
                i += 2;
            } else {
                i += "ARGUMENTS".len() + 1;
            }
            continue;
        }
        if rest.starts_with('*') {
            out.push_str(&args.join(" "));
            i += 2;
            continue;
        }
        // 处理 $1..$9 位置参数
        if let Some(d) = rest.chars().next() {
            if d.is_ascii_digit() {
                let num = d.to_digit(10).unwrap_or(0) as usize;
                if num >= 1 && num <= args.len() {
                    // 若后面紧跟更多数字（$12），仅取单数字，Pi 也仅支持单数字占位符
                    out.push_str(&args[num - 1]);
                } else {
                    out.push('$');
                    out.push(d);
                }
                i += 2;
                continue;
            }
        }
        // 无法识别：原样保留 $
        out.push('$');
        i += 1;
    }
    out
}

/// 展开 `${inner}` 内部表达式
fn expand(inner: &str, args: &[String], named: &HashMap<&str, &str>) -> String {
    if let Some(num) = inner.strip_prefix("@:") {
        if let Ok(n) = num.trim().parse::<usize>() {
            if n >= 1 && n <= args.len() {
                return args[n - 1..].join(" ");
            }
        }
        return String::new();
    }
    if inner == "@" || inner == "ARGUMENTS" || inner == "*" {
        return args.join(" ");
    }
    if let Some(v) = named.get(inner) {
        return v.to_string();
    }
    // 未提供命名参数 → 空串
    String::new()
}

// =============================================================================
// 测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_parse_prompt_template_with_frontmatter() {
        let md = "---\nname: code-review\narguments: path,lang\ndescription: 走查指定文件\n---\n请对 $1 使用 $2 风格做代码走查。\n";
        let t = parse_prompt_template(md).expect("parse");
        assert_eq!(t.name, "code-review");
        assert_eq!(t.description, "走查指定文件");
        assert_eq!(t.arguments, vec!["path".to_string(), "lang".to_string()]);
        assert!(t.content.contains("$1"));
        assert!(t.content.contains("$2"));
    }

    #[test]
    fn test_parse_without_frontmatter() {
        let t = parse_prompt_template("plain body").expect("parse");
        assert!(t.name.is_empty());
        assert_eq!(t.content, "plain body");
    }

    #[test]
    fn test_positional_and_all_args() {
        let body = "$1 + $2 = $@";
        assert_eq!(
            substitute_args(body, &["1".into(), "2".into(), "3".into()]),
            "1 + 2 = 1 2 3"
        );
    }

    #[test]
    fn test_arguments_splat_from_n() {
        let body = "${@:2}";
        assert_eq!(
            substitute_args(body, &["a".into(), "b".into(), "c".into()]),
            "b c"
        );
        // 越界保留空
        assert_eq!(substitute_args("${@:5}", &["a".into()]), "");
    }

    #[test]
    fn test_named_args() {
        let body = "${lang} is ${path}";
        assert_eq!(
            substitute_args(body, &["lang=rust".into(), "path=a.rs".into()]),
            "rust is a.rs"
        );
        // 未提供命名参数 → 空
        assert_eq!(substitute_args("x${missing}y", &[]), "xy");
    }

    #[test]
    fn test_store_load_dir() {
        let dir = std::env::temp_dir().join(format!("cncoder_prompt_tpl_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("review.md");
        let mut f = std::fs::File::create(&p1).unwrap();
        f.write_all("---\nname: review\ndescription: 复查\n---\n查 $1\n".as_bytes())
            .unwrap();
        let p2 = dir.join("bogus.txt");
        std::fs::write(&p2, "ignored").unwrap();

        let mut store = PromptTemplateStore::new();
        assert_eq!(store.load_from_dir(&dir), 1);
        assert_eq!(store.len(), 1);
        let rendered = store.render("review", &["src/lib.rs".into()]).unwrap();
        assert_eq!(rendered, "查 src/lib.rs");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_render_missing_is_none() {
        let store = PromptTemplateStore::new();
        assert!(store.render("nope", &[]).is_none());
    }
}
