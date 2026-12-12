<#
.SYNOPSIS
    Builds the Google AI Studio context packs for OverDAW.

.DESCRIPTION
    Concatenates selected repository files into Markdown packs under
    `ai-studio/`. Every source file is copied verbatim and wrapped in a
    four-backtick fence with a `### FILE <path>` heading, so a model can quote
    or rewrite complete files without guessing.

    Groups larger than -MaxPackBytes are split automatically into
    `<base>-partN.md`. The default (900,000 bytes) stays below AI Studio's
    roughly 1 MB per-text-file upload limit.

    The script rewrites `02-*`, `B*`, `U*`, and `MANIFEST.md`. It deliberately
    leaves `00-START-HERE.md` and `01-PROJECT-CONTEXT.md` alone; those are
    maintained by hand.

.PARAMETER RepoRoot
    Repository root. Defaults to the parent of this script's directory.

.PARAMETER OutDir
    Output directory. Defaults to `<repo>/ai-studio`.

.PARAMETER MaxPackBytes
    Soft maximum size of one generated pack. Defaults to 900000 bytes.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts/make-ai-context.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts/make-ai-context.ps1 -MaxPackBytes 750000
#>
[CmdletBinding()]
param(
    [string]$RepoRoot,
    [string]$OutDir,
    [int]$MaxPackBytes = 900000
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ([string]::IsNullOrWhiteSpace($RepoRoot)) {
    $RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
}
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $RepoRoot 'ai-studio'
}
$RepoRoot = [System.IO.Path]::GetFullPath($RepoRoot)
$OutDir = [System.IO.Path]::GetFullPath($OutDir)

if (-not (Test-Path -LiteralPath $RepoRoot -PathType Container)) {
    throw "Repository root not found: $RepoRoot"
}
if (-not (Test-Path -LiteralPath $OutDir -PathType Container)) {
    New-Item -ItemType Directory -Path $OutDir | Out-Null
}

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$script:Records = New-Object System.Collections.Generic.List[object]
$ReserveBytes = 5000

function Write-Utf8 {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Text
    )
    [System.IO.File]::WriteAllText($Path, $Text, $Utf8NoBom)
}

function Read-TextFile {
    param([Parameter(Mandatory = $true)][string]$Path)
    $text = [System.IO.File]::ReadAllText($Path)
    # Normalize to LF so packs are identical across platforms and git settings.
    return $text.Replace("`r`n", "`n").Replace("`r", "`n")
}

function Get-FenceLanguage {
    param([Parameter(Mandatory = $true)][string]$RelPath)
    $ext = [System.IO.Path]::GetExtension($RelPath).ToLowerInvariant()
    switch ($ext) {
        '.rs' { return 'rust' }
        '.toml' { return 'toml' }
        '.md' { return 'markdown' }
        '.ps1' { return 'powershell' }
        '.sh' { return 'bash' }
        '.yml' { return 'yaml' }
        '.yaml' { return 'yaml' }
        '.json' { return 'json' }
        '.txt' { return 'text' }
        default { return 'text' }
    }
}

function Get-LineCount {
    param([Parameter(Mandatory = $true)][string]$Text)
    $t = $Text
    while ($t.EndsWith("`n")) {
        $t = $t.Substring(0, $t.Length - 1)
    }
    if ($t.Length -eq 0) { return 0 }
    return ([regex]::Matches($t, "`n").Count + 1)
}

function Format-Kb {
    param([Parameter(Mandatory = $true)][long]$Bytes)
    return ([math]::Round($Bytes / 1024.0, 1)).ToString('0.0')
}

function Format-Tokens {
    param([Parameter(Mandatory = $true)][long]$Bytes)
    return [math]::Round($Bytes / 3.5)
}

function Invoke-Git {
    param([Parameter(Mandatory = $true)][string[]]$GitArgs)
    $output = & git -C $RepoRoot @GitArgs 2>$null
    if ($LASTEXITCODE -ne 0) { return $null }
    return (($output | Out-String).Trim())
}

