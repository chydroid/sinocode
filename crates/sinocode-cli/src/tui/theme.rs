// =============================================================================
// SinoCode TUI - 主题（借鉴 Pi `theme/` 明暗切换）
// =============================================================================
// 此前配色散落在渲染函数里的 `Color::X` 字面量，换肤只能满文件搜改。这里把
// 语义色收进一张 [`Theme`] 表，渲染层按语义名取色；明暗两套由环境变量
// `SINOCODE_THEME`（`light`/`dark`，默认 dark）选择——终端自身配色已经千差
// 万别，只提供两套足够拉开对比的调子，不做完整调色系统（Pi 的 theme-schema
// 投入产出比低，登记 §9.3）。

use ratatui::style::{Color, Style};

// ── 浅色主题调色板（2026-11-16 重做）──
// 旧版浅色主题只把前景改成 Black，却把背景交给终端；在深色终端里就是
// 「黑字+深底」完全看不见（用户实测反馈）。新版自带一层**暖白**背景
// （Solarized light 的 #FDF6E3，不刺眼），前景全部换成在浅底上可读的
// 深色系；渲染层还有大量为深底写死的颜色字面量，由
// [`light_fg_override`] / [`light_bg_override`] 在整帧落盘前集中兜底。
pub(super) const LIGHT_BG: Color = Color::Rgb(253, 246, 227);
pub(super) const LIGHT_TEXT: Color = Color::Rgb(32, 34, 38);
pub(super) const LIGHT_MUTED: Color = Color::Rgb(110, 112, 116);
pub(super) const LIGHT_BLUE: Color = Color::Rgb(38, 90, 180);
pub(super) const LIGHT_CYAN: Color = Color::Rgb(0, 110, 120);
pub(super) const LIGHT_GREEN: Color = Color::Rgb(20, 110, 50);
pub(super) const LIGHT_RED: Color = Color::Rgb(175, 30, 30);
pub(super) const LIGHT_AMBER: Color = Color::Rgb(140, 100, 0);
pub(super) const LIGHT_MAGENTA: Color = Color::Rgb(150, 40, 140);
pub(super) const LIGHT_BORDER: Color = Color::Rgb(170, 170, 170);

/// 深色主题的思考内容 / 代码注释色：#999（用户反馈 DarkGray 偏暗看不清，
/// 2026-12-19 提亮；终端 256 色下 Indexed(244) 等价，这里直接用 Rgb 保持精确）
pub(super) const MID_GRAY: Color = Color::Rgb(153, 153, 153);

/// TUI 语义配色表
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Theme {
    /// 整屏背景；`None` = 沿用终端自身背景（深色主题）
    ///
    /// 浅色主题必须自带背景：否则深色终端上黑字会完全看不见。
    /// 深色主题保持 `None`，继续跟随用户终端配色（历史行为零变化）。
    pub bg: Option<Color>,
    /// 正文文本
    pub text: Color,
    /// 次要/元信息（时间戳、参数、提示）
    pub muted: Color,
    /// 用户消息
    pub user: Color,
    /// 助手消息
    pub assistant: Color,
    /// 思考内容
    pub thinking: Color,
    /// 代码块正文
    pub code: Color,
    /// 代码块边框
    pub code_border: Color,
    /// 代码块普通文本（token 着色后的基色，与行内代码 `code` 区分）
    pub code_plain: Color,
    /// 代码关键字
    pub code_keyword: Color,
    /// 代码字符串
    pub code_string: Color,
    /// 代码注释
    pub code_comment: Color,
    /// 代码数字
    pub code_number: Color,
    /// 代码函数调用/宏
    pub code_fn: Color,
    /// 代码类型
    pub code_type: Color,
    /// 错误/失败
    pub error: Color,
    /// 警告/进行中
    pub warn: Color,
    /// 成功
    pub ok: Color,
    /// 边框
    pub border: Color,
    /// 搜索当前命中高亮
    pub search_current: Color,
    /// 搜索其它命中高亮
    pub search_other: Color,
}

