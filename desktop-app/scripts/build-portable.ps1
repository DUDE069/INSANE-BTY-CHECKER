param(
    [string]$Configuration = "release"
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
$CargoTarget = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root "src-tauri\target" }
$TargetExe = Join-Path $CargoTarget "$Configuration\battery-health-checker.exe"
$DistDir = Join-Path $Root "dist"
$StagingDir = Join-Path $DistDir "portable-staging"
$ZipPath = Join-Path $DistDir "Battery-Health-Checker-Portable-win64.zip"
$ChecksumPath = Join-Path $DistDir "checksums-sha256.txt"

if (-not (Test-Path $TargetExe)) {
    Write-Host "Building release binary..."
    cargo build --release --manifest-path (Join-Path $Root "src-tauri\Cargo.toml")
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if (Test-Path $StagingDir) { Remove-Item $StagingDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $StagingDir | Out-Null
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

Copy-Item $TargetExe -Destination (Join-Path $StagingDir "BatteryHealthChecker.exe")
@"
Battery Health Checker & Power Diagnostics (Portable)
=====================================================
- Double-click BatteryHealthChecker.exe (UAC elevation requested for full WMI + powercfg diagnostics).
- Optional non-admin fallback: run `BatteryHealthChecker.exe --no-admin` with an asInvoker build.
- Settings are stored locally in %APPDATA%\BatteryHealthChecker\config.json.
"@ | Set-Content -Path (Join-Path $StagingDir "README-PORTABLE.txt") -Encoding UTF8

if (Test-Path $ZipPath) { Remove-Item $ZipPath -Force }
Compress-Archive -Path "$StagingDir\*" -DestinationPath $ZipPath -CompressionLevel Optimal
Remove-Item $StagingDir -Recurse -Force

$exeHash = (Get-FileHash $TargetExe -Algorithm SHA256).Hash.ToLowerInvariant()
$zipHash = (Get-FileHash $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()

@(
    "$exeHash  battery-health-checker.exe",
    "$zipHash  Battery-Health-Checker-Portable-win64.zip"
) | Set-Content -Path $ChecksumPath -Encoding UTF8

Write-Host "Portable package created: $ZipPath"
Write-Host "Checksums written: $ChecksumPath"
