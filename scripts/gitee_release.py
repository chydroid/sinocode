"""Gitee Release 创建 + 附件上传（历史手动工具；2026-12-22 起正式发布已停用）。

注意：发行包现已统一由 GitHub Actions `.github/workflows/release.yml` 构建发布，
Gitee 仅同步源码与 tag，不再上传 release 安装包；正式发版走 `scripts/publish.ps1`
（不调用本脚本）。本文件仅作为历史/应急参考保留，不要接入发布流程。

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
import os
import subprocess
import sys
import urllib.error
import urllib.request
import uuid

REPO = "chydroid/sinocode"
API = f"https://gitee.com/api/v5/repos/{REPO}"
# 仓库根 = 本脚本所在目录的上一级（scripts/ → 仓库根；此前硬编码 E 盘路径，仓库迁到 D 盘后会全部 SKIP）。
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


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


def _build_triple() -> str:
    """读 .cargo/config.toml 的 [build].target（设了三元组则产物多一层子目录）。"""
    import re

    cfg = os.path.join(ROOT, ".cargo", "config.toml")
    if not os.path.isfile(cfg):
        return ""
    text = open(cfg, encoding="utf-8").read()
    m = re.search(r'(?m)^\s*target\s*=\s*"([^"]+)"', text)
    return m.group(1) if m else ""


def find_artifact(rel: str):
    """在候选 target 根目录下定位构建产物（rel 形如 "bundle/nsis/x.exe"）。

    target 根目录本身也会变（CARGO_TARGET_DIR 被外部脚本覆盖时，
    本仓库历史用过 target-gnu-cli / target-gnu-gui）。原先硬编码
    target/release/... 会让附件「明明存在却被 SKIP」。
    """
    triple = _build_triple()
    roots = []
    env_dir = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if env_dir:
        roots.append(env_dir if os.path.isabs(env_dir) else os.path.join(ROOT, env_dir))
    roots += [os.path.join(ROOT, n) for n in ("target", "target-gnu-cli", "target-gnu-gui")]
    seen = set()
    for root in roots:
        if root in seen:
            continue
        seen.add(root)
        for prefix in ([triple] if triple else []) + [""]:
            p = os.path.join(root, prefix, "release", rel)
            if os.path.isfile(p):
                return p
    return None


# 附件：<本地路径, 上传文件名>
SETUP_NAME = f"SinoCode_{TAG.lstrip('v')}_x64-setup.exe"
CLI_NAME = f"SinoCode_CLI_{TAG.lstrip('v')}_win64.zip"
ASSETS = [
    (find_artifact(os.path.join("bundle", "nsis", SETUP_NAME)) or
     os.path.join(ROOT, "target", "release", "bundle", "nsis", SETUP_NAME),
     SETUP_NAME),
    (os.path.join(ROOT, CLI_NAME), CLI_NAME),
]

# 用 replace 而非 str.format 渲染正文（正文常带代码示例，`} finally {` 这种会
# 让 str.format 抛 ValueError，v1.0.433 实测）。
# 用 r-string：正文会写 Windows 路径（如 target\release\bundle\nsis），
# 普通字符串里 \r \b \n 会被解释成控制字符，把正文写成乱码（v1.0.475 实测）。
RELEASE_BODY = r"""## SinoCode {tag}

本版围绕「子代理协作的失真与空转」修复五处问题（均来自 2026-10-15 真实会话
`session_202610152212372570000` 的实证；第五处为本次发版踩中的工具链缺陷）。

### 一、子代理结论摘要：无结构输出不再被摘成「自我矛盾的推理开头」

- **现象**：`general-2` 的 15 页结论在父代理侧只呈现为「Hmm, let me reconsider…」
  「BUT — hold on…」这类反复自问自答，读不到任何结论。
- **根因**：该结论是整段**推理散文**，「逐行验证」「结论」等词在自问自答里反复
  出现，摘要器的状态行筛选只看关键词，于是把**思维行**当成了结论行。
- **修复**：① 兜底由「取开头」改为「取结尾」（模型真正的判断落在结尾）；
  ② 无结构输出**先判出来**——按**行长分布**判定（结构化交付物必然是短行项目
  符号），段落式长行占多数即跳过两轮行筛选，直接取结尾结论区。
  该会话中父代理为此白翻 15 页、多花 20 次 `read_tool_result`。

### 二、推理超时上限：流式上限取 `max(inference_timeout, thinking_only_timeout)`

- **现象**：`路由推理超时（120秒）` 复现 36 次 / 7 个会话，健康的长思考流被掐断，
  回退非流式再耗 120s 又超时 → 整个迭代重跑。
- **根因**：路由分支把 120s 总时长上限套在整个流式推理（含全量消费）外层，
  180s 的纯思考判据根本没有机会生效。
- **修复**：流式路径上限取两者较大值；非流式回退仍用 `inference_timeout`。

### 三、跨迭代「重复轮询」去重

- **现象**：等待子代理批次时，5 个连续迭代以同参数 `read_tool_result(batch_id)`，
  同一页还读了两遍。
- **根因 A**：同轮去重（内容指纹 / 只读同参）均在**每轮推理开始时清空**，跨迭代抓不到。
- **根因 B**：运行中批次的进度文案每次都刷新「已运行约 N 秒」，若按原文取指纹，
  这类空转**永远抓不住**。
- **修复**：新增跨轮保留的 `poll_repeat_state`（内容变化自动重置），在共享的
  `finalize_tool_call` 中抑制实质重复的读取；并用 `normalize_poll_volatile` 只
  归一化易变的「已运行约 N 秒」——`k/N` 与子代理状态变化仍放行，分页头不受影响。

### 四、子代理「实际落盘」账本

- **现象**：`general-3` 自述修好 `bullet.py` 三处，其中 `:52` 边界项从未落盘；
  父代理无法分辨「自述已修复」与「真的写进磁盘」，只能逐文件重读、再亲手改一遍。
- **修复**：`SubagentResult` 新增 `files_written` / `write_failures`，由子代理
  **执行结果**（而非模型自述）在循环内如实累计；回交文案新增「落盘:」行——
  全失败时显式标注其结论里的「已修复/已改动」**不可信**。

### 五、发版工具链：产物路径按 target 三元组解析

- **现象**：本次发版时 NSIS 包已成功打出，`build.ps1` 却报「未找到预期文件」并
  exit 1，导致后续 CLI zip 未生成。
- **根因**：脚本硬编码 `target\release\bundle\nsis`，而 `.cargo\config.toml` 的
  `[build] target = "x86_64-pc-windows-gnu"` 会让产物落在 `target\<triple>\release\`。
- **修复**：按 `[build].target` 与 `CARGO_TARGET_DIR` 逐个候选目录定位；
  `pack_cli_zip.py` / `gitee_release.py` / `verify_release.py` 同步改用同一解析逻辑。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p sinocode-core` | 2035 + 59 + 13 + 5 passed / 0 failed |
| `cargo check --workspace` | 无错误 |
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
        "name": f"SinoCode {TAG}",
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
    boundary = f"----SinoCodeFormBoundary{uuid.uuid4().hex}"
    # 固定 application/octet-stream：**不要**按文件名推断类型。
    # v1.0.475 实测：zip 被推断成 application/zip 后，Gitee 网关在传输中直接
    # RST（Errno 10054 远程主机强迫关闭了一个现有的连接），重试 5 次全失败；
    # 同一文件改声明 octet-stream 后一次成功。exe 走 x-msdownload 无此问题。
    ctype = "application/octet-stream"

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
