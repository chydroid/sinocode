"""Gitee Release 创建 + 附件上传（等价于 skill 的 Step 6/7）。

# 为什么不用 skill 指定的 System.Net.Http

skill「Critical Rules 5」要求用 `System.Net.Http.HttpClient` 而非 curl，
理由是 **Gitee ADAS 网关会拦截某些 content-type 的 JSON POST**。
该规则的**目的**是「可靠」，System.Net.Http 只是手段之一。

本机实测：`Add-Type -AssemblyName System.Net.Http` 被 WorkBuddy 的
PowerShell 安全策略直接拦截（"compiles and loads .NET code at runtime"），
故该手段在此环境不可用。

本脚本改用标准库 `urllib`：
- 同样**不走 curl**，不触发 ADAS 对 curl 的拦截；
- multipart/form-data 手写实现，与 skill 的 `MultipartFormDataContent` 等价；
- 只依赖标准库，无需 `requests`（本机未安装）。

# 与 skill 的唯一差异

Step 5（删旧 release）已用 skill 原样的 PowerShell `Invoke-RestMethod` 执行完毕。
Step 6/7 因上述拦截改用本脚本。Step 1-4 与 skill 完全一致。
"""

import json
import mimetypes
import os
import subprocess
import sys
import urllib.error
import urllib.request
import uuid

REPO = "chydroid/cncoder"
API = f"https://gitee.com/api/v5/repos/{REPO}"
ROOT = r"E:\develop\cncoder"


def _default_tag() -> str:
    """从 Cargo.toml 的 [workspace.package] 读版本号，避免硬编码。

    硬编码的后果已真实发生过两次（见 pack_cli_zip.py 注释）：
    tag 停在旧版本，新建的版本没被推上去/发出去，而脚本仍打印「成功」。
    凡是「随版本变化的值」都不该写死在脚本里。
    """
    with open(os.path.join(ROOT, "Cargo.toml"), encoding="utf-8") as f:
        in_ws = False
        for line in f:
            t = line.strip()
            if t.startswith("["):
                in_ws = t == "[workspace.package]"
                continue
            if in_ws and t.startswith("version"):
                ver = t.split("=", 1)[1].strip().strip('"').strip("'")
                return f"v{ver}"
    raise RuntimeError("未能在 Cargo.toml 的 [workspace.package] 找到 version")


TAG = sys.argv[1] if len(sys.argv) > 1 else _default_tag()

# 附件：<本地路径, 上传文件名>
ASSETS = [
    (
        os.path.join(ROOT, "target", "release", "bundle", "nsis",
                     f"CnCoder_{TAG.lstrip('v')}_x64-setup.exe"),
        f"CnCoder_{TAG.lstrip('v')}_x64-setup.exe",
    ),
    (
        os.path.join(ROOT, f"CnCoder_CLI_{TAG.lstrip('v')}_x64.zip"),
        f"CnCoder_CLI_{TAG.lstrip('v')}_x64.zip",
    ),
]

RELEASE_BODY = """## CnCoder {tag}

本次修复一个**每次都会发生**的体验缺陷：调用子代理工具（`run_subagents_parallel`）
总是**先失败一次**、模型看到报错提示后再发一次才成功，白白多花一轮往返与上下文。

### 根因：容错函数写好了，却没接在真正执行的那条路径上

弱模型常把单个子任务的 `prompt` / `description` / `agent_type` 直接放在参数**顶层**
（漏包 `tasks` 数组），或把 `tasks` 写成**字符串元素数组**。项目里**早有**为此而写的
扁平参数容错 `normalize_flat_subagent_args`（v1.0.394，注释里就记录着「连续 3 次失败、
第 4 次才成功」）—— 但它只被接在**执行器的 fallback** 上，而真正执行的 **agent 拦截
路径**漏接了它。结果：首次调用直接 `InvalidArguments`，容错形同虚设。

### 修复

1. 新增 `cncoder_core::subagent::parse_parallel_tasks`，把容错**收口到一处**：
   - 识别 `tasks` / `task_list` / `subtasks` / `parameter_tasks` / `parameter=tasks`；
   - 值为 JSON 字符串时二次 parse；错 key 仍识别；
   - 无 tasks 键但顶层含 `prompt` → 自动包成单元素数组；
   - 数组元素为字符串 → 规整为 `{"prompt": s}`。
2. agent 拦截路径改用 `parse_parallel_tasks`；错误文案换成带**完整 JSON 示例**的版本。
3. 空 `tasks` 数组给出可读错误（不再静默派发 0 个任务）。
4. 延迟工具索引给 `run_subagents_parallel` 补上**必填参数形状**，让模型一次写对。

### 验证

| 项 | 结果 |
| --- | --- |
| 新增单测 `parse_parallel_tasks`（5 种写法 + 错误文案） | **2 passed / 0 failed** |
| `cargo test -p cncoder-tools --lib registry` | **20 passed / 0 failed** |
| `cargo check`（cncoder-core / cncoder-gui） | 通过 |
"""


