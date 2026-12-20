// =============================================================================
// SinoCode CLI - 像素徽标「小机器人」（Robot Buddy, v6）
// =============================================================================
// 一份 20×16 的像素网格 + 两套调色板，三处消费：
//   1. REPL 启动横幅（`main.rs`）：`ansi_banner()` 左像素图标 + 右三行文案并排；
//   2. TUI 空态欢迎页（`tui/render.rs`）：`tui_lines()` 渲染徽标到**独立 Rect**，
//      文案渲染到右侧另一个 Rect——两者物理隔离，避免同行居中导致图标错位；
//   3. 可信沙箱确认标题（`interactive.rs`）：`compact_icon()` 简单图标。
//
// 并排布局：徽标渲染成 8 行半块字符，右侧文案垂直居中（对准脸部），整体
// 正好 8 行——既保留像素机器人的品牌辨识度，又比旧的「8 行图标 + 3 行文案
// 上下堆 11 行」紧凑。REPL 三行连续占第 2~4 行；TUI 在 LOGO 动画播完后
// 逐行显现，三行占第 1/3/5 行（行间各空一行，用户 2026-12-01 要求）。
//
// TUI 与 REPL 的差异：REPL 是普通文本流，所有字符等宽，拼进一行即可对齐；
// TUI 的 `Paragraph` 会按**整行显示宽度**逐行居中，而三行文案宽度不同，
// 徽标 span 拼进同一行时每行被居中偏移不同量，图标会被撕成散块。因此 TUI
// 必须用两个独立 Rect 分渲染，各行绝对坐标对齐。
//
// 图形：上圆下方的头 + 两侧耳罩 + 两条短腿 + 两枚青眼 + 琥珀嘴栅。终端里深色
// 实心身体不可见，所以网格版把头部画成轮廓线，耳朵与腿这两个小部件画实心
// （只有 2~3 格，画成空心环会读成「螃蟹」），眼睛与嘴不变。
//   - 青对齐 GUI 的 --accent 家族，TUI / REPL / GUI 三端同一套品牌语言。
//   - 与 `resources/brand/gen_brand.py` 的归一化几何同源；改图请改生成器。
//
// 渲染用半块字符 `▀` / `▄`：一个字符格纵向承载 2 个像素，像素近似正方形
// （终端字符通常 1:2），比整块 `██` 省一半宽高，也比纯 ASCII 更有像素感。
//
// 启动动画（本文件下半段 `animation_grid` / `SplashAnim`）：REPL 与 TUI 欢迎页
// 共用同一份纯函数帧源，避免两端动画各写一套导致表现分叉。帧序列固定为：
//   马赛克显现（8 帧，tile 逐个揭示 + 轮廓内确定性噪声闪烁）
//   → 跳两下（6 帧，整体上移/落回）
//   → 眨眼两下（5 帧，眼下方像素抹除成眯眼）
//   → 静止（1 帧，等于原始 GRID）
// 共 20 帧 / 90ms ≈ 1.8s。动画只影响展示，不碰任何状态机/输入路径。
// TUI 欢迎页另有空闲彩蛋：静止后第 15 秒「左右转眼」一次（`look_grid`，
// 8 帧 / 120ms ≈ 1s），与第 30 秒重播整段启动动画交替出现。
// =============================================================================

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::time::{Duration, Instant};

/// 徽标宽度（字符列）
pub(crate) const WIDTH: usize = 20;

/// 徽标高度（像素行）；渲染成 `HEIGHT / 2 = 8` 个半块字符行
const HEIGHT: usize = 16;

/// 并排时图标与文案之间的间隔列数（TUI 用它计算两个 Rect 的边界）
pub(crate) const GAP: usize = 2;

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
pub(crate) const TAGLINE_MAIN: &str = "快 · 稳 · 强";
pub(crate) const TAGLINE_SUB: &str = "懂你的编码伙伴";
/// 窄终端副标语退化（TUI 用）。
pub(crate) const TAGLINE_MIN: &str = "快 · 稳 · 强";

/// 并排布局的图标行数（`HEIGHT` 的半块渲染）
pub(crate) const BANNER_ROWS: usize = HEIGHT / 2;

/// 右侧 `right.len()` 行文案在 `BANNER_ROWS` 行里垂直居中的起始行。
/// 3 行文案 → 从第 2 行开始（对准机器人脸部：眼/嘴）。
#[inline]
fn text_top_row(text_rows: usize) -> usize {
    BANNER_ROWS.saturating_sub(text_rows) / 2
}

/// 像素网格类型：高度行、每行 `WIDTH` 字节，字符含义同 `GRID`。
/// 动画帧与静态 GRID 共用此类型，让渲染管线只有一份。
type Grid = [Vec<u8>; HEIGHT];

/// 把静态 `GRID` 复制成可变网格（动画帧的默认基底）。
fn static_grid() -> Grid {
    std::array::from_fn(|y| GRID[y].as_bytes().to_vec())
}

