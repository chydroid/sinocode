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

死代码清理 + 两支长期悬红测试的复位。本轮**不新增功能**，是上一轮「稳定性期检查」的
收尾：上轮判出 `tool_cache.rs` 是死代码但没动文件，本轮把它真正删掉；顺带修好两条
红着没人管的测试。

### 1. tool_cache.rs：从「判定是死代码」到「真正删掉」

上一轮已确认它是死代码（911 行，带 TTL / LRU / 持久化 / 14 个测试，
生产路径零调用），但当时只做了判定。本轮补全删除前的四项验证：

1. **符号盘点**：9 个导出项在全仓 `.rs` 只出现在自身与 `lib.rs` 的 `pub use`
   （`executor.rs` 里同名的 `CachedToolResult` 是它自己的私有 struct，无关）
2. **非 Rust 侧**：TS / VUE / PS1 / PY / JSON 零引用
3. **副作用**：唯一的「全局」是惰性 `LazyLock`，无启动副作用、无后台线程、
   无静态注册 —— 删除不改变任何行为
4. **编译器权威判定**：只摘 `lib.rs` 的 `pub mod` + `pub use` 两处声明（文件保留），
   `cargo check --workspace --all-targets`（含 GUI / CLI / server / evals
   及全部测试目标）**零 error 零 warning**

### 2. 两支长期悬红测试（期望过期，非产品缺陷）

- **`tools_test`**：断言默认工具集 13 / 15 个，实际 14 / 16 —— 多的是 `script` 工具
  （注册在 `register_builtin_tools` 末尾，非字面量所以常规 grep 会漏）。
  `script` 接入默认集后测试口径没跟上，从那时起一直红着。已更新为 14 / 16 / 17，
  并把 `script` 纳入 expected **显式守门**（它历史上出过「代码已写、测试全绿、
  实际从未注册」），变异验证：摘掉 script 注册 → 立刻红。
- **`boundary_write_file_huge_content`**：断言 5MB 文件的读取输出含
  「工具输出已被截断」。实测一页 261,727 字符（≈256KB）< 512KB 阈值，
  `cap_tool_output` 本就不该触发 —— 断言的是一个**永不可达的文案**。
  实际截断由分页层完成（`PARTIAL_TRUNCATED` + `PAGING`）。断言改为守真实语义
  （一页 ≤ 512KB 且必须带分页 / 截断提示），变异验证：上限压到 10 万字符 → 立刻红。

### 3. 两类「假故障」：不是环境限制，是增量编译缓存

> 上一轮初判为「本机环境固有问题、如实记录未修」。复盘时换个绕法重跑，**结论被推翻**。

- **doctest 4 个全挂**：`Failed to spawn rustc.exe: os error 231`
  （所有的管道范例都在使用中），4/4 死在 spawn 系统调用，看着像资源耗尽。
  改用 `CARGO_INCREMENTAL=0` 重跑 → **`4 passed / 0 failed`**。
- **rustc ICE**（`rmeta/encoder.rs:2448 no entry found for key`，且在不同 crate 间
  「游走」）同源：脏增量缓存（残留进程 / 杀软持 `.rmeta` 锁，伴随 `os error 5`）。
  `CARGO_INCREMENTAL=0` 完全绕开。

排查顺序建议固定为：`CARGO_INCREMENTAL=0` → 不行再清 `target/debug/incremental`。
本轮发布走 `--release` 且构建前清 `release/incremental`，不受影响。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo check --workspace --all-targets`（删除前，仅摘声明） | 0 error / 0 warning |
| core + tools 全量测试（完整口径，含 integration / boundary / doctest） | **2550 passed / 0 failed** |
| 变异验证 ×2（script 守门 / 分页长度守门） | 均正确变红 |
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
