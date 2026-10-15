# 1.0.174：压缩后仍可能"立即结束任务并输出无关旧总结"根因修复
#   - run/run_single 任务入口清除残留旧压缩摘要（clear_compaction_state）
#   - 强制续行提醒只采用本次压缩的新摘要，杜绝旧摘要泄漏
#   - compact_with_llm 读取真实对话消息，修复 LLM 摘要"看不到对话"直接失败
param(
  [string]$Tag = "v1.0.174",
  [string]$Version = "1.0.174",
  [string]$ExeName = "SinoCode_1.0.174_x64-setup.exe",
  [string]$CliZipName = "SinoCode_CLI_1.0.174_x64.zip"
)

$ErrorActionPreference = "Stop"
$token = (Get-Content C:\Users\CHY\.gitee_token -Raw).Trim()
$headers = @{ Authorization = "token $token" }
$owner = "chydroid"
$repo = "sinocode"

# 本地基准路径：NSIS 产物（workspace 根 target / gui 子 target 两处都尝试）
$repoRoot = "E:\develop\sinocode"
$candidates = @(
  (Join-Path $repoRoot "target\release\bundle\nsis\$ExeName"),
  (Join-Path $repoRoot "gui\src-tauri\target\release\bundle\nsis\$ExeName"),
  (Join-Path $repoRoot "gui\src-tauri\target\release\$ExeName")
)
$exePath = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $exePath) {
  Write-Error "未找到安装包。已尝试: $($candidates -join ' ; ')"
  exit 1
}
$size = (Get-Item $exePath).Length
Write-Output ("安装包: {0} ({1} bytes)" -f $exePath, $size)

# ── 读取 CHANGELOG 首段作为 release 说明 ──
# 必须显式按 UTF-8 解码：Windows PowerShell 5.1 的 Get-Content -Raw 默认按系统 ANSI 代码页
#（中文系统为 GBK/CP936）读取，而 CHANGELOG.md 是 UTF-8 无 BOM，二者不匹配会把中文读成乱码。
$changelogPath = Join-Path $repoRoot "CHANGELOG.md"
$changelog = [System.IO.File]::ReadAllText($changelogPath, [System.Text.Encoding]::UTF8)
$match = [regex]::Match($changelog, "(?s)## \[(?:GUI|CLI|CLI/GUI)?(?: & CLI)? ?$Version\].*?(?=\n## \[|\z)")
$body = if ($match.Success) { $match.Value.TrimEnd("`r", "`n") } else { "SinoCode $Version" }

# ── Helper：以 UTF-8 字节显式发送 JSON body（POST/PATCH），杜绝中文乱码 + 网关拦截 ──
# 1) 编码：正文读取显式按 UTF-8 解码、发送用 UTF-8 无 BOM 临时文件作为请求体，保证字节级 UTF-8。
# 2) 网关：.NET HttpClient / Invoke-RestMethod 直接发送含中文的 body 时，Gitee 前端的 ADAS 网关
#    会偶发返回 400 Bad Request（HTML），且可重复性差；改用系统自带 curl.exe（C:\Windows\System32\curl.exe，
#    显式带 .exe 后缀以避开 PS5.1 的 curl 别名 → Invoke-WebRequest），实测能稳定穿透网关。
# 3) 容错：网关对中文请求偶发 400，故自动重试 MaxAttempt 次，2xx 才返回成功。
function Invoke-GiteeJson {
  param(
    [string]$Method,
    [string]$Uri,
    $Payload,
    [int]$MaxAttempt = 5
  )
  $tmp = [System.IO.Path]::GetTempFileName()
  try {
    $json = $Payload | ConvertTo-Json -Depth 8
    [System.IO.File]::WriteAllText($tmp, $json, (New-Object System.Text.UTF8Encoding($false)))
    $ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36"
    $code = 0; $respBody = ""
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
      if ($m.Success) { $code = [int]$m.Groups[1].Value }
      $respBody = $outStr -replace "`r?`n`r?`n?HTTPCODE:\d+$", ""
      if ($code -ge 200 -and $code -lt 300) {
        return @{ Success = $true; Status = $code; Body = $respBody; Attempt = $i }
      }
      if ($i -lt $MaxAttempt) { Start-Sleep -Seconds 3 }
    }
    return @{ Success = $false; Status = $code; Body = $respBody; Attempt = $MaxAttempt }
  } finally {
    # v1.0.439：永久删除，不进回收站
    try { [System.IO.File]::Delete($tmp) } catch { }
  }
}

