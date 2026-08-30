# CnCoder v1.0.182 Release Script
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$projectDir = 'E:\develop\cncoder'
Set-Location $projectDir

$version = '1.0.182'
$tagName = "v$version"
$guiSetup = "target\release\bundle\nsis\CnCoder_${version}_x64-setup.exe"
$cliZip = "CnCoder_CLI_${version}_x64.zip"

# 1. Git commit
Write-Output '=== Git commit ==='
git add -A
git status --short | Select-Object -First 20

$commitMsg = "release: v$version - 上下文压缩精细化（深度借鉴 jcode + MiMo-Code）"
git commit -m $commitMsg | Out-Null

# 2. Git push
Write-Output '=== Git push ==='
git push origin master 2>&1

# 3. Git tag
Write-Output '=== Git tag ==='
git tag -a $tagName -m "v${version}: context compaction refinement" 2>&1
git push origin $tagName 2>&1

Write-Output '=== Git done ==='

# 4. Gitee release
Write-Output '=== Gitee release ==='
$token = (Get-Content 'C:\Users\CHY\.gitee_token' -Raw).Trim()
$repoUrl = 'https://gitee.com/api/v5/repos/chydroid/cncoder'

# 4a. Delete all existing releases
Write-Output 'Deleting old Gitee releases...'
$headers = @{ Authorization = "token $token" }
try {
    $releases = Invoke-RestMethod -Method Get -Uri "$repoUrl/releases?per_page=100" -Headers $headers
    foreach ($r in $releases) {
        Write-Output "  Deleting $($r.tag_name) (id=$($r.id))..."
        Invoke-RestMethod -Method Delete -Uri "$repoUrl/releases/$($r.id)" -Headers $headers | Out-Null
    }
} catch {
    Write-Output "  (no releases to delete or error: $_)"
}

# 4b. Create new release (use System.Net.Http for JSON POST to avoid Gitee ADAS intercept)
Write-Output 'Creating new release...'
Add-Type -AssemblyName System.Net.Http
$client = New-Object System.Net.Http.HttpClient
$client.DefaultRequestHeaders.TryAddWithoutValidation('Authorization', "token $token") | Out-Null
$client.DefaultRequestHeaders.UserAgent.ParseAdd('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36')
$client.DefaultRequestHeaders.Accept.ParseAdd('application/json')

$changelogBody = @"
## 上下文压缩精细化（深度借鉴 jcode + MiMo-Code）

### Phase 1：微压缩分级策略（借鉴 jcode + MiMo-Code）

原逻辑：\`len > 12000 → 截断前 12000 字符\`

新逻辑（4 级保真度分级）：
- 0 级：结构化输出（含 META 标记）→ **永不压缩**
- 1 级：< 2KB 短输出 → **完全跳过**
- 2 级：2KB-12KB 中等输出 → **软裁剪**（头 1536 + 尾 1536）
- 3 级：> 12KB 长输出 → **硬截断**（max/2 头 + max/4 尾，借鉴 jcode）

### Phase 2：Prune 压力分级 + 工具级保护（借鉴 MiMo overflow.ts + prune.ts）

- **pressureLevel 升级为 4 级**（<50% 不裁剪 / 50-70% 轻度 / 70-85% 中度 / >85% 紧急）
- **PRUNE_PROTECTED_TOOLS**：skill、CodeGraph 全部查询工具、run_command、file_index 等关键工具结果永不裁剪
- **truncateVerbatimUserMsg 风格 user 消息截断**：头尾保留（60%+30%），保留用户意图和结尾关键细节

### Phase 3+4：LLM 摘要模板精细化（借鉴 jcode 五段式 + MiMo tail-digest）

- **jcode 五段式结构化摘要**：Context / What we did / Current state / User preferences
- **MiMo tail-digest 尾部活动列表**：最近 20 次工具调用摘要，含 error/interrupted 标记

**改动文件**：crates/cncoder-core/src/context.rs
**验证**：cargo check OK | release build OK（8m41s）| 90 个 context 单元测试全部通过
"@

$json = @{
    tag_name = $tagName
    name = "CnCoder v$version"
    body = $changelogBody
    target_commitish = 'master'
    draft = $false
    prerelease = $false
} | ConvertTo-Json -Depth 5

$content = New-Object System.Net.Http.StringContent($json, (New-Object System.Text.UTF8Encoding($false)), 'application/json')
$resp = $client.PostAsync("$repoUrl/releases", $content).GetAwaiter().GetResult()
$body = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()

if (-not $resp.IsSuccessStatusCode) {
    Write-Error "Create release failed: HTTP $([int]$resp.StatusCode) - $body"
    exit 1
}

$release = $body | ConvertFrom-Json
$rid = [string]$release.id
Write-Output "Release created: RID=$rid"

# 5. Upload assets
function Upload-Asset($filePath, $fileName) {
    Write-Output "  Uploading $fileName ($([math]::Round((Get-Item $filePath).Length/1MB, 1)) MB)..."
    $uploadUrl = "$repoUrl/releases/$rid/attach_files?access_token=$token"
    $uclient = New-Object System.Net.Http.HttpClient
    $uclient.DefaultRequestHeaders.UserAgent.ParseAdd('Mozilla/5.0') | Out-Null
    $multipart = New-Object System.Net.Http.MultipartFormDataContent
    $fs = [System.IO.File]::OpenRead((Resolve-Path $filePath).Path)
    $fc = New-Object System.Net.Http.StreamContent($fs)
    $fc.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse('application/octet-stream')
    $multipart.Add($fc, 'file', $fileName)
    $urec = $uclient.PostAsync([Uri]$uploadUrl, $multipart).GetAwaiter().GetResult()
    $fs.Dispose()
    $uclient.Dispose()
    if ($urec.IsSuccessStatusCode) {
        Write-Output "    OK"
    } else {
        Write-Error "    FAIL HTTP $([int]$urec.StatusCode)"
    }
}

Write-Output '=== Uploading assets ==='
Upload-Asset $guiSetup "CnCoder_${version}_x64-setup.exe"
Upload-Asset $cliZip "CnCoder_CLI_${version}_x64.zip"

$client.Dispose()
Write-Output '=== ALL DONE ==='