// =============================================================================
// SinoCode TUI - 渲染快照测试（宽度 / CJK 折行）
// =============================================================================
// §9.2 #6 的第一块：用 ratatui 的 TestBackend 渲染**真实的 `ui()` 管线**
// （不是对折行逻辑的复刻），从 buffer 取回每行实际画出的文本做断言。
// §9.7/§9.8 两次踩到的「按键提示被固定条高裁掉」正是没有这类测试兜着
// 的 bug——它们在可见宽度上出错，只有真正渲染到 buffer 才看得见。
//
// 断言两类不变量：
// 1. 宽度：每行显示宽度（unicode-width 口径，CJK 占 2 列）不超过面板宽度
//    ——溢出的字符根本不会进 buffer，越界只可能来自布局错误；
// 2. 完整性：折行只许断开、不许丢字——buffer 全部行折叠去空白后，
//    原文必须仍是其子串。

use super::*;
use ratatui::backend::TestBackend;
use sinocode_models::error::{ModelError, ModelResult};
use sinocode_models::provider::{ProviderConfig, ProviderType};
use sinocode_models::types::{ChatResponse, ChatStreamChunk};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// 渲染快照测试专用的空 provider：不发起任何模型调用，只为满足 `App`
/// 的构造签名（渲染不碰 provider）。
struct NullProvider;

static NULL_CFG: std::sync::OnceLock<ProviderConfig> = std::sync::OnceLock::new();

#[async_trait::async_trait]
impl ModelProvider for NullProvider {
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        NULL_CFG.get_or_init(|| ProviderConfig::openai("render-test"))
    }
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        Err(ModelError::UnsupportedFeature(
            "渲染快照测试不调模型".to_string(),
        ))
    }
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        Err(ModelError::UnsupportedFeature(
            "渲染快照测试不调模型".to_string(),
        ))
    }
}

fn app() -> App {
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, Default::default()));
    App::new(
        Arc::new(NullProvider),
        executor,
        "fake-model".to_string(),
        false,
        200_000,
    )
}

fn card(call_id: &str, msg_index: usize) -> ToolCallStatus {
    ToolCallStatus {
        call_id: call_id.to_string(),
        msg_index,
        name: "read_file".to_string(),
        args_summary: r#"{"path":"a.txt"}"#.to_string(),
        intent: String::new(),
        completed: false,
        success: false,
        result_summary: String::new(),
        result_full: String::new(),
        duration_ms: 0,
        file_path: None,
        diff: Vec::new(),
        diff_stats: None,
        output_tail: std::collections::VecDeque::new(),
    }
}

/// 四个放行档位全开的待批请求（`respond: None`——渲染不消费回执通道）
fn pending_with_all_options() -> PendingApproval {
    PendingApproval {
        tool: "run_command".to_string(),
        args: r#"{"command":"cargo test --workspace"}"#.to_string(),
        reason: "命令需要确认".to_string(),
        path_target: Some("D:\\proj\\受保护文件.txt".to_string()),
        can_persist_allow: true,
        can_grant: true,
        command_target: Some("cargo test --workspace".to_string()),
        respond: None,
    }
}

/// 渲染到离屏 buffer，返回每行实际文本（去行尾填充空白）与终端光标位置
///
/// 与真实主循环同路径：`draw` 前先 `sync_chat_cache`（内容变化才重建，
/// §9.2 #5 增量渲染），渲染函数只读缓存。
fn render(app: &mut App, width: u16, height: u16) -> (Vec<String>, Option<(u16, u16)>) {
    let (lines, cursor, _) = render_with_info(app, width, height);
    (lines, cursor)
}

/// 同 [`render`]，额外回报本帧几何（`FrameInfo`）并像真实主循环一样
/// `note_frame` 存回 App——鼠标命中类测试必须走这条：点击命中的矩形
/// 来自渲染回报，跳过 note_frame 会让「画了但点不到」的接线断裂漏测。
fn render_with_info(
    app: &mut App,
    width: u16,
    height: u16,
) -> (Vec<String>, Option<(u16, u16)>, render::FrameInfo) {
    app.sync_chat_cache(render::chat_area_width(width, app.side_panel));
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut info = render::FrameInfo {
        viewport_rows: 0,
        chat_inner: Rect::default(),
        jump_hint: None,
        input_view: render::InputView::default(),
    };
    terminal
        .draw(|f| {
            info = render::ui(f, app);
        })
        .unwrap();
    app.note_frame(info);

    let lines: Vec<String> = {
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
                row.trim_end().to_owned()
            })
            .collect()
    };
    let cursor = terminal.get_cursor_position().ok().map(|p| (p.x, p.y));
    (lines, cursor, info)
}

/// 去掉行内全部空白。
///
/// TestBackend 的 buffer 里宽字符（CJK）占两个 cell：第一个是字符本身，
/// 第二个是**续格空格**（物理上被宽字符盖住）。逐 cell 拼出的行文本因此
/// 每个汉字后面都跟一个空格——凡是「内容匹配」类断言都先挤掉空白再做。
fn squeezed(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// buffer 行的物理列数。
///
/// 拼接串的显示宽度会把每个宽字符多算 1 列（续格空格被当真空格），
/// 减去宽字符个数才是它真正占用的终端列数。行尾续格若已被 trim 掉
/// 会少算 1 列（偏松），但「不越界」这一方向的守护不受影响。
fn physical_width(line: &str) -> usize {
    let wide = line
        .chars()
        .filter(|c| UnicodeWidthChar::width(*c).unwrap_or(0) >= 2)
        .count();
    UnicodeWidthStr::width(line).saturating_sub(wide)
}

fn assert_fits(lines: &[String], max_width: usize, ctx: &str) {
    for (i, line) in lines.iter().enumerate() {
        let w = physical_width(line);
        assert!(
            w <= max_width,
            "[{ctx}] 第 {i} 行占 {w} 物理列，超过 {max_width}: {line:?}"
        );
    }
}

// ── 空态欢迎页 ──

/// 把欢迎页动画推进到指定文案行数（0..=3）：先逐帧播完 LOGO，再逐行显现文案。
/// 渲染测试不跑主循环，必须像真实 tick 一样喂递增时钟。
fn advance_splash_until(a: &mut App, target_reveal: usize) {
    assert!(target_reveal <= crate::pixel_logo::TAGLINE_ROWS);
    let step = std::time::Duration::from_millis(crate::pixel_logo::ANIM_FRAME_MS);
    let mut at = std::time::Instant::now();
    while a.splash.frame().is_some() || a.splash.text_reveal() < target_reveal {
        at += step;
        a.splash.tick(at, true);
    }
}

#[test]
fn welcome_splash_shows_pixel_logo_beside_brand_text() {
    // 空 App = 启动 / `/clear` 之后的空态：对话区画出「像素机器人在左、
    // 三行文案在右」的并排欢迎页。这里渲染真实 ui() 管线守住布局：
    // 1) 像素徽标（半块字符 ▀▄█）出现在文案左侧、同一行；
    // 2) 名称/版本 + 双标语在徽标右侧第 1/3/5 行（行间各空一行，动画播完逐行出现）；
    // 3) 整体 8 行徽标 + 引导，不折行丢字。
    let mut a = app();
    // 用户要求文案在 LOGO 动画播完后逐行出现：先推进到三行全部显示。
    advance_splash_until(&mut a, crate::pixel_logo::TAGLINE_ROWS);
    let (lines, _) = render(&mut a, 80, 24);

    // 像素机器人用半块字符绘制，且位于文案左侧（同一物理行）。
    // 状态栏也有 "SinoCode vX"，但它没有半块字符——用两者同时出现定位
    // 欢迎页品牌行（中文在 TestBackend 里被渲染成「就 绪」带空格，不能靠它排除）。
    let brand_row = lines
        .iter()
        .find(|l| l.contains("SinoCode") && (l.contains('▀') || l.contains('▄')))
        .expect("含像素徽标的欢迎页品牌行可见");
    let logo_end = brand_row
        .chars()
        .collect::<Vec<_>>()
        .iter()
        .rposition(|&c| c == '▀' || c == '▄' || c == '█')
        .expect("徽标像素存在");
    let name_start = brand_row.find("SinoCode").expect("名称在徽标右侧");
    assert!(
        logo_end < name_start,
        "徽标应在文案左侧: 徽标末列 {logo_end} vs 名称起始 {name_start}"
    );

    // 关键回归：徽标各行不能**水平错位**——旧 bug 把徽标 span 与宽度不同的
    // 文案拼进同一行、整行居中，每行偏移不同量，机器人被撕成散块。现在徽标
    // 画在独立左对齐 Rect：所有半块像素都应落在连续的 WIDTH 列里（即徽标框），
    // 不会被文案带着横向散开。用 fn 而非闭包，避免跨多次迭代被 move。
    fn pixel_cols(line: &str) -> Vec<usize> {
        // 按 char（=buffer cell）计列，不用 char_indices 的字节偏移
        // （▀ 是 3 字节 UTF-8，会把列号放大 3 倍）。
        line.chars()
            .enumerate()
            .filter(|(_, c)| *c == '▀' || *c == '▄' || *c == '█')
            .map(|(i, _)| i)
            .collect()
    }
    let badge_cols: Vec<usize> = lines.iter().flat_map(|l| pixel_cols(l)).collect();
    assert!(!badge_cols.is_empty(), "欢迎页应有像素徽标");
    let badge_min = *badge_cols.iter().min().unwrap();
    let badge_max = *badge_cols.iter().max().unwrap();
    assert!(
        badge_max - badge_min < crate::pixel_logo::WIDTH,
        "徽标像素应挤在 {} 列徽标框内（逐行错位会横向散开）: {badge_min}..{badge_max}",
        crate::pixel_logo::WIDTH
    );

    let flat = squeezed(&lines.join(""));
    assert!(
        flat.contains(&format!("v{}", env!("CARGO_PKG_VERSION"))),
        "欢迎页应含版本号: {flat}"
    );
    assert!(flat.contains("快·稳·强"), "欢迎页应含主标语: {flat}");
    assert!(flat.contains("懂你的编码伙伴"), "欢迎页应含副标语: {flat}");
}

/// 空闲 15 秒的「左右转眼」必须真的画到屏幕上（守住 `render.rs` 的帧源分支）：
/// 只改眼睛所在的一行（像素行 6/7 = 徽标第 4 个半块行），两只 2×2 眼睛
/// 整体左移一列恰好改动 4 个字符格，其余行与静态徽标逐字相同。
#[test]
fn welcome_splash_renders_idle_look_frames() {
    let mut a = app();
    advance_splash_until(&mut a, crate::pixel_logo::TAGLINE_ROWS);
    let (still, _) = render(&mut a, 80, 24);

    // 用 `note_input` 把空闲基准钉在 base：不依赖 App 的构造时刻，
    // 避免测试机卡顿超过 15 秒时先触发 30 秒重播、让断言误判。
    let base = std::time::Instant::now();
    a.splash.note_input(base);
    assert!(
        a.splash.tick(base + crate::pixel_logo::IDLE_LOOK, true),
        "满 15 秒应开始左右转眼"
    );
    // 第 0 步是原位；再推进一帧到「看左」，确保画面确实变化。
    assert!(a.splash.tick(
        base + crate::pixel_logo::IDLE_LOOK
            + std::time::Duration::from_millis(crate::pixel_logo::LOOK_FRAME_MS),
        true
    ));
    assert_eq!(a.splash.look_frame(), Some(1), "应推进到「看左」帧");
    let (look, _) = render(&mut a, 80, 24);

    let diffs: Vec<usize> = still
        .iter()
        .zip(look.iter())
        .enumerate()
        .filter(|(_, (before, after))| before != after)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(diffs.len(), 1, "转眼只应改动眼睛所在的一行: {diffs:?}");
    let row = diffs[0];

    // 徽标像素行 0–1 全透明，首个出现像素的半块行是第 2 行；眼睛在像素行
    // 6/7（第 4 个半块行），与首个含像素行相差 2。
    let logo_top = still
        .iter()
        .position(|l| l.chars().any(|c| matches!(c, '▀' | '▄' | '█')))
        .expect("欢迎页应有像素徽标");
    assert_eq!(
        row,
        logo_top + 2,
        "眼睛像素行 6/7 对应徽标第 4 个半块行（首个含像素行 + 2）"
    );

    let before: Vec<char> = still[row].chars().collect();
    let after: Vec<char> = look[row].chars().collect();
    assert_eq!(before.len(), after.len(), "转眼不改变行宽");
    let changed = before
        .iter()
        .zip(after.iter())
        .filter(|(b, a)| b != a)
        .count();
    assert_eq!(changed, 4, "眼睛左移一列应恰好改动 4 个字符格");
}

/// 用户要求（2026-12-01）：LOGO 动画播完后右侧文字才逐行出现，且每行之间
/// 空一行。这里锁住三个时点：动画中无文案 → 播完仅品牌 → 全部显示时行距为 2。
#[test]
fn welcome_splash_reveals_taglines_after_logo_with_blank_lines() {
    // 时点 1：LOGO 动画仍在播放（frame 0），右侧文案整体隐藏。
    let mut a = app();
    let (during, _) = render(&mut a, 80, 24);
    for line in &during {
        let flat = squeezed(line);
        assert!(!flat.contains("快·稳·强"), "动画中不应出现主标语: {line:?}");
        assert!(
            !flat.contains("懂你的编码伙伴"),
            "动画中不应出现副标语: {line:?}"
        );
    }
    assert!(
        !during
            .iter()
            .any(|l| l.contains("SinoCode") && (l.contains('▀') || l.contains('▄'))),
        "动画中不应出现并排品牌文案: {during:?}"
    );

    // 时点 2：动画播完，仅第一行（品牌）出现，主/副标语尚未出现。
    advance_splash_until(&mut a, 1);
    let (first, _) = render(&mut a, 80, 24);
    assert!(
        first
            .iter()
            .any(|l| l.contains("SinoCode") && (l.contains('▀') || l.contains('▄'))),
        "播完第一行品牌应立即出现: {first:?}"
    );
    for line in &first {
        let flat = squeezed(line);
        assert!(!flat.contains("快·稳·强"), "第二行尚未出现: {line:?}");
        assert!(!flat.contains("懂你的编码伙伴"), "第三行尚未出现: {line:?}");
    }

    // 时点 3：三行全部显示，相邻文案行之间各空一行（行号相差 2）。
    advance_splash_until(&mut a, crate::pixel_logo::TAGLINE_ROWS);
    let (lines, _) = render(&mut a, 80, 24);
    let brand_idx = lines
        .iter()
        .position(|l| l.contains("SinoCode") && (l.contains('▀') || l.contains('▄')))
        .expect("品牌行应可见");
    let main_idx = lines
        .iter()
        .position(|l| squeezed(l).contains("快·稳·强"))
        .expect("主标语行应可见");
    let sub_idx = lines
        .iter()
        .position(|l| squeezed(l).contains("懂你的编码伙伴"))
        .expect("副标语行应可见");
    assert_eq!(main_idx, brand_idx + 2, "品牌与主标语之间应空一行");
    assert_eq!(sub_idx, main_idx + 2, "主标语与副标语之间应空一行");
    // 左侧 LOGO 每行都有像素，所以「空一行」只能校验**右栏文案区**：
    // 从品牌文案起始列到行尾必须全是空白。
    let text_col = lines[brand_idx].find("SinoCode").expect("品牌列号");
    let tail_blank = |line: &str| line.chars().skip(text_col).all(|c| c.is_whitespace());
    assert!(
        tail_blank(&lines[brand_idx + 1]),
        "品牌与主标语之间的右栏必须是空行: {:?}",
        lines[brand_idx + 1]
    );
    assert!(
        tail_blank(&lines[main_idx + 1]),
        "主标语与副标语之间的右栏必须是空行: {:?}",
        lines[main_idx + 1]
    );
}

// ── CJK 折行 ──

#[test]
fn cjk_message_wraps_without_losing_characters() {
    let mut a = app();
    let text = "汉".repeat(60); // 120 显示列，40 宽面板必须折成至少 3 行
    a.messages.push(ChatMessage::user(text.clone()));

    let (lines, _) = render(&mut a, 40, 20);
    assert_fits(&lines, 40, "CJK 折行");
    let flat = squeezed(&lines.join(""));
    assert!(flat.contains(&text), "折行不得丢字: {flat}");

    let cjk_rows = lines.iter().filter(|l| l.contains('汉')).count();
    assert!(
        cjk_rows >= 3,
        "120 列内容在 40 宽面板应至少占 3 行，实际 {cjk_rows}（Wrap 未生效？）"
    );
}

#[test]
fn user_box_rules_are_excluded_from_real_doc_copy() {
    // 框线字符（chat_doc::user_rule）与复制过滤（selection::is_rule）只靠
    // 字符 + 框线色对齐：这里用真实 doc 走一遍，谁改了字符/颜色就当场断。
    use super::selection::{extract, SelPos, Selection};
    let mut a = app();
    a.messages
        .push(ChatMessage::user("带 emoji 🎉 和中文 mixed 的行"));
    a.messages.push(ChatMessage::assistant("正文"));
    a.messages.push(ChatMessage::user("🎉🎉🎉"));
    let width = render::chat_area_width(40, a.side_panel) as usize;
    a.sync_chat_cache(width as u16);

    // 靠右补齐后的宽度不变量：任何物理行都不得超出构建宽度
    for (i, r) in a.chat_cache.doc.rows.iter().enumerate() {
        let text: String = r.spans.iter().map(|s| s.text.as_ref()).collect();
        assert!(
            UnicodeWidthStr::width(text.as_str()) <= width,
            "第 {i} 行超出构建宽度: {text:?}"
        );
    }

    let sel = Selection::new(
        SelPos { row: 0, col: 0 },
        SelPos {
            row: a.chat_cache.doc.rows.len() - 1,
            col: width,
        },
    );
    let copied = extract(&a.chat_cache.doc.rows, &sel, a.theme.user);
    // 框线整行消失（不留空行）、靠右的行首补白不进剪贴板、消息间的空行照旧
    assert_eq!(copied, "带 emoji 🎉 和中文 mixed 的行\n\n正文\n\n🎉🎉🎉\n");
}

#[test]
fn user_message_is_framed_and_right_aligned() {
    let mut a = app();
    a.messages.push(ChatMessage::user("短消息"));
    a.messages.push(ChatMessage::assistant("助手正文"));
    a.messages.push(ChatMessage::user("第二条"));
    let (lines, _) = render(&mut a, 40, 24);
    // 正文可用宽 = 对话区内宽 - 1（最右列留给滚动条）
    let rule = "─".repeat(render::chat_area_width(40, a.side_panel) as usize - 1);

    // 对话区已无顶边框：首条用户消息也完整地画上下两道框线
    let first = lines
        .iter()
        .position(|l| squeezed(l) == "短消息")
        .expect("用户消息可见");
    assert_eq!(
        lines[first - 1].trim_end(),
        rule,
        "首条消息上方横线（不再有区域顶框，无需省掉）"
    );
    assert_eq!(lines[first + 1].trim_end(), rule, "用户消息下方横线");
    assert!(
        lines[first].starts_with("  "),
        "正文靠右显示（行首留白）: {:?}",
        lines[first]
    );

    // 不是首条的用户消息：上下都有横线
    let second = lines
        .iter()
        .position(|l| squeezed(l) == "第二条")
        .expect("第二条用户消息可见");
    assert_eq!(lines[second - 1].trim_end(), rule, "第二条消息上方横线");
    assert_eq!(lines[second + 1].trim_end(), rule, "第二条消息下方横线");
    assert!(!lines.iter().any(|l| squeezed(l) == "你"), "不再画角色徽标");

    // 助手正文不受影响：仍从左起
    let body = lines
        .iter()
        .position(|l| squeezed(l).contains("助手正文"))
        .expect("助手正文可见");
    assert!(lines[body].starts_with('助'), "助手正文左对齐");
}

#[test]
fn long_user_line_wraps_then_right_aligns() {
    // 先折后补：超宽行先按可用宽折行，每个物理行都补白贴齐右缘，
    // 不出现「第一行贴右、折行续行贴左」的锯齿
    use super::selection::{extract, SelPos, Selection};
    let mut a = app();
    let text = "alpha beta gamma delta epsilon zeta eta theta";
    a.messages.push(ChatMessage::user(text.to_string()));
    let width = render::chat_area_width(40, a.side_panel) as usize;
    a.sync_chat_cache(width as u16);
    let w = width - 1;

    // 首条消息免顶线：底部框线之前的都是正文物理行
    let rule_pos = a
        .chat_cache
        .doc
        .rows
        .iter()
        .rposition(|r| {
            let t: String = r.spans.iter().map(|s| s.text.as_ref()).collect();
            !t.is_empty() && t.chars().all(|c| c == '─')
        })
        .expect("底部框线应存在");
    assert!(rule_pos >= 2, "长行应折成多行，实际 {rule_pos} 行正文");

    for r in &a.chat_cache.doc.rows[..rule_pos] {
        let t: String = r.spans.iter().map(|s| s.text.as_ref()).collect();
        assert_eq!(
            UnicodeWidthStr::width(t.as_str()),
            w,
            "每个折行物理行都应补白到右缘: {t:?}"
        );
    }

    // 复制还原原文（折行处以 \n 相接，断点空白已被折行吃掉）
    let sel = Selection::new(
        SelPos { row: 0, col: 0 },
        SelPos {
            row: rule_pos,
            col: width,
        },
    );
    let copied = extract(&a.chat_cache.doc.rows, &sel, a.theme.user);
    assert_eq!(copied.replace('\n', " "), text);
}

#[test]
fn pulse_marker_only_shown_while_generating() {
    let mut a = app();
    a.current_output = "正在输出".to_string();
    let width = render::chat_area_width(40, a.side_panel);

    a.is_generating = true;
    a.status = AppStatus::Generating;
    a.turn_started_at = Some(std::time::Instant::now());
    a.sync_chat_cache(width);
    // 220369c0 起生成中首行是思考动画（spinner 帧 0 = ⠋），脉冲行 `●` 让位到
    // spinner 之后的第二行——此前该测试断言旧行为 `●` 在首行，提交改了渲染
    // 却没同步测试，全量门一直红（2026-11-07 发布预检发现）。
    // 2026-11-08：spinner 右侧增加括号段（耗时/token/阶段），首行不再以
    // 空格结尾，改为前缀断言。
    let first: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert!(
        first.starts_with(" ✍ 生成回答中  ⠋ ("),
        "生成回答中首行徽标应改为「生成回答中」（不再误报思考中），实际: {first:?}"
    );
    assert!(
        first.ends_with("· 生成回答中)"),
        "已有正文时阶段提示应为「生成回答中」，实际: {first:?}"
    );
    let second: String = a.chat_cache.doc.rows[1]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert_eq!(second, " ●", "生成中脉冲标记让位到 spinner 之后仍在正文前");

    a.is_generating = false;
    a.sync_chat_cache(width);
    let first: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert_eq!(
        first, "正在输出",
        "生成结束后直接从正文开始，不再多出一行空行"
    );
}

#[test]
fn live_status_meta_shows_elapsed_tokens_and_phase() {
    let mut a = app();
    let width = render::chat_area_width(80, a.side_panel);
    a.is_generating = true;
    a.status = AppStatus::Generating;
    a.turn_started_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(125));
    a.turn_prompt_tokens = 12_300;
    a.turn_completion_tokens = 856;
    a.current_thinking = "再想想".to_string();
    a.sync_chat_cache(width);

    let first: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    // 输出 token 在流式期间是「已回报 usage + 缓冲区估算」，所以只断言前缀与阶段。
    assert!(
        first.starts_with(" 🧠 思考中  ⠋ (2m 05s · ↑12.3k ↓"),
        "括号段应含耗时与输入/输出 token，实际: {first:?}"
    );
    assert!(
        first.ends_with("· 深度思考中)"),
        "只有思考内容时阶段提示应为「深度思考中」，实际: {first:?}"
    );

    // 无缓冲内容 → 阶段回落为「推理中」；token 未回报时整段省略
    a.current_thinking.clear();
    a.turn_prompt_tokens = 0;
    a.turn_completion_tokens = 0;
    a.sync_chat_cache(width);
    let first: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert_eq!(first, " 🧠 思考中  ⠋ (2m 05s · 推理中)");
}