# ── 1) 优先查询 tag 对应 release：存在则更新 body（顺手修正历史乱码），不存在则创建 ──
$existingRel = $null
try {
  $existingRel = Invoke-RestMethod -Method Get -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/tags/$Tag" -Headers $headers
} catch {
  $existingRel = $null
}

$releasePayload = @{
  tag_name = $Tag
  name = "SinoCode v$Version"
  body = $body
  target_commitish = "master"
  draft = $false
  prerelease = $false
}
# 注意：Gitee 对不存在的 tag 查询偶发返回 200 + 空对象 {}（而非 404），需校验 id 非空
if ($existingRel -and $existingRel.id) {
  $rid = [string]$existingRel.id
  $update = Invoke-GiteeJson -Method "Patch" -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/$rid" -Payload $releasePayload
  if ($update.Success) {
    Write-Output ("已更新 release body（id={0}）" -f $rid)
  } else {
    Write-Warning ("更新 release body 失败 HTTP {0}: {1}（继续走上传流程）" -f $update.Status, $update.Body)
  }
  $release = $existingRel
} else {
  $create = Invoke-GiteeJson -Method "Post" -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases" -Payload $releasePayload
  if (-not $create.Success) {
    # ADAS 网关对含中文的 POST 偶发 400，但服务端可能已创建（幽灵 release）。
    # 先按 tag 复查：存在则走 PATCH 补全 body；不存在则用最小 ASCII body 创建再 PATCH。
    $phantom = $null
    try {
      $phantom = Invoke-RestMethod -Method Get -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/tags/$Tag" -Headers $headers
    } catch { $phantom = $null }
    if ($phantom -and $phantom.id) {
      Write-Warning ("POST 返回 HTTP {0} 但 release 已创建（id={1}），走 PATCH 补全 body" -f $create.Status, $phantom.id)
      $release = $phantom
    } else {
      Write-Warning ("POST 含中文被网关拦截 HTTP {0}，改用最小 ASCII body 创建再 PATCH" -f $create.Status)
      $minimal = @{
        tag_name = $Tag
        name = "SinoCode v$Version"
        body = "SinoCode v$Version"
        target_commitish = "master"
        draft = $false
        prerelease = $false
      }
      $create2 = Invoke-GiteeJson -Method "Post" -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases" -Payload $minimal
      if (-not $create2.Success) {
        Write-Error ("创建 release（最小 body）失败 HTTP {0}: {1}" -f $create2.Status, $create2.Body)
        exit 1
      }
      $release = $create2.Body | ConvertFrom-Json
      Write-Output ("已创建 release（最小 body）: {0}（id={1}）" -f $Tag, $release.id)
    }
  } else {
    $release = $create.Body | ConvertFrom-Json
    Write-Output ("已创建 release: {0}（id={1}）" -f $Tag, $release.id)
  }
}

# 2) 幂等上传：若已存在同名资产则先删除
# 无论新建还是复用，都按 tag 重新拉取一次 release 以拿到可靠的 id（Select-Object 后 .id 可能丢失）
# 网关偶发返回 200 + 空对象 {}，重试直到拿到有效 id
$release = $null
for ($i = 1; $i -le 5; $i++) {
  try {
    $release = Invoke-RestMethod -Method Get -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/tags/$Tag" -Headers $headers
  } catch { $release = $null }
  if ($release -and $release.id) { break }
  if ($i -lt 5) { Start-Sleep -Seconds 3 }
}
if (-not $release -or -not $release.id) {
  Write-Error "按 tag 拉取 release 失败（多次返回空对象），无法继续上传"
  exit 1
}
$rid = [string]$release.id
Write-Output ("使用 release id={0}（tag={1}）" -f $rid, $release.tag_name)
$existing = $release.assets | Where-Object { $_.name -eq $ExeName }
if ($existing) {
  Write-Output ("删除已存在的同名资产 id={0}" -f $existing.id)
  try {
    Invoke-RestMethod -Method Delete -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/$rid/attach_files/$($existing.id)" -Headers $headers | Out-Null
  } catch {
    Write-Output "删除旧资产失败（继续尝试覆盖上传）: $($_.Exception.Message)"
  }
}

