<#
.SYNOPSIS
    「实现未接线」模块门禁：检出 `pub mod X;` 声明后全仓零生产引用的模块。

.DESCRIPTION
    SinoCode 历史上多次出现「移植/实现了完整模块，却没有任何装配点调用」的
    情况（见 docs/pi-gap-analysis-2026-10.md §2：7,724 行死代码，其中两个明确
    标注「借鉴 Pi」）。这类模块能通过编译和测试，却让读代码的人误以为能力已
    启用，是最隐蔽的一类维护陷阱。

    两层机制，刻意分开：
    1. 硬门禁（接线契约）：关键能力必须有真实生产调用点，写在下方 $contracts。
       这是可靠的一层——docs/pi-gap-analysis-2026-10.md §12-3 的教训是
       「模块存在 ≠ 能力已具备，必须确认生产调用点」。契约断言防的是接线
       被误删、或被重构绕开。
    2. 信息台账（零引用候选）：扫 `pub mod X;` 声明后全仓无 `<X>::` 路径引用
       的模块，与 wiring-baseline.json 比较，新增候选只给警告、不阻断。
       纯文本扫描无法区分 re-export 型假阳性（如 `pub use runner::{..}`），
       所以**台账项只是待核实候选，不等于确认死代码**，绝不能据此删代码。

    只扫 `pub mod X;` 声明：私有 `mod tests;` 一类测试模块天然没有外部引用，
    纳入只会制造噪音。

.PARAMETER UpdateBaseline
    用当前扫描结果重写基线文件。仅在确认新增模块确实属于「有意暂存」时使用。

.EXAMPLE
    pwsh ./scripts/check-wiring.ps1
    pwsh ./scripts/check-wiring.ps1 -UpdateBaseline
#>
param(
    [switch]$UpdateBaseline,
    [string]$BaselinePath = (Join-Path $PSScriptRoot 'wiring-baseline.json')
)

$ErrorActionPreference = 'Stop'

# 只统计 git 已跟踪的源码，避免本地产物/临时文件影响结果（与 check-file-sizes.ps1 同口径）
$sourceFiles = @(
    git ls-files -- '*.rs' |
        Where-Object { $_ -match '^(crates/[^/]+/src/|gui/src-tauri/src/)' } |
        Where-Object { Test-Path $_ }
)

if ($sourceFiles.Count -eq 0) {
    throw '未找到 git 已跟踪的 .rs 源码；请在仓库根目录运行本脚本。'
}

# 预先读进内存：一次 IO，后续按模块反复扫描
$fileLines = @{}
foreach ($file in $sourceFiles) {
    $fileLines[$file] = @(Get-Content -LiteralPath $file)
}

# 引用判定时排除的行：模块声明本身、pub use 重导出（对外暴露类型不算"被使用"）
$declPattern = '^\s*pub(\([^)]*\))?\s+mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;'
$reexportPattern = '^\s*pub\s+use\s+'

# 性能修复（v1.0.574）：原实现是「每个 pub mod 声明 × 全库每个文件 × 每一行」
# 的 PowerShell 三重循环，500+ 文件时要跑几分钟，与 cargo test 并行时极易超时
# （症状：无输出、退出码 1，看不出是门禁失败还是被杀）。
# 这里一次性把「可算引用的行」拼成单个文本，之后每个模块只做两次原生正则
# 匹配 —— 判定语义不变，耗时从分钟级降到秒级。
$referenceLines = [System.Collections.Generic.List[string]]::new()
foreach ($file in $sourceFiles) {
    foreach ($line in $fileLines[$file]) {
        if ($line -match $declPattern -or $line -match $reexportPattern) { continue }
        $referenceLines.Add($line)
    }
}
$referenceText = $referenceLines -join "`n"

$unwired = [System.Collections.Generic.List[string]]::new()
foreach ($file in $sourceFiles) {
    foreach ($line in $fileLines[$file]) {
        if ($line -notmatch $declPattern) { continue }
        $moduleName = $Matches[2]

        $pathRef = '\b' + [regex]::Escape($moduleName) + '::'
        # 大文本里做逐行 use 匹配，需 (?m) 打开多行模式（原实现按单行匹配）
        $aliasRef = '(?m)^\s*use\s+[^;]*\b' + [regex]::Escape($moduleName) + '\s*;'
        if ($referenceText -match $pathRef -or $referenceText -match $aliasRef) { continue }

        # key = 声明所在文件 + 模块名，避免跨 crate 同名模块互相遮蔽
        $unwired.Add(($file -replace '\\', '/') + '::' + $moduleName)
    }
}

$current = @($unwired | Sort-Object -Unique)

