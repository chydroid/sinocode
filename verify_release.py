"""第 9 步核对：实际下载附件并与本地文件逐字节比对。

沉淀教训：不能相信 API 返回的 size 字段，必须实际下载字节数核对。
"""
import hashlib
import os
import sys
import urllib.request

TOK = os.environ.get("GITEE_PAT", "").strip()
API = "https://gitee.com/api/v5/repos/chydroid/cncoder"
TAG = "v1.0.427"
ROOT = r"E:\develop\cncoder"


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


rel = api(f"{API}/releases/tags/{TAG}")
print(f"release: id={rel['id']} tag={rel['tag_name']} name={rel.get('name')}")

assets = {a["name"]: a for a in rel.get("assets", [])}
expected = [
    f"CnCoder_{TAG.lstrip('v')}_x64-setup.exe",
    f"CnCoder_CLI_{TAG.lstrip('v')}_x64.zip",
]

all_ok = True
for name in expected:
    if name not in assets:
        print(f"  MISSING on remote: {name}")
        all_ok = False
        continue
    local = os.path.join(
        ROOT, "target/release/bundle/nsis", name
    ) if name.endswith(".exe") else os.path.join(ROOT, name)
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
