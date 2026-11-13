# -*- coding: utf-8 -*-
"""SinoCode 品牌资产生成器 v4：机器人头（Robot Face）。

一份归一化几何，三处消费，**不再各画一套**：
  1. 终端 20×16 半块字符网格（`crates/sinocode-cli/src/pixel_logo.rs` 的 `GRID`）；
  2. 应用图标源图 `app-icon.png`（1024）/ `logo-256.png`（256，透明底）；
  3. 可编辑矢量 `brand-mark.svg`（供 Ardot 画布、文档、前端复用）。

设计：**头部就是图标底板本身**，不做「底板里再套一个头」的嵌套 ——
16px 下嵌套图形必然糊。头部为深色圆角方，横贯上半部一条面罩（屏幕脸），
面罩内两枚亮青方眼，下方三条琥珀短栅作嘴。

三段信息的分工是刻意的：
  - 面罩提供「这是屏幕 / 机器」的结构，16px 下会糊掉，可以牺牲；
  - 眼睛和嘴是识别核心，2 个亮点 + 1 条暖色，任何尺寸都必须保住；
  - 头部轮廓负责「这是一张脸」，靠外形而不是细节。

历史与取舍（别再走回头路）：
  - v1 八向等分星芒 + 居中方核 → 读成米字 / 罗盘，静态且无产品语义；
  - v2 折角 `>` + 三火花 → 344px 好看，32/16px 因火花与两臂共线又退回放射状；
  - v3 折角 `>` + 光标块 → 全尺寸可读，但过于通用，且不像「一个角色」。
  - 更早还试过卡通小机器人，被否的理由是偏「可爱」——所以本版刻意做成
    **技术感的屏幕脸**：纯几何、无腮红、无渐变脸，颜色只用深蓝 / 青 / 琥珀。

终端版差异：深色终端里实心深蓝头不可见，故 `sample_grid()` 把头部画成
**轮廓线**（Teal），眼睛与嘴不变。同一份几何，两种渲染，不另画一套。

纯标准库，不依赖 Pillow / ImageMagick。在本目录执行::

    python gen_brand.py      # 生成 PNG + SVG，并打印终端网格供 Rust 同步
    python sim_terminal.py   # 终端半块字符渲染模拟 terminal_sim.png

用 1024 源图重导出全套应用图标（在 gui/ 下执行）::

    npx tauri icon ../resources/brand/app-icon.png

`logo-256.png` 即 `gui/public/logo.png`（透明背景）。
"""
import zlib, struct, math, os

OUT = os.path.dirname(os.path.abspath(__file__))
W, H = 20, 16

# ── 品牌色板 ─────────────────────────────────────────────────────
# 只用三个颜色：深蓝头部（品牌底）/ 青面罩与眼（GUI --accent 家族）/ 琥珀嘴
PAL = {
    'H': (13, 20, 33),    # 头部深蓝（与图标底板同色）
    'V': (30, 45, 68),    # 面罩：比头部略亮一档，靠明度差分层
    'E': (20, 184, 166),  # 青：面罩描边与眼睛（比 --accent 提亮，保证深底对比）
    'M': (242, 192, 120), # 琥珀：嘴栅
}
PAL256 = {'H': 234, 'V': 236, 'E': 37, 'M': 216}
PAL_LIGHT = {
    'H': (232, 236, 242), 'V': (200, 210, 224), 'E': (13, 148, 136), 'M': (196, 142, 62),
}

# ── 归一化几何（[-1, 1]²，+y 向下）────────────────────────────────
# 头部：就是底板，半边长 0.97、圆角 0.24（与图标圆角一致，避免出现双重轮廓）
HEAD = (0.97, 0.24)

# 面罩：(中心 x, 中心 y, 半宽, 半高, 圆角)
VISOR = (0.00, -0.13, 0.60, 0.29, 0.21)

# 眼睛：(中心 x, 中心 y, 半边长, 圆角)。两枚等大，间距 0.60
EYES = [(-0.285, -0.13, 0.130, 0.045), (0.285, -0.13, 0.130, 0.045)]

# 嘴：三条琥珀短栅（中心 x, 半宽, 中心 y, 半高, 圆角）。
# 16px 下三条会并成一条，这正是想要的效果：大尺寸有细节，小尺寸还剩一条嘴。
MOUTH = [(-0.215, 0.085), (0.00, 0.085), (0.215, 0.085)]
MOUTH_Y = 0.33
MOUTH_HALF_H = 0.070
MOUTH_R = 0.05

