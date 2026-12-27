# =============================================================================
# SinoCode 提交 / 版本同步 / 发布脚本（GitHub 唯一发行源，2026-12-22 起）
#
# 用法：
#   pwsh scripts/publish.ps1                      # 默认：提交并推送 Cargo.toml 当前版本
#   pwsh scripts/publish.ps1 -Version 1.0.465    # 指定版本（会顺带 bump Cargo.toml + sync-version）
#   pwsh scripts/publish.ps1 -WhatIf             # 只读演练：打印计划，不改任何文件/不发布
#   pwsh scripts/publish.ps1 -SkipChecks         # 跳过质量门（fmt/CI 对等预检/test），仅紧急发布使用
#   pwsh scripts/publish.ps1 -SkipGitHubCheck    # 跳过发布后的 GitHub release 回读核对
#   pwsh scripts/publish.ps1 -WatchActions       # 推送后持续跟踪 GitHub Actions 直到成功/失败
#   pwsh scripts/publish.ps1 -OnlyPaths a,b      # 多 Agent 共享工作树时只提交指定路径
#                                                #   （版本同步产物自动纳入；不传则提交全部改动）
#
# 流程：
#   1. 预检：仓库 / 分支 / 工作树 / 版本
#   1.5 质量门：改动文件 rustfmt + CI 对等预检（scripts/preflight.ps1：
#       clippy -D warnings / extension-wasm / Linux cfg / 契约门禁）+ 测试 +
#       前端 typecheck/test + 源码体积棘轮，任一失败即中止
#   2/3. 版本同步：Cargo.toml → tauri.conf.json / package.json / package-lock.json /
#       README 徽章（sync-version.ps1），并刷新 Cargo.lock
#   4. 清理历史发布临时目录（%TEMP%\sinocode_pub_*）
#   5. 精确暂存本次改动 → commit → tag → push（origin = Gitee；禁止 git add -A；
#       -OnlyPaths 可限定范围）
#   6. GitHub release 回读核对（只读，默认开启）：tag 经 Gitee → GitHub 单向同步后，
#      由 .github/workflows/release.yml 构建并发布 Linux / macOS(amd64+arm64) /
#      Windows CLI、Windows NSIS 安装包与 SHA256SUMS.txt（共 6 个资产）。
#   6.5 -WatchActions（可选）：调用 scripts/watch-release.ps1 轮询 Release/CI run，
#      失败即时打印失败 job/step 并以非零码退出（供修复后发新补丁版本）；
#      不加开关时也可事后单独运行 watch-release.ps1 跟踪任意 tag。
#
# 2026-12-22 迁移说明（维护者决定）：
#   - Gitee 仅保留源码与 tag 同步，不再上传任何 release 安装包；本脚本已移除
#     Gitee Release 创建/附件上传/历史清理，也不再在本地构建 GNU CLI / NSIS 包
#     （旧发布时 Gitee 网关会频繁 RST/重置连接，v1.0.681 只传上安装包、缺 CLI zip
#     与 SHA256SUMS，详见 CHANGELOG）。
#   - 发行包统一由 GitHub Actions release.yml 构建发布；不要在脚本里手工上传
#     本机产物到 GitHub（会与 CI 争抢同 tag 资产名）。
#   - 旧参数 -Build / -KeepHistory / -NoPrune / -LimitRateKB
#     仅为兼容旧命令保留，已忽略。-MaxRepoSizeGB 自 2026-12-27 起重新生效：
#     作为仓库体积闸门阈值（默认 80 GB，发布时检查并自动清理）。
# =============================================================================
[CmdletBinding()]
param(
  [string]$Version = "",       # 留空 = 自动取 Cargo.toml 当前版本（唯一事实源），避免默认值写死导致版本回退
  [string]$Note = "",
  [switch]$SkipChecks,     # 跳过质量门（fmt/CI 对等预检/test），仅紧急发布使用
  [switch]$WhatIf,
  [switch]$SkipGitHubCheck,  # 跳过发布后的 GitHub release 回读核对（默认开启）
  [switch]$WatchActions,     # 推送后持续跟踪 GitHub Actions 执行结果（watch-release.ps1，只读）
  # 多 Agent 共享工作树专用：只提交指定路径（+ 版本同步自动产物）。不给就是旧行为
  # （全量提交）；工作树里有同事未提交改动时**必须**给，否则别人的代码会被卷进
  # release commit 并被打上 tag（AGENTS.md §4：禁止 git add -A / 只提交自己改的文件）。
  [string[]]$OnlyPaths = @(),
  [string]$Branch = "master",
  # ── 已退役参数（兼容旧调用，避免旧命令/旧文档直接报 unknown parameter）──
  [switch]$Build,          # 已忽略：不再本地构建/打包，发行包由 GitHub Actions 构建
  [switch]$KeepHistory,    # 已忽略：Gitee Release 已停用，无历史 release 可清理
  [switch]$NoPrune,        # 已忽略：-KeepHistory 旧别名
  [int]$LimitRateKB = 0,   # 已忽略：不再向 Gitee 上传附件
  [double]$MaxRepoSizeGB = 80  # 仓库体积闸门阈值（GB）：发布时超标自动逐级清理，清完仍超标即中止（2026-12-27 重新接线）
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

$legacyFlags = @()
if ($Build) { $legacyFlags += '-Build' }
if ($KeepHistory) { $legacyFlags += '-KeepHistory' }
if ($NoPrune) { $legacyFlags += '-NoPrune' }
if ($LimitRateKB -ne 0) { $legacyFlags += '-LimitRateKB' }
if ($legacyFlags.Count -gt 0) {
  Warn "已忽略退役参数：$($legacyFlags -join ' ')（本地打包 / Gitee Release 已停止，发行包由 GitHub Actions release.yml 构建）"
}

# -Version 留空 → 自动采用 Cargo.toml 当前版本（唯一事实源），避免默认值写死造成版本回退。
# 必须在此处（$tag 计算之前）解析，否则后续字符串变量会用空值定型。
if ([string]::IsNullOrWhiteSpace($Version)) {
  $Version = [regex]::Match([System.IO.File]::ReadAllText((Join-Path $repoRoot "Cargo.toml"), [System.Text.Encoding]::UTF8), '(?s)\[workspace\.package\].*?version\s*=\s*"([^"]+)"').Groups[1].Value
  if (-not $Version) { Die "Cargo.toml 缺少 [workspace.package].version，且未显式指定 -Version" }
  Write-Host "[OK] -Version 未指定，自动采用 Cargo.toml 当前版本 $Version" -ForegroundColor Green
}

$ghOwner = "chydroid"
$ghRepo  = "sinocode"
$tag     = "v$Version"
$releaseUrl = "https://github.com/$ghOwner/$ghRepo/releases/tag/$tag"
$ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36"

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
Step "预检：仓库 / 分支 / 工作树 / 版本"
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
  # third_party/ vendor 目录保持上游源码逐字节一致（本地补丁最小化、可对照上游
  # 哈希核验），不按本仓 rustfmt 口径改写；CI 的 cargo fmt 只走 workspace 成员，
  # 不遍历 patch.crates-io 的 vendor 目录（tao/dingtalk/wecom 三个先例同此）。
  $changedRs = @(Get-ChangedPaths | Where-Object {
      (Test-OwnPath $_) -and $_ -like '*.rs' -and $_ -notmatch '^third_party/' -and (Test-Path -LiteralPath $_ -PathType Leaf)
    })
  if ($changedRs.Count -eq 0) {
    Ok "无改动的 .rs 文件，跳过 rustfmt 检查"
  } else {
    $fmtIssues = @()
    foreach ($f in $changedRs) {
      # edition 必须取该文件所属 crate 的 Cargo.toml：edition 2024 的 vendor/成员
      # 用 let chains，硬编码 --edition 2021 会把合法代码报成解析错误（假阳性）。
      $edition = '2021'
      $dir = Split-Path -Parent (Resolve-Path -LiteralPath $f)
      while ($dir -and -not (Test-Path (Join-Path $dir 'Cargo.toml'))) {
        $parent = Split-Path -Parent $dir
        if ($parent -eq $dir) { break }
        $dir = $parent
      }
      if ($dir -and (Test-Path (Join-Path $dir 'Cargo.toml'))) {
        $m = Select-String -LiteralPath (Join-Path $dir 'Cargo.toml') -Pattern '^\s*edition\s*=\s*"(\d+)"' | Select-Object -First 1
        if ($m) { $edition = $m.Matches[0].Groups[1].Value }
      }
      $out = & rustfmt --edition $edition --check $f 2>&1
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
  #    上的 cfg 死代码就是这样漏过质量门的。fmt 已在上一步按改动行检查，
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

# ── 1.6 仓库体积闸门（80 GB 硬约束，2026-12-27 重新接线）─────────────────────
# 维护者约束：仓库总占用不得超过 80 GB，发布时必须检查并执行清理。
# 历史：旧流程「构建完调 -Guard」在 2026-12-22 发行源迁移（不再本地构建）时
# 被一并断线，注释却仍宣称闸门存在——仓库堆到 376 GB 才被发现。现在闸门
# 独立于质量门（-SkipChecks 也不跳过），放在测试之后：测试刚重建的缓存一并清。
# 清理只碰可再生构建产物（target*/incremental/deps 等），源码保护由
# clean-build-cache.ps1 的 Assert-AllowedDeletePath 兜底。
Step "仓库体积闸门：≤ $MaxRepoSizeGB GB（超标自动逐级清理）"
if ($WhatIf) {
  Warn "WhatIf：将执行 clean-build-cache.ps1 -Guard -LimitGB $MaxRepoSizeGB（超标逐级升档清理）"
  Warn "WhatIf：清理后用 -MeasureOnly 复核，仍超 $MaxRepoSizeGB GB 即中止发布"
} else {
  & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'clean-build-cache.ps1') -Guard -LimitGB $MaxRepoSizeGB
  if ($LASTEXITCODE -ne 0) { Die "体积闸门清理脚本执行失败，禁止发布" }
  & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'clean-build-cache.ps1') -MeasureOnly -LimitGB $MaxRepoSizeGB
  if ($LASTEXITCODE -ne 0) { Die "清理后仓库仍超过 $MaxRepoSizeGB GB，禁止发布（剩余为源码/.git/node_modules，需人工核实处置）" }
  Ok "仓库体积闸门通过（≤ $MaxRepoSizeGB GB）"
}

# ── 2/3. 版本同步（坑 A：Cargo.toml 唯一事实源，自动 bump + sync + package-lock） ──
# Cargo.toml [workspace.package].version 是唯一事实源：
#   1) 与目标版本不符 → 先 bump Cargo.toml
#   2) 跑 scripts\sync-version.ps1 同步 tauri.conf.json / package.json / README 徽章
#      （sync-version.ps1 不覆盖 gui\package-lock.json）
#   3) 单独按精确旧版本号替换 package-lock.json（顶层 + packages[""] 两处）
#   4) 刷新 Cargo.lock（workspace 成员版本号变化必须入锁，否则 CI --locked 101）
#   5) 复核六处一致（含中英文 README），不一致即中止
$cargoRaw = [System.IO.File]::ReadAllText((Join-Path $repoRoot "Cargo.toml"), [System.Text.Encoding]::UTF8)
$cargoVer = [regex]::Match($cargoRaw, '(?s)\[workspace\.package\].*?version\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $cargoVer) { Die "Cargo.toml 缺少 [workspace.package].version" }
$VersionBumped = ($cargoVer -ne $Version)

if ($WhatIf) {
  if ($VersionBumped) {
    Warn "WhatIf：将把 Cargo.toml $cargoVer -> $Version，再运行 sync-version.ps1"
    Warn "WhatIf：sync-version.ps1 将同步 tauri.conf.json / package.json / README 徽章为 $Version"
    Warn "WhatIf：另将单独同步 gui\package-lock.json（sync-version.ps1 不覆盖它）为 $Version"
    Warn "WhatIf：将运行 cargo metadata --offline 刷新 Cargo.lock"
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
  # 刷新 Cargo.lock：本地不再构建 CLI/NSIS，版本 bump 之后必须显式让 cargo 重解析
  # workspace 成员版本号；否则 tag 里的 Cargo.lock 仍是旧版本，CI 的
  # `cargo metadata --locked` 直接失败。--offline 禁止访问网络。
  & cargo metadata --offline --format-version 1 | Out-Null
  if ($LASTEXITCODE -ne 0) { Die "刷新 Cargo.lock 失败（cargo metadata --offline）" }
  Ok "Cargo.lock 已随版本刷新"
  # 复核六处一致（README.md 英文 / README.zh-CN.md 中文）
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

# CHANGELOG 版本段守卫：release.yml 用 awk 从 CHANGELOG.md 取 `## [<版本>]` 段
# 作为 GitHub Release 正文；若顶部仍是 `## [Unreleased]` 或漏写版本段，发布出的
# release 正文只剩头尾（v1.0.683 实测：段名写成 [Unreleased]，正文缺 changelog）。
# 必须在提交/tag 前拦截，否则 tag 冻结后再改 CHANGELOG 也无法重生成正文。
$changelogPath = Join-Path $repoRoot "CHANGELOG.md"
$changelogText = [System.IO.File]::ReadAllText($changelogPath, [System.Text.Encoding]::UTF8)
if ($changelogText -notmatch ("(?m)^## \[" + [regex]::Escape($Version) + "\]")) {
  if ($WhatIf) {
    Warn "WhatIf：CHANGELOG.md 缺少 ## [$Version] 版本段（真发布将中止；GitHub Release 正文取该段）"
  } else {
    Die "CHANGELOG.md 缺少 ## [$Version] 版本段：release.yml 的 GitHub Release 正文按该段生成，缺段会得到空正文。请把 CHANGELOG.md 顶部改为 `## [$Version] — 日期` 后重试"
  }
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
# 只清历史发布工作目录（%TEMP%\sinocode_pub_*）；.sinocode 下的构建脚本与日志按需保留，不动
$tmpDirs = @(Get-ChildItem "$env:TEMP\sinocode_pub_*" -ErrorAction SilentlyContinue)
if ($tmpDirs.Count -eq 0) { Ok "无 sinocode_pub_* 临时目录需要清理" }
elseif ($WhatIf) { Warn "WhatIf：将删除 $($tmpDirs.Count) 个临时目录：$($tmpDirs.FullName -join ', ')" }
else {
  $tmpDirs | ForEach-Object { Remove-Item $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }
  Ok "已清理 $($tmpDirs.Count) 个临时目录"
}

# ── 5. git 提交 / tag / 推送 ────────────────────────────────────────────────
Step "git 提交 / tag $tag / push（Gitee 源码远端）"
if ($WhatIf) {
  Warn "WhatIf：本地打包与 Gitee Release 上传已退役；推送 tag 后由 GitHub Actions release.yml 构建并发布全部发行包"
}
$headRev = (Inv-Git rev-parse HEAD).Trim()
$tagList = (& git tag --list $tag)
$tagExists = (@($tagList) -join "").Trim() -eq $tag
if ($tagExists) {
  $tagRev = (Inv-Git rev-parse $tag).Trim()
  if ($tagRev -ne $headRev) {
    # 提交前 tag 不指向 HEAD：本次若产生新提交（发布内容有改动），tag 会在提交后
    # 前移到新 HEAD（见下方对齐逻辑）；若最终没产生新提交则仍是残留 tag，届时中止。
    # 旧实现的检查发生在 commit 之前，导致「已有 tag + 本次提交」时 tag 留在旧提交上，
    # release 的源码归档停留在旧提交。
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
  # 质量门「开始后」才出现的改动一律留给下一个版本。
  $stagePaths = @($changed)
  # Cargo.lock 是版本 bump 的确定性产物（步骤 2/3 已用 cargo metadata 刷新）——
  # 必须随 release 提交，否则 tag 上的 tree 里 Cargo.toml=新版本、Cargo.lock=旧版本，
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
    Warn "质量门期间出现的新改动（本次不提交，留待下个版本）：$($lateArrivals -join ', ')"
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
    # 用 -- @staged 把 commit 限定在本次暂存的路径清单上：索引里若残留他人
    # 预先 add 的条目（多 Agent 共享工作树），不会被打进发布提交；默认模式
    # （无 -OnlyPaths）下 $stagePaths 已含全部改动，行为与全量提交一致（§3）。
    Inv-Git commit -m $msg -- @staged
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
    # 否则 release 的源码归档停留在旧提交上。
    Inv-Git tag -f $tag $headRev
    $tagForce = $true
    Ok "已前移 tag $tag：$tagRev → $headRev"
  }
  Inv-Git push origin $Branch
  Ok "已推送 $Branch"
  if ($tagForce) { Inv-Git push -f origin $tag } else { Inv-Git push origin $tag }
  Ok "已推送 tag $tag"
}

# ── 6. GitHub release 回读核对（可选，默认开启） ────────────────────────────
# 发行包由 .github/workflows/release.yml 在 tag 推送后构建发布：本地只推 Gitee，
# 代码含 tag 经 Gitee 单向同步到 GitHub（chydroid/sinocode）后触发 Actions。
# 与推送**异步**（镜像同步 + 构建通常几分钟到十几分钟）。这里只做只读回读，
# **不创建/不修改** GitHub release（AGENTS.md §3：禁止本机手工上传）。
# 未同步/未发布时只 Warn 不 Die —— 镜像/CI 延迟是常态，不能因此判发布失败。
# token 优先取 GITHUB_PAT（本机约定），兼容 GitHub 官方惯用的 GITHUB_TOKEN；
# 都没有时走匿名只读（公开仓库可读，60 次/小时）。
#
# GitHub release 预期 6 个资产：Linux amd64 tar.gz、macOS amd64/arm64 tar.gz、
# Windows CLI zip、NSIS 安装包、SHA256SUMS.txt。SHA256SUMS.txt 由 release.yml
# 生成；若该资产缺失，客户端会退回「跳过校验并告警」（warn 而非硬失败），这里也只 Warn。
if ($SkipGitHubCheck) {
  Warn "已跳过 GitHub release 回读核对（-SkipGitHubCheck）"
} elseif ($WhatIf) {
  Warn "WhatIf：跳过 GitHub release 回读核对（真发布后才会核对）"
} else {
  Step "GitHub release 回读核对（$tag）"
  $ghToken = if ($env:GITHUB_PAT) { $env:GITHUB_PAT } else { $env:GITHUB_TOKEN }
  $ghUri = "https://api.github.com/repos/$ghOwner/$ghRepo/releases/tags/$tag"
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
        if ($ghData.html_url) { $releaseUrl = [string]$ghData.html_url }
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
    Warn "GitHub release 回读异常（不影响源码/tag 推送结果）：$($_.Exception.Message)"
  } finally {
    if ($null -ne $ghClient) { $ghClient.Dispose() }
  }
}

# ── 6.5 Actions 执行结果跟踪（-WatchActions，可选） ─────────────────────────
# 一次性回读只能看到「此刻还没有 release」；构建 job 失败（v1.0.640/642/645
# 即整 tag 无 release）与镜像同步停滞在回读里都表现为 404 Warn。加 -WatchActions
# 后持续轮询 Release/CI run：失败即时打印失败 job/step 并以非零码退出，
# 供上层（人或 Agent）着手修复后发新补丁版本。全程只读，不重跑/不上传。
if ($WatchActions) {
  if ($WhatIf) {
    Warn "WhatIf：跳过 Actions 跟踪（真发布后 watch-release.ps1 才会轮询 $tag）"
  } else {
    Step "GitHub Actions 执行结果跟踪（$tag）"
    & pwsh (Join-Path $PSScriptRoot 'watch-release.ps1') -Tag $tag
    $watchCode = $LASTEXITCODE
    if ($watchCode -ne 0) {
      Warn "Actions 跟踪未通过（exit=$watchCode）：按上方失败 job/step 修复根因后，用 publish.ps1 发新补丁版本；不要重推同 tag。"
      exit $watchCode
    }
  }
}

# ── 完成 ────────────────────────────────────────────────────────────────────
$sw.Stop()
Step "完成"
if ($WhatIf) {
  Write-Host "以上为 WhatIf 演练计划（耗时 $([math]::Round($sw.Elapsed.TotalSeconds,1))s）。确认无误后去掉 -WhatIf 重新执行即可真发布。" -ForegroundColor Green
} else {
  Write-Host "v$Version 源码与 tag 已推送（Gitee → GitHub 同步后由 release.yml 构建发布），耗时 $([math]::Round($sw.Elapsed.TotalMinutes,1)) 分钟。" -ForegroundColor Green
  Write-Host "Release 地址（GitHub）：$releaseUrl" -ForegroundColor Green
}

# =============================================================================
# 复用说明（下次发布一条命令）
#
#   1. 完成代码改动，并在 CHANGELOG.md 顶部写好 [新版本] 段
#   2. pwsh scripts\publish.ps1 -WhatIf      # 干跑：打印完整发布计划
#                                            #  （版本 bump/git/回读），不改任何文件
#   3. 确认计划无误后：
#      pwsh scripts\publish.ps1              # 一键真发布（自动：
#        - Cargo.toml bump + sync-version + package-lock + Cargo.lock 同步
#        - 精确暂存本次改动（禁止 git add -A；疑似密钥文件直接中止）
#        - commit + tag + push 到 Gitee（源码/tag 由 Gitee 单向同步到 GitHub）
#        - 只读回读 GitHub release（由 release.yml 异步构建：6 个资产 + SHA256SUMS.txt）
#
#   常用参数：
#     -Version 1.0.465    指定目标版本（默认取 Cargo.toml 当前版本）
#     -SkipChecks        跳过 fmt/clippy/test 质量门（仅紧急发布）
#     -SkipGitHubCheck   跳过发布后的 GitHub release 回读核对（只读，不会修改 GitHub）
#     -WatchActions      推送后持续跟踪 GitHub Actions（watch-release.ps1）直到成功/失败
#     -Note "说明"       附到 commit 末尾
#     -WhatIf            干跑演练
#     -OnlyPaths a,b     多 Agent 共享工作树时只提交白名单 + 版本同步产物
#
#   幂等性：重跑不会重复创建 tag；已存在且指向 HEAD 则跳过，缺 tag 自动补建。
#   注意：Gitee 不再创建/更新 release，也不上传任何附件；发行包只由 GitHub CI 构建。
# =============================================================================
