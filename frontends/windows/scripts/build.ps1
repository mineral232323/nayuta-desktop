<#
.SYNOPSIS
    Builds the Nayuta Windows release bundle.

.DESCRIPTION
    Builds `nayuta-daemon.exe`, `nayuta-cli.exe`, `nayuta_tsf.dll` and `nayuta-settings.exe` in
    release mode and assembles a ready-to-install tree in `dist\nayuta-windows-x64\`.

    `assets\` is copied when present, and `onnxruntime.dll` is copied when it can be found either in
    the repository root or next to this script's repository (`-OnnxRuntime <path>` overrides the
    lookup).

    The install and uninstall scripts and the frontend README are copied alongside the binaries, so
    the bundle can be zipped and installed on another machine as-is.

.PARAMETER OutDir
    Bundle directory; defaults to `dist\nayuta-windows-x64` in the repository root.

.PARAMETER OnnxRuntime
    Path to a win-x64 `onnxruntime.dll`. Optional.

.PARAMETER SkipSettings
    Skip the Tauri settings application (useful for a fast IME-only build).

.EXAMPLE
    pwsh -File frontends\windows\scripts\build.ps1
#>
[CmdletBinding()]
param(
    [string]$OutDir,
    [string]$OnnxRuntime,
    [switch]$SkipSettings
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
if (-not $OutDir) {
    $OutDir = Join-Path $RepoRoot 'dist\nayuta-windows-x64'
}
$OutDir = [System.IO.Path]::GetFullPath($OutDir)

function Write-Step([string]$Message) {
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Get-Artifact([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) {
        throw "expected build artifact missing: $Path"
    }
    return (Resolve-Path -LiteralPath $Path).Path
}

Push-Location $RepoRoot
try {
    Write-Step 'building release binaries (daemon, CLI, TSF DLL)'
    cargo build --release `
        --package nayuta-daemon `
        --package nayuta-cli `
        --package nayuta-tsf
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }

    $SettingsExe = $null
    if (-not $SkipSettings) {
        Write-Step 'building nayuta-settings (Tauri)'
        cargo build --release --manifest-path (Join-Path $RepoRoot 'apps\nayuta-settings\Cargo.toml')
        if ($LASTEXITCODE -ne 0) { throw "cargo build of nayuta-settings failed with exit code $LASTEXITCODE" }
        $SettingsExe = Get-Artifact (Join-Path $RepoRoot 'apps\nayuta-settings\target\release\nayuta-settings.exe')
    }

    Write-Step "assembling $OutDir"
    if (Test-Path -LiteralPath $OutDir) { Remove-Item -LiteralPath $OutDir -Recurse -Force }
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

    $TargetDir = Join-Path $RepoRoot 'target\release'
    Copy-Item -LiteralPath (Get-Artifact (Join-Path $TargetDir 'nayuta-daemon.exe')) -Destination $OutDir
    Copy-Item -LiteralPath (Get-Artifact (Join-Path $TargetDir 'nayuta-cli.exe')) -Destination $OutDir
    Copy-Item -LiteralPath (Get-Artifact (Join-Path $TargetDir 'nayuta_tsf.dll')) -Destination $OutDir
    if ($SettingsExe) {
        Copy-Item -LiteralPath $SettingsExe -Destination $OutDir
    }

    Write-Step 'copying install scripts and README'
    foreach ($Doc in @(
            (Join-Path $PSScriptRoot 'install.ps1'),
            (Join-Path $PSScriptRoot 'uninstall.ps1'),
            (Join-Path $PSScriptRoot '..\README.md'))) {
        Copy-Item -LiteralPath (Get-Artifact $Doc) -Destination $OutDir
    }

    $Assets = Join-Path $RepoRoot 'assets'
    if (Test-Path -LiteralPath $Assets) {
        Write-Step 'copying assets'
        Copy-Item -LiteralPath $Assets -Destination $OutDir -Recurse
    }
    else {
        Write-Warning "assets\ not found; run scripts/setup_assets.sh (or copy the dictionary) before packaging"
    }

    if (-not $OnnxRuntime) {
        foreach ($Candidate in @(
                (Join-Path $RepoRoot 'onnxruntime.dll'),
                (Join-Path $TargetDir 'onnxruntime.dll'),
                (Join-Path $RepoRoot 'vendor\onnxruntime\onnxruntime.dll'))) {
            if (Test-Path -LiteralPath $Candidate) {
                $OnnxRuntime = $Candidate
                break
            }
        }
    }
    if ($OnnxRuntime) {
        Write-Step 'copying onnxruntime.dll'
        Copy-Item -LiteralPath (Get-Artifact $OnnxRuntime) -Destination $OutDir
    }
    else {
        Write-Warning 'onnxruntime.dll not found; the daemon will start in Degraded mode (dictionary + bigram only)'
    }

    Write-Host ''
    Write-Host "bundle ready: $OutDir" -ForegroundColor Green
    Get-ChildItem -LiteralPath $OutDir | Select-Object Name, Length | Format-Table -AutoSize
}
finally {
    Pop-Location
}
