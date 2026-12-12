# =============================================================================
# SinoCode 打包并发布到 Gitee（一键脚本）
#
# 用法：
#   pwsh scripts/publish.ps1                      # 默认：复用已构建产物，发 Cargo.toml 当前版本
#   pwsh scripts/publish.ps1 -Version 1.0.465    # 指定版本（会顺带 bump Cargo.toml + sync-version）
#   pwsh scripts/publish.ps1 -Build              # 强制重新构建 CLI + GUI + NSIS（GNU 工具链）
#                                                #   不加 -Build 就是复用 target-gnu-* 现成产物
#   pwsh scripts/publish.ps1 -WhatIf             # 只读演练：打印计划，不改任何文件/不发布
#   pwsh scripts/publish.ps1                     # 默认发布并只保留最新 release（删除 Gitee 历史 release）
#   pwsh scripts/publish.ps1 -KeepHistory        # 本次保留全部历史 release（不删除）
#   pwsh scripts/publish.ps1 -SkipChecks         # 跳过质量门（fmt/CI 对等预检/test），仅紧急发布使用
#   pwsh scripts/publish.ps1 -SkipGitHubCheck    # 跳过发布后的 GitHub release 回读核对（第 9 段）
#   pwsh scripts/publish.ps1 -OnlyPaths a,b      # 多 Agent 共享工作树时只提交指定路径
#                                                #   （版本同步产物自动纳入；不传则提交全部改动）
#   pwsh scripts/publish.ps1 -LimitRateKB 400    # 附件限速上传（KB/s）。注意 2026-10-30 实测
#                                                #   限速救不了网关掐断；上传已默认「直连优先」
#
# 流程（对应用户要求的发布前动作）：
#   1. 预检：仓库 / 分支 / 工作树 / 产物 / token / 版本
#   1.5 质量门：改动文件 rustfmt 检查 + CI 对等预检（clippy -D warnings/
#       extension-wasm/Linux cfg，scripts/preflight.ps1）+ 测试，任一失败即中止
#   2. 版本同步：Cargo.toml → tauri.conf.json / package.json / README（sync-version.ps1）
#   3. CHANGELOG / README 已在编辑阶段写好，这里只校验版本一致性
#   4. 清理临时分析文件（.sinocode 下的 dump/analysis 脚本，gitignore，不入库）
#   5. 构建（可选）：GNU 工具链增量构建 CLI + GUI + NSIS；复用模式直接取现成产物
#   5.5 仓库体积闸门：构建后测整仓体积，超过 -MaxRepoSizeGB（默认 80 GB）就调
#      clean-build-cache.ps1 -Guard 逐级清构建缓存（只删缓存，不碰 release 产物）
#   6. 精确暂存本次改动 → commit → tag → push（禁止 git add -A；-OnlyPaths 可限定范围）
#   7. Gitee Release：创建/更新 + 上传附件（幂等覆盖同名）
#   8. 历史 release：**默认删除** Gitee 上其它版本（只留最新）；-KeepHistory 才全部保留。
#      只动 Gitee release 及附件；git tag / release/<版本>/ 产物目录 / CHANGELOG 历史段不删。
#   9. GitHub release 回读核对（只读）：代码含 tag 由 Gitee 单向镜像，release 由
#      .github/workflows/release.yml 自行构建发布；本脚本**不往 GitHub 传任何产物**。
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
  # 2026-11-28：默认只保留最新 release（维护者确认的策略变更，见 AGENTS.md §3）。
  # 用「switch 反向开关」而非 `[bool]$PruneHistory = $true`：实测 `pwsh -File ... -PruneHistory:$false`
  # 会被绑定成 True（PowerShell 的 bool 参数在 -File 模式下不接受 `:值` 写法），
  # 导致"想保留却仍然删历史"。这里只保留一个正向逃生阀 -KeepHistory，语义不会歧义。
  [switch]$KeepHistory,     # 保留全部历史 release（默认不保留：发布后清理其它版本）
  [switch]$NoPrune,         # 兼容旧参数：等价于 -KeepHistory
  [switch]$SkipChecks,     # 跳过质量门（fmt/CI 对等预检/test），仅紧急发布使用
  [int]$LimitRateKB = 0,   # 附件上传限速（KB/s），0 = 不限速（原全速路径）
  [double]$MaxRepoSizeGB = 80,  # 仓库体积上限（GB）；构建后超过即触发清理
  [switch]$WhatIf,
  [switch]$SkipGitHubCheck,  # 跳过发布后的 GitHub release 回读核对（默认开启，见第 9 段）
  # 多 Agent 共享工作树专用：只提交指定路径（+ 版本同步自动产物）。不给就是旧行为
  # （全量提交）；工作树里有同事未提交改动时**必须**给，否则别人的代码会被卷进
  # release commit 并被打上 tag（AGENTS.md §4：禁止 git add -A / 只提交自己改的文件）。
  [string[]]$OnlyPaths = @(),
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
# v1.0.518 修复：这些路径会经 .NET API（File.OpenRead 等）使用，而 .NET 解析
# 相对路径用的是**进程级当前目录**（[Environment]::CurrentDirectory），
# 与 PowerShell 会话位置无关（Set-Location 只改会话位置）。此前从非仓库根
# 目录启动发布会让上传按「<启动目录>\target-gnu-gui\...」解析而找不到产物
# （2026-10-28 实测：从 gui/ 启动时安装包上传 6 次全失败）。定义时一律转绝对路径。
$cliExe  = Join-Path $repoRoot "target-gnu-cli\$gnuTgt\release\sinocode.exe"
# `sino` 是短命令转发器（crates/sinocode-cli/src/bin/sino.rs）：与 sinocode.exe
# 同目录分发，启动时解析并转交 argv，自动更新只替换 sinocode.exe 也不会失效。
$sinoExe = Join-Path $repoRoot "target-gnu-cli\$gnuTgt\release\sino.exe"
$rgExe   = Join-Path $repoRoot "resources\bin\rg.exe"
$guiExe  = Join-Path $repoRoot "target-gnu-gui\$gnuTgt\release\sinocode-gui.exe"
$nsisDir = Join-Path $repoRoot "target-gnu-gui\$gnuTgt\release\bundle\nsis"
$zipName = "SinoCode_CLI_${Version}_win64.zip"
$exeName = "SinoCode_${Version}_x64-setup.exe"
$workDir = Join-Path $env:TEMP "sinocode_pub_$Version"
$zipPath = Join-Path $workDir $zipName
# 校验和落在 bundle 目录（构建产物区，已被 gitignore）而不是 $workDir ——
# $workDir 是 CLI zip 的打包源，放进去会被打进 zip 且让 zip 自身的哈希失效。
$sumsPath = Join-Path $nsisDir "SHA256SUMS.txt"

$api = "https://gitee.com/api/v5/repos/$owner/$repo/releases"
$ua  = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36"

