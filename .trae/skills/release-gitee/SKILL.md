---
name: "release-gitee"
description: "Automates full CnCoder release: version bump, README/CHANGELOG, build GUI EXE + CLI zip, git commit/tag, delete old Gitee releases, create new release with assets. Invoke when user says '打包上传'/'发布'/'release'/'打包发行版'."
---

# CnCoder Gitee Release Workflow

Complete release pipeline for CnCoder project: bump version → build → commit → publish to Gitee releases.

## Prerequisites

- **Gitee token file**: `C:\Users\CHY\.gitee_token` (plain text, no BOM)
- **PowerShell 7 (pwsh)** on Windows (project convention, not Windows PowerShell 5.1); uses `curl.exe` for simple HTTP and `System.Net.Http` for JSON POST + multipart uploads
- **Rust toolchain**: `cargo build --release` works
- **Node.js**: `npx tauri build` works for GUI

## Step 1: Bump Version (Single Source of Truth)

**R32 Architecture**: Only ONE place has hardcoded version — root `Cargo.toml`'s `[workspace.package]`.
All other files auto-sync via `scripts\sync-version.ps1`.

1. **Edit root Cargo.toml ONLY** — change ONE line:
   ```
   [workspace.package]
   version = "1.0.175"  ← change to "1.0.176"
   ```

2. **Run sync script** — auto-propagates to all dependent files:
   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\sync-version.ps1
   ```

   This updates:
   | File | How it gets version |
   |------|---------------------|
   | `crates/cncoder-cli/Cargo.toml` | `version.workspace = true` (Cargo auto-inherits) |
   | `gui/src-tauri/Cargo.toml` | `version.workspace = true` (Cargo auto-inherits) |
   | `gui/src-tauri/tauri.conf.json` | sync-version.ps1 writes `"version": "1.0.XXX"` |
   | `gui/package.json` | sync-version.ps1 writes `"version": "1.0.XXX"` |
   | `README.md` | sync-version.ps1 updates `当前版本 \`1.0.XXX\`` |

3. **Verify** — all files should report same version:
   ```powershell
   Select-String -Path "Cargo.toml","gui\src-tauri\tauri.conf.json","gui\package.json" -Pattern "1\.0\.\d+" | ForEach-Object { "$($_.Filename): $($_.Line.Trim())" }
   ```

## Step 2: Update CHANGELOG.md

Insert new section at top (after the `## [CLI/GUI` previous entry):

```markdown
## [CLI/GUI 1.0.XXX] - YYYY-MM-DD

### Summary of changes

- Feature: ...
- Fix: ...
```

## Step 3: Build Artifacts

### CLI (release profile)

```powershell
cargo build -p cncoder-cli --release
$zipDir = "E:\develop\cncoder"
$zipName = "CnCoder_CLI_1.0.XXX_x64.zip"
$tmp = New-Item -ItemType Directory -Path "$zipDir\cli_pkg_tmp" -Force
Copy-Item "target\release\cncoder.exe" "$tmp\cncoder.exe"
# v1.0.409: 随包内置 ripgrep 15.2.0（解析器优先用同级 bin\rg.exe）
New-Item -ItemType Directory -Path "$tmp\bin" -Force | Out-Null
Copy-Item "resources\bin\rg.exe" "$tmp\bin\rg.exe"
Compress-Archive -Path "$tmp\cncoder.exe","$tmp\bin" -DestinationPath "$zipDir\$zipName" -Force
Remove-Item $tmp -Recurse -Force
```

### GUI (Tauri NSIS installer)

```powershell
cd gui; npx tauri build; cd ..
# Output: target\release\bundle\nsis\CnCoder_1.0.XXX_x64-setup.exe
```

## Step 4: Git Commit & Tag

```powershell
# Ensure build artifacts are NOT committed
Add-Content -Path .gitignore -Value "CnCoder_CLI_*.zip" -ErrorAction SilentlyContinue

git add -A
git commit -m "release: v1.0.XXX - summary of changes"
git push origin master

git tag -a v1.0.XXX -m "v1.0.XXX: summary"
git push origin v1.0.XXX
```

## Step 5: Delete Old Gitee Releases

```powershell
$token = (Get-Content C:\Users\CHY\.gitee_token -Raw).Trim()
$headers = @{ Authorization = "token $token" }
$releases = Invoke-RestMethod -Method Get -Uri "https://gitee.com/api/v5/repos/chydroid/cncoder/releases" -Headers $headers
foreach ($r in $releases) {
    Write-Output "Deleting tag=$($r.tag_name) id=$($r.id)..."
    Invoke-RestMethod -Method Delete -Uri "https://gitee.com/api/v5/repos/chydroid/cncoder/releases/$($r.id)" -Headers $headers | Out-Null
}
# Also delete remote tags (optional but keeps repo clean)
git tag | Where-Object { $_ -ne "v1.0.XXX" } | ForEach-Object { git push origin --delete $_ }
```

