// =============================================================================
// SinoCode CLI - 像素徽标「小机器人」（Robot Buddy, v5）
// =============================================================================
// 一份 20×16 的像素网格 + 两套调色板，两处消费：
//   1. CLI 启动横幅（`main.rs`）：`ansi_lines()` 输出 20 列 × 8 行 ANSI 文本；
//   2. TUI 空态欢迎页（`tui/render.rs`）：`tui_lines()` 输出 ratatui `Line`。
//
// 图形：上圆下方的头 + 两侧耳罩 + 两条短腿 + 两枚青眼 + 琥珀嘴栅。终端里深色
// 实心身体不可见，所以网格版把头部画成轮廓线，耳朵与腿这两个小部件画实心
// （只有 2~3 格，画成空心环会读成「螃蟹」），眼睛与嘴不变。
//   - 青对齐 GUI 的 --accent 家族，CLI / TUI / GUI 三端同一套品牌语言。
//   - 与 `resources/brand/gen_brand.py` 的归一化几何同源；改图请改生成器，
//     它会同时产出终端网格、应用图标 PNG 和可编辑 SVG 矢量源。
//
// 为什么图标级只留「轮廓 + 两眼 + 一嘴」：这一格只有 20×16。历史几版都栽在
// 细节过多 —— 八向星芒读成米字、折角配三火花在 32px 退回放射状星标。
// 识别靠的是「两亮点 + 一横条」这套最小面部结构；v5 新增的耳朵/腿都是
// 2~3 格的大块外凸，属于外形而非细节，16px 降采样后仍保得住。
//
// 渲染用半块字符 `▀` / `▄`：一个字符格纵向承载 2 个像素，像素近似正方形
// （终端字符通常 1:2），比整块 `██` 省一半宽高，也比纯 ASCII 更有像素感。
//
// 颜色刻意不用 24 位真彩做 CLI：256 色（xterm）在 Windows Terminal / conhost /
// 各类 SSH 终端上都稳定。TUI 走 `Color::Rgb`（ratatui 直接支持），并针对
// `SINOCODE_THEME=light` 提供压深调色板，避免琥珀色在白底上糊成一片。
// =============================================================================

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// 徽标宽度（字符列）
pub(crate) const WIDTH: usize = 20;

/// 徽标高度（像素行）
const HEIGHT: usize = 16;

/// 像素网格：`.` 透明，其余字符为调色板下标：
/// `E` 青（身体轮廓、耳罩、短腿、眼睛）· `M` 琥珀（嘴栅）
///
/// 结构（由 `gen_brand.py` 的归一化几何超采样生成，勿手改）：
/// - 一个大连通块 = 头部轮廓 ∪ 两侧耳罩 ∪ 两条短腿；
/// - 两个 2×2 独立小块 = 眼睛；
/// - 一条 4 格横条 = 嘴。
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
/// 深色终端调色板（RGB）：两色，与 `gen_brand.py` 的 PAL 槽位一一对应
const PALETTE: [(u8, u8, u8); 2] = [
    (20, 184, 166),  // E 青：头部轮廓与眼睛（比 --accent 提亮，保证深底对比）
    (242, 192, 120), // M 琥珀：嘴栅
];

/// 同一调色板的 xterm-256 最近色（CLI 用，由 RGB 欧氏距离计算得出）
const PALETTE_256: [u8; 2] = [37, 216];

/// 浅色终端调色板：青压回品牌 --accent 本值，琥珀压深，避免白底上发飘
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

/// CLI 是否该上色（复用 `terminal` 的统一判定，避免两处逻辑分叉）。
pub(crate) fn cli_colors_enabled() -> bool {
    crate::terminal::cli_colors_enabled()
}

/// CLI 横幅用：输出 20 列 × 8 行的 ANSI 文本（每行 20 个显示列）。
///
/// `colored = false` 时退化为单色半块剪影（`▀`/`▄`/`█`），不混入任何转义
/// 序列；三态字符仍能完整表达上下两个像素的有无，图形轮廓不会糊成实心方块。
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
    let palette: &[(u8, u8, u8); 2] = if light { &PALETTE_LIGHT } else { &PALETTE };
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

    /// 网格中某字符的全部坐标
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

    /// 4 邻域连通分量，按格数降序。
    ///
    /// v5 加了耳罩与短腿后，青色格不再只有「一圈轮廓 + 两枚眼」；用连通性
    /// 才能稳定地区分「身体这一大块」与「两只孤立的 2×2 眼睛」。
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

    /// 两只孤立的 2×2 眼睛（身体是最大的那一块，不在这里）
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
        // 识别核心仍是「两眼 + 一嘴」；v5 额外钉住耳罩与短腿，防止改图时
        // 把小部件糊掉又退回 v4 的「大方块」。
        let comps = components_of(b'E');
        let eyes = eye_components(&comps);
        assert_eq!(
            eyes.len(),
            2,
            "应有两只独立的 2×2 眼睛，实际分量: {comps:?}"
        );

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

        // 身体块 = 头轮廓 ∪ 耳罩 ∪ 腿（三者相连，故是最大的一个连通分量）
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
        // 左右镜像对称是「一张正脸」的前提；上下留白相等保证居中不飘。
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
        assert!(
            (eye_mid - WIDTH as f32 / 2.0).abs() <= 0.5,
            "眼睛应居中：中点 {eye_mid} vs 网格中线 {}",
            WIDTH as f32 / 2.0
        );

        let first = GRID.iter().position(|r| r.contains('E')).unwrap();
        let last = GRID.iter().rposition(|r| r.contains('E')).unwrap();
        assert_eq!(
            first,
            HEIGHT - 1 - last,
            "身体应上下居中：首行 {first} / 末行 {last}"
        );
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
    fn teal_matches_gui_accent() {
        // 浅色主题直接用品牌 --accent #0d9488；深色主题提亮一档保证深底对比，
        // 两者必须同源，避免三端品牌色漂移。
        assert_eq!(PALETTE_LIGHT[0], (13, 148, 136));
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
    fn plain_mode_keeps_mark_outline_not_a_solid_block() {
        // 单色降级要保留图形轮廓（▀/▄/█ 三态），不能糊成一个实心矩形
        let plain = ansi_lines(false).concat();
        assert!(plain.contains('▀'), "应保留上半块像素");
        assert!(plain.contains('▄'), "应保留下半块像素");
        assert!(plain.contains('█'), "应保留满块像素");
        assert!(
            plain.chars().filter(|&c| c == ' ').count() > 20,
            "头部内部必须留有负空间，不能是实心块"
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
