<#
.SYNOPSIS
    Per-user Windows installer for Continual Intelligence Veritas IDE (no admin required).
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "VeritasIDE"),
    [string]$SourceBinary = "",
    [switch]$SkipPathUpdate,
    [switch]$SkipShortcut,
    [switch]$SkipSetup
)

$ErrorActionPreference = "Stop"

Write-Host "============================================================" -ForegroundColor Cyan
Write-Host "  Veritas IDE - Per-User Windows Installer" -ForegroundColor Cyan
Write-Host "  Local-First. Zero Accounts. Zero Hidden Telemetry." -ForegroundColor Cyan
Write-Host "============================================================" -ForegroundColor Cyan

# Locate veritas-ide.exe
if ([string]::IsNullOrWhiteSpace($SourceBinary)) {
    $candidates = @(
        (Join-Path $PSScriptRoot "veritas-ide.exe"),
        (Join-Path (Split-Path $PSScriptRoot -Parent) "target\release\veritas-ide.exe")
    )
    $SourceBinary = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}

if ([string]::IsNullOrWhiteSpace($SourceBinary) -or -not (Test-Path $SourceBinary)) {
    throw "Could not find veritas-ide.exe next to install.ps1 or in ..\target\release\. Build with cargo build --release first or pass -SourceBinary."
}

$binDir = Join-Path $InstallDir "bin"
$compDir = Join-Path $InstallDir "completions"
$destExe = Join-Path $binDir "veritas-ide.exe"

New-Item -ItemType Directory -Force -Path $binDir | Out-Null
New-Item -ItemType Directory -Force -Path $compDir | Out-Null

Copy-Item -Path $SourceBinary -Destination $destExe -Force
Write-Host "[OK] Installed binary: $destExe" -ForegroundColor Green

# Copy uninstaller into install directory for convenience
$uninstallerSrc = Join-Path $PSScriptRoot "uninstall.ps1"
if (Test-Path $uninstallerSrc) {
    Copy-Item -Path $uninstallerSrc -Destination (Join-Path $InstallDir "uninstall.ps1") -Force
}

# Generate PowerShell tab completions
$compFile = Join-Path $compDir "veritas-ide.ps1"
& $destExe completions powershell --output $compFile
Write-Host "[OK] Installed PowerShell completions: $compFile" -ForegroundColor Green

# Add bin directory to User PATH cleanly without duplicates
if (-not $SkipPathUpdate) {
    $currentPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $entries = @()
    if (-not [string]::IsNullOrWhiteSpace($currentPath)) {
        $entries = $currentPath.Split(";") | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    }
    $alreadyPresent = $entries | Where-Object { $_.TrimEnd("\") -ieq $binDir.TrimEnd("\") }
    if (-not $alreadyPresent) {
        $newPath = (($entries + $binDir) -join ";")
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        Write-Host "[OK] Added $binDir to User PATH." -ForegroundColor Green
    } else {
        Write-Host "[OK] $binDir is already in User PATH." -ForegroundColor DarkGreen
    }
    if (-not (($env:Path.Split(";")) | Where-Object { $_.TrimEnd("\") -ieq $binDir.TrimEnd("\") })) {
        $env:Path = "$env:Path;$binDir"
    }
}

# Create Start Menu shortcut
if (-not $SkipShortcut) {
    $startMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
    if (Test-Path $startMenuDir) {
        $shortcutPath = Join-Path $startMenuDir "Veritas IDE.lnk"
        $wsh = New-Object -ComObject WScript.Shell
        $sc = $wsh.CreateShortcut($shortcutPath)
        $sc.TargetPath = "powershell.exe"
        $sc.Arguments = "-NoExit -Command `"& '$destExe' repl`""
        $sc.WorkingDirectory = $env:USERPROFILE
        $sc.Description = "Continual Intelligence Veritas IDE (Local-First AI Coding Workspace)"
        $sc.Save()
        Write-Host "[OK] Created Start Menu shortcut: $shortcutPath" -ForegroundColor Green
    }
}

Write-Host ""
Write-Host "Installation complete!" -ForegroundColor Cyan
Write-Host "  Binary      : $destExe"
Write-Host "  Completions : $compFile"
Write-Host "  Tip         : Add '. `"$compFile`"' to your PowerShell profile for tab completion."
Write-Host ""

if (-not $SkipSetup) {
    Write-Host "Launching first-run setup wizard (provider & privacy/data-sharing choice)..." -ForegroundColor Yellow
    & $destExe setup --global
}
