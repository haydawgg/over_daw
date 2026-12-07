<#
.SYNOPSIS
    Builds OverDAW's built-in plug-ins as OverDAW.clap so other CLAP hosts can use them.
    OverDAW itself does not need this; the plug-ins are compiled into the app.
#>
param([string]$Destination = (Join-Path $env:LOCALAPPDATA 'Programs\Common\CLAP'))
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    cargo build --release -p overdaw-clap
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
    New-Item -ItemType Directory -Force -Path $Destination | Out-Null
    Copy-Item -Force 'target\release\overdaw_clap.dll' (Join-Path $Destination 'OverDAW.clap')
    Write-Host "Installed $(Join-Path $Destination 'OverDAW.clap')"
} finally { Pop-Location }
