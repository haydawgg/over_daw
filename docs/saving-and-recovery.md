# Saving and recovery

Saving a project, crash-recovery snapshots and project-relative media paths
live in `daw-save` (`crates/daw-save/`). It knows nothing about the UI: it
takes a `daw_core::Project`, writes files and reports what happened. The app
decides when to save, what to tell the user and how to update its edit log.

## Pieces

| Piece | Where | What it does |
| --- | --- | --- |
| `SaveJob` | `daw-save/src/save.rs` | One save. `start` makes media paths relative on the calling thread, then writes on a background thread named `overdaw-save` (or right away when background saves are off). `finish` returns a `SaveOutcome` with the path, the absolute-path snapshot that was saved and the result. |
| `FileStamp` | `daw-save/src/save.rs` | What a project file held when this session last opened or saved it: time, size and a hash of the contents. A save compares it with the file before replacing it. |
| Paths | `daw-save/src/paths.rs` | `relativize_paths` before a save, `resolve_paths` after an open, and `check_destination`, which refuses to write over the project's own media, plug-in bundles, sampler samples or the open project file. Tracks with nothing to rewrite are not cloned. |
| `RecoveryStore` | `daw-save/src/recovery.rs` | This session's snapshot file and the one left by a crashed session, if any. Writes snapshots on a background thread named `overdaw-recovery`, skips a write when nothing changed since the last one, and keeps the 10-second timer. |
| `read_snapshot` | `daw-save/src/recovery.rs` | Reads a snapshot to restore, and refuses one written by a newer OverDAW. |
| `CollectJob` | `daw-save/src/media.rs` | Collect All: copies every media file the project uses into the project folder on an `overdaw-collect` thread, renaming files whose names clash. Reports progress; when cancelled or failed it takes its copies back. `collect_media_files` does the same on the calling thread. |
| App side | `daw-ui/src/project_files/save.rs`, `collect.rs`, `recovery.rs` | Starts and polls saves and collections, marks the project saved in the edit log, finalizes recordings, shows status lines and the recovery dialog. |

## Saving

A save takes a copy of the project, so the user can keep editing while it is
written. The file on disk holds paths relative to the project folder; the copy
the app keeps holds absolute paths. When the save finishes, the app compares
that copy with the edit log to decide whether the project is still unsaved.
A save that fails keeps the previous file, because files are written through
`daw_core::file_io::write_atomically`.

A plain Save replaces only the file this session knows. If another window, a
sync client or anything else changed the contents since they were opened or
last saved, nothing is written and the app asks: save under another name,
replace the file and keep the other version beside it as
`Song (other version).overdaw.json`, or cancel. A new modification time over
the same contents is not a change. Equal size and modification time alone
are not proof of unchanged contents.

Desktop saves and native headless Co-Producer sessions take a shared OS lock
on a stable, empty `Song.overdaw.json.write.lock` sidecar while checking the
known version, preparing companions, publishing the song and obtaining the
new version stamp. This prevents two cooperating saves from both reporting
success on the same old version. Headless startup takes the same lock while
opening the project and recording its initial stamp. When the agent loses a
conflict, its edits remain in memory and its existing recovery path can save
a separate `*.recovery-*.json` copy at session close. Keep the small lock
sidecar: unlinking it while another process holds it can break coordination;
the OS releases the lock automatically when the writer closes or crashes.
Other applications or sync clients that do not take this lock are not
serialized with OverDAW, so this is not a filesystem-wide compare-and-swap.

## Recovery

Each running OverDAW owns one file in the `Recovery` folder of the data
directory (`session-<pid>-<time>.json`) and holds an OS lock on its `.lock`
sidecar. At startup the newest snapshot that no running session holds is
offered for restore; it is locked too, so a second window cannot offer the
same one. Lock files whose snapshot is gone are removed. A clean exit deletes
the session's own snapshot.

Snapshots store the project with non-finite numbers replaced, so a damaged
value cannot make the file unreadable. Media paths inside a snapshot stay
absolute, and the snapshot records the project file it came from and that
file's time when the session opened or last saved it. If the file is another
one by the time the snapshot is offered, the dialog says so.

The crash journal for audio recordings in progress is separate and still lives
in `daw-ui/src/recording_journal.rs`. A MIDI take has no journal. While one is
being recorded, each snapshot holds the song with the notes played so far
already placed as a clip, so a crash loses at most the last ten seconds or so.
Cancelling the take removes them from the snapshot again.