$Commit = Invoke-Git @('rev-parse', 'HEAD')
if ([string]::IsNullOrWhiteSpace($Commit)) { $Commit = 'unknown' }
$CommitShort = Invoke-Git @('rev-parse', '--short', 'HEAD')
if ([string]::IsNullOrWhiteSpace($CommitShort)) { $CommitShort = $Commit }
$Branch = Invoke-Git @('rev-parse', '--abbrev-ref', 'HEAD')
if ([string]::IsNullOrWhiteSpace($Branch)) { $Branch = 'unknown' }
$Remote = Invoke-Git @('remote', 'get-url', 'origin')
if ([string]::IsNullOrWhiteSpace($Remote)) { $Remote = 'unknown' }
$TrackedChanges = Invoke-Git @('status', '--porcelain', '--untracked-files=no')
if ([string]::IsNullOrWhiteSpace($TrackedChanges)) {
    $TreeState = 'clean tracked tree (untracked files ignored)'
} else {
    $TreeState = 'modified tracked files (packs contain the working tree)'
}

$Meta = @{
    Commit      = $Commit
    CommitShort = $CommitShort
    Branch      = $Branch
    Remote      = $Remote
    TreeState   = $TreeState
}

# Remove only files this script owns. 00 and 01 are hand-maintained.
Get-ChildItem -LiteralPath $OutDir -File -Filter '*.md' |
    Where-Object { $_.Name -match '^(02-|B[0-9]|U[0-9]|MANIFEST)' } |
    Remove-Item -Force

