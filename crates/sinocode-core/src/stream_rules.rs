// =============================================================================
// SinoCode Core - 流式规则注入 (Time-Traveling Stream Rules, TTSR)
// =============================================================================
// 在 LLM 流式生成过程中，对累积内容进行正则匹配。
// 命中时中止当前生成流，注入规则提醒到系统提示，然后从同一消息状态重试。
// 注入内容在上下文压缩后仍保留（因为它是 active_rules 的一部分）。
//
// 参考: oh-my-pi 的 Time-Traveling Stream Rules
// =============================================================================

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{info, warn};

/// 流式规则
///
/// 定义一个正则模式，当 LLM 流式输出匹配该模式时触发动作。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamRule {
    /// 规则名称（唯一标识，用于日志和事件）
    pub name: String,

    /// 正则表达式模式（匹配累积的输出内容）
    pub pattern: String,

    /// 触发后注入的提醒文本（作为系统规则注入）
    pub reminder: String,

    /// 最大触发次数（防止无限循环，默认 3）
    #[serde(default = "default_max_triggers")]
    pub max_triggers: usize,

    /// 是否在触发后中止当前生成流
    #[serde(default = "default_abort_stream")]
    pub abort_stream: bool,
}

fn default_max_triggers() -> usize {
    3
}

fn default_abort_stream() -> bool {
    true
}

impl StreamRule {
    /// 编译正则表达式
    pub fn compiled_pattern(&self) -> Result<Regex, regex::Error> {
        Regex::new(&self.pattern)
    }
}

/// 流式规则触发结果
#[derive(Debug, Clone)]
pub struct RuleTriggerResult {
    /// 触发的规则名称
    pub rule_name: String,
    /// 匹配到的文本片段
    pub matched_text: String,
    /// 注入的提醒文本
    pub reminder: String,
    /// 触发时已生成的内容长度
    pub content_length_at_trigger: usize,
}

/// 流式规则引擎
///
/// 管理多条流式规则，对累积内容进行检查。
/// 每条规则有独立的触发计数器，防止无限循环。
#[derive(Debug, Clone, Default)]
pub struct StreamRuleEngine {
    /// 规则列表
    rules: Vec<StreamRule>,
    /// 每条规则的已触发次数（按规则名索引）
    trigger_counts: std::collections::HashMap<String, usize>,
    /// 已编译的正则缓存
    compiled: Option<Arc<Vec<(Regex, String)>>>,
    /// 已确认无匹配的内容位置（增量扫描游标）
    ///
    /// 性能优化：避免每次 `check()` 都对完整累积内容做 O(N) 正则扫描。
    /// content[0..scan_cursor] 已确认无匹配，下次只需扫描
    /// content[scan_cursor.saturating_sub(OVERLAP)..]。
    scan_cursor: usize,
    /// 上一次已匹配并消费的内容末尾（字节偏移）
    ///
    /// R13-007-001 修复：触发匹配时会把 scan_cursor 设到匹配结束位置，
    /// 但下一次 check() 会按 SCAN_OVERLAP(2048B) 回绕起点，而流式内容通常远小于该值，
    /// 导致已消费的同一匹配片段被反复重新扫描并重复计数：
    /// 同一个出现会耗尽 max_triggers，后续真正新出现的匹配反而被静默跳过。
    /// 这里以下界形式封住回绕起点，确保回绕窗口不会越过最近一次已消费的匹配末尾。
    last_match_end: usize,
    /// 规则信息缓存（避免每次 check() 重建 HashMap）
    rule_info_cache: Option<std::collections::HashMap<String, (usize, String)>>,
}

/// 增量扫描的重叠窗口大小（字节）
///
/// 流式规则通常匹配短关键词（如 "TODO"、"password="），
/// 2048 字节的窗口足以覆盖几乎所有实际模式的起始位置。
/// 若模式匹配跨过此窗口，可能会被延迟一两次 check 才发现，但不影响正确性。
const SCAN_OVERLAP: usize = 2048;

impl StreamRuleEngine {
    /// 创建空引擎
    pub fn new() -> Self {
        Self::default()
    }

    /// 从规则列表创建引擎，预编译所有正则
    pub fn from_rules(rules: Vec<StreamRule>) -> Self {
        let mut engine = Self {
            rules,
            trigger_counts: std::collections::HashMap::new(),
            compiled: None,
            scan_cursor: 0,
            last_match_end: 0,
            rule_info_cache: None,
        };
        engine.compile_patterns();
        engine
    }

