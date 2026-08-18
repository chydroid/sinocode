param(
  [string]$Tag = "v1.0.97",
  [string]$Version = "1.0.97",
  [string]$ExeName = "CnCoder_1.0.97_x64-setup.exe"
)

$ErrorActionPreference = "Stop"
$token = (Get-Content C:\Users\CHY\.gitee_token -Raw).Trim()
$headers = @{ Authorization = "token $token" }
$owner = "chydroid"
$repo = "cncoder"

# 本地基准路径：NSIS 产物（workspace 根 target / gui 子 target 两处都尝试）
$repoRoot = "E:\develop\cncoder"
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

# 读取 CHANGELOG 首段作为 release 说明
$changelog = Get-Content (Join-Path $repoRoot "CHANGELOG.md") -Raw
$match = [regex]::Match($changelog, "(?s)## \[$Version\].*?(?=\n## \[|\z)")
$body = if ($match.Success) { $match.Value } else { "CnCoder $Version" }

# 1) 尝试创建 release（若存在同名则跳过）
$createBody = @{
  tag_name = $Tag
  name = "CnCoder v$Version"
  body = $body
  target_commitish = "master"
  draft = $false
  prerelease = $false
} | ConvertTo-Json
$release = $null
try {
  $release = Invoke-RestMethod -Method Post -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases" -Headers $headers -ContentType "application/json;charset=UTF-8" -Body $createBody
  Write-Output ("已创建 release: {0} (id={1})" -f $Tag, $release.id)
} catch {
  Write-Output "创建 release 失败（可能已存在），尝试查询现有 release"
  $all = Invoke-RestMethod -Method Get -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases?per_page=100" -Headers $headers
  $release = $all | Where-Object { $_.tag_name -eq $Tag } | Select-Object -First 1
  if (-not $release) { Write-Error "无法创建或找到 release $Tag"; exit 1 }
  Write-Output ("复用现有 release: {0}" -f $release.id)
}

# 2) 幂等上传：若已存在同名资产则先删除
$existing = $release.assets | Where-Object { $_.name -eq $ExeName }
if ($existing) {
  Write-Output ("删除已存在的同名资产 id={0}" -f $existing.id)
  try {
    Invoke-RestMethod -Method Delete -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/$($release.id)/attach_files/$($existing.id)" -Headers $headers | Out-Null
  } catch {
    Write-Output "删除旧资产失败（继续尝试覆盖上传）: $($_.Exception.Message)"
  }
}

# 3) 上传安装包
$form = @{ file = Get-Item $exePath }
$upload = Invoke-RestMethod -Method Post -Uri "https://gitee.com/api/v5/repos/$owner/$repo/releases/$($release.id)/attach_files" -Headers $headers -Form $form
Write-Output ("上传成功: {0}" -f $upload.name)
Write-Output ("Release 地址: {0}" -f $release.html_url)