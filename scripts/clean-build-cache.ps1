$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
$projectRoot = Split-Path -Parent $projectRoot

$cleanPaths = @(
    Join-Path $projectRoot "target/debug"
    Join-Path $projectRoot "gui/node_modules/.vite"
    Join-Path $projectRoot "gui/dist"
)

foreach ($path in $cleanPaths) {
    if (Test-Path $path) {
        Write-Host "Cleaning: $path"
        Remove-Item -Path $path -Recurse -Force -ErrorAction SilentlyContinue
        Write-Host "  Done"
    }
}

$releaseDeps = Join-Path $projectRoot "target/release/deps"
if (Test-Path $releaseDeps) {
    Write-Host "Cleaning debug symbols in release/deps..."
    Get-ChildItem -Path $releaseDeps -Filter "*.pdb" | Remove-Item -Force -ErrorAction SilentlyContinue
    Write-Host "  Done"
}

Write-Host "`nCleanup completed!"