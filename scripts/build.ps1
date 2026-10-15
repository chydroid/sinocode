# =============================================================================
# SinoCode 构建脚本
#
# 用法：
#   .\scripts\build.ps1                    # 日常：版本同步 + cargo build --release
#   .\scripts\build.ps1 -WithNsis# 发版：额外打 NSIS 安装包
#   .\scripts\build.ps1 -Release           # 发版全流程：NSIS + CLI zip
#   .\scripts\build.ps1 -SkipVersionSync   # 明确跳过版本同步（不建议）
#
# 内置两道防线（v1.0.435 起，均针对「静默产出错误产物」）：
#   1. 构建前自动 sync-version.ps1，并回读 tauri.conf.json 校验一致性；
#   2. 打NSIS 后校验产物文件名里的版本号 == Cargo.toml 的版本号，不符即失败。
#   背景：tauri.conf.json 版本落后时 Tauri 不报错，会按旧版本号命名并覆盖旧包。
# =============================================================================

param(
    [switch]$SkipClean,  # 跳过自动清理
    [switch]$SkipVersionSync,  # 跳过版本号同步（仅在明确知道自己在做什么时用）
    [switch]$WithNsis,   # 额外打 NSIS 安装包（发版用，约 13~16 分钟）
    [switch]$Release    # 发版全流程：NSIS + CLI zip
)

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
$projectRoot = Split-Path -Parent $projectRoot

# 载入永久删除工具（绕回收站直接释放磁盘空间）
# ⚠ 历史坑见 lib\Permanently.ps1 头部注释：Remove-Item 会把 target/ 搬进
#   回收站，磁盘已用不降 —— 曾 6 天堆出 262 GB 回收站垃圾。
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Definition) "lib\Permanently.ps1")

# =============================================================================
# 第0 步：版本号同步（v1.0.435 起内置）
#
# 为什么必须在这一步、且必须自动做：
#   tauri.conf.json 的 version 落后于根 Cargo.toml 时，Tauri **不会报错**，
#   照样编译出新代码，却让 makensis 按旧版本号命名产物
#   （实测：编译 1.0.435 的代码，产出 SinoCode_1.0.434_x64-setup.exe），
#   并静默覆盖同名旧包 —— 名实不符的包发出去，用户拿到的是错的版本。
#   历史教训见 .workbuddy/memory/2026-10-04.md（当时漏跑 sync-version，
#   后面全错）与 2026-10-06（v1.0.435 发版时踩中，已造成本地旧包报废）。
#
# 单一版本源：根 Cargo.toml [workspace.package].version
# =============================================================================

function Get-SingleSourceVersion {
    $cargoPath = Join-Path $projectRoot "Cargo.toml"
    $txt = [System.IO.File]::ReadAllText($cargoPath, [System.Text.Encoding]::UTF8)
    $m = [regex]::Match($txt, '(?s)\[workspace\.package\](.*?)(?=\n\[|\z)')
    if (-not $m.Success) { throw "根 Cargo.toml 缺少 [workspace.package]" }
    $v = [regex]::Match($m.Groups[1].Value, 'version\s*=\s*"([^"]+)"')
    if (-not $v.Success) { throw "[workspace.package] 缺少 version 字段" }
    return $v.Groups[1].Value
}

$ExpectedVersion = Get-SingleSourceVersion

