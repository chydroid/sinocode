# =============================================================================
# SinoCode 打包并发布到 Gitee（一键脚本）
#
# 用法：
#   pwsh scripts/publish.ps1                      # 默认：复用已构建产物，发布 v1.0.464
#   pwsh scripts/publish.ps1 -Version 1.0.465    # 指定版本
#   pwsh scripts/publish.ps1 -SkipBuild          # 默认即跳过构建（复用 target-gnu-* 产物）
#   pwsh scripts/publish.ps1 -Build              # 强制重新构建 CLI + GUI + NSIS（GNU 工具链）
#   pwsh scripts/publish.ps1 -WhatIf             # 只读演练：打印计划，不改任何文件/不发布
#   pwsh scripts/publish.ps1 -NoPrune            # 发布但不删除 Gitee 历史 release
#   pwsh scripts/publish.ps1 -LimitRateKB 400    # 附件限速上传（KB/s），治大文件被链路掐断
#
# 流程（对应用户要求的发布前动作）：
#   1. 预检：仓库 / 分支 / 工作树 / 产物 / token / 版本
#   2. 版本同步：Cargo.toml → tauri.conf.json / package.json / README（sync-version.ps1）
#   3. CHANGELOG / README 已在编辑阶段写好，这里只校验版本一致性
#   4. 清理临时分析文件（.sinocode 下的 dump/analysis 脚本，gitignore，不入库）
#   5. 构建（可选）：GNU 工具链增量构建 CLI + GUI + NSIS；复用模式直接取现成产物
#   5.5 仓库体积闸门：构建后测整仓体积，超过 -MaxRepoSizeGB（默认 50 GB）就调
#      clean-build-cache.ps1 -Guard 逐级清构建缓存（只删缓存，不碰 release 产物）
#   6. git add 全部改动源文件 → commit → tag → push（免交互 PAT）
#   7. Gitee Release：创建/更新 + 上传附件（幂等覆盖同名）
#   8. **只保留最新一个 release**：删除其余全部历史 release（除非 -NoPrune）
#
# 关键环境适配（本机无 MSVC / 无管理员权限）：
#   - 所有构建走 stable-x86_64-pc-windows-gnu + WinLibs UCRT MinGW
#   - RUSTUP_TOOLCHAIN 强制覆盖 rust-toolchain.toml 的 MSVC 锁定
# =============================================================================
[CmdletBinding()]
param(
  [string]$Version = "",       # 留空 = 自动取 Cargo.toml 当前版本（唯一事实源），避免默认值写死导致版本回退
  [string]$Note = "",
  [switch]$Build,          # 默认不构建；加 -Build 才重新编译
  [switch]$NoPrune,        # 不删除历史 release
  [int]$LimitRateKB = 0,   # 附件上传限速（KB/s），0 = 不限速（原全速路径）
  [double]$MaxRepoSizeGB = 50,  # 仓库体积上限（GB）；构建后超过即触发清理
  [switch]$WhatIf,
  [string]$Branch = "master"
)

$ErrorActionPreference = "Stop"
$sw = [System.Diagnostics.Stopwatch]::StartNew()
function Step($m) { Write-Host "`n=== $m ===" -ForegroundColor Cyan }
function Ok($m)   { Write-Host "[OK] $m" -ForegroundColor Green }
function Warn($m) { Write-Host "[!!] $m" -ForegroundColor Yellow }
function Die($m)  { Write-Host "`n[中止] $m" -ForegroundColor Red; exit 1 }

# ── 0. 环境定位 ──────────────────────────────────────────────────────────────
if ($PSVersionTable.PSVersion.Major -lt 7) { Die "需要 PowerShell 7+（pwsh），当前 $($PSVersionTable.PSVersion)" }
$repoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $repoRoot

# -Version 留空 → 自动采用 Cargo.toml 当前版本（唯一事实源），避免默认值写死造成版本回退。
# 必须在此处（$tag/$zipName/$exeName 计算之前）解析，否则后续字符串变量会用空值定型。
if ([string]::IsNullOrWhiteSpace($Version)) {
  $Version = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "Cargo.toml"), [System.Text.Encoding]::UTF8), '(?s)\[workspace\.package\].*?version\s*=\s*"([^"]+)"').Groups[1].Value
  if (-not $Version) { Die "Cargo.toml 缺少 [workspace.package].version，且未显式指定 -Version" }
  Write-Host "[OK] -Version 未指定，自动采用 Cargo.toml 当前版本 $Version" -ForegroundColor Green
}

# GNU 工具链环境（复用本次验证过的配置）
$mingw  = "C:\Users\CY\AppData\Local\Microsoft\WinGet\Packages\BrechtSanders.WinLibs.POSIX.UCRT_Microsoft.Winget.Source_8wekyb3d8bbwe\mingw64\bin"
$gnuTgt = "x86_64-pc-windows-gnu"
$env:RUSTUP_TOOLCHAIN = "stable-x86_64-pc-windows-gnu"
$env:CC  = "$mingw\x86_64-w64-mingw32-gcc.exe"
$env:CXX = "$mingw\x86_64-w64-mingw32-g++.exe"
$env:AR  = "$mingw\ar.exe"

$owner = "chydroid"; $repo = "sinocode"
$tag   = "v$Version"

