# Hearing the harmony and reviewing changes

Use `analyze_harmony` with `start` and `bars` (1–64). For a shorter selection, set an exclusive `end` inside the window. Tick objects use {"ticks":960}. Plain numbers mean beats. Inspect `segments` at note starts and releases. The bar summary retains the earlier major/minor triad estimate.

Bass is the lowest active pitch. Inversion 0 means root position. Null means a non-chord bass or insufficient evidence. Confidence reflects pitch-set overlap and competing readings. Passing candidates are short stepwise connections in a single clip. Held non-chord tones may be intentional. The output describes MIDI gates, static mix state and explicitly labelled rack pitches. Sample tuning, effects, expression, audio, pedals and automation can change what you hear. Partial results can omit notes or intervals after 50,000 source scans, 256 intervals, 32 notes per interval or 1,024 displayed notes. Narrow the range or track.

Use `batch` with `dry_run:true` and optional `block_new_codes:["flat_velocity"]`. Inspect `beat_check` for before/after windows, new and resolved totals, codes and examples. A partial check cannot establish absence of new warnings. With an active policy it requires explicit review too. A mix-only edit skips the check. Defaults leave repetition, chromaticism, parallel motion and other creative choices to the musician.

After listening, obtain the user's approval of this specific preview and any listed exceptions. Check the desktop box, or pass `musical_review_policy.requires_override` exactly as `override_codes` to `apply_preview`. Changes to a direction require a fresh review. Overrides never relax edit locks, media or range checks, freshness or one-step Undo.

![Reviewing new advisories](images/preview-policy.png)