/// 通用 ANSI 渲染：把任意 `Grid` 输出为 8 行 × 20 显示列的文本。
fn render_ansi_grid(grid: &Grid, colored: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(BANNER_ROWS);
    let mut y = 0;
    while y < HEIGHT {
        let top = &grid[y];
        let bottom = grid.get(y + 1);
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

/// CLI 横幅用：输出 20 列 × 8 行的 ANSI 文本（每行 20 个显示列）。
pub(crate) fn ansi_lines(colored: bool) -> Vec<String> {
    render_ansi_grid(&static_grid(), colored)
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

/// 把已渲染的徽标行与右侧文案拼成 REPL 横幅（共 `BANNER_ROWS` 行）。
/// 静态横幅与动画帧共用此排版，保证两者并排布局逐列一致。
///
/// `logo` 是 `ansi_lines` 或 `ansi_animation_frame` 的输出（8 行 × 20 显示列）。
/// `right` 的每一行已由调用方着色（ANSI 转义不计入显示宽度）；文案行数超过
/// 图标行数时截断到 `BANNER_ROWS`，不足则垂直居中。
pub(crate) fn ansi_banner_from_logo(logo: &[String], right: &[String]) -> Vec<String> {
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

/// REPL 横幅：像素徽标在左、文案在右并排，共 `BANNER_ROWS` 行。
pub(crate) fn ansi_banner(colored: bool, right: &[String]) -> Vec<String> {
    ansi_banner_from_logo(&ansi_lines(colored), right)
}

/// 通用 TUI 渲染：把任意 `Grid` 输出为 8 行 ratatui `Line`。
fn render_tui_grid(grid: &Grid, light: bool) -> Vec<Line<'static>> {
    let palette: &[(u8, u8, u8); 2] = if light { &PALETTE_LIGHT } else { &PALETTE };
    let mut out = Vec::with_capacity(BANNER_ROWS);
    let mut y = 0;
    while y < HEIGHT {
        let top = &grid[y];
        let bottom = grid.get(y + 1);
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

/// TUI 欢迎页用：输出 8 行 ratatui `Line`（每行 20 列，全是半块字符）。
pub(crate) fn tui_lines(light: bool) -> Vec<Line<'static>> {
    render_tui_grid(&static_grid(), light)
}

// =============================================================================
// 启动动画：纯函数帧源
// =============================================================================
// 设计约束：
//   - 帧是 `frame: usize` 的纯函数，无随机、无时钟、无 I/O——两端可复现、可单测；
//   - 每帧网格尺寸恒为 20×16，渲染后恒为 8 行 × 20 显示列，REPL 覆盖重绘不残影；
//   - 动画只改「哪些像素可见/什么颜色」，绝不改 WIDTH/HEIGHT/BANNER_ROWS 契约。

/// 马赛克阶段帧数：tile 逐个揭示。
const MOSAIC_FRAMES: usize = 8;
/// 跳跃阶段帧数：整体上移再落回，重复两次。
const BOUNCE_FRAMES: usize = 6;
/// 眨眼阶段帧数：两次「闭—睁」。
const BLINK_FRAMES: usize = 5;
/// 静止阶段帧数：等于原始 GRID，作为动画收尾的稳定态。
const STILL_FRAMES: usize = 1;

/// 动画总帧数（20 帧）。
pub(crate) const ANIM_FRAME_COUNT: usize =
    MOSAIC_FRAMES + BOUNCE_FRAMES + BLINK_FRAMES + STILL_FRAMES;
/// 每帧时长（毫秒）。20 帧 × 90ms ≈ 1.8s。
pub(crate) const ANIM_FRAME_MS: u64 = 90;

/// 右侧文案行数（品牌 / 主标语 / 副标语）。
pub(crate) const TAGLINE_ROWS: usize = 3;

/// 右侧文案逐行显现的间隔：动画播完后每 2 帧出 1 行（180ms）。
/// 用户要求「等 LOGO 动画播放完毕后，右侧文字再逐行出现」。
pub(crate) const TEXT_LINE_MS: u64 = ANIM_FRAME_MS * 2;

/// 马赛克 tile 尺寸（4×4 像素）：20×16 网格切成 5 列 × 4 行 = 20 个 tile。
const TILE: usize = 4;
const TILES_X: usize = WIDTH / TILE;
const TILES_Y: usize = HEIGHT / TILE;
const TILE_COUNT: usize = TILES_X * TILES_Y;

/// tile 揭示顺序：一条固定的打散排列，视觉上「四处浮现」而非逐行扫描。
/// 索引 0..19 各出现一次（测试校验）；马赛克第 f 帧揭示前 `n` 个。
const TILE_ORDER: [usize; TILE_COUNT] = [
    12, 3, 18, 7, 0, 14, 5, 10, 2, 16, 8, 19, 1, 11, 6, 15, 4, 13, 9, 17,
];

/// 跳跃阶段每帧的整体上移像素行数（正值 = 上移）。
/// 两次「抬起—落下」：`1,2,1,0` + `1,2,0`。机器人顶边在 y=3，上移 2 行仍留白。
const BOUNCE_LIFT: [usize; BOUNCE_FRAMES] = [1, 2, 1, 0, 1, 2];

/// 眨眼阶段每帧是否闭眼：闭、睁、闭、睁、睁（两次眨眼，末帧睁眼过渡到静止）。
const BLINK_CLOSED: [bool; BLINK_FRAMES] = [true, false, true, false, false];

/// 眼睛所在的像素坐标（2×2 的两只青眼）：x=7..8 与 11..12，y=6..7。
/// 闭眼时把这 4 列在 y=7 的下半像素抹成透明，半块渲染即「眯眼」。
const EYE_X: [usize; 4] = [7, 8, 11, 12];
const EYE_BOTTOM_Y: usize = 7;
/// 眼睛上沿像素行（与 [`EYE_BOTTOM_Y`] 一起构成 2×2 眼睛）。
const EYE_TOP_Y: usize = EYE_BOTTOM_Y - 1;

/// 生成第 `frame` 帧的像素网格。超界帧号钳到静止帧（防御调用方溢出）。
///
/// 阶段切分：
///   frame < 8                        马赛克显现
///   8 <= frame < 14                  跳两下
///   14 <= frame < 19                 眨眼两下
///   frame >= 19                      静止
pub(crate) fn animation_grid(frame: usize) -> Grid {
    let frame = frame.min(ANIM_FRAME_COUNT - 1);
    let mut grid = static_grid();

    if frame < MOSAIC_FRAMES {
        // 马赛克：未揭示的 tile **整块**（含原本透明的背景）都填确定性噪声，
        // 形成一片青/琥珀闪烁的色块阵；tile 逐个揭示时噪声退去、机器人浮现。
        // 关键点：连背景也撒噪点，单色终端才能看到「方块逐块溶解成图案」的
        // 过程；若只改原本非透明的像素，轮廓从头到尾都在，看起来就是静止。
        let revealed = if frame + 1 >= MOSAIC_FRAMES {
            TILE_COUNT
        } else {
            (frame + 1) * TILE_COUNT / MOSAIC_FRAMES
        };
        let revealed_set: std::collections::HashSet<usize> =
            TILE_ORDER[..revealed].iter().copied().collect();
        for (y, row) in grid.iter_mut().enumerate() {
            for (x, cell) in row.iter_mut().enumerate() {
                let tile = (y / TILE) * TILES_X + (x / TILE);
                if !revealed_set.contains(&tile) {
                    // 确定性伪随机：同一 (x, y, frame) 永远同一结果；相邻帧
                    // 因 frame 参与而变，形成闪烁。用两种品牌色，不引入新色。
                    let h = x
                        .wrapping_mul(37)
                        .wrapping_add(y.wrapping_mul(101))
                        .wrapping_add(frame.wrapping_mul(13));
                    *cell = if (h >> 2) & 1 == 0 { b'E' } else { b'M' };
                }
            }
        }
    } else if frame < MOSAIC_FRAMES + BOUNCE_FRAMES {
        // 跳跃：整幅网格上移 lift 行，顶部空出透明行。
        let lift = BOUNCE_LIFT[frame - MOSAIC_FRAMES];
        let mut shifted = std::array::from_fn(|_| vec![b'.'; WIDTH]);
        for y in lift..HEIGHT {
            shifted[y - lift].copy_from_slice(&grid[y]);
        }
        grid = shifted;
    } else if frame < MOSAIC_FRAMES + BOUNCE_FRAMES + BLINK_FRAMES {
        // 眨眼：抹掉眼睛下半像素，2×2 的方眼变 1 行细线。
        if BLINK_CLOSED[frame - MOSAIC_FRAMES - BOUNCE_FRAMES] {
            for &x in &EYE_X {
                grid[EYE_BOTTOM_Y][x] = b'.';
            }
        }
    }
    // 静止阶段：grid 就是 static_grid()，无需改动。
    grid
}

/// REPL 动画帧：第 `frame` 帧的 8 行 ANSI 文本。
pub(crate) fn ansi_animation_frame(frame: usize, colored: bool) -> Vec<String> {
    render_ansi_grid(&animation_grid(frame), colored)
}

/// TUI 动画帧：第 `frame` 帧的 8 行 `Line`。
pub(crate) fn tui_animation_frame(frame: usize, light: bool) -> Vec<Line<'static>> {
    render_tui_grid(&animation_grid(frame), light)
}

// -----------------------------------------------------------------------------
// 空闲「左右转眼」：欢迎页静止满 15 秒时的一瞥
// -----------------------------------------------------------------------------
// 与启动动画分开成独立帧源：启动动画是「从无到有」的一次性登场（REPL 也播），
// 转眼只属于 TUI 欢迎页的空闲彩蛋，不能塞进 `ANIM_FRAME_COUNT`——否则 REPL
// 横幅会多出 8 帧、总时长翻倍。

/// 每帧眼睛整体的水平偏移：0 = 原位，-1 = 看左，+1 = 看右。
/// 中心 → 看左（3 帧）→ 看右（3 帧）→ 回正，读起来是「左右扫一眼」。
const LOOK_OFFSETS: [i8; 8] = [0, -1, -1, -1, 1, 1, 1, 0];
/// 转眼动画总帧数（8 帧）。
pub(crate) const LOOK_FRAME_COUNT: usize = LOOK_OFFSETS.len();
/// 转眼每帧时长（毫秒）：8 帧 × 120ms ≈ 1s，比启动动画略慢，像真的在转头看。
pub(crate) const LOOK_FRAME_MS: u64 = 120;

/// 生成「左右转眼」第 `step` 步的像素网格：两枚 2×2 眼睛整体水平平移一格，
/// 头部轮廓、耳罩、嘴一律不动。超界步号钳到末帧（防御调用方溢出）。
pub(crate) fn look_grid(step: usize) -> Grid {
    let step = step.min(LOOK_FRAME_COUNT - 1);
    let dx = LOOK_OFFSETS[step];
    let mut grid = static_grid();
    // 先抹掉原位眼睛，再按偏移重画：x=7..8 / 11..12 左右各留 1 列空格，
    // 平移到 6..7 / 10..11 或 8..9 / 12..13 都不会碰到头部轮廓与耳罩。
    for &x in &EYE_X {
        for row in grid[EYE_TOP_Y..=EYE_BOTTOM_Y].iter_mut() {
            row[x] = b'.';
        }
    }
    for &x in &EYE_X {
        let nx = x as i8 + dx;
        debug_assert!((0..WIDTH as i8).contains(&nx), "转眼偏移越出网格");
        for row in grid[EYE_TOP_Y..=EYE_BOTTOM_Y].iter_mut() {
            row[nx as usize] = b'E';
        }
    }
    grid
}

/// TUI「左右转眼」帧：第 `step` 步的 8 行 `Line`。
pub(crate) fn tui_look_frame(step: usize, light: bool) -> Vec<Line<'static>> {
    render_tui_grid(&look_grid(step), light)
}

/// REPL 动画的完整帧序列：每帧是 `BANNER_ROWS` 行横幅（徽标 + 右侧文案）。
/// 调用方逐帧打印并用光标上移覆盖，播完最后一帧即为静态横幅。
pub(crate) fn ansi_animation_banners(colored: bool, right: &[String]) -> Vec<Vec<String>> {
    (0..ANIM_FRAME_COUNT)
        .map(|frame| {
            let logo = ansi_animation_frame(frame, colored);
            ansi_banner_from_logo(&logo, right)
        })
        .collect()
}

/// 空态停留多久无用户输入后重播一次动画（30 秒）。
const IDLE_REPLAY: Duration = Duration::from_secs(30);

/// 空态停留多久后「左右转眼」一次：取重播间隔的一半（30 秒 → 第 15 秒），
/// 让 30 秒周期中间也有一次动态反馈，而不是等满 30 秒才整段重播。
pub(crate) const IDLE_LOOK: Duration = Duration::from_secs(IDLE_REPLAY.as_secs() / 2);

/// 启动徽标的播放状态机（纯逻辑，不含 I/O，便于独立单测）。
///
/// 语义：
///   - 构造即启动一次（`frame = Some(0)`）；
///   - [`Self::tick`] 按 `ANIM_FRAME_MS` 推进帧，播完置 `frame = None`；
///   - 静止后若「停留在欢迎页 + 距最后一次用户输入 ≥ 15 秒」，眼睛左右转一圈；
///   - 再满 30 秒重播整段启动动画；
///   - 任意用户输入调 [`Self::note_input`] 重置空闲计时（不打断正在播的动画）。
#[derive(Debug)]
pub(crate) struct SplashAnim {
    /// `Some(frame)` = 正在播放第 frame 帧；`None` = 静止（展示静态徽标）。
    frame: Option<usize>,
    /// 上次推进帧的时刻（90ms 节流）。
    clock: Instant,
    /// 右侧文案已显示的行数（0 = LOGO 动画仍在播放，`TAGLINE_ROWS` = 全部显示）。
    /// 动画播完的那一帧置 1，之后按 [`TEXT_LINE_MS`] 逐行递增。
    text_reveal: usize,
    /// 上次推进文案逐行显现的时刻。
    text_clock: Instant,
    /// 最后一次用户输入的时刻（空闲重播基准）。
    last_input: Instant,
    /// `Some(step)` = 正在播「左右转眼」第 step 步；`None` = 未在转眼。
    look: Option<usize>,
    /// 上次推进转眼帧的时刻（120ms 节流）。
    look_clock: Instant,
    /// 本轮空闲周期是否已经转过眼：防止 15 秒后每帧都重新触发。
    /// 输入或重播会重置为 `false`，于是每 30 秒周期各转一次。
    look_shown: bool,
    /// 自动重播累计次数（诊断用，测试据此断言「只重播该重播的次数」）。
    replays: u32,
    /// 转眼累计次数（诊断用）。
    looks: u32,
}

impl SplashAnim {
    /// 构造即启动首次动画。
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            frame: Some(0),
            clock: now,
            text_reveal: 0,
            text_clock: now,
            last_input: now,
            look: None,
            look_clock: now,
            look_shown: false,
            replays: 0,
            looks: 0,
        }
    }

    /// 当前应渲染的动画帧；`None` 表示展示静态徽标。
    pub(crate) fn frame(&self) -> Option<usize> {
        self.frame
    }

    /// 当前「左右转眼」帧；`None` 表示未在转眼（展示静态徽标）。
    pub(crate) fn look_frame(&self) -> Option<usize> {
        self.look
    }

    /// 右侧文案当前应显示的行数；`0` 表示 LOGO 动画尚未播完（文案整体隐藏）。
    pub(crate) fn text_reveal(&self) -> usize {
        self.text_reveal
    }

    /// 用户产生了输入（按键/粘贴/鼠标点击）：重置空闲计时。
    /// 刻意不打断正在播放的动画——首次动画该完整播完，用户敲键只是任务开始，
    /// 之后欢迎页因对话区非空而不再显示，动画自然收尾。
    pub(crate) fn note_input(&mut self, now: Instant) {
        self.last_input = now;
        // 新的空闲周期重新允许一次「左右转眼」；正在播的那一瞥不打断。
        self.look_shown = false;
    }

    /// 推进一帧；返回 `true` 表示状态变化、需要重绘。
    ///
    /// `at_welcome`：当前对话区是否处于空态欢迎页。空闲重播/转眼只在此态下发生，
    /// 避免用户离开任务后动画在对话区「凭空重播」。
    pub(crate) fn tick(&mut self, now: Instant, at_welcome: bool) -> bool {
        if let Some(frame) = self.frame {
            if now.duration_since(self.clock) < Duration::from_millis(ANIM_FRAME_MS) {
                return false;
            }
            let next = frame + 1;
            if next >= ANIM_FRAME_COUNT {
                // 播完：静止，第一行文案立即出现，其余行按 TEXT_LINE_MS 逐行跟上。
                self.frame = None;
                self.text_reveal = 1;
                self.text_clock = now;
            } else {
                self.frame = Some(next);
                self.clock = now;
            }
            true
        } else if self.text_reveal < TAGLINE_ROWS {
            // LOGO 动画播完后文字逐行出现（每行一个空行由渲染侧排版）。
            if now.duration_since(self.text_clock) < Duration::from_millis(TEXT_LINE_MS) {
                return false;
            }
            self.text_reveal += 1;
            self.text_clock = now;
            true
        } else if at_welcome && now.duration_since(self.last_input) >= IDLE_REPLAY {
            self.frame = Some(0);
            self.text_reveal = 0; // 重播动画时文案重新隐藏，播完再逐行出现
            self.clock = now;
            // 重播优先于转眼：万一时钟跳变让两者同时到期，先播完整的启动动画，
            // 并结束正在播的那一瞥，避免两套帧源同时画徽标。
            self.look = None;
            self.look_shown = false;
            // 关键：重播本身把空闲基准推到当前时刻。否则 last_input 仍是启动
            // 时刻，重播播完的下一帧又满足 ≥IDLE_REPLAY，导致「播完立刻再播」的死循环。
            self.last_input = now;
            self.replays += 1;
            true
        } else if let Some(step) = self.look {
            // 转眼进行中：按 LOOK_FRAME_MS 推进，播完回到静止。
            if now.duration_since(self.look_clock) < Duration::from_millis(LOOK_FRAME_MS) {
                return false;
            }
            let next = step + 1;
            self.look = if next >= LOOK_FRAME_COUNT {
                None
            } else {
                Some(next)
            };
            self.look_clock = now;
            true
        } else if at_welcome && !self.look_shown && now.duration_since(self.last_input) >= IDLE_LOOK
        {
            // 30 秒周期的正中间（15 秒）：眼睛左右转一圈，给空态一点动态反馈。
            self.look = Some(0);
            self.look_clock = now;
            self.look_shown = true;
            self.looks += 1;
            true
        } else {
            false
        }
    }

    /// 自动重播次数（测试/诊断用）。
    #[cfg(test)]
    pub(crate) fn replays(&self) -> u32 {
        self.replays
    }

    /// 转眼次数（测试/诊断用）。
    #[cfg(test)]
    pub(crate) fn looks(&self) -> u32 {
        self.looks
    }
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
    fn compact_icon_is_a_single_robot_glyph() {
        assert_eq!(compact_icon(), "🤖");
    }

    // ── 启动动画帧源 ──

    #[test]
    fn every_frame_keeps_grid_dimensions_and_known_pixels() {
        for frame in 0..ANIM_FRAME_COUNT {
            let g = animation_grid(frame);
            assert_eq!(g.len(), HEIGHT, "第 {frame} 帧高度不对");
            for (y, row) in g.iter().enumerate() {
                assert_eq!(row.len(), WIDTH, "第 {frame} 帧第 {y} 行宽度不对");
                for &c in row {
                    assert!(
                        c == b'.' || pixel_index(c).is_some(),
                        "第 {frame} 帧出现未知像素 {}",
                        c as char
                    );
                }
            }
        }
    }

    #[test]
    fn tile_order_is_a_full_permutation() {
        let mut seen = std::collections::HashSet::new();
        for &t in &TILE_ORDER {
            assert!(t < TILE_COUNT, "tile 越界: {t}");
            assert!(seen.insert(t), "tile 重复: {t}");
        }
        assert_eq!(seen.len(), TILE_COUNT);
    }

    #[test]
    fn mosaic_starts_noisy_and_ends_full() {
        let base = static_grid();
        let first = animation_grid(0);
        let diff = first
            .iter()
            .zip(base.iter())
            .flat_map(|(a, b)| a.iter().zip(b.iter()))
            .filter(|(a, b)| a != b)
            .count();
        assert!(diff > 0, "马赛克首帧应有像素被噪声改写: {diff}");
        // 未揭示 tile 连背景都填满噪声：首帧可见像素应远多于静态图案，
        // 单色终端也能看到「整片色块阵逐块溶解」而非轮廓始终完整。
        let first_visible = first.iter().flatten().filter(|&&c| c != b'.').count();
        let base_visible = base.iter().flatten().filter(|&&c| c != b'.').count();
        assert!(
            first_visible > base_visible + 40,
            "马赛克首帧应几乎铺满色块: {first_visible} vs 静态 {base_visible}"
        );

        let second = animation_grid(1);
        let frame_diff = first
            .iter()
            .zip(second.iter())
            .flat_map(|(a, b)| a.iter().zip(b.iter()))
            .filter(|(a, b)| a != b)
            .count();
        assert!(frame_diff > 0, "相邻马赛克帧应看到闪烁变化: {frame_diff}");

        assert_eq!(
            animation_grid(MOSAIC_FRAMES - 1),
            base,
            "马赛克末帧应等于静态图案"
        );
    }

    #[test]
    fn bounce_lifts_the_whole_robot_then_lands() {
        let base = static_grid();
        let lifted = animation_grid(MOSAIC_FRAMES + 1);
        let base_top = base
            .iter()
            .position(|r| r.iter().any(|&c| c != b'.'))
            .unwrap();
        let lift_top = lifted
            .iter()
            .position(|r| r.iter().any(|&c| c != b'.'))
            .unwrap();
        assert_eq!(
            base_top - lift_top,
            BOUNCE_LIFT[1],
            "跳起帧应整体上移 lift 行"
        );
        let land_idx = BOUNCE_LIFT.iter().position(|&v| v == 0).unwrap();
        assert_eq!(
            animation_grid(MOSAIC_FRAMES + land_idx),
            base,
            "落地帧应回到静态图案"
        );
    }

    #[test]
    fn blink_hides_eye_bottom_then_restores() {
        let closed = animation_grid(MOSAIC_FRAMES + BOUNCE_FRAMES);
        let open = animation_grid(MOSAIC_FRAMES + BOUNCE_FRAMES + 1);
        for &x in &EYE_X {
            assert_eq!(closed[EYE_BOTTOM_Y][x], b'.', "闭眼帧应抹掉眼睛下半像素");
            assert_ne!(open[EYE_BOTTOM_Y][x], b'.', "睁眼帧应恢复眼睛像素");
        }
        let mut closed_rest = closed.clone();
        let mut open_rest = open.clone();
        for row in [&mut closed_rest, &mut open_rest] {
            for &x in &EYE_X {
                row[EYE_BOTTOM_Y][x] = b'X';
            }
        }
        assert_eq!(closed_rest, open_rest, "眨眼不应改动非眼睛区域");
    }

    #[test]
    fn still_frame_equals_static_and_out_of_range_clamps() {
        let base = static_grid();
        assert_eq!(animation_grid(ANIM_FRAME_COUNT - 1), base);
        assert_eq!(
            animation_grid(ANIM_FRAME_COUNT + 999),
            base,
            "超界帧钳到静止帧"
        );
    }

    #[test]
    fn animation_render_routes_keep_shape() {
        for frame in 0..ANIM_FRAME_COUNT {
            let plain = ansi_animation_frame(frame, false);
            assert_eq!(plain.len(), BANNER_ROWS);
            for line in &plain {
                assert_eq!(line.chars().count(), WIDTH);
                assert!(!line.contains('\x1b'), "单色帧不得混入 ANSI 转义");
            }
            let tui = tui_animation_frame(frame, false);
            assert_eq!(tui.len(), BANNER_ROWS);
        }
        assert_eq!(
            ansi_animation_frame(ANIM_FRAME_COUNT - 1, true),
            ansi_lines(true)
        );
    }

    #[test]
    fn repl_animation_banners_match_static_at_the_end() {
        let right = vec![
            "SinoCode  v1".to_string(),
            TAGLINE_MAIN.to_string(),
            TAGLINE_SUB.to_string(),
        ];
        let frames = ansi_animation_banners(true, &right);
        assert_eq!(frames.len(), ANIM_FRAME_COUNT);
        for frame in &frames {
            assert_eq!(frame.len(), BANNER_ROWS, "每帧都是 8 行横幅");
        }
        assert_eq!(frames.last().unwrap(), &ansi_banner(true, &right));
    }

    #[test]
    fn splash_plays_once_from_construction() {
        let t0 = Instant::now();
        let mut s = SplashAnim::new(t0);
        assert_eq!(s.frame(), Some(0), "构造即启动首次动画");
        assert_eq!(s.text_reveal(), 0, "动画期间文案整体隐藏");

        let mut now = t0;
        for expected in 1..ANIM_FRAME_COUNT {
            now += Duration::from_millis(ANIM_FRAME_MS);
            assert!(s.tick(now, true), "每帧推进都返回需重绘");
            assert_eq!(s.frame(), Some(expected));
            assert_eq!(s.text_reveal(), 0, "动画未播完文案不出现");
        }
        now += Duration::from_millis(ANIM_FRAME_MS);
        assert!(s.tick(now, true), "收尾帧返回需重绘");
        assert_eq!(s.frame(), None, "播完应静止");
        assert_eq!(s.text_reveal(), 1, "播完立即出现第一行文案");
        assert_eq!(s.replays(), 0, "首次播放不算重播");
    }

    #[test]
    fn splash_reveals_taglines_line_by_line_after_logo() {
        let t0 = Instant::now();
        let mut s = SplashAnim::new(t0);
        let step = Duration::from_millis(ANIM_FRAME_MS);
        let mut at = t0 + step;
        while s.frame().is_some() {
            s.tick(at, true);
            at += step;
        }
        assert_eq!(s.frame(), None, "动画应已播完");
        assert_eq!(s.text_reveal(), 1, "动画播完第一行立即出现");

        // 每 TEXT_LINE_MS（2 帧）出一行：90ms 不足、180ms 推进。
        s.tick(at, true);
        at += step;
        assert_eq!(s.text_reveal(), 1, "90ms 不足一行间隔");
        assert!(s.tick(at, true));
        at += step;
        assert_eq!(s.text_reveal(), 2, "180ms 后第二行出现");
        s.tick(at, true);
        at += step;
        assert_eq!(s.text_reveal(), 2, "再 90ms 仍不足一行间隔");
        assert!(s.tick(at, true));
        at += step;
        assert_eq!(s.text_reveal(), TAGLINE_ROWS, "180ms 后第三行出现");
        assert!(!s.tick(at, true), "全部显示后无状态变化");
    }

    #[test]
    fn splash_replays_after_thirty_seconds_idle_at_welcome() {
        let t0 = Instant::now();
        let mut s = SplashAnim::new(t0);
        let mut now = t0 + Duration::from_millis((ANIM_FRAME_COUNT as u64) * ANIM_FRAME_MS);
        while s.frame().is_some() {
            s.tick(now, true);
            now += Duration::from_millis(ANIM_FRAME_MS);
        }
        // 先把文案逐行显现跑完，再校验空闲重播计时（否则下一次 tick 会先推进文案）。
        while s.text_reveal() < TAGLINE_ROWS {
            s.tick(now, true);
            now += Duration::from_millis(ANIM_FRAME_MS);
        }

        // 第 15 秒：先播一次「左右转眼」并播完，避免 29s 那一 tick 抢先触发它。
        let mut look_at = t0 + IDLE_LOOK;
        assert!(s.tick(look_at, true), "满 15 秒应开始左右转眼");
        assert_eq!(s.look_frame(), Some(0));
        while s.look_frame().is_some() {
            look_at += Duration::from_millis(LOOK_FRAME_MS);
            s.tick(look_at, true);
        }
        assert_eq!(s.looks(), 1);
        assert_eq!(s.frame(), None, "转眼不应触发整段重播");

        let just_before = t0 + IDLE_REPLAY - Duration::from_secs(1);
        assert!(!s.tick(just_before, true), "未满 30 秒不重播，也不重复转眼");
        assert_eq!(s.frame(), None);
        assert_eq!(s.look_frame(), None);
        assert!(
            !s.tick(t0 + IDLE_REPLAY + Duration::from_secs(20), false),
            "非欢迎页不重播"
        );
        assert_eq!(s.frame(), None);

        let at_idle = t0 + IDLE_REPLAY;
        assert!(s.tick(at_idle, true), "满 30 秒应重播");
        assert_eq!(s.frame(), Some(0));
        assert_eq!(s.replays(), 1);

        let mut now2 = at_idle;
        while s.frame().is_some() {
            s.tick(now2, true);
            now2 += Duration::from_millis(ANIM_FRAME_MS);
        }
        while s.text_reveal() < TAGLINE_ROWS {
            s.tick(now2, true);
            now2 += Duration::from_millis(ANIM_FRAME_MS);
        }
        assert!(!s.tick(now2, true), "刚播完不该立刻再触发");
        let at_next = at_idle + IDLE_REPLAY + Duration::from_secs(1);
        assert!(s.tick(at_next, true), "再次空闲满 30 秒应再重播");
        assert_eq!(s.replays(), 2);
    }

    #[test]
    fn splash_input_resets_idle_clock() {
        let t0 = Instant::now();
        let mut s = SplashAnim::new(t0);
        // 必须逐帧推进时间：`tick` 每次成功后会把 `clock = now`，连续传同一个
        // `now` 时第二轮就因 `duration_since(clock) < ANIM_FRAME_MS` 返回 false，
        // 帧永远停在第 1 帧——原来的 `while s.frame().is_some()` 于是死循环
        // （实测空转 39 分钟 CPU 仍未退出，直接卡死整个 `cargo test`）。
        let step = Duration::from_millis(ANIM_FRAME_MS);
        let mut at = t0 + step;
        while s.frame().is_some() {
            s.tick(at, true);
            at += step;
        }
        assert_eq!(s.frame(), None);
        while s.text_reveal() < TAGLINE_ROWS {
            s.tick(at, true);
            at += step;
        }

        s.note_input(t0 + Duration::from_secs(20));
        assert!(
            !s.tick(t0 + IDLE_REPLAY, true),
            "输入重置计时后，距输入未满 30 秒不应重播"
        );
        assert!(
            s.tick(t0 + Duration::from_secs(20) + IDLE_REPLAY, true),
            "距输入满 30 秒应重播"
        );
        assert_eq!(s.replays(), 1);
    }

    /// 把启动动画与文案逐行显现跑完，把状态机推进到「静止」。
    fn run_splash_to_still(s: &mut SplashAnim, t0: Instant) -> Instant {
        let step = Duration::from_millis(ANIM_FRAME_MS);
        let mut at = t0 + step;
        while s.frame().is_some() {
            s.tick(at, true);
            at += step;
        }
        while s.text_reveal() < TAGLINE_ROWS {
            s.tick(at, true);
            at += step;
        }
        at
    }

    #[test]
    fn splash_looks_left_right_at_half_idle_once_per_cycle() {
        let t0 = Instant::now();
        let mut s = SplashAnim::new(t0);
        run_splash_to_still(&mut s, t0);

        assert!(
            !s.tick(t0 + IDLE_LOOK - Duration::from_secs(1), true),
            "未满 15 秒不转眼"
        );
        assert_eq!(s.look_frame(), None);

        let mut at = t0 + IDLE_LOOK;
        assert!(s.tick(at, true), "满 15 秒应开始左右转眼");
        assert_eq!(s.look_frame(), Some(0));
        assert_eq!(s.looks(), 1);

        // 逐帧推进：每步都要重绘，且必须按固定帧数播完（防死循环）。
        let mut ticks = 0;
        while s.look_frame().is_some() {
            at += Duration::from_millis(LOOK_FRAME_MS);
            assert!(s.tick(at, true), "转眼期间每步都应重绘");
            ticks += 1;
            assert!(ticks <= LOOK_FRAME_COUNT, "转眼应在固定帧数内结束");
        }
        assert_eq!(ticks, LOOK_FRAME_COUNT);
        assert_eq!(s.looks(), 1);

        assert!(
            !s.tick(at + Duration::from_secs(1), true),
            "同一空闲周期只转眼一次"
        );
        assert_eq!(s.frame(), None, "转眼不触发整段重播");
        assert_eq!(s.replays(), 0);
    }

    #[test]
    fn splash_look_only_in_welcome_state() {
        let t0 = Instant::now();
        let mut s = SplashAnim::new(t0);
        run_splash_to_still(&mut s, t0);

        assert!(
            !s.tick(t0 + IDLE_LOOK + Duration::from_secs(5), false),
            "非欢迎页不转眼"
        );
        assert_eq!(s.look_frame(), None);
        assert_eq!(s.looks(), 0);
    }

    #[test]
    fn splash_input_resets_look_clock() {
        let t0 = Instant::now();
        let mut s = SplashAnim::new(t0);
        run_splash_to_still(&mut s, t0);

        s.note_input(t0 + Duration::from_secs(10));
        assert!(
            !s.tick(t0 + IDLE_LOOK, true),
            "距输入未满 15 秒不转眼（仅 5 秒）"
        );
        assert_eq!(s.look_frame(), None);
        assert!(
            s.tick(t0 + Duration::from_secs(10) + IDLE_LOOK, true),
            "距输入满 15 秒应转眼"
        );
        assert_eq!(s.look_frame(), Some(0));
        assert_eq!(s.looks(), 1);
    }

    #[test]
    fn look_grid_shifts_eyes_only() {
        let base = static_grid();
        let count_e = |g: &Grid| g.iter().flatten().filter(|&&c| c == b'E').count();
        let base_eyes = count_e(&base);

        for (step, &dx) in LOOK_OFFSETS.iter().enumerate() {
            let g = look_grid(step);
            assert_eq!(
                count_e(&g),
                base_eyes,
                "step={step} 转眼只移动眼睛，不增删像素"
            );
            // 眼睛两行以外的像素一律不动（头轮廓/耳罩/嘴/腿）。
            for y in 0..HEIGHT {
                if y == EYE_TOP_Y || y == EYE_BOTTOM_Y {
                    continue;
                }
                assert_eq!(g[y], base[y], "step={step} 第 {y} 行不该被转眼改动");
            }
            // 眼睛两行：耳罩（x<5、x>=15）不动，中段 x=5..15 恰好是整体平移后的眼睛。
            for y in [EYE_TOP_Y, EYE_BOTTOM_Y] {
                for x in 0..5 {
                    assert_eq!(g[y][x], base[y][x], "step={step} 左耳罩不该动");
                }
                for x in 15..WIDTH {
                    assert_eq!(g[y][x], base[y][x], "step={step} 右耳罩不该动");
                }
                let mid: Vec<usize> = (5..15).filter(|&x| g[y][x] == b'E').collect();
                let mut expect: Vec<usize> =
                    EYE_X.iter().map(|&x| (x as i8 + dx) as usize).collect();
                expect.sort_unstable();
                assert_eq!(mid, expect, "step={step} 第 {y} 行眼睛应整体平移 {dx}");
            }
        }
        // 首末帧都是原位，循环回正不跳变。
        assert_eq!(look_grid(0), base);
        assert_eq!(look_grid(LOOK_FRAME_COUNT - 1), base);
    }

    #[test]
    fn look_render_keeps_banner_shape() {
        for step in 0..LOOK_FRAME_COUNT {
            let lines = tui_look_frame(step, false);
            assert_eq!(lines.len(), BANNER_ROWS);
            for line in &lines {
                let width: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
                assert_eq!(width, WIDTH, "step={step} 每行必须 {WIDTH} 显示列");
            }
        }
    }
}