# 终端版头部轮廓线宽（归一化），约等于 20×16 网格的 1 格
HEAD_STROKE = 0.11
# 终端渲染的整体缩放：图标里头部就是画布边缘，直接搬进 20×16 会撑成一个
# 巨大的空框；缩到 0.74 后头部约占 14×11 格，四周留得出呼吸感。
GRID_SCALE = 0.74


def rounded_square(nx, ny, half, radius):
    ax, ay = abs(nx), abs(ny)
    if ax <= half - radius or ay <= half - radius:
        return ax <= half and ay <= half
    qx, qy = ax - (half - radius), ay - (half - radius)
    return math.hypot(max(qx, 0), max(qy, 0)) <= radius


def in_head(u, v, slack=0.0):
    half, radius = HEAD
    return rounded_square(u, v, half + slack, radius)


def in_head_stroke(u, v, slack=0.0):
    """头部轮廓带：在外框内、但不在内缩一圈的框内。"""
    half, radius = HEAD
    inner = half - HEAD_STROKE
    return in_head(u, v, slack) and not rounded_square(
        u, v, inner + slack * 0.5, max(radius - HEAD_STROKE, 0.02)
    )


def in_visor(u, v, slack=0.0):
    cx, cy, hw, hh, r = VISOR
    if abs(u - cx) > hw + slack or abs(v - cy) > hh + slack:
        return False
    return rounded_square(u - cx, v - cy, 0.0, 0.0) or _round_rect(u - cx, v - cy, hw, hh, r, slack)


def _round_rect(nx, ny, hw, hh, radius, slack=0.0):
    ax, ay = abs(nx), abs(ny)
    hw += slack
    hh += slack
    if ax > hw or ay > hh:
        return False
    qx, qy = ax - (hw - radius), ay - (hh - radius)
    if qx <= 0 or qy <= 0:
        return True
    return math.hypot(qx, qy) <= radius


def eye_hit(u, v, slack=0.0):
    for cx, cy, half, r in EYES:
        if _round_rect(u - cx, v - cy, half, half, r, slack):
            return True
    return False


def mouth_hit(u, v, slack=0.0, merged=False):
    """嘴栅命中。merged=True 时合成一条连续的嘴：20 列网格里三条栅会被
    格线切碎成「两颗牙」，反而失真，终端版用整条更稳。"""
    if merged:
        return _round_rect(u, v - MOUTH_Y, 0.30, MOUTH_HALF_H, MOUTH_R, slack)
    for cx, half in MOUTH:
        if _round_rect(u - cx, v - MOUTH_Y, half, MOUTH_HALF_H, MOUTH_R, slack):
            return True
    return False


def sample_icon(u, v):
    """图标采样：实心头部 + 面罩 + 眼 + 嘴，返回调色板槽位或 '.'。"""
    if eye_hit(u, v):
        return 'E'
    if mouth_hit(u, v):
        return 'M'
    if in_visor(u, v):
        return 'V'
    if in_head(u, v):
        return 'H'
    return '.'


def sample_grid(u, v, slack=0.0):
    """终端采样：头部画轮廓线（深底上实心不可见），面罩略过，保留眼与嘴。"""
    u, v = u / GRID_SCALE, v / GRID_SCALE
    if eye_hit(u, v, slack):
        return 'E'
    if mouth_hit(u, v, slack, merged=True):
        return 'M'
    if in_head_stroke(u, v, slack):
        return 'E'
    return '.'


def build_grid():
    """20×16 网格：每格 3×3 超采样投票，避免细处在字符格里断裂。"""
    g = []
    for y in range(H):
        row = []
        for x in range(W):
            votes = {}
            for sy in range(3):
                for sx in range(3):
                    u = (x + (sx + 0.5) / 3) / W * 2 - 1
                    v = (y + (sy + 0.5) / 3) / H * 2 - 1
                    c = sample_grid(u, v, slack=0.010)
                    votes[c] = votes.get(c, 0) + 1
            # 透明只在明显占优时才胜出，否则保留最实的一档，保证轮廓连贯
            winner = max(votes, key=lambda c: (votes[c] if c != '.' else votes[c] * 0.75))
            row.append(winner)
        g.append(''.join(row))
    return g


GRID = build_grid()

# ── PNG 写入（RGBA，纯标准库）─────────────────────────────────────
def write_png(path, pixels, w, h):
    raw = b''.join(b'\x00' + bytes(v for px in row for v in px) for row in pixels)
    def ch(t, d):
        return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    data = (b'\x89PNG\r\n\x1a\n'
            + ch(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 6, 0, 0, 0))
            + ch(b'IDAT', zlib.compress(raw, 9)) + ch(b'IEND', b''))
    open(path, 'wb').write(data)


