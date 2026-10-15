# =============================================================================
# SinoCode 一键打包上传：scripts/release.ps1
#
# 用法：
#   pwsh scripts/release.ps1                 # 版本自动：CHANGELOG 顶部新版本，否则最新 tag +1
#   pwsh scripts/release.ps1 -Version 1.0.460
#   pwsh scripts/release.ps1 -Version 1.0.460 -Note "修复xxx/优化yyy"
#   pwsh scripts/release.ps1 -UploadOnly    # Gitee 上传续跑（tag 已推、产物已构建）
#
# 流程：预检 → 版本 bump + sync-version → 质量门（workspace 测试/clippy）
#       → release 构建 + CLI zip → NSIS 安装包 → git commit/tag/push
#       → Gitee Release（curl.exe UTF-8 文件传 JSON 正文穿透 ADAS，幂等覆盖同名附件）
#
# 开关：
#   -Version <x.y.z>   指定版本；缺省自动选取
#   -Note "<摘要>"      commit 标题追加的简短说明（同历史 "release: vX - 摘要"）
#   -SkipTests         跳过 cargo test --workspace（仅紧急情况）
#   -SkipClippy        跳过三包 clippy
#   -SkipBuild         不重新构建，复用 target\release 现有产物（仍校验版本/文件名）
#   -SkipNsis          不构建/不上传 GUI 安装包（只发 CLI zip）
#   -SkipUpload        只做本地构建+git 推送，不创建 Gitee Release
#   -UploadOnly        仅补传 Gitee（远端 tag 必须已存在，CHANGELOG 段与产物必须就位）
#   -DryRun            只做只读预检并打印计划，不改任何文件、不构建、不发布
#   -Branch <name>     发布分支（默认 master）
# =============================================================================
[CmdletBinding()]
param(
  [string]$Version,
  [string]$Note = "",
  [switch]$SkipTests,
  [switch]$SkipClippy,
  [switch]$SkipBuild,
  [switch]$SkipNsis,
  [switch]$SkipUpload,
  [switch]$UploadOnly,
  [switch]$DryRun,
  [string]$Branch = "master"
)

$ErrorActionPreference = "Stop"
$sw = [System.Diagnostics.Stopwatch]::StartNew()
function Step($m) { Write-Host "`n=== $m ===" -ForegroundColor Cyan }
function Ok($m)   { Write-Host "[OK] $m" -ForegroundColor Green }
function Die($m)  { Write-Host "`n[中止] $m" -ForegroundColor Red; exit 1 }

# ── 0. 环境定位 ────────────────────────────────────────────────────────────────
if ($PSVersionTable.PSVersion.Major -lt 7) { Die "必须用 PowerShell 7+（pwsh）运行，当前为 $($PSVersionTable.PSVersion)" }
$repoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $repoRoot
$tokenFile = "C:\Users\CHY\.gitee_token"
$owner = "chydroid"; $repo = "sinocode"
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$workDir = Join-Path $env:TEMP "sinocode_release_$stamp"