    /// 编译所有正则模式
    fn compile_patterns(&mut self) {
        let mut compiled = Vec::new();
        let mut rule_info: std::collections::HashMap<String, (usize, String)> =
            std::collections::HashMap::new();
        for rule in &self.rules {
            match rule.compiled_pattern() {
                Ok(re) => {
                    compiled.push((re, rule.name.clone()));
                    rule_info.insert(
                        rule.name.clone(),
                        (rule.max_triggers, rule.reminder.clone()),
                    );
                }
                Err(e) => {
                    warn!("流式规则 '{}' 正则编译失败，已跳过: {}", rule.name, e);
                }
            }
        }
        self.compiled = Some(Arc::new(compiled));
        self.rule_info_cache = Some(rule_info);
        // 规则变更后重置扫描游标
        self.scan_cursor = 0;
    }

    /// 添加规则（会重新编译正则）
    pub fn add_rule(&mut self, rule: StreamRule) {
        self.rules.push(rule);
        self.compile_patterns();
    }

    /// 批量添加规则
    pub fn add_rules(&mut self, rules: Vec<StreamRule>) {
        self.rules.extend(rules);
        self.compile_patterns();
    }

    /// 清空所有规则
    pub fn clear(&mut self) {
        self.rules.clear();
        self.trigger_counts.clear();
        self.compiled = None;
        self.rule_info_cache = None;
        self.scan_cursor = 0;
        self.last_match_end = 0;
    }

    /// 当前规则数量
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// 获取所有规则（只读）
    pub fn rules(&self) -> &[StreamRule] {
        &self.rules
    }

    /// 检查累积内容是否触发任何规则
    ///
    /// 返回第一个触发的规则结果（如果有）。
    /// 跳过已达到最大触发次数的规则。
    ///
    /// 性能优化：采用增量扫描。`scan_cursor` 记录已确认无匹配的内容位置，
    /// 每次只扫描 `[scan_cursor - OVERLAP, end]` 区间，将总复杂度从 O(M·N²) 降至 O(M·N)。
    pub fn check(&mut self, accumulated_content: &str) -> Option<RuleTriggerResult> {
        let compiled = self.compiled.as_ref()?;
        if compiled.is_empty() {
            return None;
        }
        let rule_info = self.rule_info_cache.as_ref()?;

        let content_len = accumulated_content.len();
        // 计算本次扫描的起始位置（带重叠窗口，防止跨边界匹配被遗漏）
        // R13-007-001 修复：以 last_match_end 为下界封住回绕窗口，
        // 否则已消费匹配会被回绕的 OVERLAP 窗口重新纳入扫描区而重复计数。
        let scan_start = self
            .scan_cursor
            .saturating_sub(SCAN_OVERLAP)
            .max(self.last_match_end);
        // 注意：scan_start 可能落在 UTF-8 字符中间，需对齐到字符边界
        let scan_start = self.align_to_char_boundary(accumulated_content, scan_start);
        let scan_region = &accumulated_content[scan_start..];

        for (regex, rule_name) in compiled.iter() {
            // 检查触发次数限制
            let count = self.trigger_counts.get(rule_name).copied().unwrap_or(0);
            let (max, reminder) = rule_info
                .get(rule_name)
                .map(|(m, r)| (*m, r.clone()))
                .unwrap_or((3, String::new()));
            if count >= max {
                continue;
            }

            // 仅在增量区域上扫描
            if let Some(m) = regex.find(scan_region) {
                // 将相对位置转换为绝对位置
                let abs_start = scan_start + m.start();
                let abs_end = scan_start + m.end();

                // 增加触发计数
                *self.trigger_counts.entry(rule_name.clone()).or_insert(0) += 1;

                let result = RuleTriggerResult {
                    rule_name: rule_name.clone(),
                    matched_text: m.as_str().to_string(),
                    reminder,
                    content_length_at_trigger: content_len,
                };

                info!(
                    "流式规则 '{}' 触发（第 {}/{} 次），匹配位置: {}-{}",
                    rule_name,
                    count + 1,
                    max,
                    abs_start,
                    abs_end
                );

                // 触发后，将游标移动到匹配结束位置，以便后续继续检测重复触发
                self.scan_cursor = abs_end;
                // R13-007-001 修复：记录本次已消费的匹配末尾，作为下一次回绕的下界
                self.last_match_end = abs_end;
                return Some(result);
            }
        }

        // 本次未触发任何规则，更新游标到内容末尾
        self.scan_cursor = content_len;
        None
    }