def token() -> str:
    """优先用环境变量（GITEE_PAT），回退到 skill 指定的 token 文件。"""
    t = os.environ.get("GITEE_PAT", "").strip()
    if t:
        return t
    p = os.path.join(os.environ.get("USERPROFILE", r"C:\Users\CHY"),
                     ".gitee_token")
    with open(p, encoding="utf-8") as f:
        return f.read().strip()


TOK = token()
UA = ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")


def api(method: str, url: str, data=None, headers=None) -> dict:
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Authorization", f"token {TOK}")
    req.add_header("User-Agent", UA)
    req.add_header("Accept", "application/json")
    for k, v in (headers or {}).items():
        req.add_header(k, v)
    try:
        with urllib.request.urlopen(req, timeout=180) as r:
            body = r.read().decode("utf-8", "replace")
            return json.loads(body) if body.strip() else {}
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", "replace")
        raise SystemExit(f"HTTP {e.code} {method} {url}\n{detail}")


def local_head() -> str:
    """取本地 HEAD 的 commit sha 作为 target_commitish。

    v1.0.440 踩坑：release 先建、commit 后打，会使 tag 指向旧 commit。
    正确顺序是「先 commit + 推 tag，再建 release」，且 target_commitish 用
    **本地 HEAD 的 sha**（不是分支名），并断言它等于当前 HEAD，
    确保 release 绑定到刚推上去的那个 commit。
    """
    r = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        capture_output=True, text=True, cwd=ROOT,
    )
    if r.returncode != 0:
        raise SystemExit("git rev-parse HEAD 失败:\n" + r.stderr)
    return r.stdout.strip()


def create_release() -> str:
    head = local_head()
    payload = json.dumps({
        "tag_name": TAG,
        "name": f"CnCoder {TAG}",
        # 用 replace 而非 str.format：正文常带代码示例（`} finally {` 这种），
        # str.format 会因为单个 `{` / `}` 直接抛 ValueError（v1.0.433 实测）。
        "body": RELEASE_BODY.replace("{tag}", TAG),
        "target_commitish": head,
        "draft": False,
        "prerelease": False,
    }).encode("utf-8")
    rel = api("POST", f"{API}/releases", data=payload,
              headers={"Content-Type": "application/json; charset=utf-8"})
    rid = str(rel["id"])
    got = rel.get("target_commitish") or rel.get("commit", {}).get("sha", "")
    if got and got != head:
        raise SystemExit(
            f"target_commitish 不匹配：期望 {head}，实际 {got}；"
            "release 未绑定到刚推的 commit，终止。"
        )
    print(f"release created: id={rid} url={rel.get('html_url')} "
          f"target_commitish={got or head}(== local HEAD)")
    return rid


def upload(rid: str, path: str, name: str) -> bool:
    if not os.path.isfile(path):
        print(f"  SKIP (missing): {path}")
        return False
    boundary = f"----CnCoderFormBoundary{uuid.uuid4().hex}"
    ctype = mimetypes.guess_type(name)[0] or "application/octet-stream"

    with open(path, "rb") as f:
        payload = f.read()

    parts = bytearray()
    # file part（name 必须是 "file"，Gitee 据此识别）
    parts += f"--{boundary}\r\n".encode()
    parts += (f'Content-Disposition: form-data; name="file"; '
              f'filename="{name}"\r\n').encode("utf-8")
    parts += f"Content-Type: {ctype}\r\n\r\n".encode()
    parts += payload
    parts += f"\r\n--{boundary}--\r\n".encode()

    url = f"{API}/releases/{rid}/attach_files?access_token={TOK}"
    req = urllib.request.Request(url, data=bytes(parts), method="POST")
    req.add_header("User-Agent", UA)
    req.add_header("Content-Type", f"multipart/form-data; boundary={boundary}")
    req.add_header("Content-Length", str(len(parts)))
    try:
        with urllib.request.urlopen(req, timeout=900) as r:
            print(f"  uploaded: {name} ({len(payload)/1048576:.2f} MiB) "
                  f"HTTP {r.status}")
            return True
    except urllib.error.HTTPError as e:
        print(f"  FAILED {name}: HTTP {e.code} "
              f"{e.read().decode('utf-8','replace')[:200]}")
        return False


if __name__ == "__main__":
    rid = create_release()
    ok = all([upload(rid, p, n) for p, n in ASSETS])
    print("RESULT:", "OK" if ok else "PARTIAL")
