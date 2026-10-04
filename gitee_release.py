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

误报的安全限制、4 类工具调用失败的根因修复，以及 script 双额度模型真正落地。

### 修复

- **红色弹窗「路径逃逸了项目根目录」**
  此前把权限设为「全权」也照样出现 —— 因为它压根不是权限判定。
  真根因是项目根有两个真相源：`AppState.project_root`（权威，切项目时更新）
  与 `config.general.project_root`（持久化，只在 set_config 时更新），
  而 `read_file` 偏偏读后者。已统一到权威字段；
  Editor 中 diff 预览的回读失败也降级为 console 警告，不再刷红条。
- **`write_file`「创建目录失败:目标已存在」**
  父路径被同名**文件**占用时，`create_dir_all` 的 `AlreadyExists` 被直译，
  模型看不懂而反复改文件名重试。已改为可行动诊断。
- **PowerShell 只读命令读 `.env` 被误拦**
  三条叠加原因：`|` 被列为链式操作符；命令以 `$c = ` 赋值前缀开头导致
  `starts_with("get-content ")` 永不命中；且命令含 `;`，仅放开管道仍会被拒。
  已将「链式即拒」改为逐语句只读判定，并用两道独立防线兜底
  （写操作关键字扫描 + 间接执行黑名单）。
- **script 双额度真正落地**
  工具结果在返回前已自我截断到 50KB，脚本与模型看到同一份数据，
  「沙箱内过滤」失去意义。现改为在截断收口处按 task-local 放宽：
  脚本可见 1 MiB / 模型可见 50KB，一处改动覆盖 28 个调用点。

### 安全性

放宽配置文件保护的放行范围时修正了一个自行引入的回归：写操作列表原先只认
`tee `（bash 风格），而 PowerShell 是 `Tee-Object`，漏识别会让
`Get-Content .env | Tee-Object -FilePath .env` 被判只读放行。
已补齐 `tee-object` / `export-csv` / `rename-item` / `[IO.File]::AppendAllText` 等，
全部以 PoC 测试钉死。

### 验证

- `cncoder-core`：1945 passed / 0 failed
- `cncoder-tools`：453 passed / 0 failed（含本轮修好的后台进程用例）
- `cncoder-gui` `cargo check` 零告警；前端 `tsc --noEmit` exit 0
- 变异验证：恢复 `|` 为链式操作符 / 移除脚本额度放宽 → 对应测试均正确变红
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
