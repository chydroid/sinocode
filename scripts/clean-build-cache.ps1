# =============================================================================
# SinoCode 构建缓存清理脚本
#
# 三档模式 + 体积闸门（2026-10-19 修订）：
#   默认(-Light)  清各 target 根下的 incremental/ 与 examples/，再清 vite /
#                 gui/dist 前端缓存。deps 缓存保留 —— 下次构建只重编 workspace
#                 各 crate（几分钟），不重编全部依赖。
#   -Deep         默认基础上再清整个 debug/ 目录树（含 70G 级 deps）。
#   -Aggressive   整个 target 根目录全清（cargo clean 语义，连 release 产物一起删）。
#   -Guard        仓库总体积超过 -LimitGB（默认 80）时按 默认 → Deep → release
#                 中间产物 逐级升档清理，每档后重新测量，达标即停。
#                 publish.ps1 质量门末尾调用 -Guard 清理、再用 -MeasureOnly
#                 复核（2026-12-27 重新接线：迁移发行源时闸门曾被断线，
#                 仓库堆到 376 GB 才发现）。
#   -MeasureOnly  只测量仓库总体积：超过 -LimitGB 时 exit 1（供发布门禁复核）。
#
# ⚠ 为什么以前"清了等于没清"（2026-10-19 实测 213 GB 事故根因）
#   .cargo/config.toml 设了 [build] target = "x86_64-pc-windows-gnu"，所以所有
#   产物实际落在 target/x86_64-pc-windows-gnu/{debug,release}/，而老版本本脚本
#   和 build.ps1 删的都是 target/debug/incremental 这类**不带 triple 的路径**。
#   结果：闸门命中了 176 GB 的 target/，却只删掉一个几乎为空的 target/debug/，
#   target/x86_64-pc-windows-gnu/debug/incremental 独自涨到 85 GB / 901 个会话目录；
#   target-gnu-cli / target-gnu-gui / target-gnu-test 三个独立 CARGO_TARGET_DIR
#   更是完全不在清理范围内。现在改为「按 target 根 + 自动识别 triple 子目录」枚举，
#   不再依赖硬编码路径。
#
# 删除规则（v1.0.524 起明确）：
#   - 生成过程中用到、可再下载/可再构建的文件（target*/、node_modules/.vite、
#     gui/dist、发布临时目录等）走 lib\Permanently.ps1 永久删除，不进回收站。
#   - 我们自己写出的代码/项目文件（crates/、gui/src/、gui/src-tauri/src/、
#     scripts/、tests/、skills/ 等）删除时默认进入 Windows 回收站并保留可恢复；
#     本脚本只清理可再生产物，绝不删这些路径，若误匹配/误传目标会立即中止。
#
# ⚠ 历史坑：Remove-Item 会把 target/ 搬进回收站，磁盘已用不降 —— 曾 6 天堆
#   出 262 GB 回收站垃圾。因此构建产物清理必须走 .NET 永久删除；回收站守护
#   用于发现第三方构建程序或受管环境把「可再生产物」偷偷搬进回收站。
#
# ⚠ 清理永不触碰 release/bundle/（NSIS 安装包）与 release 根下的 *.exe，
#   否则发版流水线（publish.ps1 复用产物路径）会在清缓存后被断掉。
# =============================================================================

param(
    [switch]$Deep,          # 深度清理：连 debug/ 整目录一起清（含 deps）
    [switch]$Aggressive,    # 激进模式：target 根目录全清（连 release 产物）
    [switch]$Guard,         # 体积闸门：超过 -LimitGB 才动手，逐级升档
    [switch]$MeasureOnly,   # 只测量：超过 -LimitGB 时 exit 1（发布门禁复核用）
    [double]$LimitGB = 80,  # -Guard / -MeasureOnly 阈值（GB）
    [string[]]$Roots = @(), # 覆盖默认 target 根清单（一般不用传）
    [switch]$DryRun         # 只列出将要删除的目录和体积，不实际删除
)

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
$projectRoot = Split-Path -Parent $projectRoot

# 载入永久删除工具（绕回收站直接释放磁盘空间）
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Definition) "lib\Permanently.ps1")

function Die([string]$m) { Write-Host "[中止] $m" -ForegroundColor Red; exit 1 }
function Info([string]$m) { Write-Host $m -ForegroundColor Cyan }
function Warn([string]$m) { Write-Host $m -ForegroundColor Yellow }