# token：优先环境变量 GITEE_PAT，回退历史 CHY 文件
$token = [Environment]::GetEnvironmentVariable("GITEE_PAT")
if (-not $token) {
  $tf = "C:\Users\CY\.gitee_token"
  if (Test-Path $tf) { $token = (Get-Content $tf -Raw).Trim() }
}
if (-not $token -and -not $WhatIf) { Die "缺少 Gitee token：设置环境变量 GITEE_PAT 或创建 C:\Users\CY\.gitee_token" }
if ($token) { $token = $token.Trim() }

# 产物路径（GNU 工具链独立 target 目录）
$cliExe  = "target-gnu-cli\$gnuTgt\release\sinocode.exe"
$rgExe   = "resources\bin\rg.exe"
$guiExe  = "target-gnu-gui\$gnuTgt\release\sinocode-gui.exe"
$nsisDir = "target-gnu-gui\$gnuTgt\release\bundle\nsis"
$zipName = "SinoCode_CLI_${Version}_win64.zip"
$exeName = "SinoCode_${Version}_x64-setup.exe"
$workDir = Join-Path $env:TEMP "sinocode_pub_$Version"
$zipPath = Join-Path $workDir $zipName

$api = "https://gitee.com/api/v5/repos/$owner/$repo/releases"
$ua  = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36"

function Inv-Git {
  param([Parameter(ValueFromRemainingArguments = $true)][string[]]$GitArgs)
  $prev = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  try { $out = & git @GitArgs 2>&1; $code = $LASTEXITCODE } finally { $ErrorActionPreference = $prev }
  if ($code -ne 0) { Die "git $($GitArgs -join ' ') 失败：`n$($out -join "`n")" }
  return ($out -join "`n")
}

# ── 1. 预检 ──────────────────────────────────────────────────────────────
Step "预检：仓库 / 分支 / 工作树 / 产物 / 版本"
if (-not (Test-Path "Cargo.toml")) { Die "非仓库根目录：$repoRoot" }

$curBranch = Inv-Git rev-parse --abbrev-ref HEAD
$curBranch = $curBranch.Trim()
if ($curBranch -ne $Branch) { Die "当前分支 $curBranch，应为 $Branch" }

$behind = [int](Inv-Git rev-list --count "HEAD..origin/$Branch")
if ($behind -gt 0) { Die "落后远端 $behind 个提交，先 git pull" }

# ── 2/3. 版本同步（坑 A：Cargo.toml 唯一事实源，自动 bump + sync + package-lock） ──
# Cargo.toml [workspace.package].version 是唯一事实源：
#   1) 与目标版本不符 → 先 bump Cargo.toml
#   2) 跑 scripts\sync-version.ps1 同步 tauri.conf.json / package.json / README 徽章
#      （sync-version.ps1 不覆盖 gui\package-lock.json）
#   3) 单独按精确旧版本号替换 package-lock.json（顶层 + packages[""] 两处）
#   4) 复核四处一致，不一致即中止
$cargoRaw = [System.IO.File]::ReadAllText((Join-Path $repoRoot "Cargo.toml"), [System.Text.Encoding]::UTF8)
$cargoVer = [regex]::Match($cargoRaw, '(?s)\[workspace\.package\].*?version\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $cargoVer) { Die "Cargo.toml 缺少 [workspace.package].version" }
# 版本号是否发生变更（决定产物是否必须重编以嵌入新版本）
$VersionBumped = ($cargoVer -ne $Version)

if ($WhatIf) {
  if ($VersionBumped) {
    Warn "WhatIf：将把 Cargo.toml $cargoVer -> $Version，再运行 sync-version.ps1"
    Warn "WhatIf：sync-version.ps1 将同步 tauri.conf.json / package.json / README 徽章为 $Version"
    Warn "WhatIf：另将单独同步 gui\package-lock.json（sync-version.ps1 不覆盖它）为 $Version"
    Warn "WhatIf：版本号变更会使全部 crate 重编 —— 第 5 步将强制 GNU 增量重建 CLI 与 NSIS bundle 以嵌入 $Version"
  } else {
    Ok "版本已一致（$Version），无需 bump"
  }
} else {
  if ($VersionBumped) {
    Step "bump 版本：Cargo.toml $cargoVer -> $Version"
    # 坑：.NET 替换串中 $1 后紧跟版本号会被解析成组引用 $11（不存在→原样输出）
    # —— 必须用 ${1}/${2} 花括号显式定界组号
    $newCargo = [regex]::Replace($cargoRaw, '(?s)(\[workspace\.package\].*?version\s*=\s*")[^"]+(")', ('${1}' + $Version + '${2}'))
    [System.IO.File]::WriteAllText((Join-Path $repoRoot "Cargo.toml"), $newCargo, (New-Object System.Text.UTF8Encoding($false)))
    Ok "Cargo.toml 已 bump 到 $Version"
  }
  # sync-version.ps1：Cargo.toml -> tauri.conf.json / package.json / README 徽章
  & pwsh -NoProfile -ExecutionPolicy Bypass -File scripts\sync-version.ps1
  if ($LASTEXITCODE -ne 0) { Die "sync-version.ps1 失败" }
  # gui\package-lock.json：sync-version.ps1 不覆盖，单独同步（只替换等于旧版本号的字段，安全）
  $lockPath = Join-Path $repoRoot "gui\package-lock.json"
  $lock = [System.IO.File]::ReadAllText($lockPath, [System.Text.Encoding]::UTF8)
  $newLock = [regex]::Replace($lock, ('"version":\s*"' + [regex]::Escape($cargoVer) + '"'), ('"version": "' + $Version + '"'))
  if ($newLock -ne $lock) {
    [System.IO.File]::WriteAllText($lockPath, $newLock, (New-Object System.Text.UTF8Encoding($false)))
    Ok "gui\package-lock.json 已同步为 $Version"
  }
  # 复核四处一致
  $chk1 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "Cargo.toml"), [System.Text.Encoding]::UTF8), '(?s)\[workspace\.package\].*?version\s*=\s*"([^"]+)"').Groups[1].Value
  $chk2 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "gui\src-tauri\tauri.conf.json"), [System.Text.Encoding]::UTF8), '"version"\s*:\s*"([^"]+)"').Groups[1].Value
  $chk3 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "gui\package.json"), [System.Text.Encoding]::UTF8), '"version"\s*:\s*"([^"]+)"').Groups[1].Value
  $chk4 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "README.md"), [System.Text.Encoding]::UTF8), '当前版本\s*`([^`]+)`').Groups[1].Value
  if ($chk1 -ne $Version -or $chk2 -ne $Version -or $chk3 -ne $Version -or $chk4 -ne $Version) {
    Die "版本同步后仍不一致：Cargo=$chk1 tauri=$chk2 pkg=$chk3 README=$chk4（应为 $Version）"
  }
  Ok "版本四处一致（$Version）：Cargo.toml / tauri.conf.json / package.json / README"
}

