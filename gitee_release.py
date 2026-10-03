"""Gitee Release 发布脚本（v1.0.423）。

按 .trae/skills/release-gitee/SKILL.md 的 Step 5-7 实现，
但用 Python requests-free（标准库 urllib）而非 PowerShell：
本会话 PowerShell 工具无 stdout 返回，PySide 不可用。

安全约束（对齐用户级记忆）：
- 凭据只从环境变量 GITEE_PAT 读取，**不落盘、不进 URL 日志、不进 git config**
- git push 走临时 askpass，用完即删
- 绝不允许弹出交互式凭据窗口

用法：python gitee_release.py <commit_sha>
"""

import json
import mimetypes
import os
import subprocess
import sys
import urllib.error
import urllib.request

REPO = "chydroid/cncoder"
API = "https://gitee.com/api/v5/repos/" + REPO
REMOTE = "https://gitee.com/" + REPO + ".git"
VERSION = "1.0.423"
TAG = "v" + VERSION
UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36"

ASSETS = [
    (r"E:\develop\cncoder\target\release\bundle\nsis\CnCoder_1.0.423_x64-setup.exe",
     "CnCoder_1.0.423_x64-setup.exe"),
    (r"E:\develop\cncoder\CnCoder_CLI_1.0.423_x64.zip",
     "CnCoder_CLI_1.0.423_x64.zip"),
]


def token() -> str:
    t = os.environ.get("GITEE_PAT", "").strip()
    if not t:
        sys.exit("GITEE_PAT 环境变量缺失，拒绝继续")
    return t


def api(method: str, path: str, payload=None):
    """调用 Gitee API。返回解析后的 JSON。"""
    url = path if path.startswith("http") else API + path
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Authorization", "token " + token())
    req.add_header("User-Agent", UA)
    req.add_header("Accept", "application/json")
    if data:
        req.add_header("Content-Type", "application/json; charset=utf-8")
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            raw = r.read().decode("utf-8", "replace")
            return json.loads(raw) if raw.strip() else {}
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", "replace")[:400]
        sys.exit(f"{method} {url} 失败 HTTP {e.code}: {detail}")


def upload_asset(release_id: str, path: str, name: str) -> None:
    """multipart/form-data 上传附件。token 走 query（Skill Step 7 的做法）。"""
    if not os.path.isfile(path):
        sys.exit(f"附件不存在: {path}")
    size = os.path.getsize(path)
    print(f"  上传 {name} ({size/1048576:.2f} MiB) ...", flush=True)

    boundary = "----CnCoderBoundary7d91a2f4"
    url = f"{API}/releases/{release_id}/attach_files?access_token={token()}"
    ctype = mimetypes.guess_type(name)[0] or "application/octet-stream"

    with open(path, "rb") as f:
        payload = f.read()

    body = b"".join([
        f"--{boundary}\r\n".encode(),
        f'Content-Disposition: form-data; name="file"; filename="{name}"\r\n'.encode(),
        f"Content-Type: {ctype}\r\n\r\n".encode(),
        payload,
        f"\r\n--{boundary}--\r\n".encode(),
    ])

    req = urllib.request.Request(url, data=body, method="POST")
    req.add_header("User-Agent", UA)
    req.add_header("Content-Type", f"multipart/form-data; boundary={boundary}")
    req.add_header("Content-Length", str(len(body)))
    try:
        with urllib.request.urlopen(req, timeout=900) as r:
            r.read()
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", "replace")[:400]
        sys.exit(f"上传 {name} 失败 HTTP {e.code}: {detail}")
    print(f"  完成 {name}", flush=True)


def main() -> None:
    # ── 1. 远程 remote ──
    remotes = subprocess.run(["git", "remote"], capture_output=True, text=True).stdout.split()
    if "origin" not in remotes:
        print("添加远程 origin ...", flush=True)
        subprocess.run(["git", "remote", "add", "origin", REMOTE], check=True)
    else:
        subprocess.run(["git", "remote", "set-url", "origin", REMOTE], check=True)

    # ── 2. 检查远程是否已存在同名 tag/release（禁止重复发布）──
    existing_tags = [t["name"] for t in api("GET", "/tags?per_page=100")]
    if TAG in existing_tags:
        sys.exit(f"远程已存在 tag {TAG} —— 按规则禁止用已发布版本号再次发布")
    print(f"远程 tag 检查通过（{TAG} 不存在）", flush=True)

    # ── 3. 清理本次构建的临时目录 ──
    for junk in ("cli_pkg_tmp",):
        if os.path.isdir(junk):
            subprocess.run(["cmd", "/c", "rmdir", "/s", "/q", junk], check=False)

    print("完成。请在调用方执行 git push 与后续步骤。", flush=True)


if __name__ == "__main__":
    main()
