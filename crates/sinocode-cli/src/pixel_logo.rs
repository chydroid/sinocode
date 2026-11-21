// =============================================================================
// SinoCode CLI - 像素徽标「小机器人」（Robot Buddy, v5）
// =============================================================================
// 一份 20×16 的像素网格 + 两套调色板，三处消费：
//   1. REPL 启动横幅（`main.rs`）：`ansi_banner()` 左像素图标 + 右三行文案并排；
//   2. TUI 空态欢迎页（`tui/render.rs`）：`tui_banner()` 同款左右并排；
//   3. 可信沙箱确认标题（`interactive.rs`）：`compact_icon()` 简单图标。
//
// 并排布局：徽标渲染成 8 行半块字符，右侧文案垂直居中到第 2~5 行（对准脸部），
// 整体正好 8 行——既保留像素机器人的品牌辨识度，又比旧的「8 行图标 + 3 行
// 文案上下堆 11 行」紧凑。
//
// 图形：上圆下方的头 + 两侧耳罩 + 两条短腿 + 两枚青眼 + 琥珀嘴栅。终端里深色
// 实心身体不可见，所以网格版把头部画成轮廓线，耳朵与腿这两个小部件画实心
// （只有 2~3 格，画成空心环会读成「螃蟹」），眼睛与嘴不变。
//   - 青对齐 GUI 的 --accent 家族，TUI / REPL / GUI 三端同一套品牌语言。
//   - 与 `resources/brand/gen_brand.py` 的归一化几何同源；改图请改生成器。
//
// 渲染用半块字符 `▀` / `▄`：一个字符格纵向承载 2 个像素，像素近似正方形
// （终端字符通常 1:2），比整块 `██` 省一半宽高，也比纯 ASCII 更有像素感。
// =============================================================================

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// 徽标宽度（字符列）
pub(crate) const WIDTH: usize = 20;

/// 徽标高度（像素行）；渲染成 `HEIGHT / 2 = 8` 个半块字符行
const HEIGHT: usize = 16;

/// 并排时图标与文案之间的间隔列数
const GAP: usize = 2;

/// 像素网格：`.` 透明，其余字符为调色板下标：
/// `E` 青（身体轮廓、耳罩、短腿、眼睛）· `M` 琥珀（嘴栅）
const GRID: [&str; HEIGHT] = [
    "....................",
    "....................",
    "....................",
    ".....EEEEEEEEEE.....",
    "....E..........E....",
    "....E..........E....",
    "..EEE..EE..EE..EEE..",
    ".EEEE..EE..EE..EEEE.",
    "..EEE..........EEE..",
    "....E...MMMM...E....",
    "....EEEEEEEEEEEE....",
    "......EEE..EEE......",
    "......EEE..EEE......",
    "....................",
    "....................",
    "....................",
];
/// 深色终端调色板（RGB）
const PALETTE: [(u8, u8, u8); 2] = [
    (20, 184, 166),  // E 青
    (242, 192, 120), // M 琥珀
];

/// 同一调色板的 xterm-256 最近色（CLI 用）
const PALETTE_256: [u8; 2] = [37, 216];

/// 浅色终端调色板
const PALETTE_LIGHT: [(u8, u8, u8); 2] = [(13, 148, 136), (196, 142, 62)];

/// 像素字符 → 调色板下标（`.` 及其它 = 透明）
#[inline]
fn pixel_index(ch: u8) -> Option<usize> {
    match ch {
        b'E' => Some(0),
        b'M' => Some(1),
        _ => None,
    }
}

#[inline]
fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::Rgb(r, g, b)
}

/// CLI 是否该上色（复用 terminal 的统一判定，避免两处逻辑分叉）。
pub(crate) fn cli_colors_enabled() -> bool {
    crate::terminal::cli_colors_enabled()
}

/// 可信沙箱确认标题用的简单图标（单字形）。
pub(crate) fn compact_icon() -> &'static str {
    "🤖"
}

/// 品牌文案（三行，右侧并排显示）。主/副标语与 TUI 共用同一份。
pub(crate) const TAGLINE_MAIN: &str = "中国人的编码神器";
pub(crate) const TAGLINE_SUB: &str = "快 · 稳 · 懂你的编码伙伴";
/// 窄终端副标语退化（TUI 用）。
pub(crate) const TAGLINE_MIN: &str = "中国人的编码神器";

/// 并排布局的图标行数（`HEIGHT` 的半块渲染）
pub(crate) const BANNER_ROWS: usize = HEIGHT / 2;

/// 右侧 `right.len()` 行文案在 `BANNER_ROWS` 行里垂直居中的起始行。
/// 3 行文案 → 从第 2 行开始（对准机器人脸部：眼/嘴）。
#[inline]
fn text_top_row(text_rows: usize) -> usize {
    BANNER_ROWS.saturating_sub(text_rows) / 2
}