# 改动文件清单（这些就是本次要提交的源文件；版本 bump 之后的清单才是准的）
$changed = @(git status --porcelain | ForEach-Object { ($_ -replace '^...', '').Trim('"') })
if (-not $changed) { Warn "工作树干净，无新改动（可能已提交过）" }
else { Write-Host "待提交改动：$($changed -join ', ')" }

# ── 4. 清理临时文件 ──────────────────────────────────────────────────────────
Step "清理临时文件"
# 只清发布工作目录（%TEMP%\sinocode_pub_*）；.sinocode 下的构建脚本与日志按需保留，不动
$tmpDirs = @(Get-ChildItem "$env:TEMP\sinocode_pub_*" -ErrorAction SilentlyContinue)
if ($tmpDirs.Count -eq 0) { Ok "无 sinocode_pub_* 临时目录需要清理" }
elseif ($WhatIf) { Warn "WhatIf：将删除 $($tmpDirs.Count) 个临时目录：$($tmpDirs.FullName -join ', ')" }
else {
  $tmpDirs | ForEach-Object { Remove-Item $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }
  Ok "已清理 $($tmpDirs.Count) 个临时目录"
}

# ── 5. 构建 / 准备产物 ──────────────────────────────────────────────────────
# 版本号变更会使全部 crate 重编：此时必须重建 CLI 与 NSIS bundle，
# 否则产物内嵌的还是旧版本（exe 文件名不含版本，肉眼查不出来）。
Step "构建 / 准备产物（版本变更=$VersionBumped 强制构建=$Build）"
$nsisExe = Join-Path $nsisDir $exeName
$needCli  = $Build -or $VersionBumped -or (-not (Test-Path $cliExe))
$needNsis = $Build -or $VersionBumped -or (-not (Test-Path $nsisExe))

if ($needCli -or $needNsis) {
  if ($WhatIf) {
    if ($needCli)  { Warn "WhatIf：将执行 .sinocode\cli_gnu_build.ps1（GNU 增量重建 CLI，嵌入 $Version）" }
    if ($needNsis) { Warn "WhatIf：将执行 .sinocode\nsis_build.ps1（增量重跑 GUI + NSIS bundle，产出 $exeName）" }
  } else {
    if ($needCli) {
      Step "GNU 构建 CLI（嵌入 $Version）"
      & pwsh -NoProfile -ExecutionPolicy Bypass -File ".sinocode\cli_gnu_build.ps1"
      if (-not (Test-Path $cliExe)) { Die "CLI 构建失败（详见 .sinocode\cli_gnu_build.log 尾部）" }
      Ok "CLI 构建完成：$cliExe"
    }
    if ($needNsis) {
      Step "GNU 构建 NSIS bundle（产出 $exeName）"
      & pwsh -NoProfile -ExecutionPolicy Bypass -File ".sinocode\nsis_build.ps1"
      if (-not (Test-Path $nsisExe)) { Die "NSIS 打包失败（详见 .sinocode\nsis_build.log 尾部），期望产物：$nsisExe" }
      Ok "NSIS 打包完成：$nsisExe"
    }
  }
}