/// 工具/命令执行与等待确认、等待子代理时，实时状态行徽标必须如实反映阶段，
/// 不得继续显示「思考中」（用户反馈：等待命令执行时显示思考中有误导）。
#[test]
fn live_status_badge_reflects_tool_and_waiting_phases() {
    let row_for = |status: AppStatus, tool_name: Option<&str>, inflight: bool| -> String {
        let mut a = app();
        let width = render::chat_area_width(80, a.side_panel);
        a.is_generating = true;
        a.status = status;
        a.turn_started_at = Some(std::time::Instant::now());
        if let Some(name) = tool_name {
            let mut tc = card("c-tool", 0);
            tc.name = name.to_string();
            a.tool_calls.push(tc);
        }
        if inflight {
            a.async_inflight.push("c-tool".to_string());
        }
        a.sync_chat_cache(width);
        a.chat_cache.doc.rows[0]
            .spans
            .iter()
            .map(|s| s.text.as_ref())
            .collect()
    };

    // 普通工具执行
    let row = row_for(AppStatus::ToolCalling, Some("read_file"), false);
    assert!(row.contains("工具执行中"), "工具执行徽标: {row:?}");
    assert!(row.contains("执行工具中"), "括号段阶段: {row:?}");
    assert!(!row.contains("思考中"), "工具执行不得显示思考中: {row:?}");

    // run_command 命令执行：徽标与括号段都点名命令
    let row = row_for(AppStatus::ToolCalling, Some("run_command"), false);
    assert!(row.contains("命令执行中"), "命令执行徽标: {row:?}");
    assert!(row.contains("执行命令中"), "括号段命令阶段: {row:?}");
    assert!(!row.contains("思考中"), "命令执行不得显示思考中: {row:?}");

    // 等待审批
    let row = row_for(AppStatus::AwaitingApproval, Some("run_command"), false);
    assert!(row.contains("等待审批"), "等待审批徽标: {row:?}");
    assert!(row.contains("等待确认"), "等待审批阶段: {row:?}");
    assert!(!row.contains("思考中"), "等待审批不得显示思考中: {row:?}");

    // 等待子代理返回
    let row = row_for(AppStatus::WaitingAsync, Some("run_command"), true);
    assert!(row.contains("等待子代理"), "等待子代理徽标: {row:?}");
    assert!(!row.contains("思考中"), "等待子代理不得显示思考中: {row:?}");
}

/// 空闲态手动 `/compact` 在途：对话区必须出现「压缩上下文中」状态行 + spinner，
/// 收口（compact_inflight=false）后状态行消失；帧号变化必须让缓存键变化，
/// 否则 spinner 静止不动（动画播放不出来的根因之一）。
#[test]
fn compact_inflight_shows_animated_status_row_until_done() {
    let mut a = app();
    let width = render::chat_area_width(80, a.side_panel);
    a.is_generating = false;
    a.compact_inflight = true;
    a.sync_chat_cache(width);

    let first: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert!(
        first.contains("压缩上下文中"),
        "压缩在途必须有压缩状态行，实际: {first:?}"
    );
    assert!(first.contains('⠋'), "压缩状态行必须带 spinner: {first:?}");
    assert!(
        first.contains("模型摘要压缩中"),
        "括号段应报告压缩阶段而非旧轮次耗时: {first:?}"
    );
    assert!(!first.contains("思考中"), "压缩不得显示思考中: {first:?}");

    // 帧号推进 → 缓存键必须变化（否则动画帧被脏标记判定「无变化」而冻结）
    let key0 = a.chat_cache_key(width);
    a.animation_frame = a.animation_frame.wrapping_add(1);
    let key1 = a.chat_cache_key(width);
    assert_ne!(key0, key1, "压缩在途时帧号变化必须触发重建");
    a.sync_chat_cache(width);
    let next: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert!(next.contains('⠙'), "spinner 应随帧号推进: {next:?}");

    // 收口后状态行消失
    a.compact_inflight = false;
    a.sync_chat_cache(width);
    let all: String = a
        .chat_cache
        .doc
        .rows
        .iter()
        .flat_map(|r| r.spans.iter().map(|s| s.text.as_ref()))
        .collect();
    assert!(
        !all.contains("压缩上下文中"),
        "压缩收口后状态行必须消失: {all:?}"
    );
}

/// 轮内自动压缩（`is_generating = true`）同样必须走动画状态行：
/// 徽标改报「压缩上下文中」，帧号推进 → 缓存键变化 → 下一帧 spinner 前进。
///
/// 2026-12-21 用户反馈「正在压缩上下文...还是静止的」：旧实现只把这条
/// Warning 落成静态 `[系统]` 行，轮内压缩从未进入状态行，自然没有动效。
#[test]
fn mid_turn_compaction_shows_animated_status_row() {
    let mut a = app();
    let width = render::chat_area_width(80, a.side_panel);
    a.is_generating = true;
    a.compaction_inflight = true;
    a.sync_chat_cache(width);

    let first: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert!(
        first.contains("压缩上下文中"),
        "轮内压缩必须改报压缩状态，而不是「思考中」: {first:?}"
    );
    assert!(first.contains('⠋'), "压缩状态行必须带 spinner: {first:?}");
    assert!(
        !first.contains("思考中"),
        "压缩期间不得显示思考中: {first:?}"
    );

    let key0 = a.chat_cache_key(width);
    a.animation_frame = a.animation_frame.wrapping_add(1);
    assert_ne!(
        key0,
        a.chat_cache_key(width),
        "压缩在途时帧号变化必须触发重建"
    );
    a.sync_chat_cache(width);
    let next: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert!(next.contains('⠙'), "spinner 应随帧号推进: {next:?}");
}

/// 回归：一轮内工具调用后 status 停在 ToolCalling，下一次推理开始必须复位为 Generating，
/// 否则实时状态行/底栏会一直误报「工具执行中」，直到本轮结束才恢复。
#[test]
fn inference_started_resets_stale_tool_calling_status() {
    let mut a = app();
    a.status = AppStatus::ToolCalling;
    a.handle_app_event(AppEvent::InferenceStarted);
    assert_eq!(
        a.status,
        AppStatus::Generating,
        "工具调用后再次推理应复位为 Generating，不得停留在 ToolCalling"
    );
}

/// 输入缓存命中率：实时状态行与结束摘要行同口径（缓存读 / 计费输入）；
/// provider 未上报缓存时整段省略，不画 0% 误导用户。
#[test]
fn live_status_and_summary_show_cache_hit_rate() {
    let mut a = app();
    let width = render::chat_area_width(80, a.side_panel);
    a.is_generating = true;
    a.status = AppStatus::Generating;
    a.turn_prompt_tokens = 10_000;
    a.turn_completion_tokens = 500;
    a.turn_cache_read_tokens = 4_200;
    a.sync_chat_cache(width);
    let first: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert!(
        first.contains("缓存42%"),
        "实时状态行应显示缓存命中率，实际: {first:?}"
    );

    // 无缓存信号：整段省略（动画帧推进缓存键，模拟真实 tick）
    a.turn_cache_read_tokens = 0;
    a.animation_frame = a.animation_frame.wrapping_add(1);
    a.sync_chat_cache(width);
    let first: String = a.chat_cache.doc.rows[0]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert!(
        !first.contains("缓存"),
        "未上报缓存时不得画 0% 命中，实际: {first:?}"
    );

    // 结束摘要行：同一口径
    a.is_generating = false;
    a.turn_summary = Some(TurnSummary {
        elapsed: std::time::Duration::from_secs(5),
        prompt_tokens: 10_000,
        completion_tokens: 500,
        cache_read_tokens: 4_200,
        label: "已完成",
        ok: true,
        tool_calls: 0,
        tool_failures: 0,
        files_changed: 0,
        lines_added: 0,
        lines_removed: 0,
        task_done: 0,
        task_total: 0,
    });
    a.sync_chat_cache(width);
    let last: String = a.chat_cache.doc.rows[a.chat_cache.doc.rows.len() - 1]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert!(
        last.contains("缓存命中 42%"),
        "结束摘要行应显示缓存命中率，实际: {last:?}"
    );
}

/// Token 监控面板的缓存行：读/写与命中率可见；未上报缓存时不画。
#[test]
fn token_panel_shows_cache_hit_and_hides_without_signal() {
    let mut a = app();
    a.side_panel = SidePanel::Token;
    a.total_prompt_tokens = 10_000;
    a.total_completion_tokens = 500;

    let (lines, _) = render(&mut a, 120, 30);
    let all = squeezed_lines(&lines);
    assert!(
        !all.contains("缓存:"),
        "未上报缓存时 Token 面板不得画 0% 命中: {all}"
    );

    a.total_cache_read_tokens = 9_000;
    a.total_cache_creation_tokens = 1_000;
    let (lines, _) = render(&mut a, 120, 30);
    let all = squeezed_lines(&lines);
    assert!(
        all.contains("缓存:读9.0k(90%)写1.0k"),
        "Token 面板应显示缓存读/写与命中率，实际: {all}"
    );
}

#[test]
fn completed_turn_shows_frozen_summary_row() {
    let mut a = app();
    let width = render::chat_area_width(80, a.side_panel);
    a.messages.push(ChatMessage::assistant("答案"));
    a.turn_summary = Some(TurnSummary {
        elapsed: std::time::Duration::from_secs(125),
        prompt_tokens: 12_300,
        completion_tokens: 856,
        cache_read_tokens: 0,
        label: "已完成",
        ok: true,
        tool_calls: 0,
        tool_failures: 0,
        files_changed: 0,
        lines_added: 0,
        lines_removed: 0,
        task_done: 0,
        task_total: 0,
    });
    a.sync_chat_cache(width);

    let last: String = a.chat_cache.doc.rows[a.chat_cache.doc.rows.len() - 1]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert_eq!(last, " 已完成 (2m 05s · ↑12.3k ↓856)");

    // 新一轮开始前摘要清空，不再残留上一轮的定格行
    a.turn_summary = None;
    a.sync_chat_cache(width);
    let last: String = a.chat_cache.doc.rows[a.chat_cache.doc.rows.len() - 1]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    assert_ne!(last, " 已完成 (2m 05s · ↑12.3k ↓856)");
}

/// 「完成总结不全面」的回归：主行之外再给一行「本轮做了什么」，
/// 工具调用/失败、改动文件数与增删行数、待办进度全部可见。
#[test]
fn completed_turn_summary_detail_lists_tools_files_and_todos() {
    let mut a = app();
    let width = render::chat_area_width(80, a.side_panel);
    a.messages.push(ChatMessage::assistant("答案"));
    a.turn_summary = Some(TurnSummary {
        elapsed: std::time::Duration::from_secs(5),
        prompt_tokens: 1000,
        completion_tokens: 200,
        cache_read_tokens: 0,
        label: "已完成",
        ok: true,
        tool_calls: 5,
        tool_failures: 1,
        files_changed: 2,
        lines_added: 120,
        lines_removed: 45,
        task_done: 3,
        task_total: 4,
    });
    a.sync_chat_cache(width);

    let rows: Vec<String> = a
        .chat_cache
        .doc
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect())
        .collect();
    let n = rows.len();
    assert_eq!(rows[n - 2], " 已完成 (5s · ↑1.0k ↓200)", "主行保持不变");
    assert_eq!(
        rows[n - 1],
        "    5 次工具调用（1 次失败） · 改动 2 个文件（+120 -45） · 待办 3/4 步",
        "明细行要覆盖工具/文件（含增删行数）/待办三类信息"
    );
}

#[test]
fn format_elapsed_and_tokens_k() {
    use super::chat_doc::{format_elapsed, format_tokens_k};
    let secs = std::time::Duration::from_secs;
    assert_eq!(format_elapsed(secs(43)), "43s");
    assert_eq!(format_elapsed(secs(125)), "2m 05s");
    assert_eq!(format_elapsed(secs(2 * 3600 + 33 * 60 + 43)), "2h 33m 43s");

    assert_eq!(format_tokens_k(856), "856");
    assert_eq!(format_tokens_k(999), "999");
    assert_eq!(format_tokens_k(1_000), "1.0k");
    assert_eq!(format_tokens_k(12_345), "12.3k");
    assert_eq!(format_tokens_k(99_949), "99.9k");
    assert_eq!(format_tokens_k(123_456), "123k");
}

#[test]
fn cjk_glyphs_occupy_two_columns() {
    // 对照法：同样 10 个字符，CJK 版的物理占宽必须是 ASCII 版的约两倍。
    // 允许 1 列行尾续格误差（行尾宽字符的续格 cell 被空白 trim 掉）。
    let measure = |text: &str| {
        let mut a = app();
        a.messages.push(ChatMessage::user(text.to_string()));
        let (lines, _) = render(&mut a, 40, 20);
        let needle = squeezed(text);
        let row = lines
            .iter()
            .find(|l| squeezed(l).contains(&needle))
            .expect("消息行应可见");
        // 用户正文靠右显示，行首补的空白不算内容宽度
        physical_width(row.trim_start())
    };
    let ascii = measure("0123456789");
    let cjk = measure("一二三四五六七八九十");
    assert!(
        cjk >= ascii * 2 - 1,
        "10 个汉字应占约 2×{ascii} 列，实际 {cjk}——宽度口径错成字符数了"
    );
    assert!(cjk <= ascii * 2, "上限仍应成立: {cjk}");
}

#[test]
fn long_unbroken_line_wraps_without_losing_characters() {
    let mut a = app();
    let text = format!("https://example.com/{}", "a".repeat(160));
    a.messages.push(ChatMessage::user(text.clone()));

    let (lines, _) = render(&mut a, 40, 20);
    assert_fits(&lines, 40, "超长无空格行");
    assert!(
        squeezed(&lines.join("")).contains(&text),
        "长 URL 折行不得丢字符（无处断词只能按宽度硬折）"
    );
}

// ── 审批条：条高随内容走（§9.7/§9.8 两次踩坑的回归钉 + v1.0.533 长命令回归）──
//
// §9.28 起键提示行是五键（y/a/c/s/p/n），80 列下键行会折行——不变量从
// 「四键同一行」改为「键元完整可见」：折行按段原子换行（`approval_keys_lines`），
// `[n]/Esc` 这类键元不许被拆到两行，动态条高保证折出去的行仍然全部可见。
// 布局与渲染共用同一份内容构造（`approval_bar_content`）：参数/键行折行
// 全部计入条高，窄终端下键行折成两行也不再被裁掉（旧固定条高的已知边界已消除）。

#[test]
fn approval_bar_keeps_every_key_hint_visible_with_path_target() {
    let mut a = app();
    a.pending_approval = Some(pending_with_all_options());

    let (lines, _) = render(&mut a, 80, 24);
    let all = squeezed(&lines.join(""));
    // 五键全部完整可见：折行是段原子的，键元不许被拆断或被条高裁掉
    for token in ["[y]", "[a]", "[c]", "[s]", "[p]", "[n]"] {
        assert!(
            all.contains(token),
            "键元 {token} 必须完整可见（拆断/裁掉等于按键不存在）: {all}"
        );
    }
    assert!(all.contains("拒绝"), "最后的拒绝键不得丢失: {all}");
    assert!(
        lines.iter().any(|l| squeezed(l).contains("受保护文件")),
        "可放行路径那一行必须可见（多出的就是它）"
    );
    assert!(
        lines.iter().any(|l| squeezed(l).contains("命令级授权")),
        "[c] 的授权范围应单独成行（亮键必须亮范围）"
    );
}

