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

$mcpStageDir = Join-Path $stageDir "mcp"
New-Item -ItemType Directory -Force -Path $mcpStageDir | Out-Null
foreach ($mcpFile in @("README.md", "rea-mcp.example.json")) {
    Copy-Item (Join-Path (Join-Path $repoRoot "mcp") $mcpFile) (Join-Path $mcpStageDir $mcpFile) -Force
}

if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -Force
# Use standard forward-slash paths inside the archive for cross-platform extraction.
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::Open($zipPath, [IO.Compression.ZipArchiveMode]::Update)
try {
    foreach ($entry in @($archive.Entries)) {
        if ($entry.FullName.Contains('\')) {
            $normalized = $archive.CreateEntry($entry.FullName.Replace('\', '/'))
            $normalized.LastWriteTime = $entry.LastWriteTime
            $sourceStream = $entry.Open()
            $targetStream = $normalized.Open()
            try { $sourceStream.CopyTo($targetStream) }
            finally { $sourceStream.Dispose(); $targetStream.Dispose() }
            $entry.Delete()
        }
    }
}
finally { $archive.Dispose() }
Remove-Item -Recurse -Force $stageDir

$hash = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  veritas-ide-windows-x64.zip" | Set-Content -Path $shaPath -Encoding ASCII

$zipSize = (Get-Item $zipPath).Length
Write-Host "[OK] Built bundle : $zipPath ($zipSize bytes)" -ForegroundColor Green
Write-Host "[OK] SHA256       : $hash" -ForegroundColor Green
Write-Host "[OK] Checksum file: $shaPath" -ForegroundColor Green
