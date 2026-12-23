#!/usr/bin/env pwsh
<#
.SYNOPSIS
    发布后跟踪 GitHub Actions 执行结果：轮询 Release/CI workflow run，失败即时报告。

.DESCRIPTION
    背景（v1.0.640/642/645 + v1.0.681 事故）：publish.ps1 推送 tag 后只做一次
    release 回读，构建 job 失败或 Gitee→GitHub 镜像同步停滞时，本机毫无感知，
    要等人工打开 GitHub 才发现「该 tag 根本没有 release」。本脚本把「发现失败」
    自动化：
      1. 轮询 GET /actions/runs（按 workflow 文件名 + head_branch=tag 过滤）；
      2. run 完成且 conclusion 非 success ⇒ 拉取失败 job 与失败 step 明细，
         红色报告并以非零码退出（可被上层脚本/Agent 捕获后着手修复）；
      3. Release run 成功 ⇒ 回读 releases/tags/<tag> 核对 6 资产 + SHA256SUMS.txt；
      4. 超时仍无 run ⇒ 多半是镜像同步没到，给出同步核对指引后非零退出。
    全程只读：不重跑 workflow、不改 release、不上传任何产物（AGENTS.md §3）。
    发现失败后的正确处置：本地修复 → CHANGELOG 写根因 → publish.ps1 发新补丁版本
    （不要重推同 tag；历史缺号版本即构建失败所致，属预期）。

.EXAMPLE
    pwsh scripts/watch-release.ps1                    # 跟踪 Cargo.toml 当前版本的 tag
.EXAMPLE
    pwsh scripts/watch-release.ps1 -Tag v1.0.682 -TimeoutMinutes 60
.EXAMPLE
    pwsh scripts/watch-release.ps1 -Once              # 只查一次当前状态，不等待