#[test]
fn approval_bar_shows_command_level_allow_option() {
    let mut a = app();
    a.pending_approval = Some(pending_with_all_options());
    let (lines, _) = render(&mut a, 100, 24);
    let joined: String = lines
        .iter()
        .map(|l| l.as_str())
        .collect::<Vec<_>>()
        .join("");
    assert!(joined.contains("[c]"), "specifier 档应亮键: {joined}");
    // 规则原文是 ASCII（无宽字符填充），按行定位；中文标签走 squeezed
    assert!(
        lines
            .iter()
            .any(|l| l.contains("run_command(cargo test --workspace)")
                && squeezed(l).contains("命令级授权")),
        "授权范围（规则原文）应单独成行: {lines:?}"
    );
    assert!(joined.contains("[s]"), "工具名级宽授权仍在: {joined}");
}

#[test]
fn approval_bar_hides_command_level_allow_without_command_target() {
    let mut a = app();
    let mut pending = pending_with_all_options();
    pending.command_target = None;
    a.pending_approval = Some(pending);
    let (lines, _) = render(&mut a, 100, 24);
    let joined: String = lines
        .iter()
        .map(|l| l.as_str())
        .collect::<Vec<_>>()
        .join("");
    assert!(!joined.contains("[c]"), "非命令工具不应亮 [c]: {joined}");
}

#[test]
fn approval_bar_deny_only_still_fits_at_80_columns() {
    let mut a = app();
    let mut pending = pending_with_all_options();
    // 安全门拦下的调用只剩拒绝档：can_grant/can_persist_allow/path 全关
    pending.can_grant = false;
    pending.can_persist_allow = false;
    pending.path_target = None;
    a.pending_approval = Some(pending);

    // 原因行是所有行里最长的候选（clip 120 字符），80 列下也应完整
    let (lines, _) = render(&mut a, 80, 24);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("拒绝")),
        "只剩拒绝档时提示必须完整可见: {lines:?}"
    );
}

// ── 长命令（内联 py 代码）：v1.0.533 实测回归钉 ──
//
// run_command 执行 py 代码时参数是几百字符的长命令：旧固定 6 行条高下，
// 参数折 2+ 行把最底下的按键提示挤出屏幕，用户只看到「等待审批」却找不到
// 任何可批准的按键。现在参数按行折入条高、命令原文替代原始 JSON 串。

fn pending_with_long_python() -> PendingApproval {
    PendingApproval {
        tool: "run_command".to_string(),
        args: concat!(
            r#"{"command":"python -c \"import sys\n"#,
            r#"for i in range(10):\n"#,
            r#"    print('第', i, '行输出内容比较长会折行')\n"#,
            r#"print('done')\""}"#
        )
        .to_string(),
        reason: "工具 'run_command' 按权限规则需要你确认后执行".to_string(),
        path_target: None,
        can_persist_allow: true,
        can_grant: true,
        command_target: None,
        respond: None,
    }
}

#[test]
fn approval_bar_long_command_shows_key_hints_and_decoded_command() {
    let mut a = app();
    a.pending_approval = Some(pending_with_long_python());

    let (lines, _) = render(&mut a, 80, 24);
    let key_line = lines
        .iter()
        .find(|l| l.contains("[y] "))
        .expect("长命令下按键提示行必须可见（被裁掉就是本测试要钉的回归）");
    let flat = squeezed(key_line);
    assert!(
        flat.contains("拒绝"),
        "拒绝键不得被长参数挤出屏幕: {key_line:?}"
    );
    // 参数显示 command 解码后的原文（多行），不再是转义过的原始 JSON 串
    //（squeezed 会去掉空白，宽字符后还有 TestBackend 的续格空格）
    let all = squeezed(&lines.join(""));
    assert!(
        all.contains("python-c") && all.contains("importsys"),
        "参数应显示 command 原文: {all}"
    );
    assert!(
        !all.contains("{\"command\""),
        "不应再显示原始 JSON 串（py 代码全是转义引号没法读）: {all}"
    );
}

#[test]
fn approval_bar_oversized_args_truncate_but_keep_keys_visible() {
    let mut a = app();
    let mut pending = pending_with_long_python();
    // 解码后 13 行的命令，超出 5 行上限：必须截断并保住按键行
    let code: Vec<String> = (0..12).map(|i| format!("print({i})")).collect();
    pending.args = format!(r#"{{"command":"python script.py\n{}"}}"#, code.join("\\n"));
    a.pending_approval = Some(pending);

    let (lines, _) = render(&mut a, 80, 24);
    let all = squeezed(&lines.join(""));
    assert!(
        all.contains("已截断"),
        "超限参数应有截断标记，用户得知道下面还有: {lines:?}"
    );
    assert!(
        all.contains("[y]") && all.contains("拒绝"),
        "截断后按键行（含拒绝键）仍必须可见: {lines:?}"
    );
}

#[test]
fn approval_bar_keys_stay_visible_on_narrow_terminal() {
    let mut a = app();
    a.pending_approval = Some(pending_with_all_options());

    // 40 列下五键行必然折行：折行要计入条高，且按段原子换行——
    // [n]/Esc 不许在词元中间拆断，拒绝键不能丢
    let (lines, _) = render(&mut a, 40, 24);
    let all = squeezed(&lines.join(""));
    assert!(
        all.contains("[n]") && all.contains("拒绝"),
        "窄终端下键行折行后拒绝键必须仍可见（动态条高）: {lines:?}"
    );
}

// ── 工具卡片 ──

#[test]
fn expanded_card_long_result_wraps_without_losing_characters() {
    let mut a = app();
    a.messages.push(ChatMessage::user("跑一下"));
    a.messages.push(ChatMessage::assistant("执行完毕"));
    let mut c = card("t1:0", 1);
    c.completed = true;
    c.success = true;
    c.result_full = "结".repeat(50); // 100 显示列，超出 40 宽面板
    a.tool_calls.push(c);
    a.expanded_cards.insert("t1:0".to_string());

    let (lines, _) = render(&mut a, 40, 20);
    assert_fits(&lines, 40, "卡片展开长结果");
    assert!(
        squeezed(&lines.join("")).contains(&"结".repeat(50)),
        "展开态的长结果折行不得丢字（RESULT_CLIP 是 2000 字符，50 字不该触发截断）"
    );
}

#[test]
fn ansi_escapes_in_tool_results_keep_text_visible() {
    let mut a = app();
    a.messages.push(ChatMessage::user("跑测试"));
    a.messages.push(ChatMessage::assistant("结果如下"));
    let mut c = card("t1:0", 1);
    c.completed = true;
    c.success = true;
    // 命令输出常夹 ANSI 颜色码；当前渲染不解析也不剥离转义序列
    //（富内容范围），但绝不能因此丢掉或炸掉正文——转义序列会原样进
    // buffer（占物理列），正文必须仍可见
    c.result_full = "\x1b[31m失败：2 个用例\x1b[0m".to_string();
    a.tool_calls.push(c);
    a.expanded_cards.insert("t1:0".to_string());

    let (lines, _) = render(&mut a, 60, 20);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("失败：2个用例")),
        "转义序列夹着的正文必须可见: {lines:?}"
    );
}

#[test]
fn ansi_in_message_content_is_stripped_not_drawn() {
    let mut a = app();
    // 用户消息正文夹 ANSI 颜色码 + 清屏序列：渲染应剥离，不留控制字符
    a.messages
        .push(ChatMessage::user("\x1b[2J\x1b[32m带色正文\x1b[0m"));
    let (lines, _) = render(&mut a, 40, 12);
    let text = squeezed(&lines.join(""));
    assert!(text.contains("带色正文"), "正文应可见: {lines:?}");
    assert!(!text.contains('\x1b'), "不该画出 ESC 控制字符: {lines:?}");
}

#[test]
fn queued_messages_are_visible_in_the_transcript() {
    let mut a = app();
    a.messages.push(ChatMessage::user("当前这轮"));
    a.queue_push("排队的第一件事".to_string());
    a.queue_push("排队的第二件事".to_string());

    let (lines, _) = render(&mut a, 50, 14);
    let text = squeezed(&lines.join(""));
    assert!(text.contains("排队"), "排队消息应可见: {lines:?}");
    assert!(text.contains("第一件事"), "{lines:?}");
    assert!(text.contains("第二件事"), "{lines:?}");
}

#[test]
fn emoji_and_wide_chars_wrap_without_overflow() {
    let mut a = app();
    // emoji + CJK 混排 + 超长无空格串：折行不 panic、不丢字
    a.messages
        .push(ChatMessage::user("🎯🎯🎯 中文测试 ".repeat(10)));
    let (lines, _) = render(&mut a, 30, 20);
    assert!(!lines.is_empty());
    // 每行显示宽度不超过面板宽（CJK/emoji 占双列）
    for l in &lines {
        assert!(
            physical_width(l) <= 30,
            "行超宽: {:?} ({})",
            l,
            physical_width(l)
        );
    }
}

#[test]
fn tab_chars_do_not_break_wrapping() {
    let mut a = app();
    a.messages
        .push(ChatMessage::user("列1\t列2\t列3 一些正文 ".repeat(6)));
    let (lines, _) = render(&mut a, 30, 16);
    assert!(!lines.is_empty());
    for l in &lines {
        assert!(physical_width(l) <= 30, "Tab 行超宽: {:?}", l);
    }
}