## Step 6: Create New Gitee Release

Use `System.Net.Http.HttpClient` for POST (avoids Gitee ADAS gateway intercepting curl with certain content types):

```powershell
Add-Type -AssemblyName System.Net.Http
$client = New-Object System.Net.Http.HttpClient
$client.DefaultRequestHeaders.TryAddWithoutValidation("Authorization", "token $token") | Out-Null
$client.DefaultRequestHeaders.UserAgent.ParseAdd("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
$client.DefaultRequestHeaders.Accept.ParseAdd("application/json")

$json = '{"tag_name":"v1.0.XXX","name":"CnCoder v1.0.XXX","body":"v1.0.XXX","target_commitish":"master","draft":false,"prerelease":false}'
$content = New-Object System.Net.Http.StringContent($json, (New-Object System.Text.UTF8Encoding($false)), "application/json")
$resp = $client.PostAsync("https://gitee.com/api/v5/repos/chydroid/cncoder/releases", $content).GetAwaiter().GetResult()
$body = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
$release = $body | ConvertFrom-Json
$rid = [string]$release.id
Write-Output "Release RID=$rid"
```

## Step 7: Upload Assets

Use `System.Net.Http.MultipartFormDataContent` for each file:

```powershell
function Upload-Asset($filePath, $fileName) {
    $uploadUrl = "https://gitee.com/api/v5/repos/chydroid/cncoder/releases/$rid/attach_files?access_token=$token"
    $client = New-Object System.Net.Http.HttpClient
    $client.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36") | Out-Null
    $multipart = New-Object System.Net.Http.MultipartFormDataContent
    $fs = [System.IO.File]::OpenRead($filePath)
    $fc = New-Object System.Net.Http.StreamContent($fs)
    $fc.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse("application/octet-stream")
    $multipart.Add($fc, "file", $fileName)
    $resp = $client.PostAsync([Uri]$uploadUrl, $multipart).GetAwaiter().GetResult()
    $fs.Dispose(); $client.Dispose()
    if ($resp.IsSuccessStatusCode) { Write-Output "Uploaded: $fileName" }
    else { Write-Error "Upload failed HTTP $([int]$resp.StatusCode)" }
}

Upload-Asset "target\release\bundle\nsis\CnCoder_1.0.XXX_x64-setup.exe" "CnCoder_1.0.XXX_x64-setup.exe"
Upload-Asset "CnCoder_CLI_1.0.XXX_x64.zip" "CnCoder_CLI_1.0.XXX_x64.zip"
```

## Critical Rules

1. **Single source of truth**: Version bump = edit root Cargo.toml `[workspace.package].version` + run `scripts\sync-version.ps1`. NEVER edit version in any other file manually
2. **NEVER use PowerShell `-replace` batch replace** for ANY code/file modifications — Edit files individually with the Edit tool
3. **Always build CLI first**, then GUI (Tauri build takes 10+ minutes)
4. **Delete ALL old releases** before creating new one — Gitee keeps only the latest
5. **Gitee ADAS gateway** may intercept curl with JSON POST; use `System.Net.Http.HttpClient` for reliable API calls
6. **UTF-8 encoding**: Always use `[System.Text.Encoding]::UTF8` explicitly in PowerShell 5.1 to avoid Chinese character corruption
7. **Build artifacts** (zip/exe) must NOT be committed — keep them gitignored
8. **Keep CLI zip OUT of git** — add `CnCoder_CLI_*.zip` to `.gitignore` if missing
9. **版本号每次有修改都必须升** — 只要本次发布相对上次有源码/文档改动（含 skill 自身、README、CHANGELOG、前端、后端、配置），发布版本号就必须提升到比 `origin/master` 最近一次 tag 更高的版本，**禁止用已发布过的版本号再次发布**；bump 后通过 `Select-String` 校验所有文件版本一致

## Files & Paths

| Item | Path |
|------|------|
| Project root | `E:\develop\cncoder` |
| Single version source | `Cargo.toml` → `[workspace.package].version` |
| Version sync script | `scripts\sync-version.ps1` |
| Gitee repo | `https://gitee.com/chydroid/cncoder` |
| Token file | `C:\Users\CHY\.gitee_token` |
| CLI exe | `target\release\cncoder.exe` |
| GUI setup | `target\release\bundle\nsis\CnCoder_VERSION_x64-setup.exe` |
| CLI zip | `CnCoder_CLI_VERSION_x64.zip` |