def lerp(a, b, t):
    return tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(3))


def render_icon(size=1024, ss=2):
    """高分辨率图标：深蓝圆角头 + 面罩 + 两眼 + 嘴栅。"""
    px = [[(0, 0, 0, 0) for _ in range(size)] for _ in range(size)]
    head_dark, head_light = (13, 20, 33), (26, 38, 58)
    for y in range(size):
        row = px[y]
        fy = (y + 0.5) / size * 2 - 1
        for x in range(size):
            fx = (x + 0.5) / size * 2 - 1
            sr = sg = sb = sa = 0.0
            for sy in range(ss):
                uy = fy + (sy + 0.5) / ss * 2 / size
                for sx in range(ss):
                    ux = fx + (sx + 0.5) / ss * 2 / size
                    out = None
                    if eye_hit(ux, uy):
                        out = PAL['E']
                    elif mouth_hit(ux, uy):
                        out = PAL['M']
                    elif in_visor(ux, uy):
                        out = PAL['V']
                    elif in_head(ux, uy):
                        # 头部沿对角线从左下到右上轻微提亮，避免大色块死板
                        g = (ux + uy + 2) / 4
                        out = lerp(head_dark, head_light, g * 0.75)
                    if out is None:
                        continue
                    sr += out[0]; sg += out[1]; sb += out[2]; sa += 1.0
            if sa == 0:
                continue
            n = ss * ss
            row[x] = (int(sr / sa), int(sg / sa), int(sb / sa), int(sa / n * 255))
    return px


def render_grid_png(path, scale=32, pad=2, bg=(26, 26, 26, 255)):
    pw, ph = (W + pad * 2) * scale, (H + pad * 2) * scale
    buf = [[bg for _ in range(pw)] for _ in range(ph)]
    for y in range(H):
        for x in range(W):
            c = GRID[y][x]
            if c == '.':
                continue
            rgb = PAL[c]
            for yy in range((y + pad) * scale, (y + pad + 1) * scale):
                row = buf[yy]
                for xx in range((x + pad) * scale, (x + pad + 1) * scale):
                    row[xx] = rgb + (255,)
    write_png(path, buf, pw, ph)


# ── SVG 矢量源（供 Ardot 画布导入；几何由本文件精确计算）──────────
def _rrect(cx, cy, hw, hh, r, fill, ident):
    return (f'  <g id="{ident}">\n'
            f'    <rect x="{(cx - hw + 1) * 60:.2f}" y="{(cy - hh + 1) * 60:.2f}" '
            f'width="{hw * 120:.2f}" height="{hh * 120:.2f}" '
            f'rx="{r * 60:.2f}" fill="{fill}"/>\n'
            f'  </g>')


def build_svg():
    cx, cy, hw, hh, r = VISOR
    parts = ['<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120" width="120" height="120">']
    # 头部（也是底板）
    half, radius = HEAD
    parts.append(_rrect(0, 0, half, half, radius, '#0d1421', 'sc-head'))
    # 面罩
    parts.append(_rrect(cx, cy, hw, hh, r, '#1e2d44', 'sc-visor'))
    # 眼睛
    for i, (ex, ey, eh, er) in enumerate(EYES):
        parts.append(_rrect(ex, ey, eh, eh, er, '#14b8a6', f'sc-eye-{i + 1}'))
    # 嘴栅
    for i, (mx, mh) in enumerate(MOUTH):
        parts.append(_rrect(mx, MOUTH_Y, mh, MOUTH_HALF_H, MOUTH_R, '#f2c078', f'sc-mouth-{i + 1}'))
    parts.append('</svg>')
    return '\n'.join(parts)


if __name__ == '__main__':
    print('=== GRID (20x16) ===')
    for r in GRID:
        print(r)
    used = {c for r in GRID for c in r if c != '.'}
    print('used slots:', sorted(used))
    render_grid_png(os.path.join(OUT, 'pixel_preview.png'))
    print('wrote pixel_preview.png')
    p = render_icon(1024, ss=2)
    write_png(os.path.join(OUT, 'app-icon.png'), p, 1024, 1024)
    print('wrote app-icon.png')
    p2 = render_icon(256, ss=3)
    write_png(os.path.join(OUT, 'logo-256.png'), p2, 256, 256)
    print('wrote logo-256.png')
    svg_path = os.path.join(OUT, 'brand-mark.svg')
    open(svg_path, 'w', encoding='utf-8').write(build_svg() + '\n')
    print('wrote brand-mark.svg')
