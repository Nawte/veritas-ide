<#
.SYNOPSIS
    Clean per-user Windows uninstaller for Veritas IDE.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "VeritasIDE"),
    [string]$ConfigDir = (Join-Path $env:APPDATA "VeritasIDE"),
    [switch]$PurgeConfig,
    [switch]$KeepConfig,
    [switch]$SkipPathUpdate,
    [switch]$SkipShortcut
)

$ErrorActionPreference = "Stop"
Write-Host "Uninstalling Veritas IDE..." -ForegroundColor Cyan
$binDir = Join-Path $InstallDir "bin"

if (-not $SkipPathUpdate) {
    $currentPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if (-not [string]::IsNullOrWhiteSpace($currentPath)) {
        $filtered = $currentPath.Split(";") | Where-Object {
            -not [string]::IsNullOrWhiteSpace($_) -and ($_.TrimEnd("\") -ine $binDir.TrimEnd("\"))
        }
        [Environment]::SetEnvironmentVariable("Path", ($filtered -join ";"), "User")
        Write-Host "[OK] Removed $binDir from User PATH." -ForegroundColor Green
    }
}

if (-not $SkipShortcut) {
    $shortcutPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\Veritas IDE.lnk"
    if (Test-Path $shortcutPath) {
        Remove-Item -Force $shortcutPath
        Write-Host "[OK] Removed Start Menu shortcut: $shortcutPath" -ForegroundColor Green
    }
}

if (Test-Path $InstallDir) {
    Remove-Item -Recurse -Force $InstallDir
    Write-Host "[OK] Removed install directory: $InstallDir" -ForegroundColor Green
} else {
    Write-Host "[INFO] Install directory not found: $InstallDir" -ForegroundColor Yellow
}

if (Test-Path $ConfigDir) {
    $shouldPurge = $false
    if ($PurgeConfig) {
        $shouldPurge = $true
    } elseif ($KeepConfig) {
        $shouldPurge = $false
    } else {
        $ans = Read-Host "Remove global configuration in '$ConfigDir'? [y/N]"
        if ($ans -match '^(y|yes)$') { $shouldPurge = $true }
    }
    if ($shouldPurge) {
        Remove-Item -Recurse -Force $ConfigDir
        Write-Host "[OK] Removed global config: $ConfigDir" -ForegroundColor Green
    } else {
        Write-Host "[OK] Preserved global config: $ConfigDir" -ForegroundColor DarkGreen
    }
}

Write-Host "Veritas IDE uninstalled." -ForegroundColor Cyan