# 回收站守护：清理前后采样回收站条目数，发现可再生产物被搬进回收站时告警。
# 源码删除规则相反：我们自己写出的代码文件若被删除，应保留在回收站可恢复；
# 因此本脚本不做源码清理，只提供误删/误匹配路径的硬性保护。
function Get-RecycleBinEntries {
    param([string]$RootPath)
    try {
        $drive = (Split-Path -Qualifier $RootPath).TrimEnd(':')
        $rb = Join-Path "$drive`:" '$RECYCLE.BIN'
        if (-not (Test-Path -LiteralPath $rb)) { return 0 }
        $n = 0
        Get-ChildItem -LiteralPath $rb -Directory -Force -ErrorAction SilentlyContinue | ForEach-Object {
            $n += [System.IO.Directory]::GetFileSystemEntries($_.FullName).Length
        }
        return $n
    } catch {
        return -1
    }
}

function Assert-AllowedDeletePath {
    param([string]$Path, [string]$Label)
    # 源码判定统一由 lib\Permanently.ps1 的 Test-IsSourcePath 提供，避免两处清单漂移。
    if (Test-IsSourcePath -Path $Path) {
        Die "禁止删除项目源码/项目文件：$Label -> $Path`n规则：可再生构建产物可永久删除；我们自己写出的代码/项目文件删除时进入回收站并保留可恢复（Remove-ToRecycleBin）。"
    }
}

# ── target 根目录清单 ────────────────────────────────────────────────────────
# 本仓库同时在用多个 target 根：target（历史/裸命令）、target-gnu-cli、
# target-gnu-gui、target-gnu-test（.sinocode/*.ps1 各自设 CARGO_TARGET_DIR）、
# target-linux-wsl（preflight.ps1 的 WSL Linux cfg 检查）、target-gnu-msrv
# （MSRV 验证），以及 gui/scripts/build-{watchdog,cli-sidecar}.mjs 的
# target-{gnu,msvc}-{watchdog,cli-sidecar}。
# 环境变量 CARGO_TARGET_DIR 若被外部脚本改写，也纳入清理范围。
# ⚠ 2026-12-27 事故：清单漏了 target-linux-wsl（94.9 GB）与 target-gnu-msrv，
#   -Guard 逐级升档清完仍超标——新增 target 根时必须同步本清单。
function Get-TargetRoots {
    param([string[]]$Override)
    $list = @()
    if ($Override -and $Override.Count -gt 0) {
        foreach ($r in $Override) {
            $list += $(if ([System.IO.Path]::IsPathRooted($r)) { $r } else { Join-Path $projectRoot $r })
        }
        return @($list | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -Unique)
    }
    foreach ($n in @(
            "target", "target-gnu-cli", "target-gnu-gui", "target-gnu-test",
            "target-linux-wsl", "target-gnu-msrv",
            "target-gnu-watchdog", "target-msvc-watchdog",
            "target-gnu-cli-sidecar", "target-msvc-cli-sidecar"
        )) {
        $list += (Join-Path $projectRoot $n)
    }
    if ($env:CARGO_TARGET_DIR) {
        $tr = $env:CARGO_TARGET_DIR
        if (-not [System.IO.Path]::IsPathRooted($tr)) { $tr = Join-Path $projectRoot $tr }
        $list += $tr
    }
    # 兜底自动发现：仓库根下任何 target* 目录都纳入（防清单漂移——2026-12-27
    # 实测漏掉 target-linux-wsl 94.9 GB 导致闸门清完仍超标）。只匹配目录名
    # 前缀 target，源码目录（crates/gui/…）不可能命中；删除前仍有
    # Assert-AllowedDeletePath 源码保护兜底。
    try {
        foreach ($d in @(Get-ChildItem -LiteralPath $projectRoot -Directory -Force -ErrorAction Stop |
                Where-Object { $_.Name -like 'target*' })) {
            $list += $d.FullName
        }
    } catch { }
    return @($list | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -Unique)
}

# ── 自动识别某 target 根下的 profile 目录（debug / release）──────────────────
# cargo 的布局有两种：<root>/debug 与 <root>/<triple>/debug。判据用「该一级子目录
# 里是否有 debug/release」，因此无需硬编码 triple 名，交叉编译新增目标也不用改脚本。
function Get-ProfileDirs {
    param([string]$TargetRoot)
    $found = @()
    foreach ($p in @("debug", "release")) {
        $d = Join-Path $TargetRoot $p
        if (Test-Path -LiteralPath $d) { $found += $d }
    }
    try {
        foreach ($sub in @(Get-ChildItem -LiteralPath $TargetRoot -Directory -Force -ErrorAction Stop)) {
            foreach ($p in @("debug", "release")) {
                $d = Join-Path $sub.FullName $p
                if (Test-Path -LiteralPath $d) { $found += $d }
            }
        }
    } catch { }
    return @($found | Select-Object -Unique)
}