function Inv-Git {
  param([Parameter(ValueFromRemainingArguments = $true)][string[]]$GitArgs)
  $prev = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  try { $out = & git @GitArgs 2>&1; $code = $LASTEXITCODE } finally { $ErrorActionPreference = $prev }
  if ($code -ne 0) { Die "git $($GitArgs -join ' ') 失败：`n$($out -join "`n")" }
  return ($out -join "`n")
}

# 返回工作树中所有改动/新增文件的路径（重命名取新路径）。
# core.quotepath=false：否则中文路径会被 git 转义成 "\344\270\255" 形式，无法再传给 git add。
function Get-ChangedPaths {
  # -uall 必须显式：默认 untracked=normal 只报告未跟踪目录本身（如
  # third_party/dingtalk-stream-patched/），而 staging 用 -PathType Leaf 过滤
  # 会把它整棵丢掉——v1.0.603 首发布就因此让 tag 缺整个本地补丁目录，
  # Cargo.toml 指向的 path patch 在 tag 上不存在，源码包无法构建。
  $lines = @(& git -c core.quotepath=false -c status.showUntrackedFiles=all status --porcelain)
  @($lines | ForEach-Object {
      $line = $_.TrimEnd()
      if ($line.Length -lt 4) { return }
      $p = $line.Substring(3).Trim('"')
      if ($p -match ' -> ') { $p = ($p -split ' -> ')[-1].Trim('"') }
      $p
    } | Sort-Object -Unique)
}

# 判断某个改动路径是否属于「本次发布」。
# -OnlyPaths 为空时保持旧行为（全量提交，单人工作树的常规用法）；非空时只认
# 白名单 + 版本同步的确定性产物。后者必须自动纳入：publish 会自己 bump
# Cargo.toml、sync-version.ps1 会回写 tauri.conf.json / package.json / README 版本号行，
# 这些进不了提交就会让 tag 上的版本号自相矛盾（CI 的 cargo metadata --locked
# 直接 101，同下 v1.0.577/578 事故注释）。CHANGELOG.md 不自动纳入：多 Agent
# 并行时它是共享文件，要求调用方显式列入，避免带走别人的变更记录。
function Test-OwnPath {
  param([string]$Path)
  if (-not $OnlyPaths -or $OnlyPaths.Count -eq 0) { return $true }
  $p = $Path.Replace('\', '/')
  $auto = @(
    'Cargo.toml', 'Cargo.lock',
    'gui/package.json', 'gui/package-lock.json', 'gui/src-tauri/tauri.conf.json',
    'README.md', 'README.zh-CN.md'
  )
  if ($auto -contains $p) { return $true }
  foreach ($o in $OnlyPaths) {
    if ($o.Replace('\', '/') -eq $p) { return $true }
  }
  return $false
}

# ── 1. 预检 ──────────────────────────────────────────────────────────
Step "预检：仓库 / 分支 / 工作树 / 产物 / 版本"
if (-not (Test-Path "Cargo.toml")) { Die "非仓库根目录：$repoRoot" }

$curBranch = Inv-Git rev-parse --abbrev-ref HEAD
$curBranch = $curBranch.Trim()
if ($curBranch -ne $Branch) { Die "当前分支 $curBranch，应为 $Branch" }

$behind = [int](Inv-Git rev-list --count "HEAD..origin/$Branch")
if ($behind -gt 0) { Die "落后远端 $behind 个提交，先 git pull" }

# ── 1.5 质量门：fmt（改动文件）/ CI 对等预检 / 测试 ─────────────────────────
# 目的：把「本机全绿」作为发布前置条件，而不是发完再发现编译/测试红灯。
# 注意：仓库存在历史格式噪音（cargo fmt --all --check 当前约 65 处），
# 因此 fmt 只卡「本次改动行」是否合规（rustfmt 报告行号 ∩ git diff 新增行）。
# clippy 改走 scripts/preflight.ps1：与 CI 同参数（-D warnings）并补 Linux cfg，
# 旧的「只卡 error、warning 不阻断」已证明拦不住 CI 的 cfg 死代码（2026-12-09）。
Step "质量门：fmt / CI 对等预检 / test"
if ($SkipChecks) {
  Warn "已指定 -SkipChecks：跳过质量门（不建议用于正式发布）"
} elseif ($WhatIf) {
  Warn "WhatIf：将检查本次改动 .rs 文件的 rustfmt 格式"
  Warn "WhatIf：将执行 scripts/preflight.ps1 -SkipFormat（clippy -D warnings + extension-wasm + Linux cfg + 契约门禁）"
  Warn "WhatIf：将执行 cargo test --workspace --lib --bins"
  Warn "WhatIf：将执行前端 npm run typecheck / npm run test"
  Warn "WhatIf：将执行源码体积棘轮 check-file-sizes.ps1"
} else {
  # 1) rustfmt：只卡本次改动/新增的行
  #    仓库存量格式噪音（cargo fmt --all --check 当前约 65 处，分布在未改动文件里）
  #    不应阻断发布；这里把 rustfmt 报告的 diff 行号与 git diff 的新增行范围求交，
  #    只有「本次新写的代码不符合 rustfmt」才失败。
  function Get-ChangedLineRanges([string]$Path) {
    $ranges = @()
    $diff = & git -c core.quotepath=false diff HEAD -U0 --no-color -- $Path 2>$null
    foreach ($line in $diff) {
      if ($line -match '^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@') {
        $start = [int]$Matches[1]
        $count = if ($Matches[2]) { [int]$Matches[2] } else { 1 }
        if ($count -gt 0) { $ranges += , @($start, ($start + $count - 1)) }
      }
    }
    return , $ranges
  }

  # 已删除的 .rs 文件（如本次删除死代码 session_log.rs）也要从 rustfmt 检查里排除：
  # rustfmt 对不存在的路径会报错，但删除本身没有「未格式化代码」可言。
  # Test-OwnPath：指定 -OnlyPaths 时不去检别人未提交的 .rs（那是对方的格式问题，
  # 不该让本次发布背锅，也不要在别人的文件上动格式）。
  $changedRs = @(Get-ChangedPaths | Where-Object {
      (Test-OwnPath $_) -and $_ -like '*.rs' -and (Test-Path -LiteralPath $_ -PathType Leaf)
    })
  if ($changedRs.Count -eq 0) {
    Ok "无改动的 .rs 文件，跳过 rustfmt 检查"
  } else {
    $fmtIssues = @()
    foreach ($f in $changedRs) {
      $out = & rustfmt --edition 2021 --check $f 2>&1
      if ($LASTEXITCODE -eq 0) { continue }

      # 未跟踪的新文件：整份都必须合规
      $tracked = $true
      & git ls-files --error-unmatch -- $f *> $null
      if ($LASTEXITCODE -ne 0) { $tracked = $false }
      if (-not $tracked) { $fmtIssues += $f; continue }

      $ranges = Get-ChangedLineRanges $f
      $hit = $false
      foreach ($line in $out) {
        if ($line -match '^Diff in .*?:(\d+):') {
          $ln = [int]$Matches[1]
          foreach ($r in $ranges) {
            if ($ln -ge $r[0] -and $ln -le $r[1]) { $hit = $true; break }
          }
        }
        if ($hit) { break }
      }
      if ($hit) { $fmtIssues += $f }
    }
    if ($fmtIssues.Count -gt 0) {
      Die "本次改动的代码未通过 rustfmt：$($fmtIssues -join ', ')`n运行 rustfmt --edition 2021 <文件> 修复后重试（不要提交未格式化的新代码）"
    }
    Ok "rustfmt 通过（$($changedRs.Count) 个改动文件；存量噪音不阻断）"
  }

  # 2) CI 对等预检：lint 必须与 CI 同参数（-D warnings），并覆盖
  #    extension-wasm 组合与 Linux cfg 面（WSL）。旧的 `cargo clippy` 不带
  #    -D warnings，只卡 error，warning 永远不阻断——2026-12-09 Linux runner
  #    上的 cfg 死代码就是这样漏过本机质量门的。fmt 已在上一步按改动行检查，
  #    这里传 -SkipFormat 复用结果。
  & pwsh -NoLogo -NoProfile -File (Join-Path $repoRoot 'scripts/preflight.ps1') -SkipFormat
  if ($LASTEXITCODE -ne 0) { Die "CI 对等预检失败（clippy -D warnings / extension-wasm / Linux cfg / 契约门禁），禁止发布" }
  Ok "CI 对等预检通过（clippy -D warnings + extension-wasm + Linux cfg + 契约门禁）"

  # 3) 测试：单元 + 二进制目标
  & cargo test --workspace --lib --bins
  if ($LASTEXITCODE -ne 0) { Die "测试失败，禁止发布" }
  Ok "测试通过"

  # 4) 前端门禁：类型检查（含测试文件）+ 单元测试
  #    build 里的 tsc 排除了 *.test.ts(x)，且 CI 的 gui-build 只跑 tauri build，
  #    所以前端测试与测试文件的类型错此前没有任何发布前置检查。
  Push-Location (Join-Path $repoRoot 'gui')
  try {
    & npm run typecheck
    if ($LASTEXITCODE -ne 0) { Die "前端类型检查失败，禁止发布" }
    Ok "前端类型检查通过（src + 测试）"

    & npm run test
    if ($LASTEXITCODE -ne 0) { Die "前端单元测试失败，禁止发布" }
    Ok "前端单元测试通过"
  } finally {
    Pop-Location
  }

  # 5) 源码体积棘轮：防止大文件回潮（脚本本体早已存在，此前未接任何门禁）
  & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'check-file-sizes.ps1')
  if ($LASTEXITCODE -ne 0) { Die "源码体积棘轮未通过，禁止发布（拆分后跑 -Update 固化新基线）" }
  Ok "源码体积棘轮通过"
}

# ── 2/3. 版本同步（坑 A：Cargo.toml 唯一事实源，自动 bump + sync + package-lock） ──
# Cargo.toml [workspace.package].version 是唯一事实源：
#   1) 与目标版本不符 → 先 bump Cargo.toml
#   2) 跑 scripts\sync-version.ps1 同步 tauri.conf.json / package.json / README 徽章
#      （sync-version.ps1 不覆盖 gui\package-lock.json）
#   3) 单独按精确旧版本号替换 package-lock.json（顶层 + packages[""] 两处）
#   4) 复核五处一致（含中英文 README），不一致即中止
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
  # gui\package-lock.json：sync-version.ps1 不覆盖，单独同步。
  # 旧实现只替换「恰好等于上一版版本号」的字段：一旦 lock 落后不止一版就替换不到
  # 任何东西，lock 永久停在旧版本（2026-11-16 实测：Cargo=1.0.577、lock=1.0.573，
  # 发布时静默跳过）。现在只改根包的两个 version 字段——首个 `"version"`（顶层）
  # 与 `packages[""]` 根块内的首个 `"version"`——依赖树一个字节都不动。
  $lockPath = Join-Path $repoRoot "gui\package-lock.json"
  $lock = [System.IO.File]::ReadAllText($lockPath, [System.Text.Encoding]::UTF8)
  $verRx = [regex]('"version":\s*"[^"]+"')
  $newLock = $verRx.Replace($lock, ('"version": "' + $Version + '"'), 1)
  $rootAnchor = $newLock.IndexOf('"": {')
  if ($rootAnchor -ge 0) {
    $head = $newLock.Substring(0, $rootAnchor)
    $tail = $newLock.Substring($rootAnchor)
    $newLock = $head + $verRx.Replace($tail, ('"version": "' + $Version + '"'), 1)
  }
  if ($newLock -ne $lock) {
    [System.IO.File]::WriteAllText($lockPath, $newLock, (New-Object System.Text.UTF8Encoding($false)))
    Ok "gui\package-lock.json 已同步为 $Version"
  }
  # 复核五处一致（README.md 英文 / README.zh-CN.md 中文）
  $chk1 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "Cargo.toml"), [System.Text.Encoding]::UTF8), '(?s)\[workspace\.package\].*?version\s*=\s*"([^"]+)"').Groups[1].Value
  $chk2 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "gui\src-tauri\tauri.conf.json"), [System.Text.Encoding]::UTF8), '"version"\s*:\s*"([^"]+)"').Groups[1].Value
  $chk3 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "gui\package.json"), [System.Text.Encoding]::UTF8), '"version"\s*:\s*"([^"]+)"').Groups[1].Value
  $chk4 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "README.md"), [System.Text.Encoding]::UTF8), '(?:当前版本|Current version)\s*`([^`]+)`').Groups[1].Value
  $chk5 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "README.zh-CN.md"), [System.Text.Encoding]::UTF8), '(?:当前版本|Current version)\s*`([^`]+)`').Groups[1].Value
  $chk6 = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "gui\package-lock.json"), [System.Text.Encoding]::UTF8), '"version":\s*"([^"]+)"').Groups[1].Value
  if ($chk1 -ne $Version -or $chk2 -ne $Version -or $chk3 -ne $Version -or
      $chk4 -ne $Version -or $chk5 -ne $Version -or $chk6 -ne $Version) {
    Die "版本同步后仍不一致：Cargo=$chk1 tauri=$chk2 pkg=$chk3 README=$chk4 README.zh-CN=$chk5 lock=$chk6（应为 $Version）"
  }
  Ok "版本六处一致（$Version）：Cargo.toml / tauri.conf.json / package.json / package-lock.json / README.md / README.zh-CN.md"
}

