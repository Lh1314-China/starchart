# StarChart NSIS installer build (fallback path; ASCII-only for Windows PowerShell 5.1)
#
# Tauri's official NSIS bundling downloads a custom NSIS build + nsis_tauri_utils plugin
# from GitHub, which is unreachable in this environment. This script compiles
# packaging/nsis/StarChart.nsi with upstream NSIS 3.13 (sourceforge) instead.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts/build-installer.ps1 -Makensis "C:\path\makensis.exe"

param(
    [string]$Makensis = "makensis.exe",
    [string]$Root = ""
)

$ErrorActionPreference = "Stop"
if (-not $Root) { $Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path) }
$exe = Join-Path $Root "src-tauri\target\release\starchart.exe"
$nsi = Join-Path $Root "packaging\nsis\StarChart.nsi"
$outDir = Join-Path $Root "src-tauri\target\release\bundle\nsis"
$outFile = Join-Path $outDir "StarChart_0.2.0_x64-setup.exe"

if (-not (Test-Path $exe)) {
    throw "release binary not found: $exe (run `pnpm tauri build --no-bundle` first)"
}
New-Item -ItemType Directory -Force $outDir | Out-Null

& $Makensis /V3 $nsi
if ($LASTEXITCODE -ne 0) { throw "makensis failed with exit code $LASTEXITCODE" }

if (-not (Test-Path $outFile)) { throw "installer not produced: $outFile" }
$size = (Get-Item $outFile).Length
Write-Host "installer: $outFile"
Write-Host ("size: {0:N2} MB" -f ($size / 1MB))