#[test]
fn theme_light_dark_changes_assistant_text_color() {
    // 按主题取助手正文 cell 的前景色：深色 White，浅色 Black
    let fg_for = |theme: theme::Theme| -> Option<Color> {
        let mut a = app();
        a.messages.push(ChatMessage::assistant("正文"));
        a.theme = theme;
        a.sync_chat_cache(render::chat_area_width(40, a.side_panel));
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal
            .draw(|f| {
                render::ui(f, &a);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        for y in 0..12 {
            for x in 0..40 {
                if buf[(x, y)].symbol() == "正" {
                    return Some(buf[(x, y)].fg);
                }
            }
        }
        None
    };

    assert_eq!(fg_for(theme::Theme::dark()), Some(Color::White));
    // 浅色主题的正文是调色板里的深色（不是浅色终端假设下的 Black 字面量）
    assert_eq!(
        fg_for(theme::Theme::light()),
        Some(theme::Theme::light().assistant)
    );
}

/// 2026-11-16 回归：浅色主题必须自带浅色画布，并把为深底写死的白字/深 diff
/// 底集中压深/提亮——否则深色终端上「黑字+深底」完全看不清（用户实测）。
#[test]
fn light_theme_paints_light_canvas_and_rescues_dark_palette() {
    let mut a = app();
    a.theme = theme::Theme::light();
    a.messages.push(ChatMessage::assistant("正文"));
    a.sync_chat_cache(render::chat_area_width(60, a.side_panel));

    // 断言**绘制缓冲**本身（不是 TestBackend）：ratatui 的 diff 会跳过
    // 双宽字符的第二个半边，后端缓冲里那格仍是初始 Reset，但真实终端由
    // 宽字形覆盖，不代表画布没铺底。
    let mut drawn: Vec<ratatui::buffer::Cell> = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
    terminal
        .draw(|f| {
            render::ui(f, &a);
            drawn = f.buffer_mut().content.clone();
        })
        .unwrap();
    let light_bg = theme::Theme::light().bg.expect("浅色主题必须自带背景");

    // 1) 整块画布都有底：不能有任何格子退回终端默认底（深色窟窿）
    assert!(
        drawn.iter().any(|c| c.bg == light_bg),
        "浅色主题应铺出自己的浅色背景"
    );
    for cell in &drawn {
        assert_ne!(
            cell.bg,
            Color::Reset,
            "浅色模式不该留下未铺底/被 Reset 打洞的画布: {:?}",
            cell.symbol()
        );
        // 2) 深底专用的颜色字面量必须已被映射掉
        assert_ne!(
            cell.fg,
            Color::White,
            "浅色模式不该残留白字: {:?}",
            cell.symbol()
        );
        assert_ne!(
            cell.bg,
            super::render_card::ADDED_BG,
            "深绿 diff 底必须提亮"
        );
        assert_ne!(
            cell.bg,
            super::render_card::REMOVED_BG,
            "深红 diff 底必须提亮"
        );
    }
}

#[test]
fn selection_highlight_shows_in_chat_area() {
    use super::selection::{SelPos, Selection};
    let mut a = app();
    a.messages.push(ChatMessage::user("hello world"));
    a.sync_chat_cache(render::chat_area_width(40, a.side_panel));
    // 选中正文行的 "hello"：用户正文靠右，行号与列偏移都从缓存里取，
    // 不写死（写死就等于把布局钉在「第一行、从第 0 列起」）
    let row = a
        .chat_cache
        .doc
        .rows
        .iter()
        .position(|r| {
            r.spans
                .iter()
                .any(|s| s.text.as_ref().contains("hello world"))
        })
        .expect("正文行在缓存里");
    let text: String = a.chat_cache.doc.rows[row]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    let col = text.find("hello").unwrap_or(0);
    a.selection = Some(Selection::new(
        SelPos { row, col },
        SelPos { row, col: col + 4 },
    ));

    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    terminal
        .draw(|f| {
            render::ui(f, &a);
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    let mut highlighted = 0;
    for y in 0..12 {
        for x in 0..40 {
            if buf[(x, y)].symbol() == "h" && buf[(x, y)].bg == Color::DarkGray {
                highlighted += 1;
                assert_eq!(
                    buf[(x, y)].fg,
                    super::selection::SELECTION_FG,
                    "选中的 h 必须用高对比前景（原文是用户绿，不能被银灰底吞掉）"
                );
            }
        }
    }
    assert!(highlighted > 0, "选中字符应有高亮背景");
}

#[test]
fn components_render_standalone() {
    use super::component::Component;
    use super::render::StatusBar;
    let a = app();
    // 单组件可脱离 ui() 独立渲染到 TestBackend（组件化收益：可单独测/组合）
    let mut terminal = Terminal::new(TestBackend::new(40, 3)).unwrap();
    terminal
        .draw(|f| {
            StatusBar.render(
                f,
                Rect {
                    x: 0,
                    y: 0,
                    width: 40,
                    height: 1,
                },
                &a,
            );
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    let row0: String = (0..40).map(|x| buf[(x, 0)].symbol()).collect();
    // 40 列是极窄屏：状态栏按优先级丢掉品牌/模型/版本，先保「状态 + 权限」——
    // 这正是合并后要守住的行为（用户首先要知道当前在干什么、放行级别是什么）。
    assert!(
        row0.contains("就 绪") || row0.contains("就绪"),
        "窄屏仍报状态: {row0}"
    );
    assert!(row0.contains("RECOMMENDED"), "窄屏仍报权限: {row0}");
    assert!(!row0.contains("SinoCode"), "极窄屏先丢品牌: {row0}");
}

#[test]
fn status_bar_keeps_brand_when_width_allows() {
    // 宽屏不应丢品牌/模型/项目/分支——丢弃只在超预算时发生。
    let mut a = app();
    a.project_dir = std::path::PathBuf::from("/work/demo-proj");
    a.git_branch = Some("main".to_string());
    let bar = status_bar_drawn(&a, 200);
    assert!(bar.contains("SinoCode"), "{bar}");
    assert!(bar.contains("fake-model"), "{bar}");
    assert!(bar.contains("demo-proj"), "项目名应可见: {bar}");
    // 用户要求状态栏不再显示 git 分支：`git_branch` 字段仍保留（系统提示等其它
    // 路径仍用），但状态栏渲染层已不再输出 `⎇branch` 段。
    assert!(!bar.contains("⎇"), "分支不该出现在状态栏: {bar}");
    assert!(!bar.contains("main"), "分支名不该出现在状态栏: {bar}");
}

#[test]
fn status_bar_drops_decor_before_context_on_medium_width() {
    // 100 列（常见终端）：项目是提问上下文，必须还在；让位的是版本号
    // 与两个切换键提示（都能在 /hotkeys 查到）。
    let mut a = app();
    a.project_dir = std::path::PathBuf::from("/work/demo-proj");
    a.git_branch = Some("main".to_string());
    let bar_spaces = status_bar_drawn_with_spaces(&a, 100);
    assert!(
        bar_spaces.contains("demo-proj"),
        "100 列应保住项目名: {bar_spaces}"
    );
    // 分支已按用户要求从状态栏移除：即使设置 git_branch 也不该出现 `⎇main`。
    assert!(
        !bar_spaces.contains("⎇main"),
        "分支不该出现在状态栏: {bar_spaces}"
    );
    assert!(bar_spaces.contains("就绪"), "状态永不让位: {bar_spaces}");
    assert!(
        bar_spaces.contains("RECOMMENDED Shift+Tab切换"),
        "权限永不让位: {bar_spaces}"
    );
    // 键位表入口已移到输入框占位提示，不再占状态栏。
    assert!(
        !bar_spaces.contains("/hotkeys"),
        "键位入口不该再出现在状态栏: {bar_spaces}"
    );
}

#[test]
fn status_bar_survives_extreme_narrow_width() {
    // 状态栏是固定 1 行；极窄（20 列）也必须只丢内容、不折行、不越界 panic，
    // 且最后仍能画出状态与权限（丢弃按优先级，最后才动这两格）。
    use super::component::Component;
    use super::render::StatusBar;
    let a = app();
    for width in [8u16, 12, 20, 33] {
        let mut terminal = Terminal::new(TestBackend::new(width, 2)).unwrap();
        terminal
            .draw(|f| StatusBar.render(f, Rect::new(0, 0, width, 1), &a))
            .unwrap();
        let buf = terminal.backend().buffer();
        // 第二行必须保持空白：折行会把输入框顶出屏幕，这里锁死「只有一行」
        for x in 0..width {
            assert_eq!(
                buf[(x, 1)].symbol(),
                " ",
                "{width} 列下状态栏不应折到第二行（x={x}）"
            );
        }
        // 最右列不许被写满到溢出：宽字符续格可能占住最后 1 列，只查不 panic
        let _ = buf[(width - 1, 0)].symbol();
    }
}

#[test]
fn status_cell_is_rightmost_and_survives_narrow_width() {
    let mut a = app();
    a.status = AppStatus::Idle;
    let wide = status_bar_drawn(&a, 160);
    assert!(wide.ends_with("就绪"), "状态段应在最右侧: {wide}");
    assert!(
        !wide.contains("/hotkeys"),
        "键位入口已移入输入框，不再在状态栏: {wide}"
    );

    // 用户要求「就续（就绪）移动最右侧」：窄屏也不能把状态段挤掉。
    let narrow = status_bar_drawn(&a, 40);
    assert!(narrow.ends_with("就绪"), "窄屏仍须保住状态段: {narrow}");
    a.status = AppStatus::AwaitingApproval;
    let waiting = status_bar_drawn(&a, 40);
    assert!(
        waiting.ends_with("等待审批..."),
        "等待审批时状态段必须可见: {waiting}"
    );
}

/// 底栏瞬时提示到期清除后，渲染结果必须逐字回到原状态栏文字。
#[test]
fn status_bar_flash_restores_after_expiry() {
    let mut a = app();
    a.status = AppStatus::Idle;
    let baseline = status_bar_drawn(&a, 160);

    a.set_status_flash("已插话：将在下一个安全点注入当前任务");
    let flashing = status_bar_drawn(&a, 160);
    assert!(
        flashing.contains("已插话"),
        "提示应整行替换底栏: {flashing}"
    );
    assert_ne!(flashing, baseline);

    let deadline = a.status_flash_expires_at.expect("定时提示必须记录到期时刻");
    assert!(
        deadline - std::time::Instant::now() <= std::time::Duration::from_secs(10),
        "定时提示最长存在 10 秒"
    );
    // 未到期前不清除，状态栏仍显示提示
    assert!(!a.expire_status_flash(deadline - std::time::Duration::from_millis(1)));
    assert_eq!(status_bar_drawn(&a, 160), flashing);
    // 到期即清除，渲染结果逐字恢复原状态栏文字
    assert!(a.expire_status_flash(deadline));
    let restored = status_bar_drawn(&a, 160);
    assert_eq!(restored, baseline, "到期后底栏应恢复原状态栏文字");
}

/// 用户要求（2026-12-01）：新版本安装提醒的显示优先级高于品牌显示。
/// 这里用真实渲染缓冲锁住丢弃顺序：100 列先丢品牌，安装提醒始终保留到状态段之前。
/// 键位表入口已移入输入框占位提示，不在状态栏参与丢弃。
#[test]
fn status_bar_update_notice_outranks_brand() {
    let mut a = app();
    a.update_notice = Some("9.9.9".to_string());

    // 80 列：品牌（优先级 6）先让位，安装提醒保留。
    let medium = status_bar_drawn(&a, 80);
    assert!(medium.contains("新版本"), "安装提醒应保留: {medium}");
    assert!(!medium.contains("SinoCode"), "品牌应最先让位: {medium}");
    assert!(medium.ends_with("就绪"), "状态段最右且不让位: {medium}");

    // 44 列：品牌已丢，安装提醒仍保留到状态段之前。
    let narrow = status_bar_drawn(&a, 44);
    assert!(narrow.contains("新版本"), "窄屏仍须保留安装提醒: {narrow}");
    assert!(
        !narrow.contains("/hotkeys"),
        "键位入口不该再出现在状态栏: {narrow}"
    );
    assert!(narrow.ends_with("就绪"), "状态段仍最右: {narrow}");

    // 「已装·重启可应用」与「可用」共用同一个提醒格，优先级同样生效。
    a.update_notice = None;
    a.update_installed = Some("9.9.9".to_string());
    let installed = status_bar_drawn(&a, 44);
    assert!(
        installed.contains("已装"),
        "已装提醒也应高优先级保留: {installed}"
    );
    assert!(
        !installed.contains("/hotkeys"),
        "已装提醒下键位入口也不在状态栏: {installed}"
    );
}

#[test]
fn status_bar_right_segment_is_flush_right() {
    // 右段（更新提醒 + 状态段）贴最右缘：合并前底栏就是这个口径（更新提示固定在右端）。
    let a = app();
    let width: u16 = 160;
    let bar = status_bar_drawn(&a, width);
    // 状态段（就绪）已按用户要求移到最右侧；键位入口已移入输入框，不再在状态段左侧。
    assert!(
        bar.ends_with("就绪"),
        "状态段应贴右缘、不被 padding 截断: {bar}"
    );
    assert!(
        !bar.contains("/hotkeys"),
        "键位入口不该再出现在状态栏: {bar}"
    );
    // 左段与右段之间必须留有填充空白（不是所有内容挤在一起）
    let raw = {
        use super::component::Component;
        use super::render::StatusBar;
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|f| StatusBar.render(f, Rect::new(0, 0, width, 1), &a))
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..width).map(|x| buf[(x, 0)].symbol()).collect::<String>()
    };
    assert!(
        raw.contains("     "),
        "左右两段之间应有成片空白填充: {raw:?}"
    );
    // 状态栏刻意留 1 列空白再贴右缘（不让右段压死在最后一列），所以整行
    // 内容宽度必落满 [width-2, width](末尾宽字符续格可能被 trim 掉 1 列)。
    let drawn = physical_width(raw.trim_end());
    assert!(
        drawn >= width as usize - 2 && drawn <= width as usize,
        "填充后整行应铺满终端宽度（允许 1 列留白）: {drawn} vs {width}, {raw:?}"
    );
}

#[test]
fn status_bar_uses_muted_dark_gray() {
    // 状态栏是固定信息条：次要文字必须比正文暗一档。此前 DIM（发虚）→
    // Gray（太白太凸现），最终统一 DarkGray。锁住颜色防回退。
    use super::component::Component;
    use super::render::StatusBar;
    let a = app();
    let width: u16 = 160;
    let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
    terminal
        .draw(|f| StatusBar.render(f, Rect::new(0, 0, width, 1), &a))
        .unwrap();
    let buf = terminal.backend().buffer().clone();
    // 按**终端列**取符号（CJK 占两格，不能用字符串字节偏移当列号）
    let sym = |x: u16| buf[(x, 0)].symbol().to_string();
    let cols: Vec<String> = (0..width).map(sym).collect();
    let row: String = cols.concat();

    // 版本号 " v…" 的起始字符与分隔符 "│" 均为 DarkGray（不再 Gray/白）。
    let ver_col = cols
        .iter()
        .position(|c| c == "v")
        .expect("状态栏应含版本号") as u16;
    assert_eq!(
        buf[(ver_col, 0)].fg,
        Color::DarkGray,
        "版本号次要色应为 DarkGray: {row}"
    );
    let sep_col = cols
        .iter()
        .position(|c| c == "│")
        .expect("状态栏应含分隔符") as u16;
    assert_eq!(
        buf[(sep_col, 0)].fg,
        Color::DarkGray,
        "分隔符应为 DarkGray: {row}"
    );

    // 状态段（就绪）有自己的语义色，按用户要求固定在最右侧。
    // 其余可操作提示（模式切换键 / 权限切换键的内嵌 hint）仍必须是 DarkGray。
    let hint_cells: Vec<_> = (0..width)
        .map(|x| buf[(x, 0)].clone())
        .filter(|c| c.symbol() == "切" || c.symbol() == "换")
        .collect();
    assert!(hint_cells.len() >= 4, "状态栏应含两组「切换」hint: {row}");
    assert!(
        hint_cells.iter().all(|c| c.fg == Color::DarkGray),
        "切换键 hint 应全部为 DarkGray，实际: {:?}",
        hint_cells
            .iter()
            .map(|c| (c.symbol().to_string(), c.fg))
            .collect::<Vec<_>>()
    );
    // 键位入口已移入输入框，状态栏不再画 /hotkeys 提示。
    assert!(!row.contains("/hotkeys"), "状态栏不该含 /hotkeys: {row}");
}

#[test]
fn running_card_renders_streaming_output_tail() {
    let mut a = app();
    a.messages.push(ChatMessage::assistant("带工具"));
    let mut c = card("t0:0", 0); // completed=false（运行中）
    c.name = "run_command".to_string();
    c.output_tail
        .push_back(("stdout".into(), "第一行输出".into()));
    c.output_tail.push_back(("stderr".into(), "错误行".into()));
    a.tool_calls.push(c);

    let (lines, _) = render(&mut a, 60, 16);
    let text = squeezed(&lines.join(""));
    assert!(text.contains("执行中"), "运行中卡片标识: {lines:?}");
    assert!(text.contains("第一行输出"), "stdout 尾部应显示: {lines:?}");
    assert!(text.contains("错误行"), "stderr 尾部应显示: {lines:?}");
}

/// 卡片签名必须随 output_tail 变化，否则脏标记渲染会判定「无变化」，
/// 运行中工具卡片的实时输出永远画不出来（render_card.rs 确实渲染它）。
#[test]
fn card_signature_tracks_streaming_output_tail() {
    let empty = card("t0:0", 0);
    let sig_empty = super::card_signature(&[empty]);

    let mut with_line = card("t0:0", 0);
    with_line
        .output_tail
        .push_back(("stdout".into(), "第一行".into()));
    let sig_line = super::card_signature(&[with_line]);
    assert_ne!(sig_empty, sig_line, "output_tail 从无到有必须改变签名");

    let mut with_more = card("t0:0", 0);
    with_more
        .output_tail
        .push_back(("stdout".into(), "内容更长的一行输出".into()));
    let sig_more = super::card_signature(&[with_more]);
    assert_ne!(sig_line, sig_more, "output_tail 内容长度变化必须改变签名");
}

/// 进行中徽标底色走主题 warn（浅色主题下不再黑字黄底刺眼），
/// 与「思考中」徽标同源。
#[test]
fn running_card_badge_uses_theme_warn() {
    let mut a = app();
    a.messages.push(ChatMessage::assistant("带工具"));
    let mut c = card("t0:0", 0);
    c.name = "run_command".to_string();
    a.tool_calls.push(c);
    a.theme = super::theme::Theme::light();

    // 直接断言卡片行构造：进行中徽标 span 的底色必须是主题 warn（渲染
    // buffer 里 CJK 会被测试后端逐格拆开，文本断言不可靠）。
    let card = &a.tool_calls[0];
    let rows = super::render_card::card_rows(card, false, false, false, a.theme);
    let badge = rows[0]
        .spans
        .iter()
        .find(|s| s.text.as_ref().contains('●'))
        .expect("进行中徽标 span");
    assert_eq!(
        badge.style.bg,
        Some(super::theme::Theme::light().warn),
        "进行中徽标底色应走主题 warn"
    );
}

// ── 输入框光标：列号按显示宽度，不按字符数 ──

#[test]
fn input_cursor_column_counts_cjk_as_two_columns() {
    let mut a = app();
    a.input_mode = InputMode::Editing;

    // 40x12 无审批条的布局里输入框内容行的 y 由 Layout 求解决定，这里只
    // 钉 x：文本起点 x=2（「>」占 1 列 + 一个半角空格 1 列），光标列 =
    // 起点 + 已输入文本的显示宽度（不是字符数）。
    a.input = "你好世界".to_string();
    a.cursor_position = a.input.len();
    let (_, cursor) = render(&mut a, 40, 12);
    assert_eq!(
        cursor.map(|(x, _)| x),
        Some(10),
        "4 个汉字占 8 列，光标应在 x=10（按字符数算是 6——中文输入光标会向左飘）"
    );

    a.input = "abcd".to_string();
    a.cursor_position = 4;
    let (_, cursor) = render(&mut a, 40, 12);
    assert_eq!(
        cursor.map(|(x, _)| x),
        Some(6),
        "ASCII 每字符 1 列，行为不变"
    );

    a.input = "ab你好".to_string();
    a.cursor_position = a.input.len();
    let (_, cursor) = render(&mut a, 40, 12);
    assert_eq!(
        cursor.map(|(x, _)| x),
        Some(8),
        "混合文本按显示宽度 2+4=6 列"
    );
}

// ── 窄终端冒烟 ──

#[test]
fn narrow_terminal_renders_every_state_without_panicking() {
    let mut a = app();
    a.messages.push(ChatMessage::user("短消息"));
    a.messages.push(ChatMessage::assistant("回复也很短"));
    a.current_output = "正在生成的长输出，宽度超过面板。".repeat(3);
    a.current_thinking = "思考内容".to_string();
    a.pending_approval = Some(pending_with_all_options());
    a.side_panel = SidePanel::Token; // 右侧面板固定 35 列 > 终端宽 20

    // 主要断言是 draw 不 panic（布局求解在极端尺寸下最容易炸）；
    // 宽度不变量顺手复核
    let (lines, _) = render(&mut a, 20, 14);
    assert_fits(&lines, 20, "窄终端");
}

// ── 增量缓存与聚焦滚动联动（§9.2 #5 第一块）──

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn cache_rebuilds_when_content_changes() {
    let mut a = app();
    a.sync_chat_cache(render::chat_area_width(40, a.side_panel)); // 先建立缓存

    // 新消息、流式增长、卡片完成、展开态变化，任何一类都必须在下一次
    // 渲染中可见——漏了签名字段就是「界面冻结」级别的 bug
    a.messages.push(ChatMessage::user("第一轮消息"));
    let (lines, _) = render(&mut a, 40, 20);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("第一轮消息")),
        "新消息必须在重建后可见: {lines:?}"
    );

    a.current_output.push_str("流式增量");
    let (lines, _) = render(&mut a, 40, 20);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("流式增量")),
        "流式增长必须在重建后可见"
    );

    a.messages.push(ChatMessage::assistant("带工具"));
    let mut c = card("t9:0", 1); // 挂在这条 assistant 消息（下标 1）之下
    c.completed = true;
    c.success = true;
    c.result_full = "工具结果".to_string();
    a.tool_calls.push(c);
    let (lines, _) = render(&mut a, 40, 20);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("read_file")),
        "折叠态卡片头行可见（确认卡片进入了缓存产物）"
    );
    assert!(
        !lines.iter().any(|l| squeezed(l).contains("工具结果")),
        "折叠态不泄漏结果"
    );

    a.expanded_cards.insert("t9:0".to_string());
    let (lines, _) = render(&mut a, 40, 20);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("工具结果")),
        "展开态变化必须在重建后可见: {lines:?}"
    );
}

#[test]
fn focus_card_scrolls_card_into_view() {
    let mut a = app();
    // 30 条消息把卡片推到文档深处
    for i in 0..30 {
        a.messages.push(ChatMessage::user(format!("填充消息{i}")));
    }
    a.messages.push(ChatMessage::assistant("有工具调用"));
    let mut c = card("t1:0", 30);
    c.completed = true;
    c.success = true;
    a.tool_calls.push(c);
    a.sync_chat_cache(render::chat_area_width(40, a.side_panel));

    let expected_row = a.chat_cache.doc.card_row("t1:0").expect("卡片行映射应存在");
    assert!(expected_row > 20, "卡片应远离文档顶部，联动才有意义");

    a.focus_card(true);
    assert_eq!(
        a.scroll_offset, expected_row,
        "聚焦后 scroll_offset 应对准卡片首行（逻辑行口径的贴顶联动）"
    );

    // 取消聚焦后从 o 键接线再聚焦：App 启动即编辑模式，o 键只有在
    // Normal 模式下才是「聚焦下一张」
    a.focused_card = None;
    a.input_mode = InputMode::Normal;
    a.scroll_offset = 0;
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    a.handle_key_event(key(KeyCode::Char('o')), &tx);
    assert_eq!(
        a.scroll_offset, expected_row,
        "o 键路径的联动与 focus_card 直调一致"
    );
}

// ── 自管折行后的物理行口径（§9.2 #5 wrap 归属定案）──
//
// 修复前（§9.13 边界 1）：max_scroll 按逻辑行计，Wrap 折出的物理行不可见，
// 长中文消息下「滚到底没到底」。修复后：预折的物理行就是 lines，滚动到底
// 必须能看到最后一条内容。

#[test]
fn scrolling_to_bottom_reveals_the_last_line() {
    let mut a = app();
    // 60 个汉字 = 120 显示列，40 宽面板折成 3+ 物理行；再放一条尾部标记
    a.messages.push(ChatMessage::user("汉".repeat(60)));
    a.messages.push(ChatMessage::user("底部标记"));

    // 用户狂按 PageDown 也只是把 offset 推得很大；渲染层按 max_scroll 夹住
    a.input_mode = InputMode::Normal;
    a.scroll_offset = 999_999;

    let (lines, _) = render(&mut a, 40, 12);
    assert!(
        squeezed(&lines.join("")).contains("底部标记"),
        "滚到底必须能看到最后一条消息（物理行口径的 max_scroll）: {lines:?}"
    );
}

#[test]
fn long_history_renders_window_without_u16_scroll_truncation() {
    let mut a = app();
    // 先把缓存签名固定为空内容，再塞入超过 u16::MAX 的合成文档；
    // render() 的 sync_chat_cache 会因签名未变而复用这份文档。
    a.sync_chat_cache(render::chat_area_width(40, a.side_panel));
    a.chat_cache.doc.rows = (0..70_000)
        .map(|i| super::rows::CachedRow::styled(ratatui::style::Style::default(), format!("行{i}")))
        .collect();
    a.chat_cache.doc.card_rows.clear();
    a.chat_cache.doc.prompt_rows.clear();

    a.input_mode = InputMode::Normal;
    a.follow_bottom = false;
    a.scroll_offset = 69_990;

    let (lines, _) = render(&mut a, 40, 12);
    let text = squeezed(&lines.join(""));
    assert!(
        text.contains("行69990"),
        "上滚到 69990 行必须真的渲染这一行（旧实现 Paragraph::scroll 的 u16 截断会画成 4454 附近）: {lines:?}"
    );
}

#[test]
fn archived_messages_stay_visible_after_compaction_sync() {
    let mut a = app();
    a.messages.push(ChatMessage::user("压缩前的旧问题"));
    a.messages.push(ChatMessage::assistant("压缩前的旧回答"));
    a.sync_chat_cache(render::chat_area_width(40, a.side_panel));

    // 模拟后台循环：压缩把旧前缀裁掉，先发归档、再发压缩后的权威历史。
    a.handle_app_event(AppEvent::MessagesArchived(vec![
        ChatMessage::user("压缩前的旧问题"),
        ChatMessage::assistant("压缩前的旧回答"),
    ]));
    a.handle_app_event(AppEvent::MessagesSynced(vec![
        ChatMessage::system("[已压缩历史摘要] 旧内容已折叠"),
        ChatMessage::user("压缩后的新问题"),
        ChatMessage::assistant("压缩后的新回答"),
    ]));

    assert!(
        a.messages
            .iter()
            .all(|m| !m.content.as_text().contains("压缩前")),
        "旧消息应从权威历史（下一轮请求上下文）里移除"
    );
    assert_eq!(a.archived_messages.len(), 2, "旧消息应进入展示归档");

    a.input_mode = InputMode::Normal;
    a.follow_bottom = false;
    a.scroll_offset = 0;
    let (lines, _) = render(&mut a, 40, 20);
    let text = squeezed(&lines.join(""));
    assert!(
        text.contains("压缩前的旧问题") && text.contains("压缩前的旧回答"),
        "压缩只该影响模型上下文，对话区仍要保留完整聊天记录: {lines:?}"
    );
    assert!(
        text.contains("压缩后的新问题"),
        "压缩后的新消息也应显示: {lines:?}"
    );
}

/// 回归（bug-audit-2026-12-20 G）：resume 一段**已压缩**的会话时，
/// 归档段非空而 `chat_cache.doc` 初始为空。旧实现只 truncate 旧前缀再 extend
/// 实时段，从未把 archived.rows 拼进 doc → 归档段整段丢失（对话区看不到旧消息）。
#[test]
fn resumed_compressed_session_shows_archived_segment() {
    let mut a = app();
    // 直接收到「已归档」事件（resume 已压缩会话的形态）：此前的 doc 从未同步过，
    // 归档行数与 doc 现有行数不匹配——这正是旧实现丢归档段的触发条件。
    a.handle_app_event(AppEvent::MessagesArchived(vec![
        ChatMessage::user("恢复会话后的旧问题"),
        ChatMessage::assistant("恢复会话后的旧回答"),
    ]));
    a.handle_app_event(AppEvent::MessagesSynced(vec![ChatMessage::user(
        "恢复会话后的新问题",
    )]));

    a.input_mode = InputMode::Normal;
    a.follow_bottom = false;
    a.scroll_offset = 0;
    let (lines, _) = render(&mut a, 60, 20);
    let text = squeezed(&lines.join(""));
    assert!(
        text.contains("恢复会话后的旧问题") && text.contains("恢复会话后的旧回答"),
        "resume 已压缩会话时归档段必须显示: {lines:?}"
    );
    assert!(
        text.contains("恢复会话后的新问题"),
        "实时段也应显示: {lines:?}"
    );
}

#[test]
fn live_update_after_compaction_keeps_archived_prefix() {
    let mut a = app();
    a.messages.push(ChatMessage::user("归档在前的旧问题"));
    a.messages.push(ChatMessage::assistant("归档在前的旧回答"));
    let (lines, _) = render(&mut a, 40, 20);
    assert!(squeezed(&lines.join("")).contains("归档在前的旧问题"));

    // 压缩：旧消息进归档，权威历史换成新的一轮
    a.handle_app_event(AppEvent::MessagesArchived(vec![
        ChatMessage::user("归档在前的旧问题"),
        ChatMessage::assistant("归档在前的旧回答"),
    ]));
    a.handle_app_event(AppEvent::MessagesSynced(vec![ChatMessage::user(
        "压缩后的新问题",
    )]));

    // 先渲染一帧建立「归档前缀 + 实时段」的缓存
    let _ = render(&mut a, 40, 20);

    // 实时段继续增长：走缓存的热路径（归档未变，只 truncate + extend 实时段）
    a.messages
        .push(ChatMessage::assistant("压缩后追加的实时回答"));
    a.follow_bottom = true;
    let (lines, _) = render(&mut a, 40, 20);
    assert!(
        squeezed(&lines.join("")).contains("压缩后追加的实时回答"),
        "实时段更新必须反映到渲染: {lines:?}"
    );

    // 热路径重建实时段后，归档前缀不能被截掉
    a.follow_bottom = false;
    a.scroll_offset = 0;
    let (lines, _) = render(&mut a, 40, 20);
    let text = squeezed(&lines.join(""));
    assert!(
        text.contains("归档在前的旧问题") && text.contains("归档在前的旧回答"),
        "归档前缀在实时段热更新后仍必须保留: {lines:?}"
    );
}

