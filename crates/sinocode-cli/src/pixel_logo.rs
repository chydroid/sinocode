// =============================================================================
// SinoCode CLI - 像素徽标「代码星芒」（Sino Spark）
// =============================================================================
// 一份 20×16 的像素网格 + 三套调色板，两处消费：
//   1. CLI 启动横幅（`main.rs`）：`ansi_lines()` 输出 20 列 × 8 行 ANSI 文本；
//   2. TUI 空态欢迎页（`tui/render.rs`）：`tui_lines()` 输出 ratatui `Line`。
//
// 图形：八向收尖星芒（暖珊瑚五阶渐变）+ 中心 Teal 方核 + 奶油高光环。
//   - 星芒沿用 Claude 系「放射暖色」的神韵，但用中心方核做自有记忆点：
//     方核既是「中」字框，也是代码框 / 芯片，同时对齐 GUI 的 --accent
//     `#0d9488`，让 CLI / TUI / GUI 三端共用同一套品牌语言。
//   - 与 `.workbuddy/brand/gen_brand.py` 的 `GRID` 同源；改图请同步改那里，
//     再由脚本生成应用图标，避免终端与图标各画一套。
//
// 渲染用半块字符 `▀` / `▄`：一个字符格纵向承载 2 个像素，像素近似正方形
// （终端字符通常 1:2），比整块 `██` 省一半宽高，也比纯 ASCII 更有像素感。
//
// 颜色刻意不用 24 位真彩做 CLI：256 色（xterm）在 Windows Terminal / conhost /
// 各类 SSH 终端上都稳定。TUI 走 `Color::Rgb`（ratatui 直接支持），并针对
// `SINOCODE_THEME=light` 提供压深调色板，避免浅色在白底上糊成一片。
// =============================================================================

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// 徽标宽度（字符列）
pub(crate) const WIDTH: usize = 20;

/// 徽标高度（像素行）
const HEIGHT: usize = 16;

/// 像素网格：`.` 透明，其余字符为调色板下标：
/// `1` 深珊瑚（芒尖）· `2` 珊瑚 · `3` 蜜桃 · `4` 琥珀 ·
/// `5` 奶油高光环 · `T` Teal 方核
const GRID: [&str; HEIGHT] = [
    ".........11.........",
    "...1.....11.....1...",
    "....2....22....2....",
    ".....3..3333..3.....",
    "......3.3333.3......",
    ".......555555.......",
    "....3345TTTT5433....",
    "11223345TTTT54332211",
    "11223345TTTT54332211",
    "....3345TTTT5433....",
    ".......555555.......",
    "......3.3333.3......",
    ".....3..3333..3.....",
    "....2....22....2....",
    "...1.....11.....1...",
    ".........11.........",
];

/// 深色终端调色板（RGB）：暖珊瑚五阶渐变 + Teal 方核
const PALETTE: [(u8, u8, u8); 6] = [
    (184, 74, 58),   // 1 深珊瑚（芒尖）
    (217, 119, 87),  // 2 珊瑚
    (233, 161, 120), // 3 蜜桃
    (242, 192, 120), // 4 琥珀
    (255, 241, 220), // 5 奶油高光环
    (13, 148, 136),  // T Teal 方核（GUI --accent #0d9488）
];

/// 同一调色板的 xterm-256 最近色（CLI 用，由 RGB 欧氏距离计算得出）
const PALETTE_256: [u8; 6] = [131, 173, 180, 216, 230, 30];

/// 浅色终端调色板：整体压深，避免浅色在白底上消失
const PALETTE_LIGHT: [(u8, u8, u8); 6] = [
    (160, 58, 44),   // 1
    (193, 90, 62),   // 2
    (211, 128, 86),  // 3
    (196, 142, 62),  // 4
    (224, 186, 116), // 5
    (10, 112, 104),  // T
];

/// 像素字符 → 调色板下标（`.` 及其它 = 透明）
#[inline]
fn pixel_index(ch: u8) -> Option<usize> {
    match ch {
        b'1' => Some(0),
        b'2' => Some(1),
        b'3' => Some(2),
        b'4' => Some(3),
        b'5' => Some(4),
        b'T' => Some(5),
        _ => None,
    }
}

#[inline]
fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::Rgb(r, g, b)
}

/// CLI 是否该上色（复用 `terminal` 的统一判定，避免两处逻辑分叉）。
pub(crate) fn cli_colors_enabled() -> bool {
    crate::terminal::cli_colors_enabled()
}

