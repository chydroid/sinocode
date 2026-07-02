# 测试轮 5：性能测试 - 大文件与高吞吐

**测试时间**：2026-07-02
**测试范围**：read_file / search_content / html_to_markdown / html_to_text

## 测试用例与执行结果

### TC-5.1 大文件读取
| 用例 ID | 操作 | 预期 | 实际 | 状态 |
|---|---|---|---|---|
| TC-5.1.1 | read_file 10k 行 | < 500ms | 16.59ms | ✅ |

### TC-5.2 内容搜索
| 用例 ID | 操作 | 预期 | 实际 | 状态 |
|---|---|---|---|---|
| TC-5.2.1 | search_content 10k 行 | < 1000ms | 83.65ms | ✅ |

### TC-5.3 HTML 转换
| 用例 ID | 操作 | 预期 | 实际 | 状态 |
|---|---|---|---|---|
| TC-5.3.1 | html_to_markdown 100 段落+链接+表格 | < 500ms | **2628ms** → **125.95ms** | ❌→✅ |
| TC-5.3.2 | html_to_text 1000 元素 | < 500ms | 26.83ms | ✅ |

## 发现的 Bug

### BUG-002 [P1] html_to_markdown 性能问题（2.6s 处理中等 HTML）

**严重程度**：P1（高）
**影响范围**：所有 web_fetch 工具调用、HTML 内容转换
**文件**：`crates/cncoder-tools/src/html_utils.rs:177-191` (strip_html_blocks)

**根本原因**：
`strip_html_blocks` 每次调用都通过 `regex::Regex::new(...)` 重新编译正则表达式。
`html_to_markdown` 对每个 HTML 元素（a/li/h1-6/blockquote）都调用 `html_to_text`，
而 `html_to_text` 又调用 `strip_html_blocks`。

对 100 个 `<a>` 标签的输入：
- a_re 匹配 100 次 → 每次调用 html_to_text → 每次调用 strip_html_blocks → 每次编译 8 个正则
- 总共 ~800 次正则编译
- 单次正则编译约 3-4ms → 总计 ~2.6s

**修复方案**：
1. 用 `OnceLock<Regex>` 缓存 strip_html_blocks 中所有 tag 的正则（script/style/noscript/head）
2. 用 `OnceLock<Regex>` 缓存 extract_first_match 中的 title 正则
3. 未缓存 tag 回退到动态编译（保留兼容性）

**修复验证**：
- html_to_markdown 性能：2628ms → 125.95ms（**21 倍提升**）
- 全部 280 个 cncoder-tools 单元测试通过，0 回归

## 测试结论

✅ **通过** - 性能 bug 已修复，性能提升 21 倍。
