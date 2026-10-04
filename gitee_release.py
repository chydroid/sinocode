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


def release_body() -> str:
    """Release 说明（CHANGELOG 的精简版 + 关键修复）。"""
    return f"""## v{VERSION}

### 新增：`script` 沙箱脚本工具

让模型在沙箱内**批量调用其他工具并自行过滤结果**，只有摘要进入模型上下文。

| 指标 | 之前 | 现在 |
|---|---|---|
| N 次工具调用的模型可见 token | 累加，O(N x 输出大小) | **O(1)**，脚本内聚合 |
| 模型需自行处理的大输出 | 全部 | 0（沙箱内过滤） |
| 多工具并发 | N 轮 tool_call | 一轮 |

安全模型**不依赖"沙箱能拦住什么"，而依赖"我们注入了什么"**：rhai 默认无
文件/网络/进程/环境变量，能力全靠白名单注入；`tools.invoke` 回调的是
**与模型直调完全相同的执行入口**，权限与审批链完整生效。

### 修复

- **R13-DEP-004**：`script` 工具此前**从未真正注册**（注册代码误置于仅 GUI
  调用的函数内），且注册失败只 warn 不报错，导致模型看不到该工具。
- **R13-DEEP-004**：`resolve_path` 在 `working_dir` 退化为空（首启未配置项目根）
  时**无限自递归**，任何 `read_file` 绝对路径调用都会使进程爆栈。
- **R13-DEP-002**：模型可控的 `max_output_tokens` 可致整数下溢 panic；
  `t * 4` 未查溢出。已加饱和运算与上下界钳制。
- **R13-DEP-003**：`script` 可能永久占死 tokio blocking 线程（`join()` 无期限
  阻塞），已加看门狗。
- **GUI/NSIS 构建失败**（v1.0.415-422 均无安装包）：`schemars` 0.8.x 经
  `tauri-build`（build-dependency）以 `default-features=false` 引 `indexmap`，
  使其落到 S 无默认值的 no_std 分支 → E0107。已在 `[build-dependencies]`
  侧显式打开 `indexmap` 的 `std` feature。
- **构建脚本缺 UTF-8 BOM**：`build.ps1` / `clean-build-cache.ps1` 在中文
  Windows 上被按 GBK 解码导致解析报错，两个脚本实际不可用。

### 说明

`resolve_path` 修复与 `script` 工具的关联是**间接**的：爆栈被两阶段流程第一个
踩到，但与 rhai、两轮求值、`Box::pin` 均无关。
"""


def main() -> None:
    # ── 1. 远程 remote ──
    remotes = subprocess.run(["git", "remote"], capture_output=True, text=True).stdout.split()
    if "origin" not in remotes:
        print("添加远程 origin ...", flush=True)
        subprocess.run(["git", "remote", "add", "origin", REMOTE], check=True)
    else:
        subprocess.run(["git", "remote", "set-url", "origin", REMOTE], check=True)

    # ── 2. 检查该 tag 是否已有 release（禁止重复发布）──
    #
    # 注意：**只检查 release，不检查 tag**。
    # 最初这里同时检查 tag，导致「刚为本版本推完 tag 就无法发版」——
    # 而 skill 的正常流程正是 Step 4 先 push tag、Step 6 再建 release。
    # 真正需要拦的是「这个版本号已经发过版」，判据是 release 列表。
    existing_tags = {t["name"] for t in api("GET", "/tags?per_page=100")}
    if TAG not in existing_tags:
        print(f"警告：远程尚无 tag {TAG}，请确认是否已 push", flush=True)
    else:
        print(f"远程 tag {TAG} 已就绪", flush=True)

    existing_releases = api("GET", "/releases?per_page=100")
    for r in existing_releases:
        if r.get("tag_name") == TAG:
            sys.exit(f"远程已存在 {TAG} 的 release（id={r['id']}）——禁止重复发布")
    print("远程 release 检查通过（可发布）", flush=True)

    # ── 3. 清理本次构建的临时目录 ──
    for junk in ("cli_pkg_tmp",):
        if os.path.isdir(junk):
            subprocess.run(["cmd", "/c", "rmdir", "/s", "/q", junk], check=False)

    # ── 4. 创建 release（Skill Step 6）──
    rel = api("POST", "/releases", {
        "tag_name": TAG,
        "name": "CnCoder " + TAG,
        "body": release_body(),
        "target_commitish": "master",
        "draft": False,
        "prerelease": False,
    })
    rid = str(rel["id"])
    print(f"Release RID={rid}", flush=True)

    # ── 5. 上传附件（Skill Step 7）──
    for path, name in ASSETS:
        upload_asset(rid, path, name)

    print("=== 发布完成 ===", flush=True)


if __name__ == "__main__":
    main()