/// CLI 横幅用：输出 20 列 × 8 行的 ANSI 文本（每行 20 个显示列）。
pub(crate) fn ansi_lines(colored: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(BANNER_ROWS);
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

/// REPL 横幅：像素徽标在左、文案在右并排，共 `BANNER_ROWS` 行。
///
/// `right` 的每一行已由调用方着色（ANSI 转义不计入显示宽度）；文案行数超过
/// 图标行数时截断到 `BANNER_ROWS`，不足则垂直居中。
pub(crate) fn ansi_banner(colored: bool, right: &[String]) -> Vec<String> {
    let logo = ansi_lines(colored);
    let top = text_top_row(right.len());
    let gap = " ".repeat(GAP);
    (0..logo.len())
        .map(|i| {
            let text = if i >= top {
                right.get(i - top).map(String::as_str).unwrap_or("")
            } else {
                ""
            };
            format!("{}{gap}{text}", logo[i])
        })
        .collect()
}

/// TUI 欢迎页用：输出 8 行 ratatui `Line`（每行 20 列，全是半块字符）。
pub(crate) fn tui_lines(light: bool) -> Vec<Line<'static>> {
    let palette: &[(u8, u8, u8); 2] = if light { &PALETTE_LIGHT } else { &PALETTE };
    let mut out = Vec::with_capacity(BANNER_ROWS);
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

/// TUI 横幅：像素徽标在左、文案在右并排，共 `BANNER_ROWS` 行。
///
/// 右侧每行是一个 `Line`（调用方已设好样式）；这里把徽标 span 与文案 span
/// 拼进同一行，使两者水平对齐。
pub(crate) fn tui_banner(light: bool, right: &[Line<'static>]) -> Vec<Line<'static>> {
    let logo = tui_lines(light);
    let top = text_top_row(right.len());
    (0..logo.len())
        .map(|i| {
            let mut spans = logo[i].spans.clone();
            spans.push(Span::raw(" ".repeat(GAP)));
            if i >= top {
                if let Some(line) = right.get(i - top) {
                    spans.extend(line.spans.iter().cloned());
                }
            }
            Line::from(spans)
        })
        .collect()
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

    fn cells_of(ch: u8) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (y, row) in GRID.iter().enumerate() {
            for (x, c) in row.bytes().enumerate() {
                if c == ch {
                    out.push((x, y));
                }
            }
        }
        out
    }

    fn components_of(ch: u8) -> Vec<Vec<(usize, usize)>> {
        let mut remaining: std::collections::HashSet<(usize, usize)> =
            cells_of(ch).into_iter().collect();
        let mut comps = Vec::new();
        while let Some(&seed) = remaining.iter().next() {
            remaining.remove(&seed);
            let mut stack = vec![seed];
            let mut comp = Vec::new();
            while let Some((x, y)) = stack.pop() {
                comp.push((x, y));
                let neighbours = [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ];
                for n in neighbours {
                    if n.0 < WIDTH && n.1 < HEIGHT && remaining.remove(&n) {
                        stack.push(n);
                    }
                }
            }
            comps.push(comp);
        }
        comps.sort_by_key(|a| std::cmp::Reverse(a.len()));
        comps
    }

    fn eye_components(comps: &[Vec<(usize, usize)>]) -> Vec<&Vec<(usize, usize)>> {
        comps
            .iter()
            .filter(|c| {
                if c.len() != 4 {
                    return false;
                }
                let xs: Vec<usize> = c.iter().map(|p| p.0).collect();
                let ys: Vec<usize> = c.iter().map(|p| p.1).collect();
                xs.iter().max().unwrap() - xs.iter().min().unwrap() + 1 == 2
                    && ys.iter().max().unwrap() - ys.iter().min().unwrap() + 1 == 2
            })
            .collect()
    }

    #[test]
    fn robot_has_two_eyes_one_mouth_two_ears_and_two_legs() {
        let comps = components_of(b'E');
        let eyes = eye_components(&comps);
        assert_eq!(eyes.len(), 2, "应有两只独立的 2×2 眼睛: {comps:?}");
        let mouth = cells_of(b'M');
        assert!(!mouth.is_empty(), "缺少嘴栅");
        let mouth_row = mouth[0].1;
        assert!(mouth.iter().all(|c| c.1 == mouth_row), "嘴必须是一条横条");
        let mut mx: Vec<usize> = mouth.iter().map(|c| c.0).collect();
        mx.sort_unstable();
        assert_eq!(
            mx.last().unwrap() - mx.first().unwrap() + 1,
            mx.len(),
            "嘴条不应断裂"
        );
        let eye_bottom = eyes
            .iter()
            .flat_map(|e| e.iter().map(|c| c.1))
            .max()
            .unwrap();
        assert!(mouth_row > eye_bottom, "嘴应在眼睛下方");
        let body = &comps[0];
        assert!(body.len() > 20, "身体轮廓不应碎成小块: {}", body.len());
        let left_ear = body
            .iter()
            .filter(|&&(x, y)| x <= 3 && (5..=9).contains(&y))
            .count();
        let right_ear = body
            .iter()
            .filter(|&&(x, y)| x >= WIDTH - 4 && (5..=9).contains(&y))
            .count();
        assert!(left_ear > 0 && right_ear > 0, "两侧耳罩应凸出头部轮廓");
        assert_eq!(left_ear, right_ear, "耳罩应左右对称");
        let left_leg = body
            .iter()
            .filter(|&&(x, y)| y >= 11 && x < WIDTH / 2)
            .count();
        let right_leg = body
            .iter()
            .filter(|&&(x, y)| y >= 11 && x >= WIDTH / 2)
            .count();
        assert!(left_leg >= 4 && right_leg >= 4, "应有两条可辨的短腿");
        assert_eq!(left_leg, right_leg, "短腿应左右对称");
    }

    #[test]
    fn robot_is_symmetric_and_centred() {
        for (y, row) in GRID.iter().enumerate() {
            let b = row.as_bytes();
            for x in 0..WIDTH {
                assert_eq!(b[x], b[WIDTH - 1 - x], "第 {y} 行第 {x} 列不左右对称");
            }
        }
        let comps = components_of(b'E');
        let eyes = eye_components(&comps);
        let xs: Vec<usize> = eyes.iter().flat_map(|e| e.iter().map(|c| c.0)).collect();
        let eye_mid = (xs.iter().min().unwrap() + xs.iter().max().unwrap() + 1) as f32 / 2.0;
        assert!((eye_mid - WIDTH as f32 / 2.0).abs() <= 0.5, "眼睛应居中");
        let first = GRID.iter().position(|r| r.contains('E')).unwrap();
        let last = GRID.iter().rposition(|r| r.contains('E')).unwrap();
        assert_eq!(first, HEIGHT - 1 - last, "身体应上下居中");
    }

    #[test]
    fn every_palette_slot_is_used_by_the_grid() {
        let used: std::collections::HashSet<usize> = GRID
            .iter()
            .flat_map(|row| row.bytes().filter_map(pixel_index))
            .collect();
        assert_eq!(used.len(), PALETTE.len(), "网格未覆盖全部调色板色位");
        assert_eq!(PALETTE.len(), PALETTE_256.len());
        assert_eq!(PALETTE.len(), PALETTE_LIGHT.len());
    }

    #[test]
    fn teal_matches_gui_accent() {
        assert_eq!(PALETTE_LIGHT[0], (13, 148, 136));
    }

    #[test]
    fn ansi_lines_have_expected_shape() {
        let plain = ansi_lines(false);
        assert_eq!(plain.len(), BANNER_ROWS, "半块渲染应是 8 行");
        for line in &plain {
            assert_eq!(line.chars().count(), WIDTH, "可见宽度必须是 {WIDTH}");
            assert!(!line.contains('\x1b'), "单色模式不得混入转义序列: {line:?}");
        }
        let colored = ansi_lines(true);
        assert_eq!(colored.len(), plain.len());
        assert!(colored.iter().any(|l| l.contains("\x1b[38;5;")));
    }

    #[test]
    fn ansi_banner_puts_text_to_the_right_of_the_logo() {
        let right = vec![
            "SinoCode  v1".to_string(),
            TAGLINE_MAIN.to_string(),
            TAGLINE_SUB.to_string(),
        ];
        let banner = ansi_banner(false, &right);
        assert_eq!(banner.len(), BANNER_ROWS, "并排后仍是 8 行");
        // 3 行文案垂直居中到第 2/3/4 行
        assert_eq!(
            banner[2].chars().skip(WIDTH + GAP).collect::<String>(),
            right[0]
        );
        assert_eq!(
            banner[3].chars().skip(WIDTH + GAP).collect::<String>(),
            right[1]
        );
        assert_eq!(
            banner[4].chars().skip(WIDTH + GAP).collect::<String>(),
            right[2]
        );
        assert_eq!(banner[0].chars().skip(WIDTH + GAP).collect::<String>(), "");
    }

    #[test]
    fn tui_banner_puts_text_to_the_right_of_the_logo() {
        let right = vec![
            Line::from("SinoCode  v1"),
            Line::from(TAGLINE_MAIN),
            Line::from(TAGLINE_SUB),
        ];
        let banner = tui_banner(false, &right);
        assert_eq!(banner.len(), BANNER_ROWS);
        // 每行 = 徽标 span（半块字符/空格）+ 间隔 + 文案 span；剥掉徽标与间隔后
        // 只剩右侧文案。徽标固定 WIDTH 列 + GAP 列，直接从拼接串尾部取文案部分。
        let text_of = |line: &Line<'static>| -> String {
            let all: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            all.chars().skip(WIDTH + GAP).collect()
        };
        assert_eq!(text_of(&banner[2]), "SinoCode  v1");
        assert!(text_of(&banner[3]).contains(TAGLINE_MAIN));
        assert!(text_of(&banner[4]).contains(TAGLINE_SUB));
        assert_eq!(text_of(&banner[0]), "", "首行只有图标无文案");
    }

    #[test]
    fn compact_icon_is_a_single_robot_glyph() {
        assert_eq!(compact_icon(), "🤖");
    }
}