#>
[CmdletBinding()]
param(
    [string]$Tag = "",                  # 留空 = 取 Cargo.toml 当前版本拼 v<version>
    [int]$TimeoutMinutes = 45,          # 等待 run 出现并完成的上限（含镜像同步延迟）
    [int]$IntervalSeconds = 30,         # 轮询间隔（匿名限流 60 次/小时，建议配 token）
    [switch]$Once,                      # 只读查询一次当前状态即退出（不轮询等待）
    [switch]$SkipCi                     # 只跟踪 release.yml，不跟踪 ci.yml
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$OutputEncoding = [System.Text.Encoding]::UTF8
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

function Ok($m)   { Write-Host "[OK] $m" -ForegroundColor Green }
function Warn($m) { Write-Host "[!!] $m" -ForegroundColor Yellow }
function Fail($m) { Write-Host "[失败] $m" -ForegroundColor Red }

$repoRoot = Split-Path -Parent $PSScriptRoot
$ghOwner = 'chydroid'
$ghRepo  = 'sinocode'
$apiBase = "https://api.github.com/repos/$ghOwner/$ghRepo"

if ([string]::IsNullOrWhiteSpace($Tag)) {
    $cargoToml = [System.IO.File]::ReadAllText((Join-Path $repoRoot 'Cargo.toml'), [System.Text.Encoding]::UTF8)
    $version = [regex]::Match($cargoToml, '(?s)\[workspace\.package\].*?version\s*=\s*"([^"]+)"').Groups[1].Value
    if (-not $version) { Fail 'Cargo.toml 缺少 [workspace.package].version，且未显式指定 -Tag'; exit 2 }
    $Tag = "v$version"
}

# token 优先 GITHUB_PAT（本机约定），兼容 GITHUB_TOKEN；匿名只读 60 次/小时，
# 30s 间隔轮询约半小时就会触顶，配 token 后 5000 次/小时。
$ghToken = if ($env:GITHUB_PAT) { $env:GITHUB_PAT } elseif ($env:GITHUB_TOKEN) { $env:GITHUB_TOKEN } else { $null }
if (-not $ghToken) { Warn '未设置 GITHUB_PAT/GITHUB_TOKEN，匿名限流 60 次/小时；长轮询建议配置 token' }

# 本机 curl 被网络栈拦截（返回 000），统一走 .NET HttpClient（与 publish.ps1 同口径）。
$client = New-Object System.Net.Http.HttpClient
$client.Timeout = [TimeSpan]::FromSeconds(30)
$client.DefaultRequestHeaders.TryAddWithoutValidation('User-Agent', 'sinocode-watch-release') | Out-Null
$client.DefaultRequestHeaders.TryAddWithoutValidation('Accept', 'application/vnd.github+json') | Out-Null
if ($ghToken) { $client.DefaultRequestHeaders.TryAddWithoutValidation('Authorization', "Bearer $ghToken") | Out-Null }

function Invoke-GhApi([string]$Uri) {
    $req = New-Object System.Net.Http.HttpRequestMessage([System.Net.Http.HttpMethod]::new('Get'), $Uri)
    $resp = $client.Send($req)
    $status = [int]$resp.StatusCode
    $raw = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
    $data = $null
    if ($status -ge 200 -and $status -lt 300) {
        try { $data = $raw | ConvertFrom-Json } catch { $data = $null }
    }
    return @{ Status = $status; Data = $data; Raw = $raw }
}

# 拉取某个 run 的失败 job / 失败 step 明细（失败时给人可直接行动的定位信息）。
function Show-FailedJobs([long]$RunId, [string]$RunUrl) {
    $jobs = Invoke-GhApi "$apiBase/actions/runs/$RunId/jobs?per_page=100"
    if ($null -eq $jobs.Data) { Warn "无法读取 job 明细（HTTP $($jobs.Status)）：$RunUrl"; return }
    foreach ($job in @($jobs.Data.jobs)) {
        if ($job.conclusion -in @('failure', 'timed_out', 'startup_failure', 'action_required')) {
            Fail "job「$($job.name)」conclusion=$($job.conclusion)  $($job.html_url)"
            foreach ($step in @($job.steps)) {
                if ($step.conclusion -eq 'failure') { Fail "  失败 step：$($step.name)" }
            }
        } elseif ($job.conclusion -eq 'cancelled') {
            Warn "job「$($job.name)」被取消  $($job.html_url)"
        }
    }
    Warn "处置指引：本地修复根因 → CHANGELOG 写根因/证据 → pwsh scripts/publish.ps1 发新补丁版本；不要重推同 tag。"
}

# 回读 release：draft=false + 6 资产 + SHA256SUMS.txt（与 publish.ps1 同口径）。
function Test-ReleaseAssets {
    $rel = Invoke-GhApi "$apiBase/releases/tags/$Tag"
    if ($rel.Status -eq 404) { Warn "Release run 已成功但 releases/tags/$Tag 仍 404（发布 job 可能刚结束，稍后复查）"; return $false }
    if ($null -eq $rel.Data) { Warn "release 回读失败 HTTP $($rel.Status)"; return $false }
    $assets = @($rel.Data.assets)
    $hasSums = [bool]($assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' })
    if ($rel.Data.draft) { Fail "release 仍是草稿（draft=true）——检查 release.yml 是否被改回 draft"; return $false }
    if ($assets.Count -eq 6 -and $hasSums) {
        Ok "release 已发布：draft=false，附件 6 个（含 SHA256SUMS.txt）  $($rel.Data.html_url)"
        return $true
    }
    Fail "release 附件异常：数 = $($assets.Count)（预期 6），SHA256SUMS.txt = $hasSums"
    Warn ("  实际资产: " + (($assets | ForEach-Object { $_.name }) -join ', '))
    return $false
}

# 跟踪的 workflow：release.yml 决定该 tag 有没有发行包；ci.yml 决定门禁是否全绿。
$workflowsToWatch = @('release.yml')
if (-not $SkipCi) { $workflowsToWatch += 'ci.yml' }

Write-Host "跟踪 $ghOwner/$ghRepo tag $Tag 的 Actions 执行结果（$($workflowsToWatch -join ' + ')）" -ForegroundColor Cyan
$deadline = (Get-Date).AddMinutes($TimeoutMinutes)
$exitCode = 0
$reported = @{}

try {
    while ($true) {
        $allDone = $true
        $anyFailure = $false
        foreach ($wf in $workflowsToWatch) {
            if ($reported.ContainsKey($wf)) { continue }
            # 注意：tag 触发的 run 虽然 head_branch 显示为 tag 名，但 API 的
            # head_branch 过滤只匹配分支——实测 ?head_branch=v1.0.681 返回 0 条。
            # 必须拉最近 run 后在客户端按 head_branch 精确匹配（同 tag 重推会
            # 产生多个 run，API 按创建时间倒序，取最新一个即可）。
            $runs = Invoke-GhApi "$apiBase/actions/workflows/$wf/runs?per_page=30"
            if ($null -eq $runs.Data) {
                Warn "$wf 查询失败 HTTP $($runs.Status)（限流或网络），下轮重试"
                $allDone = $false
                continue
            }
            $run = @($runs.Data.workflow_runs) | Where-Object { $_.head_branch -eq $Tag } | Select-Object -First 1
            if ($null -eq $run) {
                Write-Host "[$(Get-Date -Format HH:mm:ss)] $wf：尚无 $Tag 的 run（Gitee→GitHub 镜像同步或触发延迟）"
                $allDone = $false
                continue
            }
            if ($run.status -ne 'completed') {
                Write-Host "[$(Get-Date -Format HH:mm:ss)] $wf：$($run.status)  $($run.html_url)"
                $allDone = $false
                continue
            }
            $reported[$wf] = $true
            if ($run.conclusion -eq 'success') {
                Ok "$wf 执行成功  $($run.html_url)"
                if ($wf -eq 'release.yml') {
                    if (-not (Test-ReleaseAssets)) { $anyFailure = $true }
                }
            } else {
                Fail "$wf 执行结束但 conclusion=$($run.conclusion)  $($run.html_url)"
                Show-FailedJobs -RunId $run.id -RunUrl $run.html_url
                $anyFailure = $true
            }
        }
        if ($anyFailure) { $exitCode = 1; break }
        if ($allDone -and $reported.Count -eq $workflowsToWatch.Count) { break }
        if ($Once) {
            Warn '-Once：以上为当前快照，未完成的 run 不再等待'
            if ($reported.Count -lt $workflowsToWatch.Count) { $exitCode = 3 }
            break
        }
        if ((Get-Date) -ge $deadline) {
            Fail "等待超时（$TimeoutMinutes 分钟）仍有 workflow 未出现/未完成"
            Warn '若始终无 run：核对 Gitee→GitHub 单向同步是否停滞（GitHub 仓库 commits 里应能看到该 tag）；同步恢复后重跑本脚本即可。'
            $exitCode = 3
            break
        }
        Start-Sleep -Seconds $IntervalSeconds
    }
} finally {
    $client.Dispose()
}

if ($exitCode -eq 0) {
    Ok "发布验证通过：$Tag 的 Actions 全部成功，发行包资产齐全。"
} elseif ($exitCode -eq 1) {
    Fail "发布验证未通过：请根据上方失败 job/step 定位根因，修复后发布新补丁版本。"
}
exit $exitCode
