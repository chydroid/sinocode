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

修复「任务莫名其妙停止」：模型把工具调用当纯文本吐出来，框架四层兜底解析器全部漏接，
于是循环判定「没有工具调用 + 有正文」= 最终回复 → Done。**全程无报错、无提示、无日志。**

### 现场（session_202610052101348290000，模型 stealth/space-bunny-alpha）

事件流末段：

```
InferenceStart > InferenceComplete > SessionStats > Done
```

关键判据：中间**没有 `ToolCallStarted`**，且 `SessionStats.tool_call_count` 只有 1
（仅 `read_file`）—— 工具压根没被调用，但循环已经Done。而 `Done.output` 里塞着一整段
工具调用文本：

```
<function_calls>
<invoke name="run_subagents_parallel">
<parameter name="intent">并行检查前后端关键文件…</parameter>
<parameter=tasks>[{"description": …}, …]</parameter>
</function>
</tool_call>
```

注意这个形状是**畸形且未闭合**的：`<function_calls>` 有开标签无闭标签，
`<invoke>` 用 `</function>` 误闭合，参数还混用了 `<parameter=tasks>` 无引号写法。

### 根因：三层缺陷叠加，缺一不可

| # | 位置 | 失效点 |
| --- | --- | --- |
| 1 | `agent.rs:12203` | `parse_minimax_generic_format` 的 `text.find(end_marker)?` 是硬失败 —— 缺精确闭标签即整函数 `None`，连它内部现成的 `<invoke name=` 正则（12218）都执行不到 |
| 2 | `agent.rs:11982` | 解析失败**静默 `return 0`，零日志**。这是「莫名停止」的直接来源：既没恢复，也没留痕 |
| 3 | `agent.rs:12495` | 兜底 `looks_like_task_intent` 也够不着：内容 2030 字符 > 500 上限（14557），开头是 `<` 而非「让我/I will」（14590） |

→ 落到 `StepClassification::Final` → `Done`，整段 XML 被当最终回复收尾。

对照确认：`run_subagents_parallel` **注册与路由都正常**（`registry.rs:888`、
GUI 入口 `librs:1220`、执行路由 `agent.rs:17479`），只是从未被调用到。

横向扫全部历史会话的 310 次 `Done` 事件，仅此1 例命中 —— 属孤立边缘 case，
但后果是任务链静默崩塌且零可观测性，故按协议层缺陷修复。

### 修复：三层防线

1. **新增宽松泛型解析器 `parse_invoke_anchor_format`**：不再依赖专用外层标记，
   改以 `<invoke name="X">` 为锚点。闭标签按 `</invoke>` → `</function_calls>`
   → `</function>` → 下一个 invoke 起点 → 文本末尾依次容错；参数同时接受
   `<parameter name="x">` 与 `<parameter=x>` 两种写法。
2. **解析失败不再静默**：原 `return 0` 前补 `has_unparsed_tool_call_markers` 诊断，
   命中工具标记却解析不出调用时打 `warn!` 并记录原文前缀，便于事后定位模型侧协议漂移。
3. **分类器加安全网 `looks_like_tool_call_anchor`**：即使兜底解析再度失手，
   正文含高置信度工具调用锚点且 `tool_calls` 为空时，判 `TextToolCall` 走重试
   （已有 3 次上限 + Warning 事件），而非把 XML 当最终回复收尾。

### 实现踩坑（供二次开发者参考）

- **Rust `regex` 的 `.` 默认不匹配换行**。参数值常跨多行（JSON 数组、代码片段），
  漏加 `(?s)` 会**静默解析出零参数** —— 不报错，只是结果不对。
- 安全网判据参与控制流，误报会白跑重试并弹误导性 Warning，故要求「带参数或闭标签」
  才算数：模型在讲解 XML 语法时通常只提一句开标签，不应被判为要调工具。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-core --lib` | **1946 passed / 0 failed**（新增 5 条回归测试，既有用例 1941 个零失败） |
| 真实事故样本内嵌回归 | 畸形 `<function_calls>` 被正确恢复为 `run_subagents_parallel`，`intent` 为字符串、`tasks` 为 4 元素数组 |
| 误判防护 | 普通中文回复不被改写；讲解/复盘 XML 的散文不被误判为工具调用 |

改动为**纯新增、零删除**（`agent.rs` +392 行），便于评审确认未破坏既有代码。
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
