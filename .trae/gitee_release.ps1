$ErrorActionPreference = 'Stop'
$token = (Get-Content 'C:\Users\CHY\.gitee_token' -Raw).Trim()
$repoUrl = "https://gitee.com/api/v5/repos/chydroid/cncoder"
$version = "1.0.245"
$tag = "v$version"

function GiteeGet($path) {
  return Invoke-RestMethod -Method Get -Uri "$repoUrl$path`?access_token=$token" -UseBasicParsing
}
function GiteeDel($path) {
  return Invoke-RestMethod -Method Delete -Uri "$repoUrl$path`?access_token=$token" -UseBasicParsing
}
function GiteePostJson($path, $json) {
  return Invoke-RestMethod -Method Post -Uri "$repoUrl$path`?access_token=$token" -ContentType 'application/json; charset=utf-8' -Body $json -UseBasicParsing
}

Write-Host "=== 1. List old releases ==="
try {
  $releases = GiteeGet "/releases"
  Write-Host "Found $($releases.Count) releases"
  foreach ($r in $releases) { Write-Host "  tag=$($r.tag_name) id=$($r.id)" }
} catch { Write-Host "List releases failed: $_" }

Write-Host "`n=== 2. Delete all old releases ==="
try {
  $releases = GiteeGet "/releases"
  foreach ($r in $releases) {
    Write-Host "Deleting tag=$($r.tag_name) id=$($r.id)..."
    try { GiteeDel "/releases/$($r.id)" | Out-Null; Write-Host "  OK" }
    catch { Write-Host "  DELETE failed: $_" }
  }
} catch { Write-Host "Skip delete: $_" }

Write-Host "`n=== 3. Create release $tag ==="
$body = @"
## 主要改进

### 修复：会话文件变动列表只显示部分文件、行数统计只算一条
- **后端** `record_session_change` 写入前归一化路径（绝对剥离 project_root、分隔符统一正斜杠），`session_changes()` 读取时再次归一并合并遗留双条目，必要时回写覆盖 session_changes.json。
- **前端** ChatPanel.tsx 去重改用完整规范化路径作 key（不再仅 basename），跨目录同名文件不再被误合并。

### 改进：edit_file / multi_edit 失败提示更准确
- **前端** 工具失败准确原因直接内联显示在工具卡片标题行（失败：<原因首行>），悬停看全文。
- **后端** edit_file 对齐 multi_edit 增加文件内容过期检测；过期但 old_str 仍在最新内容中时自动重读后编辑成功，在成功结果中附 [过期提示]。

### 修复：集成测试编译失败
- ToolContext 1.0.236 新增 file_fingerprints 字段后多处测试未补齐，已统一修复。

### 回归测试
- checkpoint 36 个测试全通过；cncoder-tools 全部 edit_file 测试全通过（含新增的过期路径测试）。

关联修改：`crates/cncoder-core/src/checkpoint.rs`、`crates/cncoder-tools/src/executor.rs`、`gui/src/components/ChatPanel.tsx`、多个测试文件。
"@
$json = @{
  tag_name = $tag
  name = "CnCoder v$version"
  body = $body
  target_commitish = "master"
  draft = $false
  prerelease = $false
} | ConvertTo-Json -Depth 5
$release = GiteePostJson "/releases" ([System.Text.Encoding]::UTF8.GetString([System.Text.Encoding]::Default.GetBytes($json)))
$rid = $release.id
Write-Host "Created release id=$rid tag=$tag"

Write-Host "`n=== 4. Upload assets ==="
Add-Type -AssemblyName System.Net.Http
$exePath = "E:\develop\cncoder\target\release\bundle\nsis\CnCoder_${version}_x64-setup.exe"
if (Test-Path $exePath) {
  $uploadUrl = "$repoUrl/releases/$rid/attach_files?access_token=$token"
  $client = New-Object System.Net.Http.HttpClient
  $client.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", "Mozilla/5.0") | Out-Null
  $client.Timeout = [TimeSpan]::FromMinutes(10)
  $fs = [System.IO.File]::OpenRead($exePath)
  try {
    $multipart = New-Object System.Net.Http.MultipartFormDataContent
    $fc = New-Object System.Net.Http.StreamContent($fs)
    $fc.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse("application/octet-stream")
    $multipart.Add($fc, "file", "CnCoder_${version}_x64-setup.exe")
    $resp = $client.PostAsync([Uri]$uploadUrl, $multipart).GetAwaiter().GetResult()
    $body = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
    Write-Host "Upload result: HTTP $([int]$resp.StatusCode)"
    Write-Host $body
  } finally { $fs.Dispose(); $client.Dispose() }
} else { Write-Host "EXE not found at $exePath" }

Write-Host "`n=== Done ==="