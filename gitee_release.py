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

修复并行子代理「已中断 / 成功率低」。**不是免费模型抽风** —— 查会话事件流 +
应用日志定位到：worker 推理超时硬编码 240s，且整批并发打同一个网关，
期间既不做并发降档、也不告诉父代理该怎么办。

### 现场（22:47 ~ 22:55 实测）

| 时间 | 事件 |
| --- | --- |
| 22:47:08 | 派 5 个 worker → 工具直接 reject「最多支持 4 个」（0ms 失败） |
| 22:47:23 | 派 4 个 worker，此后 **8 分钟无任何事件** |
| 22:52:24 | 子代理 [f6095082] 第 3 次推理超时（240s 无响应），已中断 |
| 22:53:31 | 子代理 [e2508764] 第 4 次推理超时（240s 无响应），已中断 |
| 22:54:49 | 子代理 [50819446] 已被取消 |
| 22:55:24 | 重发「继续」，整批作废 |
| 22:55:50 | 同样 4 个任务重派 → **140 秒成功** |

同一份任务换个时机就好 = 不是模型能力问题，是工具对限流零自适应。

### 三处修复

1. **限流熔断（核心）**：worker 推理超时累计成证据，达到 2 次把并发减半、
   持续限流压到 1；批次干净跑完才清零，不因偶发抖动永久降档。
2. **可操作错误文案**：超时不再只说「已中断」，而是明确
   「疑似 provider 限流或并发过高：请每批只派 N 个以内子代理（分批执行），或改用付费模型」。
3. **超额自动分批**：派发数超过并发槽位时不再整条报错，
   自动切成若干批顺序跑完再合并（上限 3 批，再多仍报错让模型自己拆）。
4. **`agent.rs` 预检同步放宽**：原先有条更早的「任务数 > 并发上限 → 秒拒」预检，
   会让子代理层的自动分批永远走不到（22:47:08 那次 5 个任务就死在这道预检）。
   现只在「槽位全满 / 超 3 批」才拒绝；两处面向模型的提示也改成
   「超出会自动分批，不必自己拆成多次调用」。

### 另修：`script` 工具从未真正跑通过

22:58:50 现场：调用 `script` 时 `duration_ms=0` 秒失败「自定义工具 'script' 未配置 command」。

根因是 `script` **内置**工具被注册成 `ToolCategory::Custom("script")`，执行器只凭分类
就把它分给「自定义工具」分支，而该分支第一件事是取 `custom_command`（内置工具没有）→
必然失败。即该工具自引入起从未执行成功过。修复：分类改 `Command`；自定义分支判据
补 `custom_command.is_some()`，防止内置工具再被误标吃掉。

### 另修：手动停止任务不再编造「进度报告」

`stop_inference` 原先会拼一段结构化收尾卡片（步骤 ✅/⬜、工具调用次数、
「可以在新对话中继续执行剩余任务」…），现精简为一行 `⚠ 任务已被您主动中断`，
对齐主流 harness 的做法。取消令牌/abort、通道清理、会话快照保存、done 事件
与 `<interrupt-start>` 标记全部保留 —— 那些是机制，不是仪式。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test --workspace --all-targets --no-fail-fast` | 全绿 / 0 failed（含 11 条新守门用例） |
| 变异验证（熔断下限 / 恢复老 reject / 去掉分批 / 退回秒拒 / 错误分类 / 撤掉分发防御） | 均正确变红 |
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


def create_release() -> str:
    payload = json.dumps({
        "tag_name": TAG,
        "name": f"CnCoder {TAG}",
        # 用 replace 而非 str.format：正文常带代码示例（`} finally {` 这种），
        # str.format 会因为单个 `{` / `}` 直接抛 ValueError（v1.0.433 实测）。
        "body": RELEASE_BODY.replace("{tag}", TAG),
        "target_commitish": "master",
        "draft": False,
        "prerelease": False,
    }).encode("utf-8")
    rel = api("POST", f"{API}/releases", data=payload,
              headers={"Content-Type": "application/json; charset=utf-8"})
    rid = str(rel["id"])
    print(f"release created: id={rid} url={rel.get('html_url')}")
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