$Groups = @(
    @{
        Group = '02'
        Base  = '02-AUDIT-AND-DESIGN-NOTES'
        Title = 'Audit, roadmap and design notes'
        Files = @(
            'audit/AUDIT_FINDINGS.md'
            'audit/IMPLEMENTATION_STATUS.md'
            'audit/ROADMAP-2026-12-11.md'
            'audit/REVIEW_BRIEF.md'
            'audit/ARCHITECTURE_IMPLEMENTATION_PLAN.md'
            'audit/DEEP_ANALYSIS-2026-12-11.md'
            'audit/DEEP_ANALYSIS-2026-12-09-verify.md'
            'audit/REMEDIATION-2026-12-11.md'
            'audit/REMEDIATION-2026-12-11-pass2.md'
            'audit/REMEDIATION-2026-12-11-pass3.md'
            'audit/REMEDIATION-2026-12-11-pass4.md'
            'audit/REMEDIATION-2026-12-12-pass5.md'
            'audit/DESIGN-routing-plan.md'
            'audit/DESIGN-plugin-isolation.md'
            'audit/DESIGN-streaming-io.md'
        )
    }
    @{
        Group = 'B1'
        Base  = 'B1-MANIFESTS-AND-CI'
        Title = 'Workspace manifests, build scripts and CI'
        Files = @(
            'Cargo.toml'
            '.gitignore'
            '.github/workflows/ci.yml'
            'scripts/build-overdaw-clap.ps1'
            'scripts/build-overdaw-clap.sh'
            'scripts/install-free-clap-plugins.ps1'
            'plugins/README.md'
            'plugins/free-clap-plugins.json'
            'crates/overdaw-clap/Cargo.toml'
            'crates/overdaw-clap/src/lib.rs'
        )
    }
    @{
        Group = 'B2'
        Base  = 'B2-DAW-CORE'
        Title = 'daw-core: model, commands, undo, timing and MIDI'
        Files = @(
            'crates/daw-core/Cargo.toml'
            'crates/daw-core/src/lib.rs'
            'crates/daw-core/src/model.rs'
            'crates/daw-core/src/command.rs'
            'crates/daw-core/src/history.rs'
            'crates/daw-core/src/tempo.rs'
            'crates/daw-core/src/time.rs'
            'crates/daw-core/src/midi.rs'
            'crates/daw-core/src/file_io.rs'
            'crates/daw-core/src/takes.rs'
            'crates/daw-core/src/plugin_refs.rs'
            'crates/daw-core/src/master_fx_migration.rs'
            'crates/daw-core/src/track_template.rs'
            'crates/daw-core/src/voice.rs'
            'crates/daw-core/src/shared.rs'
            'crates/daw-core/src/intervals.rs'
            'crates/daw-core/src/base64.rs'
        )
    }
    @{
        Group = 'B3'
        Base  = 'B3-DAW-ENGINE-GRAPH-RENDER'
        Title = 'daw-engine: audio graph, mixer, FX and export'
        Files = @(
            'crates/daw-engine/Cargo.toml'
            'crates/daw-engine/src/lib.rs'
            'crates/daw-engine/src/host.rs'
            'crates/daw-engine/src/graph.rs'
            'crates/daw-engine/src/routing_plan.rs'
            'crates/daw-engine/src/fx.rs'
            'crates/daw-engine/src/export.rs'
            'crates/daw-engine/src/tempo_clip.rs'
            'crates/daw-engine/src/metronome.rs'
            'crates/daw-engine/src/loudness.rs'
            'crates/daw-engine/src/synth.rs'
            'crates/daw-engine/src/fft.rs'
        )
    }
    @{
        Group = 'B4'
        Base  = 'B4-DAW-ENGINE-IO-CLAP'
        Title = 'daw-engine: CLAP hosting, audio I/O, sequencer and note FX'
        Files = @(
            'crates/daw-engine/src/clap_host.rs'
            'crates/daw-engine/src/plugin_isolation.rs'
            'crates/daw-engine/src/child_host.rs'
            'crates/daw-engine/src/bin/overdaw-plugin-host.rs'
            'crates/daw-engine/src/audio_file.rs'
            'crates/daw-engine/src/audio_input.rs'
            'crates/daw-engine/src/audio_edit.rs'
            'crates/daw-engine/src/sample_refs.rs'
            'crates/daw-engine/src/sequencer.rs'
            'crates/daw-engine/src/note_fx.rs'
            'crates/daw-engine/src/midi_in.rs'
            'crates/daw-engine/src/midi_out.rs'
            'crates/daw-engine/src/ext_tools.rs'
        )
    }
    @{
        Group = 'B5'
        Base  = 'B5-DAW-ENGINE-AUDIO-TO-MIDI'
        Title = 'daw-engine: stem separation and transcription'
        Files = @(
            'crates/daw-engine/src/audio_to_midi/mod.rs'
            'crates/daw-engine/src/audio_to_midi/ingest.rs'
            'crates/daw-engine/src/audio_to_midi/worker.rs'
            'crates/daw-engine/src/audio_to_midi/stems.rs'
            'crates/daw-engine/src/audio_to_midi/transcribe.rs'
            'crates/daw-engine/src/audio_to_midi/multi_instrument.rs'
            'crates/daw-engine/src/audio_to_midi/drum_kit.rs'
            'crates/daw-engine/src/audio_to_midi/musical.rs'
            'crates/daw-engine/src/audio_to_midi/profile.rs'
            'crates/daw-engine/src/audio_to_midi/soundfont.rs'
        )
    }
    @{
        Group = 'B6'
        Base  = 'B6-DAW-PLUGINS'
        Title = 'daw-plugins: built-in instruments, effects and framework'
        Files = @(
            'crates/daw-plugins/Cargo.toml'
            'crates/daw-plugins/src/lib.rs'
            'crates/daw-plugins/src/framework.rs'
            'crates/daw-plugins/src/host_api.rs'
            'crates/daw-plugins/src/presets.rs'
            'crates/daw-plugins/src/dsp.rs'
            'crates/daw-plugins/src/drum_rack.rs'
            'crates/daw-plugins/src/sampler.rs'
            'crates/daw-plugins/src/gm_player.rs'
            'crates/daw-plugins/src/keys.rs'
            'crates/daw-plugins/src/drums.rs'
            'crates/daw-plugins/src/chorus.rs'
            'crates/daw-plugins/src/compressor.rs'
            'crates/daw-plugins/src/delay.rs'
            'crates/daw-plugins/src/eq.rs'
            'crates/daw-plugins/src/limiter.rs'
            'crates/daw-plugins/src/reverb.rs'
            'crates/daw-plugins/src/saturator.rs'
            'crates/daw-plugins/src/test_plugins.rs'
        )
    }
    @{
        Group = 'B7'
        Base  = 'B7-TESTS-AND-GOLDENS'
        Title = 'Tests: golden renders and transcription accuracy'
        Files = @(
            'crates/daw-engine/tests/golden.rs'
            'crates/daw-engine/tests/transcription_accuracy.rs'
            'crates/daw-engine/tests/golden/fx_chain.txt'
            'crates/daw-engine/tests/golden/group_and_return.txt'
            'crates/daw-engine/tests/golden/hires_resample_pitch.txt'
            'crates/daw-engine/tests/golden/lfo_and_automation.txt'
            'crates/daw-engine/tests/golden/looped_audio.txt'
            'crates/daw-engine/tests/golden/note_fx_chord_arp.txt'
            'crates/daw-engine/tests/golden/sampler.txt'
            'crates/daw-engine/tests/golden/sidechain_from_group.txt'
            'crates/daw-engine/tests/golden/synth_dry.txt'
        )
    }
    @{
        Group = 'U1'
        Base  = 'U1-DAW-UI-SHELL-TIMELINE'
        Title = 'daw-ui: app shell, timeline, transport and theme'
        Files = @(
            'crates/daw-ui/Cargo.toml'
            'crates/daw-ui/src/main.rs'
            'crates/daw-ui/src/timeline.rs'
            'crates/daw-ui/src/theme.rs'
            'crates/daw-ui/src/transport.rs'
            'crates/daw-ui/src/status_bar.rs'
            'crates/daw-ui/src/workspace_layout.rs'
            'crates/daw-ui/src/app_settings.rs'
            'crates/daw-ui/src/modal_focus.rs'
            'crates/daw-ui/src/capture.rs'
        )
    }
    @{
        Group = 'U2'
        Base  = 'U2-DAW-UI-EDITING-PIANO-ROLL'
        Title = 'daw-ui: editing, piano roll, clipboard and commands'
        Files = @(
            'crates/daw-ui/src/piano_roll.rs'
            'crates/daw-ui/src/audio_clip_editor.rs'
            'crates/daw-ui/src/clip_edit.rs'
            'crates/daw-ui/src/clip_process.rs'
            'crates/daw-ui/src/clipboard.rs'
            'crates/daw-ui/src/edit.rs'
            'crates/daw-ui/src/auto_write.rs'
            'crates/daw-ui/src/keyboard_input.rs'
            'crates/daw-ui/src/command_palette.rs'
            'crates/daw-ui/src/midi_learn.rs'
            'crates/daw-ui/src/chord_detect.rs'
            'crates/daw-ui/src/tempo_lane.rs'
            'crates/daw-ui/src/track_templates.rs'
            'crates/daw-ui/src/clap_matcher.rs'
            'crates/daw-ui/src/track_render.rs'
        )
    }
    @{
        Group = 'U3'
        Base  = 'U3-DAW-UI-MIXER-RECORDING'
        Title = 'daw-ui: mixer, device chain, inspector, recording and settings'
        Files = @(
            'crates/daw-ui/src/mixer.rs'
            'crates/daw-ui/src/device_chain.rs'
            'crates/daw-ui/src/track_inspector.rs'
            'crates/daw-ui/src/recording.rs'
            'crates/daw-ui/src/recording_journal.rs'
            'crates/daw-ui/src/audio_settings.rs'
            'crates/daw-ui/src/sample_browser.rs'
            'crates/daw-ui/src/spectrum.rs'
            'crates/daw-ui/src/tuner.rs'
            'crates/daw-ui/src/engine_commands.rs'
            'crates/daw-ui/src/midi_input.rs'
        )
    }
    @{
        Group = 'U4'
        Base  = 'U4-DAW-UI-PROJECT-PLUGINS'
        Title = 'daw-ui: project files, CLAP UI, plugin workers and media'
        Files = @(
            'crates/daw-ui/src/project_files.rs'
            'crates/daw-ui/src/audio_to_midi.rs'
            'crates/daw-ui/src/clap_ui.rs'
            'crates/daw-ui/src/plugin_worker.rs'
            'crates/daw-ui/src/clap_sync.rs'
            'crates/daw-ui/src/plugin_probe.rs'
            'crates/daw-ui/src/media.rs'
        )
    }
)