# ── 目录体积（字节）─────────────────────────────────────────────────────────
# 手工会栈遍历 + DirectoryInfo.GetFiles()：一次系统调用拿一整目录的长度，
# 在百万级文件的 target 树上比 Get-ChildItem -Recurse 快一个量级。
# 跳过 reparse point（symlink/junction）避免重复计数与环路。
function Get-DirSizeBytes {
    param([string]$Path)
    $total = [long]0
    $stack = New-Object System.Collections.Generic.Stack[string]
    $stack.Push($Path)
    while ($stack.Count -gt 0) {
        $dir = $stack.Pop()
        try {
            $di = [System.IO.DirectoryInfo]::new($dir)
            foreach ($f in $di.GetFiles()) {
                try { $total += $f.Length } catch { }
            }
            foreach ($sd in $di.GetDirectories()) {
                if ($sd.Attributes -band [System.IO.FileAttributes]::ReparsePoint) { continue }
                $stack.Push($sd.FullName)
            }
        } catch { }
    }
    return $total
}

function Get-RepoSizeGB {
    $bytes = Get-DirSizeBytes -Path $projectRoot
    return [math]::Round($bytes / 1GB, 2)
}

# 永久删除一个路径（目录或按通配符批量删文件），DryRun 时只报告
$script:FreedGB = 0.0
function Remove-CachePath {
    param([string]$Path, [string]$Label)
    if (-not (Test-Path -LiteralPath $Path)) { return }
    Assert-AllowedDeletePath -Path $Path -Label $Label
    if ($DryRun) {
        $gb = [math]::Round((Get-DirSizeBytes -Path $Path) / 1GB, 2)
        Warn "  [DryRun] 将永久删除 $Label（$gb GB）"
        return
    }
    $r = Remove-DirPermanently -Path $Path
    if ($null -ne $r) { $script:FreedGB += [double]$r }
}

# ── 档位 1（默认）：增量缓存 + examples + 前端缓存 ──────────────────────────
# incremental 是最大膨胀源（实测 85 GB / 901 个会话目录），也是 rustc ICE 的
# 反复发根源；清掉它不动 deps，重编代价最小。
function Invoke-LightClean {
    param([string[]]$TargetRoots)
    foreach ($root in $TargetRoots) {
        foreach ($prof in (Get-ProfileDirs -TargetRoot $root)) {
            Remove-CachePath (Join-Path $prof "incremental") "$prof/incremental/"
            Remove-CachePath (Join-Path $prof "examples") "$prof/examples/"
        }
    }
    Remove-CachePath (Join-Path $projectRoot "gui/node_modules/.vite") "Vite cache"
    Remove-CachePath (Join-Path $projectRoot "gui/dist") "gui/dist/"
}

# ── 档位 2（-Deep）：整个 debug 树（含 deps）───────────────────────────────
# release 树一律保留 —— 发版产物与链接缓存都在那边。
function Invoke-DeepClean {
    param([string[]]$TargetRoots)
    foreach ($root in $TargetRoots) {
        foreach ($prof in (Get-ProfileDirs -TargetRoot $root)) {
            if ((Split-Path $prof -Leaf) -eq "debug") {
                Remove-CachePath $prof "$prof/ (Deep)"
            }
        }
    }
}

# ── 档位 3（-Guard 的最后一级）：release 中间产物 ──────────────────────────
# 只删 deps/ 与 build/，保留 bundle/（NSIS 安装包）、release 根下的 *.exe 与
# resources/。代价：下次 release 构建全量重编依赖。
function Invoke-ReleaseClean {
    param([string[]]$TargetRoots)
    foreach ($root in $TargetRoots) {
        foreach ($prof in (Get-ProfileDirs -TargetRoot $root)) {
            if ((Split-Path $prof -Leaf) -ne "release") { continue }
            Remove-CachePath (Join-Path $prof "deps") "$prof/deps/"
            Remove-CachePath (Join-Path $prof "build") "$prof/build/"
        }
    }
}

# ── 主流程 ───────────────────────────────────────────────────────────────────
if ($MeasureOnly) {
    $size = Get-RepoSizeGB
    if ($size -gt $LimitGB) {
        Warn "仓库体积 $size GB 超过阈值 $LimitGB GB（先跑 clean-build-cache.ps1 -Guard 清理）"
        exit 1
    }
    Info "仓库体积 $size GB ≤ 阈值 $LimitGB GB"
    exit 0
}