# ── 硬门禁：接线契约（关键能力必须有生产调用点）──────────────────────────
# 每条契约的 minFiles 是「不同生产文件」数，不是出现次数：一处函数定义 +
# 若干装配点，重构时若某个入口漏接或接线被删，数字会掉下来。
$contracts = @(
    @{
        id = 'extension-sdk-tools'; needle = '.register_sdk_extension_tools('; minFiles = 5
        note = 'Extension::tools() 必须在 CLI 主/headless/provider_factory/server/GUI 五个装配点接线'
    },
    @{
        id = 'shared-tool-finalize'; needle = 'finalize_tool_call('; minFiles = 2
        note = '串行与并行工具路径必须共用同一后处理实现，不得回退成双份手工同步'
    },
    @{
        id = 'did-you-mean'; needle = 'format_tool_suggestion('; minFiles = 2
        note = '工具名纠错必须接到 agent 前置拦截路径，模型不能只拿到全量清单'
    },
    @{
        # 定义是 `execute_for_script<'a>(`，带泛型不带点；这里只认方法调用，
        # script/host.rs 是唯一置位点，删掉它就退回「模型同款额度」。
        id = 'script-dual-budget'; needle = '.execute_for_script('; minFiles = 1
        note = 'script 沙箱必须走 SCRIPT_FULL_RESULT 大额度，否则脚本内过滤无 token 收益'
    },
    @{
        id = 'script-budget-marker'; needle = 'SCRIPT_FULL_RESULT'; minFiles = 2
        note = 'task-local 标记的定义与置位必须同时存在（executor/mod.rs + impl_core.rs）'
    },
    @{
        id = 'followup-drain'; needle = 'drain_follow_up_soft_interrupts'; minFiles = 1
        note = '正常收尾前需消费 follow-up 插话'
    },
    @{
        id = 'prepare-next-turn'; needle = 'PrepareNextTurn'; minFiles = 2
        note = '轮次间扩展钩子需保留定义与触发点'
    },
    @{
        id = 'script-tool-catalog'; needle = '.with_tool_catalog('; minFiles = 1
        note = 'host.rs 必须注入工具目录快照，否则 tools.search/describe 在生产路径静默不可用'
    },
    @{
        id = 'mcp-version-negotiation'; needle = 'SUPPORTED_PROTOCOL_VERSIONS'; minFiles = 2
        note = 'client (mcp/mod.rs) 与 server (mcp_server.rs) 必须共用同一份受支持版本表'
    },
    @{
        id = 'mcp-tool-change-poll'; needle = 'poll_mcp_tool_changes'; minFiles = 2
        note = 'tools/list_changed 的代次必须有定义 (mcp_tools.rs) 与轮次边界调用点 (run_loop.rs)，缺一即回到通知被吞'
    },
    @{
        id = 'mcp-generation-observer'; needle = 'observe_notification('; minFiles = 1
        note = 'stdio 通知 match 与 HTTP SSE/JSON 路径必须共用同一个通知判定，不得各自实现'
    }
)

$productionFiles = @($sourceFiles | Where-Object {
        $_ -notmatch '/tests?/' -and $_ -notmatch '(^|/)(tests?|[^/]*_tests|[^/]*_test)\.rs$'
    })

$contractFailures = [System.Collections.Generic.List[string]]::new()
foreach ($contract in $contracts) {
    $needle = $contract.needle
    $hitFiles = @($productionFiles | Where-Object {
            $hit = $false
            foreach ($line in $fileLines[$_]) {
                if ($line.Contains($needle)) { $hit = $true; break }
            }
            $hit
        })
    if ($hitFiles.Count -lt $contract.minFiles) {
        $contractFailures.Add(
            "  - $($contract.id): 期望 >= $($contract.minFiles) 个生产文件含 '$needle'，实测 $($hitFiles.Count)。$($contract.note)"
        )
    }
}

Write-Output "接线契约：$($contracts.Count) 条，失败 $($contractFailures.Count) 条。"
if ($contractFailures.Count -gt 0) {
    Write-Output ("接线契约未通过（关键能力的生产调用点缺失）：`n" + ($contractFailures -join "`n"))
    exit 1
}

if ($UpdateBaseline) {
    $current | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath $BaselinePath -Encoding utf8
    Write-Output "已更新基线：$BaselinePath（$($current.Count) 项）"
    foreach ($item in $current) { Write-Output "  $item" }
    exit 0
}

if (-not (Test-Path -LiteralPath $BaselinePath)) {
    throw "缺少基线文件 $BaselinePath；先运行 -UpdateBaseline 生成。"
}

$baselineRaw = Get-Content -LiteralPath $BaselinePath -Raw | ConvertFrom-Json
$baseline = @($baselineRaw | ForEach-Object { $_ } | Sort-Object -Unique)

$added = @($current | Where-Object { $baseline -notcontains $_ })
$fixed = @($baseline | Where-Object { $current -notcontains $_ })

Write-Output "扫描 $($sourceFiles.Count) 个 Rust 源文件，当前零引用模块 $($current.Count) 项，基线 $($baseline.Count) 项。"
if ($fixed.Count -gt 0) {
    Write-Output "已接线/已删除（可从基线移除）："
    foreach ($item in $fixed) { Write-Output "  - $item" }
}

if ($added.Count -gt 0) {
    Write-Output ''
    Write-Output @"
新增 $($added.Count) 个「零引用模块候选」（仅信息，不阻断 CI）：
$(($added | ForEach-Object { "  - $_" }) -join "`n")

注意：其中可能有 re-export 型假阳性，请人工核实再下结论。
处理顺序：
  1. 先确认是否真的没有生产调用点（grep 实际调用，不要只看 `pub use`）；
  2. 若确属「实现未接线」：在真实装配点接线并补一条证明调用发生的测试；
  3. 若有意暂存：在模块文件头写明状态与原因，再运行
     `pwsh ./scripts/check-wiring.ps1 -UpdateBaseline` 显式登记进台账；
  4. 禁止用空调用、假调用或仅供测试调用的方式"骗过"检查。
"@
}

Write-Output '门禁通过：接线契约全部满足；零引用候选已与台账核对。'
exit 0
