# Build Release Binary for SoundBridge Windows Desktop Daemon
$ErrorActionPreference = "Stop"

Push-Location (Split-Path $PSScriptRoot -Parent)
try {
    Write-Host "[1/2] Running unit & protocol tests..." -ForegroundColor Cyan
    cargo test -p soundbridge-protocol -p soundbridge-codec
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "[2/2] Building soundbridge-desktop (release)..." -ForegroundColor Cyan
    cargo build --release -p soundbridge-desktop
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $exe = "target\release\soundbridge-desktop.exe"
    New-Item -ItemType Directory -Force -Path "dist" | Out-Null
    Copy-Item $exe "dist\SoundBridge-Desktop.exe" -Force
    $sizeMb = [Math]::Round((Get-Item $exe).Length / 1MB, 2)
    Write-Host "Build succeeded: $exe ($sizeMb MB) -> copied to dist\SoundBridge-Desktop.exe" -ForegroundColor Green
} finally {
    Pop-Location
}