if ($SkipVersionSync) {
    Write-Host "=== [0/2] 版本同步已按要求跳过（当前期望版本 $ExpectedVersion）===" -ForegroundColor Yellow
} else {
    Write-Host "=== [0/2] 同步版本号（单一源: Cargo.toml = $ExpectedVersion）===" -ForegroundColor Cyan
    $syncScript = Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Definition) "sync-version.ps1"
    if (-not (Test-Path $syncScript)) {
        throw "找不到 sync-version.ps1：$syncScript"
    }
    # 清空 $LASTEXITCODE 再调用。
    #
    # v1.0.437 修复：本行原为
    #     & $syncScript
    #     if ($LASTEXITCODE -ne 0) { throw ... }
    # 但 `$LASTEXITCODE` **只在调用外部可执行文件后**才被赋值；`&` 调用另一个
    # .ps1 脚本属于 PowerShell 内部调用，成功时它保持 $null。
    # 而 `$null -ne 0` 在 PowerShell 里为 **$true** → 同步明明成功（输出了
    # "OK tauri.conf.json: already 1.0.437" 且退出码 0）却被判为失败，
    # 构建在第 0 步就中止。
    #
    # 正确做法：用 try/catch 捕获脚本的 terminating error（throw 会抛），
    # 而不是依赖 $LASTEXITCODE。
    $syncFailed = $false
    try {
        & $syncScript -ErrorAction Stop
    } catch {
        Write-Host "sync-version.ps1 抛出错误：$_" -ForegroundColor Red
        $syncFailed = $true
    }
    if ($syncFailed) { throw "sync-version.ps1 执行失败（详见上方错误）" }
    # 兜底：若脚本内部调用过外部命令（如 git），仍检查其退出码
    if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) {
        throw "sync-version.ps1 失败（exit=$LASTEXITCODE）"
    }

    # 同步后立刻回读校验：宁可在这里失败，也不要到打包后才发现名字不对
    $tauriConf = Join-Path $projectRoot "gui\src-tauri\tauri.conf.json"
    $confTxt = [System.IO.File]::ReadAllText($tauriConf, [System.Text.Encoding]::UTF8)
    $confVer = [regex]::Match($confTxt, '"version"\s*:\s*"([^"]+)"').Groups[1].Value
    if ($confVer -ne $ExpectedVersion) {
        throw "版本同步后仍不一致：tauri.conf.json=$confVer, Cargo.toml=$ExpectedVersion。已中止构建（否则会产出名实不符的安装包）。"
    }
    Write-Host "  OK   tauri.conf.json 已对齐 $ExpectedVersion" -ForegroundColor Green
}

# =============================================================================
# 回收站守护（v1.0.439）
#
# 背景：构建产物一旦被「删除」却进了回收站，磁盘空间一点不降，只是把垃圾
#   搬了个地方。历史实测：6 天内累计向 E:\$RECYCLE.BIN 写入 262.63 GB /
#   523,675 条，E 盘照样 91% 满；单笔删 8 万个文件耗时 4 小时（要给每个文件
#   写 $I 元数据 + 移动）。
#
# 本脚本内的删除全部走 lib\Permanently.ps1（.NET 删除，不经回收站），
# 但**构建链上的第三方程序（cargo 自身清理旧产物、npm/vite、NSIS）不受我们
# 控制**，且实测某些环境（如在受管沙箱里执行）会把任意删除重定向到回收站。
# 因此在构建前后各采样一次回收站条目数，增量超阈值就明确报警 ——
# 让「静默搬垃圾」变成「看得见的告警」。
#
# 只统计顶层条目（每删除一项 = 1 个 $I 元数据 + 1 个 $R 载荷，均在顶层），
# 避免在数万条目的目录上做递归遍历拖慢构建。
# =============================================================================
function Get-RecycleBinEntries {
    param([string]$RootPath)
    try {
        $drive = (Split-Path -Qualifier $RootPath).TrimEnd(':')
        $rb = Join-Path "$drive`:\" '$RECYCLE.BIN'
        if (-not (Test-Path -LiteralPath $rb)) { return 0 }
        $n = 0
        Get-ChildItem -LiteralPath $rb -Directory -Force -ErrorAction SilentlyContinue | ForEach-Object {
            $n += [System.IO.Directory]::GetFileSystemEntries($_.FullName).Length
        }
        return $n
    } catch {
        return -1   # -1 = 无法采样（权限/路径问题），后续跳过比对
    }
}

$rbBefore = Get-RecycleBinEntries -RootPath $projectRoot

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
Write-Host "`n=== [1/2] cargo build --release ===" -ForegroundColor Cyan
Set-Location $projectRoot
cargo build --release

if ($LASTEXITCODE -ne 0) {
    Write-Host "`n=== Build failed (cargo build --release) ===" -ForegroundColor Red
    exit $LASTEXITCODE
}

