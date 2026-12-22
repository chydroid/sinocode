"""第 9 步核对：实际下载附件并与本地文件逐字节比对（历史 Gitee 手动工具）。

注意：2026-12-22 起发行包只发布到 GitHub Releases，Gitee 不再上传 release 安装包；
正式发布后的回读核对已内置在 `scripts/publish.ps1`（查 GitHub release 6 资产 +
SHA256SUMS.txt）。本文件仅作为历史/应急参考保留，不要接入发布流程。

沉淀教训：
1. 不能相信 API 返回的 size 字段，必须实际下载字节数核对。
2. **不要在此处硬编码版本号** —— 那是第 4 类「随版本变化的值」，
   写死过一次就必然在下一版失配。统一从根 Cargo.toml（单一版本源）读取，
   并允许 argv[1] 覆盖。
3. **附件名也要与发布脚本同源**：`publish.ps1` 把 CLI 便携包命名为
   `SinoCode_CLI_<版本>_win64.zip` 且生成在 `$TEMP/sinocode_pub_<版本>/`，
   此处曾写死 `_x64.zip` + 仓库根，导致 1.0.570 明明发布成功却报
   `MISSING on remote` / `VERIFY: MISMATCH` 的假警报。
"""
import hashlib
import io
import os
import re
import sys
import urllib.request

TOK = os.environ.get("GITEE_PAT", "").strip()
API = "https://gitee.com/api/v5/repos/chydroid/sinocode"
# 仓库根 = 本脚本所在目录的上一级（scripts/ → 仓库根；原先硬编码 D 盘路径，换机器即失效）
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def _build_triple() -> str:
    """读 .cargo/config.toml 的 [build].target（设了三元组则产物多一层子目录）。"""
    cfg = os.path.join(ROOT, ".cargo", "config.toml")
    if not os.path.isfile(cfg):
        return ""
    text = open(cfg, encoding="utf-8").read()
    m = re.search(r'(?m)^\s*target\s*=\s*"([^"]+)"', text)
    return m.group(1) if m else ""


def find_artifact(rel: str):
    """在候选 target 根目录下定位构建产物（rel 形如 "bundle/nsis/x.exe"）。

    target 根目录本身也会变（CARGO_TARGET_DIR 被外部脚本覆盖时，
    本仓库历史用过 target-gnu-cli / target-gnu-gui）。
    """
    triple = _build_triple()
    roots = []
    env_dir = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if env_dir:
        roots.append(env_dir if os.path.isabs(env_dir) else os.path.join(ROOT, env_dir))
    roots += [os.path.join(ROOT, n) for n in ("target", "target-gnu-cli", "target-gnu-gui")]
    seen = set()
    for root in roots:
        if root in seen:
            continue
        seen.add(root)
        for prefix in ([triple] if triple else []) + [""]:
            p = os.path.join(root, prefix, "release", rel)
            if os.path.isfile(p):
                return p
    return None


def default_tag() -> str:
    """从根 Cargo.toml 的 [workspace.package] version 推导 tag。

    只认**根** Cargo.toml：cli/gui 的 version 是 workspace 继承来的，
    读子 crate 会得到误导性的结果。
    """
    text = io.open(os.path.join(ROOT, "Cargo.toml"), encoding="utf-8").read()
    m = re.search(r"^\[workspace\.package\](.*?)^\[", text, re.S | re.M)
    if not m:
        raise SystemExit("无法在根 Cargo.toml 中定位 [workspace.package]")
    v = re.search(r'^version\s*=\s*"([^"]+)"', m.group(1), re.M)
    if not v:
        raise SystemExit("根 Cargo.toml 的 [workspace.package] 缺少 version")
    return "v" + v.group(1)


TAG = sys.argv[1] if len(sys.argv) > 1 else default_tag()
print(f"校验目标 tag: {TAG}（来源: {'argv' if len(sys.argv) > 1 else 'Cargo.toml'}）")


def api(url):
    req = urllib.request.Request(url)
    req.add_header("Authorization", f"token {TOK}")
    req.add_header("User-Agent", "Mozilla/5.0")
    req.add_header("Accept", "application/json")
    with urllib.request.urlopen(req, timeout=120) as r:
        import json
        return json.loads(r.read().decode("utf-8", "replace"))


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def find_local_zip(name: str):
    """CLI zip 由 publish.ps1 生成在 $TEMP/sinocode_pub_<版本>/；历史版本曾放仓库根。"""
    work_dir = f"sinocode_pub_{TAG.lstrip('v')}"
    dirs = [ROOT] + [d for d in (os.environ.get("TEMP", ""), os.environ.get("TMP", "")) if d]
    seen = set()
    for d in dirs:
        p = os.path.join(d, work_dir, name) if d != ROOT else os.path.join(d, name)
        if p not in seen and os.path.isfile(p):
            return p
        seen.add(p)
    return None


rel = api(f"{API}/releases/tags/{TAG}")
print(f"release: id={rel['id']} tag={rel['tag_name']} name={rel.get('name')}")

assets = {a["name"]: a for a in rel.get("assets", [])}
expected = [
    f"SinoCode_{TAG.lstrip('v')}_x64-setup.exe",
    f"SinoCode_CLI_{TAG.lstrip('v')}_win64.zip",
]

all_ok = True
for name in expected:
    if name not in assets:
        print(f"  MISSING on remote: {name}")
        all_ok = False
        continue
    local = (
        find_artifact(os.path.join("bundle", "nsis", name))
        if name.endswith(".exe")
        else find_local_zip(name)
    )
    if not local or not os.path.isfile(local):
        print(f"  MISSING locally: {name}")
        all_ok = False
        continue
    local_size = os.path.getsize(local)
    local_hash = sha256(local)

    asset = assets[name]
    url = asset.get("browser_download_url")
    with urllib.request.urlopen(
        urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"}),
        timeout=600,
    ) as r:
        data = r.read()
    remote_hash = hashlib.sha256(data).hexdigest()

    ok = (len(data) == local_size) and (remote_hash == local_hash)
    all_ok = all_ok and ok
    print(
        f"  {name}\n"
        f"    本地 {local_size} B / 下载 {len(data)} B  "
        f"API size 字段={asset.get('size')}\n"
        f"    sha256 一致: {ok}"
    )

print("VERIFY:", "OK" if all_ok else "MISMATCH")
sys.exit(0 if all_ok else 1)