#[test]
fn auto_follow_shows_latest_output_when_content_overflows() {
    let mut a = app();
    // 远超一屏的消息：默认跟随态必须显示最新一条，而不是文档顶部
    for i in 0..40 {
        a.messages.push(ChatMessage::user(format!("消息{i}")));
    }

    let (lines, _) = render(&mut a, 40, 12);
    let text = squeezed(&lines.join(""));
    assert!(
        text.contains("消息39"),
        "跟随态应显示最新输出（原 bug：offset 恒设为 0 把视口钉在顶部）: {lines:?}"
    );
    assert!(!text.contains("消息0"), "跟随态不该停在文档顶部: {lines:?}");
}

#[test]
fn jump_hint_and_scrollbar_show_when_scrolled_away() {
    let mut a = app();
    for i in 0..40 {
        a.messages.push(ChatMessage::user(format!("消息{i}")));
    }
    a.input_mode = InputMode::Normal;
    // 手动上滚：脱离跟随
    a.scroll_offset = 5;
    a.follow_bottom = false;

    let (lines, _) = render(&mut a, 40, 12);
    let text = squeezed(&lines.join(""));
    assert!(
        text.contains("最新"),
        "脱离跟随时要给「回到底部」提示: {lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.contains('▐')),
        "内容溢出时右缘应有细滑块（半宽块，无整条轨道）: {lines:?}"
    );

    // 回到底部：提示消失，恢复跟随视野
    a.follow_to_bottom();
    let (lines, _) = render(&mut a, 40, 12);
    assert!(
        !squeezed(&lines.join("")).contains("最新"),
        "跟随底部不该出现提示: {lines:?}"
    );
}

#[test]
fn clicking_jump_hint_matches_ctrl_end() {
    // 端到端接线：渲染画出提示条 → FrameInfo 回报矩形 → note_frame 存回
    // → 鼠标点击条身 = 按 Ctrl+End（同一个 follow_to_bottom）。
    let mut a = app();
    for i in 0..40 {
        a.messages.push(ChatMessage::user(format!("消息{i}")));
    }
    a.scroll_offset = 5;
    a.follow_bottom = false;

    let (lines, _, info) = render_with_info(&mut a, 40, 12);
    let hint = info
        .jump_hint
        .expect("脱离跟随且内容溢出：本帧应画出提示条并回报矩形");
    assert_eq!(a.jump_hint, Some(hint), "note_frame 应把提示条矩形存回 App");
    // 提示条在对话区最后一行、贴右缘；矩形里的字符就是提示文案本身
    let row_text: String = lines[hint.y as usize]
        .chars()
        .skip(hint.x as usize)
        .take(hint.width as usize)
        .collect();
    assert!(
        squeezed(&row_text).contains("最新"),
        "回报矩形应盖住提示条文案: {row_text:?}"
    );

    // 键盘基准：同一状态下按 Ctrl+End 的结果
    let mut kb = app();
    for i in 0..40 {
        kb.messages.push(ChatMessage::user(format!("消息{i}")));
    }
    kb.scroll_offset = 5;
    kb.follow_bottom = false;
    let _ = render_with_info(&mut kb, 40, 12);
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    kb.handle_key_event(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL), &tx);

    // 鼠标：点提示条中段（避开最右列——那是滚动条的领地）
    a.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hint.x + hint.width / 2,
        row: hint.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(a.follow_bottom, "点提示条应恢复跟随（与 Ctrl+End 同效）");
    assert_eq!(
        a.scroll_offset, kb.scroll_offset,
        "点提示条与 Ctrl+End 的落点必须一致"
    );
    assert_eq!(a.scroll_offset, a.max_scroll(), "落在文档底部");
    assert!(a.selection.is_none() && !a.selecting, "点击不应残留选区");

    // 回底后重渲染：提示条消失，矩形回报也归 None（下一帧点同一位置不再拦截）
    let (_, _, info2) = render_with_info(&mut a, 40, 12);
    assert!(info2.jump_hint.is_none(), "跟随底部后不画提示条");
    assert!(a.jump_hint.is_none(), "note_frame 应清掉旧矩形");
    a.scroll_offset = 3;
    a.follow_bottom = false; // 再脱离跟随，但本帧未重渲染出提示条
    a.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hint.x + hint.width / 2,
        row: hint.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        !a.follow_bottom,
        "提示条未展示时同一坐标应走内容选区，不误触发回底"
    );
    assert!(a.selection.is_some(), "未展示提示条的位置仍是正常选区交互");
}

#[test]
fn jump_hint_not_clickable_when_covered_by_overlay() {
    // 补全菜单等浮层盖住对话区底部时，提示条虽在底层画过，但用户看到的
    // 是浮层——回报 None、点击不触发回底（看不见就不可点）。
    let mut a = app();
    for i in 0..40 {
        a.messages.push(ChatMessage::user(format!("消息{i}")));
    }
    a.scroll_offset = 5;
    a.follow_bottom = false;
    a.input = "@f".to_string();
    a.cursor_position = 2;
    a.completion = Some(complete::Completion {
        span: (0, 2),
        candidates: vec![complete::Candidate {
            label: "@file.txt".to_string(),
            desc: String::new(),
        }],
        index: 0,
    });

    let (_, _, info) = render_with_info(&mut a, 40, 12);
    assert!(
        info.jump_hint.is_none(),
        "补全菜单打开时提示条不可点（被浮层盖住）"
    );
    // 对话区最后一行中部（原提示条位置）：点击不得回底
    let inner = info.chat_inner;
    a.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: inner.x + inner.width - 5,
        row: inner.y + inner.height - 1,
        modifiers: KeyModifiers::NONE,
    });
    assert!(!a.follow_bottom, "浮层盖住时点击不应触发回底");
}

#[test]
fn focus_scrolls_exactly_to_the_card_physical_row() {
    let mut a = app();
    // 卡片上方放会折行的长消息：物理行号 > 逻辑行号，联动若仍按逻辑行计
    // 就会滚过头（卡片在视口下方看不见）
    a.messages.push(ChatMessage::user("汉".repeat(60))); // 折 3 行
    a.messages.push(ChatMessage::user("前置"));
    a.messages.push(ChatMessage::assistant("带工具"));
    let mut c = card("t1:0", 2);
    c.completed = true;
    c.success = true;
    a.tool_calls.push(c);
    a.sync_chat_cache(render::chat_area_width(40, a.side_panel));

    let row = a.chat_cache.doc.card_row("t1:0").expect("卡片行映射应存在");
    let logical_guess = a.chat_cache.doc.rows.len();
    assert!(
        row < logical_guess,
        "前置长消息折行后，卡片物理行号应明显小于总行数（联动有区分度）"
    );

    a.focus_card(true);
    assert_eq!(a.scroll_offset, row);

    // 聚焦后渲染：卡片头行（工具名）必须落在可视区里
    let (lines, _) = render(&mut a, 40, 12);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("read_file")),
        "聚焦联动后卡片必须滚进视口: {lines:?}"
    );
}

/// 把状态栏单独渲染到 TestBackend，读回**已挤掉空白**的整行文本。
///
/// 断言一律走真实渲染像素而不是另建一份文案函数：合并后「左段+右段+填充」
/// 的排版只能从 buffer 读出来，另写一份文案会在排版改动时与其漂移。
/// TestBackend 里 CJK 占两格（第二格是续格空格），内容断言统一走 squeezed。
fn status_bar_drawn(app: &App, width: u16) -> String {
    use super::component::Component;
    use super::render::StatusBar;
    let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
    terminal
        .draw(|f| StatusBar.render(f, Rect::new(0, 0, width, 1), app))
        .unwrap();
    let buf = terminal.backend().buffer().clone();
    let row: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
    squeezed(&row)
}

fn status_bar_drawn_with_spaces(app: &App, width: u16) -> String {
    use super::component::Component;
    use super::render::StatusBar;
    let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
    terminal
        .draw(|f| StatusBar.render(f, Rect::new(0, 0, width, 1), app))
        .unwrap();
    let buf = terminal.backend().buffer().clone();
    let row: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
    squeeze_width_spaces(&row)
}

fn squeeze_width_spaces(row: &str) -> String {
    // CJK 在 TestBackend 占两格：第二格是不可见续格；空格断言需保留真实 ASCII 空格，
    // 同时丢弃紧跟宽字符的续格空格，避免把“切换”读成“切 换”。
    let mut out = String::new();
    let mut prev_wide = false;
    for ch in row.chars() {
        let wide = UnicodeWidthChar::width(ch).unwrap_or(0) >= 2;
        if ch == ' ' && prev_wide {
            prev_wide = false;
            continue;
        }
        out.push(ch);
        prev_wide = wide;
    }
    out
}

// ═══ 状态栏联动（§9.17 边界①收口：条上写的必须就是按了生效的）═══
// 状态栏由顶栏与底栏合并而来：左段运行态（品牌/模型/模式/状态/权限），
// 右段更新提醒 + 最右状态段；分支与项目为可丢次要段。
// 键位表入口（/hotkeys 键位）已移入输入框占位提示，不再占状态栏。
// 聚焦卡片态是临时模态，整行让位并仍按生效键位表重排。

#[test]
fn status_bar_text_merges_title_and_shortcut_rows() {
    let mut a = app();
    // App 启动即 Editing（§9.14 的老坑）：三态逐个显式设置
    a.input_mode = InputMode::Normal;
    let bar = status_bar_drawn(&a, 160);
    let bar_spaces = status_bar_drawn_with_spaces(&a, 160);
    assert!(bar.contains("SinoCodev"), "品牌+版本应合并为一格: {bar}");
    assert!(bar.contains("fake-model"), "模型名应可见: {bar}");
    assert!(
        bar_spaces.contains("Code Ctrl+P切换"),
        "模式格应内嵌 Ctrl+P 切换提示: {bar_spaces}"
    );
    assert!(
        bar_spaces.contains("RECOMMENDED Shift+Tab切换"),
        "权限值与切换提示应内嵌在左段: {bar_spaces}"
    );
    assert!(
        !squeezed(&bar_spaces).contains("/hotkeys"),
        "键位入口已移入输入框，不该在状态栏: {bar_spaces}"
    );
    // 权限值只写一遍：合并前顶栏报模式、底栏报权限，各自独立；合并后同一行，
    // 不许出现两次「权限:」
    assert_eq!(
        bar_spaces.matches("RECOMMENDED Shift+Tab切换").count(),
        1,
        "{bar_spaces}"
    );

    // 编辑态同一条：权限值与切换键提示都在同一行，键位入口不在状态栏。
    a.input_mode = InputMode::Editing;
    let editing_spaces = status_bar_drawn_with_spaces(&a, 160);
    assert!(
        editing_spaces.contains("RECOMMENDED Shift+Tab切换"),
        "{editing_spaces}"
    );
    assert!(
        !squeezed(&editing_spaces).contains("/hotkeys"),
        "{editing_spaces}"
    );
    assert!(
        editing_spaces.contains("Code Ctrl+P切换"),
        "{editing_spaces}"
    );
}

#[test]
fn chat_content_starts_at_the_very_top_without_border() {
    // 上边缘提示移除后，对话区那条无用的上边框也去掉了：正文从屏幕第 1 行
    // 开始，不再被一条横线占位（此前渲染层画 Borders::TOP）。
    let mut a = app();
    a.messages.push(ChatMessage::assistant("第一行正文"));
    let (lines, _) = render(&mut a, 80, 24);
    assert_eq!(
        squeezed(&lines[0]),
        "第一行正文",
        "对话区无上边框，内容应从第 1 行开始: {:?}",
        lines[0]
    );
}

#[test]
fn status_bar_shows_single_line_after_title_bar_removed() {
    // 顶栏不再独占首行，对话区也不再画上边框：屏幕上第一行就是内容
    // （这里是用户消息的顶部框线），状态栏在最底。
    let mut a = app();
    a.messages.push(ChatMessage::user("你好"));
    a.input_mode = InputMode::Editing;
    let (lines, _) = render(&mut a, 80, 24);
    let text = squeezed(&lines.join(""));
    assert!(text.contains("SinoCode"), "状态栏仍报品牌: {lines:?}");
    // 首行不该是状态栏——合并后状态栏是最后一行的活
    assert!(
        !lines[0].contains("SinoCode"),
        "首行应是对话内容而非状态栏: {:?}",
        lines[0]
    );
    // 对话区无顶边框后，首行是首条用户消息的顶部框线（宽 = 区内宽 − 1，
    // 最右列留给滚动条），不再是贯穿整区宽度的区域边框。
    let user_rule = "─".repeat(render::chat_area_width(80, a.side_panel) as usize - 1);
    assert_eq!(
        lines[0].trim_end(),
        user_rule,
        "首行应是用户消息框线: {:?}",
        lines[0]
    );
}

#[test]
fn status_bar_focused_card_keeps_historical_text() {
    let mut a = app();
    a.input_mode = InputMode::Normal;
    a.focused_card = Some("c1".to_string());
    // 聚焦态：键位别处看不到，保持历史文案逐字节不变（与合并前底栏一致）
    assert_eq!(
        status_bar_drawn(&a, 160),
        squeezed(" ❯卡片  Enter/Space:展开/收起  o/O:切卡片  Esc:取消聚焦  ↑↓:滚动")
    );
}

#[test]
fn status_bar_reports_live_permission_mode() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    // 状态栏读的是生效值：热切换后立刻反映，不是启动快照
    for mode in ["strict", "recommended", "relaxed", "full"] {
        a.set_permission_mode(mode);
        let bar_spaces = status_bar_drawn_with_spaces(&a, 160);
        assert!(
            bar_spaces.contains(&format!("{} Shift+Tab切换", mode.to_uppercase())),
            "{bar_spaces}"
        );
    }
}

#[test]
fn status_bar_rerenders_rebound_cycle_key() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    a.keymap
        .apply_overrides(r#"{"cycle_permission": ["ctrl+e"]}"#, "测试");
    a.keymap.detect_conflicts();

    let bar_spaces = status_bar_drawn_with_spaces(&a, 160);
    // 权限切换提示已是左段固定文案，不再随键位重绑变化、也不在右段重复。
    assert!(
        !squeezed(&bar_spaces).contains("Ctrl+E:切换"),
        "{bar_spaces}"
    );
    assert!(
        bar_spaces.contains("RECOMMENDED Shift+Tab切换"),
        "{bar_spaces}"
    );
}

