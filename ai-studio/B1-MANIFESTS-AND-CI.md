# OverDAW AI Studio context - Workspace manifests, build scripts and CI

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (10 files):
- `Cargo.toml` (41 lines, 1.1 KB)
- `.gitignore` (4 lines, 0.0 KB)
- `.github/workflows/ci.yml` (82 lines, 3.7 KB)
- `scripts/build-overdaw-clap.ps1` (15 lines, 0.7 KB)
- `scripts/build-overdaw-clap.sh` (15 lines, 0.5 KB)
- `scripts/install-free-clap-plugins.ps1` (205 lines, 10.4 KB)
- `plugins/README.md` (44 lines, 2.9 KB)
- `plugins/free-clap-plugins.json` (209 lines, 7.5 KB)
- `crates/overdaw-clap/Cargo.toml` (18 lines, 0.5 KB)
- `crates/overdaw-clap/src/lib.rs` (6 lines, 0.3 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `Cargo.toml` (41 lines, 1.1 KB)

````toml
[workspace]
resolver = "2"
members = [
    "crates/daw-core",
    "crates/daw-engine",
    "crates/daw-ui",
    "crates/daw-plugins",
    "crates/overdaw-clap",
]

[workspace.package]
version = "0.1.0"
edition = "2024"
license = "MIT OR Apache-2.0"

[workspace.dependencies]
daw-core = { path = "crates/daw-core" }
daw-engine = { path = "crates/daw-engine" }
daw-plugins = { path = "crates/daw-plugins" }
serde = { version = "1.0", features = ["derive", "rc"] }
serde_json = "1.0"
cpal = "0.18"
rtrb = "0.4"
hound = "3.5"
midly = "0.5"
midir = "0.11"
symphonia = { version = "0.5", default-features = false, features = ["wav", "flac", "mp3", "ogg", "vorbis", "pcm"] }
clack-host = "0.2"
clack-extensions = { version = "0.2", features = ["clack-host", "audio-ports", "note-ports", "params", "state", "log", "latency", "tail", "gui"] }
clack-plugin = "0.2"
eframe = "0.38"
egui = "0.38"
assert_no_alloc = "1.1"
tempfile = "3.27"
memmap2 = "0.9"
same-file = "1.0"
rfd = "0.17"
directories = "6.0.0"
rustysynth = "1.3"
sha2 = "0.10"
ureq = { version = "2", default-features = false, features = ["tls"] }
````

### FILE `.gitignore` (4 lines, 0.0 KB)

````text
/target/
**/*.rs.bk
.DS_Store
Thumbs.db
````

### FILE `.github/workflows/ci.yml` (82 lines, 3.7 KB)

````yaml
name: CI

on:
  push:
    branches: [main]
  pull_request:

env:
  CARGO_TERM_COLOR: always

jobs:
  check:
    name: fmt, clippy, test (${{ matrix.os }})
    strategy:
      fail-fast: false
      matrix:
        os: [ubuntu-latest, windows-latest, macos-latest]
    runs-on: ${{ matrix.os }}
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with:
          components: rustfmt, clippy
      - name: Install Linux audio and windowing headers
        if: runner.os == 'Linux'
        run: |
          sudo apt-get update
          sudo apt-get install -y libasound2-dev libudev-dev libxkbcommon-dev libjack-jackd2-dev libpipewire-0.3-dev libspa-0.2-dev
      - uses: Swatinem/rust-cache@v2
      - run: cargo fmt --all -- --check
      - run: cargo clippy --workspace --all-targets -- -D warnings
      - run: cargo test --workspace
      - name: Check the CLAP bundle crate
        run: cargo check -p overdaw-clap
      # The ONNX Runtime audio-to-MIDI backends are feature-gated, so the
      # default build above never compiles them. Check (and lint) them here.
      # Compilation only: transcription models are downloaded on first use
      # at runtime, never by the build, and no ONNX test runs.
      - name: Check the ONNX audio-to-MIDI backends
        run: |
          cargo clippy -p daw-engine --features onnx --all-targets -- -D warnings
          cargo check -p daw-ui --features onnx
      # NOTE: no `cargo check --workspace --all-features` here: it would
      # also enable `realtime-dbus` (system dbus headers not installed
      # above), even though cpal's `asio` sys dep is Windows-target-gated.
      # The explicit per-backend checks below cover the optional backends.
      - name: Check Linux JACK/PipeWire backends
        if: runner.os == 'Linux'
        run: cargo check -p daw-ui --features jack,pipewire
      - name: Release-build the CLAP bundle and verify its entry symbol (Linux)
        if: runner.os == 'Linux'
        run: |
          cargo build --release -p overdaw-clap
          nm -D target/release/liboverdaw_clap.so | grep clap_entry
      # asio-sys's build script extracts the SDK with PowerShell's
      # Expand-Archive, which fails on the runner's PowerShell 7
      # ("Cannot find an overload for ExtractToDirectory"). Fetch and
      # unpack it ourselves and hand the build script CPAL_ASIO_DIR.
      - name: Fetch ASIO SDK (Windows)
        if: runner.os == 'Windows'
        shell: bash
        run: |
          tmp=$(cygpath -u "$RUNNER_TEMP")
          curl -fsSL --retry 3 -o "$tmp/asio_sdk.zip" https://www.steinberg.net/asiosdk
          mkdir -p "$tmp/asio_extract"
          # Windows' bsdtar reads zip; Git Bash's GNU tar does not.
          /c/Windows/System32/tar.exe -xf "$(cygpath -w "$tmp/asio_sdk.zip")" -C "$(cygpath -w "$tmp/asio_extract")"
          sdk=$(find "$tmp/asio_extract" -mindepth 1 -maxdepth 1 -type d -iname 'asio*' | head -1)
          test -f "$sdk/common/asio.h"
          # Forward slashes: bindgen shell-splits BINDGEN_EXTRA_CLANG_ARGS,
          # which would eat backslashes as escapes.
          echo "CPAL_ASIO_DIR=$(cygpath -m "$sdk")" >> "$GITHUB_ENV"
      - name: Check Windows ASIO backend
        if: runner.os == 'Windows'
        # Current SDK headers include `host/pc/asiolist.h` relative to the
        # SDK root, which asio-sys 0.4 does not put on either include path.
        # bindgen only parses headers, so let the runner's libclang read an
        # MSVC STL that expects a newer Clang.
        env:
          CXXFLAGS: /I${{ env.CPAL_ASIO_DIR }}
          BINDGEN_EXTRA_CLANG_ARGS: -I${{ env.CPAL_ASIO_DIR }} -D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH
        run: cargo check -p daw-ui --features asio
````

### FILE `scripts/build-overdaw-clap.ps1` (15 lines, 0.7 KB)

````powershell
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
````

### FILE `scripts/build-overdaw-clap.sh` (15 lines, 0.5 KB)

````bash
#!/usr/bin/env sh
# Builds OverDAW's built-in plug-ins as OverDAW.clap so other CLAP hosts can use them.
# OverDAW itself does not need this; the plug-ins are compiled into the app.
set -eu
cd "$(dirname "$0")/.."
dest="${1:-$HOME/.clap}"

mkdir -p "$dest"
case "$(uname)" in
  Darwin) echo "macOS needs a .clap bundle directory; this helper only handles Linux" >&2; exit 1 ;;
  *) lib=target/release/liboverdaw_clap.so ;;
esac
cargo build --release -p overdaw-clap
cp "$lib" "$dest/OverDAW.clap"
echo "Installed $dest/OverDAW.clap"
````

### FILE `scripts/install-free-clap-plugins.ps1` (205 lines, 10.4 KB)

````powershell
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
# install. An asset with neither is reported instead of silently trusted.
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
        Write-Warning "  no published or pinned checksum for $($asset.Name); installed without verification"
        return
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
````

### FILE `plugins/README.md` (44 lines, 2.9 KB)

````markdown
# Plug-ins for OverDAW

## Built in

These ship inside OverDAW and appear in every track's **Plug-ins** list without scanning:

| Plug-in | Type | What it does |
| --- | --- | --- |
| OverDAW Drums | Instrument | Synthesized kit on the General MIDI drum map: kick C2 (36), rim C♯2, snare D2, clap D♯2, closed hat F♯2, open hat A♯2, toms, crash, ride, cowbell. Kick tune/decay, snare snap/decay, open-hat decay, tom tune, drive, level. |
| OverDAW FM Keys | Instrument | Eight-voice two-operator FM synth for electric pianos and bells. Ratio, brightness, tine decay, ADSR, velocity, stereo detune. |
| OverDAW Chorus | Effect | Stereo chorus with rate, depth, delay, width, feedback and mix. |
| OverDAW Compressor | Effect | Stereo-linked soft-knee compressor with makeup gain and parallel mix. |
| OverDAW Reverb | Effect | Stereo Freeverb-style room with size, damping, pre-delay, width and mix. |
| OverDAW Delay | Effect | Stereo echo with time, feedback, ping-pong, a darkening tone filter and mix. |
| OverDAW EQ | Effect | Parametric equalizer with high-pass, peaking bands, low/high shelves and low-pass. |
| OverDAW Limiter | Effect | Brick-wall limiter with input gain, release and ceiling; reports gain reduction. |
| OverDAW Sampler | Instrument | Plays a loaded audio file with start/end, loop and one-shot modes, pitch and level. |

All parameters are automatable and saved with the project. The source is in `crates/daw-plugins`.
They pass every applicable [clap-validator](https://github.com/free-audio/clap-validator) test.

To use them in another DAW, build `OverDAW.clap` with `scripts/build-overdaw-clap.ps1` (Windows)
or `scripts/build-overdaw-clap.sh` (Linux).

## Free third-party plug-ins

[`free-clap-plugins.json`](free-clap-plugins.json) lists free CLAP plug-ins that work in OverDAW.
On Windows, install them with:

```powershell
.\scripts\install-free-clap-plugins.ps1              # Surge XT, Dexed, OB-Xf, Six Sines, Shortcircuit XT, Floe
.\scripts\install-free-clap-plugins.ps1 -List        # everything in the list
.\scripts\install-free-clap-plugins.ps1 -IncludeLarge -IncludeInstallers -IncludeTools   # + Cardinal, Odin 2, ChowKick, clap-info, clap-validator
.\scripts\install-free-clap-plugins.ps1 -Only dexed,surge-xt
.\scripts\install-free-clap-plugins.ps1 -OpenLinks   # open download pages for Vital, u-he, BlauKraut, Full Bucket
```

The script downloads each plug-in from its official GitHub release and copies it to
`%LOCALAPPDATA%\Programs\Common\CLAP`. That folder needs no admin rights, and OverDAW scans it
along with `C:\Program Files\Common Files\CLAP`. Afterwards, press **Scan** in the Plug-ins section.

The plug-ins themselves are not stored in this repository. The freeware ones (Vital, Zebralette 3, Tyrell N6,
Charlatan 3, Full Bucket Music/DrumTraqs) don't allow redistribution. The open-source ones are
hundreds of megabytes of GPL binaries that are better fetched fresh from their authors.
````

### FILE `plugins/free-clap-plugins.json` (209 lines, 7.5 KB)

````json
{
  "about": "Free CLAP plug-ins that work in OverDAW. Read by scripts/install-free-clap-plugins.ps1. Binaries are not stored in this repository; the script downloads each one from its author's official release. Assets GitHub publishes no digest for are pinned in a plug-in's \"sha256\" map (asset file name to SHA-256); the script verifies against it and warns when neither exists.",
  "plugins": [
    {
      "id": "surge-xt",
      "name": "Surge XT",
      "vendor": "Surge Synth Team",
      "kind": "instrument + effects",
      "license": "GPL-3.0",
      "homepage": "https://surge-synthesizer.github.io/",
      "install": "zip",
      "repo": "surge-synthesizer/releases-xt",
      "asset": "^surge-xt-win64-[0-9.]+-portable-install\\.zip$",
      "copy": ["Surge Synth Team"],
      "note": "Portable build: the synth and its factory data live together in one folder.",
      "sha256": { "surge-xt-win64-1.3.4-portable-install.zip": "a5f2376702ad218c0382640ed0c7b9ebb222ba2410a210879899c0f726859d8e" }
    },
    {
      "id": "dexed",
      "name": "Dexed",
      "vendor": "Digital Suburban",
      "kind": "instrument (DX7 FM)",
      "license": "GPL-3.0",
      "homepage": "https://asb2m10.github.io/dexed/",
      "install": "zip",
      "repo": "asb2m10/dexed",
      "asset": "^Dexed-[0-9.]+-win\\.zip$",
      "copy": ["Dexed.clap"],
      "folder": "Dexed"
    },
    {
      "id": "ob-xf",
      "name": "OB-Xf",
      "vendor": "Surge Synth Team",
      "kind": "instrument (Oberheim-style poly)",
      "license": "GPL-3.0",
      "homepage": "https://github.com/surge-synthesizer/OB-Xf",
      "install": "zip",
      "repo": "surge-synthesizer/OB-Xf",
      "asset": "^ob-xf-Windows-v[0-9.]+\\.zip$",
      "copy": ["obxf_products/OB-Xf.clap"],
      "folder": "OB-Xf",
      "note": "Factory patches and themes come with the .exe installer from the same release page."
    },
    {
      "id": "six-sines",
      "name": "Six Sines",
      "vendor": "BaconPaul",
      "kind": "instrument (6-op FM / additive)",
      "license": "GPL-3.0",
      "homepage": "https://github.com/baconpaul/six-sines",
      "install": "zip",
      "repo": "baconpaul/six-sines",
      "asset": "^six-sines-Windows-[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9a-f]+\\.zip$",
      "copy": ["installer_copy/Six Sines.clap"],
      "folder": "Six Sines"
    },
    {
      "id": "shortcircuit-xt",
      "name": "Shortcircuit XT",
      "vendor": "Surge Synth Team",
      "kind": "instrument (sampler)",
      "license": "GPL-3.0",
      "homepage": "https://github.com/surge-synthesizer/shortcircuit-xt",
      "install": "zip",
      "repo": "surge-synthesizer/shortcircuit-xt",
      "asset": "^shortcircuit-xt-win64-[0-9]{4}-.*\\.zip$",
      "copy": ["shortcircuit-products/Shortcircuit XT.clap"],
      "folder": "Shortcircuit XT",
      "note": "Only nightly builds are published; expect alpha-quality software."
    },
    {
      "id": "floe",
      "name": "Floe",
      "vendor": "Floe Audio",
      "kind": "instrument (sample-library player)",
      "license": "GPL-3.0",
      "homepage": "https://floe.audio/",
      "install": "zip",
      "repo": "floe-audio/Floe",
      "asset": "^Floe-Manual-Install-v[0-9.]+-Windows\\.zip$",
      "copy": ["Floe.clap"],
      "folder": "Floe",
      "note": "Download sound libraries from inside Floe after it loads."
    },
    {
      "id": "cardinal",
      "name": "Cardinal",
      "vendor": "DISTRHO",
      "kind": "instrument + effect (modular, VCV Rack based)",
      "license": "GPL-3.0",
      "homepage": "https://cardinal.kx.studio/",
      "install": "zip",
      "large": true,
      "repo": "DISTRHO/Cardinal",
      "asset": "^Cardinal-win64-[0-9.]+\\.zip$",
      "copy": ["Cardinal.clap"],
      "note": "About a 1.1 GB download. Use the 'Cardinal Synth' variant on instrument tracks and 'Cardinal FX' as an insert effect."
    },
    {
      "id": "odin2",
      "name": "Odin 2",
      "vendor": "TheWaveWarden",
      "kind": "instrument (hybrid poly)",
      "license": "GPL-3.0",
      "homepage": "https://thewavewarden.com/odin2",
      "install": "installer",
      "repo": "TheWaveWarden/odin2",
      "asset": "^Odin2.*WinInstaller\\.exe$",
      "note": "Ships only as an installer; tick the CLAP option.",
      "sha256": { "Odin2.4.1WinInstaller.exe": "c8e42d8f67f7a49328de0727bb9e97c7681b02300f1b0ccc5c24d31d065e3ae2" }
    },
    {
      "id": "chowkick",
      "name": "ChowKick",
      "vendor": "Chowdhury DSP",
      "kind": "instrument (kick drum synth)",
      "license": "BSD-3-Clause",
      "homepage": "https://chowdsp.com/products.html#kick",
      "install": "installer",
      "repo": "Chowdhury-DSP/ChowKick",
      "asset": "^ChowKick-Win-64bit-.*\\.exe$",
      "note": "Ships only as an installer; tick the CLAP option.",
      "sha256": { "ChowKick-Win-64bit-1.2.0.exe": "d136b3938111a118d64e1dfc01f6b153a8c3ee5641001aed31b42cb033616c82" }
    },
    {
      "id": "vital",
      "name": "Vital",
      "vendor": "Matt Tytel",
      "kind": "instrument (wavetable)",
      "license": "Freeware (free tier; source is GPL-3.0 as Vitalium)",
      "homepage": "https://vital.audio/",
      "install": "link",
      "note": "Free account required to download."
    },
    {
      "id": "zebralette3",
      "name": "Zebralette 3",
      "vendor": "u-he",
      "kind": "instrument (wavetable)",
      "license": "Freeware",
      "homepage": "https://u-he.com/products/zebralette3/",
      "install": "link"
    },
    {
      "id": "tyrell-n6",
      "name": "Tyrell N6",
      "vendor": "u-he",
      "kind": "instrument (analog poly)",
      "license": "Freeware",
      "homepage": "https://u-he.com/products/tyrelln6/",
      "install": "link"
    },
    {
      "id": "charlatan3",
      "name": "Charlatan 3",
      "vendor": "BlauKraut Engineering",
      "kind": "instrument (virtual analog)",
      "license": "Freeware",
      "homepage": "https://blaukraut.info/",
      "install": "link",
      "note": "Windows and Linux only."
    },
    {
      "id": "full-bucket",
      "name": "Full Bucket Music (DrumTraqs and more)",
      "vendor": "Full Bucket Music",
      "kind": "instruments (vintage emulations, DrumTraqs drum machine)",
      "license": "Freeware",
      "homepage": "https://www.fullbucket.de/music/",
      "install": "link"
    },
    {
      "id": "clap-saw-demo",
      "name": "clap-saw-demo",
      "vendor": "Surge Synth Team",
      "kind": "developer test synth",
      "license": "MIT",
      "homepage": "https://github.com/surge-synthesizer/clap-saw-demo",
      "install": "link",
      "note": "No prebuilt releases; build from source with CMake."
    },
    {
      "id": "clap-info",
      "name": "clap-info",
      "vendor": "Surge Synth Team",
      "kind": "developer tool (prints a plug-in's descriptors, ports and params)",
      "license": "MIT",
      "homepage": "https://github.com/surge-synthesizer/clap-info",
      "install": "tool",
      "repo": "surge-synthesizer/clap-info",
      "asset": "^clap-info-win-x64\\.zip$",
      "copy": ["clap-info.exe"],
      "sha256": { "clap-info-win-x64.zip": "bc258a0e1cfb000d8598cadca56a0ce22c67edc4d420bb80ed75638e5a79e41b" }
    },
    {
      "id": "clap-validator",
      "name": "clap-validator",
      "vendor": "free-audio",
      "kind": "developer tool (automated CLAP conformance tests)",
      "license": "MIT",
      "homepage": "https://github.com/free-audio/clap-validator",
      "install": "tool",
      "repo": "free-audio/clap-validator",
      "asset": "^clap-validator-.*-windows\\.zip$",
      "copy": ["clap-validator.exe"]
    }
  ]
}
````

### FILE `crates/overdaw-clap/Cargo.toml` (18 lines, 0.5 KB)

````toml
[package]
name = "overdaw-clap"
description = "Packages OverDAW's built-in plugins as a standalone OverDAW.clap bundle for other hosts"
version.workspace = true
edition.workspace = true
license.workspace = true
publish = false

[lib]
crate-type = ["cdylib"]

[features]
# Build a bundle containing crash / hang / slow isolation test plug-ins.
test-plugins = ["daw-plugins/test-plugins"]

[dependencies]
daw-plugins.workspace = true
clack-plugin.workspace = true
````

### FILE `crates/overdaw-clap/src/lib.rs` (6 lines, 0.3 KB)

````rust
//! Exports OverDAW's built-in plugins as a CLAP entry so other hosts can load them.
//!
//! Build with `cargo build --release -p overdaw-clap`, then copy the library to a CLAP folder
//! renamed to `OverDAW.clap` (see `scripts/` for helpers).

clack_plugin::clack_export_entry!(daw_plugins::OverDawEntry);
````