function Write-PackGroup {
    param(
        [Parameter(Mandatory = $true)][hashtable]$Definition
    )

    $files = @($Definition.Files)
    $items = New-Object System.Collections.Generic.List[object]
    foreach ($rel in $files) {
        $full = Join-Path $RepoRoot $rel
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
            throw "Context file not found: $rel"
        }
        $content = Read-TextFile $full
        $items.Add([pscustomobject]@{
            Rel     = $rel
            Content = $content
            Lang    = (Get-FenceLanguage $rel)
            Lines   = (Get-LineCount $content)
            Bytes   = [System.Text.Encoding]::UTF8.GetByteCount($content)
        })
    }

    $chunks = New-Object System.Collections.Generic.List[object]
    $current = New-Object System.Collections.Generic.List[object]
    $currentBytes = 0

    foreach ($item in $items) {
        # Extra room for the heading, fence and per-part preamble.
        $blockBytes = $item.Bytes + 600
        if (($blockBytes + $ReserveBytes) -gt $MaxPackBytes) {
            throw ("File '{0}' ({1} KB) is too large to fit in one pack under -MaxPackBytes {2}." -f $item.Rel, (Format-Kb $item.Bytes), $MaxPackBytes)
        }
        if (($current.Count -gt 0) -and (($currentBytes + $blockBytes + $ReserveBytes) -gt $MaxPackBytes)) {
            $chunks.Add($current)
            $current = New-Object System.Collections.Generic.List[object]
            $currentBytes = 0
        }
        $current.Add($item)
        $currentBytes += $blockBytes
    }
    if ($current.Count -gt 0) {
        $chunks.Add($current)
    }

    for ($partIndex = 0; $partIndex -lt $chunks.Count; $partIndex++) {
        $chunk = $chunks[$partIndex]
        $partSuffix = ''
        if ($chunks.Count -gt 1) {
            $partSuffix = '-part' + ($partIndex + 1)
        }
        $fileName = $Definition.Base + $partSuffix + '.md'
        $partLabel = ''
        if ($chunks.Count -gt 1) {
            $partLabel = ' - part ' + ($partIndex + 1) + ' of ' + $chunks.Count
        }

        $header = New-Object System.Text.StringBuilder
        [void]$header.Append('# OverDAW AI Studio context - ' + $Definition.Title + $partLabel + "`n`n")
        [void]$header.Append('Generated: ' + (Get-Date).ToString('yyyy-MM-dd HH:mm') + "`n")
        [void]$header.Append('Repository: ' + $Meta.Remote + "`n")
        [void]$header.Append('Commit: ' + $Meta.CommitShort + ' (' + $Meta.Branch + ')' + "`n")
        [void]$header.Append('Working tree: ' + $Meta.TreeState + "`n")
        [void]$header.Append("`nContents (" + $chunk.Count + ' files):' + "`n")
        foreach ($item in $chunk) {
            [void]$header.Append('- `' + $item.Rel + '` (' + $item.Lines + ' lines, ' + (Format-Kb $item.Bytes) + ' KB)' + "`n")
        }
        [void]$header.Append("`nEvery file is verbatim. It starts after a ``### FILE`` heading and a four-backtick fence, and ends at the matching fence.`n`n---`n`n")

        $body = New-Object System.Text.StringBuilder
        [void]$body.Append($header.ToString())
        foreach ($item in $chunk) {
            [void]$body.Append('### FILE `' + $item.Rel + '` (' + $item.Lines + ' lines, ' + (Format-Kb $item.Bytes) + ' KB)' + "`n`n")
            [void]$body.Append('````' + $item.Lang + "`n")
            [void]$body.Append($item.Content)
            if (-not $item.Content.EndsWith("`n")) {
                [void]$body.Append("`n")
            }
            [void]$body.Append('````' + "`n`n")
        }

        $text = $body.ToString()
        $path = Join-Path $OutDir $fileName
        Write-Utf8 -Path $path -Text $text

        $packBytes = [System.Text.Encoding]::UTF8.GetByteCount($text)
        $sourceBytes = 0
        foreach ($item in $chunk) { $sourceBytes += $item.Bytes }
        $sha = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()

        $script:Records.Add([pscustomobject]@{
            Group       = $Definition.Group
            Title       = $Definition.Title
            FileName    = $fileName
            Part        = $partIndex + 1
            PartCount   = $chunks.Count
            Files       = @($chunk | ForEach-Object { $_.Rel })
            SourceBytes = $sourceBytes
            PackBytes   = $packBytes
            Sha256      = $sha
        })

        Write-Host ('  {0,-44} {1,3} files  {2,8} KB' -f $fileName, $chunk.Count, (Format-Kb $packBytes))
    }
}

