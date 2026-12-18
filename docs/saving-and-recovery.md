# Saving and recovery

Saving a project, crash-recovery snapshots and project-relative media paths
live in `daw-save` (`crates/daw-save/`). It knows nothing about the UI: it
takes a `daw_core::Project`, writes files and reports what happened. The app
decides when to save, what to tell the user and how to update its edit log.

## Pieces

| Piece | Where | What it does |
| --- | --- | --- |
| `SaveJob` | `daw-save/src/save.rs` | One save. `start` makes media paths relative on the calling thread, then writes on a background thread named `overdaw-save` (or right away when background saves are off). `finish` returns a `SaveOutcome` with the path, the absolute-path snapshot that was saved and the result. |
| Paths | `daw-save/src/paths.rs` | `relativize_paths` before a save, `resolve_paths` after an open, and `check_destination`, which refuses to write over the project's own media, plug-in bundles, sampler samples or the open project file. Tracks with nothing to rewrite are not cloned. |
| `RecoveryStore` | `daw-save/src/recovery.rs` | This session's snapshot file and the one left by a crashed session, if any. Writes snapshots on a background thread named `overdaw-recovery`, skips a write when nothing changed since the last one, and keeps the 10-second timer. |
| `read_snapshot` | `daw-save/src/recovery.rs` | Reads a snapshot to restore, and refuses one written by a newer OverDAW. |
| `collect_media_files` | `daw-save/src/media.rs` | Collect All: copies every media file the project uses into the project folder, renaming files whose names clash. |
| App side | `daw-ui/src/project_files/save.rs`, `recovery.rs` | Starts and polls saves, marks the project saved in the edit log, finalizes recordings, shows status lines and the recovery dialog. |

## Saving

A save takes a copy of the project, so the user can keep editing while it is
written. The file on disk holds paths relative to the project folder; the copy
the app keeps holds absolute paths. When the save finishes, the app compares
that copy with the edit log to decide whether the project is still unsaved.
A save that fails keeps the previous file, because files are written through
`daw_core::file_io::write_atomically`.

## Recovery

Each running OverDAW owns one file in the `Recovery` folder of the data
directory (`session-<pid>-<time>.json`) and holds an OS lock on its `.lock`
sidecar. At startup the newest snapshot that no running session holds is
offered for restore; it is locked too, so a second window cannot offer the
same one. Lock files whose snapshot is gone are removed. A clean exit deletes
the session's own snapshot.

Snapshots store the project with non-finite numbers replaced, so a damaged
value cannot make the file unreadable. Media paths inside a snapshot stay
absolute, and the snapshot records the project file it came from.

The crash journal for recordings in progress is separate and still lives in
`daw-ui/src/recording_journal.rs`.
