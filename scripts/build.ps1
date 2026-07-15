$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
$projectRoot = Split-Path -Parent $projectRoot

Write-Host "=== Cleaning build cache ===" -ForegroundColor Cyan

$cleanPaths = @(
    Join-Path $projectRoot "target/debug"
    Join-Path $projectRoot "gui/node_modules/.vite"
    Join-Path $projectRoot "gui/dist"
)

foreach ($path in $cleanPaths) {
    if (Test-Path $path) {
        Write-Host "Cleaning: $path" -ForegroundColor Yellow
        Remove-Item -Path $path -Recurse -Force -ErrorAction SilentlyContinue
        Write-Host "  Done" -ForegroundColor Green
    }
}

$releaseDeps = Join-Path $projectRoot "target/release/deps"
if (Test-Path $releaseDeps) {
    Write-Host "Cleaning debug symbols in release/deps..." -ForegroundColor Yellow
    Get-ChildItem -Path $releaseDeps -Filter "*.pdb" | Remove-Item -Force -ErrorAction SilentlyContinue
    Write-Host "  Done" -ForegroundColor Green
}

Write-Host "`n=== Cache cleaned, starting build ===" -ForegroundColor Cyan

Set-Location $projectRoot
cargo build --release

if ($LASTEXITCODE -eq 0) {
    Write-Host "`n=== Build succeeded ===" -ForegroundColor Green
} else {
    Write-Host "`n=== Build failed ===" -ForegroundColor Red
    exit $LASTEXITCODE
}