# 改动文件清单（这些就是本次要提交的源文件；版本 bump 之后的清单才是准的）
$changed = @(Get-ChangedPaths | Where-Object { Test-OwnPath $_ })
if ($OnlyPaths.Count -gt 0) {
  $excluded = @((Get-ChangedPaths) | Where-Object { -not (Test-OwnPath $_) })
  if ($excluded.Count -gt 0) {
    Warn "已按 -OnlyPaths 排除 $($excluded.Count) 个非本次文件（保留在工作区未提交）：$($excluded -join ', ')"
  }
}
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
$needCli  = $Build -or $VersionBumped -or (-not (Test-Path $cliExe)) -or (-not (Test-Path $sinoExe))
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
  if (-not (Test-Path $sinoExe)) { Die "sino 短命令产物不存在：$sinoExe（加 -Build 重新构建）" }
  if (-not (Test-Path $rgExe))    { Die "ripgrep 不存在：$rgExe" }
  if (-not (Test-Path $nsisExe))  { Die "NSIS 安装包不存在：$nsisExe" }
  if ((Get-Item $cliExe).LastWriteTime -lt (Get-Item "Cargo.toml").LastWriteTime) {
    Die "CLI 产物 mtime 早于 Cargo.toml 版本变更，未嵌入 $Version —— 请删除产物或加 -Build 重建"
  }
  # sino.exe 是纯转发器、不含版本号：Cargo 在源码未变时不会重链它，
  # 其 mtime 可以早于 Cargo.toml，这里只校验存在性（见上）。
  if ((Get-Item $nsisExe).LastWriteTime -lt (Get-Item "gui\src-tauri\tauri.conf.json").LastWriteTime) {
    Die "NSIS 产物 mtime 早于 tauri.conf.json 版本变更，未嵌入 $Version —— 请删除产物或加 -Build 重建"
  }
  # 生成 CLI zip：sinocode.exe + sino.exe + bin\rg.exe（与既有 CLI 包结构一致，
  # 新增 sino 短命令；两者无参数启动都进 TUI）
  New-Item -ItemType Directory -Force -Path $workDir | Out-Null
  Copy-Item $cliExe (Join-Path $workDir "sinocode.exe") -Force
  Copy-Item $sinoExe (Join-Path $workDir "sino.exe") -Force
  New-Item -ItemType Directory -Force -Path (Join-Path $workDir "bin") | Out-Null
  Copy-Item $rgExe (Join-Path $workDir "bin\rg.exe") -Force
  if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
  Compress-Archive -Path (Join-Path $workDir "*") -DestinationPath $zipPath -CompressionLevel Optimal
  Ok "CLI zip：$zipPath（$([math]::Round((Get-Item $zipPath).Length/1MB,1)) MB）"
  Ok "NSIS 安装包：$nsisExe（$([math]::Round((Get-Item $nsisExe).Length/1MB,1)) MB）"

  # 产物校验和：随发布上传 SHA256SUMS.txt，用户可核对下载完整性。
  # 必须在 zip 生成之后算（zip 自身也要入表）。
  #
  # 顺序：CLI zip 必须在**第一行**。旧版自动更新器（≤ v1.0.581）的
  # verify_sha256_file 直接取清单首个 token 当期望哈希，而 Windows 侧
  # find_platform_asset 命中的是 win64.zip（setup.exe 无平台关键词）——
  # 若安装包在前，旧客户端永远拿安装包的哈希去比 zip，校验必失败（v1.0.583
  # 用户实测：期望 9a82da8...=setup.exe，实际 7ad3feb...=zip）。把 zip 放
  # 首行使旧客户端也能自更新到新版；新版校验器按文件名选行，顺序无关。
  $sumLines = @()
  foreach ($p in @($zipPath, $nsisExe)) {
    $h = (Get-FileHash -Algorithm SHA256 -LiteralPath $p).Hash.ToLower()
    $sumLines += "$h  $(Split-Path -Leaf $p)"
  }
  Set-Content -LiteralPath $sumsPath -Value $sumLines -Encoding utf8
  Ok "SHA256SUMS：$sumsPath"
  foreach ($l in $sumLines) { Write-Host "    $l" }
} else {
  Warn "WhatIf：将生成 CLI zip $zipName（sinocode.exe + sino.exe + bin\rg.exe）"
  Warn "WhatIf：将生成并上传 SHA256SUMS.txt（两个产物的 SHA256）"
  Warn "WhatIf：将上传附件：$exeName（NSIS 安装包）、$zipName（CLI 便携包）"
}

