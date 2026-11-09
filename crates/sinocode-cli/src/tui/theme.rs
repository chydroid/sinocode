// =============================================================================
// SinoCode TUI - 主题（借鉴 Pi `theme/` 明暗切换）
// =============================================================================
// 此前配色散落在渲染函数里的 `Color::X` 字面量，换肤只能满文件搜改。这里把
// 语义色收进一张 [`Theme`] 表，渲染层按语义名取色；明暗两套由环境变量
// `SINOCODE_THEME`（`light`/`dark`，默认 dark）选择——终端自身配色已经千差
// 万别，只提供两套足够拉开对比的调子，不做完整调色系统（Pi 的 theme-schema
// 投入产出比低，登记 §9.3）。

use ratatui::style::{Color, Style};

/// TUI 语义配色表
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Theme {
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
    /// 深色（默认，与历史硬编码一致）
    pub fn dark() -> Self {
        Self {
            text: Color::White,
            muted: Color::DarkGray,
            user: Color::Green,
            assistant: Color::White,
            thinking: Color::DarkGray,
            code: Color::Yellow,
            code_border: Color::DarkGray,
            code_plain: Color::White,
            code_keyword: Color::LightMagenta,
            code_string: Color::Green,
            code_comment: Color::DarkGray,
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

    /// 浅色（浅底终端：正文改深色，避免浅字看不见）
    pub fn light() -> Self {
        Self {
            text: Color::Black,
            muted: Color::Gray,
            user: Color::Green,
            assistant: Color::Black,
            thinking: Color::Gray,
            code: Color::Blue,
            code_border: Color::Gray,
            code_plain: Color::Black,
            code_keyword: Color::Magenta,
            code_string: Color::Green,
            code_comment: Color::Gray,
            code_number: Color::Cyan,
            code_fn: Color::Blue,
            code_type: Color::Magenta,
            error: Color::Red,
            warn: Color::Yellow,
            ok: Color::Green,
            border: Color::Gray,
            search_current: Color::Blue,
            search_other: Color::Gray,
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
    pub fn from_env() -> Self {
        match std::env::var("SINOCODE_THEME") {
            Ok(v) if v.eq_ignore_ascii_case("light") => Self::light(),
            _ => Self::dark(),
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_is_the_default_and_light_inverts_text() {
        assert_eq!(Theme::default(), Theme::dark());
        assert_eq!(Theme::dark().text, Color::White);
        assert_eq!(Theme::light().text, Color::Black);
        // 两套在正文/次要色上必须区分开，否则切换无意义
        assert_ne!(Theme::dark().muted, Theme::light().muted);
    }

    #[test]
    fn semantic_colors_are_not_garish_collisions() {
        let t = Theme::dark();
        // 错误与成功必须可区分（红/绿）
        assert_ne!(t.error, t.ok);
        // 当前命中与其它命中必须可区分
        assert_ne!(t.search_current, t.search_other);
    }
}
