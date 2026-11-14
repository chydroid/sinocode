# -*- coding: utf-8 -*-
"""SinoCode 品牌资产生成器 v5：站立的小机器人（Robot Buddy）。

一份归一化几何，三处消费，**不再各画一套**：
  1. 终端 20×16 半块字符网格（`crates/sinocode-cli/src/pixel_logo.rs` 的 `GRID`）；
  2. 应用图标源图 `app-icon.png`（1024）/ `logo-256.png`（256，透明底）；
  3. 可编辑矢量 `brand-mark.svg`（供 Ardot 画布、文档、前端复用）。

v5 的形状改动（用户反馈 v4「太方正、少了点可爱」）：
  - **头部不再是占满画布的底板**，缩成一枚独立的上圆下方的圆角头：
    顶部两角半径 0.30、下巴 0.17。上圆下方是「可爱机器人」与「方块」的分界，
    也让头顶两角不再是硬折角。
  - **两侧加发光耳罩、下方加两条短腿**，外形从矩形变成一个站着的角色。
  - **深蓝身体外圈补一圈细青描边**：图标是透明底，纯深蓝剪影在深色任务栏上会
    消失；描边保证深浅背景都立得住。这一步也让图标版与终端版（一直画的是头部
    轮廓线）终于变成同一种渲染，不再需要「同一份几何、两套画法」的解释。

小尺寸识别仍只靠最小面部结构：两枚亮青眼 + 一条琥珀嘴。耳朵、腿在 16px 下
各占 2px 以上，刚好保得住；面罩与内耳细节允许糊掉 —— 这是刻意的降级顺序。

历史与取舍（别再走回头路）：
  - v1 八向等分星芒 + 居中方核 → 读成米字 / 罗盘，静态且无产品语义；
  - v2 折角 `>` + 三火花 → 344px 好看，32/16px 因火花与两臂共线又退回放射状；
  - v3 折角 `>` + 光标块 → 全尺寸可读，但过于通用，且不像「一个角色」；
  - v4 屏幕脸 → 全尺寸可读，但头部即底板 = 大方块，被用户判为「太方正」；
  - 早期卡通小机器人曾被否（当时要技术感），v5 用户改口明确要可爱，故恢复角色感，
    但**不引入腮红、渐变脸、拟真高光**，仍保持纯几何 + 三色。

终端版：头部实心深蓝不可见，所以 `sample_grid()` 把整个身体（头 + 耳 + 腿）画成
青色轮廓线，眼睛与嘴不变。PNG/SVG 版的描边与它是同一条轮廓。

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
PAL = {
    'H': (13, 20, 33),    # 身体深蓝
    'V': (30, 45, 68),    # 面罩 / 内耳：比身体亮一档，靠明度差分层
    'S': (18, 112, 105),  # 暗青：身体细描边。刻意比眼睛暗一大截，否则整只机器人
                           # 会变成「青色线框」，深蓝主体反而读成洞（v5 首版踩过）
    'E': (20, 184, 166),  # 亮青：眼睛 / 终端轮廓（比 --accent 提亮，保证深底对比）
    'M': (242, 192, 120), # 琥珀：嘴栅
}
PAL256 = {'H': 234, 'V': 236, 'S': 23, 'E': 37, 'M': 216}
PAL_LIGHT = {
    'H': (232, 236, 242), 'V': (200, 210, 224), 'S': (94, 178, 170),
    'E': (13, 148, 136), 'M': (196, 142, 62),
}

# ── 归一化几何（[-1, 1]²，+y 向下）────────────────────────────────
# 头部：(中心 x, 中心 y, 半宽, 半高, 上圆角, 下圆角)。顶 -0.69 / 底 0.37。
# 上圆角 0.34（占半宽一半）明显大于下圆角 0.22 —— 「上面两角加圆角」+ 站得住的下巴。
HEAD = (0.0, -0.16, 0.66, 0.53, 0.34, 0.22)

# 耳罩：(中心 x, 中心 y, 半宽, 半高, 圆角)。外缘 ±0.90，内缘 ±0.65 与头部
# 外缘 ±0.66 轻微重叠，连成一个剪影；接近圆的小耳罩比竖长条更可爱。
EARS = [(-0.775, -0.06, 0.125, 0.165, 0.11), (0.775, -0.06, 0.125, 0.165, 0.11)]

# 内耳：(中心 x, 中心 y, 半宽, 半高, 圆角)。大尺寸才看得见的层次，16px 允许糊掉。
INNER_EARS = [(-0.775, -0.06, 0.048, 0.075, 0.040), (0.775, -0.06, 0.048, 0.075, 0.040)]

# 短腿：(中心 x, 中心 y, 半宽, 半高, 圆角)。顶 0.33 插进头底 0.37，底 0.67，
# 长 0.34 约为头高的 32% —— 首版 0.49 长读成「长腿」，这里才是短腿。
# 两条间距 0.56 → 16px 下约 4.5px，中间留 2~3px 空隙，不会粘成一条。
LEGS = [(-0.28, 0.50, 0.120, 0.170, 0.085), (0.28, 0.50, 0.120, 0.170, 0.085)]

# 面罩：(中心 x, 中心 y, 半宽, 半高, 圆角)
VISOR = (0.0, -0.18, 0.525, 0.235, 0.19)

# 眼睛：(中心 x, 中心 y, 半边长, 圆角)。两枚等大，间距 0.49。
EYES = [(-0.245, -0.18, 0.110, 0.050), (0.245, -0.18, 0.110, 0.050)]

# 嘴：三条琥珀短栅（中心 x, 半宽）；16px 下并成一条，正是想要的效果。
MOUTH = [(-0.175, 0.072), (0.00, 0.072), (0.175, 0.072)]
MOUTH_Y = 0.20
MOUTH_HALF_H = 0.055
MOUTH_R = 0.042

# 描边宽度分两档：PNG/SVG 要的是「细提亮」，终端字符网格要的是「够粗才连得上」。
# 同一条轮廓、不同笔画粗细，是渲染介质的差异，不是两套几何。
STROKE_PNG = 0.055   # ≈ 16px 图上的 0.44px，深色背景上仍留一道暗青边
STROKE_GRID = 0.105  # 约 1 个网格列，保证 3×3 超采样投票时轮廓不断裂
# 终端渲染的整体缩放：v4 用 0.74 是因为头部=画布边缘；v5 身体本身只占 1.80×1.36，
# 放到 0.94 才撑得起 20×16 网格（约 17 列 × 11 行，四周各留 1~2 格呼吸）。
GRID_SCALE = 0.94


# ── 几何判定 ─────────────────────────────────────────────────────
def _round_rect(nx, ny, hw, hh, radius, slack=0.0):
    """中心在原点、四角等半径的圆角矩形。"""
    hw += slack
    hh += slack
    ax, ay = abs(nx), abs(ny)
    if ax > hw or ay > hh:
        return False
    radius = min(radius, hw, hh)
    qx, qy = ax - (hw - radius), ay - (hh - radius)
    if qx <= 0 or qy <= 0:
        return True
    return math.hypot(qx, qy) <= radius


def _round_rect_asym(nx, ny, hw, hh, r_top, r_bottom, slack=0.0):
    """上圆下方的圆角矩形：ny < 0 用上圆角，ny >= 0 用下圆角。"""
    hw += slack
    hh += slack
    ax, ay = abs(nx), abs(ny)
    if ax > hw or ay > hh:
        return False
    radius = min(r_top if ny < 0 else r_bottom, hw, hh)
    qx, qy = ax - (hw - radius), ay - (hh - radius)
    if qx <= 0 or qy <= 0:
        return True
    return math.hypot(qx, qy) <= radius


def in_head(u, v, slack=0.0):
    cx, cy, hw, hh, rt, rb = HEAD
    return _round_rect_asym(u - cx, v - cy, hw, hh, rt, rb, slack)


def in_ear(u, v, slack=0.0):
    return any(_round_rect(u - cx, v - cy, hw, hh, r, slack) for cx, cy, hw, hh, r in EARS)


def in_inner_ear(u, v, slack=0.0):
    return any(
        _round_rect(u - cx, v - cy, hw, hh, r, slack)
        for cx, cy, hw, hh, r in INNER_EARS
    )


def in_leg(u, v, slack=0.0):
    return any(_round_rect(u - cx, v - cy, hw, hh, r, slack) for cx, cy, hw, hh, r in LEGS)


def in_body(u, v, slack=0.0):
    """身体剪影 = 头 ∪ 耳 ∪ 腿。"""
    return in_head(u, v, slack) or in_ear(u, v, slack) or in_leg(u, v, slack)


def in_body_eroded(u, v, d):
    """身体按 d 内缩，用于取环形描边。

    用「各部件内缩后的并集」近似「并集的内缩」：解析式、无逐点邻域采样，
    1024² × 4 超采样也跑得动。腿与耳罩朝身体的一侧少缩一点，免得连接处
    浮出一条横向接缝线。
    """
    cx, cy, hw, hh, rt, rb = HEAD
    if _round_rect_asym(
        u - cx, v - cy, hw - d, hh - d, max(rt - d, 0.02), max(rb - d, 0.02)
    ):
        return True
    for ex, ey, eh, ev, er in EARS:
        if _round_rect(u - ex, v - ey, eh - d * 0.55, ev - d, max(er - d, 0.02)):
            return True
    for lx, ly, lw, lh, lr in LEGS:
        # 中心上移 d/2、半高减 d/2 ⇒ 顶边不动、底边内缩 d：腿根不出现接缝。
        if _round_rect(
            u - lx, v - (ly - d / 2), lw - d * 0.70, lh - d / 2, max(lr - d, 0.02)
        ):
            return True
    return False


def body_stroke(u, v, d, slack=0.0):
    """身体外轮廓环带：在剪影内、但不在内缩剪影内。d 决定笔画粗细。"""
    return in_body(u, v, slack) and not in_body_eroded(u, v, d)


def in_visor(u, v, slack=0.0):
    cx, cy, hw, hh, r = VISOR
    return _round_rect(u - cx, v - cy, hw, hh, r, slack)


def eye_hit(u, v, slack=0.0):
    return any(_round_rect(u - cx, v - cy, half, half, r, slack) for cx, cy, half, r in EYES)


def mouth_hit(u, v, slack=0.0, merged=False):
    """嘴栅命中。merged=True 时合成一条连续的嘴：20 列网格里三条栅会被
    格线切碎成「两颗牙」，反而失真，终端版用整条更稳。"""
    if merged:
        return _round_rect(u, v - MOUTH_Y, 0.25, MOUTH_HALF_H, MOUTH_R, slack)
    return any(
        _round_rect(u - cx, v - MOUTH_Y, half, MOUTH_HALF_H, MOUTH_R, slack)
        for cx, half in MOUTH
    )


def sample_icon(u, v):
    """图标采样：身体描边 + 面罩 + 内耳 + 眼 + 嘴，返回调色板槽位或 '.'。"""
    if eye_hit(u, v):
        return 'E'
    if mouth_hit(u, v):
        return 'M'
    if in_visor(u, v):
        return 'V'
    if in_inner_ear(u, v):
        return 'V'
    if body_stroke(u, v, STROKE_PNG):
        return 'S'
    if in_body(u, v):
        return 'H'
    return '.'


def sample_grid(u, v, slack=0.0):
    """终端采样：整个身体画轮廓线（深底上实心不可见），面罩略过，保留眼与嘴。

    终端只有两色调色板且深色实心身体等于隐形，所以轮廓用**亮青 + 粗一档**；
    PNG/SVG 用暗青细描边。两者是同一条轮廓，粗细/明度随介质调整。

    耳朵与腿是**小部件例外**：它们在 20×16 里只有 2~3 格，画成空心环会读成
    「两个小圈 + 两个小方块」，像螃蟹而不是机器人；实心才立得住。头部面积够大，
    仍画轮廓保住负空间与面罩的位置感。
    """
    u, v = u / GRID_SCALE, v / GRID_SCALE
    if eye_hit(u, v, slack):
        return 'E'
    if mouth_hit(u, v, slack, merged=True):
        return 'M'
    if in_ear(u, v, slack) or in_leg(u, v, slack):
        return 'E'
    if body_stroke(u, v, STROKE_GRID, slack):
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
    """高分辨率图标：透明底 + 深蓝身体剪影（细青描边）+ 面罩 + 两眼 + 嘴栅。"""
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
                    elif in_visor(ux, uy) or in_inner_ear(ux, uy):
                        out = PAL['V']
                    elif body_stroke(ux, uy, STROKE_PNG):
                        out = PAL['S']
                    elif in_body(ux, uy):
                        # 身体沿对角线从左下到右上轻微提亮，避免大色块死板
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
def _svg_x(v):
    return (v + 1) * 60


def _rrect_path(cx, cy, hw, hh, r_top, r_bottom, fill, ident):
    """上/下可分别指定圆角半径的闭合 path。坐标由 [-1,1] 映射到 120 viewBox。"""
    l, r = _svg_x(cx - hw), _svg_x(cx + hw)
    t, b = _svg_x(cy - hh), _svg_x(cy + hh)
    rtl = rtr = r_top * 60
    rbl = rbr = r_bottom * 60
    d = (f'M {l + rtl:.2f} {t:.2f} '
         f'H {r - rtr:.2f} A {rtr:.2f} {rtr:.2f} 0 0 1 {r:.2f} {t + rtr:.2f} '
         f'V {b - rbr:.2f} A {rbr:.2f} {rbr:.2f} 0 0 1 {r - rbr:.2f} {b:.2f} '
         f'H {l + rbl:.2f} A {rbl:.2f} {rbl:.2f} 0 0 1 {l:.2f} {b - rbl:.2f} '
         f'V {t + rtl:.2f} A {rtl:.2f} {rtl:.2f} 0 0 1 {l + rtl:.2f} {t:.2f} Z')
    return f'  <path id="{ident}" d="{d}" fill="{fill}"/>'


def _body_shapes(eroded=False):
    """身体各部件的 (cx, cy, hw, hh, r_top, r_bottom, id) 列表。

    eroded=True 时给出内缩版，用于 mask 里挖掉描边环的内部 —— 与 PNG 的
    `in_body_eroded` 是同一组参数的解析表达。
    """
    out = []
    d = STROKE_PNG
    cx, cy, hw, hh, rt, rb = HEAD
    if eroded:
        out.append((cx, cy, hw - d, hh - d, max(rt - d, 0.02), max(rb - d, 0.02), 'e-head'))
    else:
        out.append((cx, cy, hw, hh, rt, rb, 'sc-head'))
    for i, (ex, ey, eh, ev, er) in enumerate(EARS):
        if eroded:
            out.append((ex, ey, eh - d * 0.55, ev - d, max(er - d, 0.02), max(er - d, 0.02), f'e-ear-{i + 1}'))
        else:
            out.append((ex, ey, eh, ev, er, er, f'sc-ear-{i + 1}'))
    for i, (lx, ly, lw, lh, lr) in enumerate(LEGS):
        if eroded:
            out.append((lx, ly - d / 2, lw - d * 0.70, lh - d / 2,
                        max(lr - d, 0.02), max(lr - d, 0.02), f'e-leg-{i + 1}'))
        else:
            out.append((lx, ly, lw, lh, lr, lr, f'sc-leg-{i + 1}'))
    return out


def _shapes_svg(eroded=False, fill=None, id_prefix=''):
    lines = []
    for cx, cy, hw, hh, rt, rb, ident in _body_shapes(eroded):
        lines.append(_rrect_path(cx, cy, hw, hh, rt, rb, fill or '#0d1421', id_prefix + ident))
    return '\n'.join(lines)


def build_svg():
    parts = ['<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120" width="120" height="120">',
             '  <defs>',
             '    <mask id="sc-outline">',
             '      <rect width="120" height="120" fill="black"/>',
             '      <g fill="white">',
             _shapes_svg(fill='white', id_prefix='mask-body-'),
             '      </g>',
             '      <g fill="black">',
             _shapes_svg(eroded=True, fill='black'),
             '      </g>',
             '    </mask>',
             '  </defs>',
             '  <g id="sc-body">',
             _shapes_svg(),
             '  </g>',
             '  <rect width="120" height="120" fill="#127069" mask="url(#sc-outline)"/>']
    # 面罩
    cx, cy, hw, hh, r = VISOR
    parts.append(_rrect_path(cx, cy, hw, hh, r, r, '#1e2d44', 'sc-visor'))
    # 内耳
    for i, (ex, ey, eh, ev, er) in enumerate(INNER_EARS):
        parts.append(_rrect_path(ex, ey, eh, ev, er, er, '#1e2d44', f'sc-inner-ear-{i + 1}'))
    # 眼睛
    for i, (ex, ey, eh, er) in enumerate(EYES):
        parts.append(_rrect_path(ex, ey, eh, eh, er, er, '#14b8a6', f'sc-eye-{i + 1}'))
    # 嘴栅
    for i, (mx, mh) in enumerate(MOUTH):
        parts.append(_rrect_path(mx, MOUTH_Y, mh, MOUTH_HALF_H, MOUTH_R, MOUTH_R,
                                 '#f2c078', f'sc-mouth-{i + 1}'))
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