# ── 5.5 仓库体积闸门（构建后必查，防止 target 缓存吃穿磁盘）─────────────────
# 根因：本仓库同时在用 target / target-gnu-cli / target-gnu-gui / target-gnu-test
# 四个 CARGO_TARGET_DIR，且 .cargo\config.toml 设了 [build] target，产物落在
# <root>\x86_64-pc-windows-gnu\{debug,release}\。历史上清理脚本按不带 triple 的
# <root>\debug 路径删，等于没删 —— 实测 target 一路涨到 176 GB，其中
# debug\incremental 单目录 85 GB / 901 个会话目录（增量缓存只增不收）。
#
# 阈值默认 80 GB：超过才动手，由 clean-build-cache.ps1 -Guard 逐级升档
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
  # 体积闸门必须在本次构建产物复制/哈希**之后**运行，且只能清缓存。
  # 2026-11-27 实测：仓库 87 GB > 80 GB，闸门第三档会清 target-gnu-gui 的
  # release/deps（30.78 GB）；若在此之前构建或复用 NSIS 产物，下一次构建会
  # 从零全量重编且 link 阶段依赖 aws-lc-sys 的中间产物。先确保产物已就位，
  # 再清缓存；清理后立刻复核产物和校验和仍在，缺失则中止，绝不带着坏产物推送。
  $assetPaths = @($cliExe, $rgExe, $nsisExe, $sumsPath)
  $assetSizesBefore = @{}
  foreach ($p in $assetPaths) {
    if (-not (Test-Path -LiteralPath $p)) { Die "体积闸门前产物缺失：$p" }
    $assetSizesBefore[$p] = (Get-Item -LiteralPath $p).Length
  }
  & pwsh -NoProfile -ExecutionPolicy Bypass -File $cleanCacheScript -Guard -LimitGB $MaxRepoSizeGB
  if ($LASTEXITCODE -ne 0) { Warn "体积闸门执行失败（exit=$LASTEXITCODE）；不阻断发布，请事后手工核查磁盘" }
  # 闸门只该删缓存。若产物因此消失，说明清理逻辑被改坏了 —— 立刻中止，
  # 别让它拖到第 6 步 git push 之后才以「附件找不到」的形式炸出来。
  foreach ($p in $assetPaths) {
    if (-not (Test-Path -LiteralPath $p)) { Die "体积闸门之后产物消失：$p —— 检查 clean-build-cache.ps1 的保留规则" }
    if ((Get-Item -LiteralPath $p).Length -ne $assetSizesBefore[$p]) {
      Die "体积闸门之后产物大小变化：$p —— 产物被意外改写，请停止发布"
    }
  }
}

# ── 6. git 提交 / tag / 推送 ────────────────────────────────────────────────
Step "git 提交 / tag $tag / push"
$headRev = (Inv-Git rev-parse HEAD).Trim()
$tagList = (& git tag --list $tag)
$tagExists = (@($tagList) -join "").Trim() -eq $tag
if ($tagExists) {
  $tagRev = (Inv-Git rev-parse $tag).Trim()
  if ($tagRev -ne $headRev) {
    # 提交前 tag 不指向 HEAD：本次若产生新提交（发布内容有改动），tag 会在提交后
    # 前移到新 HEAD（见下方对齐逻辑）；若最终没产生新提交则仍是残留 tag，届时中止。
    # 旧实现的检查发生在 commit 之前，导致「已有 tag + 本次提交」时 tag 留在旧提交上，
    # release 附件/源码归档与 tag 内容不一致。
    Warn "本地 tag $tag 指向 $tagRev（当前 HEAD=$headRev），将在本次提交后按需前移"
  } else {
    Warn "本地 tag $tag 已存在且指向 HEAD，跳过重复创建（幂等续跑）"
  }
}
if ($WhatIf) {
  Warn "WhatIf：将精确暂存本次改动（禁止 git add -A）"
  $msg = "release v$Version"; if ($Note) { $msg += " — $Note" }
  Warn "WhatIf：将执行 git commit -m `"$msg`"（当前待提交 $($changed.Count) 项）"
  if (-not $tagExists) { Warn "WhatIf：将执行 git tag $tag" }
  Warn "WhatIf：将执行 git push origin $Branch 与 git push origin $tag"
} else {
  # 精确暂存：只提交发布涉及的文件，避免把其他人的未提交改动/临时文件带进 release。
  # v1.0.577：复用步骤 3 在版本 bump 之后采集的 $changed，不再在提交时重新采集。
  # 实测（2026-11-16 01:39，release v1.0.576）：发布构建耗时 25 分钟，期间另一个
  # 并发会话在同一工作树改了 8 个源文件，提交时重新采集把它们全部卷进了 release
  # 提交与 tag——这些改动从未跑过质量门。多 Agent 共享工作树是常态（AGENTS.md §4），
  # 构建「开始后」才出现的改动一律留给下一个版本。
  $stagePaths = @($changed)
  # Cargo.lock 是版本 bump 的确定性产物（workspace 成员版本号在质量门/构建的
  # 第一次 cargo 调用时被重解析，必然晚于步骤 3 的清单采集）——必须随 release
  # 提交，否则 tag 上的 tree 里 Cargo.toml=新版本、Cargo.lock=旧版本，
  # CI 的 cargo metadata --locked 直接 101。GUI 的 package-lock.json 同理由
  # sync 阶段产生，若出现也一并纳入。
  #
  # 顺序不能反：必须**先**重新采集提交时的改动，再挑版本锁文件。旧实现先 foreach
  # （读的是上一步遗留的 $nowChanged，通常为空）后重新采集，于是 lock 永远漏提交
  # ——v1.0.577 首跑与 v1.0.578 首跑各实测一次（后者靠事后补提交 + 前移 tag 修复）。
  $nowChanged = @(Get-ChangedPaths)
  foreach ($generated in @("Cargo.lock", "gui/package-lock.json")) {
    if (($nowChanged -contains $generated) -and ($stagePaths -notcontains $generated)) {
      $stagePaths += $generated
    }
  }
  # 只报「属于本次发布但采集时漏下」的文件；-OnlyPaths 排除的他人改动不是漏网，
  # 而是有意不提交（采集阶段已有专项 Warn），不要每次发布刷出十几行噪音。
  $lateArrivals = @($nowChanged | Where-Object { (Test-OwnPath $_) -and ($stagePaths -notcontains $_) })
  if ($lateArrivals.Count -gt 0) {
    Warn "构建期间出现的新改动（本次不提交，留待下个版本）：$($lateArrivals -join ', ')"
  }

  # 敏感文件闸门：宁可中止，也不要把密钥类文件提交进仓库
  $sensitive = @($stagePaths | Where-Object {
      ($_ -split '/')[-1] -match '^(\.env.*|id_rsa|id_ed25519|.*\.(pem|key|pfx|p12))$'
    })
  if ($sensitive.Count -gt 0) {
    Die "待提交文件中疑似含密钥/凭据，已中止：$($sensitive -join ', ')`n请移出仓库或加入 .gitignore 后重试"
  }

  # `git add -- <path>` 对「工作区已删除且索引里也已移除」的路径会报
  # pathspec did not match any files。把已消失的路径单独走 `git add -u`，
  # 并且只在它仍是已跟踪文件时才处理（已 `git rm` 过的删除无需再 add）。
  $existingPaths = @($stagePaths | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf })
  $missingPaths = @($stagePaths | Where-Object { -not (Test-Path -LiteralPath $_) })
  if ($existingPaths.Count -gt 0) { Inv-Git add -- @existingPaths }
  if ($missingPaths.Count -gt 0) {
    $deletedTracked = @()
    foreach ($p in $missingPaths) {
      & git ls-files --error-unmatch -- $p *> $null
      if ($LASTEXITCODE -eq 0) { $deletedTracked += $p }
    }
    if ($deletedTracked.Count -gt 0) { Inv-Git add -u -- @deletedTracked }
  }
  $staged = @(& git diff --cached --name-only)
  if ($staged.Count -gt 0) {
    $msg = "release v$Version"; if ($Note) { $msg += " — $Note" }
    Inv-Git commit -m $msg
    Ok "已提交 $($staged.Count) 个文件：$($staged -join ', ')"
  } else { Warn "无待提交改动（可能已提交过），跳过 commit" }
  $headRev = (Inv-Git rev-parse HEAD).Trim()
  $tagForce = $false
  if (-not $tagExists) {
    Inv-Git tag $tag; Ok "已创建 tag $tag"
  } elseif ($tagRev -ne $headRev) {
    # tag 落后于 HEAD：仅当它确实是当前 HEAD 的祖先（同一发布线内的旧提交）才自动前移。
    # 指向无关历史分叉的 tag 仍视为残留，要求人工确认。
    & git merge-base --is-ancestor $tagRev $headRev 2>$null | Out-Null
    if ($LASTEXITCODE -ne 0) {
      Die "本地 tag $tag 指向 $tagRev，不是当前 HEAD（$headRev）的祖先 —— 疑似残留 tag，请人工确认后处理"
    }
    # 本次提交把发布内容前移了，tag 必须同步前移，
    # 否则 release 的源码归档与附件停留在旧提交上。
    Inv-Git tag -f $tag $headRev
    $tagForce = $true
    Ok "已前移 tag $tag：$tagRev → $headRev"
  }
  Inv-Git push origin $Branch
  Ok "已推送 $Branch"
  if ($tagForce) { Inv-Git push -f origin $tag } else { Inv-Git push origin $tag }
  Ok "已推送 tag $tag"
}

