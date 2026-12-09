<#
.SYNOPSIS
    Installs TerminOS Browser strictly inside the present working directory (never on C: drive).
#>
param(
    [string]$InstallDir = (Join-Path $PSScriptRoot "TerminOS-Browser-Installed")
)

$ErrorActionPreference = "Stop"

# Safety check: refuse installing onto C:\
$Resolved = [System.IO.Path]::GetFullPath($InstallDir)
if ($Resolved.StartsWith("C:\", [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Refusing to install onto C: drive ($Resolved). TerminOS Browser must stay inside $PSScriptRoot."
}

$MingwBin = "C:\ProgramData\mingw64\mingw64\bin"
if (Test-Path $MingwBin) {
    $env:PATH = "$MingwBin;$env:PATH"
}

Write-Host "Building TerminOS Browser (release, pure Rust)..." -ForegroundColor Cyan
Push-Location $PSScriptRoot
try {
    cargo build --release --bin terminos-browser
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }

    $exeSrc = Join-Path $PSScriptRoot "target\x86_64-pc-windows-gnu\release\terminos-browser.exe"
    if (-not (Test-Path $exeSrc)) {
        $exeSrc = Join-Path $PSScriptRoot "target\release\terminos-browser.exe"
    }

    New-Item -ItemType Directory -Force -Path $Resolved | Out-Null
    $exeDst = Join-Path $Resolved "terminos-browser.exe"
    Copy-Item $exeSrc $exeDst -Force

    # Bundle any MinGW runtime DLLs next to the executable so Explorer launches require zero system PATH edits
    foreach ($dll in @("libgcc_s_seh-1.dll", "libwinpthread-1.dll", "libstdc++-6.dll")) {
        $dllPath = Join-Path $MingwBin $dll
        if (Test-Path $dllPath) {
            Copy-Item $dllPath (Join-Path $Resolved $dll) -Force
        }
    }

    foreach ($folder in @("assets", "filters", "extensions")) {
        $src = Join-Path $PSScriptRoot $folder
        $dst = Join-Path $Resolved $folder
        if (Test-Path $src) {
            New-Item -ItemType Directory -Force -Path $dst | Out-Null
            Copy-Item (Join-Path $src "*") $dst -Recurse -Force
        }
    }

    $dataDir = Join-Path $Resolved "data"
    New-Item -ItemType Directory -Force -Path $dataDir | Out-Null

    $launcher = Join-Path $PSScriptRoot "Launch-TerminOS-Browser.cmd"
    $cmdBody = "@echo off`r`nset TERMINOS_HOME=$Resolved`r`nstart `"`" `"$exeDst`" %*`r`n"
    [System.IO.File]::WriteAllText($launcher, $cmdBody, [System.Text.Encoding]::ASCII)

    Write-Host "Installed TerminOS Browser into: $Resolved" -ForegroundColor Green
    Write-Host "Portable Data Directory:         $dataDir" -ForegroundColor Green
    Write-Host "Launcher created at:             $launcher" -ForegroundColor Green
} finally {
    Pop-Location
}
