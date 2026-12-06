<#
.SYNOPSIS
    Uninstalls the Nayuta TSF text service. Requires Administrator.

.DESCRIPTION
    1. Unregisters `nayuta_tsf.dll` (`regsvr32 /u /s`).
    2. Stops `nayuta-daemon.exe`.
    3. Removes the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry.
    4. Removes the install directory.

    User data in `%LOCALAPPDATA%\nayuta` and `%APPDATA%\nayuta` is preserved.

.PARAMETER InstallDir
    Installation directory; defaults to `$env:ProgramFiles\Nayuta`.

.EXAMPLE
    pwsh -File frontends\windows\scripts\uninstall.ps1
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:ProgramFiles 'Nayuta')
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$InstallDir = [System.IO.Path]::GetFullPath($InstallDir)

function Write-Step([string]$Message) {
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'uninstall.ps1 must run from an elevated PowerShell (Run as administrator).'
    }
}

Assert-Administrator

Write-Step 'removing Nayuta from the Japanese keyboard list'
try {
    $Tip = '0411:{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B01}{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B02}'
    $Langs = Get-WinUserLanguageList
    $Changed = $false
    foreach ($Lang in $Langs) {
        if ($Lang.InputMethodTips.Remove($Tip)) {
            $Changed = $true
        }
    }
    if ($Changed) {
        Set-WinUserLanguageList $Langs -Force
    }
}
catch {
    Write-Warning "could not remove Nayuta from the user language list: $_"
}

$Dll = Join-Path $InstallDir 'nayuta_tsf.dll'
if (Test-Path -LiteralPath $Dll) {
    Write-Step "unregistering $Dll"
    & regsvr32.exe /u /s $Dll
    if ($LASTEXITCODE -ne 0) {
        # Keep going: a broken DLL must not block the rest of the removal.
        Write-Warning "regsvr32 /u failed (exit $LASTEXITCODE); continuing"
    }
}
else {
    Write-Warning "nayuta_tsf.dll not found in $InstallDir; skipping regsvr32"
}

Write-Step 'stopping nayuta-daemon'
Get-Process -Name 'nayuta-daemon' -ErrorAction SilentlyContinue | ForEach-Object {
    try { $_.Kill() } catch { Write-Warning "could not stop process $($_.Id): $_" }
}

Write-Step 'removing the auto-start entry'
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
if (Test-Path -LiteralPath $RunKey) {
    $Existing = Get-ItemProperty -Path $RunKey -Name 'NayutaDaemon' -ErrorAction SilentlyContinue
    if ($Existing) {
        Remove-ItemProperty -Path $RunKey -Name 'NayutaDaemon'
    }
}

Write-Step "removing $InstallDir"
if (Test-Path -LiteralPath $InstallDir) {
    Remove-Item -LiteralPath $InstallDir -Recurse -Force
}

Write-Host ''
Write-Host 'Nayuta is uninstalled.' -ForegroundColor Green
Write-Host "User data was kept in $env:LOCALAPPDATA\nayuta and $env:APPDATA\nayuta; delete those folders to reset learning."
