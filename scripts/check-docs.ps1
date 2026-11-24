# =============================================================================
# SinoCode 文档门禁 —— Markdown 相对链接存在性
# =============================================================================
# 对照 DSH 的 scripts/verify-md-links.ts：文档里的相对链接一旦指向已删除/
# 改名的文件，读者点开就是 404，而普通 CI 完全发现不了。
#
# 规则（刻意保守，避免误报）：
# - 只扫 `git ls-files` 已跟踪的 *.md（新增文件先 git add，否则不参与）；
# - 只校验「相对文件链接」：
#   * 跳过 http(s) / mailto / tel / data / ftp 等带 scheme 的链接；
#   * 跳过纯锚点（`#section`）与空链接；
#   * 去掉 `?query` 与 `#fragment` 后再判断文件是否存在；
#   * 反斜杠统一成 `/`，并对 %XX 做一次解码；
# - 跳过 ``` / ~~~ 代码块内的内容与行内代码 `...`（示例路径不是真实链接）；
# - 目录链接（以 / 结尾或无扩展名但目录存在）视为有效。
#
# 退出码：0 = 全部通过；1 = 存在坏链（打印文件:行号 + 目标）。
# =============================================================================

param(
    # 重新生成基线：把当前所有坏链写进 scripts/docs-link-baseline.txt（仅供一次性收敛历史）
    [switch]$WriteBaseline
)

$ErrorActionPreference = 'Stop'

$repoRoot = (git rev-parse --show-toplevel 2>$null)
if (-not $repoRoot) {
    Write-Error "不在 git 仓库内，无法确定仓库根目录"
    exit 2
}
$repoRoot = $repoRoot.Trim()
Set-Location $repoRoot

$files = git ls-files -- '*.md'
if (-not $files) {
    Write-Host "没有找到已跟踪的 Markdown 文件"
    exit 0
}

# [text](target) —— 忽略可选 title，target 不跨空白/右括号
$linkPattern = '\[[^\]]*\]\(\s*([^)\s]+)(?:\s+"[^"]*")?\s*\)'

$failures = [System.Collections.Generic.List[string]]::new()
$checked = 0

# 历史 CHANGELOG 条目引用了改名前的 cncoder-* 路径，属冻结历史，不能改写。
# 用 baseline 白名单（按「文件|目标」匹配，不含行号，避免顶部新增条目后失效）
# 让既有坏链不阻塞，只拦截**新增**坏链。baseline 只允许缩小，不允许增长。
$baselinePath = Join-Path $repoRoot 'scripts/docs-link-baseline.txt'
$baseline = @{}
if (Test-Path -LiteralPath $baselinePath) {
    foreach ($raw in Get-Content -LiteralPath $baselinePath -Encoding utf8) {
        $entry = $raw.Trim()
        if (-not $entry -or $entry.StartsWith('#')) { continue }
        $baseline[$entry] = $true
    }
}

$knownHits = @{}
$badKeys = [System.Collections.Generic.List[string]]::new()

foreach ($file in $files) {
    $full = Join-Path $repoRoot $file
    if (-not (Test-Path -LiteralPath $full)) { continue }

    $inFence = $false
    $fenceMarker = ''
    $lineNo = 0

    foreach ($line in Get-Content -LiteralPath $full -Encoding utf8) {
        $lineNo++

        $trimmed = $line.TrimStart()
        if ($trimmed.StartsWith('```') -or $trimmed.StartsWith('~~~')) {
            $marker = $trimmed.Substring(0, 3)
            if (-not $inFence) {
                $inFence = $true
                $fenceMarker = $marker
            }
            elseif ($marker -eq $fenceMarker) {
                $inFence = $false
                $fenceMarker = ''
            }
            continue
        }
        if ($inFence) { continue }

        # 去掉行内代码，避免 `[x](y)` 这种示例被当成链接
        $scan = $line -replace '`[^`]*`', ''

        foreach ($m in [regex]::Matches($scan, $linkPattern)) {
            $target = $m.Groups[1].Value.Trim()

            if ([string]::IsNullOrWhiteSpace($target)) { continue }
            if ($target.StartsWith('#')) { continue }
            if ($target -match '^[a-zA-Z][a-zA-Z0-9+.-]*:') { continue }  # scheme
            if ($target.StartsWith('//')) { continue }                    # protocol-relative

            # 去掉 fragment / query，并解码 %20 之类
            $pathPart = $target -replace '[?#].*$', ''
            if ([string]::IsNullOrWhiteSpace($pathPart)) { continue }
            try {
                $pathPart = [System.Uri]::UnescapeDataString($pathPart)
            }
            catch {
                # 非法转义就按原文判断
            }
            $pathPart = $pathPart.Replace('\', '/')

            # 绝对路径（/foo）不是仓库相对链接，跳过（本站内链接由生成器负责）
            if ($pathPart.StartsWith('/')) { continue }

            $baseDir = Split-Path -Parent $full
            $resolved = Join-Path $baseDir $pathPart
            $checked++

            if (-not (Test-Path -LiteralPath $resolved)) {
                $key = ("{0}|{1}" -f $file, $target)
                $badKeys.Add($key)
                if ($baseline.ContainsKey($key)) {
                    $knownHits[$key] = $true
                }
                else {
                    $failures.Add(("{0}:{1} -> {2}" -f $file, $lineNo, $target))
                }
            }
        }
    }
}

Write-Host ("扫描 {0} 个 Markdown 文件，校验 {1} 条相对链接" -f $files.Count, $checked)

if ($WriteBaseline) {
    $unique = @($badKeys | Sort-Object -Unique)
    $header = @(
        '# 文档坏链基线（冻结历史，只能缩小）',
        '# 格式：<markdown 文件>|<原始链接目标>；匹配时不含行号。',
        '# 重新生成：pwsh ./scripts/check-docs.ps1 -WriteBaseline',
        ''
    )
    Set-Content -LiteralPath $baselinePath -Value ($header + $unique) -Encoding utf8
    Write-Host ("已写入 {0} 条基线到 {1}" -f $unique.Count, $baselinePath) -ForegroundColor Yellow
    exit 0
}

if ($knownHits.Count -gt 0) {
    Write-Host ("其中 {0} 条命中历史 baseline（冻结的旧路径）" -f $knownHits.Count)
}

if ($failures.Count -gt 0) {
    Write-Host ""
    Write-Host ("发现 {0} 条坏链：" -f $failures.Count) -ForegroundColor Red
    foreach ($f in $failures) { Write-Host ("  " + $f) -ForegroundColor Red }
    Write-Host ""
    Write-Host "修复链接；若确属无法改写的冻结历史，才可加入 scripts/docs-link-baseline.txt。" -ForegroundColor Yellow
    exit 1
}

# baseline 只能缩小：不再出现的条目提示清理（不阻塞）
$stale = @($baseline.Keys | Where-Object { -not $knownHits.ContainsKey($_) })
if ($stale.Count -gt 0) {
    Write-Host ""
    Write-Host ("baseline 中有 {0} 条已不再命中，可删除：" -f $stale.Count) -ForegroundColor Yellow
    foreach ($s in $stale) { Write-Host ("  " + $s) -ForegroundColor Yellow }
}

Write-Host "所有相对链接均存在 ✅" -ForegroundColor Green
exit 0