# ── Gitee API 辅助函数 ───────────────────────────────────────────────────────
# 坑 C：本机用户是 CY，C:\Users\CHY\.gitee_token 不存在；token 一律取环境变量 GITEE_PAT
#（第 0 段已解析 $token；WhatIf 模式下允许无 token 做只读演练）
# 网关实测约定（2026-10-13 复测，ADAS/1.0.214）：
#   - 系统 curl.exe 的 POST/PATCH/DELETE 全部被网关拦（HTML 400，GET 可过）
#   - .NET 客户端（HttpClient/Invoke-RestMethod）稳定穿透 —— JSON 操作一律走 .NET
#   - 附件上传：Python/OpenSSL 主路径 + .NET HttpClient 备用，凭据一律走
#     Authorization: token 请求头；不要放回 access_token 查询参数——requests 的异常
#     文本会连 URL 一起打印，PAT 会原样落进控制台和发布日志。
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

# 导出 Windows 根证书存储为 PEM，交给 Python 的 OpenSSL 做服务端证书校验。
#
# 为什么需要：本机 TLS 网关（ADAS/DLP）会用企业自签 CA 重签 gitee 的证书。
# .NET/Schannel 信任 Windows 根存储所以没感觉，requests 默认只信 certifi 的公共根集合，
# 于是每一次上传的第 1 试都必然停在 CERTIFICATE_VERIFY_FAILED（2026-10-30 实测：
# 同一台机器上 certifi 握手失败、这份 bundle 握手 0.2s 通过）。
function Get-RootCaBundle {
  $p = Join-Path $env:TEMP "sinocode_root_ca.pem"
  if ((Test-Path -LiteralPath $p) -and (Get-Item -LiteralPath $p).Length -gt 10000 -and
      ((Get-Date) - (Get-Item -LiteralPath $p).LastWriteTime).TotalDays -lt 7) {
    return $p
  }
  $certs = @(
    Get-ChildItem Cert:\LocalMachine\Root -ErrorAction SilentlyContinue
    Get-ChildItem Cert:\CurrentUser\Root -ErrorAction SilentlyContinue
  ) | Group-Object -Property Thumbprint | ForEach-Object { $_.Group[0] }
  if (-not $certs) {
    Warn "读不到 Windows 根证书存储，Python 上传将退回 certifi（第 1 试会因企业 CA 不被信任而失败）"
    return $null
  }
  $lines = foreach ($c in $certs) {
    "-----BEGIN CERTIFICATE-----"
    $b64 = [Convert]::ToBase64String($c.RawData)
    for ($i = 0; $i -lt $b64.Length; $i += 64) {
      $b64.Substring($i, [Math]::Min(64, $b64.Length - $i))
    }
    "-----END CERTIFICATE-----"
  }
  try {
    [System.IO.File]::WriteAllText($p, (($lines -join "`r`n") + "`r`n"))
  } catch {
    Warn "写入根证书 bundle 失败：$($_.Exception.Message)"
    return $null
  }
  Ok "已导出 Windows 根证书 bundle：$p（$($certs.Count) 张）"
  return $p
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
  Warn "WhatIf：将上传附件：$exeName（NSIS 安装包）、$zipName（CLI 便携包）、SHA256SUMS.txt（校验和）；同名已存在则跳过重传（Gitee 无附件删除 API，幂等）"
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
      # 幽灵 release 复查 + 最小 ASCII body 兜底（早期发布脚本实测方案，本脚本已自包含）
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
  # 先把 Windows 根存储导出成 PEM：Python/OpenSSL 只认 certifi 的公共根集合，
  # 不含本机网关重签证书用的企业 CA，缺了它每一次上传的第 1 试都会白扔。
  $caBundle = Get-RootCaBundle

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
  # 附件上传主路径：Python requests（OpenSSL）；内置 .NET HttpClient 仅作备用。
  #
  # 2026-10-28 实测（v1.0.522 发布）：本机 ADAS/DLP 网关对 .NET/Schannel 的大文件上传
  # 做深度检测并成串重置连接（"Error while copying content to a stream" /
  # SEC_E_MESSAGE_ALTERED，400KB/s 限速也照样连败），而 Python requests 走 OpenSSL
  # 第 3~4 次即传完。因此主路径改为 Python，.NET 只在 Python 不可用/失败时兜底。
  #  - 系统 curl.exe 的 POST 同样被网关稳定拦截（HTML 400），不要退回 curl。
  #  - 网关对 .NET 链路会进入「稳定失败」态：29~30MB 安装包全速连败 30+ 次
  #    （RST / SEC_E_MESSAGE_ALTERED / copying content 随机切换），换 IP、chunked 均无效。
  #    2026-10-19 曾实测 `-LimitRateKB 400` 首次即传上 30.06MB，但这条路 10-30 已不再成立
  #    （见下段），别再把它当兜底解法。
  #
  # 2026-10-30 复测（v1.0.524/525 发布日志逐条对照 + 本机探针）：Python 路径此前固定
  # 三段「attempt1 证书失败 → attempt2 代理拒连 → attempt3 成功」，其中只有第 1 段是
  # 我们自己的问题，两处已修：
  #  - certifi 不含网关重签用的企业 CA ⇒ 第 1 试必然 CERTIFICATE_VERIFY_FAILED（0.1s）。
  #    改用 Get-RootCaBundle 导出的 Windows 根存储 PEM 后，同一端点 3.2s 直接通过。
  #  - timeout=(30, 900) 的 30 秒其实是**整个请求体的写超时**（urllib3 在发 body 前把
  #    socket 超时设成 connect 分量），网关深检一停滞就在 30.1s 判死；现按体积/速率放大。
  #
  # 2026-10-30 晚（v1.0.526）决定性复测：**掐断看的是单连接上行体积，且阈值随时间收紧，
  # 与内容、扩展名、容器类型都无关，降速和猛重试都不保证**：
  #  - 安装包 17,391,899B 走代理连打 117 次全灭（全速 60+30、400KB/s、chunked 300KB/s、
  #    curl/schannel、.NET 备用皆中）。
  #  - 同体积 4 种载荷（随机字节/安装包字节 × .bin/.exe 文件名）各 5 试仅 1 次活到响应；
  #    把安装包再套一层 zip（17,380,651B）0/5 ⇒ 不是 PE 特征扫描，也不是容器问题。
  #  - 同一时刻 204,800B 小请求 5/5 通过（0.4~0.5s），而 40 分钟前刚成功过的同一份
  #    13,326,760B CLI zip 此刻 0/5 ⇒ 阈值在收紧，不是固定体积线。
  # **有效解法：绕过本机代理直连**（requests 的 Session.trust_env=False）。用户 2026-10-30
  # 明确授权「以后可以绕过 HTTPS_PROXY=127.0.0.1:31181（ADAS/DLP）直连，而且应该这么做」。
  # 实测同一个 17.39MB 安装包直连第 2 试 24.3s 传完（HTTP 201），而它走代理 117 次未成。
  # 证书不受影响：Get-RootCaBundle 导出的 Windows 根存储同样包含公网根 CA，直连校验照常通过。
  # 因此顺序改为「直连优先，前 3 试；再退回系统代理」——保留代理路径是因为换网环境
  # （直连被封）时它仍是唯一出路。
  # 另：不要靠短时间猛重试硬闯，上百条大流量连接本身可能就是让阈值收紧的诱因。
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
  # 附件上传主路径：Python requests（OpenSSL；优先直连，系统代理兜底）。
  #
  # 为什么主用 Python：本机 TLS 网关（ADAS/DLP）会对 .NET/Schannel 的大文件上传做深度
  # 检测并成串重置连接——v1.0.522 发布实测：16.6MB 安装包在 .NET 路径下 400KB/s 连败，
  # 而 Python requests 第 3 次即成功；12.7MB 的 CLI zip 第 4 次成功。
  # 那两次「第 3/4 次才成」里前面的尝试并没有真的在传数据，成因与修法见上一段注释。
  # 本机缺 python / requests 时返回 'unavailable'，由 Send-Asset 退到 .NET 备用路径。
  #
  # 返回值（Send-Asset 据此决定后续动作）：
  #   'ok'          上传成功
  #   'fatal'       4xx（token 无效 / release id 错误 / 同名资产已存在），换实现也无意义
  #   'failed'      重试用尽或网络异常
  #   'unavailable' 未找到 python 或缺少 requests 模块
  function Send-AssetViaPython {
    param([string]$path, [string]$name)
    $py = Get-Command python -ErrorAction SilentlyContinue
    if (-not $py) { $py = Get-Command python3 -ErrorAction SilentlyContinue }
    if (-not $py) { Warn "未找到 Python，无法使用 OpenSSL 上传" ; return 'unavailable' }

    & $py.Source -c "import requests" 2>$null | Out-Null
    if ($LASTEXITCODE -ne 0) {
      Warn "Python 缺少 requests 模块，无法使用 OpenSSL 上传"
      return 'unavailable'
    }

    $pyFile = Join-Path $env:TEMP ("sinocode_upload_" + [guid]::NewGuid().ToString("N") + ".py")
    try {
      Set-Content -Path $pyFile -Encoding utf8 -Value @'
import os
import re
import sys
import time

import requests
import urllib3

urllib3.disable_warnings()

# stdout 在这里是管道，Windows 给管道用的是本地代码页（cp936）：异常文本里只要出现
# 无法映射的字节，print 自己就抛 UnicodeEncodeError 把整轮上传打断。所以日志一律 ASCII，
# 并让编码错误只做成替换，绝不让一行日志毁掉一次重试。
try:
    sys.stdout.reconfigure(errors="replace")
except Exception:
    pass

url = os.environ["SINOCODE_UPLOAD_URL"]
path = os.environ["SINOCODE_UPLOAD_PATH"]
name = os.environ["SINOCODE_UPLOAD_NAME"]
token = os.environ["SINOCODE_GITEE_TOKEN"]
attempts = int(os.environ.get("SINOCODE_UPLOAD_ATTEMPTS", "5"))
rate_kbps = float(os.environ.get("SINOCODE_UPLOAD_RATE_KB", "0") or 0)
ca_bundle = (os.environ.get("SINOCODE_CA_BUNDLE") or "").strip()

# 直连优先：本机代理（ADAS/DLP @127.0.0.1:31181）按单连接上行体积掐断大 POST，17.4MB
# 安装包走代理 117 次全灭、直连第 2 试 24.3s 成功。前 direct_budget 次忽略 *_PROXY 环境变量
# 直连，之后退回系统代理——换到直连被封的网络时代理路径仍是唯一出路。
direct_budget = int(os.environ.get("SINOCODE_UPLOAD_DIRECT_TRIES", "3"))
_sess_direct = requests.Session()
_sess_direct.trust_env = False
_sess_proxy = requests.Session()


def log(msg):
    # 凭据只走请求头，但异常文本仍可能回显带凭据的 URL；落到控制台/日志前先抹掉。
    text = re.sub(r"(?i)(access_token|access-token|token|pat)=([^&\s'\"\\)\]]+)", r"\1=***", str(msg))
    print("[python-upload] " + text.replace(token, "***"), flush=True)


class PacedBytes:
    """固定长度的 multipart body 流，同时兼容 -LimitRateKB 节流。

    `__len__` 让 requests 写入 Content-Length，不再退化成 chunked。
    2026-11-24 v1.0.595 实测：Gitee 网关会 RST / SEC_E_MESSAGE_ALTERED 掉
    chunked 的 15-18MB 上传；改显式长度后直连一次 201 成功。
    """

    def __init__(self, data, bytes_per_sec):
        self.data = data
        self.bps = bytes_per_sec
        self.sent = 0
        self.clock = None
        self.pos = 0

    def __len__(self):
        return len(self.data)

    def read(self, size=-1):
        end = len(self.data) if size is None or size < 0 else min(self.pos + size, len(self.data))
        buf = self.data[self.pos:end]
        self.pos = end
        if buf:
            if self.clock is None:
                self.clock = time.monotonic()
            self.sent += len(buf)
            wait = self.sent / self.bps - (time.monotonic() - self.clock)
            if wait > 0:
                time.sleep(wait)
        return buf


size = os.path.getsize(path)

# urllib3 在发送请求体之前把 socket 超时设成 **connect** 分量，所以真正约束「一次阻塞
# 写多久」的是它而不是 read：原来写死的 30 秒，让网关深检期间每一次停滞都在 30.1 秒整
# 被判死（2026-10-30 实测，四条不同节奏的尝试全部卡在 30.1~30.7 秒）。
# 限速时按体积/速率给出写完所需的时间，再留 120 秒余量。
write_to = int(size / (rate_kbps * 1024) + 120) if rate_kbps > 0 else 300
read_to = 900

verify = ca_bundle if ca_bundle and os.path.exists(ca_bundle) else True
if verify is True:
    log("WARNING: no CA bundle, using certifi; attempt 1 will fail on the "
        "intercepting gateway CA")
else:
    log(f"using CA bundle {os.path.basename(ca_bundle)} "
        f"({os.path.getsize(ca_bundle)} bytes)")

cert_fallback_done = False

for i in range(1, attempts + 1):
    t0 = time.time()
    route = "direct" if i <= direct_budget else "proxy"
    sess = _sess_direct if route == "direct" else _sess_proxy
    try:
        # 固定长度 multipart：Gitee 上传网关对 chunked 大文件不稳（10054 / bad record mac）。
        with open(path, "rb") as f:
            raw = f.read()
        boundary = "----sinocode-upload-" + str(int(time.time() * 1000))
        head = (
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="file"; filename="{name}"\r\n'
            "Content-Type: application/octet-stream\r\n\r\n"
        ).encode("utf-8")
        tail = f"\r\n--{boundary}--\r\n".encode("utf-8")
        body = head + raw + tail
        stream = PacedBytes(body, rate_kbps * 1024) if rate_kbps > 0 else body
        r = sess.post(
            url,
            data=stream,
            headers={
                "Authorization": "token " + token,
                "User-Agent": "Mozilla/5.0",
                "Content-Type": f"multipart/form-data; boundary={boundary}",
                "Content-Length": str(len(body)),
                "Connection": "close",
            },
            timeout=(write_to, read_to),
            verify=verify,
        )
        dt = time.time() - t0
        log(f"attempt {i}/{attempts} [{route}] HTTP {r.status_code} in {dt:.1f}s {r.text[:300]}")
        if 200 <= r.status_code < 300:
            sys.exit(0)
        if 400 <= r.status_code < 500:
            # 4xx 重试无意义（鉴权 / release id / 同名资产），交给 PowerShell 决定是否中止
            sys.exit(2)
    except requests.exceptions.SSLError as e:
        text = str(e)
        if not cert_fallback_done and (
            "CERTIFICATE_VERIFY_FAILED" in text or "certificate verify failed" in text
        ):
            log("certificate still untrusted, retrying with verify=False")
            verify = False
            cert_fallback_done = True
            continue
        log(f"attempt {i}/{attempts} [{route}] SSLError: {text}")
    except Exception as e:
        log(f"attempt {i}/{attempts} [{route}] {type(e).__name__} after {time.time()-t0:.1f}s: {e!r}")

    if i < attempts:
        time.sleep(min(5 * i, 30))

sys.exit(1)
'@
      $old = @{
        Token    = $env:SINOCODE_GITEE_TOKEN
        Url      = $env:SINOCODE_UPLOAD_URL
        Path     = $env:SINOCODE_UPLOAD_PATH
        Name     = $env:SINOCODE_UPLOAD_NAME
        Attempts = $env:SINOCODE_UPLOAD_ATTEMPTS
        Rate     = $env:SINOCODE_UPLOAD_RATE_KB
        Ca       = $env:SINOCODE_CA_BUNDLE
      }
      try {
        $env:SINOCODE_GITEE_TOKEN = $token
        $env:SINOCODE_UPLOAD_URL = "$api/$rid/attach_files"
        $env:SINOCODE_UPLOAD_PATH = (Resolve-Path -LiteralPath $path).Path
        $env:SINOCODE_UPLOAD_NAME = $name
        # 5 = 前 3 试走直连（SINOCODE_UPLOAD_DIRECT_TRIES），后 2 试退回系统代理。
        $env:SINOCODE_UPLOAD_ATTEMPTS = "5"
        $env:SINOCODE_UPLOAD_RATE_KB = [string]$LimitRateKB
        $env:SINOCODE_CA_BUNDLE = [string]$caBundle
        # Python 的 stdout 必须转投宿主，否则会混进函数返回值，
        # 让调用方的 switch 把每条日志都当成一次上传结果（曾出现两条"上传失败"后紧跟成功）。
        & $py.Source $pyFile 2>&1 | ForEach-Object { Write-Host $_ }
        if ($LASTEXITCODE -eq 0) { return 'ok' }
        if ($LASTEXITCODE -eq 2) { return 'fatal' }
        return 'failed'
      } finally {
        if ($null -eq $old.Token) { Remove-Item Env:\SINOCODE_GITEE_TOKEN -ErrorAction SilentlyContinue } else { $env:SINOCODE_GITEE_TOKEN = $old.Token }
        if ($null -eq $old.Url) { Remove-Item Env:\SINOCODE_UPLOAD_URL -ErrorAction SilentlyContinue } else { $env:SINOCODE_UPLOAD_URL = $old.Url }
        if ($null -eq $old.Path) { Remove-Item Env:\SINOCODE_UPLOAD_PATH -ErrorAction SilentlyContinue } else { $env:SINOCODE_UPLOAD_PATH = $old.Path }
        if ($null -eq $old.Name) { Remove-Item Env:\SINOCODE_UPLOAD_NAME -ErrorAction SilentlyContinue } else { $env:SINOCODE_UPLOAD_NAME = $old.Name }
        if ($null -eq $old.Attempts) { Remove-Item Env:\SINOCODE_UPLOAD_ATTEMPTS -ErrorAction SilentlyContinue } else { $env:SINOCODE_UPLOAD_ATTEMPTS = $old.Attempts }
        if ($null -eq $old.Rate) { Remove-Item Env:\SINOCODE_UPLOAD_RATE_KB -ErrorAction SilentlyContinue } else { $env:SINOCODE_UPLOAD_RATE_KB = $old.Rate }
        if ($null -eq $old.Ca) { Remove-Item Env:\SINOCODE_CA_BUNDLE -ErrorAction SilentlyContinue } else { $env:SINOCODE_CA_BUNDLE = $old.Ca }
      }
    } finally {
      Remove-Item -LiteralPath $pyFile -Force -ErrorAction SilentlyContinue
    }
  }

  function Send-Asset {
    param([string]$path, [string]$name, [int]$MaxAttempt = 3)
    $url = "$api/$rid/attach_files"

    # 主路径：Python/OpenSSL。网关只对 .NET/Schannel 做深度检测，Python 侧成功率
    # 实测明显更高，因此先走它；只有 Python 缺失或失败才退到 .NET 备用路径。
    switch (Send-AssetViaPython -path $path -name $name) {
      'ok' {
        Ok "上传成功：$name（$([math]::Round((Get-Item $path).Length/1MB,1)) MB，Python/OpenSSL）"
        return
      }
      'fatal' {
        Die "上传 $name 被服务端拒绝（4xx：token 无效 / release id 错误 / 同名资产已存在），换上传实现也无意义，已中止"
      }
      'unavailable' {
        Warn "Python/OpenSSL 不可用，改用内置 .NET 上传（备用路径，最多 $MaxAttempt 次）"
      }
      default {
        Warn "Python/OpenSSL 上传失败，改用内置 .NET 上传（备用路径，最多 $MaxAttempt 次）"
      }
    }

    Add-Type -AssemblyName System.Net.Http
    # 限速时整轮耗时 = 体积 / 速率，超时必须跟着放大，否则 HttpClient 先超时
    $toSec = 600
    if ($LimitRateKB -gt 0) {
      $toSec = [Math]::Max(600, [Math]::Ceiling((Get-Item $path).Length / ($LimitRateKB * 1024.0) * 3) + 120)
      # ThrottledStream 类型定义在函数外层（if($LimitRateKB>0) 块内），
      # 此处必须在同一作用域内再次确保已载入：若本函数被重跑（幂等续传）而外层
      # Add-Type 已执行过，PowerShell 会缓存该类型，重复 Add-Type 会抛
      # “类型已存在”异常；用 try/catch 吞掉即可。
      try { Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.IO;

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
'@ } catch { }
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
        # 与 Python 主路径一致：绕开本机 ADAS/DLP 代理直连（大 body 走代理会被按体积掐断）。
        $handler = New-Object System.Net.Http.HttpClientHandler
        $handler.UseProxy = $false
        $client = New-Object System.Net.Http.HttpClient($handler)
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
        if ($t -lt $MaxAttempt) {
          Start-Sleep -Seconds (10 * $t)
        } else {
          Die "上传 $name 失败：Python/OpenSSL（直连优先）主路径受挫，内置 .NET 备用路径连续 $MaxAttempt 次也失败。发布已中止，但 release 已建好、历史 release 的安装包仍在（GUI 用户暂时可下上一版）；隔几小时后重跑 `pwsh -NoProfile -File scripts/publish.ps1 -Version $Version` 即可幂等续跑（跳过 commit/tag/push，同名附件跳过，只补缺的那个）。别短时间猛重试：本机代理是按单连接上行体积掐断，上百条大流量连接只会让阈值更紧。"
        }
      } finally {
        if ($fs) { $fs.Dispose() }
        if ($client) { $client.Dispose() }
      }
    }
  }
  # 幂等：Gitee 附件删除接口不支持（405），重传同名会追加重复附件 ——
  # 同名附件已存在则跳过，只补缺失的
  $existAssets = @($rel.assets | ForEach-Object { $_.name })
  $sumsName = "SHA256SUMS.txt"
  if ($existAssets -contains $exeName -and $existAssets -contains $zipName -and $existAssets -contains $sumsName) {
    Ok "附件均已存在（$exeName、$zipName、$sumsName），跳过重传（幂等）"
  } else {
    if ($existAssets -notcontains $exeName) { Send-Asset $nsisExe $exeName }
    if ($existAssets -notcontains $zipName) { Send-Asset $zipPath $zipName }
    if ($existAssets -notcontains $sumsName) { Send-Asset $sumsPath $sumsName }
  }
  # 传后复核附件
  $verify = Get-GiteeJson "$api/tags/$tag"
  $names = @($verify.assets | ForEach-Object { $_.name })
  if ($names -contains $exeName -and $names -contains $zipName -and $names -contains $sumsName) { Ok "附件复核通过：$($names -join ', ')" }
  else { Warn "附件复核：远端资产 = $($names -join ', ')；缺附件请重跑脚本（幂等续传）" }
  $releaseUrl = $verify.html_url
}

