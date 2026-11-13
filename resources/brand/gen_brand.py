# -*- coding: utf-8 -*-
"""SinoCode 品牌资产生成器：终端像素徽标 + 应用图标源图（同源几何）。

纯标准库实现，不依赖 Pillow / ImageMagick。在本目录执行::

    python gen_brand.py      # 生成 pixel_preview.png / app-icon.png / logo-256.png
    python sim_terminal.py   # 生成终端半块字符渲染模拟 terminal_sim.png

用 1024 源图重导出全套应用图标（在 gui/ 下执行）::

    npx tauri icon ../resources/brand/app-icon.png

`logo-256.png` 即 `gui/public/logo.png`（透明背景、无底板）。终端徽标的
20×16 网格与 6 槽位色板定义在 `crates/sinocode-cli/src/pixel_logo.rs`
（`GRID` / `PALETTE` / `PALETTE_256` / `PALETTE_LIGHT`），改图时须与此处同源同步。
"""
import zlib, struct, math, os

OUT = os.path.dirname(os.path.abspath(__file__))
W, H = 20, 16
cx, cy = (W - 1) / 2, (H - 1) / 2

# ── 品牌色板（6 槽位）─────────────────────────────────────────────
# 暖珊瑚 5 阶渐变（Claude 家族的暖调神韵）+ Teal 方核（GUI --accent #0d9488）
PAL = {
    '1': (184, 74, 58),   # 深珊瑚（芒尖）
    '2': (217, 119, 87),  # 珊瑚
    '3': (233, 161, 120), # 蜜桃
    '4': (242, 192, 120), # 琥珀
    '5': (255, 241, 220), # 奶油（方核高光环）
    'T': (13, 148, 136),  # Teal 方核
}
PAL256 = {'1': 131, '2': 173, '3': 180, '4': 216, '5': 230, 'T': 30}
PAL_LIGHT = {
    '1': (160, 58, 44), '2': (193, 90, 62), '3': (211, 128, 86),
    '4': (196, 142, 62), '5': (224, 186, 116), 'T': (10, 112, 104),
}

# 主臂半宽：中心宽 → 末端尖（按到中心的半距）
VW = {0.5: 3, 1.5: 3, 2.5: 3, 3.5: 2, 4.5: 2, 5.5: 1, 6.5: 1, 7.5: 1}
HW = {0.5: 3, 1.5: 3, 2.5: 3, 3.5: 2, 4.5: 2, 5.5: 2, 6.5: 1, 7.5: 1, 8.5: 1, 9.5: 1}

def build_grid():
    g = [['.' for _ in range(W)] for _ in range(H)]
    for y in range(H):
        for x in range(W):
            adx, ady = abs(x - cx), abs(y - cy)
            vert = adx <= VW.get(ady, -1)
            horz = ady <= HW.get(adx, -1)
            diag = abs(adx - ady) <= 0.8 and 2.5 <= adx <= 6.5
            if not (vert or horz or diag):
                continue
            if adx <= 1.5 and ady <= 1.5:
                g[y][x] = 'T'                      # 4x4 Teal 方核（品牌锚点）
            elif adx <= 2.5 and ady <= 2.5:
                g[y][x] = '5'                      # 奶油高光环
            else:
                d = max(adx / 9.5, ady / 7.5)
                g[y][x] = '1' if d > 0.80 else '2' if d > 0.60 else '3' if d > 0.40 else '4'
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

def star_color(nx, ny):
    """平滑版星芒：返回 (rgb, alpha 覆盖标记)；None 表示背景。"""
    r = math.hypot(nx, ny)
    if r < 1e-6:
        return PAL['5']
    th = math.atan2(ny, nx)
    k = round(th / (math.pi / 4))
    delta = abs(th - k * (math.pi / 4))
    is_main = (k % 2 == 0)
    reach = 0.92 if is_main else 0.56
    w0, w1 = (0.32, 0.035) if is_main else (0.22, 0.025)
    half = w0 + (w1 - w0) * min(r / reach, 1.0)
    if r > reach or delta * r > half:
        return None
    t = min(r / reach, 1.0)
    if t < 0.22:   return lerp(PAL['5'], PAL['4'], t / 0.22)
    if t < 0.48:   return lerp(PAL['4'], PAL['3'], (t - 0.22) / 0.26)
    if t < 0.74:   return lerp(PAL['3'], PAL['2'], (t - 0.48) / 0.26)
    return lerp(PAL['2'], PAL['1'], (t - 0.74) / 0.26)

