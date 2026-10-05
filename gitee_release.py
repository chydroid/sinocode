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

稳定性期三项检查：缓存修复、工具可靠性、19 条新测试。

本轮**不��功能**，而是回头检查。三项检查各找出真实缺陷 —— 其中缓存那一项
藏着两个生产级 bug，而它们能长期存在的原因很朴素：

**`result_cache` 从来没有任何测试。**

零测试不只是「覆盖率低」，而是**根本不可观测**（没有任何接口能看它）。

### 1. 输入缓存：先摸清有几套实现

盘点后发现「缓存」在本项目指 **6+ 个不同实现**：`result_cache`（工具结果）、
`prompt_cache.rs`（前缀缓存）、`cache_tracker.rs`（前缀哈希违背检测）、
`tool_result_store`、`tool_cache.rs`、`TokenCache`、`McpSchemaCache`、
`embed_cache`、`PricingCache` 等。

顺带发现 `tool_cache.rs`（911 行，带 TTL / LRU / 持久化 / 14 个测试）
在生产路径上**零调用点** —— 是一整套已实现但从未接线的模块。

**教训**：先盘点再动手，否则很容易只改了用户没在意的那个。

### 2. result_cache 修三个缺陷

#### (1) 缓存永不失效（严重）

mtime 用 `std::fs::metadata(path)`，按**进程当前目录**解析；而 `read_file`
内部用的是 `context.working_dir`。进程 cwd 从不与后者同步，于是相对路径
在 cwd 下不存在 -> mtime 恒为 0 -> 键恒定 -> **文件被改了也不失效**。

后果是「越用越错」：命中率反而接近 100%，返回的全是陈旧内容。

修法：先按工具的解析基准解析成绝对路径再取 mtime；**取不到就不缓存**，
宁可少命中也不返回陈旧数据。绝不 `unwrap_or(0)` —— 那等于「永远不失效」。

#### (2) 缓存命中绕过 512KB 输出封顶

原顺序是「先写缓存 -> 后 cap_tool_output」，而命中时直接 return
**跳过封顶**。于是同一份超 512KB 的输出：首读被封顶、二读（命中）原样返回
—— **大输出可以靠缓存绕过封顶**。

修法：改为「先封顶 -> 再写缓存」，两条路径口径一致。

#### (3) 只读 MCP 工具清空整个缓存

判定是 `is_mcp_tool || is_write_operation(...)`，于是**任何** MCP 工具
（含只读的 builtin_memory / builtin_sqlite / builtin_github）
执行前都 `clear_result_cache()` —— 把所有 read_file / search_files
的缓存作废。这些工具**没有文件副作用**，纯属自伤命中率。

修法：只对**确实有副作用**的 MCP 工具清缓存。

### 3. 内置工具：修一个 schema 与实现不一致

`todo_write` 的 schema 要求 `items.required: ["content"]` 且**未声明**
`description` 字段；而执行代码明确兼容 `description`，agent 层也有测试
真的在用它。**结果是那段兼容代码永远走不到** —— 模型用 `description`
会被 schema 先拦下。

修法：schema 补上 `description` 别名并放宽 `required`（执行层有兜底）。

同时补齐了此前**工具层零覆盖**的测试：`todo_write`、`kill_background_command`、
`check_command`、`list_background_commands`。

### 4. 一次误判，如实记录

我断言 `args_hash` 不做键序归一化会导致「缓存大量漏命中」。
**实测后确认推断错误**：本项目未启用 serde_json 的 `preserve_order`，
`Map` 就是 `BTreeMap`（键自动排序），`to_string()` 本来就规范。

已回滚那项「修复」（它解决的是不存在的问题），但保留注释记录这个
**易复发的脆弱依赖**：一旦有人为别的目的打开 `preserve_order`，
键序问题会立刻出现且**无任何报错**，只表现为「缓存好像不太命中」。

**教训**：关于数据结构默认行为的推断，先读依赖的实际 feature 声明，别靠常识。

### 5. 变异验证

| 变异 | 结果 |
|---|---|
| 键序归一化 -> 退回 to_string | 测试**仍全绿**（印证本来就没问题） |
| mtime 基准目录 -> 退回进程 cwd | 对应测试变红 |
| 封顶顺序 -> 退回「先写缓存后封顶」 | **4 条**变红 |

### 验证

- `cncoder-core`：1946 passed / 0 failed
- `cncoder-tools`：494 passed / 0 failed（本轮新增 19）
- `cncoder-gui` `cargo check` 零告警；前端 `tsc --noEmit` exit 0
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
        "body": RELEASE_BODY.format(tag=TAG),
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
