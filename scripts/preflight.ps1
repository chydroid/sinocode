#!/usr/bin/env pwsh
<#
.SYNOPSIS
    提交 / 推送前的本地预检：按 CI 的命令矩阵逐条复刻门禁，并用 WSL 补上 Linux cfg 面。

.DESCRIPTION
    背景（2026-12-09 CI 事故）：`crates/sinocode-tools/src/executor/search_shell.rs`
    的 `CommandInvocation::CmdRaw` 只在 `#[cfg(windows)]` 分支里构造。本机是
    Windows，`cargo clippy` 看得到构造点，怎样都绿；GitHub runner 是 Linux，
    该变体成为「never constructed」，`-D warnings` 直接把 Clippy 与
    Feature Combos（extension-wasm）两个 job 打红。同类问题还有：

      - 本机 clippy 不带 `-D warnings`（publish.ps1 旧质量门只要求 exit 0），
        warning 永远不阻断；
      - CI 的 `cargo clippy -p sinocode-plugins --features extension-wasm`
        在本地序列里完全没有对应步骤；
      - `cargo metadata --locked` / 接线契约 / 文档链接 / 文件体积棘轮
        同样只在 CI 跑。

    2026-12-11 Release 事故补充：`release.yml` 漏升 Node 20 action 且 macOS job
    用了容量受限的 `macos-latest`，push tag 才暴露 3 error + 3 warning；
    `check-workflows.ps1` 把这类 workflow 配置问题也前置到本地与 CI。

    本脚本把上述门禁前置到本机：Windows 侧跑与 CI 完全相同的 clippy 命令
    （含 `-D warnings`），Linux 侧通过 WSL 跑同一批命令，专门捕获
    「Windows 能编、Linux 编不过」的 cfg 死代码/未使用依赖一类问题。

    默认只跑 lint 与契约门禁（分钟级，提交前用）；
    `-Full` 追加测试与前端门禁（发布前用，耗时明显更长）。

    仍未本地复刻、保持 CI 兜底的 job：Security Audit（需 rustsec 网络）、
    Coverage（cargo-llvm-cov）、Perf Budgets、Offline Evals、MSRV 1.91.0、
    GUI E2E（需 Chromium，CI 的 GUI E2E job 覆盖）。

.PARAMETER WslDistro
    Linux 对等检查使用的 WSL 发行版，默认 Ubuntu。

.PARAMETER SkipLinux
    跳过 WSL 的 Linux 对等检查。**仅在确认本机没有可用 WSL 时使用**：
    Linux cfg 面将完全不设防，CI 仍可能红。

.PARAMETER SkipFormat
    跳过 `cargo fmt --all -- --check`（publish.ps1 已做「改动行」格式检查时可复用）。

.PARAMETER Full
    追加：workspace 测试、extension-wasm 测试、GUI typecheck/单测、Linux 测试。

.PARAMETER NoFailWithoutWsl
    没有可用 WSL 时只告警、不失败（默认：要求 Linux 对等检查，WSL 缺失即失败）。

.EXAMPLE
    pwsh scripts/preflight.ps1
    pwsh scripts/preflight.ps1 -Full          # 发布前完整预检
    pwsh scripts/preflight.ps1 -SkipLinux     # 本机确实没有 WSL 时的逃生阀
