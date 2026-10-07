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

修复 4 个用户实测报告的运行期缺陷：推理模型思考输出丢失、Provider 切换提示刷屏、
插话指令未执行、小红书 LLM 设置保存失败/误报未连接。

### 一、space-bunny 等推理模型「仅工具调用轮次没有思考输出」

**现象**：使用 `stealth/space-bunny-alpha` 等推理模型时，模型返回工具调用的那些轮次
只看到工具卡片，完全看不到思考过程。

**根因**：这类推理模型在「只返回工具调用」的轮次里，把完整 reasoning 放在**最后一个
chunk 的 `choices[].message.reasoning_content`**（而非逐 delta 流式下发的
`delta.reasoning_content`）。而 `collect_stream` 只读取 `choice.delta`，且 `StreamChoice`
结构体没有 `message` 字段 —— serde 对未知字段静默忽略，于是这段思考被整体丢弃。
（这与非流式响应 `ChatResponse.choices[i].message.reasoning_content` 的形状一致。）

**修复**：
- `OpenAiSseStream`（`provider.rs`）解析每个 chunk 时，用 raw JSON 兜底提取
  `choices[0].message.reasoning_content`（及 `reasoning` 别名），**仅当 delta 阶段完全无
  思考时**并入 `delta.thinking`，避免与已流式下发的思考重复。思考块渲染在工具卡片上方。
- `collect_stream` 累计思考文本存入 `last_inference_reasoning`，`step_infer` 写入助手消息的
  `reasoning_content`（此前 `assistant_with_tools` 恒为 `None`，思考从不持久化）。
- 新增回归测试 `test_sse_stream_maps_final_message_reasoning_to_thinking`。

### 二、小红书 LLM 设置保存失败 / 正常可用却显示「未连接」

**根因**：小红书 provider 的 `model` 字段是过时值 `glm-5.3-flash`（该模型实际不存在），
真实可用模型是 `dots3-note-prev`（在 `available_models` 中）。GUI 校验「默认模型必须在
模型列表中」失败 → 无法保存；连接测试用不存在的模型 → 误判失败；`health_check` 只按
`available_models` 匹配 provider → 匹配不到而误报「未连接」。

**修复**：
- `Settings.tsx`：默认模型不在 `available_models` 时自动并入；连接测试改用真实可用模型。
- `lib.rs` `health_check`：provider 匹配同时按 `available_models` **或** `default_model`。

### 三、Provider 自动切换提示每轮刷屏

**现象**：任务运行中因模型无输出自动切换 provider 后，**每轮迭代**都提示
`provider 切换：X → Y（原因：…），将重发约 N input tokens`。

**修复**：`step_infer` 新增 `last_failover_notice` 去重 —— 同一 from→to 切换只提示一次，
fallback 解除时清空。

### 四、任务执行中间「插话」指令未执行

**根因**：插话软中断只在迭代边界与工具调用后消费；若插话在最后一轮推理期间到达，
agent 直接进入收尾 `return`，错过消费点，指令残留队列永不执行。

**修复**：`Responding` 收尾前检查 `pending_count>0`，若有未消费软中断则重新进入主循环执行。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-core --lib` | **2005 passed / 0 failed** |
| `cargo test -p cncoder-models --lib` | **270 passed / 0 failed**（含新增 SSE 回归测试） |
| GUI `vitest run` | **276 passed / 0 failed**（20 个测试文件） |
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
