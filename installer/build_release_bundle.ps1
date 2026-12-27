<#
.SYNOPSIS
    Packages veritas-ide.exe and installer scripts into release-bundle\veritas-ide-windows-x64.zip + .sha256.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path $PSScriptRoot -Parent
$exePath = Join-Path $repoRoot "target\release\veritas-ide.exe"
if (-not (Test-Path $exePath)) {
    throw "Release binary not found at $exePath. Run cargo build --release first."
}

$bundleDir = Join-Path $repoRoot "release-bundle"
$stageDir = Join-Path $bundleDir "_stage_windows_x64"
$zipPath = Join-Path $bundleDir "veritas-ide-windows-x64.zip"
$shaPath = "$zipPath.sha256"

New-Item -ItemType Directory -Force -Path $bundleDir | Out-Null
if (Test-Path $stageDir) { Remove-Item -Recurse -Force $stageDir }
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

Copy-Item $exePath (Join-Path $stageDir "veritas-ide.exe") -Force
Copy-Item (Join-Path $PSScriptRoot "install.ps1") (Join-Path $stageDir "install.ps1") -Force
Copy-Item (Join-Path $PSScriptRoot "install.cmd") (Join-Path $stageDir "install.cmd") -Force
Copy-Item (Join-Path $PSScriptRoot "uninstall.ps1") (Join-Path $stageDir "uninstall.ps1") -Force
Copy-Item (Join-Path $PSScriptRoot "INSTALL.md") (Join-Path $stageDir "INSTALL.md") -Force

Copy-Item (Join-Path $repoRoot "README.md") (Join-Path $stageDir "README.md") -Force
Copy-Item (Join-Path $repoRoot "LICENSE") (Join-Path $stageDir "LICENSE") -Force

if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -Force
Remove-Item -Recurse -Force $stageDir

$hash = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  veritas-ide-windows-x64.zip" | Set-Content -Path $shaPath -Encoding ASCII

$zipSize = (Get-Item $zipPath).Length
Write-Host "[OK] Built bundle : $zipPath ($zipSize bytes)" -ForegroundColor Green
Write-Host "[OK] SHA256       : $hash" -ForegroundColor Green
Write-Host "[OK] Checksum file: $shaPath" -ForegroundColor Green