Write-Host ''
Write-Host ('OverDAW AI Studio context - commit {0} ({1})' -f $Meta.CommitShort, $Meta.Branch)
Write-Host ('Output: {0}' -f $OutDir)
Write-Host ''

foreach ($definition in $Groups) {
    Write-PackGroup -Definition $definition
}

function Get-SetStats {
    param([Parameter(Mandatory = $true)][string[]]$GroupNames)

    $bytes = 0
    $count = 0
    foreach ($record in $script:Records) {
        if ($GroupNames -contains $record.Group) {
            $bytes += $record.PackBytes
            $count += 1
        }
    }
    foreach ($staticName in @('00-START-HERE.md', '01-PROJECT-CONTEXT.md')) {
        $staticPath = Join-Path $OutDir $staticName
        if (Test-Path -LiteralPath $staticPath -PathType Leaf) {
            $bytes += (Get-Item -LiteralPath $staticPath).Length
            $count += 1
        }
    }
    return [pscustomobject]@{
        Files  = $count
        Bytes  = $bytes
        Tokens = (Format-Tokens $bytes)
    }
}

$BackendStats = Get-SetStats -GroupNames @('02', 'B1', 'B2', 'B3', 'B4', 'B5', 'B6', 'B7')
$UiStats = Get-SetStats -GroupNames @('B2', 'U1', 'U2', 'U3', 'U4')
$AllStats = Get-SetStats -GroupNames @('02', 'B1', 'B2', 'B3', 'B4', 'B5', 'B6', 'B7', 'U1', 'U2', 'U3', 'U4')

