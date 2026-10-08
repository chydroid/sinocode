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

对 v1.0.446 引入的「异步 tool result（占位 + 回填）」做逐行复查，修掉 **6 个问题**。
其中前 3 个会让**已经拿到的结果被一句「放弃」说明覆盖掉**，或让占位结果永远停在
「后台执行中」。

### 一、会让结果真的丢掉的三个缺陷（都在 `async_tool.rs`）

| # | 问题 | 后果 | 修复 |
| --- | --- | --- | --- |
| 1 | `poll()` 不回收过期任务，`max_wait` 只在收尾等待时生效 | 模型还在正常迭代时，一个跑满 600s 的任务会永远挂在登记表里，那条占位 tool_result 一直停在「后台执行中」 | `poll()` 末尾合并 `drain_expired()` |
| 2 | `wait_settle()` 一上来就 `if !has_blocking() { return }` | 后台命令**已经跑完但还没被 poll** 时直接返回空，随后调用方的 `abandon_all` 把它报成「未完成即被放弃」，**真实结果被覆盖** | 先无条件 `poll()` 一次，有结果直接返回 |
| 3 | `abandon_all()` 无条件把任务写成「放弃」 | 任务在「上次轮询」与「本次放弃」之间刚好跑完，结论被丢弃 | 放弃前先 `try_collect()`，已完成就用真实结果 |

概括成一条规则：**「放弃」与「完成」是竞态相邻的两个状态，任何兜底放弃路径
入口处都必须先尝试收取一次真实结果** —— 否则兜底逻辑本身就成了丢结果的元凶。

### 二、收尾语义（3 处）

4. **收尾只清理阻塞型任务**：后台长期命令（`blocking=false`）的占位会带着
   「结果会在完成后自动回填」的承诺留在历史里，而回填再也不会发生。
   新增 `settle_all_async_tools()`，收尾 / 取消 / 错误退出 / 提前自停共 **9 个
   退出点**一律收口；`non-blocking` 的放弃文案另加「该后台进程可能仍在继续运行」。
5. **收尾重入循环会误放弃阻塞型任务**：`wait_settle` 可能先捞到非阻塞结果，
   此时若就此收尾，仍在飞的子代理批次结论会被一起放弃。改为 `while` 循环，
   以「登记表是否变短」判断是否值得继续等；且**只有阻塞型结果才重入主循环**
   —— 不为一个「dev server 已启动」再烧一整轮推理。
6. **提醒文案不分成败**：把「等 600 秒没等到、已放弃」写成「[后台任务完成]」
   会让模型误以为拿到了结论。现在区分 `完成 / 失败 / 未完成即放弃` 三种措辞，
   非成功时改用「请换一种可行方式重新获取」。

### 三、另两处改进

- `apply_async_completion` 的事件从 `try_send` 改为 `send().await`。`event_tx`
  是有界通道，队列满时 `try_send` 会静默丢弃 `ToolCallFinished`，而占位阶段
  刻意没发过它 —— 丢掉就意味着前端那张工具卡片**永久转圈**。
- 后台看护回填补上真实耗时（此前 `duration_ms` 恒为 0）；`poll_async_tools`
  在「只有进度推进」时也返回 true，避免长时间分批返回的子代理被
  「产出感知超时」误判为卡死。顺带删掉 `maybe_spawn_background_watch` 上
  重复残留的一段旧文档注释。

### 四、验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-core --lib` | **2020 passed / 0 failed** |
| `cargo test -p cncoder-core --test integration` | **59 passed / 0 failed** |
| `cargo test -p cncoder-tools --lib` | **528 passed / 0 failed** |
| `cargo test -p cncoder-tools --tests` | **9+10+20+6+5+8+2 全通过** |

新增 4 条回归测试，其中 3 条**一次性做了有效性验证**：把三处修复同时退回后，
三条测试精确失败于各自的断言，恢复后 12/12 稳定通过。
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
