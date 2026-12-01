param(
    [switch]$NoRun
)

$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

Write-Host "[1/3] git pull..." -ForegroundColor Cyan
git pull
if ($LASTEXITCODE -ne 0) {
    Write-Error "git pull failed (exit code $LASTEXITCODE)"
    exit $LASTEXITCODE
}

Write-Host "[2/3] Stopping running pyro.exe (if any)..." -ForegroundColor Cyan
Get-Process -Name "pyro" -ErrorAction SilentlyContinue | Stop-Process -Force

Write-Host "[3/3] cargo build --release..." -ForegroundColor Cyan
cargo build --release
if ($LASTEXITCODE -ne 0) {
    Write-Error "cargo build --release failed (exit code $LASTEXITCODE)"
    exit $LASTEXITCODE
}

$exe = Join-Path $PSScriptRoot "target\release\pyro.exe"
Write-Host "Build succeeded: $exe" -ForegroundColor Green

if (-not $NoRun -and (Test-Path $exe)) {
    Write-Host "Launching pyro.exe..." -ForegroundColor Cyan
    Start-Process -FilePath $exe
}