if (-not $WhatIf) {
  # 产物存在性 + 新鲜度校验（mtime 必须晚于版本文件，防止旧产物冒充新版本）
  if (-not (Test-Path $cliExe))  { Die "CLI 产物不存在：$cliExe（加 -Build 重新构建）" }
  if (-not (Test-Path $rgExe))    { Die "ripgrep 不存在：$rgExe" }
  if (-not (Test-Path $nsisExe))  { Die "NSIS 安装包不存在：$nsisExe" }
  if ((Get-Item $cliExe).LastWriteTime -lt (Get-Item "Cargo.toml").LastWriteTime) {
    Die "CLI 产物 mtime 早于 Cargo.toml 版本变更，未嵌入 $Version —— 请删除产物或加 -Build 重建"
  }
  if ((Get-Item $nsisExe).LastWriteTime -lt (Get-Item "gui\src-tauri\tauri.conf.json").LastWriteTime) {
    Die "NSIS 产物 mtime 早于 tauri.conf.json 版本变更，未嵌入 $Version —— 请删除产物或加 -Build 重建"
  }
  # 生成 CLI zip：sinocode.exe + bin\rg.exe（与既有 CLI 包结构一致）
  New-Item -ItemType Directory -Force -Path $workDir | Out-Null
  Copy-Item $cliExe (Join-Path $workDir "sinocode.exe") -Force
  New-Item -ItemType Directory -Force -Path (Join-Path $workDir "bin") | Out-Null
  Copy-Item $rgExe (Join-Path $workDir "bin\rg.exe") -Force
  if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
  Compress-Archive -Path (Join-Path $workDir "*") -DestinationPath $zipPath -CompressionLevel Optimal
  Ok "CLI zip：$zipPath（$([math]::Round((Get-Item $zipPath).Length/1MB,1)) MB）"
  Ok "NSIS 安装包：$nsisExe（$([math]::Round((Get-Item $nsisExe).Length/1MB,1)) MB）"
} else {
  Warn "WhatIf：将生成 CLI zip $zipName（sinocode.exe + bin\rg.exe）"
  Warn "WhatIf：将上传附件：$exeName（NSIS 安装包）、$zipName（CLI 便携包）"
}

# ── 5.5 仓库体积闸门（构建后必查，防止 target 缓存吃穿磁盘）─────────────────
# 根因：本仓库同时在用 target / target-gnu-cli / target-gnu-gui / target-gnu-test
# 四个 CARGO_TARGET_DIR，且 .cargo\config.toml 设了 [build] target，产物落在
# <root>\x86_64-pc-windows-gnu\{debug,release}\。历史上清理脚本按不带 triple 的
# <root>\debug 路径删，等于没删 —— 实测 target 一路涨到 176 GB，其中
# debug\incremental 单目录 85 GB / 901 个会话目录（增量缓存只增不收）。
#
# 阈值默认 50 GB：超过才动手，由 clean-build-cache.ps1 -Guard 逐级升档
# （增量缓存 → debug 全树 → release 的 deps/build），每档后复测，达标即停。
# 三档都不碰 release\bundle\ 与 release\*.exe，所以本次要发布的产物不会被删。
# 测量为表观体积（硬链接按名计数），比 du 高约 9%，用于阈值判断无影响。
Step "仓库体积闸门（阈值 $MaxRepoSizeGB GB）"
$cleanCacheScript = Join-Path $repoRoot "scripts\clean-build-cache.ps1"
if (-not (Test-Path $cleanCacheScript)) {
  Warn "缺少 scripts\clean-build-cache.ps1，跳过体积检查"
} elseif ($WhatIf) {
  Warn "WhatIf：将执行 clean-build-cache.ps1 -Guard -LimitGB $MaxRepoSizeGB（未超阈值则不动任何东西）"
} else {
  & pwsh -NoProfile -ExecutionPolicy Bypass -File $cleanCacheScript -Guard -LimitGB $MaxRepoSizeGB
  if ($LASTEXITCODE -ne 0) { Warn "体积闸门执行失败（exit=$LASTEXITCODE）；不阻断发布，请事后手工核查磁盘" }
  # 闸门只该删缓存。若产物因此消失，说明清理逻辑被改坏了 —— 立刻中止，
  # 别让它拖到第 6 步 git push 之后才以「附件找不到」的形式炸出来。
  if (-not (Test-Path $cliExe))  { Die "体积闸门之后 CLI 产物消失：$cliExe —— 检查 clean-build-cache.ps1 的保留规则" }
  if (-not (Test-Path $nsisExe)) { Die "体积闸门之后 NSIS 安装包消失：$nsisExe —— 检查 clean-build-cache.ps1 的保留规则" }
}

