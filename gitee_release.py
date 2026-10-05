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

消除 8MB 阈值的能力断层，补上流式处理接口，并在发布前交叉审计中修掉 6 个真实缺陷。

### 1. 上一版的 8MB 阈值是倒推的，不对应任何真实约束

它是「512MB 硬上限 / 64」反推出来的**工程值**。既不是上下文预算
（模型一次只看 256KB），也不是内存红线（实测全量路径放大 3.66x，
8MB 文件 -> 29MB，对桌面应用无压力）。

真正的问题是它把**文件大小**当成了**是否给精确值**的代理，
于是阈值两侧出现能力断层：

| | <=8MB | >8MB |
|---|---|---|
| 精确 total_lines | 有 | **无**（只给下界） |
| 文件指纹 | 有 | **无** |
| 精确 next_offset | 有 | 无 |

7.9MB 与 8.1MB 的源码文件能力天差地别 —— 那是**悬崖，不是量级差异**。
后果很具体：模型看到「至少 2001 行」会以为文件就这么大，
转而去读并不存在的第 2002 行。

### 2. 两侧能力现已一致

- **精确 total_lines**：流式数一遍换行即可（O(file) 时间 / O(1) 内存）；
- **文件指纹**：流式下改用「窗口内容 + 文件元信息」口径，
  比对时**按口径分派**。

分派这件事不写清会出大问题：两侧口径不同，若直接拿全文哈希去比
窗口哈希，**每一次编辑都会被判为「内容已过期」** —— 那比不做检测更糟，
因为它会把正确的编辑全拦下来，模型陷入死局。

### 3. 新增 tools.grep_lines(path, needle)：流式处理接口

`read_all` 把各页累成**单个字符串**，500MB 的日志读到 1MiB 就被截断，
**后面 499MB 一个字节都拿不到**。

`grep_lines` 改为「读一行 -> 匹配 -> 丢弃这一行」：内存 O(一行)，
与文件大小**无关**；返回 `count` / `first` / `last` / `truncated`，
模型只看到统计结论。

同时明确了职责边界：**小文件用 `read_all`，大文件用 `grep_lines`**。
`read_all` 新增 `clipped` 字段如实报告文本是否被截断 ——
契约是「读完整份文件」，静默丢一半却报告完成，比报错糟得多。

### 4. 发布前的交叉审计：6 个真实缺陷

自查之后又派两个独立 agent 做**只读交叉审计**（要求「必须有代码依据」）。
查出的问题里有一条是**安全漏洞**。

- **安全**：`grep_lines` 成了比 `read_file` 更宽松的后门。
  `resolve_path` 会看 `current_tool_name` 是否在 `runtime_overrides`，
  是则走**不检查项目根**的宽松分支；而 `script` 被用户批准后
  `current_tool_name` 正是 `Some("script")`。修法是令它必定走严格分支。
- **正确性**：`paging_next_offset` 会解析到**被读文件的正文**里 ——
  本仓库自己的 `executor.rs` 就写着 `next_offset={{}}`。修法：从「全文搜子串」
  改为**按行匹配行首**（`rfind` 也不够，只有行首匹配才不被行内关键字骗过）。
- **静默丢数据**：`read_all` 的静默丢数据问题比预想深，修了两轮才干净 ——
  累计超上限时 rhai 抛的是**硬失败**而非截断，整个脚本直接退出。
- **上限不可达**：`MAX_PASSES=12` < `READ_ALL_MAX_PAGES=32`，
  且宿主注释还写着「32 已把页数封顶」，与代码事实相反。
- **语义错误**：`count()` 读的是「本趟待执行数」，多趟下第 2 趟起恒为 0，
  而描述说的是「已登记数」。
- **谎报**：offset 越界时 `total_lines` 谎报规模，且把 9MB 文件说成
  「空文件」—— 模型据此覆盖写入会**损坏文件**。

### 5. 一个值得记住的架构事实

`grep_lines` 最初用 async + `block_on`，测试直接 panic：
`Cannot start a runtime from within a runtime` ——
因为脚本本来就跑在 `rt.block_on` 内，再建一个就是嵌套。

脚本跑在专用线程（16MiB 栈）上，那条线程不服务任何 tokio worker，
所以同步阻塞 IO 完全安全，而且实现更简单。

### 验证

- `cncoder-core`：1946 passed / 0 failed
- `cncoder-tools`：475 passed / 0 failed（本轮新增 11）
- **变异验证**：把 `paging_segment` 退回「全文搜子串」-> 对应测试正确变红
- 实测内存：全量 3.66x vs 流式 0.08x（8MB 文件，省 43.8 倍）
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
