# -*- coding: utf-8 -*-
"""模拟终端半块字符渲染：一个字符格 = 上下两个像素，验证实际观感。"""
import zlib, struct, os
from gen_brand import GRID, PAL, W, H, write_png
OUT=os.path.dirname(os.path.abspath(__file__))
CW,CH=12,24   # 字符格宽高比 1:2
rows=H//2
pw,ph=W*CW, rows*CH
buf=[[(26,26,26,255) for _ in range(pw)] for _ in range(ph)]
for cy in range(rows):
    top=GRID[cy*2]; bot=GRID[cy*2+1]
    for x in range(W):
        t,b=top[x],bot[x]
        # ▀ : 上半=fg(top)，下半=bg(bottom)
        for half in range(2):
            c = t if half==0 else b
            if c=='.': continue
            col=PAL[c]+(255,)
            for yy in range(cy*CH+half*CH//2, cy*CH+(half+1)*CH//2):
                row=buf[yy]
                for xx in range(x*CW,(x+1)*CW): row[xx]=col
write_png(os.path.join(OUT,'terminal_sim.png'),buf,pw,ph)
print('wrote terminal_sim.png',pw,ph)
