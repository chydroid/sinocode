# =============================================================================
# Permanently.ps1 —— 永久删除工具（绕过回收站）
#
# ⚠ 历史坑（2026-10-06 修复）
#
#   原先构建脚本用 `Remove-Item -Recurse -Force` 清理 target/。
#   PowerShell 的 Remove-Item 走外壳「删除」语义，文件会被搬进回收站
#   （E:\$RECYCLE.BIN），**磁盘已用空间一点不降**。
#
#   实测后果：6 天内 clean-build-cache.ps1 反复触发清理，
#   累计向回收站写入 262.63 GB / 523,675 条（100% 是 sinocode\target 的
#   Rust 构建产物），E 盘照样 91% 满。单笔最大一次删了 8 万个文件、
#   耗时 4 小时（因为要给每个文件写 $I 元数据 + 移动）。
#
#   本模块统一改用 .NET 的 [System.IO.Directory]::Delete /
#   [System.IO.File]::Delete，直接释放磁盘簇，不经过回收站。
#
#   ⚠ 禁止在构建脚本里再用 Remove-Item / del / rd / rm 清理产物。
#
#   删除边界（v1.0.524 起明确）：
#   - 生成过程中用到、可再下载/可再构建的文件（target*/、node_modules/.vite、
#     gui/dist、发布临时目录等）可使用本模块永久删除，不进回收站。
#   - 我们自己写出的代码/项目文件（crates/、gui/src/、gui/src-tauri/src/、
#     scripts/、tests/、skills/ 等）删除时应进入 Windows 回收站并保留可恢复；
#     不要把这些路径交给本模块永久删除。
#
# 用法：
#   . "$PSScriptRoot\lib\Permanently.ps1"
#   Remove-DirPermanently  -Path "E:\project\target\debug"
#   Remove-FilesPermanently -Dir "E:\project\target\release\deps" -Filter "*.pdb"
# =============================================================================

function Remove-DirPermanently {
    <#
    .SYNOPSIS
        永久删除整个目录树（不进回收站）。
    .PARAMETER Path
        要删除的目录绝对路径。
    .RETURNS
        释放的 GB 数（失败返回 $null）。
    #>
    param(
        [Parameter(Mandatory = $true)][string]$Path
    )

    if (-not (Test-Path -LiteralPath $Path)) { return 0 }

    # 先量大小（失败不影响删除）
    $sizeGB = 0.0
    try {
        $bytes = (Get-ChildItem -LiteralPath $Path -Recurse -File -Force -ErrorAction Stop |
                  Measure-Object -Property Length -Sum).Sum
        if ($bytes) { $sizeGB = [math]::Round($bytes / 1GB, 2) }
    } catch {
        $sizeGB = 0.0
    }

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        [System.IO.Directory]::Delete($Path, $true)
    } catch {
        # 回退：rmdir 同样是永久删除，不走回收站（多见于个别文件被句柄占用）
        Write-Host "  .NET delete failed, falling back to rmdir..." -ForegroundColor DarkYellow
        & cmd /c "rmdir /s /q `"$Path`"" 2>$null
        if (Test-Path -LiteralPath $Path) {
            Write-Host "  WARN: $Path 删除失败，可能有文件正被进程占用" -ForegroundColor Red
            return $null
        }
    }
    $sw.Stop()
    Write-Host ("  Permanently removed: {0} ({1} GB, {2:N1}s)" -f (Split-Path $Path -Leaf), $sizeGB, $sw.Elapsed.TotalSeconds) -ForegroundColor Green
    return $sizeGB
}

function Remove-FilesPermanently {
    <#
    .SYNOPSIS
        永久删除目录下匹配通配符的文件（不进回收站）。
    .PARAMETER Dir
        目标目录。
    .PARAMETER Filter
        文件名通配符，如 "*.pdb"。
    .RETURNS
        删除的文件数。
    #>
    param(
        [Parameter(Mandatory = $true)][string]$Dir,
        [Parameter(Mandatory = $true)][string]$Filter
    )

    if (-not (Test-Path -LiteralPath $Dir)) { return 0 }

    $n = 0
    try {
        $files = @(Get-ChildItem -LiteralPath $Dir -File -Force -Filter $Filter -ErrorAction Stop)
        foreach ($f in $files) {
            try { [System.IO.File]::Delete($f.FullName); $n++ } catch { }
        }
    } catch { }

    if ($n -gt 0) {
        Write-Host ("  Permanently removed: {0} x{1}" -f $Filter, $n) -ForegroundColor Green
    }
    return $n
}
