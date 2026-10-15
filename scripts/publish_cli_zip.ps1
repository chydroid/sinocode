param(
  [string]$Tag = "v1.0.166",
  [string]$Version = "1.0.166",
  [string]$ZipName = "SinoCode_CLI_1.0.166_x64.zip"
)
$ErrorActionPreference = "Stop"
$token = (Get-Content C:\Users\CHY\.gitee_token -Raw).Trim()
$headers = @{ Authorization = "token $token" }
$owner = "chydroid"
$repo = "sinocode"
$repoRoot = "E:\develop\sinocode"

$zipPath = Join-Path $repoRoot "target\release\$ZipName"
if (-not (Test-Path $zipPath)) { Write-Error "未找到: $zipPath"; exit 1 }
$size = (Get-Item $zipPath).Length
Write-Output ("CLI zip: {0} ({1} bytes)" -f $zipPath, $size)

$changelog = [System.IO.File]::ReadAllText((Join-Path $repoRoot "CHANGELOG.md"), [System.Text.Encoding]::UTF8)
$match = [regex]::Match($changelog, "(?s)## \[(?:GUI & CLI |GUI )?$Version\].*?(?=\n## \[|\z)")
$body = if ($match.Success) { $match.Value.TrimEnd("`r", "`n") } else { "SinoCode v$Version" }

# 创建或更新 release
$existing = $null
try { $existing = Invoke-RestMethod -Method Get -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/tags/$Tag" -Headers $headers } catch { $existing = $null }
$payload = @{
  tag_name = $Tag
  name = "SinoCode v$Version"
  body = $body
  target_commitish = "master"
  draft = $false
  prerelease = $false
}
$release = $null
if ($existing) {
  # 已存在（可能由 GUI 脚本创建），直接补 body
  try {
    Invoke-RestMethod -Method Patch -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/$($existing.id)" -Body $payload -Headers $headers | Out-Null
  } catch { Write-Warning "更新 body 失败: $($_.Exception.Message)" }
  $release = $existing
} else {
  try {
    $release = Invoke-RestMethod -Method Post -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases" -Body $payload -Headers $headers
  } catch { throw "创建 release 失败: $($_.Exception.Message)" }
}
$rid = [string]$release.id
Write-Output ("release id={0} tag={1}" -f $rid, $release.tag_name)

# 删除同名旧资产
# R-FIX-2026-10-13：Invoke-RestMethod 的 DELETE 会被网关拒（405 Method Not Allowed），
# 与 publish_gitee.ps1 的 JSON POST 406 同源（.NET 栈指纹被拦）；改用系统 curl.exe。
$old = $release.assets | Where-Object { $_.name -eq $ZipName }
if ($old) {
  $delLog = Join-Path $env:TEMP "sinocode_del_asset.log"
  $http = & curl.exe -sS -o "$delLog" -w "%{http_code}" -X Delete -H "Authorization: token $token" -H "User-Agent: Mozilla/5.0 (Windows NT 10.0; Win64; x64)" "https://gitee.com/api/v5/repos/$owner/$repo/releases/$rid/attach_files/$($old.id)"
  if ("$http" -match "20[04]") { Write-Output "已删除旧资产 $($old.id) (HTTP $http)" } else { Write-Output "删除旧资产失败: HTTP $http" }
  Remove-Item $delLog -Force -ErrorAction SilentlyContinue
}

# 上传
Add-Type -AssemblyName System.Net.Http
$client = New-Object System.Net.Http.HttpClient
$client.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120.0.0.0 Safari/537.36") | Out-Null
$multipart = New-Object System.Net.Http.MultipartFormDataContent
$fs = [System.IO.File]::OpenRead($zipPath)
$fileContent = New-Object System.Net.Http.StreamContent($fs)
$fileContent.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse("application/octet-stream")
$multipart.Add($fileContent, "file", $ZipName)
$uploadUrl = "https://gitee.com/api/v5/repos/$owner/$repo/releases/$rid/attach_files?access_token=$token"
$resp = $client.PostAsync([Uri]$uploadUrl, $multipart).GetAwaiter().GetResult()
$respBody = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
$fs.Dispose(); $client.Dispose()
if (-not $resp.IsSuccessStatusCode) { Write-Error "上传失败 HTTP $([int]$resp.StatusCode): $respBody"; exit 1 }
$res = $respBody | ConvertFrom-Json
Write-Output ("上传成功: {0} -> {1}" -f $res.name, $res.browser_download_url)