#[test]
fn status_bar_omits_cycle_key_removed_by_conflict() {
    let mut a = app();
    a.input_mode = InputMode::Normal;
    // clear_screen 被显式改绑到 Shift+Tab：覆盖动作优先登记，默认的
    // cycle_permission 失去该键 → 状态栏不得再写「Shift+Tab:切换」
    a.keymap
        .apply_overrides(r#"{"clear_screen": ["shift+tab"]}"#, "测试");
    a.keymap.detect_conflicts();

    let bar_spaces = status_bar_drawn_with_spaces(&a, 160);
    assert!(
        !squeezed(&bar_spaces).contains("Shift+Tab:切换"),
        "{bar_spaces}"
    );
    assert!(!squeezed(&bar_spaces).contains(":切换"), "{bar_spaces}");
    assert!(
        bar_spaces.contains("RECOMMENDED Shift+Tab切换"),
        "{bar_spaces}"
    );
    assert!(
        !squeezed(&bar_spaces).contains("/hotkeys"),
        "键位入口已移入输入框，不该在状态栏: {bar_spaces}"
    );
}

#[test]
fn status_bar_focused_reflects_conflict_removal() {
    let mut a = app();
    a.input_mode = InputMode::Normal;
    a.focused_card = Some("c1".to_string());
    // 冲突裁决：quit 拿走 o，focus_next_card 的 o 被摘除（非覆盖动作也变了）
    a.keymap.apply_overrides(r#"{"quit": ["o"]}"#, "测试");
    a.keymap.detect_conflicts();

    let bar = status_bar_drawn(&a, 160);
    assert!(bar.contains("O:切卡片"), "{bar}");
    assert!(!bar.contains("o/O"), "{bar}");
}

#[test]
fn status_bar_focused_lists_all_expand_bindings() {
    let mut a = app();
    a.input_mode = InputMode::Normal;
    a.focused_card = Some("c1".to_string());
    // 多键动作整表替换后，全部绑定都要如实展示
    a.keymap
        .apply_overrides(r#"{"toggle_card_expand": ["ctrl+e", "space"]}"#, "测试");
    a.keymap.detect_conflicts();

    let bar = status_bar_drawn(&a, 160);
    assert!(bar.contains("Ctrl+E/Space:展开/收起"), "{bar}");
}

#[test]
fn status_bar_focused_rerenders_rebound_scroll() {
    let mut a = app();
    a.input_mode = InputMode::Normal;
    a.focused_card = Some("c1".to_string());
    a.keymap.apply_overrides(r#"{"scroll_up": ["k"]}"#, "测试");
    a.keymap.detect_conflicts();

    let bar = status_bar_drawn(&a, 160);
    // k 与 ↓ 都是单字形 → 密排；旧的 ↑↓ 提示必须消失
    assert!(bar.contains("k↓:滚动"), "{bar}");
    assert!(!bar.contains("↑↓:滚动"), "{bar}");
}

// ═══ 输入框：边框不写键位串，空输入走框内 placeholder ═══

#[test]
fn input_box_drops_duplicated_key_hint_wall() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    let (lines, _) = render(&mut a, 80, 24);
    let all = squeezed(&lines.join("\n"));
    // 这些键位曾同时出现在边框标题与底栏（Enter/Esc 各写两遍）
    for gone in [
        "Enter发送",
        "Alt+Enter换行",
        "Esc退出编辑",
        "Ctrl+G:外部编辑",
        "Ctrl+W/K/U/Y/Z",
        "Tab:补全/面板",
    ] {
        assert!(!all.contains(gone), "不该再常驻提示 {gone}: {lines:?}");
    }
    // 底栏仍报权限模式（80 列下 hint 段 "Shift+Tab切换" 被 strip 是正确降级，
    // 主值 RECOMMENDED 必须保留）；宽屏 160 列下完整显示包括输入框占位符里的
    // `/hotkeys 键位` 入口（状态栏不再显示它）。
    assert!(
        all.contains("RECOMMENDED"),
        "80 列权限主值必须保留: {lines:?}"
    );
    let (wide, _) = render(&mut a, 160, 24);
    let wide_all = squeezed(&wide.join("\n"));
    let wide_spaces: String = wide.iter().map(|line| squeeze_width_spaces(line)).collect();
    assert!(
        wide_spaces.contains("RECOMMENDED Shift+Tab切换"),
        "160 列权限完整显示: {wide:?}"
    );
    assert!(
        wide_all.contains("/hotkeys键位"),
        "160 列键位表入口: {wide:?}"
    );
}

#[test]
fn input_placeholder_shows_only_when_empty_and_editing() {
    const PLACEHOLDER: &str = "输入消息，/help看帮助/hotkeys键位";
    let mut a = app();
    a.input_mode = InputMode::Editing;
    let (lines, _) = render(&mut a, 60, 20);
    let placeholder_line = lines
        .iter()
        .find(|l| squeezed(l).contains(PLACEHOLDER))
        .unwrap_or_else(|| panic!("空输入应显示框内 placeholder: {lines:?}"));
    // 用户要求：键位入口跟在「/help 看帮助」之后，中间空一格。
    assert!(
        squeeze_width_spaces(placeholder_line).contains("/help 看帮助 /hotkeys 键位"),
        "placeholder 里 /hotkeys 键位 应跟在 /help 看帮助 后空一格: {placeholder_line:?}"
    );
    // 状态栏不再出现 /hotkeys 入口（只剩输入框占位提示这一处）。
    assert_eq!(
        lines
            .iter()
            .filter(|l| squeezed(l).contains("/hotkeys"))
            .count(),
        1,
        "全屏只在输入框占位提示里出现一次 /hotkeys: {lines:?}"
    );

    a.input = "hi".to_string();
    a.cursor_position = 2;
    let (lines, _) = render(&mut a, 60, 20);
    assert!(
        !lines.iter().any(|l| squeezed(l).contains(PLACEHOLDER)),
        "有内容后 placeholder 必须消失: {lines:?}"
    );

    // 普通态不能打字，不画 placeholder；入口提示留在边框
    a.input.clear();
    a.cursor_position = 0;
    a.input_mode = InputMode::Normal;
    let (lines, _) = render(&mut a, 60, 20);
    assert!(
        !lines.iter().any(|l| squeezed(l).contains(PLACEHOLDER)),
        "普通态不该画 placeholder: {lines:?}"
    );
    assert!(
        lines.iter().any(|l| squeezed(l).contains("按i编辑")),
        "普通态保留入口提示: {lines:?}"
    );
}

// ═══ 本地命令输入态（`!` / `!!`）的输入框反馈 ═══

/// `!cmd`：绿色边框 + 上边框「CLI 命令 · 结果进入模型上下文」提示，
/// 引导符换成 `❯`；输入文本本身不改（`!` 前缀仍由发送路径解析）。
#[test]
fn shell_input_context_mode_styles_the_box_and_explains_context() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    a.input = "!git status".to_string();
    a.cursor_position = a.input.len();

    let (lines, _) = render(&mut a, 60, 20);
    let all = squeezed(&lines.join("\n"));
    assert!(all.contains("CLI命令"), "标题应标明 CLI 命令: {lines:?}");
    assert!(
        all.contains("结果进入模型上下文"),
        "上边框应说明结果去向: {lines:?}"
    );
    assert!(
        !all.contains("仅本端可见"),
        "单个 ! 不该出现 !! 的提示: {lines:?}"
    );

    // 输入框内容行：x=0 是引导符、x=2 起是原文（y 取渲染回报的几何）
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    let mut input_rect = Rect::default();
    terminal
        .draw(|f| {
            input_rect = render::ui(f, &a).input_view.text_rect;
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    let y = input_rect.y;
    assert_eq!(buf[(0, y)].symbol(), "❯", "CLI 输入态引导符应为 ❯");
    assert_eq!(
        buf[(0, y)].fg,
        super::theme::Theme::dark().ok,
        "! 输入态应用主题成功色"
    );
    assert_eq!(buf[(2, y)].symbol(), "!", "输入原文（含 ! 前缀）应原样显示");
}

/// `!!cmd`：琥珀色边框 + 上边框「CLI 命令 · 仅本端可见 · 不进入模型上下文」提示。
#[test]
fn shell_input_local_only_mode_warns_about_excluded_context() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    a.input = "!!rm -rf target".to_string();
    a.cursor_position = a.input.len();

    let (lines, _) = render(&mut a, 60, 20);
    let all = squeezed(&lines.join("\n"));
    assert!(all.contains("CLI命令"), "{lines:?}");
    assert!(all.contains("仅本端可见"), "!! 应明确仅本端可见: {lines:?}");
    assert!(
        all.contains("结果不进入模型上下文"),
        "!! 上边框应说明不进上下文: {lines:?}"
    );

    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    let mut input_rect = Rect::default();
    terminal
        .draw(|f| {
            input_rect = render::ui(f, &a).input_view.text_rect;
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    let y = input_rect.y;
    assert_eq!(buf[(0, y)].symbol(), "❯");
    assert_eq!(
        buf[(0, y)].fg,
        super::theme::Theme::dark().warn,
        "!! 输入态应用主题警告色"
    );
}

/// 用户反馈：`!` / `!!` 的提示文字全部画在上边框，下边框不留任何提示。
#[test]
fn shell_hint_text_lives_only_on_top_border() {
    for (input, marker) in [
        ("!git status", "结果进入模型上下文"),
        ("!!rm -rf target", "结果不进入模型上下文"),
    ] {
        let mut a = app();
        a.input_mode = InputMode::Editing;
        a.input = input.to_string();
        a.cursor_position = a.input.len();

        let (lines, _, info) = render_with_info(&mut a, 60, 20);
        // text_rect 是内容区，上边框在其上一行，下边框在其 height 行之后。
        let top_y = info.input_view.text_rect.y - 1;
        let bottom_y = info.input_view.text_rect.y + info.input_view.text_rect.height;

        let top = squeezed(&lines[top_y as usize]);
        assert!(top.contains("CLI命令"), "上边框应标明 CLI 命令: {lines:?}");
        assert!(top.contains(marker), "上边框应含结果去向: {lines:?}");

        let bottom = squeezed(&lines[bottom_y as usize]);
        assert!(
            !bottom.contains("CLI命令")
                && !bottom.contains("结果")
                && !bottom.contains("仅本端可见"),
            "下边框不应有任何提示文字: {lines:?}"
        );
    }
}

/// 只有 `!` / `!!` 时仍算 CLI 输入态（用户还在敲命令），但不该影响发送路径；
/// 行尾的感叹号（如 `echo hi!`）不算本地命令。
#[test]
fn shell_input_detection_uses_prefix_only() {
    let mut a = app();
    a.input_mode = InputMode::Editing;

    for input in ["!", "!!", "  !ls"] {
        a.input = input.to_string();
        a.cursor_position = a.input.len();
        let (lines, _) = render(&mut a, 60, 20);
        assert!(
            squeezed(&lines.join("\n")).contains("CLI命令"),
            "{input:?} 应显示 CLI 输入态: {lines:?}"
        );
    }

    a.input = "echo hi!".to_string();
    a.cursor_position = a.input.len();
    let (lines, _) = render(&mut a, 60, 20);
    let all = squeezed(&lines.join("\n"));
    assert!(
        !all.contains("CLI命令"),
        "行尾感叹号不是本地命令: {lines:?}"
    );
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    let mut input_rect = Rect::default();
    terminal
        .draw(|f| {
            input_rect = render::ui(f, &a).input_view.text_rect;
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    assert_eq!(
        buf[(0, input_rect.y)].symbol(),
        ">",
        "普通输入保持 > 引导符"
    );
}

/// Normal 态输入框里残留 `!cmd` 时仍显示 CLI 语义，同时保留「按 i 编辑」入口。
#[test]
fn shell_input_normal_mode_keeps_edit_hint() {
    let mut a = app();
    a.input_mode = InputMode::Normal;
    a.input = "!ls".to_string();
    a.cursor_position = a.input.len();

    let (lines, _) = render(&mut a, 60, 20);
    let all = squeezed(&lines.join("\n"));
    assert!(all.contains("CLI命令"), "{lines:?}");
    assert!(all.contains("按i编辑"), "普通态入口提示不能丢: {lines:?}");
}

#[test]
fn input_normal_title_follows_rebound_enter_edit() {
    let mut a = app();
    a.input_mode = InputMode::Normal;
    a.keymap
        .apply_overrides(r#"{"enter_edit": ["ctrl+i"]}"#, "测试");
    a.keymap.detect_conflicts();

    let (lines, _) = render(&mut a, 60, 20);
    let all = squeezed(&lines.join("\n"));
    assert!(all.contains("按Ctrl+I编辑"), "{lines:?}");
    assert!(!all.contains("按i编辑"), "{lines:?}");
}

// ═══ 多行输入（§9.18）═══

#[test]
fn input_height_grows_with_logical_lines_and_caps() {
    let mut a = app();
    // 空输入 / 单行：下限 3（历史固定高度，零视觉变化）
    assert_eq!(render::input_height(&a, 60), 3);
    a.input = "一\n二\n三\n四\n五".to_string();
    assert_eq!(render::input_height(&a, 60), 7);
    // 超过上限 8：只长到 8，其余进视口滚动
    a.input = "\n".repeat(11);
    assert_eq!(render::input_height(&a, 60), 8);
}

#[test]
fn multiline_input_renders_both_lines_and_places_cursor_on_the_second() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    a.input = "第一行\nsecond".to_string();
    a.cursor_position = a.input.len();

    // 60x20：输入框自适应 2 内容行 + 2 边框 = 4；y = 20 - 1(提示) - 4 = 15，
    // 内容第一行 y=16，第二行 y=17；光标在 second 末尾 → x = 2(缩进) + 6
    let (lines, cursor) = render(&mut a, 60, 20);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("第一行")),
        "第一行应可见: {lines:?}"
    );
    assert!(
        lines.iter().any(|l| squeezed(l).contains("second")),
        "second 应可见: {lines:?}"
    );
    assert_eq!(cursor, Some((8, 17)), "光标应落在第二行行尾");
}

#[test]
fn multiline_long_line_wraps_and_cursor_stays_visible_at_the_tail() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    // 40 个汉字 = 80 显示列，内容区 57 列 → 折 2 物理行（28 字 + 12 字）
    a.input = "汉".repeat(40);
    a.cursor_position = a.input.len();

    let (_, cursor) = render(&mut a, 60, 20);
    // 视口贴底：光标落在第二物理行，行内列 = 24，加文本起点缩进 2 → 26
    assert_eq!(cursor, Some((26, 17)), "折行后光标应落在最后物理行行尾");
}

#[test]
fn multiline_overflow_scrolls_and_keeps_cursor_visible() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    // 11 个逻辑行 → 高度钳到 8（内容区 6 行），视口只显示尾部
    a.input = (1..=11)
        .map(|i| format!("第{i}行"))
        .collect::<Vec<_>>()
        .join("\n");
    a.cursor_position = a.input.len();

    let (lines, cursor) = render(&mut a, 60, 20);
    // 贴底视口：最后几行可见，第一行应已滚出
    assert!(
        lines.iter().any(|l| squeezed(l).contains("第11行")),
        "最后一行应可见: {lines:?}"
    );
    assert!(
        !lines.iter().any(|l| squeezed(l).contains("第1行\n")
            || squeezed(l).contains("第1行")
                && !squeezed(l).contains("第10行")
                && !squeezed(l).contains("第11行")),
        "最早的行应已滚出视口"
    );
    assert!(cursor.is_some(), "多行溢出时光标必须可见");
}

// ═══ 粘贴折叠的渲染（§9.23）═══

#[test]
fn folded_paste_renders_placeholder_label_and_keeps_input_box_short() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    let pasted = (1..=60)
        .map(|i| format!("row {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    a.handle_paste(pasted);

    assert_eq!(
        render::input_height(&a, 60),
        3,
        "60 行粘贴折叠后输入框仍只有一行"
    );
    let (lines, _) = render(&mut a, 60, 20);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("[粘贴60行]")),
        "占位符文案应可见: {lines:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.contains('\u{E000}') || l.contains('\u{E001}')),
        "标记字节不该泄漏到屏幕: {lines:?}"
    );
    assert!(
        !lines.iter().any(|l| squeezed(l).contains("row7")),
        "粘贴原文不该出现在输入框里"
    );
}

#[test]
fn cursor_column_after_placeholder_uses_label_width() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    a.input = "ab".to_string();
    a.cursor_position = 2;
    // 3 行 → 占位符 "[粘贴 3 行]"（显示宽 11）
    a.handle_paste("一\n二\n三".to_string());
    assert_eq!(a.cursor_position, a.input.len());

    let (_, cursor) = render(&mut a, 60, 20);
    assert_eq!(
        cursor.map(|(x, _)| x),
        Some(2 + 2 + 11),
        "光标列 = 缩进 + 前缀宽度 + 占位符显示宽度（不是标记字节数）"
    );
}

// ═══ 输入框选区渲染 ═══

#[test]
fn input_selection_highlights_selected_characters() {
    let mut a = app();
    a.input_mode = InputMode::Editing;
    a.input = "hello".to_string();
    a.cursor_position = 5;
    a.input_selection = Some(InputSelection {
        anchor: 0,
        focus: 5,
    });

    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    terminal
        .draw(|f| {
            render::ui(f, &a);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();

    let mut found = None;
    for y in 0..12u16 {
        for x in 0..39u16 {
            if buffer[(x, y)].symbol() == "h" && buffer[(x + 1, y)].symbol() == "e" {
                found = Some((x, y));
            }
        }
    }
    let (x, y) = found.expect("输入框里应画出 hello");
    for i in 0..5u16 {
        assert_eq!(
            buffer[(x + i, y)].bg,
            selection::SELECTION_BG,
            "第 {i} 个字符必须带选区背景"
        );
        assert_eq!(
            buffer[(x + i, y)].fg,
            selection::SELECTION_FG,
            "第 {i} 个字符必须用高对比选中前景，不能沿用原文色"
        );
    }
    assert_ne!(
        buffer[(x + 5, y)].bg,
        selection::SELECTION_BG,
        "选区后的格子不该带选区背景"
    );
}

// ═══ diff 面板联动（§9.21）═══

/// 聚焦卡片的 diff 优先，标题带目标文件
#[test]
fn diff_panel_shows_focused_card_diff() {
    let mut a = app();
    a.side_panel = SidePanel::Diff;
    a.diff_content = vec![DiffLine {
        content: "- 全局面板的旧内容".to_string(),
        line_type: DiffLineType::Removed,
        line_no: None,
    }];
    let mut c = card("t1:0", 0);
    c.name = "edit_file".to_string();
    c.result_full = "文件: /tmp/a.rs".to_string();
    c.file_path = Some("/tmp/a.rs".to_string());
    c.diff = vec![
        DiffLine {
            content: "- old line".to_string(),
            line_type: DiffLineType::Removed,
            line_no: None,
        },
        DiffLine {
            content: "+ new line".to_string(),
            line_type: DiffLineType::Added,
            line_no: None,
        },
    ];
    a.tool_calls.push(c);
    a.focused_card = Some("t1:0".to_string());

    let (lines, _) = render(&mut a, 60, 20);
    let joined = squeezed_lines(&lines);
    assert!(
        joined.contains("/tmp/a.rs"),
        "面板标题带目标文件: {lines:?}"
    );
    assert!(
        joined.contains("-oldline") && joined.contains("+newline"),
        "面板显示聚焦卡 diff: {lines:?}"
    );
    assert!(
        !joined.contains("全局面板的旧内容"),
        "聚焦时不回显全局面板内容"
    );
}

/// 面板色条与卡片同款：新增深绿底、删除深红底；内容按 `+++` 头行扩展名
/// 高亮，前景跟 token 走——不再统一白字（回归门：不许退回 `fg(White)`）
#[test]
fn diff_panel_change_bars_use_card_style() {
    let mut a = app();
    a.side_panel = SidePanel::Diff;
    a.diff_content = vec![
        DiffLine {
            content: "+++ b/src/a.rs".to_string(),
            line_type: DiffLineType::Header,
            line_no: None,
        },
        DiffLine {
            content: "let old = 1;".to_string(),
            line_type: DiffLineType::Removed,
            line_no: None,
        },
        DiffLine {
            content: "let new = true;".to_string(),
            line_type: DiffLineType::Added,
            line_no: None,
        },
    ];

    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    terminal
        .draw(|f| {
            render::ui(f, &a);
        })
        .unwrap();
    let buf = terminal.backend().buffer();

    let cell_of = |needle: &str| -> Option<ratatui::buffer::Cell> {
        for y in 0..20u16 {
            let row: String = (0..60u16).map(|x| buf[(x, y)].symbol()).collect();
            if let Some(byte) = row.find(needle) {
                // 边框是宽 1 的制表符但占 3 字节，按字符数列号
                let x = row[..byte].chars().count() as u16;
                return Some(buf[(x, y)].clone());
            }
        }
        None
    };

    // 删除行：`let` 关键字 → 深色关键字色，底色仍是深红
    let removed = cell_of("let old").expect("面板应显示删除行");
    assert_eq!(removed.bg, super::render_card::REMOVED_BG);
    assert_eq!(removed.fg, theme::Theme::dark().code_keyword);
    // 新增行：常量 `true` → 数字色，底色仍是深绿
    let added = cell_of("true;").expect("面板应显示新增行");
    assert_eq!(added.bg, super::render_card::ADDED_BG);
    assert_eq!(added.fg, theme::Theme::dark().code_number);
}

/// 无聚焦卡片：回落全局面板（§9.12 旧行为不变）
#[test]
fn diff_panel_without_focus_falls_back_to_global() {
    let mut a = app();
    a.side_panel = SidePanel::Diff;
    a.diff_content = vec![DiffLine {
        content: "- 全局面板内容".to_string(),
        line_type: DiffLineType::Removed,
        line_no: None,
    }];
    let mut c = card("t1:0", 0);
    c.completed = true;
    c.success = true;
    c.diff = vec![DiffLine {
        content: "- 卡片的 diff".to_string(),
        line_type: DiffLineType::Removed,
        line_no: None,
    }];
    a.tool_calls.push(c);

    let (lines, _) = render(&mut a, 60, 20);
    let joined = squeezed_lines(&lines);
    assert!(
        joined.contains("-全局面板内容"),
        "无聚焦时显示全局面板: {lines:?}"
    );
    assert!(!joined.contains("-卡片的diff"), "无聚焦时不显示卡片 diff");
}

/// 聚焦卡片无 diff 段：明确告知，不撒谎回显别人的 diff
#[test]
fn diff_panel_focused_card_without_diff_shows_notice() {
    let mut a = app();
    a.side_panel = SidePanel::Diff;
    a.diff_content = vec![DiffLine {
        content: "- 别人的 diff".to_string(),
        line_type: DiffLineType::Removed,
        line_no: None,
    }];
    let mut c = card("t1:0", 0);
    c.completed = true;
    c.success = true;
    a.tool_calls.push(c);
    a.focused_card = Some("t1:0".to_string());

    let (lines, _) = render(&mut a, 60, 20);
    let joined = squeezed_lines(&lines);
    assert!(
        joined.contains("聚焦卡片无变更diff"),
        "聚焦无 diff 时明确告知: {lines:?}"
    );
    assert!(
        !joined.contains("-别人的diff"),
        "聚焦无 diff 时不回显全局面板"
    );
}

/// 测试 helper：全部 buffer 行挤掉空白后拼接
fn squeezed_lines(lines: &[String]) -> String {
    lines
        .iter()
        .map(|s| squeezed(s))
        .collect::<Vec<_>>()
        .join("\n")
}

// ═══ Markdown 表格 ═══

/// 取 buffer 里表格块的行（`┬`/`┴` 只由表格顶/底边绘制；输入框边框不带）
fn table_block(lines: &[String]) -> Vec<&String> {
    let Some(top) = lines
        .iter()
        .position(|l| l.starts_with('┌') && l.contains('┬'))
    else {
        return Vec::new();
    };
    let Some(bottom) = lines
        .iter()
        .rposition(|l| l.starts_with('└') && l.contains('┴'))
    else {
        return Vec::new();
    };
    if bottom < top {
        return Vec::new();
    }
    lines[top..=bottom].iter().collect()
}

#[test]
fn markdown_table_renders_aligned_box_and_hides_delimiter() {
    let mut a = app();
    a.messages.push(ChatMessage::assistant(
        "表格如下：\n\n| 名称 | 状态 |\n|---|:---:|\n| alpha | OK |\n| 中文名字 | 失败 |\n\n结束。"
            .to_string(),
    ));
    let (lines, _) = render(&mut a, 40, 20);
    assert_fits(&lines, 40, "表格");
    let joined = lines.join("\n");
    assert!(!joined.contains("|---"), "分隔行不应原样显示: {lines:?}");
    assert!(
        joined.contains('┌') && joined.contains('└'),
        "表格应有完整边框: {lines:?}"
    );

    // 表格每一行（含表头/表体）显示宽度一致：CJK 列按 2 列补齐
    let table_rows = table_block(&lines);
    assert!(table_rows.len() >= 6, "表格行应完整: {lines:?}");
    let widths: Vec<usize> = table_rows.iter().map(|l| physical_width(l)).collect();
    assert!(
        widths.windows(2).all(|w| w[0] == w[1]),
        "表格每行显示宽度必须一致（CJK 列宽）: {widths:?}"
    );

    let flat = squeezed_lines(&lines);
    for piece in ["名称", "状态", "alpha", "OK", "中文名字", "失败"] {
        assert!(flat.contains(piece), "表格内容不得丢失 {piece}: {lines:?}");
    }
}

#[test]
fn wide_table_shrinks_and_wraps_inside_chat_area() {
    let mut a = app();
    a.messages.push(ChatMessage::assistant(
        "| 名称 | 说明 |\n|---|---|\n| 中文名字 | 很长的说明文字，用来检查折行后的对齐情况，再补一点内容 |"
            .to_string(),
    ));
    let (lines, _) = render(&mut a, 36, 24);
    assert_fits(&lines, 36, "超宽表格");
    let flat = squeezed_lines(&lines);
    assert!(flat.contains("很长的说明文字"), "折行不得丢字: {lines:?}");
    assert!(
        table_block(&lines).len() >= 3,
        "应有上下边框与表头分隔线: {lines:?}"
    );
}

#[test]
fn pipes_outside_a_table_stay_plain_text() {
    let mut a = app();
    a.messages.push(ChatMessage::assistant(
        "命令是 cat a | grep b，没有分隔行就不是表格。".to_string(),
    ));
    let (lines, _) = render(&mut a, 50, 16);
    let joined = lines.join("\n");
    assert!(
        !joined.contains('┬'),
        "普通管道文本不应被画成表格: {lines:?}"
    );
    assert!(squeezed(&joined).contains(&squeezed("cat a | grep b")));
}

#[test]
fn table_inside_code_block_is_not_rendered_as_table() {
    let mut a = app();
    a.messages.push(ChatMessage::assistant(
        "```\n| a | b |\n|---|---|\n```".to_string(),
    ));
    let (lines, _) = render(&mut a, 40, 16);
    let joined = lines.join("\n");
    assert!(
        !joined.contains('┬'),
        "代码块内的管道表应保持原文: {lines:?}"
    );
}

#[test]
fn streaming_output_table_renders_too() {
    let mut a = app();
    a.current_output = "| 名称 | 状态 |\n|---|---|\n| alpha | OK |".to_string();
    a.is_generating = true;
    let (lines, _) = render(&mut a, 40, 16);
    let joined = lines.join("\n");
    assert!(
        joined.contains('┬') && joined.contains('└'),
        "流式输出里的表格同样要画成表格: {lines:?}"
    );
    assert!(!joined.contains("|---"), "分隔行不应原样显示: {lines:?}");
}

// ── 补全候选下拉（§9.27）──

#[test]
fn completion_menu_renders_candidates_and_indicator() {
    let mut app = app();
    app.completion = Some(complete::Completion {
        span: (0, 2),
        candidates: vec![
            complete::Candidate {
                label: "@alpha.txt".to_string(),
                desc: String::new(),
            },
            complete::Candidate {
                label: "@beta.md".to_string(),
                desc: "说明列".to_string(),
            },
        ],
        index: 0,
    });
    app.input = "@a".to_string();
    app.cursor_position = 2;
    let (lines, _) = render(&mut app, 100, 24);
    let joined = lines.join("\n");
    assert!(joined.contains("@alpha.txt"), "候选应画进 buffer: {joined}");
    assert!(joined.contains("@beta.md"), "第二候选应可见: {joined}");
    assert!(joined.contains("(1/2)"), "选中行应带滚动指示: {joined}");
}

#[test]
fn completion_menu_scrolls_window_to_selection() {
    let mut app = app();
    let candidates: Vec<complete::Candidate> = (0..8)
        .map(|i| complete::Candidate {
            label: format!("@file{i}.txt"),
            desc: String::new(),
        })
        .collect();
    app.completion = Some(complete::Completion {
        span: (0, 2),
        candidates,
        index: 6,
    });
    app.input = "@f".to_string();
    app.cursor_position = 2;
    let (lines, _) = render(&mut app, 100, 24);
    let joined = lines.join("\n");
    // 窗口对准选中项：file6 可见，file0 滚出窗口
    assert!(joined.contains("@file6.txt"), "选中项应可见: {joined}");
    assert!(!joined.contains("@file0.txt"), "窗口外候选不画: {joined}");
    assert!(joined.contains("(7/8)"), "指示按全局序号: {joined}");
}

/// 极小终端下补全菜单不得 panic / 不得画出越界矩形。
///
/// 回归：旧实现 `rows = total.min(MENU_MAX_ROWS).min(rect.y).max(1)`
/// 先夹 `rect.y` 再 `.max(1)`，破坏了 `rows <= rect.y` 不变量；当对话区被
/// 压成 0 行（`text_rect.y == 1`）时得到 `rows=1`、`y=0`，随后
/// `underline = Rect::new(x, y - 1, ...)` 在 u16 上**下溢**：debug 构建
/// 直接 panic（终端一缩小 TUI 就崩），release 会画出 y=65535 的矩形。
#[test]
fn completion_menu_survives_tiny_terminal_heights() {
    for height in 1..=6u16 {
        let mut app = app();
        app.completion = Some(complete::Completion {
            span: (0, 2),
            candidates: (0..8)
                .map(|i| complete::Candidate {
                    label: format!("@file{i}.txt"),
                    desc: String::new(),
                })
                .collect(),
            index: 3,
        });
        app.input = "@f".to_string();
        app.cursor_position = 2;
        // 只要不 panic 即达标；有空间时还应画出候选
        let (lines, _) = render(&mut app, 40, height);
        assert_eq!(lines.len(), height as usize, "行数应与终端高度一致");
    }
}

#[test]
fn no_completion_menu_when_session_absent() {
    let mut app = app();
    app.input = "普通输入".to_string();
    app.cursor_position = 12;
    let (lines, _) = render(&mut app, 100, 24);
    let joined = lines.join("\n");
    assert!(!joined.contains("(0/0)"), "无会话不画指示: {joined}");
}

// ── 模型选择器（/model 无参）──

#[test]
fn model_picker_renders_numbered_list_with_current_marker() {
    let mut app = app();
    app.model_picker = Some(ModelPicker::new(
        vec!["m-a".to_string(), "m-b".to_string(), "m-c".to_string()],
        vec!["p1".to_string(), "p1".to_string(), "p2".to_string()],
        "p1/m-b".to_string(),
    ));
    let (lines, _) = render(&mut app, 80, 24);
    let joined = lines.join("\n");
    assert!(joined.contains("1. m-a"), "编号列表应渲染: {joined}");
    assert!(joined.contains("2. m-b"), "编号列表应渲染: {joined}");
    assert!(joined.contains("3. m-c"), "编号列表应渲染: {joined}");
    assert!(joined.contains("· p1"), "应标注模型所属提供商: {joined}");
    assert!(joined.contains("· p2"), "应标注模型所属提供商: {joined}");
    assert!(joined.contains("✔"), "当前模型应有 ✔ 标记: {joined}");
    // 标题含 CJK 宽字符（buffer 有填充空格），用 squeezed 断言
    let all = squeezed(&lines.join(""));
    assert!(all.contains("Enter切换"), "底部应提示操作方式: {all}");
    assert!(all.contains("输入搜索"), "应提示可直接输入搜索: {all}");
}

/// `/fork` 选择器：长列表滚动时视口必须**从 scroll_top 开始**且只画 max_rows 行
///
/// 行已在渲染层按 `scroll_top` 手工跳过，若再给 `Paragraph` 加 `scroll`，
/// 内容会整体再上移 scroll_top 行——首行错位、末行被推出。这里锁住首行。
#[test]
fn fork_picker_scrolls_from_scroll_top_without_double_offset() {
    let mut app = app();
    app.messages = (0..20)
        .map(|i| ChatMessage::user(format!("第 {i} 条问题")))
        .collect();
    app.open_fork_picker();
    // 默认光标在最后一条（19）；移到 11，使 max_rows=9 时 scroll_top=3
    for _ in 0..8 {
        app.fork_picker.as_mut().unwrap().cursor -= 1;
    }
    assert_eq!(app.fork_picker.as_ref().unwrap().cursor, 11);

    // 高 14 → max_rows=9；scroll_top = 11+1-9 = 3
    let (lines, _) = render(&mut app, 80, 14);
    let joined = squeezed(&lines.join("\n"));
    // scroll_top 那条（第 3 条，0 基）必须是列表首行：若多加了 Paragraph::scroll，
    // 首行会变成第 6 条，第 3 条被推出视口。
    assert!(
        joined.contains("第3条问题"),
        "scroll_top 行（第 3 条）必须在视口内: {joined}"
    );
    assert!(
        !joined.contains("第0条问题"),
        "第 0 条已被滚出视口: {joined}"
    );
    let cursor = app.fork_picker.as_ref().unwrap().cursor;
    assert!(
        joined.contains(&squeezed(&format!("第{cursor}条问题"))),
        "光标行 {cursor} 必须可见: {joined}"
    );
}

/// 搜索 overlay 浮动条：常驻 i/N 计数 + 查询词，不挡住背景高亮行
/// `/tasks` 只读弹窗：已完成项画绿勾且正文压暗，未完成项画灰圈且正文保持
/// 高对比——两类在真实渲染缓冲里必须可区分（不是只改了状态字段）。
#[test]
fn task_overlay_renders_completed_and_pending_with_distinct_styles() {
    let mut a = app();
    a.handle_app_event(AppEvent::TaskSteps {
        steps: vec![
            "读取代码".to_string(),
            "实现弹窗".to_string(),
            "补测试".to_string(),
        ],
        current: 1,
    });
    a.open_task_overlay();
    // 打开弹窗不写会话历史：查看动作零副作用
    assert!(a.messages.is_empty(), "任务清单弹窗不应写入任何消息");

    a.sync_chat_cache(render::chat_area_width(80, a.side_panel));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|f| {
            render::ui(f, &a);
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    let lines: Vec<String> = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    let joined = squeezed(&lines.join("\n"));

    assert!(joined.contains("任务清单"), "标题: {joined}");
    assert!(joined.contains("已完成1/3"), "计数条: {joined}");
    assert!(joined.contains("待办2"), "剩余数: {joined}");
    assert!(joined.contains("✓1.读取代码"), "已完成行: {joined}");
    assert!(joined.contains("○2.实现弹窗"), "未完成行: {joined}");
    assert!(joined.contains("Esc退出"), "退出提示: {joined}");

    let row_of = |needle: &str| -> usize {
        lines
            .iter()
            .position(|l| squeezed(l).contains(needle))
            .unwrap_or_else(|| panic!("渲染结果里找不到「{needle}」: {joined}"))
    };
    let done_row = row_of("读取代码");
    let pending_row = row_of("实现弹窗");
    let fg_in_row = |y: usize, symbol: &str| -> Option<Color> {
        (0u16..80)
            .find(|&x| buf[(x, y as u16)].symbol() == symbol)
            .map(|x| buf[(x, y as u16)].fg)
    };
    // ✓ = 成功绿；○ = 次要灰
    assert_eq!(
        fg_in_row(done_row, "✓"),
        Some(a.theme.ok),
        "已完成标记应为成功色"
    );
    assert_eq!(
        fg_in_row(pending_row, "○"),
        Some(a.theme.muted),
        "未完成标记应为次要色"
    );
    // 已完成正文压暗、未完成正文保持正文色（明显区别的第二层）
    assert_eq!(
        fg_in_row(done_row, "读"),
        Some(a.theme.muted),
        "已完成正文应压暗"
    );
    assert_eq!(
        fg_in_row(pending_row, "实"),
        Some(a.theme.text),
        "未完成正文应保持高对比"
    );
}

/// 弹窗打开期间快照被 core 替换/清空（新任务开始）：光标可能越界，
/// 渲染必须夹回有效范围，至少把剩余的条目画出来，不能只剩一个空框。
#[test]
fn task_overlay_clamps_cursor_when_snapshot_shrinks() {
    let mut a = app();
    a.handle_app_event(AppEvent::TaskSteps {
        steps: vec!["旧一".to_string(), "旧二".to_string(), "旧三".to_string()],
        current: 1,
    });
    a.open_task_overlay();
    a.handle_app_event(AppEvent::TaskSteps {
        steps: vec!["只剩一项".to_string()],
        current: 0,
    });
    // 模拟光标还停在旧清单的末项（正常按键会夹住，这里直接构造越界态）
    a.task_overlay.as_mut().unwrap().cursor = 2;
    let (lines, _) = render(&mut a, 80, 24);
    let joined = squeezed(&lines.join("\n"));
    assert!(
        joined.contains("只剩一项"),
        "缩短后仍应画出剩余条目: {joined}"
    );
    assert!(!joined.contains("旧三"), "旧清单不应残留: {joined}");
}

/// 目标区固定在任务清单最下方（用户要求）：与步骤间有一条分隔线，
/// 🎯 目标行 + criteria 逐条达成态常显（终端无 hover）；空 evaluations
/// 必须画「未评估」而不是假勾选。
#[test]
fn task_overlay_renders_goal_row_below_steps_with_criteria() {
    let mut a = app();
    a.handle_app_event(AppEvent::TaskSteps {
        steps: vec!["步骤一".to_string(), "步骤二".to_string()],
        current: 1,
    });
    a.handle_app_event(AppEvent::GoalUpdated {
        condition: Some(sinocode_core::goal_evaluator::GoalCondition::custom(
            "修复主循环",
            vec!["测试通过".to_string(), "回归无告警".to_string()],
        )),
        criteria_evaluations: vec![sinocode_core::goal_evaluator::JudgeCriterionEval {
            index: 0,
            met: true,
            reason: "已验证".to_string(),
        }],
    });
    a.open_task_overlay();
    let (lines, _) = render(&mut a, 80, 28);
    let joined = squeezed(&lines.join("\n"));
    assert!(joined.contains("🎯修复主循环"), "目标行: {joined}");
    assert!(joined.contains("✓测试通过（已验证）"), "达成态: {joined}");
    assert!(
        joined.contains("·回归无告警（未评估）"),
        "空 evaluations 不得显示假勾选: {joined}"
    );

    let row_of = |needle: &str| -> usize {
        lines
            .iter()
            .position(|l| squeezed(l).contains(needle))
            .unwrap_or_else(|| panic!("渲染结果里找不到「{needle}」: {joined}"))
    };
    let step_row = row_of("步骤二");
    // 框顶边框也含 ─：分隔线取步骤行之后第一条含 ─ 的行
    let sep_row = lines
        .iter()
        .enumerate()
        .skip(step_row + 1)
        .find(|(_, l)| l.contains('─'))
        .map(|(i, _)| i)
        .unwrap_or_else(|| panic!("步骤行之后找不到分隔线: {joined}"));
    let goal_row = row_of("🎯修复主循环");
    assert!(
        step_row < sep_row && sep_row < goal_row,
        "分隔线应在步骤之后、目标行之前: step={step_row} sep={sep_row} goal={goal_row}"
    );

    // 空清单 + 有目标：跳过空态文案，直接画目标区（无分隔线）
    a.handle_app_event(AppEvent::TaskSteps {
        steps: Vec::new(),
        current: 0,
    });
    let (lines2, _) = render(&mut a, 80, 28);
    let joined2 = squeezed(&lines2.join("\n"));
    assert!(
        joined2.contains("🎯修复主循环"),
        "空清单仍应画目标: {joined2}"
    );
    assert!(
        !joined2.contains("当前没有任务清单"),
        "有目标时不应画空态文案: {joined2}"
    );
}

#[test]
fn task_overlay_empty_state_explains_where_todos_come_from() {
    let mut a = app();
    a.open_task_overlay();
    let (lines, _) = render(&mut a, 80, 24);
    let joined = squeezed(&lines.join("\n"));
    assert!(joined.contains("当前没有任务清单"), "{joined}");
    assert!(joined.contains("todo_write"), "应说明清单来源: {joined}");
    assert!(joined.contains("Esc退出"), "{joined}");
}

/// 弹窗盖住对话区底部时，「回到底部」提示不可点（看不见就不可点）。
#[test]
fn task_overlay_covers_jump_hint() {
    let mut a = app();
    for i in 0..40 {
        a.messages.push(ChatMessage::user(format!("消息{i}")));
    }
    a.scroll_offset = 5;
    a.follow_bottom = false;
    a.open_task_overlay();
    let (_, _, info) = render_with_info(&mut a, 40, 16);
    assert!(
        info.jump_hint.is_none(),
        "任务清单弹窗打开时提示条不可点（被浮层盖住）"
    );
}

#[test]
fn search_overlay_renders_counter_and_query() {
    let mut app = app();
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(
        "alpha beta\nalpha gamma",
    )];
    app.open_search_overlay();
    // 先让 chat_cache 建成（与真实主循环同序），再灌查询词并实时重算
    app.sync_chat_cache(render::chat_area_width(80, app.side_panel));
    if let Some(o) = &mut app.search_overlay {
        o.query = "alpha".to_string();
        o.cursor = 5;
    }
    app.recompute_search_overlay();
    assert_eq!(app.search_matches.len(), 2);
    let (lines, _) = render(&mut app, 80, 24);
    let joined = squeezed(&lines.join("\n"));
    assert!(joined.contains("搜索"), "浮动条标题: {joined}");
    assert!(joined.contains("alpha"), "查询词可见: {joined}");
    assert!(joined.contains("1/2"), "i/N 计数: {joined}");
}

/// 全屏会话树：标题、搜索行、树形行、键位提示都画出来
#[test]
fn session_tree_renders_fullscreen_with_search_line() {
    use chrono::TimeZone;
    use sinocode_core::session::SessionStatus;
    use sinocode_core::session_store::SessionMetadata;
    let dt = chrono::Utc.timestamp_opt(1, 0).unwrap();
    let sessions = vec![SessionMetadata {
        id: "sess-001".into(),
        title: Some("聊聊 TUI".into()),
        created_at: dt,
        updated_at: dt,
        status: SessionStatus::Completed,
        message_count: 5,
        model: "m".into(),
        parent_session_id: None,
        project_root: None,
    }];
    let mut app = app();
    app.handle_app_event(AppEvent::SessionTreeReady { sessions });
    let (lines, _) = render(&mut app, 80, 24);
    let joined = squeezed(&lines.join("\n"));
    assert!(joined.contains("会话树"), "标题: {joined}");
    assert!(joined.contains("搜索"), "搜索行: {joined}");
    assert!(
        joined.contains("sess-001") || joined.contains("聊聊TUI"),
        "会话行: {joined}"
    );
    assert!(
        joined.contains("Enter载入") || joined.contains("Esc退出"),
        "键位提示: {joined}"
    );
}

#[test]
fn merged_status_bar_gives_chat_one_more_row() {
    // 80x24、单行输入框：输入框 3 + 状态栏 1 → 对话区占 24 - 4 = 20 行。
    // 对话区已去掉上边框：整块区域都是内容，最底 1 行留给「回到底部」
    // 提示，所以可见内容行 = 20 - 1 = 19（去掉边框前是 18）。
    let mut a = app();
    a.input_mode = InputMode::Editing;
    let (_, _, info) = render_with_info(&mut a, 80, 24);
    // 无边框后内容矩形就是对话区本身，从屏幕第 1 行起。
    assert_eq!(
        info.chat_inner.y, 0,
        "对话区内容从屏幕第 1 行起（无顶边框）"
    );
    assert_eq!(
        info.chat_inner.height, 20,
        "内容矩形覆盖整个 20 行对话区（最底 1 行预留给提示条）"
    );
    assert_eq!(
        info.viewport_rows, 19,
        "可见内容行 = 20 - 1（去掉顶边框后比原来多 1 行）"
    );
}

// ── 插话：对话区可见原话，且不把给模型的协议包装文本当成用户输入 ──────────

/// 实时回显：插话后对话区立刻出现「⇢ 插话」标记与用户原话
#[test]
fn interjection_is_visible_in_chat_area() {
    let mut a = app();
    a.messages.push(ChatMessage::user("原始需求"));
    a.is_generating = true;
    a.interjections.push(InterjectionEcho {
        text: "方向不对，改用 Rust".to_string(),
        anchor: 1,
    });
    let (lines, _) = render(&mut a, 60, 24);

    // `squeezed` 去掉所有空白，故断言同样按去空白口径比对
    assert!(
        lines.iter().any(|l| squeezed(l).contains("⇢插话")),
        "插话必须有可见标记，否则用户不知道消息去哪了: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| squeezed(l).contains(&squeezed("方向不对，改用 Rust"))),
        "插话原话必须出现在对话区: {lines:?}"
    );
}

/// 历史回放：会话里的插话包装消息渲染成原话，包装里的指令文本不得泄漏
#[test]
fn injected_interjection_history_shows_original_text_only() {
    let mut a = app();
    let wrapped = sinocode_core::soft_interrupt::format_injected_message(&[
        sinocode_core::soft_interrupt::SoftInterrupt {
            content: "把测试也补上".to_string(),
            urgent: false,
            source: sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
            enqueued_at: chrono::Utc::now(),
        },
    ])
    .unwrap()
        + "\n[指令] 你刚收到上述用户插话。请优先处理并明确回应；"
        + "若需调整行为立即调整。回应后继续完成原有未结束任务，"
        + "不要因插话丢失进度，也不要直接结束本轮任务。";

    a.messages.push(ChatMessage::user("原始需求"));
    a.messages.push(ChatMessage::user_injected(&wrapped));
    a.messages.push(ChatMessage::assistant("已补上"));
    let (lines, _) = render(&mut a, 70, 30);

    assert!(
        lines.iter().any(|l| squeezed(l) == "把测试也补上"),
        "历史里的插话要按原话渲染: {lines:?}"
    );
    // 协议文本一个字都不该出现在界面上
    for forbidden in [
        "[用户补充信息]",
        "[指令]",
        "不要直接结束本轮任务",
        "请你优先处理",
    ] {
        assert!(
            !lines.iter().any(|l| squeezed(l).contains(forbidden)),
            "协议文本 {forbidden:?} 不得渲染给用户: {lines:?}"
        );
    }
    // 插话原话只出现一次（历史气泡），不叠加尾部回显
    assert_eq!(
        lines
            .iter()
            .filter(|l| squeezed(l) == "把测试也补上")
            .count(),
        1,
        "同一句插话不得重复渲染: {lines:?}"
    );
}

/// 锚定回显：插话后的输出继续增长时，气泡停在插入位置，不随尾部下移
#[test]
fn interjection_echo_anchors_to_insert_point_as_output_grows() {
    let mut a = app();
    a.messages.push(ChatMessage::user("原始需求"));
    a.interjections.push(InterjectionEcho {
        text: "先补约束：别动公开 API".to_string(),
        anchor: 1,
    });
    a.is_generating = true;

    // 还没有新消息落进历史：实时段兜底可见
    let (lines, _) = render(&mut a, 70, 30);
    assert!(
        lines.iter().any(|l| squeezed(l).contains("⇢插话")),
        "插话发出后立刻可见: {lines:?}"
    );

    // 模型回复落进历史：气泡画在原始需求之后、回复之前
    a.messages.push(ChatMessage::assistant("收到，先看调用点"));
    a.is_generating = false;
    let (lines, _) = render(&mut a, 70, 30);
    let bubble = lines
        .iter()
        .position(|l| squeezed(l).contains("⇢插话"))
        .expect("气泡可见");
    assert!(
        lines
            .iter()
            .any(|l| squeezed(l).contains(&squeezed("先补约束：别动公开 API"))),
        "插话原话必须可见: {lines:?}"
    );
    let user_row = lines
        .iter()
        .position(|l| squeezed(l) == "原始需求")
        .expect("原始需求可见");
    let reply_row = lines
        .iter()
        .position(|l| squeezed(l).contains(&squeezed("收到，先看调用点")))
        .expect("回复可见");
    assert!(
        user_row < bubble && bubble < reply_row,
        "气泡应落在插入点（原始需求之后、回复之前）: {lines:?}"
    );

    // 后续输出继续落进历史：气泡文档行号不动（在视口里随输出上滚）
    a.messages
        .push(ChatMessage::assistant("再补一段更长的输出"));
    let (lines, _) = render(&mut a, 70, 30);
    let bubble_after = lines
        .iter()
        .position(|l| squeezed(l).contains("⇢插话"))
        .expect("气泡可见");
    assert_eq!(
        bubble, bubble_after,
        "后续输出在气泡下方生长，气泡不得被顶到尾部: {lines:?}"
    );
}

/// 回复流式进行中插话：core 先提交正在生成的回复、下一个迭代边界才注入插话，
/// 气泡应排在这条回复之后；之后的流式输出在气泡下方增长，气泡不被顶回底部。
#[test]
fn interjection_echo_during_streaming_lands_after_inflight_reply() {
    let mut a = app();
    a.messages.push(ChatMessage::user("原始需求"));
    a.is_generating = true;
    // 回复在飞（InferenceStarted 已到、回复还没落进 messages）：锚点让位给该回复
    a.reply_in_flight = true;
    a.current_output.push_str("正在生成的第一条回复");
    let anchor = a.display_message_count() + usize::from(a.reply_in_flight);
    a.interjections.push(InterjectionEcho {
        text: "等下再补一个要求".to_string(),
        anchor,
    });

    // 流式期间：气泡画在流式回复之下
    let (lines, _) = render(&mut a, 70, 30);
    let bubble = lines
        .iter()
        .position(|l| squeezed(l).contains("⇢插话"))
        .expect("气泡可见");
    let streaming = lines
        .iter()
        .position(|l| squeezed(l).contains(&squeezed("正在生成的第一条回复")))
        .expect("流式输出可见");
    assert!(
        streaming < bubble,
        "回复进行中插话的气泡应排在流式回复之后: {lines:?}"
    );

    // 回复定稿落进历史：气泡紧跟这条回复
    a.current_output.clear();
    a.reply_in_flight = false;
    a.messages
        .push(ChatMessage::assistant("正在生成的第一条回复"));
    let (lines, _) = render(&mut a, 70, 30);
    let bubble = lines
        .iter()
        .position(|l| squeezed(l).contains("⇢插话"))
        .expect("气泡可见");
    let reply = lines
        .iter()
        .position(|l| squeezed(l) == squeezed("正在生成的第一条回复"))
        .expect("回复可见");
    assert!(reply < bubble, "气泡应排在该回复之后: {lines:?}");

    // 下一条回复开始流式：气泡在新流式输出之上，新 token 在它下面长
    a.current_output.push_str("第二条回复正在生成");
    let (lines, _) = render(&mut a, 70, 30);
    let bubble = lines
        .iter()
        .position(|l| squeezed(l).contains("⇢插话"))
        .expect("气泡可见");
    let streaming = lines
        .iter()
        .position(|l| squeezed(l).contains(&squeezed("第二条回复正在生成")))
        .expect("下一条流式输出可见");
    assert!(
        bubble < streaming,
        "气泡停在插入点、新输出在下方增长: {lines:?}"
    );
}

// ── 状态栏权限显示 ──

#[test]
fn permission_style_maps_mode_to_color() {
    use super::render::permission_style;

    let faint = ratatui::style::Style::default().fg(ratatui::style::Color::DarkGray);
    let dark = super::theme::Theme::dark();
    assert_eq!(
        permission_style("full", faint, dark),
        ratatui::style::Style::default().fg(ratatui::style::Color::Red)
    );
    assert_eq!(
        permission_style("recommended", faint, dark),
        ratatui::style::Style::default().fg(dark.warn)
    );
    assert_eq!(
        permission_style("relaxed", faint, dark),
        ratatui::style::Style::default().fg(dark.ok)
    );
    assert_eq!(
        permission_style("strict", faint, dark),
        faint,
        "严格模式颜色不变"
    );
}

// ── 上滚固定显示上一次用户输入 ──

#[test]
fn sticky_prompt_follows_scrolled_past_user_inputs() {
    use sinocode_models::types::ChatMessage;

    let mut app = app();
    app.messages = vec![
        ChatMessage::user("第一条任务"),
        ChatMessage::assistant("完成"),
        ChatMessage::user("第二条任务"),
    ];
    app.chat_cache.doc.prompt_rows = vec![2, 9];
    app.sticky_prompt = true;
    app.follow_bottom = false;

    assert_eq!(super::render::sticky_prompt_text(&app, 0), None);
    assert_eq!(
        super::render::sticky_prompt_text(&app, 2),
        None,
        "尚未越过该行"
    );
    assert_eq!(
        super::render::sticky_prompt_text(&app, 3).as_deref(),
        Some("第一条任务")
    );
    assert_eq!(
        super::render::sticky_prompt_text(&app, 10).as_deref(),
        Some("第二条任务"),
        "刚上滚时显示最新一次输入"
    );
    assert_eq!(
        super::render::sticky_prompt_text(&app, 5).as_deref(),
        Some("第一条任务"),
        "继续上滚越过更新的指令后切换到更上一次"
    );

    app.sticky_prompt = false;
    assert_eq!(
        super::render::sticky_prompt_text(&app, 5),
        None,
        "下滚后消失"
    );
    app.sticky_prompt = true;
    app.follow_bottom = true;
    assert_eq!(
        super::render::sticky_prompt_text(&app, 5),
        None,
        "回到底部后消失"
    );
}

// ── 底部「子代理工作」面板（2026-12-20 用户要求）──
//
// 位置：输入框之下、状态栏之上；一行一个正在工作的子代理。
// 没有正在工作的子代理时整块 0 行——渲染输出必须与没有该面板时逐字一致。

#[test]
fn subagent_panel_sits_between_input_and_status_bar() {
    let mut a = app();
    let (before, _) = render(&mut a, 80, 24);
    assert!(
        !before.iter().any(|l| l.contains("explore-1")),
        "没有子代理时不得出现面板行"
    );

    a.handle_app_event(AppEvent::SubagentStep {
        name: "explore-1".into(),
        action: "read_file src/a.rs".into(),
        completed: 1,
        total: 3,
    });
    let (during, _) = render(&mut a, 80, 24);
    let row = during
        .iter()
        .position(|l| l.contains("explore-1"))
        .expect("子代理行应出现在底部面板");
    assert_eq!(
        row,
        during.len() - 2,
        "面板紧贴状态栏之上（状态栏占最后一行）"
    );
    // 输入框只画上下两条边线（左右不封闭），下边线是一整行「─」；
    // 面板必须紧贴在这条下边线之下（即「输入行之下、状态栏之上」）。
    let above = during[row - 1].trim_end();
    assert!(
        !above.is_empty() && above.chars().all(|c| c == '─'),
        "面板上一行应是输入框下边线: {above:?}"
    );
    let line = &during[row];
    assert!(
        line.contains("read_file src/a.rs"),
        "行内应含当前动作（动态信息）: {line}"
    );
    assert!(line.contains("1/3"), "行内应含本批进度: {line}");

    // 完成 → 面板收成 0 行，整帧输出与加面板之前逐字一致（恢复原状）
    a.handle_app_event(AppEvent::SubagentFinished {
        name: "explore-1".into(),
    });
    let (after, _) = render(&mut a, 80, 24);
    assert_eq!(after, before, "没有正在工作的子代理时应恢复原状");
}

/// drain_follow_up 覆盖草稿后必须把光标同步到新 input 末尾（tui.rs:2595-2604 回归）。
///
/// 若 send_message 因「本地命令在途」提前返回（该分支不清 input），旧代码保留的
/// 旧草稿光标会超出新 input 的字节长度，下一次 insert_char 的
/// self.input.insert(cursor_position, c) 会 panic。
#[tokio::test]
async fn drain_follow_up_syncs_cursor_after_overwriting_input() {
    let mut app = app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input = "这是一段尚未发送的长草稿".to_string();
    app.cursor_position = app.input.len();
    app.local_command_inflight = true; // send_message 提前返回，不清空 input
    app.queue_push("短".to_string());
    app.is_generating = false;

    app.drain_follow_up(&tx);

    assert_eq!(app.input, "短", "队列消息应覆盖草稿");
    assert_eq!(
        app.cursor_position,
        app.input.len(),
        "光标必须跟随新 input，否则下一次 insert_char 越界 panic"
    );
    app.insert_char('中'); // 证明修复后插入不 panic
}

/// 暂存归档在收口时按「是否仍在权威历史里」去重（手动压缩与引擎路径同口径）。
///
/// core 侧的移除判定在保留段被裁剪/改写时可能偏保守；若把仍在历史里的消息也
/// 并进归档段，同一条内容会在展示序列里出现两次，后续卡片 `msg_index` 再次漂移。
#[test]
fn pending_archived_drops_messages_still_in_history() {
    let mut app = app();
    app.messages.push(ChatMessage::user("仍在历史里"));
    app.handle_app_event(AppEvent::MessagesArchived(vec![
        ChatMessage::user("仍在历史里"),
        ChatMessage::user("真的被压缩掉了"),
    ]));
    assert!(
        app.archived_messages.is_empty(),
        "暂存期间不得提前并入展示归档"
    );

    // 权威历史保留「仍在历史里」，只去掉另一条
    app.handle_app_event(AppEvent::MessagesSynced(vec![ChatMessage::user(
        "仍在历史里",
    )]));

    let archived: Vec<String> = app
        .archived_messages
        .iter()
        .map(|m| m.content.as_text())
        .collect();
    assert_eq!(
        archived,
        vec!["真的被压缩掉了".to_string()],
        "仍在历史里的消息必须剔除，否则展示序列重复计数"
    );
    assert_eq!(app.display_message_count(), 2, "展示序列 = 归档 1 + 实时 1");
}

/// 暂存归档去重同样要覆盖「保留段被压缩收尾改写」的形态。
#[test]
fn pending_archived_drops_rewritten_retained_messages() {
    let mut app = app();
    app.messages.push(ChatMessage::assistant(
        "<summary-start>\n旧总结\n<summary-end>\n收尾正文",
    ));
    app.handle_app_event(AppEvent::MessagesArchived(vec![
        ChatMessage::assistant("<summary-start>\n旧总结\n<summary-end>\n收尾正文"),
        ChatMessage::user("真的被压缩掉了"),
    ]));

    // 权威历史里保留项被改写：摘要块被剥离、正文被裁剪
    app.handle_app_event(AppEvent::MessagesSynced(vec![
        ChatMessage::assistant("收尾正文"),
        ChatMessage::user("本轮新任务"),
    ]));

    let archived: Vec<String> = app
        .archived_messages
        .iter()
        .map(|m| m.content.as_text())
        .collect();
    assert_eq!(
        archived,
        vec!["真的被压缩掉了".to_string()],
        "改写后的保留项仍须剔除，否则归档段与实时段会显示重复"
    );
    assert_eq!(app.display_message_count(), 3, "归档 1 + 实时 2");
}

/// 中途压缩后的卡片挂靠必须按权威历史重新对齐（2026-12-21 用户实测）。
///
/// 现场：长任务在第 N 轮中途触发压缩（`BuildingPrompt` 阶段），压缩把历史前缀
/// 折进摘要并把被移除的旧消息上报给界面；随后本轮推理产出 assistant(tool_calls)
/// 与 `ToolCallStart`。旧实现收到 `MessagesArchived` 就立即把它并入展示归档，
/// 而 `messages` 要到轮末 `MessagesSynced` 才整体替换——于是卡片创建时按
/// 「归档前缀 + 尚未缩短的实时段」算出的 `msg_index` 比真实展示序列偏大，
/// 同步后卡片漂到后面的收尾 `<summary-start>` 总结消息下：用户看到的最后一段
/// 总结里凭空多出一次 `search_files` 工具调用。
///
/// 修复：`MessagesArchived` 先暂存、轮末收口时并入（去重仍在历史里的），
/// 并在 `MessagesSynced` 后按 `assistant.tool_calls[].id` 重新对齐卡片。
#[test]
fn compaction_mid_turn_does_not_move_cards_into_summary() {
    fn call(id: &str, name: &str) -> sinocode_models::types::ToolCall {
        sinocode_models::types::ToolCall {
            id: id.to_string(),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: name.to_string(),
                arguments: "{}".to_string(),
            },
        }
    }

    let mut app = app();
    // 压缩前的历史：一条旧消息（即将被折进摘要）+ 本轮任务
    app.messages.push(ChatMessage::user("旧轮问题"));
    app.messages.push(ChatMessage::user("本轮任务"));

    // ① 中途压缩：core 上报「真正被移除」的旧消息
    app.handle_app_event(AppEvent::MessagesArchived(vec![ChatMessage::user(
        "旧轮问题",
    )]));

    // ② 本轮推理产出发起 search_files 的 assistant，随后 ToolCallStart 建卡
    app.messages.push(ChatMessage::assistant_with_tools(
        "",
        vec![call("c-search", "search_files")],
    ));
    app.handle_app_event(AppEvent::ToolCallStart {
        call_id: "c-search".to_string(),
        name: "search_files".to_string(),
        args: "{}".to_string(),
    });

    // ③ 轮末权威历史整体替换：前缀被折进摘要，末尾多出收尾总结
    app.handle_app_event(AppEvent::MessagesSynced(vec![
        ChatMessage::system("[已压缩历史摘要] 旧轮问题"),
        ChatMessage::user("本轮任务"),
        ChatMessage::assistant_with_tools("", vec![call("c-search", "search_files")]),
        ChatMessage::tool_result("c-search", "命中 3 个文件"),
        ChatMessage::assistant("<summary-start>\n## 结论\n完成\n</summary-end>"),
    ]));

    // 展示序列 = 归档「旧轮问题」+ 实时段「本轮任务 / assistant / 总结」
    assert_eq!(
        app.tool_calls[0].msg_index, 2,
        "卡片必须挂在发起它的 assistant 消息下（旧实现漂到 3 = 总结）"
    );
    assert_eq!(app.archived_messages.len(), 1, "只归档真正被移除的旧消息");
    assert_eq!(app.display_message_count(), 4, "展示序列不得重复计数");

    let doc = super::chat_doc::build(&app, 72);
    let texts: Vec<String> = doc
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
        .collect();
    let separator = texts
        .iter()
        .position(|l| l.contains("══"))
        .expect("总结标记应画分隔线");
    let card_row = doc.card_row("c-search").expect("search_files 卡片应渲染");
    assert!(
        card_row < separator,
        "卡片不得落进收尾总结块: card={card_row}, separator={separator}"
    );
    assert!(
        texts[separator..]
            .iter()
            .all(|l| !l.contains("search_files")),
        "总结块里不得出现工具调用卡片: {:?}",
        &texts[separator..]
    );
}

/// 压缩把发起消息本身裁掉时，卡片落到展示序列之外（不误挂到别的消息下）。
#[test]
fn card_whose_origin_message_was_compacted_away_is_not_reattached() {
    fn call(id: &str) -> sinocode_models::types::ToolCall {
        sinocode_models::types::ToolCall {
            id: id.to_string(),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: "read_file".to_string(),
                arguments: "{}".to_string(),
            },
        }
    }

    let mut app = app();
    app.messages.push(ChatMessage::user("很早的任务"));
    app.messages
        .push(ChatMessage::assistant_with_tools("", vec![call("c-gone")]));
    app.handle_app_event(AppEvent::ToolCallStart {
        call_id: "c-gone".to_string(),
        name: "read_file".to_string(),
        args: "{}".to_string(),
    });

    // 权威历史里已经没有这条 assistant（被摘要吞掉）
    app.handle_app_event(AppEvent::MessagesSynced(vec![
        ChatMessage::system("[已压缩历史摘要] 很早的任务"),
        ChatMessage::assistant("<summary-start>结论</summary-start>"),
    ]));

    assert_eq!(
        app.tool_calls[0].msg_index,
        app.display_message_count(),
        "发起消息已消失的卡片必须落到展示序列之外，不能挂到总结下"
    );
}
