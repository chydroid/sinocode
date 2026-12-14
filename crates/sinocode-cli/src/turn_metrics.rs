// =============================================================================
// SinoCode CLI - 轮次完成度量（TUI / REPL 共享口径）
// =============================================================================
// GUI 的任务完成总结带「文件变动条」：改了几个文件、新增/删除多少行（数据来自
// checkpoint 基线对比的 SessionChanges）。CLI 没有常驻的变更面板，但轮次收尾
// 的定格总结应给出同一语义的精简版——一行看全「本轮做了什么」。
//
// 这里提供两端共用的事件侧计数与格式化，避免 TUI/REPL 各写一套口径漂移：
// - 计数：只认 write_file/edit_file 的**成功**结果（失败的写入没落盘，不算
//   改动）；文件按路径去重，行数取结果文本里的独立统计行（diff 段有截断
//   预算，数 diff 行得到的不是真实改动量——与 TUI 卡片 §9.22 同源）。
// - 旧结果没有统计行时回退到解析 `--- 变更 diff ---` 段计数（此时是截断后
//   的下界，只能好过不显示）。
// - 格式化：token 的 k 表示与 REPL 总结行时长格式收敛到这里；TUI 实时
//   状态行的时长（粒度到秒）保留自己的 `chat_doc::format_elapsed`。
//
// 事件配对约定：core 的 `ToolCallFinished` 带工具名不带正文、`ToolCallResult`
// 带正文不带工具名、异步/`run_single` 路径的 `ToolExecuted` 带名字和正文但
// 无 call_id。每条 Started 登记至多被消费一次：Result 按 id 精确配对，
// Executed 按 FIFO 消费最早的写工具登记——同一次调用双发也只计一次。

use std::collections::HashSet;
use std::time::Duration;

/// 写文件类工具白名单（与 TUI 卡片 diff 解析、`extract_file_path` 同口径）
fn is_write_tool(name: &str) -> bool {
    // v1.0.655：write_file 收编进 edit_file，保留 write_file 匹配历史会话事件。
    matches!(name, "edit_file" | "write_file")
}

/// 从工具参数 JSON 提取目标文件路径（`file_path` 优先，回退 `path`）
///
/// 只对写文件类工具生效；参数被截断/非法 JSON 时返回 None，
/// 由结果文本的 `文件: …` 行兜底（见 `TurnFileChanges::on_call_finished`）。
pub(crate) fn write_target_path(name: &str, args: &str) -> Option<String> {
    if !is_write_tool(name) {
        return None;
    }
    let json: serde_json::Value = serde_json::from_str(args).ok()?;
    json.get("file_path")
        .or_else(|| json.get("path"))?
        .as_str()
        .map(str::to_string)
}

/// 一轮内的文件改动累计（按路径去重 + 增删行数求和）
///
/// 事件侧增量收集：ToolCallStarted 记 `(call_id, 工具名, 路径)`，带正文的
/// 成功结果回填时**消费配对并累计**——每条 Started 配对至多被消费一次，
/// 因此同一次调用即使收到多条结果事件（ToolCallResult + ToolExecuted 双发）
/// 也只计一次。调用方在每轮开始时 `clear()`。
#[derive(Debug, Default, Clone)]
pub(crate) struct TurnFileChanges {
    /// 本轮已改动文件的路径集合（去重口径与 GUI「修改 N」一致）
    files: HashSet<String>,
    /// 新增行累计（每次成功写入都加，同一文件多次编辑算多次改动量）
    added: usize,
    /// 删除行累计
    removed: usize,
    /// 未消费的工具调用登记（Started 顺序）：(call_id, 工具名, 目标路径)。
    /// 所有工具都登记名字：Result 事件不带工具名，靠它区分写文件类，
    /// 避免 read_file 读到含「文件: 」字样的文本被误判成写入。
    /// 用 Vec 保序：无 call_id 的 ToolExecuted 形态按 FIFO 消费最早的写工具
    /// 配对（与 engine_adapter 的异步卡片配对同序）。
    pending: Vec<(String, String, Option<String>)>,
}

impl TurnFileChanges {
    /// 新一轮开始：全部清零
    pub fn clear(&mut self) {
        self.files.clear();
        self.added = 0;
        self.removed = 0;
        self.pending.clear();
    }

    /// 工具调用开始：登记工具名；写文件类工具同时提取目标路径
    pub fn on_call_started(&mut self, call_id: &str, tool_name: &str, arguments: &str) {
        let path = write_target_path(tool_name, arguments);
        self.pending
            .push((call_id.to_string(), tool_name.to_string(), path));
    }

