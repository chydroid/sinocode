#!/usr/bin/env pwsh
<#
.SYNOPSIS
    GitHub Actions workflow 静态门禁：在 push / CI 前拦截「只有 runner 上才暴露」的配置问题。

.DESCRIPTION
    背景（2026-12-11 Release workflow 事故，chydroid/sinocode 邮件报告）：
      - 3 个 warning：release.yml 仍用 checkout@v4 / upload-artifact@v4 /
        setup-node@v4 / setup-protoc@v3（Node 20 runtime），GitHub 强制切到
        Node 24 并打弃用告警；ci.yml 早已升到 v5/v6，release.yml 漏升，
        直到 push tag 触发 Release 才暴露。
      - 2 个 error + 2 个 notice：两个 macOS job 用 macos-latest（arm64/M1，
        3 CPU / 7GB，容量受限），报 "The job was not acquired by Runner of
        type hosted even after multiple attempts"。
      - 1 个 error：Release job "Internal server error"（GitHub 平台侧偶发，
        无法本地复现；本脚本改为校验 release job 的 needs / 资产下载链完整）。

    本脚本把可静态判定的三类问题前置到本地与 CI：
      1. Node 20 弃用 action 版本（按 $MinActionMajor 表）；
      2. 构建/发布 job 使用容量受限的 macos-latest（release.yml 硬失败）；
      3. release job 的 needs 与资产下载路径一致性。

    规则集中在 $MinActionMajor / $Node20Exceptions / $ForbiddenMacosLabels，
    GitHub 弃用新版本或新增 action 时只改表。整行注释不参与扫描（与
    check-wiring.ps1 的负向验证口径一致）。

.EXAMPLE
    pwsh scripts/check-workflows.ps1
#>
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# 输出统一 UTF-8（与 preflight.ps1 / check-file-sizes.ps1 同口径）
$OutputEncoding = [System.Text.Encoding]::UTF8
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

$repoRoot = Split-Path -Parent $PSScriptRoot
$workflowDir = Join-Path $repoRoot '.github/workflows'

$failures = [System.Collections.Generic.List[string]]::new()
$notes = [System.Collections.Generic.List[string]]::new()

# action 自身 JS runtime 已切到 Node 24 的最低 major。
# 依据（2026-12-11 实测各仓库 action.yml 的 runs.using）：
#   checkout@v5=node24, setup-node@v5=node24, upload-artifact@v6=node24,
#   download-artifact@v7/v8=node24（v6 仍 node20）, action-gh-release@v3=node24。
$MinActionMajor = [ordered]@{
    'actions/checkout'            = 5
    'actions/setup-node'          = 5
    'actions/upload-artifact'     = 6
    'actions/download-artifact'   = 7
    'softprops/action-gh-release' = 3
}

# 已知例外：上游最新版仍是 Node 20、暂无 Node 24 可选；不阻断但显式登记原因。
# arduino/setup-protoc v3.0.0（2024-01-31）action.yml 仍为 `using: node20`，
# GitHub 强制跑 Node 24 并打 warning；上游发版前只能豁免。
$Node20Exceptions = @{
    'arduino/setup-protoc' = 'v3.0.0 为上游最新版且仍 node20，暂无 Node 24 版本，豁免'
    'rustsec/audit-check'  = 'v2.0.0（2024-09-23）为上游最新版且仍 node20，暂无 Node 24 版本，豁免（v1.0.681 CI 实测确认）'
}

# macOS 容量受限标签：arm64（M1，3 CPU / 7GB）队列持续紧张，2026-12-11
# 两次 "job was not acquired by Runner" 均由 macos-latest 触发。
$ForbiddenMacosLabels = @('macos-latest')

function Get-ActionUses([string]$Line) {
    if ($Line -match '^\s*-\s*uses:\s*([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)@([^\s#]+)') {
        return @{ Action = $Matches[1]; Ref = $Matches[2] }
    }
    if ($Line -match '^\s*uses:\s*([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)@([^\s#]+)') {
        return @{ Action = $Matches[1]; Ref = $Matches[2] }
    }
    return $null
}