# 3) 上传安装包（.NET HttpClient multipart，规避 PS5.1 无 -Form / curl 参数问题）
$baseUrl = "https://gitee.com/api/v5/repos/$owner/$repo/releases/$rid/attach_files"
$uploadUrl = "$baseUrl`?access_token=$token"
Write-Output ("上传 URL: {0}" -f $uploadUrl)
Add-Type -AssemblyName System.Net.Http
$client = New-Object System.Net.Http.HttpClient
$client.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
$multipart = New-Object System.Net.Http.MultipartFormDataContent
$fs = [System.IO.File]::OpenRead($exePath)
$fileContent = New-Object System.Net.Http.StreamContent($fs)
$fileContent.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse("application/octet-stream")
$multipart.Add($fileContent, "file", [System.IO.Path]::GetFileName($exePath))
try {
  $resp = $client.PostAsync([Uri]$uploadUrl, $multipart).GetAwaiter().GetResult()
  $body = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
  $fs.Dispose(); $client.Dispose()
  if (-not $resp.IsSuccessStatusCode) {
    Write-Error "上传失败 HTTP $([int]$resp.StatusCode): $body"
    exit 1
  }
  $res = $body | ConvertFrom-Json
  Write-Output ("上传成功: {0}" -f $res.name)
  Write-Output ("Release 地址: {0}" -f $release.html_url)
} catch {
  $fs.Dispose(); $client.Dispose()
  Write-Error "上传异常: $($_.Exception.Message)"
  exit 1
}

# 4) 上传 CLI zip 便携包（可选：本地存在才上传）
$cliZipPath = Join-Path $repoRoot $CliZipName
if (Test-Path $cliZipPath) {
  Write-Output ("CLI 包: {0} ({1} bytes)" -f $cliZipPath, (Get-Item $cliZipPath).Length)
  # 幂等：已存在同名资产则先删除
  try {
    $existingZip = $release.assets | Where-Object { $_.name -eq $CliZipName }
    if ($existingZip) {
      Invoke-RestMethod -Method Delete -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/$rid/attach_files/$($existingZip.id)" -Headers $headers | Out-Null
      Write-Output ("删除已存在的同名 zip 资产 id={0}" -f $existingZip.id)
    }
  } catch {
    Write-Output "删除旧 zip 资产失败（继续覆盖上传）: $($_.Exception.Message)"
  }
  $fs2 = [System.IO.File]::OpenRead($cliZipPath)
  $fileContent2 = New-Object System.Net.Http.StreamContent($fs2)
  $fileContent2.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse("application/zip")
  $client2 = New-Object System.Net.Http.HttpClient
  $client2.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
  $multipart2 = New-Object System.Net.Http.MultipartFormDataContent
  $multipart2.Add($fileContent2, "file", $CliZipName)
  try {
    $resp2 = $client2.PostAsync([Uri]$uploadUrl, $multipart2).GetAwaiter().GetResult()
    $body2 = $resp2.Content.ReadAsStringAsync().GetAwaiter().GetResult()
    if (-not $resp2.IsSuccessStatusCode) {
      Write-Warning "CLI zip 上传失败 HTTP $([int]$resp2.StatusCode): $body2"
    } else {
      $res2 = $body2 | ConvertFrom-Json
      Write-Output ("CLI zip 上传成功: {0}" -f $res2.name)
    }
  } catch {
    Write-Warning "CLI zip 上传异常: $($_.Exception.Message)"
  } finally {
    $fs2.Dispose(); $client2.Dispose()
  }
} else {
  Write-Warning "未找到 CLI zip 包，已跳过: $cliZipPath"
}