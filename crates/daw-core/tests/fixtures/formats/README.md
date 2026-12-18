# Frozen project files

Each file here is a project as an earlier OverDAW release saved it. They
are never edited: `tests/format_fixtures.rs` checks that the current build
still opens them without repairs and that a save/reopen cycle keeps every
field. When a release changes the schema (`CURRENT_FORMAT_VERSION`), add a
file saved by that release instead of changing an old one.

| File | `format_version` | Saved by |
| --- | --- | --- |
| `v5-glass-transit.overdaw.json` | 5 | OverDAW 1.x (the Live Views demo session, `docs/live-views/`) |
