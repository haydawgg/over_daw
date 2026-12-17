<#
.SYNOPSIS
    Downloads free CLAP plug-ins that work in OverDAW and installs them for the current user.

.DESCRIPTION
    Reads plugins/free-clap-plugins.json. Open-source plug-ins are downloaded from their
    official GitHub releases and copied to the per-user CLAP folder
    (%LOCALAPPDATA%\Programs\Common\CLAP), which OverDAW scans. No admin rights are needed.
    Freeware that may not be redistributed is listed with its download page instead.

    After installing, open OverDAW and press Scan in the Plug-ins section of the track inspector.

.EXAMPLE
    .\scripts\install-free-clap-plugins.ps1                  # install the open-source zip plug-ins
    .\scripts\install-free-clap-plugins.ps1 -List            # show everything in the manifest
    .\scripts\install-free-clap-plugins.ps1 -Only surge-xt,dexed
    .\scripts\install-free-clap-plugins.ps1 -IncludeLarge -IncludeInstallers -IncludeTools
    .\scripts\install-free-clap-plugins.ps1 -OpenLinks       # open download pages for freeware
#>
[CmdletBinding()]
param(
    # Install only these manifest ids (see -List).
    [string[]]$Only,
    # Also install very large downloads (Cardinal, ~1.1 GB).
    [switch]$IncludeLarge,
    # Also download and run plug-ins that only ship as .exe installers (Odin 2, ChowKick).
    [switch]$IncludeInstallers,
    # Also install developer tools (clap-info, clap-validator).
    [switch]$IncludeTools,
    # Open the download page of each freeware plug-in in the browser.
    [switch]$OpenLinks,
    # Print the manifest and exit.
    [switch]$List,
    [string]$Destination = (Join-Path $env:LOCALAPPDATA 'Programs\Common\CLAP'),
    [string]$ToolsDir = (Join-Path $env:LOCALAPPDATA 'OverDAW\tools')
)

$ErrorActionPreference = 'Stop'
# `-Only a,b` arrives as one string when run with `powershell -File`; accept both forms.
$Only = @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
$ProgressPreference = 'SilentlyContinue'  # Invoke-WebRequest is far faster without the progress bar
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$manifestPath = Join-Path $PSScriptRoot '..\plugins\free-clap-plugins.json'
$manifest = Get-Content -Raw -Path $manifestPath | ConvertFrom-Json
$headers = @{ 'User-Agent' = 'overdaw-plugin-installer'; 'Accept' = 'application/vnd.github+json' }
if ($env:GITHUB_TOKEN) { $headers['Authorization'] = "Bearer $env:GITHUB_TOKEN" }
# Asset downloads redirect to a CDN: never send the GitHub token there.
$downloadHeaders = @{ 'User-Agent' = 'overdaw-plugin-installer' }

function Find-Asset($plugin) {
    # Newest release first; take the first one that has a matching asset.
    $releases = Invoke-RestMethod -Headers $headers -Uri "https://api.github.com/repos/$($plugin.repo)/releases?per_page=15"
    foreach ($release in $releases) {
        if ($release.draft) { continue }
        $asset = $release.assets | Where-Object { $_.name -match $plugin.asset } | Select-Object -First 1
        if ($asset) {
            return @{ Release = $release.tag_name; Name = $asset.name; Url = $asset.browser_download_url; Digest = $asset.digest }
        }
    }
    throw "no release asset matching '$($plugin.asset)' in $($plugin.repo)"
}

# Verifies a download against the SHA-256 digest GitHub publishes for the release
# asset and/or the checksum pinned in the manifest's per-plug-in "sha256" map
# (asset file name -> hex digest; used for assets uploaded before GitHub started
# publishing digests). Every available checksum must match; a mismatch aborts the
# install. A package without either digest must not be extracted or run.
function Assert-Digest($plugin, $asset, $path) {
    $expected = @()
    if ($asset.Digest) {
        if ($asset.Digest -notmatch '^sha256:([0-9a-fA-F]{64})$') {
            throw "unsupported digest '$($asset.Digest)' for $($asset.Name)"
        }
        $expected += @{ Source = 'GitHub'; Hash = $Matches[1].ToLowerInvariant() }
    }
    $pinned = if ($plugin.sha256) { $plugin.sha256.PSObject.Properties[$asset.Name] } else { $null }
    if ($pinned) {
        if ($pinned.Value -notmatch '^[0-9a-fA-F]{64}$') {
            throw "malformed pinned checksum for $($asset.Name) in the manifest"
        }
        $expected += @{ Source = 'pinned'; Hash = $pinned.Value.ToLowerInvariant() }
    }
    if (-not $expected) {
        throw "no published or pinned SHA-256 for $($asset.Name); not installed. Use a verified release or ask the publisher for a checksum."
    }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash.ToLowerInvariant()
    foreach ($check in $expected) {
        if ($actual -ne $check.Hash) {
            throw "checksum mismatch for $($asset.Name) ($($check.Source)): expected $($check.Hash), got $actual"
        }
    }
    Write-Host "  verified SHA-256 ($(($expected | ForEach-Object { $_.Source }) -join ' + '))"
}

