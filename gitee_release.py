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

修复 `run_command` 频繁中断：命令超时不再被硬杀，转入后台继续执行，并每 60 秒自动轮询。

### 一、真正的根因：时限判定此前几乎从未生效

排查发现，三条时限判定（用户 `timeout_ms` / `MAX_FOREGROUND_WALL` / 空闲超时）
都写在 `execute_run_command_streaming` 的 `select!` 里一个 `sleep(1s)` 分支中。

**`select!` 每轮循环都会重建所有分支的 future** —— 别的分支（最常见：stdout 读到一行）
一旦先完成，那个 `sleep(1s)` future 就被 drop，**1 秒计时归零重来**。于是对
**持续输出**的命令（编译进度条、带进度条的测试、ping），该分支永远等不满 1 秒：

- `user_timeout` 到期不触发
- `MAX_FOREGROUND_WALL = 600` 同样形同虚设
- 只有空闲超时碰巧能用（空闲时本就没输出，sleep 能跑满）

实测证据（每秒输出一行的循环 + `timeout_ms: 500`）：

| | 耗时 | background_id |
| --- | --- | --- |
| 修复前 | 跑满 **30.16 秒**才返回 | `None`（时限完全没触发） |
| 修复后 | **517 毫秒**返回 | `Some(1)`，进程仍存活 |

**修复**：三条判定全部移入**已存在的 100ms `tick` 分支** —— `tokio::time::interval`
跨循环累积计时，不受 select 分支抖动影响。

### 二、超时语义：硬杀 → 移交后台

| 层 | 修复前 | 修复后 |
| --- | --- | --- |
| 用户显式 `timeout_ms` | **`terminate_tree()` 硬杀整棵进程树** | 移交后台，进程继续跑 |
| 非流式默认超时 | 生产 `command_timeout_secs=120` 偏短 | 下限抬到 **180 秒** |
| `MAX_FOREGROUND_WALL` | 600 秒 | **180 秒** |

- 模型显式传 `timeout_ms` 后被硬杀，只看到「命令执行超时，已终止」，无法得知命令其实
  已跑完 99% —— 这是用户感知「经常中断」的直接来源。
- `MAX_FOREGROUND_WALL` 原为 600 秒，意味着持续输出的长命令要占住 agent 整整 10 分钟
  才转背景，期间用户无法插话、agent 无法推进下一步。
- 非流式路径走 `spawn_blocking` 无法中途移交，故只抬高其默认下限；模型显式传值仍按
  其本意生效，不被改写。

### 三、轮询 120s → 60s，且结束不再静默

- 看护任务间隔 **120s → 60s**；静默容忍 5 → **10** 次（间隔减半但总时长仍约 10 分钟，
  判定标准不变）。
- **进程结束时主动推送退出码 + 输出尾部**（原为静默 return，用户无从判断命令成功还是
  失败）。与「不中断」配套：既然不终止，就得让用户看得见最终结果。确属卡死才 kill。
- 提示语改为「进程未被终止，仍在继续运行」+「每 60 秒自动检查一次」，避免模型误以为
  命令已死而重复发起同一个命令。

### 四、工具 schema 同步

`run_command` 的 `timeout_ms` 描述原为「超时毫秒」，容易被模型理解为「到点就杀」。
改为明确说明这是「等多久后转后台而非杀掉」，并建议长任务省略或设大。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-tools --lib` | **526 passed / 0 failed** |
| `cargo test -p cncoder-tools --tests` | **39 passed / 0 failed**（9+10+20） |
| `cargo test -p cncoder-core --lib` | **2005 passed / 0 failed** |
| `cargo test -p cncoder-core --test integration` | **59 passed / 0 failed** |

新增 3 条回归测试，其中主测试**已做有效性验证**：把修复临时退回硬杀实现后精确失败于
「期望提示转入后台执行，实际: 命令退出码: 1」，恢复后 3/3 稳定通过。
测试素材用**纯计算的每秒输出一行循环**而非 `ping` —— `ping` 依赖 ICMP，沙箱/容器内
可能立刻退化为退出码 1，使测试随机失败。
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