def rounded_square(nx, ny, half, radius):
    """圆角方形内部判定（用于底板与方核）。"""
    ax, ay = abs(nx), abs(ny)
    qx, qy = ax - (half - radius), ay - (half - radius)
    if ax <= half - radius or ay <= half - radius:
        return ax <= half and ay <= half
    return math.hypot(max(qx, 0), max(qy, 0)) <= radius

def render_icon(size=1024, with_plate=True, ss=3):
    """高分辨率应用图标：深色圆角底板 + 平滑收尖星芒 + Teal 方核。"""
    px = [[(0, 0, 0, 0) for _ in range(size)] for _ in range(size)]
    plate_dark, plate_light = (13, 20, 33), (24, 36, 56)
    for y in range(size):
        row = px[y]
        fy = (y + 0.5) / size * 2 - 1
        for x in range(size):
            fx = (x + 0.5) / size * 2 - 1
            # 4x4 超采样抗锯齿
            acc = [0.0, 0.0, 0.0, 0.0]
            n = 0
            for sy in range(ss):
                for sx in range(ss):
                    ux = fx + (sx + 0.5) / ss * 2 / size
                    uy = fy + (sy + 0.5) / ss * 2 / size
                    n += 1
                    plate = rounded_square(ux, uy, 0.97, 0.24) if with_plate else False
                    if plate:
                        t = (ux + uy + 2) / 4
                        base = lerp(plate_dark, plate_light, t * 0.75)
                    else:
                        base = None
                    # 方核（圆角）
                    core = rounded_square(ux, uy, 0.155, 0.045)
                    col = star_color(ux / 0.90, uy / 0.90)
                    if col is not None and not core:
                        out = col
                    elif core:
                        out = PAL['T']
                    elif base is not None:
                        out = base
                    else:
                        out = None
                    if out is None:
                        continue
                    acc[0] += out[0]; acc[1] += out[1]; acc[2] += out[2]; acc[3] += 255
            if acc[3] == 0:
                continue
            a = acc[3] / n
            row[x] = (int(acc[0] / (n * a / 255) * (a / 255)) if a > 0 else 0,
                      0, 0, 0)  # placeholder, 下面用加权平均重写
            cov = a / 255
            cnt = acc[3] / 255
            row[x] = (int(acc[0] / cnt), int(acc[1] / cnt), int(acc[2] / cnt), int(a))
    return px

def render_icon_fast(size=1024, with_plate=True, ss=3):
    px = [[(0, 0, 0, 0) for _ in range(size)] for _ in range(size)]
    plate_dark, plate_light = (13, 20, 33), (24, 36, 56)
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
                    plate = rounded_square(ux, uy, 0.97, 0.24) if with_plate else False
                    core = rounded_square(ux, uy, 0.155, 0.045)
                    col = star_color(ux / 0.90, uy / 0.90)
                    if col is not None and not core:
                        out = col
                    elif core:
                        out = PAL['T']
                    elif plate:
                        t = (ux + uy + 2) / 4
                        out = lerp(plate_dark, plate_light, t * 0.75)
                    else:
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
            if c == '.': continue
            rgb = PAL[c]
            for yy in range((y + pad) * scale, (y + pad + 1) * scale):
                row = buf[yy]
                for xx in range((x + pad) * scale, (x + pad + 1) * scale):
                    row[xx] = rgb + (255,)
    write_png(path, buf, pw, ph)

if __name__ == '__main__':
    print('=== GRID ===')
    for r in GRID:
        print(''.join(r))
    used = {c for r in GRID for c in r if c != '.'}
    print('used slots:', sorted(used), 'all covered:', used == set(PAL))
    render_grid_png(os.path.join(OUT, 'pixel_preview.png'))
    print('wrote pixel_preview.png')
    # 1024 图标源图（供 tauri icon）；ss=2 控制耗时
    p = render_icon_fast(1024, with_plate=True, ss=2)
    write_png(os.path.join(OUT, 'app-icon.png'), p, 1024, 1024)
    print('wrote app-icon.png')
    # 256 透明 logo（供 gui/public/logo.png，无底板更适合标题栏/消息前缀）
    p2 = render_icon_fast(256, with_plate=False, ss=3)
    write_png(os.path.join(OUT, 'logo-256.png'), p2, 256, 256)
    print('wrote logo-256.png')