$manifest = New-Object System.Text.StringBuilder
[void]$manifest.Append("# OverDAW - AI Studio context manifest`n`n")
[void]$manifest.Append('- Snapshot: `' + $Meta.CommitShort + '` (' + $Meta.Branch + ') on ' + (Get-Date).ToString('yyyy-MM-dd HH:mm') + "`n")
[void]$manifest.Append('- Repository: ' + $Meta.Remote + "`n")
[void]$manifest.Append('- Working tree: ' + $Meta.TreeState + "`n")
[void]$manifest.Append("- Approximate tokens use bytes / 3.5; AI Studio reports the exact count.`n`n")

[void]$manifest.Append("## Recommended upload sets`n`n")
[void]$manifest.Append("| Set | Files | Size | ~Tokens | Notes |`n")
[void]$manifest.Append("|---|---:|---:|---:|---|`n")
$backendRow = '| Backend / engine | {0} | {1} MB | {2} | 00, 01, 02, B1-B7. Best for engine, CLAP, DSP, persistence, recording and tests. |' -f $BackendStats.Files, ([math]::Round($BackendStats.Bytes / 1MB, 2)), $BackendStats.Tokens
[void]$manifest.Append($backendRow + "`n")
$uiRow = '| UI | {0} | {1} MB | {2} | 00, 01, B2, U1-U4. Near the 1M-token limit; drop a pack if AI Studio truncates. |' -f $UiStats.Files, ([math]::Round($UiStats.Bytes / 1MB, 2)), $UiStats.Tokens
[void]$manifest.Append($uiRow + "`n")
$allRow = '| Everything | {0} | {1} MB | {2} | Exceeds a 1M-token context. Use only as a reference inventory. |' -f $AllStats.Files, ([math]::Round($AllStats.Bytes / 1MB, 2)), $AllStats.Tokens
[void]$manifest.Append($allRow + "`n")
[void]$manifest.Append("`n")

