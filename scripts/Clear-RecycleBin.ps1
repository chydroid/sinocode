# =============================================================================
# Clear-RecycleBin.ps1 —— 永久清空回收站（真释放磁盘空间）
#
# 为什么不用现成的 Clear-RecycleBin cmdlet：
#   Windows 自带的 Clear-RecycleBin 会弹确认框，且无法只清指定盘；
#   资源管理器清空则是逐文件走外壳删除语义，数万条时慢到数小时。
#   这里直接用 .NET 删除 $RECYCLE.BIN 下的 $I（元数据）与 $R（载荷）条目，
#   一步释放磁盘簇。
#
# 安全边界：
#   - 只处理命令行显式指定的盘符（-Drive），默认不动任何东西。
#   - 默认先执行 dry-run 统计，加 -Confirm:$false 或 -Force 才真删。
#   - $RECYCLE.BIN 下每个 SID 子目录对应一个 Windows 账户；-AllUsers
#     会清掉全部账户的条目（含其他用户），默认只清当前用户 SID。
#
# 用法：
#   .\scripts\Clear-RecycleBin.ps1 -Drive E                 # dry-run，只统计
#   .\scripts\Clear-RecycleBin.ps1 -Drive E -Force          # 真清当前用户
#   .\scripts\Clear-RecycleBin.ps1 -Drive E -Force -AllUsers # 连其他账户一起清
# =============================================================================

param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[A-Za-z]$')]
    [string]$Drive,

    [switch]$Force,

    # 清空该盘上所有账户的回收站条目（默认只清当前用户）
    [switch]$AllUsers
)

$ErrorActionPreference = 'Stop'

$rb = Join-Path "$($Drive.ToUpper())`:\" '$RECYCLE.BIN'
if (-not (Test-Path -LiteralPath $rb)) {
    Write-Host "未找到回收站: $rb" -ForegroundColor Yellow
    exit 0
}

# 当前用户 SID：只清自己的条目，避免误删他人/其他账户的可恢复文件
$currentSid = $null
try {
    $currentSid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
} catch {
    Write-Host "无法获取当前用户 SID，若未指定 -AllUsers 将跳过全部条目。" -ForegroundColor Yellow
}

$targets = @()
foreach ($d in Get-ChildItem -LiteralPath $rb -Directory -Force -ErrorAction SilentlyContinue) {
    if (-not $AllUsers) {
        if (-not $currentSid -or $d.Name -ne $currentSid) { continue }
    }
    $targets += $d
}

if ($targets.Count -eq 0) {
    Write-Host "没有匹配的回收站条目（SID=$currentSid, AllUsers=$AllUsers）。" -ForegroundColor Yellow
    exit 0
}

# ---- 统计 ----
$totalEntries = 0
$totalBytes = 0
foreach ($t in $targets) {
    foreach ($e in [System.IO.Directory]::GetFileSystemEntries($t.FullName)) {
        $totalEntries++
        try {
            $item = Get-Item -LiteralPath $e -Force -ErrorAction Stop
            if (-not $item.PSIsContainer) {
                $totalBytes += $item.Length
            } else {
                $totalBytes += (Get-ChildItem -LiteralPath $e -Recurse -File -Force -ErrorAction SilentlyContinue |
                                Measure-Object -Property Length -Sum).Sum
            }
        } catch { }
    }
}

Write-Host ("回收站 {0}:\  账户目录 {1} 个，条目 {2}，占用 {3} GB" -f `
    $rb, $targets.Count, $totalEntries, [math]::Round($totalBytes / 1GB, 2)) -ForegroundColor Cyan

if (-not $Force) {
    Write-Host "这是 dry-run。加 -Force 才真正删除。" -ForegroundColor Yellow
    exit 0
}

# ---- 永久删除 ----
# $RECYCLE.BIN 里的条目本身就是「已删除」状态，直接 .NET 删除即彻底释放；
# 这里绝不能走外壳删除语义（否则会出现套娃）。
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$deleted = 0
foreach ($t in $targets) {
    foreach ($e in [System.IO.Directory]::GetFileSystemEntries($t.FullName)) {
        try {
            $item = Get-Item -LiteralPath $e -Force -ErrorAction Stop
            if ($item.PSIsContainer) {
                [System.IO.Directory]::Delete($item.FullName, $true)
            } else {
                [System.IO.File]::Delete($item.FullName)
            }
            $deleted++
        } catch {
            # 单个条目被占用/无权限时跳过，不影响其余条目
        }
    }
}
$sw.Stop()

Write-Host ("已永久删除 {0}/{1} 条，释放 {2} GB，耗时 {3:N1}s" -f `
    $deleted, $totalEntries, [math]::Round($totalBytes / 1GB, 2), $sw.Elapsed.TotalSeconds) -ForegroundColor Green

if ($deleted -lt $totalEntries) {
    Write-Host ("注意：{0} 条未能删除（被占用或无权限），可稍后重试。" -f ($totalEntries - $deleted)) -ForegroundColor Yellow
}