/// CLI 横幅用：输出 20 列 × 8 行的 ANSI 文本（每行 20 个显示列）。
///
/// `colored = false` 时退化为单色半块剪影（`▀`/`▄`/`█`），不混入任何转义
/// 序列；三态字符仍能完整表达上下两个像素的有无，星芒轮廓不会糊成实心方块。
/// 两种模式行数与可见宽度完全一致，调用方可以无差别居中。
pub(crate) fn ansi_lines(colored: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(HEIGHT.div_ceil(2));
    let mut y = 0;
    while y < HEIGHT {
        let top = GRID[y].as_bytes();
        let bottom = GRID.get(y + 1).map(|row| row.as_bytes());
        let mut line = String::with_capacity(WIDTH * 8);
        for x in 0..WIDTH {
            let t = pixel_index(top[x]);
            let b = bottom.and_then(|row| pixel_index(row[x]));
            line.push_str(&cell_ansi(t, b, colored));
        }
        out.push(line);
        y += 2;
    }
    out
}

/// 单个字符格的 ANSI 渲染（上半像素 + 下半像素）
fn cell_ansi(top: Option<usize>, bottom: Option<usize>, colored: bool) -> String {
    if !colored {
        // 单色三态：只用字符形状表达像素，不含任何转义序列
        return match (top, bottom) {
            (None, None) => " ".to_string(),
            (Some(_), None) => "▀".to_string(),
            (None, Some(_)) => "▄".to_string(),
            (Some(_), Some(_)) => "█".to_string(),
        };
    }
    match (top, bottom) {
        (None, None) => " ".to_string(),
        (Some(t), None) => format!("\x1b[38;5;{}m▀\x1b[0m", PALETTE_256[t]),
        (None, Some(b)) => format!("\x1b[38;5;{}m▄\x1b[0m", PALETTE_256[b]),
        (Some(t), Some(b)) => format!(
            "\x1b[38;5;{};48;5;{}m▀\x1b[0m",
            PALETTE_256[t], PALETTE_256[b]
        ),
    }
}