function Install-FromZip($plugin, $target) {
    $asset = Find-Asset $plugin
    $work = Join-Path ([IO.Path]::GetTempPath()) ("overdaw-" + [Guid]::NewGuid())
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        $zip = Join-Path $work $asset.Name
        Write-Host "  downloading $($asset.Name) ($($asset.Release))"
        Invoke-WebRequest -Headers $downloadHeaders -Uri $asset.Url -OutFile $zip
        Assert-Digest $plugin $asset $zip
        $extracted = Join-Path $work 'x'
        Expand-Archive -Path $zip -DestinationPath $extracted
        if ($plugin.folder) { $target = Join-Path $target $plugin.folder }
        New-Item -ItemType Directory -Force -Path $target | Out-Null
        foreach ($item in $plugin.copy) {
            $source = Join-Path $extracted $item
            if (-not (Test-Path -LiteralPath $source)) { throw "'$item' is missing from $($asset.Name)" }
            $leaf = Split-Path $item -Leaf
            $dest = Join-Path $target $leaf
            # Stage beside the destination, then swap: a failed copy (disk
            # full, file in use by a running host) must leave the working
            # install in place rather than delete it first.
            $suffix = [Guid]::NewGuid().ToString('N').Substring(0, 8)
            $staged = Join-Path $target ".$leaf.overdaw-new-$suffix"
            $backup = Join-Path $target ".$leaf.overdaw-old-$suffix"
            try {
                Copy-Item -LiteralPath $source -Destination $staged -Recurse -Force -ErrorAction Stop
            } catch {
                Remove-Item -LiteralPath $staged -Recurse -Force -ErrorAction SilentlyContinue
                throw "could not stage $leaf (existing install left untouched): $_"
            }
            $hadOld = Test-Path -LiteralPath $dest
            if ($hadOld) { Move-Item -LiteralPath $dest -Destination $backup -ErrorAction Stop }
            try {
                Move-Item -LiteralPath $staged -Destination $dest -ErrorAction Stop
            } catch {
                if ($hadOld) { Move-Item -LiteralPath $backup -Destination $dest -ErrorAction SilentlyContinue }
                Remove-Item -LiteralPath $staged -Recurse -Force -ErrorAction SilentlyContinue
                throw "could not replace $leaf (previous install restored): $_"
            }
            if ($hadOld) { Remove-Item -LiteralPath $backup -Recurse -Force -ErrorAction SilentlyContinue }
            Write-Host "  installed $dest" -ForegroundColor Green
        }
    } finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Install-WithInstaller($plugin) {
    $asset = Find-Asset $plugin
    $work = Join-Path ([IO.Path]::GetTempPath()) ("overdaw-" + [Guid]::NewGuid())
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        $exe = Join-Path $work $asset.Name
        Write-Host "  downloading $($asset.Name) ($($asset.Release))"
        Invoke-WebRequest -Headers $downloadHeaders -Uri $asset.Url -OutFile $exe
        Assert-Digest $plugin $asset $exe
        Write-Host "  running the installer; follow its prompts (choose the CLAP format)" -ForegroundColor Yellow
        Start-Process -FilePath $exe -Wait
    } finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($List) {
    $manifest.plugins | Format-Table id, name, install, license, homepage -AutoSize
    return
}

$installed = @(); $skipped = @(); $failed = @(); $links = @()
foreach ($plugin in $manifest.plugins) {
    if ($Only -and ($Only -notcontains $plugin.id)) { continue }
    $explicit = [bool]$Only
    if ($plugin.install -eq 'link') { $links += $plugin; continue }
    $reason = $null
    if ($plugin.install -eq 'installer' -and -not ($IncludeInstallers -or $explicit)) { $reason = 'installer; use -IncludeInstallers' }
    elseif ($plugin.install -eq 'tool' -and -not ($IncludeTools -or $explicit)) { $reason = 'developer tool; use -IncludeTools' }
    elseif ($plugin.large -and -not ($IncludeLarge -or $explicit)) { $reason = 'large download; use -IncludeLarge' }
    if ($reason) { $skipped += "$($plugin.name) ($reason)"; continue }
    Write-Host "$($plugin.name) [$($plugin.license)]" -ForegroundColor Cyan
    if ($plugin.note) { Write-Host "  note: $($plugin.note)" }
    try {
        if ($plugin.install -eq 'installer') { Install-WithInstaller $plugin }
        elseif ($plugin.install -eq 'tool') { Install-FromZip $plugin $ToolsDir }
        else { Install-FromZip $plugin $Destination }
        $installed += $plugin.name
    } catch {
        Write-Warning "  $($plugin.name) failed: $_"
        $failed += $plugin.name
    }
}

Write-Host ""
Write-Host "Installed: $($installed.Count)" -ForegroundColor Green
$installed | ForEach-Object { Write-Host "  $_" }
if ($skipped) { Write-Host "Skipped:"; $skipped | ForEach-Object { Write-Host "  $_" } }
if ($failed) { Write-Host "Failed:" -ForegroundColor Red; $failed | ForEach-Object { Write-Host "  $_" } }
if ($links) {
    Write-Host ""
    Write-Host "Free, but download them from the author (they can't be redistributed):" -ForegroundColor Cyan
    foreach ($plugin in $links) {
        $note = if ($plugin.note) { " - $($plugin.note)" } else { '' }
        Write-Host ("  {0,-40} {1}{2}" -f $plugin.name, $plugin.homepage, $note)
        if ($OpenLinks) { Start-Process $plugin.homepage }
    }
    Write-Host "  Install their CLAP versions to $Destination or C:\Program Files\Common Files\CLAP."
}
if ($installed -and ($IncludeTools -or $Only)) { Write-Host ""; Write-Host "Developer tools are in $ToolsDir" }
Write-Host ""
Write-Host "Next: open OverDAW, select a track, and press Scan in the Plug-ins section."