$targetRoots = Get-TargetRoots -Override $Roots
if ($targetRoots.Count -eq 0) { Warn "未发现任何 target 根目录（$projectRoot 下无 target*/）" }
$rbBefore = Get-RecycleBinEntries -RootPath $projectRoot

if ($Aggressive) {
    Warn "=== Aggressive：清空全部 target 根目录（含 release 产物，下次发版必须重编）==="
    Warn "受影响：$($targetRoots -join ', ')"
    foreach ($root in $targetRoots) { Remove-CachePath $root "target root: $(Split-Path $root -Leaf)/" }
    $rbAfter = Get-RecycleBinEntries -RootPath $projectRoot
    if ($rbBefore -ge 0 -and $rbAfter -ge 0 -and ($rbAfter - $rbBefore) -gt 200) {
        Warn ("回收站新增约 {0} 条：部分可再生构建产物可能未走永久删除，请核对第三方构建链或受管环境。" -f ($rbAfter - $rbBefore))
    }
    Info ("已永久释放 {0:N2} GB（目标清理未进回收站；源码删除仍保留可恢复规则）" -f $script:FreedGB)
    exit 0
}

if ($Guard) {
    $before = Get-RepoSizeGB
    Info "=== 体积闸门：仓库 $before GB / 阈值 $LimitGB GB ==="
    if ($before -le $LimitGB) {
        Write-Host "[OK] 仓库体积 $before GB 未超过 $LimitGB GB，无需清理" -ForegroundColor Green
        exit 0
    }
    if (-not $DryRun) { Warn "仓库体积超标，开始逐级升档清理" }

    $tiers = @(
        @{ Name = "档位1 增量缓存+examples"; Action = { Invoke-LightClean $targetRoots } },
        @{ Name = "档位2 debug 全树"; Action = { Invoke-DeepClean $targetRoots } },
        @{ Name = "档位3 release 中间产物（保留 bundle/ 与 *.exe）"; Action = { Invoke-ReleaseClean $targetRoots } }
    )
    foreach ($t in $tiers) {
        Warn "--- $($t.Name) ---"
        & $t.Action
        $now = Get-RepoSizeGB
        Info ("  当前仓库体积 {0} GB（本轮已释放 {1:N2} GB）" -f $now, $script:FreedGB)
        if ($now -le $LimitGB) {
            Write-Host "[OK] 已降到 $now GB（阈值 $LimitGB GB），停止升档" -ForegroundColor Green
            exit 0
        }
    }
    if ($DryRun) { Warn "演练到最后一档：实际执行会释放上述体积；当前仍为 $now GB > $LimitGB GB"; exit 0 }
    Warn "已清到最后一档仍为 $now GB > $LimitGB GB：release 依赖缓存也清完了。"
    Warn "剩余是源码 / .git / gui/node_modules；本脚本不清理源码，且源码删除应保留回收站可恢复。"
    $rbAfter = Get-RecycleBinEntries -RootPath $projectRoot
    if ($rbBefore -ge 0 -and $rbAfter -ge 0 -and ($rbAfter - $rbBefore) -gt 200) {
        Warn ("回收站新增约 {0} 条：部分可再生构建产物可能未走永久删除，请核对第三方构建链或受管环境。" -f ($rbAfter - $rbBefore))
    }
    exit 0
}

$mode = if ($Deep) { 'Deep' } else { 'Light' }
Info "=== Cleaning build cache ($mode mode) ==="
Invoke-LightClean $targetRoots
if ($Deep) { Invoke-DeepClean $targetRoots }

foreach ($root in $targetRoots) {
    $gb = [math]::Round((Get-DirSizeBytes -Path $root) / 1GB, 2)
    Info ("  {0} 剩余 {1} GB" -f (Split-Path $root -Leaf), $gb)
}
$rbAfter = Get-RecycleBinEntries -RootPath $projectRoot
if ($rbBefore -ge 0 -and $rbAfter -ge 0 -and ($rbAfter - $rbBefore) -gt 200) {
    Warn ("回收站新增约 {0} 条：部分可再生构建产物可能未走永久删除，请核对第三方构建链或受管环境。" -f ($rbAfter - $rbBefore))
}
Info ("已永久释放 {0:N2} GB（目标清理未进回收站；源码删除仍保留可恢复规则）" -f $script:FreedGB)
Info "Clean completed. -Deep 清 debug 全树；-Guard -LimitGB 50 为体积闸门；-Aggressive 全清可再生构建产物（含 release 中间缓存，保留 bundle/exe 与源码）。"