# =============================================================================
# NSIS 打包（-WithNsis，或 -Release 全流程）
#
# 为什么默认不打：NSIS 全流程在 Windows 上实测 13~16 分钟，而日常开发只需
# cargo build --release。发版时才用 -WithNsis（或 -Release）走完整流程。
#
# 必须在 gui\ 目录下执行 npm run tauri build：
#   在仓库根执行会 panic「Couldn't recognize the current folder as a Tauri project」
#   （历史教训见 .workbuddy/memory/2026-10-04.md 第 5 条）。
# =============================================================================
if ($WithNsis -or $Release) {
    Write-Host "`n=== [2/2] Tauri NSIS 打包 ===" -ForegroundColor Cyan
    Push-Location (Join-Path $projectRoot "gui")
    try {
        npm run tauri build
        if ($LASTEXITCODE -ne 0) {
            Write-Host "`n=== Build failed (tauri build) ===" -ForegroundColor Red
            exit $LASTEXITCODE
        }
    } finally {
        Pop-Location
    }

    # ---- 产物定位（v1.0.475 修复）----------------------------------------
    # 产物目录**不是**固定的 target\release\：
    #   1) .cargo\config.toml 设了 [build] target = "x86_64-pc-windows-gnu"，
    #      cargo 因此把产物写进 target\<triple>\release\；
    #   2) CARGO_TARGET_DIR 被外部脚本覆盖时（本仓库历史用过 target-gnu-cli /
    #      target-gnu-gui），target 根目录本身还会变。
    # 原先硬编码 target\release\... 已真实造成「NSIS 包明明打成功，却在
    # 校验处报未找到预期文件、整个构建 exit 1」。
    $buildTriple = ""
    $cargoCfg = Join-Path $projectRoot ".cargo\config.toml"
    if (Test-Path $cargoCfg) {
        $cfgTxt = [System.IO.File]::ReadAllText($cargoCfg)
        $tm = [regex]::Match($cfgTxt, '(?m)^\s*target\s*=\s*"([^"]+)"')
        if ($tm.Success) { $buildTriple = $tm.Groups[1].Value }
    }

    $targetRoots = @()
    if ($env:CARGO_TARGET_DIR) {
        $tr = $env:CARGO_TARGET_DIR
        if (-not [System.IO.Path]::IsPathRooted($tr)) { $tr = Join-Path $projectRoot $tr }
        $targetRoots += $tr
    }
    foreach ($n in @("target", "target-gnu-cli", "target-gnu-gui")) {
        $targetRoots += (Join-Path $projectRoot $n)
    }
    $nsisDirs = @()
    foreach ($root in $targetRoots) {
        $nsisDirs += $(if ($buildTriple) {
            Join-Path $root "$buildTriple\release\bundle\nsis"
        } else {
            Join-Path $root "release\bundle\nsis"
        })
    }

    # ---- 产物版本号校验（v1.0.435 新增）----------------------------------
    # 兜底防线。版本不同步时 Tauri 不报错、照常编译新代码，只是把包按旧版本号
    # 命名，且静默覆盖同名旧包。这里显式比对「期望版本」与「实际产出的文件名」，
    # 不一致立刻失败 —— 宁可在打包后 1 秒内失败，也不要发出名实不符的包。
    $setupName = "SinoCode_${ExpectedVersion}_x64-setup.exe"
    $setupPath = $null
    $nsisDir = $null
    foreach ($cand in $nsisDirs) {
        if (Test-Path (Join-Path $cand $setupName)) {
            $nsisDir = $cand
            $setupPath = Join-Path $cand $setupName
            break
        }
    }
    if (-not $setupPath) {
        Write-Host "`n!!! 产物校验失败：未找到预期文件" -ForegroundColor Red
        Write-Host "    期望文件名: $setupName" -ForegroundColor Red
        Write-Host "    已查找目录:" -ForegroundColor Red
        foreach ($cand in $nsisDirs) { Write-Host "      $cand" -ForegroundColor Red }
        foreach ($cand in $nsisDirs) {
            if (Test-Path $cand) {
                Write-Host "    实际产出（$cand，注意版本号是否与 $ExpectedVersion 一致）:" -ForegroundColor Red
                Get-ChildItem $cand -Filter "*_x64-setup.exe" |
                    Sort-Object LastWriteTime -Descending |
                    Select-Object -First 5 Name, LastWriteTime, Length |
                    Format-Table -AutoSize | Out-String | Write-Host
            }
        }
        Write-Host "    版本号不同步会让包被命名成旧版本号并覆盖旧包，务必检查 gui\src-tauri\tauri.conf.json" -ForegroundColor Red
        exit 1
    }
    $setup = Get-Item $setupPath
    Write-Host "  OK   产物版本号一致: $($setup.Name) ($([math]::Round($setup.Length/1MB,2)) MiB)" -ForegroundColor Green
} else {
    Write-Host "`n=== [2/2] 跳过 NSIS 打包（发版请加 -WithNsis）===" -ForegroundColor DarkGray
}

