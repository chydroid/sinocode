# =============================================================================
# CnCoder 构建脚本
# 构建前检查 target/ 目录大小，超过阈值自动清理
# =============================================================================

param(
    [switch]$SkipClean  # 跳过自动清理
)

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
$projectRoot = Split-Path -Parent $projectRoot

# =============================================================================
# 构建前检查：target/ 超过 10GB 时自动清理 debug 产物
# =============================================================================
$targetDir = Join-Path $projectRoot "target"
$MAX_TARGET_SIZE_GB = 10

if (-not $SkipClean -and (Test-Path $targetDir)) {
    $targetSize = (Get-ChildItem -Path $targetDir -Recurse -File -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum
    $targetSizeGB = [math]::Round($targetSize / 1GB, 2)

    if ($targetSizeGB -gt $MAX_TARGET_SIZE_GB) {
        Write-Host "=== target/ is $targetSizeGB GB (threshold: $MAX_TARGET_SIZE_GB GB). Auto-cleaning debug cache... ===" -ForegroundColor Yellow
        $debugDir = Join-Path $targetDir "debug"
        if (Test-Path $debugDir) {
            Remove-Item -Path $debugDir -Recurse -Force -ErrorAction SilentlyContinue
            Write-Host "  Debug cache cleaned." -ForegroundColor Green
        }
        # 清理 release 中的中间产物（保留 bundle/ 安装包）
        $releaseDeps = Join-Path $targetDir "release/deps"
        if (Test-Path $releaseDeps) {
            Get-ChildItem -Path $releaseDeps -Filter "*.pdb" -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
        }
        $releaseIncremental = Join-Path $targetDir "release/incremental"
        if (Test-Path $releaseIncremental) {
            Remove-Item -Path $releaseIncremental -Recurse -Force -ErrorAction SilentlyContinue
        }
        $releaseBuild = Join-Path $targetDir "release/build"
        if (Test-Path $releaseBuild) {
            Remove-Item -Path $releaseBuild -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

# =============================================================================
# 构建
# =============================================================================
Write-Host "=== Starting release build ===" -ForegroundColor Cyan
Set-Location $projectRoot
cargo build --release

if ($LASTEXITCODE -eq 0) {
    Write-Host "`n=== Build succeeded ===" -ForegroundColor Green
} else {
    Write-Host "`n=== Build failed ===" -ForegroundColor Red
    exit $LASTEXITCODE
}