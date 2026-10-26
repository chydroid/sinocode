"""核对报告里 file:line 锚点：把每个锚点解析到仓库真实文件，并打印报告原句 + 被引代码行。

改动范围 = git diff --name-only <base>..<head> + 工作区未提交改动。
"""
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(r"D:\develop\sinocode")
REPORT = ROOT / "docs" / "pi-benchmark-deep-dive-2026-10-24.md"
OUT = ROOT / "scripts" / "_anchor_report.txt"
BASE = "595c2f1c"

def git(*args):
    return subprocess.run(
        ["git", *args], cwd=ROOT, capture_output=True, text=True, check=True
    ).stdout.splitlines()

changed = set(git("diff", "--name-only", BASE, "HEAD"))
changed |= set(git("diff", "--name-only"))
watch_suffixes = tuple({Path(f).name for f in changed})

tracked = [f for f in git("ls-files") if f.endswith((".rs", ".ts", ".tsx"))]
by_suffix = {}
for f in tracked:
    by_suffix.setdefault(f, f)

text = REPORT.read_text(encoding="utf-8")
report_lines = text.splitlines()
pattern = re.compile(r"[A-Za-z0-9_./-]+\.(?:rs|ts|tsx|js):(\d+)(?:-(\d+))?")

buf = []
for idx, line in enumerate(report_lines, start=1):
    for m in pattern.finditer(line):
        token = m.group(0)
        path = token.rsplit(":", 1)[0]
        if not any(path.endswith(w) for w in watch_suffixes):
            continue
        start = int(m.group(1))
        end = int(m.group(2) or m.group(1))
        cands = sorted([f for f in tracked if f.endswith(path)], key=len)
        if not cands:
            buf.append(f"L{idx} {token} -> 未找到文件\n  报告: {line.strip()[:200]}")
            continue
        real = cands[0]
        src = (ROOT / real).read_text(encoding="utf-8").splitlines()
        if start > len(src):
            buf.append(
                f"L{idx} {token} -> 越界（{real} 仅 {len(src)} 行）\n  报告: {line.strip()[:200]}"
            )
            continue
        snippet = " | ".join(
            src[i - 1].strip()[:90] for i in range(start, min(start + 3, len(src)) + 1)
        )
        flag = "  <<< 空行" if not src[start - 1].strip() else ""
        buf.append(
            f"L{idx} {token} -> {real}{flag}\n  报告: {line.strip()[:200]}\n  代码: {snippet}"
        )

OUT.write_text("\n\n".join(buf), encoding="utf-8")
print(f"wrote {len(buf)} anchors to {OUT}", file=sys.stderr)