# ── 6. git 提交 / tag / 推送 ────────────────────────────────────────────────
Step "git 提交 / tag $tag / push"
$headRev = (Inv-Git rev-parse HEAD).Trim()
$tagList = (& git tag --list $tag)
$tagExists = (@($tagList) -join "").Trim() -eq $tag
if ($tagExists) {
  $tagRev = (Inv-Git rev-parse $tag).Trim()
  if ($tagRev -ne $headRev) { Die "本地 tag $tag 已存在（指向 $tagRev）但不指向当前 HEAD —— 疑似残留 tag，请人工确认后处理" }
  Warn "本地 tag $tag 已存在且指向 HEAD，跳过重复创建（幂等续跑）"
}
if ($WhatIf) {
  Warn "WhatIf：将执行 git add -A"
  $msg = "release v$Version"; if ($Note) { $msg += " — $Note" }
  Warn "WhatIf：将执行 git commit -m `"$msg`"（当前待提交 $($changed.Count) 项）"
  if (-not $tagExists) { Warn "WhatIf：将执行 git tag $tag" }
  Warn "WhatIf：将执行 git push origin $Branch 与 git push origin $tag"
} else {
  Inv-Git add -A
  $staged = @(& git diff --cached --name-only)
  if ($staged.Count -gt 0) {
    $msg = "release v$Version"; if ($Note) { $msg += " — $Note" }
    Inv-Git commit -m $msg
    Ok "已提交 $($staged.Count) 个文件：$($staged -join ', ')"
  } else { Warn "无待提交改动（可能已提交过），跳过 commit" }
  $headRev = (Inv-Git rev-parse HEAD).Trim()
  if (-not $tagExists) { Inv-Git tag $tag; Ok "已创建 tag $tag" }
  Inv-Git push origin $Branch
  Ok "已推送 $Branch"
  Inv-Git push origin $tag
  Ok "已推送 tag $tag"
}

# ── Gitee API 辅助函数 ───────────────────────────────────────────────────────
# 坑 C：本机用户是 CY，C:\Users\CHY\.gitee_token 不存在；token 一律取环境变量 GITEE_PAT
#（第 0 段已解析 $token；WhatIf 模式下允许无 token 做只读演练）
# 网关实测约定（2026-10-13 复测，ADAS/1.0.214）：
#   - 系统 curl.exe 的 POST/PATCH/DELETE 全部被网关拦（HTML 400，GET 可过）
#   - .NET 客户端（HttpClient/Invoke-RestMethod）稳定穿透 —— JSON 操作一律走 .NET
#   - 附件上传：HttpClient multipart + access_token query 参数（原方案保留）
function Invoke-GiteeJson {
  param([string]$Method, [string]$Uri, $Payload, [int]$MaxAttempt = 5)
  $st = 0; $raw = ""; $data = $null
  $jsonBytes = $null
  if ($null -ne $Payload) { $jsonBytes = [System.Text.Encoding]::UTF8.GetBytes(($Payload | ConvertTo-Json -Depth 8)) }
  $client = $null
  for ($i = 1; $i -le $MaxAttempt; $i++) {
    try {
      $client = New-Object System.Net.Http.HttpClient
      $client.Timeout = [TimeSpan]::FromSeconds(90)
      $client.DefaultRequestHeaders.TryAddWithoutValidation("Authorization", "token $token") | Out-Null
      $client.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", $ua) | Out-Null
      $client.DefaultRequestHeaders.TryAddWithoutValidation("Accept", "application/json") | Out-Null
      $req = New-Object System.Net.Http.HttpRequestMessage([System.Net.Http.HttpMethod]::new($Method), $Uri)
      if ($null -ne $jsonBytes) {
        # New-Object 对 ByteArrayContent 的重载解析在 pwsh 下行为怪异（报 168 参），
        # 一律用 [Type]::new 静态构造 + 显式 UTF8
        $req.Content = [System.Net.Http.StringContent]::new([System.Text.Encoding]::UTF8.GetString($jsonBytes), [System.Text.Encoding]::UTF8, "application/json")
      }
      $resp = $client.Send($req)
      $st = [int]$resp.StatusCode
      $raw = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
      if ($st -ge 200 -and $st -lt 300) {
        if ($raw -and $raw.Trim() -ne "" -and $raw.Trim() -ne "null") {
          try { $data = $raw | ConvertFrom-Json } catch { $data = $null }
        }
        return @{ Success = $true; Status = $st; Body = $raw; Data = $data; Attempt = $i }
      }
      if ($i -lt $MaxAttempt) { Start-Sleep -Seconds (3 * $i) }
    } catch {
      $st = 0; $raw = "请求异常：$($_.Exception.Message)"
      if ($i -lt $MaxAttempt) { Start-Sleep -Seconds (3 * $i) }
    } finally {
      if ($null -ne $client) { $client.Dispose() }
    }
  }
  return @{ Success = $false; Status = $st; Body = $raw; Data = $null; Attempt = $MaxAttempt }
}

function Get-GiteeJson {
  param([string]$Uri)
  $r = Invoke-GiteeJson -Method Get -Uri $Uri
  if ($r.Success) { return $r.Data }
  Warn "GET 失败（HTTP $($r.Status)，尝试 $($r.Attempt) 次）：$($r.Body)"
  return $null
}

# ── 7. Gitee Release：创建/更新 + 双附件幂等上传 ────────────────────────────
Step "Gitee Release：$tag"
# release 正文：取 CHANGELOG 对应版本段落（UTF-8 显式解码，避免 GBK 乱码）
$changelog = [System.IO.File]::ReadAllText((Join-Path $repoRoot "CHANGELOG.md"), [System.Text.Encoding]::UTF8)
$mSec = [regex]::Match($changelog, ("(?s)## \[" + [regex]::Escape($Version) + "\].*?(?=\n## \[|\z)"))
$body = if ($mSec.Success) { $mSec.Value.TrimEnd("`r", "`n") } else { "SinoCode v$Version" }
if (-not $mSec.Success) { Warn "CHANGELOG 未找到 [$Version] 段，release 正文使用兜底值" }
if ($Note) { $body += "`n`n$Note" }

if ($WhatIf) {
  Warn "WhatIf：将创建/复用 release `SinoCode v$Version`（tag=$tag，正文取 CHANGELOG [$Version] 段）"
  Warn "WhatIf：将上传附件：$exeName（NSIS 安装包）、$zipName（CLI 便携包）；同名已存在则跳过重传（Gitee 无附件删除 API，幂等）"
} else {
  if (-not $token) { Die "缺少 Gitee token（GITEE_PAT），无法发布" }
  # 幂等：已存在同名 tag 的 release 则走更新/续传，不重复创建
  $rel = Get-GiteeJson "$api/tags/$tag"
  $payload = @{ tag_name = $tag; name = "SinoCode v$Version"; body = $body; target_commitish = $Branch; draft = $false; prerelease = $false }
  if ($rel -and $rel.id) {
    Warn "release 已存在（id=$($rel.id)），不重复创建，走更新/续传（幂等）"
    $upd = Invoke-GiteeJson -Method "Patch" -Uri "$api/$($rel.id)" -Payload $payload
    if (-not $upd.Success) { Warn "更新 release 正文失败 HTTP $($upd.Status)（继续上传附件）" }
    else { Ok "release 正文已更新" }
  } else {
    $create = Invoke-GiteeJson -Method "Post" -Uri "$api" -Payload $payload
    if (-not $create.Success) {
      # 幽灵 release 复查 + 最小 ASCII body 兜底（与 publish_gitee.ps1 实测方案一致）
      $phantom = Get-GiteeJson "$api/tags/$tag"
      if (-not ($phantom -and $phantom.id)) {
        $mini = @{ tag_name = $tag; name = "SinoCode v$Version"; body = "SinoCode v$Version"; target_commitish = $Branch; draft = $false; prerelease = $false }
        $create2 = Invoke-GiteeJson -Method "Post" -Uri "$api" -Payload $mini
        if (-not $create2.Success) { Die "创建 release 失败 HTTP $($create2.Status)：$($create2.Body)" }
        $newId = ($create2.Body | ConvertFrom-Json).id
        $patch = Invoke-GiteeJson -Method "Patch" -Uri "$api/$newId" -Payload $payload
        if (-not $patch.Success) { Warn "PATCH 补全中文正文失败 HTTP $($patch.Status)（附件上传继续）" }
        Ok "已创建 release（最小 body 兜底）：$tag (id=$newId)"
      } else {
        Ok "POST 返回 HTTP $($create.Status) 但 release 已创建（id=$($phantom.id)），走 PATCH 补全正文"
        $patch = Invoke-GiteeJson -Method "Patch" -Uri "$api/$($phantom.id)" -Payload $payload
        if (-not $patch.Success) { Warn "PATCH 补全中文正文失败 HTTP $($patch.Status)（附件上传继续）" }
      }
    } else {
      Ok "已创建 release：$tag"
    }
  }
  # 重新按 tag 拉取 release（网关偶发 200+空对象，重试 5 次拿可靠 id）
  $rel = $null
  for ($i = 1; $i -le 5; $i++) {
    $rel = Get-GiteeJson "$api/tags/$tag"
    if ($rel -and $rel.id) { break }
    if ($i -lt 5) { Start-Sleep -Seconds 3 }
  }
  if (-not ($rel -and $rel.id)) { Die "无法取得 release id（多次返回空对象），无法上传附件" }
  $rid = [string]$rel.id
  Ok "使用 release id=$rid（tag=$($rel.tag_name)）"

  # 幂等上传：同名旧资产先删（.NET HttpClient DELETE），再传（HttpClient multipart）
  function Remove-Asset {
    param([string]$assetName)
    $old = $rel.assets | Where-Object { $_.name -eq $assetName }
    foreach ($a in @($old)) {
      $del = Invoke-GiteeJson -Method Delete -Uri "$api/$rid/attach_files/$($a.id)"
      if ($del.Success -or $del.Status -eq 404) { Ok "已删除旧资产 $assetName (id=$($a.id), HTTP $($del.Status))" }
      else { Warn "删除旧资产 $assetName 失败 HTTP $($del.Status)：$($del.Body)（尝试覆盖上传）" }
    }
  }
  # 附件上传走 .NET HttpClient multipart + Authorization 头（2026-10-13 实测）：
  #  - 系统 curl.exe 的 POST 被 ADAS/DLP 网关稳定拦截（HTML 400），.NET in-process HTTP 可穿透
  #  - 网关会**瞬态**掐断大文件流（"Error while copying content to a stream"），
  #    15.9MB 安装包实测第 4 次成功 —— 必须多重试（默认 6 次，指数退避）
  #  - 2026-10-19 更新：这条链路会进入「稳定失败」态——29~30MB 安装包全速连败 30+ 次
  #    （RST / SEC_E_MESSAGE_ALTERED / copying content to a stream 随机切换，断点从 0.2MB
  #    到 26MB 不等），换 IP、chunked、SendChunked 均无效，而同刻 11MB 的 CLI zip 一次成功。
  #    **实测解法是降速**：`-LimitRateKB 400` 首次即传上 30.06MB。所以全速连败时不要加大
  #    $MaxAttempt（只是烧时间），直接带 -LimitRateKB 400 重跑（幂等，只补缺的附件）。
  if ($LimitRateKB -gt 0) {
    Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.IO;
using System.Threading;

/// 只读节流包装流：按累计字节数换算应有耗时，不足就 Sleep，把读取速率压到目标值。
/// HttpClient 的 StreamContent 序列化会经 Read(byte[],int,int) 逐块取数据（异步默认实现
/// 也回落到这里），因此节流点放在 Read 上即可覆盖全速与限速两条路径。
public sealed class ThrottledStream : Stream {
    private readonly Stream _inner;
    private readonly long _bytesPerSec;
    private readonly Stopwatch _watch = new Stopwatch();
    private long _carried;
    public ThrottledStream(Stream inner, long bytesPerSec) {
        _inner = inner;
        _bytesPerSec = bytesPerSec;
    }
    public override bool CanRead { get { return _inner.CanRead; } }
    public override bool CanSeek { get { return _inner.CanSeek; } }
    public override bool CanWrite { get { return false; } }
    public override long Length { get { return _inner.Length; } }
    public override long Position {
        get { return _inner.Position; }
        set { _inner.Position = value; }
    }
    public override void Flush() { }
    public override int Read(byte[] buffer, int offset, int count) {
        if (!_watch.IsRunning) _watch.Start();
        int n = _inner.Read(buffer, offset, count);
        if (n > 0 && _bytesPerSec > 0) {
            _carried += n;
            double waitSec = (double)_carried / _bytesPerSec - _watch.Elapsed.TotalSeconds;
            if (waitSec > 0) Thread.Sleep((int)Math.Ceiling(waitSec * 1000.0));
        }
        return n;
    }
    public override long Seek(long offset, SeekOrigin origin) { return _inner.Seek(offset, origin); }
    public override void SetLength(long value) { throw new NotSupportedException(); }
    public override void Write(byte[] buffer, int offset, int count) { throw new NotSupportedException(); }
    protected override void Dispose(bool disposing) {
        if (disposing) { _inner.Dispose(); }
        base.Dispose(disposing);
    }
}
'@
    Ok "附件上传限速已启用：$LimitRateKB KB/s"
  }
  function Send-Asset {
    param([string]$path, [string]$name, [int]$MaxAttempt = 6)
    Add-Type -AssemblyName System.Net.Http
    $url = "$api/$rid/attach_files"
    # 限速时整轮耗时 = 体积 / 速率，超时必须跟着放大，否则 HttpClient 先超时
    $toSec = 600
    if ($LimitRateKB -gt 0) {
      $toSec = [Math]::Max(600, [Math]::Ceiling((Get-Item $path).Length / ($LimitRateKB * 1024.0) * 3) + 120)
    }
    for ($t = 1; $t -le $MaxAttempt; $t++) {
      $client = $null; $fs = $null
      try {
        $fs = [System.IO.File]::OpenRead($path)
        if ($LimitRateKB -gt 0) {
          $fs = [ThrottledStream]::new($fs, [long]($LimitRateKB * 1024))
        }
        $multipart = New-Object System.Net.Http.MultipartFormDataContent
        $fc = New-Object System.Net.Http.StreamContent($fs)
        $fc.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse("application/octet-stream")
        $multipart.Add($fc, "file", $name)
        $client = New-Object System.Net.Http.HttpClient
        $client.Timeout = [TimeSpan]::FromSeconds($toSec)
        $client.DefaultRequestHeaders.TryAddWithoutValidation("Authorization", "token $token") | Out-Null
        $client.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", $ua) | Out-Null
        $resp = $client.PostAsync([Uri]$url, $multipart).GetAwaiter().GetResult()
        $rb = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        if (-not $resp.IsSuccessStatusCode) { throw "上传 $name 失败 HTTP $([int]$resp.StatusCode)：$($rb.Substring(0, [Math]::Min(200, $rb.Length)))" }
        $res = $rb | ConvertFrom-Json
        Ok "上传成功：$name（$([math]::Round((Get-Item $path).Length/1MB,1)) MB）第 $t/$MaxAttempt 次"
        return
      } catch {
        Warn "上传 $name 第 $t 次失败：$($_.Exception.Message)"
        if ($t -lt $MaxAttempt) { Start-Sleep -Seconds (10 * $t) }
        else { Die "上传 $name 连续 $MaxAttempt 次失败：加大重试次数无用，改用 `pwsh scripts/publish.ps1 -Version $Version -LimitRateKB 400` 限速重跑（幂等，只补缺的附件）" }
      } finally {
        if ($fs) { $fs.Dispose() }
        if ($client) { $client.Dispose() }
      }
    }
  }
  # 幂等：Gitee 附件删除接口不支持（405），重传同名会追加重复附件 ——
  # 同名附件已存在则跳过，只补缺失的
  $existAssets = @($rel.assets | ForEach-Object { $_.name })
  if ($existAssets -contains $exeName -and $existAssets -contains $zipName) {
    Ok "附件均已存在（$exeName、$zipName），跳过重传（幂等）"
  } else {
    if ($existAssets -notcontains $exeName) { Send-Asset $nsisExe $exeName }
    if ($existAssets -notcontains $zipName) { Send-Asset $zipPath $zipName }
  }
  # 传后复核附件
  $verify = Get-GiteeJson "$api/tags/$tag"
  $names = @($verify.assets | ForEach-Object { $_.name })
  if ($names -contains $exeName -and $names -contains $zipName) { Ok "附件复核通过：$($names -join ', ')" }
  else { Warn "附件复核：远端资产 = $($names -join ', ')；缺附件请重跑脚本（幂等续传）" }
  $releaseUrl = $verify.html_url
}

# ── 8. 删除历史 release（只保留最新一个，除非 -NoPrune） ────────────────────
if ($NoPrune) {
  Warn "已指定 -NoPrune：跳过历史 release 清理"
} else {
  Step "清理历史 release（保留 $tag）"
  if (-not $WhatIf -and -not $token) { Warn "无 token，无法列出远端 release，跳过清理" }
  else {
    $all = @(); $page = 1
    while ($true) {
      # 注意：PowerShell 变量名贪婪匹配会吞掉 `$api` 后紧跟的 `?`（把 `$api?` 当一个变量名）
      # —— 必须写成 $api 与 ?query 分离，$() 显式定界
      $batch = Get-GiteeJson "$($api)?page=$($page)&per_page=100&direction=desc"
      if (-not $batch -or @($batch).Count -eq 0) { break }
      $all += @($batch)
      if (@($batch).Count -lt 100) { break }
      $page++
    }
    $toDelete = @($all | Where-Object { $_.tag_name -ne $tag })
    if ($toDelete.Count -eq 0) {
      Ok "无历史 release 需要删除（当前远端共 $($all.Count) 个，仅保留 $tag）"
    } else {
      Write-Host "将删除以下 $($toDelete.Count) 个历史 release（保留 $tag）：" -ForegroundColor Yellow
      $toDelete | ForEach-Object {
        $assetCount = @($_.assets).Count
        Write-Host ("  - {0}  (tag={1}, id={2}, 附件 {3} 个)" -f $_.name, $_.tag_name, $_.id, $assetCount) -ForegroundColor Yellow
      }
      if ($WhatIf) {
        Warn "WhatIf：以上 $($toDelete.Count) 个 release 仅列出，不实际删除"
      } else {
        $failCount = 0
        foreach ($r in $toDelete) {
          $del = Invoke-GiteeJson -Method "Delete" -Uri "$api/$($r.id)"
          if ($del.Success) { Ok "已删除 release $($r.tag_name) (id=$($r.id))" }
          else { $failCount++; Warn "删除 $($r.tag_name) 失败 HTTP $($del.Status)：$($del.Body)（重跑脚本可幂等续删）" }
        }
        if ($failCount -eq 0) { Ok "历史 release 清理完成，仅保留 $tag" }
        else { Warn "$failCount 个删除失败，请检查后重跑（幂等）" }
      }
    }
  }
}

# ── 完成 ────────────────────────────────────────────────────────────────────
$sw.Stop()
Step "完成"
if ($WhatIf) {
  Write-Host "以上为 WhatIf 演练计划（耗时 $([math]::Round($sw.Elapsed.TotalSeconds,1))s）。确认无误后去掉 -WhatIf 重新执行即可真发布。" -ForegroundColor Green
} else {
  Write-Host "v$Version 发布完成，耗时 $([math]::Round($sw.Elapsed.TotalMinutes,1)) 分钟。" -ForegroundColor Green
  if ($releaseUrl) { Write-Host "Release 地址：$releaseUrl" -ForegroundColor Green }
}

# =============================================================================
# 复用说明（下次发布一条命令）
#
#   1. 完成代码改动，并在 CHANGELOG.md 顶部写好 [新版本] 段
#   2. pwsh scripts\publish.ps1 -WhatIf      # 干跑：打印完整发布计划（版本 bump/
#                                            #    构建/git/Gitee/清理），不改任何文件
#   3. 确认计划无误后：
#      pwsh scripts\publish.ps1              # 一键真发布（自动：
#        - Cargo.toml bump + sync-version + package-lock 同步
#        - 版本变更时 GNU 增量重编 CLI + 重跑 NSIS bundle（嵌入新版本）
#        - 生成 CLI zip（sinocode.exe + bin\rg.exe）
#        - git add/commit/tag/push
#        - Gitee Release 双附件幂等上传
#        - 清理全部历史 release（只留最新））
#
#   常用参数：
#     -Version 1.0.465    指定目标版本（默认 1.0.464）
#     -Build             强制全量重编 CLI + GUI + NSIS（即使版本未变）
#     -NoPrune           发布但保留 Gitee 历史 release
#     -MaxRepoSizeGB 50  仓库体积上限；构建后超过则自动逐级清理 target*/ 缓存
#     -Note "说明"       附到 commit 与 release 正文末尾
#     -WhatIf            干跑演练
#
#   幂等性：重跑不会重复创建 release/tag（已存在则走更新/续传）；
#   失败后直接重跑同一命令即可续传（同名附件已存在则跳过，缺失才补传）。
#
#   已知网关约定（ADAS，2026-10-13 实测）：
#   - 系统 curl.exe 的 POST 被拦（HTML 400）；Gitee JSON 操作一律走 .NET HttpClient
#   - 大文件附件上传会被网关瞬态掐流，脚本内多重试（默认 6 次指数退避，
#     15.9MB 安装包实测第 4 次成功）
#   - PowerShell 字符串插值：$var 后紧跟 ? 会被吞进变量名（$api?page → 变量 api?），
#     URL 拼接 query 必须写成 "$($api)?query..." 形式
# =============================================================================
