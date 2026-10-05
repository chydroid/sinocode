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

大文件读取改为分页，且分页由脚本层自动完成 —— 模型不必再操心这件事。

### 1. read_file 分页

- 默认一页 = **2000 行 / 256KB**（此前读到文件末尾，上限 10MB）
- 只要还有内容，必然给出机器可解析的续读信号
  `[PAGING next_offset=N has_more=true]`
- >8MB 走流式路径：跳过段只数换行不解码，瞬时内存从约 4~5 倍文件体积
  降到 O(1) + 窗口；`total_lines` 给下界 `N+`，不做全文扫描
- 行数与字节数双限（只限行数挡不住一行几 MB 的 JSONL）

### 2. 三个既有缺陷

它们的共同点是**功能正常、代价悄悄翻倍**：

| 缺陷 | 后果 |
|---|---|
| 只给 `limit` 时 `limit` 被整个丢弃 | 模型说「读 200 行」，实际拿到整个文件 |
| 传了 `limit` 时不给续读信号 | 模型以为文件只有 200 行，后面 800 行永远读不到 |
| 结果缓存键不区分额度模式 | 脚本命中模型侧的小结果，双额度**静默失效** |

第三条最隐蔽：所有工具都「成功」，只是脚本拿到的数据比预期少。

### 3. script 两趟 -> 有界多趟

固定两趟下，第 2 趟只能读第 1 趟的结果，不可能「读完第 1 页再决定读第 2 页」，
而这恰是大文件处理的全部工作量所在。

- 停机条件：本趟无新调用 / 12 趟上限 / 预算耗尽
- 配套同参去重（键用序列化回写的规范形式，JSON 键顺序不同也算同一调用）。
  没有它，重放时那句 `invoke` 每趟都产生新调用，循环**永不停机**
- 结果改为累积追加，第 k 趟能看到前 k-1 趟的全部结果

新增 `tools.read_all(path, max_pages)`，返回 map 含
`text` / `pages` / `complete` / `ok`：自动翻到 EOF，拼接时剥掉机器可读行。
**模型只写一句 `read_all`，不需要知道分页存在。**
脚本模式页额度放大到 20000 行 / 1MiB（模型侧 2000 行 / 256KB）。

### 4. 工具描述与脚本层分工

`read_file` 说清「默认一页 + 末尾给 next_offset」，并指向 `read_all` 处理
「要整份」的场景；`script` 指南明确「结果不是立刻可读，但脚本会自动进入
下一轮，无需模型干预」。

### 验证

- `cncoder-core`：1946 passed / 0 failed
- `cncoder-tools`：465 passed / 0 failed（本轮新增 13）
- 变异验证：恢复 `limit` 丢弃缺陷 -> 对应测试变红；移除两道去重检查 ->
  去重测试变红（第一版变异只移除一道、测试**未**变红，由此确认双检查
  是必要的防御纵深，而非冗余）
- 跨 crate 契约：上下文优化压缩元信息时必须保留 PAGING 段，
  否则模型把一页当全文、分页静默失效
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
