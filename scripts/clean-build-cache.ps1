# =============================================================================
# CnCoder 构建缓存清理脚本
# 防止 target/ 目录无限膨胀（每次增量编译会累积大量旧缓存）
# =============================================================================

param(
    [switch]$Aggressive  # 激进模式：完全清理 target/ 目录（等同于 cargo clean）
)

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
$projectRoot = Split-Path -Parent $projectRoot

# 载入永久删除工具（绕回收站直接释放磁盘空间）
# ⚠ 历史坑见 lib\Permanently.ps1 头部注释：Remove-Item 会把 target/ 搬进
#   回收站，磁盘已用不降 —— 曾 6 天堆出 262 GB 回收站垃圾。
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Definition) "lib\Permanently.ps1")

if ($Aggressive) {
    Write-Host "=== Aggressive Clean: removing entire target/ ===" -ForegroundColor Red
    Set-Location $projectRoot
    cargo clean
    Write-Host "=== Done ===" -ForegroundColor Green
    exit 0
}

Write-Host "=== Cleaning build cache ===" -ForegroundColor Cyan

# 1. 清理 debug 构建产物（增量编译缓存 + 依赖 + .pdb）
#    ⚠ 永久删除，不放回收站（回收站里已堆了 262 GB 构建产物）
$debugDir = Join-Path $projectRoot "target/debug"
if (Test-Path $debugDir) {
    Write-Host "Cleaning target/debug/..." -ForegroundColor Yellow
    Remove-DirPermanently -Path $debugDir | Out-Null
    Write-Host "  Done" -ForegroundColor Green
}

# 2. 清理 release 构建产物（保留 bundle/ 安装包目录）
$releaseDir = Join-Path $projectRoot "target/release"
if (Test-Path $releaseDir) {
    # 清理 deps/ 中的 .pdb 和中间产物
    $releaseDeps = Join-Path $releaseDir "deps"
    if (Test-Path $releaseDeps) {
        Write-Host "Cleaning release/deps/*.pdb..." -ForegroundColor Yellow
        Remove-FilesPermanently -Dir $releaseDeps -Filter "*.pdb" | Out-Null
        Write-Host "  Done" -ForegroundColor Green
    }

    # 清理 incremental/ 缓存
    $releaseIncremental = Join-Path $releaseDir "incremental"
    if (Test-Path $releaseIncremental) {
        Write-Host "Cleaning release/incremental/..." -ForegroundColor Yellow
        Remove-DirPermanently -Path $releaseIncremental | Out-Null
        Write-Host "  Done" -ForegroundColor Green
    }

    # 清理 build/ 目录
    $releaseBuild = Join-Path $releaseDir "build"
    if (Test-Path $releaseBuild) {
        Write-Host "Cleaning release/build/..." -ForegroundColor Yellow
        Remove-DirPermanently -Path $releaseBuild | Out-Null
        Write-Host "  Done" -ForegroundColor Green
    }
}

# 3. 清理前端缓存
$viteCache = Join-Path $projectRoot "gui/node_modules/.vite"
if (Test-Path $viteCache) {
    Write-Host "Cleaning Vite cache..." -ForegroundColor Yellow
    Remove-DirPermanently -Path $viteCache | Out-Null
    Write-Host "  Done" -ForegroundColor Green
}

$guiDist = Join-Path $projectRoot "gui/dist"
if (Test-Path $guiDist) {
    Write-Host "Cleaning gui/dist/..." -ForegroundColor Yellow
    Remove-DirPermanently -Path $guiDist | Out-Null
    Write-Host "  Done" -ForegroundColor Green
}

# 4. 显示当前 target/ 大小
$targetDir = Join-Path $projectRoot "target"
if (Test-Path $targetDir) {
    $remaining = (Get-ChildItem -Path $targetDir -Recurse -File -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum
    $remainingGB = [math]::Round($remaining / 1GB, 2)
    Write-Host "`nRemaining target/ size: $remainingGB GB" -ForegroundColor Gray
}

Write-Host "`nCleanup completed! Use -Aggressive for full target/ cleanup." -ForegroundColor Green