function Get-Major([string]$Ref) {
    if ($Ref -match '^v(\d+)') { return [int]$Matches[1] }
    return $null
}

if (-not (Test-Path -LiteralPath $workflowDir)) {
    $failures.Add("缺少 workflow 目录：$workflowDir")
}
else {
    $workflows = @(Get-ChildItem -LiteralPath $workflowDir -File -Filter '*.yml')
    if ($workflows.Count -eq 0) {
        $failures.Add("workflow 目录下没有 .yml 文件：$workflowDir")
    }
    foreach ($wf in $workflows) {
        $lines = [System.IO.File]::ReadAllLines($wf.FullName)
        for ($i = 0; $i -lt $lines.Count; $i++) {
            $line = $lines[$i]
            $loc = "$($wf.Name):$($i + 1)"

            # 整行注释不参与扫描（含被注释掉的示例 / 事故说明）
            if ($line -match '^\s*#') { continue }

            $uses = Get-ActionUses $line
            if ($null -ne $uses) {
                $action = $uses.Action
                $major = Get-Major $uses.Ref
                if ($MinActionMajor.Contains($action)) {
                    if ($null -eq $major) {
                        $failures.Add("$loc $action@$($uses.Ref) 无法解析 major，请使用固定版本标签以便门禁判定")
                    }
                    elseif ($major -lt $MinActionMajor[$action]) {
                        $failures.Add("$loc $action@$($uses.Ref) 仍是 Node 20 运行时（GitHub 会打弃用告警并强制 Node 24），最低要求 v$($MinActionMajor[$action])")
                    }
                }
                elseif ($Node20Exceptions.ContainsKey($action)) {
                    $notes.Add("$loc $action@$($uses.Ref)：$($Node20Exceptions[$action])")
                }
            }

            # runs-on / matrix os 行出现受限 macOS 标签
            if ($line -match 'runs-on:' -or $line -match '^\s*-\s*os:') {
                foreach ($bad in $ForbiddenMacosLabels) {
                    if ($line -match "(?<![\w-])$([regex]::Escape($bad))(?![\w-])") {
                        if ($wf.Name -eq 'release.yml') {
                            $failures.Add("$loc 使用容量受限的 macOS 标签 '$bad'（arm64/M1，2026-12-11 两次 job 获取失败）；请显式指定 macos-15-intel 或明确的 arm64 标签")
                        }
                        else {
                            $notes.Add("$loc 使用 '$bad'（非 release 工作流，仅提示）：arm64/M1 容量受限，构建 job 建议显式指定 Intel 或 arm64 标签")
                        }
                    }
                }
            }
        }
    }

    # release.yml 资产链：release job 必须 needs 两个构建 job，且下载/上传路径一致。
    $releasePath = Join-Path $workflowDir 'release.yml'
    if (Test-Path -LiteralPath $releasePath) {
        $text = [System.IO.File]::ReadAllText($releasePath)
        if ($text -notmatch 'needs:\s*\[build-cli,\s*build-gui\]') {
            $failures.Add("release.yml 的 release job 缺少 needs: [build-cli, build-gui]，构建失败时仍会发布")
        }
        if ($text -notmatch 'uses:\s*actions/download-artifact@') {
            $failures.Add("release.yml 的 release job 缺少 actions/download-artifact，资产无法下载")
        }
        if ($text -notmatch 'path:\s*release-assets') {
            $failures.Add("release.yml 下载产物未指定 path: release-assets，与上传 files 模式不一致")
        }
    }
}

foreach ($n in $notes) { Write-Host "[INFO] $n" -ForegroundColor DarkGray }

if ($failures.Count -gt 0) {
    Write-Host "`nWorkflow 门禁失败：$($failures.Count) 项" -ForegroundColor Red
    foreach ($f in $failures) { Write-Host "  - $f" -ForegroundColor Red }
    exit 1
}

Write-Host "Workflow 门禁通过：action 版本均为 Node 24 运行时，release.yml 未使用容量受限的 macOS 标签，资产链完整。" -ForegroundColor Green
exit 0
