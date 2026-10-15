# =============================================================================
# SinoCode 构建缓存清理脚本
# 防止 target/ 目录无限膨胀（每次增量编译会累积大量旧缓存）
#
# 三档模式（2026-10-13 修订）：
#   默认      轻度清理：target/debug/incremental（实测可膨胀到 22G，也是
#             rustc ICE 反复发作的根源）+ debug/examples + release/incremental
#             + vite 缓存。deps 缓存保留 —— 下次构建只重编 workspace 各 crate
#             （几分钟），不重编全部依赖。
#   -Deep     深度清理：在默认基础上再清整个 target/debug（含 11G 级 deps）。
#             下次构建全量重编所有依赖（10 分钟+），仅在构建缓存疑似损坏时用。
#   -Aggressive cargo clean（等同删整个 target/）。
#
# ⚠ 所有删除均走 lib\Permanently.ps1 永久删除（绕回收站）。
#   历史坑见其头部注释：Remove-Item 会把 target/ 搬进回收站，磁盘已用不降
#   —— 曾 6 天堆出 262 GB 回收站垃圾。
# =============================================================================

param(
    [switch]$Deep,         # 深度清理：连 target/debug 全目录一起清（含 deps）
    [switch]$Aggressive    # 激进模式：完全清理 target/ 目录（等同于 cargo clean）
)

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
$projectRoot = Split-Path -Parent $projectRoot

# 载入永久删除工具（绕回收站直接释放磁盘空间）
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Definition) "lib\Permanently.ps1")

if ($Aggressive) {
    Write-Host "=== Aggressive Clean: removing entire target/ ===" -ForegroundColor Red
    Set-Location $projectRoot
    cargo clean
    Write-Host "=== Done ===" -ForegroundColor Green
    exit 0
}

Write-Host "=== Cleaning build cache ($(
    if ($Deep) { 'Deep' } else { 'Light' }) mode) ===" -ForegroundColor Cyan

# 通用小助手：目录存在才清，永久删除
function Remove-DirIfExists([string]$Path, [string]$Label) {
    if (Test-Path $Path) {
        Write-Host "Cleaning $Label..." -ForegroundColor Yellow
        Remove-DirPermanently -Path $Path | Out-Null
        Write-Host "  Done" -ForegroundColor Green
    }
}

# ── 1. 轻度清理目标（默认与 Deep 都执行）────────────────────────────────────
# 增量编译缓存：最大膨胀源（实测 22G/246 个会话目录），且是 rustc ICE 的根源；
# 清除后 deps 缓存（target/debug/deps）原样保留，重编代价小。
Remove-DirIfExists (Join-Path $projectRoot "target/debug/incremental") "target/debug/incremental/"
Remove-DirIfExists (Join-Path $projectRoot "target/debug/examples") "target/debug/examples/"
Remove-DirIfExists (Join-Path $projectRoot "target/release/incremental") "target/release/incremental/"

# ── 2. Deep 附加项：整个 target/debug（含 11G 级 deps，全量重编代价大）──────
if ($Deep) {
    Remove-DirIfExists (Join-Path $projectRoot "target/debug") "target/debug/ (Deep)"
}

# ── 3. release 侧的 pdb / build 中间产物 ────────────────────────────────────
$releaseDir = Join-Path $projectRoot "target/release"
if (Test-Path $releaseDir) {
    # 清理 deps/ 中的 .pdb 和中间产物
    $releaseDeps = Join-Path $releaseDir "deps"
    if (Test-Path $releaseDeps) {
        Write-Host "Cleaning release/deps/*.pdb..." -ForegroundColor Yellow
        Remove-FilesPermanently -Dir $releaseDeps -Filter "*.pdb" | Out-Null
        Write-Host "  Done" -ForegroundColor Green
    }

    # 清理 build/ 目录
    $releaseBuild = Join-Path $releaseDir "build"
    Remove-DirIfExists $releaseBuild "release/build/"
}

# ── 4. 清理前端缓存 ──────────────────────────────────────────────────────────
$viteCache = Join-Path $projectRoot "gui/node_modules/.vite"
Remove-DirIfExists $viteCache "Vite cache"

$guiDist = Join-Path $projectRoot "gui/dist"
Remove-DirIfExists $guiDist "gui/dist/"

# ── 5. 显示当前 target/ 大小 ────────────────────────────────────────────────
$targetDir = Join-Path $projectRoot "target"
if (Test-Path $targetDir) {
    $remaining = (Get-ChildItem -Path $targetDir -Recurse -File -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum
    $remainingGB = [math]::Round($remaining / 1GB, 2)
    Write-Host "`nRemaining target/ size: $remainingGB GB" -ForegroundColor Gray
}

Write-Host "`nCleanup completed! Use -Deep for full debug cleanup, -Aggressive for cargo clean." -ForegroundColor Green