impl Theme {
    /// 深色（默认，与历史硬编码一致；背景交给终端）
    pub fn dark() -> Self {
        Self {
            bg: None,
            text: Color::White,
            muted: Color::DarkGray,
            user: Color::Green,
            assistant: Color::White,
            thinking: MID_GRAY,
            code: Color::Yellow,
            code_border: Color::DarkGray,
            code_plain: Color::White,
            code_keyword: Color::LightMagenta,
            code_string: Color::Green,
            code_comment: MID_GRAY,
            code_number: Color::Cyan,
            code_fn: Color::LightBlue,
            code_type: Color::Yellow,
            error: Color::Red,
            warn: Color::Yellow,
            ok: Color::Green,
            border: Color::DarkGray,
            search_current: Color::Blue,
            search_other: Color::DarkGray,
        }
    }

    /// 浅色（自带暖白背景，任何终端下都清晰）
    pub fn light() -> Self {
        Self {
            bg: Some(LIGHT_BG),
            text: LIGHT_TEXT,
            muted: LIGHT_MUTED,
            user: LIGHT_GREEN,
            assistant: LIGHT_TEXT,
            thinking: LIGHT_MUTED,
            code: LIGHT_BLUE,
            code_border: LIGHT_BORDER,
            code_plain: LIGHT_TEXT,
            code_keyword: LIGHT_MAGENTA,
            code_string: LIGHT_GREEN,
            code_comment: LIGHT_MUTED,
            code_number: LIGHT_CYAN,
            code_fn: LIGHT_BLUE,
            code_type: LIGHT_MAGENTA,
            error: LIGHT_RED,
            warn: LIGHT_AMBER,
            ok: LIGHT_GREEN,
            border: LIGHT_BORDER,
            // 搜索高亮是**行背景**：浅底上必须用浅色底 + 深字，Blue 底会糊成一片
            search_current: Color::Rgb(255, 224, 130),
            search_other: Color::Rgb(228, 228, 232),
        }
    }

    /// 代码块 token → 主题色（`syntax_highlight::Tok` 的 TUI 端映射）
    ///
    /// REPL 端的 ANSI 映射在 `formatter.rs`，两端语义一致。
    pub fn code_token_style(&self, tok: crate::syntax_highlight::Tok) -> Style {
        use crate::syntax_highlight::Tok;
        let fg = match tok {
            Tok::Plain | Tok::Punct => self.code_plain,
            Tok::Keyword => self.code_keyword,
            Tok::Const => self.code_number,
            Tok::String => self.code_string,
            Tok::Comment => self.code_comment,
            Tok::Number => self.code_number,
            Tok::Fn => self.code_fn,
            Tok::Type => self.code_type,
        };
        Style::default().fg(fg)
    }

    /// 按环境变量选主题（`SINOCODE_THEME=light` 显式浅色；其余深色）
    ///
    /// 优先读配置 `[general].theme`（GUI 设置页与 CLI 同一份 config.toml），
    /// 环境变量只在未设置配置时兜底——此前 TUI 完全不读配置，`/theme` 切换
    /// 也不落盘，重启即回默认，与 GUI 的主题选择互不相认。
    pub fn from_config_and_env(config_theme: Option<&str>) -> Self {
        let value = config_theme
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .or_else(|| std::env::var("SINOCODE_THEME").ok());
        match value {
            Some(v) if v.eq_ignore_ascii_case("light") => Self::light(),
            _ => Self::dark(),
        }
    }

