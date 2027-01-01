# Edits and undo

Every change to a project, from the app, the co-producer or an MCP tool, goes
through one place: `daw_core::EditLog` (in `crates/daw-core/src/edit/`). It
decides when a change becomes an undo step, keeps drags and automation writes
in order, and tracks whether the project has unsaved changes. Hosts add only
what they alone can do, such as resyncing the engine or showing a status line.

## Pieces

| Piece | Where | What it does |
| --- | --- | --- |
| `EditLog` | `daw-core/src/edit/log.rs` | The rules: commits, drags, parameter gestures, automation-write batches, frame commits, undo/redo, the unsaved flag. It never owns the project. |
| `UndoHistory` | `daw-core/src/edit/history.rs` | The snapshot stack (100 steps, copy-on-write project parts), with an optional label per step. Only `EditLog` writes to it. |
| `EditSync` | `daw-core/src/edit/mod.rs` | Which parts of the engine an edit touched (sequence, audio, tempo, plug-ins, tracks, modulation). Shared by the app and the tools. |
| `undoable_change` / `unsaved_change` | `daw-core/src/edit/mod.rs` | Whether two projects differ in a way that is worth an undo step, or worth the unsaved mark. Runtime-only state (playhead, transport) is ignored. |
| App adapter | `daw-ui/src/edit.rs` | `DawApp::edit`, `commit_edit`, `commit_labeled_edit`, `commit_frame_edits`, parameter gestures. Folds live plug-in state in first, applies `EditSync`, reports rolled-back edits. |
| Tool host | `daw-mcp` | Commits each tool call with its tool name as the step's label. |

## How an edit becomes a step

- **Commands** (menu, shortcut, dialog, tool): take `before`, change the
  project, call `commit`. One change is one step. A change that would make the
  project too large to save is rolled back whole (recorded takes are kept).
- **Widget frames** (piano roll, arrangement, faders): the host calls
  `begin_frame` with the pre-edit project at the start of a frame that may
  edit, then `commit_frame` at its end. A drag spans frames and becomes one
  step when it is released. A command in the middle of a frame rebases the
  frame snapshot, so neither edit is lost or recorded twice.
- **Parameter gestures** (plug-in sliders, device knobs, MIDI Learn sweeps):
  one owner at a time, keyed by `GestureKey`. The first frame records one step;
  the rest fold into it.
- **Automation-write batches**: `begin_batch` when a live write starts,
  `end_batch` when its last lane finishes. The whole write is one step.
- **Labels**: a step can carry a name (`commit_labeled_edit`, tool calls).
  History and the Undo/Redo status show it; without one they describe the
  change.

When a drag, a gesture and a batch overlap, the log orders them by when each
started, so undo always walks back in the order the user made the changes.
Undo or redo during a drag records the drag first, so it is taken back too.
The full rules table is in the `EditLog` docs; each row has a test in
`daw-core/src/edit/tests.rs`, plus a randomized test that undoes and redoes
long mixed sequences end to end.

## Rules for new code

- Mutate the project through `DawApp::edit` or `commit_edit` (or a frame
  commit for in-place widget edits). Don't call `UndoHistory` directly: the
  guard test `undo_steps_are_only_recorded_through_the_funnel` fails on
  `record_snapshot`, `record_labeled_snapshot` or `begin_gesture` anywhere
  outside `daw-core/src/edit/`.
- Say what the edit touched with `EditSync`; the adapter does the resync.
- Linked phrases follow at the commit, not in each command. `EditLog` calls
  `Project::follow_linked_phrases` with the pre-edit project, so a new note
  tool needs no code for them. If an edit gives one copy a different start
  (a split or a front trim), call `make_independent` for that clip. Hosts show
  `take_phrase_news`, which says what followed and what was unlinked. The
  rules are at the top of `daw-core/src/model/phrase_links.rs`.
- Give a step a label when its description would otherwise be vague (a tool
  name, a co-producer action).

Not covered here: private undo stacks inside self-contained tools
(audio-to-MIDI correction) and project persistence.
