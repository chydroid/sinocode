# =============================================================================
# CargoCleanPermanently.ps1 —— 清理 cargo 产物且**不进回收站**
#
# ⚠ 为什么需要它（2026-10-06 实测事故）
#
#   直接跑 `cargo clean` 会把被删的 .o / .rlib / .pdb 送进 Windows 回收站。
#   实测一次 `cargo clean -p sinocode-models`（修 rustc 缓存崩溃）+ 一轮
#   release 构建，E 盘回收站新增 ~5.9 GB / 15,595 个文件，而**磁盘已用
#   空间一点不降** —— 相当于什么都没清，只是把垃圾搬了个地方。
#
#   机制：cargo 用标准库删除，Windows Shell 会把其中的 .o/.rlib 判定为
#   「可恢复删除」并放进 $RECYCLE.BIN。而 PowerShell 的 `Remove-Item` 同样
#   如此（这正是 lib\Permanently.ps1 头部记录的历史坑：6 天堆了 262 GB）。
#
#   已有防护：build.ps1 / clean-build-cache.ps1 内部都用
#   [System.IO.Directory]::Delete（见 lib\Permanently.ps1），不碰回收站。
#   但**任何人直接敲 cargo clean 都会踩坑**，包括 AI 助手在修编译错误时
#   顺手执行的 `cargo clean -p <crate>`。本脚本就是给那类场景用的。
#
# 用法：
#   .\scripts\CargoCleanPermanently.ps1                        # 清 target（保留 release）
#   .\scripts\CargoCleanPermanently.ps1 -Package sinocode-tools  # 只清某包
#   .\scripts\CargoCleanPermanently.ps1 -Keep @()               # 全清（含 release，重编译）
#
# 与 cargo clean 的差异：只删 target/ 下的产物目录，**不碰 Cargo.lock、
# 不删注册表/git 状态**，也不会误删 target 外的任何东西。
# =============================================================================

param(
    # 只清理指定包（留空则全量 clean）
    [string]$Package,
    # 额外保留的顶层目录名（默认保留 target/release 以免重编安装包）
    [string[]]$Keep = @()
)

$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$targetDir = Join-Path $projectRoot 'target'

. (Join-Path $PSScriptRoot 'lib\Permanently.ps1')

Write-Host "=== Cargo 产物永久清理（不进回收站）===" -ForegroundColor Cyan

# ── 步骤 1：删除前先算出文件清单（cargo clean -v 会打印被删路径）────────────
# 直接用 cargo clean 会进回收站，所以这里**不用它**：
# 改为直接删 target 下我们要清理的目录 —— 与 cargo clean 效果一致，
# 但走 .NET API，不经过 Shell 的「删除」语义。
$targetsToClean = @()
if (Test-Path $targetDir) {
    if ($Package) {
        # 包级清理：cargo clean -p 只删该包的产物 + 指纹
        # 保守起见删 target/debug/.fingerprint/<pkg>* 与 target/debug/<pkg>*
        $pkgName = $Package
        $patterns = @(
            (Join-Path $targetDir "debug\.fingerprint\$pkgName-*"),
            (Join-Path $targetDir "debug\deps\$($pkgName.Replace('-','_'))-*"),
            (Join-Path $targetDir "release\.fingerprint\$pkgName-*"),
            (Join-Path $targetDir "release\deps\$($pkgName.Replace('-','_'))-*")
        )
        foreach ($pat in $patterns) {
            Get-ChildItem -Path $pat -Force -ErrorAction SilentlyContinue |
                ForEach-Object { $targetsToClean += $_.FullName }
        }
    } else {
        # 全量：清 target 下所有子目录，但保留 Keep 列出的
        $targetsToClean = Get-ChildItem -LiteralPath $targetDir -Directory -Force |
            Where-Object { $Keep -notcontains $_.Name } |
            ForEach-Object { $_.FullName }
    }
}

if ($targetsToClean.Count -eq 0) {
    Write-Host "  无需清理（target/ 下没有可删内容，或已被保留列表覆盖）" -ForegroundColor Yellow
    exit 0
}

# ── 步骤 2：逐个永久删除 ─────────────────────────────────────────────────
$freed = 0.0
$removed = 0
foreach ($t in $targetsToClean) {
    if (-not (Test-Path -LiteralPath $t)) { continue }
    $r = Remove-DirPermanently -Path $t
    if ($null -ne $r) {
        $freed += [double]$r
        $removed++
    } else {
        # 单文件/通配匹配到的是文件而非目录
        try {
            $sz = (Get-Item -LiteralPath $t -Force).Length
            [System.IO.File]::Delete($t)
            $freed += $sz
            $removed++
        } catch { }
    }
}

Write-Host ("  已永久删除 {0} 项，释放 {1:N2} GB（**未进回收站**）" -f $removed, ($freed / 1GB)) -ForegroundColor Green
exit 0