if ($Release) {
    # ---- CLI zip 打包 -----------------------------------------------------
    # 放在 NSIS 之后：CLI 依赖 target/release/sinocode.exe，与 GUI 是独立 crate，
    # 不会互相覆盖，但排在后面可确保二者都基于同一份源码构建。
    Write-Host "`n=== [附加] 打包 CLI zip ===" -ForegroundColor Cyan
    Set-Location $projectRoot
    $packScript = Join-Path $projectRoot "pack_cli_zip.py"
    if (Test-Path $packScript) {
        python $packScript
        if ($LASTEXITCODE -ne 0) {
            Write-Host "`n=== CLI 打包失败 ===" -ForegroundColor Red
            exit $LASTEXITCODE
        }
    } else {
        Write-Host "  跳过：找不到 pack_cli_zip.py" -ForegroundColor Yellow
    }
}

# =============================================================================
# 回收站守护：比对构建前后的条目数
#
# 构建成功但回收站显著增长 = 有产物被「搬」而不是「删」。此时磁盘并未释放，
# 必须提示用户清空回收站，否则会像 2026-10-06 那样悄悄堆到 262 GB。
# 阈值取 200 条：一次正常构建自身的噪声远小于此，而 200 条已足以说明
# 有一批文件被送进了回收站。
# =============================================================================
$rbAfter = Get-RecycleBinEntries -RootPath $projectRoot
if ($rbBefore -ge 0 -and $rbAfter -ge 0) {
    $rbDelta = $rbAfter - $rbBefore
    if ($rbDelta -gt 200) {
        Write-Host "`n=== 警告：本次构建向回收站写入了约 $rbDelta 条 ===" -ForegroundColor Yellow
        Write-Host "    构建脚本自身的清理走的是永久删除（lib\Permanently.ps1），" -ForegroundColor Yellow
        Write-Host "    增量来自构建链上的第三方程序（cargo / npm / NSIS），或本次构建" -ForegroundColor Yellow
        Write-Host "    是在会把删除重定向到回收站的受管环境中执行的。" -ForegroundColor Yellow
        Write-Host "    磁盘空间并未释放 —— 请在资源管理器里清空回收站，" -ForegroundColor Yellow
        Write-Host "    或用 scripts\Clear-RecycleBin.ps1 永久清空。" -ForegroundColor Yellow
    } elseif ($rbDelta -gt 0) {
        Write-Host "  回收站条目 +$rbDelta（轻微，可忽略）" -ForegroundColor DarkGray
    } else {
        Write-Host "  OK   回收站无新增（产物均为永久删除）" -ForegroundColor Green
    }
}

# v1.0.437：这里原本只看 $LASTEXITCODE，但它可能是**上一次**外部命令留下的
# 残留值（例如未走 CLI 打包分支时，残留的是 npm 的退出码）。
# 关键步骤（cargo build / tauri build）失败时都已 `exit`，能走到这里说明构建
# 本身成功，故此处直接按成功处理，避免残留退出码造成误报。
Write-Host "`n=== Build succeeded (version $ExpectedVersion) ===" -ForegroundColor Green