    /// 工具结果回填：只有写文件类工具的**成功**结果才计入，且每条 Started
    /// 配对至多消费一次（防 Result + Executed 双发把行数计两遍）。
    ///
    /// 配对查找：
    /// - `call_id` 非空：按 id 精确配对（ToolCallResult 形态）；
    /// - `call_id` 为空：ToolExecuted 形态（事件无 call_id），按 FIFO 消费
    ///   最早一条**写工具**登记；找不到（同步路径已被 Result 消费）则跳过。
    ///
    /// `tool_name` 传空串表示事件本身不带工具名（core 的 ToolCallResult），
    /// 用配对登记的名字；连配对也没有（异常路径）时保守跳过——没有工具名
    /// 佐证的结果文本不可信（read_file 读到的内容可能长得像变更报告）。
    /// 路径优先取参数提取值；参数截断等拿不到时回退结果文本的
    /// `文件: …` / `成功写入文件: …` 行。行数优先取独立统计行，缺失时按
    /// diff 段计数兜底。
    pub fn on_call_finished(
        &mut self,
        call_id: &str,
        tool_name: &str,
        success: bool,
        content: &str,
    ) {
        let pos = if call_id.is_empty() {
            // ToolExecuted 形态：只认还没被消费过的写工具登记。
            // 事件带名字时进一步限定同名，避免并发批次里串到别的写工具。
            self.pending.iter().position(|(_, name, _)| {
                is_write_tool(name) && (tool_name.is_empty() || name == tool_name)
            })
        } else {
            self.pending.iter().position(|(id, _, _)| id == call_id)
        };
        let Some(pos) = pos else {
            return;
        };
        let (_, paired_name, param_path) = self.pending.remove(pos);
        let name = if tool_name.is_empty() {
            paired_name.as_str()
        } else {
            tool_name
        };
        if !success || !is_write_tool(name) {
            return;
        }
        let path = param_path.or_else(|| sinocode_tools::diff_view::parse_target_path(content));
        if let Some(path) = path {
            self.files.insert(path);
        }
        let (added, removed) = change_stats(content);
        self.added += added;
        self.removed += removed;
    }

    /// 改动文件数（按路径去重）
    pub fn files_changed(&self) -> u32 {
        self.files.len() as u32
    }

    /// (新增行, 删除行) 累计
    pub fn line_stats(&self) -> (u32, u32) {
        (self.added as u32, self.removed as u32)
    }
}

/// 结果文本的增删行数：统计行优先，缺失时解析 diff 段计数（截断下界）
fn change_stats(content: &str) -> (usize, usize) {
    if let Some(stats) = sinocode_tools::diff_view::parse_change_stats(content) {
        return stats;
    }
    let diff = sinocode_tools::diff_view::parse_change_diff_section(content);
    let added = diff
        .iter()
        .filter(|l| l.kind == sinocode_tools::diff_view::ChangeKind::Added)
        .count();
    let removed = diff
        .iter()
        .filter(|l| l.kind == sinocode_tools::diff_view::ChangeKind::Removed)
        .count();
    (added, removed)
}

/// 「改动 N 个文件（+A -R）」片段；无改动时返回 None（调用方整段省略）。
///
/// 行数为 0（旧结果无统计也无 diff）时只报文件数，不画 `（+0 -0）`。
pub(crate) fn fmt_file_change(files: u32, added: u32, removed: u32) -> Option<String> {
    if files == 0 {
        return None;
    }
    if added == 0 && removed == 0 {
        return Some(format!("改动 {files} 个文件"));
    }
    Some(format!("改动 {files} 个文件（+{added} -{removed}）"))
}

