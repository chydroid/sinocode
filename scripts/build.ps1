# =============================================================================
# CnCoder 构建脚本
# 构建前检查 target/ 目录大小，超过阈值自动清理
# =============================================================================

param(
    [switch]$SkipClean  # 跳过自动清理
)

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
$projectRoot = Split-Path -Parent $projectRoot

# 载入永久删除工具（绕回收站直接释放磁盘空间）
# ⚠ 历史坑见 lib\Permanently.ps1 头部注释：Remove-Item 会把 target/ 搬进
#   回收站，磁盘已用不降 —— 曾 6 天堆出 262 GB 回收站垃圾。
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Definition) "lib\Permanently.ps1")

# =============================================================================
# 构建前检查：target/ 超过 10GB 时自动清理 debug 产物（永久删除，真释放）
# =============================================================================
$targetDir = Join-Path $projectRoot "target"
$MAX_TARGET_SIZE_GB = 10

if (-not $SkipClean -and (Test-Path $targetDir)) {
    $targetSize = (Get-ChildItem -Path $targetDir -Recurse -File -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum
    $targetSizeGB = [math]::Round($targetSize / 1GB, 2)

    if ($targetSizeGB -gt $MAX_TARGET_SIZE_GB) {
        Write-Host "=== target/ is $targetSizeGB GB (threshold: $MAX_TARGET_SIZE_GB GB). Auto-cleaning debug cache... ===" -ForegroundColor Yellow
        $freed = 0.0
        $debugDir = Join-Path $targetDir "debug"
        if (Test-Path $debugDir) {
            $freed += [double](Remove-DirPermanently -Path $debugDir)
        }
        # 清理 release 中的中间产物（保留 bundle/ 安装包）
        $releaseDeps = Join-Path $targetDir "release/deps"
        if (Test-Path $releaseDeps) {
            Remove-FilesPermanently -Dir $releaseDeps -Filter "*.pdb"
        }
        $releaseIncremental = Join-Path $targetDir "release/incremental"
        if (Test-Path $releaseIncremental) {
            $freed += [double](Remove-DirPermanently -Path $releaseIncremental)
        }
        $releaseBuild = Join-Path $targetDir "release/build"
        if (Test-Path $releaseBuild) {
            $freed += [double](Remove-DirPermanently -Path $releaseBuild)
        }
        if ($freed -gt 0) {
            Write-Host "  Freed $freed GB (permanently, not to recycle bin)." -ForegroundColor Green
        }
    }
}

# =============================================================================
# 构建
# =============================================================================
# 注：不要在这里设 $env:CARGO_INCREMENTAL = '0'（原计划第 4 条优化，已评估放弃）。
#   1) [profile.release] 未设 incremental，cargo 对 release 默认 incremental=false
#      —— 实测 target/release/incremental 是一个 0 字节空目录，本来就没走增量，
#         再设一次零收益，target 体积不会变小。
#   2) 该变量是会话级全局的，会连带把 dev/test 的增量编译也关掉（dev 默认开），
#      后果是改一行代码要重编译整个 crate，日常迭代明显变慢 —— 属于影响构建。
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