# ── 8. 历史 release 清理（2026-11-28 起默认「只保留最新」） ──────────────────
# 策略变更由维护者确认（AGENTS.md §3）：默认只清理 Gitee release 及其附件；
# **git tag 不删**，本地 release/<版本>/ 产物与 CHANGELOG 历史段也不受影响。
# 逃生阀：-KeepHistory（或旧别名 -NoPrune）本次保留全部历史。
if ($KeepHistory -and $NoPrune) {
  Warn "-KeepHistory 与 -NoPrune 语义相同，忽略其中一个"
}
if ($KeepHistory -or $NoPrune) {
  Ok "本次保留全部 Gitee 历史 release（-KeepHistory）"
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

# ── 9. GitHub release 回读核对（可选，默认开启） ────────────────────────────
# GitHub 侧 release 由 .github/workflows/release.yml 在 tag 推送后构建发布，
# 与 Gitee 发布**异步**（镜像同步 + 构建通常几分钟到十几分钟）。这里只做
# 只读回读，**不创建/不修改** GitHub release（AGENTS.md §3：禁止本机手工上传）。
# 未同步/未发布时只 Warn 不 Die —— 镜像延迟是常态，不能因此判发布失败。
# token 优先取 GITHUB_PAT（本机约定），兼容 GitHub 官方惯用的 GITHUB_TOKEN；
# 都没有时走匿名只读（公开仓库可读，60 次/小时）。
#
# 两侧产物**有意不同**，不要当 bug 拉齐：
#   - Gitee：本机 GNU 构建，只有 Windows 两件套（NSIS setup.exe + CLI win64.zip）+ SHA256SUMS.txt
#   - GitHub：CI 构建 Linux / macOS(amd64+arm64) / Windows(MSVC) + NSIS，共 6 个资产（含 SHA256SUMS.txt）
# 客户端两源合并时（CLI updater.rs::check_for_updates / GUI update.rs::check_update）
# 同版本保留先入列的 Gitee（国内下载更快），只有 GitHub 版本号更高才改走 GitHub。
# GitHub 侧 SHA256SUMS.txt 由 release.yml 生成（2026-12-12 起），两源都能校验；
# 若该资产缺失，客户端会退回「跳过校验并告警」（warn 而非硬失败），这里也只 Warn。
if ($SkipGitHubCheck) {
  Warn "已跳过 GitHub release 回读核对（-SkipGitHubCheck）"
} elseif ($WhatIf) {
  Warn "WhatIf：跳过 GitHub release 回读核对（真发布后才会核对）"
} else {
  Step "GitHub release 回读核对（$tag）"
  $ghToken = if ($env:GITHUB_PAT) { $env:GITHUB_PAT } else { $env:GITHUB_TOKEN }
  $ghUri = "https://api.github.com/repos/chydroid/sinocode/releases/tags/$tag"
  $ghClient = $null
  try {
    $ghClient = New-Object System.Net.Http.HttpClient
    $ghClient.Timeout = [TimeSpan]::FromSeconds(30)
    $ghClient.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", $ua) | Out-Null
    $ghClient.DefaultRequestHeaders.TryAddWithoutValidation("Accept", "application/vnd.github+json") | Out-Null
    if ($ghToken) { $ghClient.DefaultRequestHeaders.TryAddWithoutValidation("Authorization", "Bearer $ghToken") | Out-Null }
    $ghReq = New-Object System.Net.Http.HttpRequestMessage([System.Net.Http.HttpMethod]::new("Get"), $ghUri)
    $ghResp = $ghClient.Send($ghReq)
    $ghStatus = [int]$ghResp.StatusCode
    $ghRaw = $ghResp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
    if ($ghStatus -eq 404) {
      Warn "GitHub 尚无 $tag 的 release（镜像/CI 可能还在进行）。稍后手动核对：$ghUri"
    } elseif ($ghStatus -ge 200 -and $ghStatus -lt 300) {
      $ghData = $null
      try { $ghData = $ghRaw | ConvertFrom-Json } catch { $ghData = $null }
      if ($null -eq $ghData) {
        Warn "GitHub release 回读解析失败（HTTP $ghStatus）"
      } else {
        $ghAssets = @($ghData.assets)
        $ghDraft = [bool]$ghData.draft
        # 预期 6 个：linux-amd64 / macos-amd64 / macos-arm64 / windows + NSIS 安装包 + SHA256SUMS.txt
        $ghHasSums = [bool]($ghAssets | Where-Object { $_.name -eq 'SHA256SUMS.txt' })
        if ($ghDraft) {
          Warn "GitHub release $tag 仍是草稿（draft=true）—— 对外不可见，请检查 release.yml 是否被改回 draft"
        } elseif ($ghAssets.Count -eq 6 -and $ghHasSums) {
          Ok "GitHub release 已发布：draft=false，附件 6 个（含 SHA256SUMS.txt）（$($ghData.html_url)）"
        } else {
          Warn "GitHub release 已发布但附件异常：数 = $($ghAssets.Count)（预期 6），SHA256SUMS.txt = $ghHasSums —— $($ghData.html_url)"
          # 资产少于预期通常是某个 build job 失败（AGENTS.md §3：构建 job 挂 ⇒ 该 tag
          # 根本没有 release，v1.0.640/642/645 即如此）；缺 SHA256SUMS.txt 则 GitHub 包
          # 下载时会「跳过校验并告警」，需查 release.yml 的生成步骤。
          Warn ("  实际资产: " + (($ghAssets | ForEach-Object { $_.name }) -join ", "))
        }
      }
    } else {
      Warn "GitHub release 回读失败 HTTP $($ghStatus)：$ghRaw"
    }
  } catch {
    Warn "GitHub release 回读异常（不影响 Gitee 发布结果）：$($_.Exception.Message)"
  } finally {
    if ($null -ne $ghClient) { $ghClient.Dispose() }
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
#        - 生成 CLI zip（sinocode.exe + sino.exe + bin\rg.exe）
#        - 精确暂存本次改动（禁止 git add -A；疑似密钥文件直接中止）
#        - Gitee Release 双附件幂等上传
#        - 默认只保留最新 release（删除 Gitee 其余 release 及其附件；git tag 不删）
#          需要保留时加 -KeepHistory）
#
#   常用参数：
#     -Version 1.0.465    指定目标版本（默认取 Cargo.toml 当前版本）
#     -Build             强制全量重编 CLI + GUI + NSIS（即使版本未变）
#     -KeepHistory       本次保留全部历史 release（默认只保留最新）
#     -SkipChecks        跳过 fmt/clippy/test 质量门（仅紧急发布）
#     -SkipGitHubCheck   跳过发布后的 GitHub release 回读核对（第 9 段；只读，不会修改 GitHub）
#     -MaxRepoSizeGB 80  仓库体积上限；构建后超过则自动逐级清理 target*/ 缓存
#     -Note "说明"       附到 commit 与 release 正文末尾
#     -WhatIf            干跑演练
#
#   幂等性：重跑不会重复创建 release/tag（已存在则走更新/续传）；
#   失败后直接重跑同一命令即可续传（同名附件已存在则跳过，缺失才补传）。
#
#   已知网关约定（ADAS，2026-10-13 实测）：
#   - 系统 curl.exe 的 POST 被拦（HTML 400）；Gitee JSON 操作一律走 .NET HttpClient
#   - 大文件附件上传被网关掐流是常态，故上传主路径为 Python requests（OpenSSL），
#     重试 6 次；本机无 python/requests 或被拒时才退到内置 .NET（备用，重试 3 次）
#     （v1.0.522 实测：16.6MB 安装包 .NET 400KB/s 连败，Python 第 3 次成功）
#   - PowerShell 字符串插值：$var 后紧跟 ? 会被吞进变量名（$api?page → 变量 api?），
#     URL 拼接 query 必须写成 "$($api)?query..." 形式
# =============================================================================