    /// 将位置对齐到 UTF-8 字符边界
    ///
    /// 由于 `scan_cursor.saturating_sub(OVERLAP)` 可能落在多字节字符中间，
    /// 需要向前回退到最近的字符边界，否则 `&str[scan_start..]` 会 panic。
    fn align_to_char_boundary(&self, s: &str, mut pos: usize) -> usize {
        if pos >= s.len() {
            return s.len();
        }
        // 向前回退直到落在字符边界
        while pos > 0 && !s.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    }

    /// 重置所有触发计数器（用于新一轮推理时重置）
    pub fn reset_trigger_counts(&mut self) {
        self.trigger_counts.clear();
        // 新一轮推理开始，内容会重新累积，重置扫描游标
        self.scan_cursor = 0;
        self.last_match_end = 0;
    }

    /// 获取指定规则的触发次数
    pub fn trigger_count(&self, rule_name: &str) -> usize {
        self.trigger_counts.get(rule_name).copied().unwrap_or(0)
    }
}

/// 从 JSON 配置加载流式规则
///
/// 配置格式:
/// ```json
/// [
///   {
///     "name": "no-secrets",
///     "pattern": "(password|secret|api_key)\\s*=\\s*['\"][^'\"]+['\"]",
///     "reminder": "注意：检测到可能的密钥泄露。请勿在代码中硬编码密码或 API 密钥，应使用环境变量。",
///     "max_triggers": 2,
///     "abort_stream": true
///   }
/// ]
/// ```
pub fn load_stream_rules_from_json(json: &str) -> Result<StreamRuleEngine, serde_json::Error> {
    let rules: Vec<StreamRule> = serde_json::from_str(json)?;
    Ok(StreamRuleEngine::from_rules(rules))
}

/// 从文件加载流式规则
///
/// 支持 JSON 和 JSON 数组格式。
pub fn load_stream_rules_from_file(path: &std::path::Path) -> Result<StreamRuleEngine, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("读取流式规则文件失败 {:?}: {}", path, e))?;
    load_stream_rules_from_json(&content).map_err(|e| format!("解析流式规则失败: {}", e))
}

