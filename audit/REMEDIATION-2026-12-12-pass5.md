# Reliability remediation pass 5 — recording/streaming durability, safe-mode projects, sidechain PDC, plug-in child process

Date: 2026-12-12. Base: `587a62c` (pass 4). Branch: `fix/reliability-pass5`.
Implements the 12-item list from the pass-4 review (4 blockers + 8 P1s), in
five independently-green commits:

| Commit | Contents |
| --- | --- |
| Phase 0 | #12 `commit_external` parent-dir sync; #11 corrupt-packet silence substitution (timeline preserved); #2 safe-mode save/load (playback budgets are no longer a serialization gate — over-budget projects save/load losslessly, engine preparation is refused in the UI with editing-only mode); #9 finalization timeout (detaches a stalled journal writer, parks the take) |
| Phase 1 | #3 recording transaction manifest (`RecordingManifest` beside each journal, written at publish, deleted only after a forced recovery snapshot persists the referencing project); landed takes keep journal+manifest until then; startup `recover_orphans` reconciles manifests into Recovered Takes with placement sidecars |
| Phase 2 | #5 streaming recorder: `AudioTake.samples` is now only the not-yet-journaled tail (bounded by the writer queue); journal writer owns takes, rolls RIFF parts at 500M frames (#10 groundwork), publication splices parts from disk with bounded memory |
| Phase 3 | #1/#6 disk-streamed playback: clips over 8M frames decode to temp files memory-mapped (`DecodedAudio::from_mapped`, no 512 MiB heap cap); cache budgets count mapped PCM logically and mapped entries stay evictable even when project-pinned |
| Phase 4 | #7/#8 sidechain PDC: per-insert tap re-timing (`sc_delay`/`sc_main_delay` in `PathLatencies`, fixed-point with main-path extras charged to node latency) and stale cross-pass tap accounting via `last_render_frames`. Re-blessed exactly one golden (`sidechain_from_group`) |
| Phase 5 | #4 out-of-process CLAP hosting (opt-in): `overdaw-plugin-host` binary + pipe bridge over the landed ring transport (+ sidechain carriage), per-plug-in "Isolated" toggle for third-party plug-ins, child crash/hang → silence + crashed state, reload by remount |

## Verification

- `cargo test --workspace`: 862 passed, 2 ignored (baseline 855 + 7 new:
  safe-mode round-trip, journal timeout detach, manifest reconciliation,
  splice publish, mapped decode, per-insert sidechain retiming (3 numeric
  scenarios), isolated-vs-direct Chorus render + child-kill survival).
- `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- `cargo fmt --all -- --check`: clean.

## Known v1 limits (Phase 5)

- Isolated audio does not forward transport/tempo position (child
  processes with `transport: None`); tempo-synced plug-ins will not sync.
- Plug-in GUIs and project state snapshots still read the shadow
  in-process instance; audio-internal child state can diverge from what
  a save captures. The shadow instance never processes audio.
- INIT handshake is blocking (load+activate only, probe-gated); a child
  hanging during INIT hangs the mounting thread, matching the probe's
  risk profile. Hangs during audio degrade to silence (missed quanta)
  and the child can be killed via remount/teardown.
- Default remains in-process; flip to default-on for third-party
  plug-ins only after measuring per-instance CPU overhead (design gate
  in `DESIGN-plugin-isolation.md`).

## Still open

- Streaming export (DESIGN-streaming-io §7.2) and worker IPC (§7.3).
- `RoutingPlan` flat walk adoption (Phase 4 here keeps the two-pass walk
  with explicit stale-tap accounting instead of replacing it).
- Plug-in-generated MIDI routing between slots; real-world transcription
  validation; hardware RT measurements.