#>
[CmdletBinding()]
param(
    [string]$WslDistro = "Ubuntu",
    [switch]$SkipLinux,
    [switch]$SkipFormat,
    [switch]$Full,
    [switch]$NoFailWithoutWsl
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# 输出统一 UTF-8：脚本会被 pwsh / CI / 其它 shell 管道调用，继承的 GBK
# 控制台代码页会把中文日志写成乱码（实测 bash 重定向到文件时全变问号）。
$OutputEncoding = [System.Text.Encoding]::UTF8
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

$LASTEXITCODE = 0
$gates = [System.Collections.Generic.List[object]]::new()
$script:failed = 0

function Write-GateHeader([string]$Name, [string]$Command) {
    Write-Host "`n=== $Name ===" -ForegroundColor Cyan
    Write-Host "    $Command" -ForegroundColor DarkGray
}

function Add-GateResult([string]$Name, [int]$Code, [double]$Seconds) {
    $script:gates.Add([pscustomobject]@{
            Name    = $Name
            Code    = $Code
            Seconds = $Seconds
        })
}

function Step([string]$Name, [string]$Command, [scriptblock]$Action) {
    Write-GateHeader $Name $Command
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    & $Action
    $code = $LASTEXITCODE
    $sw.Stop()
    Add-GateResult $Name ([int]$code) $sw.Elapsed.TotalSeconds
    if ($code -ne 0) {
        $script:failed++
        Write-Host "[FAIL] $Name（exit $code，$([int]$sw.Elapsed.TotalSeconds)s）" -ForegroundColor Red
        Write-Host "       复现命令：$Command" -ForegroundColor Yellow
    }
    else {
        Write-Host "[ OK ] $Name（$([int]$sw.Elapsed.TotalSeconds)s）" -ForegroundColor Green
    }
}

# ── 环境 ─────────────────────────────────────────────────────────────────────
Write-Host "SinoCode 本地预检（CI 对等门禁）" -ForegroundColor White
Write-Host "仓库：$repoRoot"
try {
    $toolchain = (& rustup show active-toolchain 2>&1 | Select-Object -First 1).ToString().Trim()
}
catch {
    $toolchain = "(rustup 不可用)"
}
Write-Host "工具链：$toolchain"
$hostOs = if ($IsWindows) { "Windows" } elseif ($IsLinux) { "Linux" } else { "macOS" }
Write-Host "宿主：$hostOs"
if (-not $IsWindows -and -not $SkipLinux) {
    # 已在 Linux/macOS 上运行时，本机命令本身就是 CI 口径，无需再用 WSL 模拟。
    Write-Host "非 Windows 宿主：本机 clippy 即 Linux 口径，跳过 WSL 对等步骤。" -ForegroundColor DarkGray
    $SkipLinux = $true
}

# ── 1. 格式 ──────────────────────────────────────────────────────────────────
if (-not $SkipFormat) {
    Step "Rustfmt（cargo fmt --all -- --check）" "cargo fmt --all -- --check" {
        & cargo fmt --all -- --check
    }
}

# ── 2. Windows 宿主 clippy（与 CI 同参数，含 -D warnings）────────────────────
# 本机能看到 cfg(windows) 代码；这一步负责 Windows 侧的零警告。
Step "Clippy（宿主 cfg，-D warnings）" `
    "cargo clippy --workspace --all-targets --exclude sinocode-gui -- -D warnings" {
    & cargo clippy --workspace --all-targets --exclude sinocode-gui -- -D warnings
}

# ── 3. Feature Combos（extension-wasm 默认关闭，CI 单独开一面）───────────────
Step "Clippy（extension-wasm 门控代码）" `
    "cargo clippy -p sinocode-plugins --features extension-wasm --all-targets -- -D warnings" {
    & cargo clippy -p sinocode-plugins --features extension-wasm --all-targets -- -D warnings
}
if ($Full) {
    Step "Test（extension-wasm）" "cargo test -p sinocode-plugins --features extension-wasm" {
        & cargo test -p sinocode-plugins --features extension-wasm
    }
}

# ── 4. 锁文件与全 workspace 带 feature 编译 ──────────────────────────────────
Step "Reproducible Dependencies（cargo metadata --locked，禁止 --no-deps）" `
    "cargo metadata --locked --format-version 1" {
    & cargo metadata --locked --format-version 1 | Out-Null
}
Step "Check（workspace + extension-wasm 下游集成面）" `
    "cargo check --locked --workspace --exclude sinocode-gui --features sinocode-plugins/extension-wasm" {
    & cargo check --locked --workspace --exclude sinocode-gui --features sinocode-plugins/extension-wasm
}

# ── 5. 仓库契约（接线 / 文档 / 体积）─────────────────────────────────────────
Step "Wiring Contracts（接线契约 + 零引用棘轮）" "pwsh ./scripts/check-wiring.ps1" {
    & pwsh -NoLogo -NoProfile -File (Join-Path $repoRoot "scripts/check-wiring.ps1")
}
Step "Documentation Links（Markdown 相对链接）" "pwsh ./scripts/check-docs.ps1" {
    & pwsh -NoLogo -NoProfile -File (Join-Path $repoRoot "scripts/check-docs.ps1")
}
Step "File Size Ratchet（源码体积）" "pwsh ./scripts/check-file-sizes.ps1" {
    & pwsh -NoLogo -NoProfile -File (Join-Path $repoRoot "scripts/check-file-sizes.ps1")
}
Step "Workflow Hygiene（action 版本 / macOS runner / release 资产链）" "pwsh ./scripts/check-workflows.ps1" {
    & pwsh -NoLogo -NoProfile -File (Join-Path $repoRoot "scripts/check-workflows.ps1")
}

# ── 6. Linux cfg 对等（WSL）──────────────────────────────────────────────────
# 这是本脚本存在的核心：Windows 本机编译永远看不到 cfg(not(windows)) 分支，
# 只有真在 Linux 上跑一遍 clippy 才能拦住「Linux runner 才报」的死代码。
function ConvertTo-WslPath([string]$Path) {
    $p = $Path -replace '\\', '/'
    if ($p -match '^([A-Za-z]):/(.*)$') {
        return "/mnt/$($Matches[1].ToLower())/$($Matches[2])"
    }
    throw "无法把 Windows 路径转换为 WSL 路径：$Path"
}

function Test-WslCargo([string]$Distro) {
    try {
        $probe = @(& wsl.exe -d $Distro -- bash -lc 'command -v cargo' 2>$null)
    }
    catch {
        return $null
    }
    if ($LASTEXITCODE -ne 0 -or $probe.Count -eq 0) { return $null }
    return $probe[0].ToString().Trim()
}

if (-not $SkipLinux) {
    $cargoInWsl = Test-WslCargo $WslDistro
    if (-not $cargoInWsl) {
        $msg = "WSL 发行版 '$WslDistro' 不可用或其中没有 cargo：Linux cfg 面未验证，" +
        "CI 仍可能因 cfg(not(windows)) 死代码/未使用依赖变红。"
        if ($NoFailWithoutWsl) {
            Write-Host "`n[WARN] $msg" -ForegroundColor Yellow
        }
        else {
            Write-Host "`n[FAIL] $msg" -ForegroundColor Red
            Write-Host "       修复：安装 WSL + Rust 工具链，或确认无 WSL 后显式加 -SkipLinux。" -ForegroundColor Yellow
            exit 1
        }
    }
    else {
        $wslRepo = ConvertTo-WslPath $repoRoot
        $wslTarget = ConvertTo-WslPath (Join-Path $repoRoot "target-linux-wsl")
        Write-Host "`nLinux 对等检查：WSL $WslDistro（cargo=$cargoInWsl，target=$wslTarget）" -ForegroundColor White

        # 与 CI clippy job 完全同参数；Linux 上 cfg(windows) 分支不参与编译，
        # 构造点消失的变体/依赖会在这里立刻报错。
        $clippyCmd = "cd '$wslRepo' && CARGO_TARGET_DIR='$wslTarget' " +
        "cargo clippy --workspace --all-targets --exclude sinocode-gui -- -D warnings"
        Step "Clippy（Linux cfg，等同 CI runner）" "wsl -d $WslDistro -- bash -lc <clippy>" {
            & wsl.exe -d $WslDistro -- bash -lc $clippyCmd
        }

        $featureClippyCmd = "cd '$wslRepo' && CARGO_TARGET_DIR='$wslTarget' " +
        "cargo clippy -p sinocode-plugins --features extension-wasm --all-targets -- -D warnings"
        Step "Clippy（Linux cfg + extension-wasm）" "wsl -d $WslDistro -- bash -lc <feature-clippy>" {
            & wsl.exe -d $WslDistro -- bash -lc $featureClippyCmd
        }

        $featureCheckCmd = "cd '$wslRepo' && CARGO_TARGET_DIR='$wslTarget' " +
        "cargo check --locked --workspace --exclude sinocode-gui --features sinocode-plugins/extension-wasm"
        Step "Check（Linux cfg + extension-wasm 下游）" "wsl -d $WslDistro -- bash -lc <feature-check>" {
            & wsl.exe -d $WslDistro -- bash -lc $featureCheckCmd
        }

        if ($Full) {
            $testCmd = "cd '$wslRepo' && CARGO_TARGET_DIR='$wslTarget' " +
            "cargo test --workspace --exclude sinocode-gui --no-fail-fast"
            Step "Test（Linux workspace）" "wsl -d $WslDistro -- bash -lc <cargo test>" {
                & wsl.exe -d $WslDistro -- bash -lc $testCmd
            }
        }
    }
}

# ── 7. 可选：完整测试与前端 ──────────────────────────────────────────────────
if ($Full) {
    Step "Test（workspace，含 MCP 协议基线）" `
        "cargo test --workspace --exclude sinocode-gui --no-fail-fast" {
        & cargo test --workspace --exclude sinocode-gui --no-fail-fast
    }
    Step "Test（MCP server 协议时序）" "cargo test -p sinocode-tools --test mcp_server_protocol" {
        & cargo test -p sinocode-tools --test mcp_server_protocol
    }

    $guiDir = Join-Path $repoRoot "gui"
    Step "GUI typecheck" "cd gui && npm run typecheck" {
        Push-Location $guiDir
        try { & npm run typecheck } finally { Pop-Location }
    }
    Step "GUI 单元测试" "cd gui && npm run test" {
        Push-Location $guiDir
        try { & npm run test } finally { Pop-Location }
    }
    Write-Host "`n[提示] Playwright e2e 由 CI 的 GUI E2E job 覆盖；首次本机运行：cd gui && npx playwright install chromium && npm run test:e2e" -ForegroundColor DarkGray
}

# ── 汇总 ─────────────────────────────────────────────────────────────────────
Write-Host "`n=== 预检结果 ===" -ForegroundColor White
foreach ($g in $gates) {
    $mark = if ($g.Code -eq 0) { "[ OK ]" } else { "[FAIL]" }
    $color = if ($g.Code -eq 0) { "Green" } else { "Red" }
    Write-Host ("{0} {1,-58} {2,4}s" -f $mark, $g.Name, [int]$g.Seconds) -ForegroundColor $color
}
$total = [int]($gates | Measure-Object -Property Seconds -Sum).Sum
if ($script:failed -gt 0) {
    Write-Host "`n预检失败：$($script:failed) 项未通过（共 $($gates.Count) 项，$total s）。禁止推送。" -ForegroundColor Red
    exit 1
}
Write-Host "`n预检通过：$($gates.Count) 项全绿（$total s）。可以提交/推送。" -ForegroundColor Green
exit 0