/// 运行时长：`43s` / `2m 05s` / `1h 04m`（小时段省略秒，终端总结行求短；
/// TUI 实时状态行的 `format_elapsed` 保留秒，粒度需求不同、有意相异）
pub(crate) fn fmt_elapsed(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// 输入缓存命中率：`cache_read / 账单口径输入`，无缓存信号时返回 None。
///
/// 分母必须用**账单口径输入**（core 的 `SessionStats::total_input_tokens` /
/// `InferenceComplete::prompt_tokens` 已是该口径）：Anthropic 的 cache_read 与
/// input 并列、OpenAI 的 cached_tokens 是 prompt 的子集，两者除以同一个
/// billable 输入都能得到厂商视角的命中率。缓存读为 0（provider 未上报缓存）
/// 时返回 None，避免把「不支持缓存」误画成 0% 命中。
pub(crate) fn cache_hit_rate(cache_read: u64, prompt_tokens: u64) -> Option<f64> {
    if cache_read == 0 || prompt_tokens == 0 {
        return None;
    }
    Some((cache_read as f64 / prompt_tokens as f64).min(1.0))
}

/// `缓存命中 42%` 片段；无缓存信号时返回 None（调用方整段省略）。
pub(crate) fn fmt_cache_hit(cache_read: u64, prompt_tokens: u64) -> Option<String> {
    cache_hit_rate(cache_read, prompt_tokens).map(|r| format!("缓存命中 {:.0}%", r * 100.0))
}

/// token 数：`856` / `12.3k` / `123k`（TUI/REPL 单一来源）
pub(crate) fn fmt_tokens_k(n: u64) -> String {
    if n < 1000 {
        return n.to_string();
    }
    let k = n as f64 / 1000.0;
    if k < 100.0 {
        format!("{k:.1}k")
    } else {
        format!("{k:.0}k")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESULT: &str = "文件: src/a.rs\n替换: 1 处\n变更统计: 新增 7 行, 删除 1 行\n\n--- 变更 diff ---\n     4- old();\n     4+ new();";

    #[test]
    fn counts_successful_writes_dedup_by_path() {
        let mut c = TurnFileChanges::default();
        c.on_call_started("c1", "edit_file", r#"{"file_path":"src/a.rs"}"#);
        c.on_call_finished("c1", "edit_file", true, RESULT);
        // 同一文件第二次编辑：文件数不重复，行数累计
        c.on_call_started("c2", "edit_file", r#"{"file_path":"src/a.rs"}"#);
        c.on_call_finished("c2", "edit_file", true, RESULT);
        assert_eq!(c.files_changed(), 1);
        assert_eq!(c.line_stats(), (14, 2));
    }

    #[test]
    fn failed_writes_and_non_write_tools_do_not_count() {
        let mut c = TurnFileChanges::default();
        c.on_call_started("c1", "edit_file", r#"{"file_path":"src/a.rs"}"#);
        c.on_call_finished("c1", "edit_file", false, "编辑失败");
        c.on_call_started("c2", "run_command", r#"{"command":"echo hi"}"#);
        c.on_call_finished("c2", "run_command", true, RESULT);
        assert_eq!(c.files_changed(), 0);
        assert_eq!(c.line_stats(), (0, 0));
    }

    #[test]
    fn path_falls_back_to_result_text_when_args_truncated() {
        let mut c = TurnFileChanges::default();
        // 参数截断成非法 JSON：Started 提取不到路径，结果文本兜底
        c.on_call_started("c1", "edit_file", r#"{"file_path":"src/b.rs","cont"#);
        c.on_call_finished(
            "c1",
            "edit_file",
            true,
            "成功写入文件: src/b.rs\n变更统计: 新增 3 行, 删除 0 行",
        );
        assert_eq!(c.files_changed(), 1);
        assert_eq!(c.line_stats(), (3, 0));
    }

    #[test]
    fn legacy_result_without_stats_line_counts_diff_as_lower_bound() {
        let mut c = TurnFileChanges::default();
        c.on_call_started("c1", "edit_file", r#"{"file_path":"src/a.rs"}"#);
        c.on_call_finished(
            "c1",
            "edit_file",
            true,
            "文件: src/a.rs\n\n--- 变更 diff ---\n     1- a\n     1+ b\n     2+ c",
        );
        assert_eq!(c.files_changed(), 1);
        assert_eq!(c.line_stats(), (2, 1));
    }

    #[test]
    fn clear_resets_everything_for_next_turn() {
        let mut c = TurnFileChanges::default();
        c.on_call_started("c1", "edit_file", r#"{"file_path":"src/a.rs"}"#);
        c.on_call_finished("c1", "edit_file", true, RESULT);
        c.clear();
        assert_eq!(c.files_changed(), 0);
        assert_eq!(c.line_stats(), (0, 0));
        // 上一轮的 call_id 配对已清：不带工具名的正文（ToolCallResult 形态）
        // 不得泄漏进下一轮
        c.on_call_finished("c1", "", true, RESULT);
        assert_eq!(
            c.files_changed(),
            0,
            "clear 后旧 call_id 的匿名正文不再计入"
        );
        assert_eq!(c.line_stats(), (0, 0));
    }

    /// core 的 ToolCallResult 不带工具名：按 Started 配对表补齐判定。
    /// read_file 读到长得像变更报告的文本也不能误计。
    #[test]
    fn anonymous_result_uses_paired_tool_name() {
        let mut c = TurnFileChanges::default();
        c.on_call_started("w1", "edit_file", r#"{"file_path":"src/a.rs"}"#);
        c.on_call_finished("w1", "", true, RESULT);
        assert_eq!(c.files_changed(), 1, "配对到 write_file 的匿名正文应计入");
        assert_eq!(c.line_stats(), (7, 1));

        c.on_call_started("r1", "read_file", r#"{"path":"doc.md"}"#);
        c.on_call_finished("r1", "", true, RESULT);
        assert_eq!(c.files_changed(), 1, "read_file 读到变更报告样文本不得误计");
        assert_eq!(c.line_stats(), (7, 1));

        // 无配对且无工具名：保守跳过
        c.on_call_finished("ghost", "", true, RESULT);
        assert_eq!(c.files_changed(), 1);
        assert_eq!(c.line_stats(), (7, 1));
    }

    /// 双发防重：同一次写入先收到 ToolCallResult（带 call_id）、又收到
    /// ToolExecuted（无 call_id、带名字）时只计一次——每条 Started 配对
    /// 至多被消费一次。run_single/异步路径两种事件都会发，行数不得翻倍。
    #[test]
    fn duplicate_result_events_count_once() {
        let mut c = TurnFileChanges::default();
        c.on_call_started("w1", "edit_file", r#"{"file_path":"src/a.rs"}"#);
        // 同步路径：Result 先消费配对
        c.on_call_finished("w1", "", true, RESULT);
        // 同一调用的 ToolExecuted 随后到达：配对已消费，不得再计
        c.on_call_finished("", "edit_file", true, RESULT);
        assert_eq!(c.files_changed(), 1);
        assert_eq!(c.line_stats(), (7, 1), "双发不得把行数计两遍");

        // 异步路径：只有 ToolExecuted（无 Result），FIFO 消费写工具配对
        c.on_call_started("w2", "edit_file", r#"{"file_path":"src/b.rs"}"#);
        c.on_call_finished(
            "",
            "edit_file",
            true,
            "成功写入文件: src/b.rs\n变更统计: 新增 3 行, 删除 0 行",
        );
        assert_eq!(c.files_changed(), 2);
        assert_eq!(c.line_stats(), (10, 1));
        // 再来一条同调用的重复 Executed：无配对可消费，跳过
        c.on_call_finished(
            "",
            "edit_file",
            true,
            "成功写入文件: src/b.rs\n变更统计: 新增 3 行, 删除 0 行",
        );
        assert_eq!(c.line_stats(), (10, 1), "重复 Executed 不得再计");
    }

    #[test]
    fn file_change_segment_formats() {
        assert_eq!(fmt_file_change(0, 5, 1), None);
        assert_eq!(fmt_file_change(2, 0, 0).as_deref(), Some("改动 2 个文件"));
        assert_eq!(
            fmt_file_change(3, 120, 45).as_deref(),
            Some("改动 3 个文件（+120 -45）")
        );
    }

    #[test]
    fn elapsed_and_token_format_boundaries() {
        assert_eq!(fmt_elapsed(Duration::from_secs(43)), "43s");
        assert_eq!(fmt_elapsed(Duration::from_secs(125)), "2m 05s");
        assert_eq!(fmt_elapsed(Duration::from_secs(3_843)), "1h 04m");
        assert_eq!(fmt_tokens_k(856), "856");
        assert_eq!(fmt_tokens_k(12_345), "12.3k");
        assert_eq!(fmt_tokens_k(123_456), "123k");
    }

    #[test]
    fn cache_hit_rate_uses_billable_prompt_and_hides_without_signal() {
        // Anthropic 口径：输入 1000 + cache_read 9000 中命中 9000 → 90%
        assert_eq!(cache_hit_rate(9_000, 10_000).map(|r| r * 100.0), Some(90.0));
        // provider 未上报缓存（cache_read=0）不得画成 0%
        assert_eq!(cache_hit_rate(0, 10_000), None);
        // 无输入 token 时无意义
        assert_eq!(cache_hit_rate(100, 0), None);
        // 防御性钳制：个别兼容网关会把 cached_tokens 报成大于 prompt
        assert_eq!(cache_hit_rate(12_000, 10_000), Some(1.0));

        assert_eq!(
            fmt_cache_hit(9_000, 10_000).as_deref(),
            Some("缓存命中 90%")
        );
        assert_eq!(fmt_cache_hit(0, 10_000), None);
    }
}
