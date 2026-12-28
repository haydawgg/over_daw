# Was an AI client just using this window?

These are crops from the native OverDAW window, not mocks. The screenshots share a disposable copy of the bundled [Glass Transit](../../live-views/glass-transit.overdaw.json) song. The original and this machine’s normal DAW session were not touched.

| Before: overview requested | After: same overview request |
| --- | --- |
| ![Original transport and workspace, with no readable activity status](before.png) | ![Strip below transport: Co-Producer, Recent request, Read project overview](recent.png) |

- [Working](working.png): an actual offline render is running, even as another request reads its progress.
- [Idle](idle.png): no running job or request in the past four seconds. The last category is labeled as history, not present activity.
- [Preview staged](review.png): proposed edits can be reviewed without treating a proposal sitting on screen as an active agent.
- [Compact, at 175% zoom](zoom-175.png): state and action remain readable with the compact transport. At narrower widths the detail truncates, rather than hiding the state or overlapping the Details button.

## Rehearse in the desktop app

1. Open a **copy** of the bundled project. Open **Co-Producer** and turn on **Allow AI clients**. Leave the panel closed for the following observations.
2. From a live MCP client bound to that window, call `get_session_overview`. Look for **Recent request · Read project overview**, then leave the client quiet for four seconds. Check that the strip switches to **Idle**. A connected-but-inactive client is not counted as working.
3. With **Edit** selected, call `create_track` on the copy, then `undo`. The new track should actually appear and disappear. Neither track name nor tool arguments should appear in the strip.
4. Start `bounce_and_analyze` on the copy with a scratch output path. In another request call `get_last_bounce` while rendering: the strip should stay **Working**, not switch to the most recent status query. Play/pause the song with Space; the strip should not capture the shortcut or disable the transport.
5. Stage a `batch` with `dry_run: true`. After recent activity expires, check for **Preview staged**; use **Review** to inspect it. Discard the preview. Disabling AI clients removes the strip once outstanding render work finishes.

The native session used CachyOS, a private X11/Xvfb window, software rendering and a virtual audio output. Normal and 175% zoom were captured. This is not physical-interface, screen-reader or cross-platform GUI certification.

See the [review and ending trial](review.md) for proposal retention, access modes and single-preview verification.