[void]$manifest.Append("## Pack inventory`n`n")
[void]$manifest.Append("| Pack | Source files | Source size | Pack size | ~Tokens | SHA-256 (first 16) |`n")
[void]$manifest.Append("|---|---:|---:|---:|---:|---|`n")
foreach ($record in $script:Records) {
    $row = '| `{0}` | {1} | {2} KB | {3} KB | {4} | `{5}` |' -f $record.FileName, $record.Files.Count, (Format-Kb $record.SourceBytes), (Format-Kb $record.PackBytes), (Format-Tokens $record.PackBytes), $record.Sha256.Substring(0, 16)
    [void]$manifest.Append($row + "`n")
}
[void]$manifest.Append("`n")

$splitGroups = @($script:Records | Where-Object { $_.PartCount -gt 1 } | Select-Object -ExpandProperty Group -Unique)
if ($splitGroups.Count -gt 0) {
    $splitList = ($splitGroups | ForEach-Object { '`' + $_ + '`' }) -join ', '
    [void]$manifest.Append("Split packs: " + $splitList + ". Upload every part of a split group.`n`n")
}

[void]$manifest.Append("## Hand-maintained files`n`n")
[void]$manifest.Append("| File | Size | SHA-256 (first 16) |`n")
[void]$manifest.Append("|---|---:|---|`n")
foreach ($staticName in @('00-START-HERE.md', '01-PROJECT-CONTEXT.md')) {
    $staticPath = Join-Path $OutDir $staticName
    if (Test-Path -LiteralPath $staticPath -PathType Leaf) {
        $staticBytes = (Get-Item -LiteralPath $staticPath).Length
        $staticSha = (Get-FileHash -LiteralPath $staticPath -Algorithm SHA256).Hash.ToLowerInvariant()
        $staticRow = '| `{0}` | {1} KB | `{2}` |' -f $staticName, (Format-Kb $staticBytes), $staticSha.Substring(0, 16)
        [void]$manifest.Append($staticRow + "`n")
    }
}
[void]$manifest.Append("`n")

[void]$manifest.Append("## Pack contents`n`n")
foreach ($record in $script:Records) {
    [void]$manifest.Append('### `' + $record.FileName + '`' + "`n`n")
    foreach ($file in $record.Files) {
        [void]$manifest.Append('- `' + $file + '`' + "`n")
    }
    [void]$manifest.Append("`n")
}

[void]$manifest.Append("## Notes`n`n")
[void]$manifest.Append("- Every source file is verbatim at the snapshot above; paths match the repository.`n")
[void]$manifest.Append("- Packs are kept under 900 KB by default to stay below AI Studio's roughly 1 MB text-file upload limit.`n")
[void]$manifest.Append("- Re-run ``scripts/make-ai-context.ps1`` after source changes. It rewrites 02, B*, U* and this manifest; 00 and 01 are hand-maintained.`n")
[void]$manifest.Append("- The audit/design notes in 02 may contain line numbers from earlier commits; trust the source packs when they disagree.`n")

$manifestPath = Join-Path $OutDir 'MANIFEST.md'
Write-Utf8 -Path $manifestPath -Text $manifest.ToString()

Write-Host ''
Write-Host ('  {0,-44} {1,8} KB' -f 'MANIFEST.md', (Format-Kb (Get-Item -LiteralPath $manifestPath).Length))
Write-Host ''
Write-Host ('Backend set: {0} files, {1} MB, ~{2} tokens' -f $BackendStats.Files, ([math]::Round($BackendStats.Bytes / 1MB, 2)), $BackendStats.Tokens)
Write-Host ('UI set:      {0} files, {1} MB, ~{2} tokens' -f $UiStats.Files, ([math]::Round($UiStats.Bytes / 1MB, 2)), $UiStats.Tokens)
Write-Host ('All packs:   {0} files, {1} MB, ~{2} tokens' -f $AllStats.Files, ([math]::Round($AllStats.Bytes / 1MB, 2)), $AllStats.Tokens)
Write-Host ''
Write-Host 'Done. Upload 00, 01 and the packs for one set; see 00-START-HERE.md.'
