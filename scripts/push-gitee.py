#!/usr/bin/env python3
"""Gitee 免交互推送脚本（master + tag）。

实测踩坑（本脚本存在的原因）：
1. 本机全局配了 Git Credential Manager（GCM），直接 `git push` 会弹凭据窗口；
2. 即使设了 GIT_ASKPASS + GIT_TERMINAL_PROMPT=0，git 仍可能调用 **system 级**
   credential helper（本机是 git-credential-helper-selector），该调用**无窗口
   但会无限期挂起** —— 实测 push 卡住 1 小时 12 分、进程 CPU 增量为 0，只能强杀。
3. 故改为：把令牌放进 `http.extraHeader`（仅存在于进程命令行，不落盘），
   并用 `-c credential.helper=`（空值）清空 helper 列表。

安全约束：
- 令牌只从环境变量 GITEE_PAT 读取，**不写入 .git/config**
- remote URL 始终保持干净的 https://gitee.com/...
- 临时文件用完即删

用法：
    python scripts/push-gitee.py            # 推 master + 本地最新版本 tag（动态取，勿写死版本号）
    python scripts/push-gitee.py --no-tags  # 只推 master
"""
import base64
import os
import subprocess
import sys

REMOTE = "https://gitee.com/chydroid/sinocode.git"
# tag 取本地最新的版本 tag，**不要硬编码**。
# 硬编码的后果：本轮仍推 v1.0.423，导致新建的 v1.0.424 没被推上去
# —— 本地有、远端没有，且推送脚本报「成功」，很容易漏掉。
def _latest_tag() -> str:
    # 用仓库根（scripts/ 的上一级）作 cwd，保证从任意位置调用都取到本仓库的 tag
    repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    out = subprocess.run(
        ["git", "tag", "--list", "v*", "--sort=-v:refname"],
        capture_output=True, text=True, cwd=repo,
    )
    tags = [t.strip() for t in out.stdout.splitlines() if t.strip()]
    if not tags:
        raise RuntimeError("本地没有任何 v* tag")
    return tags[0]


TAG = _latest_tag()


def run(args, **kw):
    r = subprocess.run(args, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        # 打印时脱敏
        safe = ["***" if "extraHeader" in a else a for a in args]
        print("FAILED:", " ".join(safe))
        print(r.stdout)
        print(r.stderr)
        sys.exit(r.returncode)
    return r


def main():
    token = os.environ.get("GITEE_PAT", "").strip()
    if not token:
        sys.exit("环境变量 GITEE_PAT 未设置")

    remotes = subprocess.run(
        ["git", "remote"], capture_output=True, text=True
    ).stdout.split()
    if "origin" not in remotes:
        run(["git", "remote", "add", "origin", REMOTE])
    else:
        run(["git", "remote", "set-url", "origin", REMOTE])

    auth = "Authorization: Basic " + base64.b64encode(
        f"chydroid:{token}".encode()
    ).decode()

    # credential.helper= 传空值 → 清空 helper 列表，git 不再问任何人
    base = [
        "git",
        "-c", "credential.helper=",
        "-c", f"http.extraHeader={auth}",
        "-c", "core.askPass=",
    ]
    env = dict(os.environ)
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GCM_INTERACTIVE"] = "never"
    env["GCM_MODALPROMPT"] = "0"

    print("=== push master ===", flush=True)
    run(base + ["push", "origin", "master"], env=env)
    print("=== push tag %s ===" % TAG, flush=True)
    if "--no-tags" not in sys.argv:
        run(base + ["push", "origin", TAG], env=env)
    print("=== 推送完成 ===", flush=True)


if __name__ == "__main__":
    main()
