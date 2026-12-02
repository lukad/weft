# Builds the Windows installer and the portable zip.
#
#   pwsh packaging/windows/package.ps1 [-OutDir target/dist]
#
# Needs Inno Setup 6 or 7 (ISCC.exe on PATH or in its default folder).
param([string]$OutDir = "target/dist")

$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
Set-Location (Join-Path $PSScriptRoot "../..")

$version = (cargo pkgid -p weft) -replace '.*[#@]', ''
# File versions must be plain numbers, so 0.2.0-rc.1 becomes 0.2.0 there.
$numericVersion = $version -replace '[-+].*', ''
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path

Write-Host "==> Building Weft $version"
# The icon first: build.rs embeds target/icon/weft.ico into weft.exe.
cargo xtask icons target/icon
cargo build --release --locked -p weft

Write-Host "==> Building the installer"
$iscc = (Get-Command iscc.exe -ErrorAction SilentlyContinue).Source
if (-not $iscc) {
    $iscc = @(
        "$env:ProgramFiles\Inno Setup 7\ISCC.exe",
        "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe",
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $iscc) {
    throw "ISCC.exe not found. Install Inno Setup (choco install innosetup)."
}
& $iscc /Q "/DVersion=$version" "/DNumericVersion=$numericVersion" "/DOutputDir=$OutDir" packaging/windows/weft.iss

Write-Host "==> Building the portable zip"
$stage = Join-Path ([System.IO.Path]::GetTempPath()) "weft-portable-$version"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $stage | Out-Null
Copy-Item target/release/weft.exe, LICENSE-MIT, LICENSE-APACHE, README.md -Destination $stage
$zip = Join-Path $OutDir "Weft-$version-windows-x64-portable.zip"
Remove-Item -Force $zip -ErrorAction SilentlyContinue
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip
Remove-Item -Recurse -Force $stage

Write-Host "==> Done"
Get-ChildItem $OutDir -Filter "Weft-$version-windows-*"