// =============================================================================
// 单元测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stream_rule_creation() {
        let rule = StreamRule {
            name: "test".to_string(),
            pattern: r"TODO".to_string(),
            reminder: "请勿留下 TODO".to_string(),
            max_triggers: 3,
            abort_stream: true,
        };
        assert!(rule.compiled_pattern().is_ok());
    }

    #[test]
    fn test_stream_rule_invalid_regex() {
        let rule = StreamRule {
            name: "bad".to_string(),
            pattern: r"[invalid".to_string(),
            reminder: String::new(),
            max_triggers: 1,
            abort_stream: true,
        };
        assert!(rule.compiled_pattern().is_err());
    }

    #[test]
    fn test_engine_no_rules() {
        let mut engine = StreamRuleEngine::new();
        assert!(engine.is_empty());
        assert!(engine.check("any content").is_none());
    }

    #[test]
    fn test_engine_basic_match() {
        let rules = vec![StreamRule {
            name: "no-todo".to_string(),
            pattern: r"TODO".to_string(),
            reminder: "请勿使用 TODO".to_string(),
            max_triggers: 3,
            abort_stream: true,
        }];
        let mut engine = StreamRuleEngine::from_rules(rules);

        // 无匹配
        assert!(engine.check("hello world").is_none());

        // 有匹配
        let result = engine.check("here is a TODO item").unwrap();
        assert_eq!(result.rule_name, "no-todo");
        assert_eq!(result.matched_text, "TODO");
        assert_eq!(result.reminder, "请勿使用 TODO");
        assert_eq!(engine.trigger_count("no-todo"), 1);
    }

    #[test]
    fn test_engine_max_triggers() {
        let rules = vec![StreamRule {
            name: "limit-test".to_string(),
            pattern: r"BAD".to_string(),
            reminder: "found BAD".to_string(),
            max_triggers: 2,
            abort_stream: true,
        }];
        let mut engine = StreamRuleEngine::from_rules(rules);

        // 用逐步追加的方式模拟真实流式（R13-007-001 修复后，
        // 每次 check 只扫描新增/未消费区间，独立字符串否则无法复现触发）
        let mut content = "BAD content 1".to_string();
        // 第一次触发
        assert!(engine.check(&content).is_some());
        assert_eq!(engine.trigger_count("limit-test"), 1);

        // 追加产生第二个独立出现 → 第二次触发
        content.push_str(" BAD content 2");
        assert!(engine.check(&content).is_some());
        assert_eq!(engine.trigger_count("limit-test"), 2);

        // 追加产生第三个出现时应被跳过（已达到 max_triggers=2）
        content.push_str(" BAD content 3");
        assert!(engine.check(&content).is_none());
        assert_eq!(engine.trigger_count("limit-test"), 2);
    }

    #[test]
    fn test_engine_reset_counts() {
        let rules = vec![StreamRule {
            name: "reset-test".to_string(),
            pattern: r"X".to_string(),
            reminder: "found X".to_string(),
            max_triggers: 1,
            abort_stream: true,
        }];
        let mut engine = StreamRuleEngine::from_rules(rules);

        assert!(engine.check("X").is_some());
        assert!(engine.check("X").is_none()); // 达到上限

        engine.reset_trigger_counts();
        assert!(engine.check("X").is_some()); // 重置后可再次触发
    }

    #[test]
    fn test_engine_multiple_rules_first_match_wins() {
        let rules = vec![
            StreamRule {
                name: "rule-a".to_string(),
                pattern: r"ALPHA".to_string(),
                reminder: "alpha triggered".to_string(),
                max_triggers: 3,
                abort_stream: true,
            },
            StreamRule {
                name: "rule-b".to_string(),
                pattern: r"BETA".to_string(),
                reminder: "beta triggered".to_string(),
                max_triggers: 3,
                abort_stream: true,
            },
        ];
        let mut engine = StreamRuleEngine::from_rules(rules);

        // 两个都匹配时，先添加的优先
        let result = engine.check("ALPHA and BETA").unwrap();
        assert_eq!(result.rule_name, "rule-a");
    }

    #[test]
    fn test_engine_skip_invalid_regex() {
        let rules = vec![
            StreamRule {
                name: "valid".to_string(),
                pattern: r"OK".to_string(),
                reminder: "ok found".to_string(),
                max_triggers: 3,
                abort_stream: true,
            },
            StreamRule {
                name: "invalid".to_string(),
                pattern: r"[bad".to_string(),
                reminder: String::new(),
                max_triggers: 3,
                abort_stream: true,
            },
        ];
        let mut engine = StreamRuleEngine::from_rules(rules);

        // 无效规则被跳过，有效规则正常工作
        let result = engine.check("this is OK").unwrap();
        assert_eq!(result.rule_name, "valid");
    }

    #[test]
    fn test_load_from_json() {
        let json = r#"[
            {
                "name": "no-debug",
                "pattern": "console\\.log\\(",
                "reminder": "请勿在提交的代码中保留 console.log 调试语句",
                "max_triggers": 2,
                "abort_stream": true
            }
        ]"#;
        let engine = load_stream_rules_from_json(json).unwrap();
        assert_eq!(engine.len(), 1);

        let mut engine = engine;
        let result = engine.check("console.log('debug')").unwrap();
        assert_eq!(result.rule_name, "no-debug");
    }

    #[test]
    fn test_load_from_json_default_values() {
        let json = r#"[
            {
                "name": "minimal",
                "pattern": "STOP",
                "reminder": "stop!"
            }
        ]"#;
        let engine = load_stream_rules_from_json(json).unwrap();
        let rule = &engine.rules()[0];
        assert_eq!(rule.max_triggers, 3); // 默认值
        assert!(rule.abort_stream); // 默认值
    }

    #[test]
    fn test_load_from_json_invalid() {
        assert!(load_stream_rules_from_json("not json").is_err());
    }

    #[test]
    fn test_regex_complex_pattern() {
        let rules = vec![StreamRule {
            name: "secrets".to_string(),
            pattern: r#"(?i)(password|secret|api_key)\s*=\s*['"][^'"]+['"]"#.to_string(),
            reminder: "检测到可能的密钥硬编码，请使用环境变量".to_string(),
            max_triggers: 3,
            abort_stream: true,
        }];
        let mut engine = StreamRuleEngine::from_rules(rules);

        // 逐步追加模拟真实流式（R13-007-001 修复后每次 check 只扫未消费区间）
        let mut content = "password = 'my_secret'".to_string();
        assert!(engine.check(&content).is_some());
        content.push_str(" API_KEY = \"abc123\"");
        assert!(engine.check(&content).is_some());
        content.push_str(" const x = 1");
        assert!(engine.check(&content).is_none());
    }

    #[test]
    fn test_load_from_file() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let json = r#"[{"name":"file-test","pattern":"MATCH","reminder":"matched","max_triggers":1,"abort_stream":true}]"#;
        std::fs::write(temp.path(), json).unwrap();

        let mut engine = load_stream_rules_from_file(temp.path()).unwrap();
        assert_eq!(engine.len(), 1);
        assert!(engine.check("here is a MATCH").is_some());
    }

    #[test]
    fn test_load_from_file_not_found() {
        let result = load_stream_rules_from_file(std::path::Path::new("/nonexistent/rules.json"));
        assert!(result.is_err());
    }

    /// 测试增量扫描：模拟流式生成过程中内容逐步增长
    ///
    /// 验证扫描游标正确跟踪已检查的位置，避免每次都全量扫描。
    #[test]
    fn test_incremental_scanning_growing_content() {
        let rules = vec![StreamRule {
            name: "no-todo".to_string(),
            pattern: r"TODO".to_string(),
            reminder: "请勿使用 TODO".to_string(),
            max_triggers: 1,
            abort_stream: true,
        }];
        let mut engine = StreamRuleEngine::from_rules(rules);

        // 模拟流式生成：逐步追加内容
        let mut content = String::new();
        for ch in "hello world this is fine".chars() {
            content.push(ch);
            // 前面部分无匹配
            assert!(engine.check(&content).is_none());
        }

        // 追加包含 TODO 的内容
        content.push_str(" TODO here");
        let result = engine.check(&content).unwrap();
        assert_eq!(result.rule_name, "no-todo");
        assert_eq!(result.matched_text, "TODO");
    }

    /// 测试增量扫描：大量内容时仍能正确检测
    ///
    /// 构造一个超过 SCAN_OVERLAP 的内容，验证游标不会漏检。
    #[test]
    fn test_incremental_scanning_large_content() {
        let rules = vec![StreamRule {
            name: "marker".to_string(),
            pattern: r"MARKER".to_string(),
            reminder: "found marker".to_string(),
            max_triggers: 1,
            abort_stream: true,
        }];
        let mut engine = StreamRuleEngine::from_rules(rules);

        // 先填充大量无匹配内容（超过 SCAN_OVERLAP）
        let padding = "x".repeat(SCAN_OVERLAP + 1000);
        assert!(engine.check(&padding).is_none());

        // 在末尾追加 MARKER，应能检测到
        let content = format!("{}MARKER", padding);
        let result = engine.check(&content).unwrap();
        assert_eq!(result.rule_name, "marker");
        assert_eq!(result.matched_text, "MARKER");
    }

    /// 测试 UTF-8 字符边界对齐
    ///
    /// 当 scan_cursor - OVERLAP 落在多字节字符中间时，应正确回退到字符边界。
    #[test]
    fn test_utf8_char_boundary_alignment() {
        let rules = vec![StreamRule {
            name: "test".to_string(),
            pattern: r"TARGET".to_string(),
            reminder: "found".to_string(),
            max_triggers: 1,
            abort_stream: true,
        }];
        let mut engine = StreamRuleEngine::from_rules(rules);

        // 中文内容（每个字符 3 字节），先填充使游标移动
        let chinese_padding = "你好".repeat(500); // 3000 字节，超过 SCAN_OVERLAP
        assert!(engine.check(&chinese_padding).is_none());

        // 追加 ASCII 目标
        let content = format!("{}TARGET", chinese_padding);
        let result = engine.check(&content).unwrap();
        assert_eq!(result.rule_name, "test");
    }

    /// 测试重置触发计数时也重置扫描游标
    #[test]
    fn test_reset_clears_scan_cursor() {
        let rules = vec![StreamRule {
            name: "once".to_string(),
            pattern: r"X".to_string(),
            reminder: "found X".to_string(),
            max_triggers: 1,
            abort_stream: true,
        }];
        let mut engine = StreamRuleEngine::from_rules(rules);

        // 触发一次
        let content1 = "prefix X suffix";
        assert!(engine.check(content1).is_some());

        // 同样内容不再触发（达到 max_triggers）
        assert!(engine.check(content1).is_none());

        // 重置后应能再次触发（游标也应重置）
        engine.reset_trigger_counts();
        assert!(engine.check(content1).is_some());
    }
}
