<#
.SYNOPSIS
    Installs the Nayuta TSF text service. Requires Administrator.

.DESCRIPTION
    1. Copies the release bundle to `C:\Program Files\Nayuta` (or `-InstallDir`).
    2. Grants AppContainer read/execute access with `icacls`, so UWP hosts (Notepad, Edge, WinUI)
       can load `nayuta_tsf.dll`.
    3. Registers the text service with `regsvr32 /s`.
    4. Adds `nayuta-daemon.exe` to `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
    5. Starts `nayuta-daemon.exe` hidden.

.PARAMETER SourceDir
    Directory holding the built bundle. Defaults to the directory holding this script when
    `nayuta_tsf.dll` sits next to it (an unzipped CI bundle), otherwise to
    `dist\nayuta-windows-x64` in the repository root.

.PARAMETER InstallDir
    Target directory; defaults to `$env:ProgramFiles\Nayuta`.

.PARAMETER NoAutoStart
    Do not add the daemon to the Run key or start it now.

.EXAMPLE
    pwsh -File frontends\windows\scripts\install.ps1
#>
[CmdletBinding()]
param(
    [string]$SourceDir,
    [string]$InstallDir = (Join-Path $env:ProgramFiles 'Nayuta'),
    [switch]$NoAutoStart
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# An unzipped CI bundle runs this script outside a checkout, so the repository root is optional.
$RepoRoot = $null
$RepoRootCandidate = Join-Path $PSScriptRoot '..\..\..'
if (Test-Path -LiteralPath $RepoRootCandidate) {
    $RepoRoot = (Resolve-Path -LiteralPath $RepoRootCandidate).Path
}
if (-not $SourceDir) {
    if (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'nayuta_tsf.dll')) {
        # Unzipped bundle: the binaries live in the same directory as this script.
        $SourceDir = $PSScriptRoot
    }
    elseif ($RepoRoot) {
        $SourceDir = Join-Path $RepoRoot 'dist\nayuta-windows-x64'
    }
    else {
        throw 'cannot locate the bundle: pass -SourceDir <dir> holding nayuta_tsf.dll and nayuta-daemon.exe'
    }
}
$SourceDir = [System.IO.Path]::GetFullPath($SourceDir)
$InstallDir = [System.IO.Path]::GetFullPath($InstallDir)

function Write-Step([string]$Message) {
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'install.ps1 must run from an elevated PowerShell (Run as administrator).'
    }
}

Assert-Administrator

if (-not (Test-Path -LiteralPath $SourceDir)) {
    throw "bundle directory not found: $SourceDir (unzip the release bundle or build it with scripts\build.ps1 first)"
}

$Dll = Join-Path $InstallDir 'nayuta_tsf.dll'
$Daemon = Join-Path $InstallDir 'nayuta-daemon.exe'
foreach ($Required in @(
        (Join-Path $SourceDir 'nayuta_tsf.dll'),
        (Join-Path $SourceDir 'nayuta-daemon.exe'))) {
    if (-not (Test-Path -LiteralPath $Required)) {
        throw "missing required file: $Required (unzip the release bundle or build it with scripts\build.ps1 first)"
    }
}

Write-Step "stopping a running nayuta-daemon"
Get-Process -Name 'nayuta-daemon' -ErrorAction SilentlyContinue | ForEach-Object {
    try { $_.CloseMainWindow() | Out-Null } catch { }
    if (-not $_.HasExited) { $_.Kill() }
}

Write-Step "copying bundle to $InstallDir"
New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
Copy-Item -Path (Join-Path $SourceDir '*') -Destination $InstallDir -Recurse -Force

Write-Step 'granting AppContainer access (icacls)'
# ALL APPLICATION PACKAGES and ALL RESTRICTED APPLICATION PACKAGES: without these, UWP hosts
# cannot read the DLL and silently fall back to their own input.
& icacls $InstallDir /grant '*S-1-15-2-1:(OI)(CI)RX' /T /C | Out-Host
if ($LASTEXITCODE -ne 0) { throw "icacls failed for ALL APPLICATION PACKAGES (exit $LASTEXITCODE)" }
& icacls $InstallDir /grant '*S-1-15-2-2:(OI)(CI)RX' /T /C | Out-Host
if ($LASTEXITCODE -ne 0) { throw "icacls failed for ALL RESTRICTED APPLICATION PACKAGES (exit $LASTEXITCODE)" }

Write-Step "registering $Dll"
& regsvr32.exe /s $Dll
if ($LASTEXITCODE -ne 0) { throw "regsvr32 failed (exit $LASTEXITCODE); check that $Dll is a valid TSF DLL" }

Write-Step 'enabling Nayuta in the Japanese keyboard list'
try {
    $Tip = '0411:{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B01}{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B02}'
    $Langs = Get-WinUserLanguageList
    $Ja = $Langs | Where-Object { $_.LanguageTag -match '^ja(-|$)' } | Select-Object -First 1
    if (-not $Ja) {
        $Added = New-WinUserLanguageList -Language 'ja'
        $Langs.Add($Added[0])
        $Ja = $Added[0]
    }
    if ($Ja.InputMethodTips -notcontains $Tip) {
        $Ja.InputMethodTips.Add($Tip)
        Set-WinUserLanguageList $Langs -Force
    }
}
catch {
    Write-Warning "could not add Nayuta to the user language list automatically: $_"
}

if (-not $NoAutoStart) {
    Write-Step 'registering the daemon for auto-start'
    $RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    if (-not (Test-Path -LiteralPath $RunKey)) {
        New-Item -Path $RunKey -Force | Out-Null
    }
    Set-ItemProperty -Path $RunKey -Name 'NayutaDaemon' -Value ('"{0}"' -f $Daemon)

    Write-Step 'starting nayuta-daemon'
    Start-Process -FilePath $Daemon -WindowStyle Hidden
}

Write-Host ''
Write-Host 'Nayuta is installed.' -ForegroundColor Green
Write-Host 'Enable it in Settings -> Time & language -> Language & region -> 日本語 -> Keyboards: Nayuta.'
Write-Host "User data stays in $env:LOCALAPPDATA\nayuta and $env:APPDATA\nayuta."