    /// 按环境变量选主题（`SINOCODE_THEME=light` 显式浅色；其余深色）
    pub fn from_env() -> Self {
        Self::from_config_and_env(None)
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

/// 浅色模式下的**前景**兜底重映射（`None` = 原色已可读、保持不变）。
///
/// 渲染层仍有一批为深底写死的颜色字面量（`Color::White` 标题/表格、`Gray`
/// 元信息、`Yellow` 工具名、`Cyan` 焦点标…）。逐个把它们改走主题字段的
/// 改动面过大且易漏，干脆在浅色模式整帧落盘前做一次集中映射：
/// 亮色压到深色、深底专用的白色压到正文色。只改**颜色字面量**，
/// 主题自带色（`Rgb`）与语义正确的彩色一律不动。
pub(super) fn light_fg_override(c: Color) -> Option<Color> {
    use Color::*;
    Some(match c {
        Reset | Black | White => LIGHT_TEXT,
        Gray | DarkGray => LIGHT_MUTED,
        Yellow | LightYellow => LIGHT_AMBER,
        Cyan | LightCyan => LIGHT_CYAN,
        Green | LightGreen => LIGHT_GREEN,
        Red | LightRed => LIGHT_RED,
        Blue | LightBlue => LIGHT_BLUE,
        Magenta | LightMagenta => LIGHT_MAGENTA,
        _ => return None,
    })
}

/// 浅色模式下的**背景**兜底重映射（`None` = 保持不变）。
///
/// - `Reset`：模态层 `Block::style(bg(Reset))` / `Clear` 会打回终端默认底，
///   在浅色画布上会留下深色窟窿 → 填回浅色底。
/// - `DarkGray`：选中态/次要底色在浅底上太重 → 换成浅灰蓝。
/// - diff 的深绿/深红底（`ADDED_BG` / `REMOVED_BG`）→ 换成浅绿/浅红，
///   配 `Theme::light` 的深色 token 前景正好可读（token 前景走同一张
///   override 表）。
pub(super) fn light_bg_override(c: Color) -> Option<Color> {
    use Color::*;
    Some(match c {
        Reset => LIGHT_BG,
        DarkGray => Color::Rgb(210, 216, 228),
        super::render_card::ADDED_BG => Color::Rgb(214, 240, 214),
        super::render_card::REMOVED_BG => Color::Rgb(255, 222, 222),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_is_the_default_and_light_inverts_text() {
        assert_eq!(Theme::default(), Theme::dark());
        assert_eq!(Theme::dark().text, Color::White);
        // 浅色主题自带背景，正文是深色（不是会被深底吞掉的浅色）
        assert_eq!(Theme::light().bg, Some(LIGHT_BG));
        assert!(Theme::light().text != Color::White);
        assert_ne!(Theme::light().text, Theme::dark().text);
        // 两套在正文/次要色上必须区分开，否则切换无意义
        assert_ne!(Theme::dark().muted, Theme::light().muted);
        // 深色主题不得自铺背景（继续跟随终端配色）
        assert_eq!(Theme::dark().bg, None);
    }

    /// 主题来源优先级：配置 `[general].theme` > 环境变量 > 深色默认。
    /// 此前 TUI 只读环境变量，GUI 里选的主题到终端不生效。
    #[test]
    fn theme_prefers_config_over_env() {
        // 配置优先：即使环境变量是 light，配置 dark 就用 dark
        assert_eq!(
            Theme::from_config_and_env(Some("dark")),
            Theme::dark(),
            "配置 dark 应压过环境变量"
        );
        assert_eq!(Theme::from_config_and_env(Some("light")), Theme::light());
        // 大小写与空白宽容
        assert_eq!(Theme::from_config_and_env(Some(" LIGHT ")), Theme::light());
        // 空配置回退环境变量 / 默认深色
        assert_eq!(Theme::from_config_and_env(Some("")), Theme::dark());
        assert_eq!(Theme::from_config_and_env(None), Theme::dark());
    }

    #[test]
    fn semantic_colors_are_not_garish_collisions() {
        let t = Theme::dark();
        // 错误与成功必须可区分（红/绿）
        assert_ne!(t.error, t.ok);
        // 当前命中与其它命中必须可区分
        assert_ne!(t.search_current, t.search_other);
    }

    /// 浅色兜底映射：深底专用的白/灰必须被压深，深色 diff 底必须提亮；
    /// 主题自带的 Rgb 色与 `Reset` 之外未知色保持原样。
    #[test]
    fn light_overrides_rescue_white_and_dark_diff_backgrounds() {
        assert_eq!(light_fg_override(Color::White), Some(LIGHT_TEXT));
        assert_eq!(light_fg_override(Color::Gray), Some(LIGHT_MUTED));
        assert_eq!(light_fg_override(Color::Yellow), Some(LIGHT_AMBER));
        assert_eq!(light_fg_override(Color::Cyan), Some(LIGHT_CYAN));
        // 主题自己的 Rgb 色不该被二次改写
        assert_eq!(light_fg_override(LIGHT_TEXT), None);

        assert_eq!(light_bg_override(Color::Reset), Some(LIGHT_BG));
        assert!(matches!(
            light_bg_override(super::super::render_card::ADDED_BG),
            Some(Color::Rgb(..))
        ));
        assert!(matches!(
            light_bg_override(super::super::render_card::REMOVED_BG),
            Some(Color::Rgb(..))
        ));
        // 浅色底 + 深色文字的徽标（黄底黑字）不该被改
        assert_eq!(light_bg_override(Color::Yellow), None);
    }
}