/// TUI 欢迎页用：输出 8 行 ratatui `Line`（每行 20 列，全是半块字符）。
///
/// `light = true` 时换用压深的调色板（浅色主题下奶油色会看不见）。
pub(crate) fn tui_lines(light: bool) -> Vec<Line<'static>> {
    let palette: &[(u8, u8, u8); 6] = if light { &PALETTE_LIGHT } else { &PALETTE };
    let mut out = Vec::with_capacity(HEIGHT.div_ceil(2));
    let mut y = 0;
    while y < HEIGHT {
        let top = GRID[y].as_bytes();
        let bottom = GRID.get(y + 1).map(|row| row.as_bytes());
        let mut spans = Vec::with_capacity(WIDTH);
        for x in 0..WIDTH {
            let t = pixel_index(top[x]);
            let b = bottom.and_then(|row| pixel_index(row[x]));
            let span = match (t, b) {
                (None, None) => Span::raw(" "),
                (Some(t), None) => Span::styled("▀", Style::default().fg(rgb(palette[t]))),
                (None, Some(b)) => Span::styled("▄", Style::default().fg(rgb(palette[b]))),
                (Some(t), Some(b)) => Span::styled(
                    "▀",
                    Style::default().fg(rgb(palette[t])).bg(rgb(palette[b])),
                ),
            };
            spans.push(span);
        }
        out.push(Line::from(spans));
        y += 2;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_is_rectangular_and_uses_only_known_pixels() {
        assert_eq!(GRID.len(), HEIGHT);
        for (i, row) in GRID.iter().enumerate() {
            assert_eq!(row.len(), WIDTH, "第 {i} 行宽度应为 {WIDTH}");
            for ch in row.bytes() {
                assert!(
                    ch == b'.' || pixel_index(ch).is_some(),
                    "第 {i} 行出现未知像素: {}",
                    ch as char
                );
            }
        }
    }

    #[test]
    fn grid_is_four_way_symmetric() {
        // 星芒必须四向对称：上下翻转、左右翻转后网格不变
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                assert_eq!(
                    GRID[y].as_bytes()[x],
                    GRID[HEIGHT - 1 - y].as_bytes()[x],
                    "上下不对称 @({x},{y})"
                );
                assert_eq!(
                    GRID[y].as_bytes()[x],
                    GRID[y].as_bytes()[WIDTH - 1 - x],
                    "左右不对称 @({x},{y})"
                );
            }
        }
    }

    #[test]
    fn every_palette_slot_is_used_by_the_grid() {
        // 调色板与网格同步：出现「定义了没人用」的色位通常是改图时漏删
        let used: std::collections::HashSet<usize> = GRID
            .iter()
            .flat_map(|row| row.bytes().filter_map(pixel_index))
            .collect();
        assert_eq!(used.len(), PALETTE.len(), "网格未覆盖全部调色板色位");
        assert_eq!(PALETTE.len(), PALETTE_256.len());
        assert_eq!(PALETTE.len(), PALETTE_LIGHT.len());
    }

    #[test]
    fn teal_core_matches_gui_accent() {
        // 中心方核必须对齐 GUI 的 --accent #0d9488，避免三端品牌色漂移
        assert_eq!(PALETTE[5], (13, 148, 136));
    }

    #[test]
    fn ansi_lines_have_expected_shape_and_plain_mode_has_no_escapes() {
        let plain = ansi_lines(false);
        assert_eq!(plain.len(), HEIGHT.div_ceil(2), "半块渲染应是 8 行");
        for line in &plain {
            assert_eq!(line.chars().count(), WIDTH, "可见宽度必须是 {WIDTH}");
            assert!(!line.contains('\x1b'), "单色模式不得混入转义序列: {line:?}");
        }

        let colored = ansi_lines(true);
        assert_eq!(colored.len(), plain.len());
        assert!(
            colored.iter().any(|l| l.contains("\x1b[38;5;")),
            "彩色模式应使用 256 色转义"
        );
    }

    /// 剥掉 ANSI 转义，只留可见字符，用于校验彩色模式的可见宽度与形状。
    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                // 吃掉 CSI 序列：ESC [ ... 结束于一个字母
                if chars.peek() == Some(&'[') {
                    chars.next();
                    while let Some(&n) = chars.peek() {
                        chars.next();
                        if n.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn colored_lines_match_plain_shape_and_keep_full_width() {
        // 彩色与单色必须「同一张图」：剥离转义后，每格有无像素逐行逐列一致。
        // 注意两者字符不必相同——彩色用 `▀`+前景/背景双色表达上下两个像素，
        // 单色用 `█` 表达「上下都有」，语义等价但字符不同。
        let plain = ansi_lines(false);
        let colored = ansi_lines(true);
        for (i, (p, c)) in plain.iter().zip(&colored).enumerate() {
            let visible = strip_ansi(c);
            assert_eq!(
                visible.chars().count(),
                WIDTH,
                "彩色第 {i} 行可见宽度必须是 {WIDTH}"
            );
            let p_occ: Vec<bool> = p.chars().map(|ch| ch != ' ').collect();
            let c_occ: Vec<bool> = visible.chars().map(|ch| ch != ' ').collect();
            assert_eq!(
                c_occ, p_occ,
                "彩色第 {i} 行的像素占据应与单色剪影一致: {visible:?} vs {p:?}"
            );
        }
    }

    #[test]
    fn plain_mode_keeps_star_outline_not_a_solid_block() {
        // 单色降级要保留星芒轮廓（▀/▄/█ 三态），不能糊成一个实心矩形
        let plain = ansi_lines(false).concat();
        assert!(plain.contains('▀'), "应保留上半块像素");
        assert!(plain.contains('▄'), "应保留下半块像素");
        assert!(plain.contains('█'), "应保留满块像素");
        assert!(
            plain.chars().filter(|&c| c == ' ').count() > 20,
            "星芒之间必须留有负空间，不能是实心块"
        );
    }

    #[test]
    fn colored_palette_uses_only_computed_256_colors() {
        // 防止改图时手填错色号：所有 38;5;N / 48;5;N 的 N 都必须在色板里，
        // 且色板每个色位都真的出现在输出中。
        let mut used = std::collections::HashSet::new();
        for line in ansi_lines(true) {
            // 每段形如 "38;5;131;48;5;173m▀"，取 CSI 参数部分按 ';' 拆开
            for seg in line.split("\x1b[").skip(1) {
                let params: Vec<&str> = seg.split('m').next().unwrap_or("").split(';').collect();
                for w in params.windows(3) {
                    if (w[0] == "38" || w[0] == "48") && w[1] == "5" {
                        if let Ok(v) = w[2].parse::<u8>() {
                            used.insert(v);
                        }
                    }
                }
            }
        }
        for v in &used {
            assert!(
                PALETTE_256.contains(v),
                "出现未定义的 256 色号 {v}，改图时请同步 PALETTE_256"
            );
        }
        assert_eq!(
            used,
            PALETTE_256.iter().copied().collect(),
            "色板应全部被用到"
        );
    }

    #[test]
    fn tui_lines_cover_the_full_logo_width() {
        for light in [false, true] {
            let lines = tui_lines(light);
            assert_eq!(lines.len(), HEIGHT.div_ceil(2));
            for line in &lines {
                let width: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
                assert_eq!(width, WIDTH, "每行应正好 {WIDTH} 列（light={light}）");
            }
        }
    }
}
