# =============================================================================
# sync-version.ps1 - Single source of truth version sync (R32)
# Reads version from root Cargo.toml [workspace.package].version,
# syncs to tauri.conf.json / package.json / README.md / README.zh-CN.md
# Usage: .\scripts\sync-version.ps1
# =============================================================================
$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot

# 1. Read version from [workspace.package] in root Cargo.toml
$rootCargo = Join-Path $repoRoot "Cargo.toml"
$content = [System.IO.File]::ReadAllText($rootCargo, [System.Text.Encoding]::UTF8)

$wsPkgMatch = [regex]::Match($content, '(?s)\[workspace\.package\](.*?)(?=\n\[|\z)')
if (-not $wsPkgMatch.Success) {
    Write-Error "Root Cargo.toml missing [workspace.package] section"
    exit 1
}
$versionMatch = [regex]::Match($wsPkgMatch.Groups[1].Value, 'version\s*=\s*"([^"]+)"')
if (-not $versionMatch.Success) {
    Write-Error "[workspace.package] missing version field"
    exit 1
}
$VERSION = $versionMatch.Groups[1].Value
Write-Output "Source version: $VERSION"

function Sync-JsonVersion($filePath, $label) {
    $json = [System.IO.File]::ReadAllText($filePath, [System.Text.Encoding]::UTF8)
    $oldMatch = [regex]::Match($json, '"version"\s*:\s*"([^"]+)"')
    if (-not $oldMatch.Success) {
        Write-Warning ("  SKIP {0}: version not found" -f $label)
        return
    }
    $oldVer = $oldMatch.Groups[1].Value
    if ($oldVer -eq $VERSION) {
        Write-Output ("  OK   {0}: already {1}" -f $label, $VERSION)
        return
    }
    $replacement = '"version": "' + $VERSION + '"'
    $pattern = '"version":\s*"' + [regex]::Escape($oldVer) + '"'
    $newJson = [regex]::Replace($json, $pattern, $replacement)
    [System.IO.File]::WriteAllText($filePath, $newJson, (New-Object System.Text.UTF8Encoding($false)))
    Write-Output ("  SYNC {0}: {1} -> {2}" -f $label, $oldVer, $VERSION)
}

function Sync-MdVersion($filePath, $label) {
    $md = [System.IO.File]::ReadAllText($filePath, [System.Text.Encoding]::UTF8)
    # README.md 为英文（Current version），README.zh-CN.md 为中文（当前版本），两者都同步。
    $oldMatch = [regex]::Match($md, '(当前版本|Current version) `([\d.]+)`')
    if (-not $oldMatch.Success) {
        Write-Warning ("  SKIP {0}: version pattern not found" -f $label)
        return
    }
    $versionWord = $oldMatch.Groups[1].Value
    $oldVer = $oldMatch.Groups[2].Value
    if ($oldVer -eq $VERSION) {
        Write-Output ("  OK   {0}: already {1}" -f $label, $VERSION)
        return
    }
    $replacement = $versionWord + ' `' + $VERSION + '`'
    $newMd = [regex]::Replace($md, [regex]::Escape($versionWord) + ' `[\d.]+`', $replacement)
    [System.IO.File]::WriteAllText($filePath, $newMd, (New-Object System.Text.UTF8Encoding($false)))
    Write-Output ("  SYNC {0}: {1} -> {2}" -f $label, $oldVer, $VERSION)
}

Write-Output ""
Write-Output "Sync targets:"
Sync-JsonVersion (Join-Path $repoRoot "gui\src-tauri\tauri.conf.json") "tauri.conf.json"
Sync-JsonVersion (Join-Path $repoRoot "gui\package.json") "package.json"
Sync-MdVersion (Join-Path $repoRoot "README.md") "README.md"
Sync-MdVersion (Join-Path $repoRoot "README.zh-CN.md") "README.zh-CN.md"

Write-Output ""
Write-Output ("Done. Single source: [workspace.package].version = `"" + $VERSION + "`"")
Write-Output "Next release: edit root Cargo.toml version, then run .\scripts\sync-version.ps1"
