# Co-Producer improvement plan

The goal is a chorus you can refine by ear without losing the parts you liked. Start with the request “Keep A’s melody and C’s chords. Make B’s bass less busy in bars 7–8. Leave the verses alone.”

The [current workflow](co-producer-guide.md) supports three directions, a combination, automatic MIDI separation and protected ranges. Staged MIDI retains the roles supplied by the writer. A verified revision replaces the combination in the fourth slot.

## 1. Remember which part each note belongs to (implemented)

The [role memory workflow](co-producer-guide.md) adds an optional melody, bass or chords role to notes written in a staged MCP proposal. Store it in preview metadata keyed by the source preview, track, clip and resolved note ID. Carry roles through combination and repair when the note mapping is known. Invalidate uncertain mappings after edits. Keep this first version local to the preview session.

Use explicit roles first. For unlabeled music, use the existing tracker and identify ambiguous passages such as identical attacks. Show which assignments came from the writer, Auto or the user. Allow a user correction to override both sources.

**Release check** — Test identical notes, shuffled note order, reused IDs across directions and a repair that replaces IDs. Every labeled note must land in the chosen part exactly once. Existing clients and projects must work without labels.

## 2. Hear and correct the split (implemented)

Add solo buttons for melody, bass and chords next to the source picks. Let the listener switch between the isolated part and the full mix at the same playback position. Show ambiguous notes on a compact piano roll. Allow reassignment of selected notes, including one copy of a stack. Expose the same review and correction operations over MCP.

**Release check** — Correct one phrase, render again and verify that only the chosen assignments changed. Solo must leave the project mixer and exported audio untouched. A correction invalidates approval of the previous combination.

## 3. Refine one part while locking the others (implemented)

Let the user lock roles and select a smaller edit range inside the chorus. Generate a replacement for D while keeping A, B, C and the last verified D available until the replacement passes. Compare the locked notes as multisets, including pitch, timing, velocity and channel. Preserve the existing full-song audio check outside the editable range. Reject any automatic repair that changes a lock.

**Release check** — Complete the example request above. A failed revision retains the previous D. A successful revision gets a fresh preview ID, requires approval and applies in one undo step.

## 4. Make feedback specific and comparisons faster (implemented)

Score differences on the requested part and bars. A deliberate combination can resemble A overall. Tell the listener where the bass rhythm changed and flag possible masking or crowding with a bar and beat to audition. Keep musical suggestions separate from safety failures.

Measure render time before optimizing. Reuse verified renders only for identical project, engine, plug-in state and render settings with reproducible audio. Fall back to fresh renders whenever equivalence is uncertain. Keep full-song verification mandatory.

**Release check** — Compare cold and repeat timings on the same song. Require identical safety decisions and audio to the uncached path. Include a changed effect tail and an unstable plug-in in the invalidation tests.

## Validation for each milestone

Run targeted Rust tests, formatting and Clippy. Connect directly to the desktop through MCP on a disposable existing song and the public Glass Transit example. Include both labeled and unlabeled MIDI. Compare exact note multisets and protected audio, then exercise stale approval, apply and undo on the copies. Track inferred-role errors separately from explicit-role errors. Save listening examples and close the test windows after each run.
