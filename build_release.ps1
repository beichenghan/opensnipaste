$ErrorActionPreference = "Stop"
$ProjectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $ProjectRoot

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    if (Test-Path "E:\开发环境\rust\cargo\bin\cargo.exe") {
        $env:RUSTUP_HOME = "E:\开发环境\rust\rustup"
        $env:CARGO_HOME = "E:\开发环境\rust\cargo"
        $env:Path = "$env:CARGO_HOME\bin;$env:Path"
    }
}

Write-Host "[OpenSnipaste] Building release binary..." -ForegroundColor Cyan
cargo build --release
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$OutExe = Join-Path $ProjectRoot "opensnipaste.exe"
$running = Get-Process -Name "opensnipaste" -ErrorAction SilentlyContinue
if ($running) {
    Write-Host "[OpenSnipaste] Stopping running opensnipaste.exe before updating..." -ForegroundColor Yellow
    $running | Stop-Process -Force
    Start-Sleep -Milliseconds 300
}

Copy-Item -Force (Join-Path $ProjectRoot "target\release\opensnipaste.exe") $OutExe

$Exe = Get-Item $OutExe
Write-Host "[OpenSnipaste] Done! Output: $($Exe.FullName) ($([math]::Round($Exe.Length / 1MB, 2)) MB)" -ForegroundColor Green
