#!/usr/bin/env pwsh
<#
.SYNOPSIS
    源码文件体积棘轮（防止大文件回潮）。

.DESCRIPTION
    - 基线内文件：行数不得超过 scripts/file-size-baseline.json 中记录的上限。
    - 未登记文件：行数不得超过 default_max_lines（默认 9000）；测试文件不受棘轮约束，一律适用 test_max_lines（默认 9000）。
    - 拆分完成后用 -Update 重写基线，把已降低的行数固化下来。

.EXAMPLE
    pwsh scripts/check-file-sizes.ps1
    pwsh scripts/check-file-sizes.ps1 -Update
#>
[CmdletBinding()]
param(
    [switch]$Update,
    [int]$WarnThreshold = 3000
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$baselinePath = Join-Path $PSScriptRoot 'file-size-baseline.json'

if (-not (Test-Path -LiteralPath $baselinePath) -and -not $Update) {
    throw "缺少基线文件: $baselinePath（首次使用请执行 -Update 生成）"
}

$baseline = $null
if (Test-Path -LiteralPath $baselinePath) {
    $baseline = Get-Content -LiteralPath $baselinePath -Raw -Encoding utf8 | ConvertFrom-Json
}

$defaultMax = 9000
$baselineMin = 5000
$testMaxLines = 9000
if ($null -ne $baseline) {
    if ($baseline.PSObject.Properties.Name -contains 'default_max_lines') { $defaultMax = [int]$baseline.default_max_lines }
    if ($baseline.PSObject.Properties.Name -contains 'baseline_min_lines') { $baselineMin = [int]$baseline.baseline_min_lines }
    if ($baseline.PSObject.Properties.Name -contains 'test_max_lines') { $testMaxLines = [int]$baseline.test_max_lines }
}

function Get-IsTestFile {
    param([string]$RelativePath)
    return ($RelativePath -match '(^|/)tests/' -or
        $RelativePath -match '(^|/)tests\.rs$' -or
        $RelativePath -match '_tests\.rs$' -or
        $RelativePath -match '\.(test|spec)\.(ts|tsx)$')
}

function Get-SourceLineCount {
    param([string]$Path)
    $lines = [System.IO.File]::ReadAllLines($Path)
    return $lines.Length
}

$tracked = git -C $root ls-files '*.rs' '*.ts' '*.tsx' |
    Where-Object { $_ -notmatch '(^|/)(node_modules|dist|target[^/]*)/' }

$counts = [ordered]@{}
foreach ($relative in $tracked) {
    $full = Join-Path $root $relative
    if (-not (Test-Path -LiteralPath $full)) { continue }
    $counts[$relative] = Get-SourceLineCount -Path $full
}

if ($Update) {
    $files = [ordered]@{}
    $existing = @{}
    if ($null -ne $baseline -and $baseline.PSObject.Properties.Name -contains 'files') {
        foreach ($prop in $baseline.files.PSObject.Properties) { $existing[$prop.Name] = [int]$prop.Value }
    }
    foreach ($relative in ($counts.Keys | Sort-Object)) {
        # 测试文件走 test_max_lines 统一上限，不进棘轮：登记只会把上限重新压回当前行数。
        if (Get-IsTestFile -RelativePath $relative) { continue }
        $count = $counts[$relative]
        $keep = $existing.ContainsKey($relative) -or $count -ge $baselineMin
        if (-not $keep) { continue }
        # 棘轮只收紧不放松：已有条目取 min(旧上限, 当前值)，避免拆分后被临时膨胀写入基线
        $limit = $count
        if ($existing.ContainsKey($relative)) {
            $limit = [Math]::Min($existing[$relative], $count)
        }
        if ($limit -ge $baselineMin) { $files[$relative] = $limit }
    }
    $payload = [ordered]@{
        updated_at         = (Get-Date -Format 'yyyy-MM-dd')
        default_max_lines  = $defaultMax
        baseline_min_lines = $baselineMin
        test_max_lines     = $testMaxLines
        files              = $files
    }
    $json = $payload | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($baselinePath, $json + [Environment]::NewLine, [System.Text.UTF8Encoding]::new($false))
    Write-Host "已更新基线: $baselinePath（$($files.Count) 个文件）"
    exit 0
}

$limits = @{}
foreach ($prop in $baseline.files.PSObject.Properties) { $limits[$prop.Name] = [int]$prop.Value }

$violations = @()
$warnings = @()
foreach ($relative in ($counts.Keys | Sort-Object)) {
    $count = $counts[$relative]
    $limit = if (Get-IsTestFile -RelativePath $relative) { $testMaxLines }
    elseif ($limits.ContainsKey($relative)) { $limits[$relative] }
    else { $defaultMax }
    if ($count -gt $limit) {
        $violations += [pscustomobject]@{ File = $relative; Lines = $count; Limit = $limit }
    } elseif ($count -gt $WarnThreshold) {
        $warnings += [pscustomobject]@{ File = $relative; Lines = $count; Limit = $limit }
    }
}

foreach ($stale in ($limits.Keys | Where-Object { -not $counts.Contains($_) } | Sort-Object)) {
    Write-Warning "基线条目已不存在，请运行 -Update 清理: $stale"
}

foreach ($warning in $warnings) {
    Write-Host ("  预警 {0,7} 行（上限 {1}）: {2}" -f $warning.Lines, $warning.Limit, $warning.File) -ForegroundColor DarkYellow
}

if ($violations.Count -gt 0) {
    Write-Host ''
    foreach ($v in $violations) {
        Write-Host ("  超限 {0,7} 行（上限 {1}）: {2}" -f $v.Lines, $v.Limit, $v.File) -ForegroundColor Red
    }
    Write-Host ''
    Write-Host "文件体积检查失败：$($violations.Count) 个文件超过上限。" -ForegroundColor Red
    exit 1
}

Write-Host "文件体积检查通过：$($counts.Count) 个文件，$($warnings.Count) 个预警。" -ForegroundColor Green