function Inv-Git { param([Parameter(ValueFromRemainingArguments = $true)][string[]]$GitArgs)
  # git 正常输出也走 stderr；Stop 策略下 2>&1 会把 stderr 行当终止错误，临时切 Continue
  $prevEap = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  try {
    $out = & git @GitArgs 2>&1
    $code = $LASTEXITCODE
  } finally { $ErrorActionPreference = $prevEap }
  if ($code -ne 0) { Die "git $($GitArgs -join ' ') 失败：`n$($out -join "`n")" }
  return ($out -join "`n")
}

# ── 1. 只读预检（DryRun 也执行）──────────────────────────────────────────────
Step "预检：仓库 / 分支 / 工作树 / 版本 / CHANGELOG"

if (-not (Test-Path (Join-Path $repoRoot "Cargo.toml"))) { Die "未找到 Cargo.toml（脚本目录推断错误：$repoRoot）" }
if (-not $SkipUpload -and -not $DryRun -and -not (Test-Path $tokenFile)) {
  Die "缺少 Gitee token 文件：$tokenFile（或改用 -SkipUpload）"
}

# --force：历史上远端旧 release/tag 被删过，本地残留同名旧 tag 对象，
# 普通 fetch 会 "would clobber existing tag" 拒绝；强制对齐 tag 引用即可（不影响工作树）
Inv-Git fetch origin --tags --force --quiet | Out-Null
$curBranch = (git rev-parse --abbrev-ref HEAD).Trim()
if ($curBranch -ne $Branch) { Die "当前分支为 $curBranch，发布分支要求 $Branch（可用 -Branch 覆盖）" }

$ahead  = [int](git rev-list --count "origin/$Branch..HEAD" 2>$null)
$behind = [int](git rev-list --count "HEAD..origin/$Branch" 2>$null)
if ($behind -gt 0) { Die "本地落后远端 $behind 个提交，请先 git pull" }
if (-not $UploadOnly -and $ahead -gt 0) { Die "本地领先远端 $ahead 个未推送提交，请先推送或确认后再发布" }

# 工作树必须干净。放行两类文件：
#  1) CHANGELOG.md —— 发布说明按流程就是先写好再跑脚本；
#  2) bump 托管文件 —— 上次跑到一半失败留下的版本号改动（幂等重跑），
#     其内容会在 bump 后做四处一致性校验，提交时仍只进这个白名单。
# 其余改动（含未跟踪文件）一律拒绝，避免误提交 WIP。
$bumpManaged = @(
  'Cargo.toml', 'Cargo.lock', 'CHANGELOG.md', 'README.md',
  'gui/package.json', 'gui/src-tauri/tauri.conf.json'
)
$allDirty = @(git status --porcelain)
$dirty = @($allDirty | Where-Object {
  $f = ($_ -replace '^...', '').Trim('"')
  $bumpManaged -notcontains $f
})
$leftover = @($allDirty | Where-Object {
  $f = ($_ -replace '^...', '').Trim('"')
  $bumpManaged -contains $f
})
if ($leftover.Count -gt 0 -and -not $UploadOnly) {
  Write-Host "[提示] 以下发布托管文件已有未提交改动（将视为上次失败的遗留，重跑时覆盖/复用）：" -ForegroundColor DarkYellow
  $leftover | ForEach-Object { Write-Host "  $_" -ForegroundColor DarkYellow }
}
if ($UploadOnly) {
  # 续传模式只做 Gitee 网络上传（tag 已在远端、产物已就位），不碰源码/构建/git，
  # 本地任何未提交改动都与本次操作无关，直接放行。
  $dirty = @()
}
if ($dirty.Count -gt 0) {
  Die "工作树不干净，请先提交/stash 以下改动后再发布：`n$($dirty -join "`n")"
}

# latest 以远端 tag 为准（本地可能残留废弃发布的 tag；ls-remote 过滤 ^{}  peeled 行）
$remoteTagLines = @(git ls-remote --tags origin "v1.0.*" 2>$null |
  Where-Object { $_ -notmatch '\^\{\}' } |
  ForEach-Object { if ($_ -match 'refs/tags/(v\d+\.\d+\.\d+)\s*$') { $Matches[1] } })
$latestTag = if ($remoteTagLines) {
  $remoteTagLines | Sort-Object { [version]($_.TrimStart('v')) } -Descending | Select-Object -First 1
} else {
  git tag --list "v1.0.*" --sort=-v:refname | Select-Object -First 1
}
if (-not $latestTag) { Die "未找到任何 v1.0.* tag，无法推导版本号" }
$latestVer = $latestTag.TrimStart('v')

# CHANGELOG 顶部版本（兼容 "## [1.0.459] — date" 与旧 "## [CLI/GUI 1.0.414] - date"）
$changelogPath = Join-Path $repoRoot "CHANGELOG.md"
$changelog = [System.IO.File]::ReadAllText($changelogPath, [System.Text.Encoding]::UTF8)
$topMatch = [regex]::Match($changelog, '(?m)^##\s*\[(?:CLI/GUI\s+)?(\d+\.\d+\.\d+)\]')
$topChangelogVer = if ($topMatch.Success) { $topMatch.Groups[1].Value } else { $null }

function Compare-Ver($a, $b) {
  $pa = $a.Split('.') | ForEach-Object { [int]$_ }
  $pb = $b.Split('.') | ForEach-Object { [int]$_ }
  for ($i = 0; $i -lt 3; $i++) { if ($pa[$i] -ne $pb[$i]) { return ($pa[$i] - $pb[$i]) } }
  return 0
}

# 目标版本：-Version > CHANGELOG 顶部（且 > latest）> latest+1
if (-not $Version) {
  if ($topChangelogVer -and (Compare-Ver $topChangelogVer $latestVer) -gt 0) {
    $Version = $topChangelogVer
  } else {
    $p = $latestVer.Split('.'); $Version = "$($p[0]).$($p[1]).$([int]$p[2] + 1)"
  }
}
if ($Version -notmatch '^\d+\.\d+\.\d+$') { Die "版本号格式非法：$Version（应为 主.次.补丁）" }
$remoteTag = (git ls-remote --tags origin "refs/tags/v$Version")
if ($UploadOnly) {
  # 续传：目标版本必须恰好是已推送 tag（发布中途失败、release 尚未建成的场景）
  if ((Compare-Ver $Version $latestVer) -ne 0) {
    Die "UploadOnly 要求版本等于最近发布 $latestVer（实际 $Version）；新版本请正常发布"
  }
  if (-not $remoteTag) { Die "远端不存在 tag v$Version，UploadOnly 无法续传（tag 必须已推送）" }
} else {
  if ((Compare-Ver $Version $latestVer) -le 0) { Die "$Version 不高于最近发布 $latestVer，每次发布必须递增" }
  if ($remoteTag) { Die "远端已存在 tag v$Version（若仅补传附件请用 -UploadOnly）" }
}

# CHANGELOG 必须已有该版本段（内容由调用方/agent 撰写，脚本不生成空段）
if (-not [regex]::IsMatch($changelog, "(?m)^##\s*\[(?:CLI/GUI\s+)?$([regex]::Escape($Version))\]")) {
  Die "CHANGELOG.md 缺少 $Version 段。请在顶部插入，例如：`n## [$Version] — $(Get-Date -Format 'yyyy-MM-dd')`n`n### Summary of changes`n`n- ..."
}

$exeName = "SinoCode_${Version}_x64-setup.exe"
$zipName = "SinoCode_CLI_${Version}_x64.zip"
$exePath = Join-Path $repoRoot "target\release\bundle\nsis\$exeName"
$zipPath = Join-Path $repoRoot $zipName
$cliExe  = Join-Path $repoRoot "target\release\sinocode.exe"

Write-Host ""
Write-Host "发布计划：" -ForegroundColor Yellow
Write-Host "  版本       : $Version （最近 tag：v$latestVer）"
Write-Host "  分支       : $Branch"
Write-Host "  质量门     : 测试=$(-not $SkipTests)  clippy=$(-not $SkipClippy)"
Write-Host "  构建       : CLI=$(-not $SkipBuild)  NSIS=$(-not ($SkipBuild -or $SkipNsis))"
Write-Host "  Gitee 上传 : $(-not $SkipUpload)"
Write-Host "  CLI zip    : $zipPath"
if (-not $SkipNsis) { Write-Host "  NSIS       : $exePath" }
if ($Note) { Write-Host "  备注       : $Note" }

if ($DryRun) { Write-Host "`n[DryRun] 预检通过，未做任何改动。" -ForegroundColor Green; exit 0 }

# ── 2. UploadOnly：只补传 Gitee ─────────────────────────────────────────────
if ($UploadOnly) {
  Step "UploadOnly：校验产物与远端 tag"
  if (-not (Test-Path $zipPath)) { Die "缺少 $zipPath" }
  if (-not $SkipNsis -and -not (Test-Path $exePath)) { Die "缺少 $exePath（GUI 包也要传；若只传 zip 请加 -SkipNsis）" }
  $remoteTagCheck = (git ls-remote --tags origin "refs/tags/v$Version")
  if (-not $remoteTagCheck) { Die "远端不存在 tag v$Version，无法 UploadOnly（先完成 git push --tags）" }
}
else {
  # ── 3. 版本 bump（单一来源 + sync-version）────────────────────────────
  Step "版本提升 → $Version"
  if (-not $SkipBuild) {
    $cargoToml = Join-Path $repoRoot "Cargo.toml"
    $toml = [System.IO.File]::ReadAllText($cargoToml, [System.Text.Encoding]::UTF8)
    $alreadyPattern = '(?m)(\[workspace\.package\]\s*\r?\nversion\s*=\s*")' + [regex]::Escape($Version) + '(")'
    if ([regex]::IsMatch($toml, $alreadyPattern)) {
      Write-Host "  Cargo.toml 已是 $Version（上次失败遗留，幂等复用）"
    } else {
      $newToml = [regex]::Replace(
        $toml,
        '(?m)(\[workspace\.package\]\s*\r?\nversion\s*=\s*")[^"]+(")',
        "`${1}$Version`${2}",
        1
      )
      if ($newToml -eq $toml) { Die "Cargo.toml 版本行替换失败（未匹配到 [workspace.package] version）" }
      [System.IO.File]::WriteAllText($cargoToml, $newToml, (New-Object System.Text.UTF8Encoding($false)))
    }
    $prevEap = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    try {
      & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $repoRoot "scripts\sync-version.ps1")
      $syncCode = $LASTEXITCODE
    } finally { $ErrorActionPreference = $prevEap }
    if ($syncCode -ne 0) { Die "sync-version.ps1 失败" }
  }

  # 四处版本一致性
  $checks = @(
    @{ F = "Cargo.toml";                       P = '(?m)^version\s*=\s*"' + [regex]::Escape($Version) + '"' },
    @{ F = "gui\src-tauri\tauri.conf.json"; P = [regex]::Escape("`"version`": `"$Version`"") },
    @{ F = "gui\package.json";                    P = [regex]::Escape("`"version`": `"$Version`"") },
    @{ F = "README.md";                         P = [regex]::Escape($Version) }
  )
  foreach ($c in $checks) {
    $t = [System.IO.File]::ReadAllText((Join-Path $repoRoot $c.F), [System.Text.Encoding]::UTF8)
    if (-not [regex]::IsMatch($t, $c.P)) { Die "$($c.F) 版本未同步为 $Version" }
  }
  Ok "四处版本一致"

  # ── 3.5 构建前清理增量编译缓存（防膨胀 + 根除 rustc ICE）─────────────────
  # target/debug/incremental 会随每次构建持续累积（实测可膨胀到 22G/246 个会话），
  # 且陈旧缓存是 rustc ICE（rmeta encoder panic，已复现 4 次）的直接来源。
  # 用 .NET Directory::Delete **永久删除**（绕回收站 —— 本机 cargo/shell 的删除
  # 会被送进回收站，见 scripts/CargoCleanPermanently.ps1 头部 2026-10-06 事故记录）。
  # deps 缓存保留，只重编 workspace 各 crate（数分钟），不重编全部依赖。
  foreach ($incDir in @('target/debug/incremental', 'target/release/incremental')) {
    $p = Join-Path $repoRoot $incDir
    if (Test-Path $p) {
      $sz = (Get-ChildItem $p -Recurse -File -ErrorAction SilentlyContinue |
             Measure-Object Length -Sum).Sum
      try {
        [System.IO.Directory]::Delete($p, $true)
        Ok ("已清理 {0}（{1:N1} GB，永久删除不进回收站）" -f $incDir, ($sz / 1GB))
      } catch {
        Write-Warning "清理 $incDir 失败（可能有构建进程占用，跳过不影响发布）: $($_.Exception.Message)"
      }
    }
  }

  # ── 4. 质量门 ─────────────────────────────────────────────────────────────
  if (-not $SkipTests) {
    Step "质量门 1/2：cargo test --workspace"
    $testLog = Join-Path $env:TEMP "sinocode_${Version}_tests_$stamp.log"
    $prevEap = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    try {
      & cargo test --workspace 2>&1 | Tee-Object -FilePath $testLog | Out-Null
      $testCode = $LASTEXITCODE
    } finally { $ErrorActionPreference = $prevEap }
    if ($testCode -ne 0) {
      # 已知 flaky：executor::tests::test_run_command_background（800ms 时序偶发）
      $failedTests = Select-String -Path $testLog -Pattern '^test\s+(\S+)\s+\.\.\.\s+FAILED' |
        ForEach-Object { $_.Matches[0].Groups[1].Value } | Sort-Object -Unique
      $flaky = 'executor::tests::test_run_command_background'
      if ($failedTests.Count -gt 0 -and ($failedTests | Where-Object { $_ -ne $flaky }).Count -eq 0) {
        Write-Warning "全套测试仅命中已知 flaky：$flaky，单独重跑一次"
        $ErrorActionPreference = 'Continue'
        try {
          & cargo test -p sinocode-tools --lib $flaky 2>&1 | Select-Object -Last 6
          $flakyCode = $LASTEXITCODE
        } finally { $ErrorActionPreference = $prevEap }
        if ($flakyCode -ne 0) { Die "flaky 用例重跑仍失败，见 $testLog" }
        Ok "flaky 重跑通过"
      } else {
        Die "workspace 测试失败（见 $testLog）。失败用例：$($failedTests -join ', ')`n版本已 bump，修复后可重新运行本脚本（无需回滚）"
      }
    }
    Ok "workspace 测试全过（日志：$testLog）"
  }

  if (-not $SkipClippy) {
    Step "质量门 2/2：clippy（tools/core/gui --all-targets）"
    $clippyLog = Join-Path $env:TEMP "sinocode_${Version}_clippy_$stamp.log"
    $prevEap = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    try {
      & cargo clippy -p sinocode-tools -p sinocode-core -p sinocode-gui --all-targets 2>&1 |
        Tee-Object -FilePath $clippyLog | Out-Null
      $clippyCode = $LASTEXITCODE
    } finally { $ErrorActionPreference = $prevEap }
    if ($clippyCode -ne 0) { Die "clippy 编译失败（见 $clippyLog）" }
    # 门禁口径：clippy 非零退出（deny/编译错误）才中止；存量 warning 只计数提示，
    # 避免历史积累的样式告警阻塞发布（警告清单见日志）。
    $warnCount = @(Select-String -Path $clippyLog -Pattern '^warning:').Count
    $errCount  = @(Select-String -Path $clippyLog -Pattern '^error').Count
    if ($errCount -gt 0) { Die "clippy 存在 $errCount 个错误（见 $clippyLog）" }
    if ($warnCount -gt 0) {
      Write-Warning "clippy 通过，但有 $warnCount 条存量 warning（不阻塞；清单：$clippyLog）"
    } else { Ok "clippy 零告警" }
  }

  # ── 5. 构建产物 ───────────────────────────────────────────────────────────
  if (-not $SkipBuild) {
    Step "构建 1/2：cargo build --release（约 10 分钟）"
    $prevEap = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    try {
      & cargo build --release 2>&1 | Select-Object -Last 3
      $buildCode = $LASTEXITCODE
    } finally { $ErrorActionPreference = $prevEap }
    if ($buildCode -ne 0) { Die "cargo build --release 失败" }
  }
  if (-not (Test-Path $cliExe)) { Die "缺少 $cliExe" }
  $exeVer = (& $cliExe --version).Trim()
  if ($exeVer -ne "sinocode $Version") { Die "sinocode.exe --version = '$exeVer' ≠ sinocode $Version（用 -SkipBuild 复用旧产物时请先重新构建）" }

  # CLI zip：sinocode.exe + bin/rg.exe（rg 优先取 release 产物，回退仓库 resources）
  Step "打包 CLI zip"
  New-Item -ItemType Directory -Force -Path (Join-Path $workDir "bin") | Out-Null
  Copy-Item $cliExe (Join-Path $workDir "sinocode.exe") -Force
  $rgCandidates = @(
    (Join-Path $repoRoot "target\release\resources\bin\rg.exe"),
    (Join-Path $repoRoot "resources\bin\rg.exe")
  )
  $rg = $rgCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
  if (-not $rg) { Die "未找到随包 rg.exe（已查：$($rgCandidates -join ' ; ')）" }
  if ((Get-Item $rg).Length -lt 1MB) { Die "rg.exe 体积异常（$rg 仅 $((Get-Item $rg).Length) 字节），疑似拷错" }
  Copy-Item $rg (Join-Path $workDir "bin\rg.exe") -Force
  if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
  Compress-Archive -Path (Join-Path $workDir "sinocode.exe"), (Join-Path $workDir "bin") -DestinationPath $zipPath
  Add-Type -AssemblyName System.IO.Compression.FileSystem
  $zipCheck = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
  $zipEntries = @($zipCheck.Entries | ForEach-Object FullName | Sort-Object)
  $zipCheck.Dispose()
  $expected = @("bin/rg.exe", "sinocode.exe")
  $diff = Compare-Object $zipEntries $expected
  if ($diff) { Die "zip 内容异常：$($zipEntries -join ', ')" }
  Ok $zipName

  if (-not $SkipNsis) {
    if (-not $SkipBuild) {
      Step "构建 2/2：npx tauri build（约 10 分钟，已含前端 tsc+vite）"
      Push-Location (Join-Path $repoRoot "gui")
      try {
        $prevEap2 = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
        try {
          & npx tauri build 2>&1 | Select-Object -Last 8
          $tauriCode = $LASTEXITCODE
        } finally { $ErrorActionPreference = $prevEap2 }
        if ($tauriCode -ne 0) { Die "npx tauri build 失败" }
      } finally { Pop-Location }
    }
    if (-not (Test-Path $exePath)) { Die "缺少安装包 $exePath" }
    if ($SkipBuild) {
      # 复用模式：防止误用很久以前的同名旧包（正常文件名含版本，理论唯一）
      $age = (Get-Date) - (Get-Item $exePath).LastWriteTime
      if ($age.TotalHours -gt 12) { Write-Warning "安装包构建于 $([int]$age.TotalHours) 小时前，确认是本次版本产物" }
    }
    Ok $exeName
  }

  # ── 6. git commit / tag / push ─────────────────────────────────────────────
  Step "Git 提交 / 打 tag / 推送"
  # bump 后允许改动的白名单；其余文件一律拒绝（防止误带 WIP）
  $allowed = @(
    'Cargo.toml', 'Cargo.lock', 'CHANGELOG.md', 'README.md',
    'gui/package.json', 'gui/src-tauri/tauri.conf.json'
  )
  $changed = @(git status --porcelain)
  $unexpected = $changed | Where-Object {
    $f = ($_ -replace '^...', '').Trim('"')
    $isAllowed = $false
    foreach ($a in $allowed) { if ($f -eq $a -or $f.StartsWith($a + ' ')) { $isAllowed = $true; break } }
    -not $isAllowed
  }
  if ($unexpected) { Die "bump 后出现白名单外改动，拒绝提交：`n$($unexpected -join "`n")`n请人工确认后处理" }
  foreach ($a in $allowed) { git add -- $a 2>$null | Out-Null }
  $msg = "release: v$Version"
  if ($Note) { $msg += " - $Note" }
  Inv-Git commit -m $msg | Out-Null
  Inv-Git tag "v$Version" | Out-Null
  # 免交互推送（与 push-gitee.py 同口径）：本机 GCM / helper-selector 在非交互
  # 环境下对 gitee.com 无凭据命中且**无限期挂起**（实测裸 push 卡死被强杀）。
  # 清空 helper 列表 + extraHeader 携带 PAT（仅存在于进程命令行，不落 .git/config）。
  $pushToken = (Get-Content $tokenFile -Raw).Trim()
  $pushAuth = "Authorization: Basic " + [Convert]::ToBase64String(
    [Text.Encoding]::ASCII.GetBytes("${owner}:$pushToken"))
  $pushBase = @('-c', 'credential.helper=', "-c", "http.extraHeader=$pushAuth",
                '-c', 'core.askPass=')
  $prevEapPush = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  try {
    & git @pushBase push origin $Branch 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Die "git push $Branch 失败（免交互推送）" }
    & git @pushBase push origin "v$Version" 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Die "git push tag v$Version 失败（免交互推送）" }
  } finally { $ErrorActionPreference = $prevEapPush }
  Ok "master 与 tag v$Version 已推送"
}

# ── 7. Gitee Release（curl.exe + UTF-8 临时文件穿透 ADAS，中文正文可靠上传）────
if (-not $SkipUpload) {
  Step "Gitee Release（创建/更新 + 附件幂等覆盖）"
  if (-not (Test-Path $tokenFile)) { Die "缺少 token 文件 $tokenFile" }
  $token = (Get-Content $tokenFile -Raw).Trim()

  Add-Type -AssemblyName System.Net.Http
  $ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36"
  $utf8 = New-Object System.Text.UTF8Encoding($false)
  $api = "https://gitee.com/api/v5/repos/$owner/$repo/releases"

  function New-HttpClient {
    $c = New-Object System.Net.Http.HttpClient
    $c.DefaultRequestHeaders.TryAddWithoutValidation("Authorization", "token $token") | Out-Null
    $c.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", $ua) | Out-Null
    $c.DefaultRequestHeaders.TryAddWithoutValidation("Accept", "application/json") | Out-Null
    return $c
  }
  # JSON 写操作双保险（460 实证）：
  #  ① 中文等非 ASCII 一律转义为 \uXXXX 纯 ASCII —— ADAS/网关偶发以 GBK 转发 body，
  #     会把 UTF-8 中文字节损坏成 Gitee MySQL "Incorrect string value"（400）；
  #     纯 ASCII JSON 经任何编码路径都无损，服务端 JSON 解析后还原原文（已实测）。
  #  ② curl.exe 优先、.NET HttpClient 兜底 —— 网关策略在两通道间摇摆（414 拦 dotnet、
  #     460 拦 curl），双引擎任一成功即可。
  function ConvertTo-AsciiJson {
    param([hashtable]$Payload)
    $j = $Payload | ConvertTo-Json -Depth 8
    $sb = New-Object System.Text.StringBuilder
    foreach ($ch in $j.ToCharArray()) {
      $code = [int]$ch
      if ($code -gt 127) { [void]$sb.Append(('\u{0:x4}' -f $code)) } else { [void]$sb.Append($ch) }
    }
    $sb.ToString()
  }
  function Send-Json {
    param([string]$Method, [string]$Uri, [hashtable]$Payload, [int]$MaxAttempt = 2)
    $tmp = [System.IO.Path]::GetTempFileName()
    $body = ""; $code = 0
    try {
      $json = ConvertTo-AsciiJson $Payload
      [System.IO.File]::WriteAllText($tmp, $json, (New-Object System.Text.UTF8Encoding($false)))
      # ── 引擎 1：curl.exe（带中文 body 的常规可靠通道）──
      for ($i = 1; $i -le $MaxAttempt; $i++) {
        $out = & curl.exe -sS -o - -w "`n`nHTTPCODE:%{http_code}" -X $Method `
          -H "Authorization: token $token" `
          -H "User-Agent: $ua" `
          -H "Accept: application/json" `
          -H "Content-Type: application/json" `
          --data-binary "@$tmp" "$Uri"
        if ($out -is [array]) { $out = $out -join "`n" }
        $outStr = [string]$out
        $m = [regex]::Match($outStr, "HTTPCODE:(\d+)$")
        $code = if ($m.Success) { [int]$m.Groups[1].Value } else { 0 }
        $body = $outStr -replace "`r?`n`r?`n?HTTPCODE:\d+$", ""
        if ($code -ge 200 -and $code -lt 300) { return @{ Ok = $true; Body = $body; Engine = "curl" } }
        Write-Warning "  [curl] 尝试 $i/$MaxAttempt $Method HTTP $code"
        if ($i -lt $MaxAttempt) { Start-Sleep -Seconds 2 }
      }

      # ── 引擎 2：.NET HttpClient 兜底（curl 被网关整拦时，414 实证可通）──
      Write-Warning "  curl 通道全部失败，切换 .NET HttpClient 重试…"
      $c = New-HttpClient
      try {
        for ($i = 1; $i -le $MaxAttempt; $i++) {
          $req = New-Object System.Net.Http.HttpRequestMessage(
            [System.Net.Http.HttpMethod]::new($Method), [Uri]$Uri)
          $req.Content = New-Object System.Net.Http.StringContent($json, $utf8, "application/json")
          $resp = $c.SendAsync($req).GetAwaiter().GetResult()
          $body = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
          $code = [int]$resp.StatusCode
          if ($resp.IsSuccessStatusCode) { return @{ Ok = $true; Body = $body; Engine = "dotnet" } }
          Write-Warning "  [dotnet] 尝试 $i/$MaxAttempt $Method HTTP $code"
          if ($i -lt $MaxAttempt) { Start-Sleep -Seconds 2 }
        }
      } finally { $c.Dispose() }
      return @{ Ok = $false; Body = $body; Status = $code }
    } finally {
      try { [System.IO.File]::Delete($tmp) } catch { }
    }
  }
  function Get-Release {
    $c = New-HttpClient
    try {
      $r = $c.GetAsync("$api/tags/v$Version").GetAwaiter().GetResult()
      $j = $r.Content.ReadAsStringAsync().GetAwaiter().GetResult()
      if ($j -and $j.Trim() -ne "null") { return $j | ConvertFrom-Json }
    } finally { $c.Dispose() }
    return $null
  }
  function Upload-Asset {
    param([string]$Path, [string]$Name)
    $c = New-HttpClient; $fs = $null
    try {
      $fs = [System.IO.File]::OpenRead($Path)
      $fc = New-Object System.Net.Http.StreamContent($fs)
      $fc.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse("application/octet-stream")
      $mp = New-Object System.Net.Http.MultipartFormDataContent
      $mp.Add($fc, "file", $Name)
      $url = "$api/$rid/attach_files?access_token=$token"
      $resp = $c.PostAsync([Uri]$url, $mp).GetAwaiter().GetResult()
      $b = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
      if (-not $resp.IsSuccessStatusCode) { Die "上传 $Name 失败 HTTP $([int]$resp.StatusCode): $b" }
      Ok "已上传 $Name ($([math]::Round((Get-Item $Path).Length/1MB,2)) MB)"
    } finally { if ($fs) { $fs.Dispose() }; $c.Dispose() }
  }

  # release body：CHANGELOG 该版本段（读到下一个 ## 或文件尾）
  $bodyMatch = [regex]::Match(
    $changelog,
    # R-FIX-2026-10-12：前瞻改为 (?m)^## —— 旧式 ^\n## 在 CRLF 文件上永远不匹配
    # （行首后跟的是 \r 而非 \n），导致退化为 \z 抓取整个 CHANGELOG（40 万字符），
    # PATCH 时被 Gitee MySQL "Data too long for column 'description'" 拒绝，
    # release 页面正文只剩 ASCII 兜底。
    "(?ms)^##\s*\[(?:CLI/GUI\s+)?$([regex]::Escape($Version))\].*?(?=(?m)^##\s*\[|\z)"
  )
  $releaseBody = if ($bodyMatch.Success) { $bodyMatch.Value.TrimEnd() } else { "SinoCode v$Version" }

  $release = Get-Release
  if ($release -and $release.id) {
    Write-Host "release 已存在 id=$($release.id)，更新 body"
  } else {
    $payload = @{ tag_name = "v$Version"; name = "SinoCode v$Version"; body = $releaseBody;
                 target_commitish = $Branch; draft = $false; prerelease = $false }
    $r1 = Send-Json -Method Post -Uri $api -Payload $payload
    if (-not $r1.Ok) {
      # 中文 body 被 ADAS 拦截时：最小 ASCII body 创建后再 PATCH
      Write-Warning "完整 body 创建失败，尝试最小 ASCII body 兜底"
      $minimal = @{ tag_name = "v$Version"; name = "SinoCode v$Version"; body = "SinoCode v$Version";
                     target_commitish = $Branch; draft = $false; prerelease = $false }
      $r1 = Send-Json -Method Post -Uri $api -Payload $minimal
      if (-not $r1.Ok) { Die "创建 release 失败：$($r1.Body)" }
    }
    Start-Sleep -Seconds 2
    $release = Get-Release
    if (-not $release -or -not $release.id) { Die "创建后复查 release 仍为空（Gitee 偶发幽灵，可直接重跑本脚本 -UploadOnly）" }
  }
  $rid = [string]$release.id

  $patch = Send-Json -Method Patch -Uri "$api/$rid" -Payload @{
    tag_name = "v$Version"; name = "SinoCode v$Version"; body = $releaseBody;
    target_commitish = $Branch; draft = $false; prerelease = $false
  }
  if ($patch.Ok) { Ok "release body 已同步 CHANGELOG" } else { Write-Warning "PATCH body 失败（不阻断上传）：$($patch.Body)" }

  # 幂等：同名旧附件先删
  $release = Get-Release
  $assets = @($zipName)
  if (-not $SkipNsis) { $assets += $exeName }
  foreach ($n in $assets) {
    $old = $release.assets | Where-Object { $_.name -eq $n }
    if ($old) {
      $c = New-HttpClient
      try { $c.DeleteAsync("$api/$rid/attach_files/$($old.id)").GetAwaiter().GetResult() | Out-Null } finally { $c.Dispose() }
      Write-Host "  已删旧同名附件 $n (id=$($old.id))"
    }
  }
  Upload-Asset -Path $zipPath -Name $zipName
  if (-not $SkipNsis) { Upload-Asset -Path $exePath -Name $exeName }

  # 上传后复核
  Start-Sleep -Seconds 2
  $verify = Get-Release
  foreach ($n in $assets) {
    if (-not ($verify.assets | Where-Object { $_.name -eq $n })) { Die "上传后复核缺少附件：$n（请 -UploadOnly 重跑）" }
  }
  $releaseUrl = "https://gitee.com/$owner/$repo/releases/tag/v$Version"
}

# ── 8. 汇总 ──────────────────────────────────────────────────────────────────
$sw.Stop()
Write-Host "`n========== v$Version 发布完成（$([int]$sw.Elapsed.TotalMinutes) 分钟）==========" -ForegroundColor Green
Write-Host "CLI zip : $zipPath"
if (-not $SkipNsis) { Write-Host "NSIS    : $exePath" }
if (-not $SkipUpload) { Write-Host "Release : $releaseUrl" }
Write-Host "Git     : tag v$Version → origin/$Branch"
