# Co-Producer review and ending trial

Use a disposable copy of [Glass Transit](../../live-views/glass-transit.overdaw.json), plus an eight-bar, single-line MIDI clip with a clear final attack in bar 8. Use built-in sounds, with no loop, takes or drum pattern on the lead. Record the build, OS, audio settings and display scale. Never record the HTTP token.

## Desktop checks

1. With AI clients disabled, select the lead, pause and open **View → Co-Producer**. Check that **Try another ending** names the clip and bars 7–8. Listen to Original and both proposals. Switch in the middle of the phrase. Choose **Keep Original**. The project and Undo history should match the baseline.
2. Repeat, apply one version and inspect the clip. Only the final note should differ. Undo once. Try a chord, a looping clip, a silent part and an edit during rendering. No blocked or expired choice should commit.
3. On Glass Transit, choose **Propose only**, enable clients and read `get_overdaw_context`. Stage a pan change for Glass using a dry-run batch. Check that direct edits, client Apply, Discard and exports fail. Quick listen should show unchecked bars. Verify one bar. A global pan change can affect other bars and must stay blocked if it does. Cancel and check that Apply still requires verification.
4. After discarding the pan change locally, stage four separate MIDI choices with `keep_previous:true`. Compare them, select A, then request a fifth. Check that the selected ID and all four letters still match the prior status and the comparison still plays. Discard B locally and retry. Only B should get a new ID.
5. Repeat at 175% scale in a compact window and navigate with the keyboard. Confirm that the mode, target, range, progress, blockers, Keep Original and Apply can be reached and read. Disable clients after the rehearsal.

## Clip ideas sidebar

1. Open Glass Transit with clients off. In **View → Co-Producer clip ideas**, select **Kick · Wake**. Expect bar 1, three notes and a pickup into Climb. Dismiss and restore the pickup. Select **Kick · Climb** and check the bar and destination update.
2. Return to Wake and preview **Lift the pickup**. Compare Original and the proposed version at matched volume. Only the last velocity should change, from 72 to 84. Use **Verify other bars**, then Apply and Undo once. Preview **Anticipate the final note** and discard it. Check the original note still starts at tick 2880.
3. Try a clip with no fade out and some fade in. Preview the tail change and check the attack stays intact. Switch clips during review. **Review edit** should still lead to the original proposal and a second preview should be unavailable.
4. Check the narrow floating layout with the sample browser open. Lock edits and confirm that preview is disabled while ideas remain readable. Close the sidebar, then reopen it from Co-Producer.

## Arrangement variations

1. Create **Sketch a song** with AI clients off and open **View → Co-Producer arrangement**. Expect five appearances of the four-bar Keys phrase. The looped drum pattern should stay out of the results.
2. Choose bars 5–8 in the Verse instead of the default bars 17–20. The descriptions should now point to bar 7. With playback paused, click **Try variation**. Compare Original, Leave space and Soft answer. Check the comparison covers bars 5–8. Reject any option whose audio changes outside that range.
3. Choose **Keep Original** and check the notes and Undo history. Repeat and apply a verified option. Only the chord in bar 7 should change. Undo once. Confirm the first occurrence is never a target.
4. Try a project without markers and two matching clips with different names. Change one note during review and check the old choices expire. Try Read-Only Lock and a pending client preview. Neither should allow a new trial.

## Section transitions

1. Start **Sketch a song** and open **View → Co-Producer arrangement → Transitions**. Select **Verse → Chorus**. Expect the drum fill, build and breakdown for bar 12. Select **Intro → Verse**. The fill should disappear because the drums have not entered yet.
2. Return to **Verse → Chorus** and press **Compare transitions**. Listen through bars 12–13, switching between Original and each version. The fill should add three hits in a separate clip. The build should pulse the Keys chord. The breakdown should clear the last beat on Keys. Check that bar 13 has no MIDI edits.
3. Choose **Keep Original**. Confirm the whole project and Undo history are unchanged. Repeat the comparison and apply a verified direction. Undo once. Check the drum loop source, every other repetition and the section markers.
4. Test a 6/8 bar leading to 4/4 with one drum hit already on the last beat. Check the spacing uses the outgoing beat length and preserves existing hits. Check a mid-bar marker, a muted track, Read-Only Lock and an edit during comparison.

## Energy flow

1. Open `docs/live-views/glass-transit.overdaw.json` and choose **View → Co-Producer arrangement → Energy**. Expect **Bar 3 · Fold** and a drop of 23% from Climb. Four tracks remain active while note starts fall from 17 to 11.
2. Drag across the graph and use the arrows to inspect each bar. Verify that the playhead, clip selection and Undo history stay unchanged. Check that Read-Only Lock allows inspection and blocks **Compare lifts**.
3. With the lock off and playback paused, return to Fold and compare the Rim accent and Kick build against Original. Listen through Rush. Choose **Keep Original** and verify that no edit was committed. Repeat, apply a verified choice and Undo once. Check that only bar 3 changed before Undo.
4. Try a sustained chord under a MIDI loop, then mute and solo each track. Check the active track count, including bars with no fresh note starts. Verify that a loop contributes to the graph without being offered for a direct edit.

## Six-musician pilot

This is a protocol. No participant results have been collected. Give each musician the baseline build at `ed633e3` and the candidate in alternating order. Provide equivalent lead clips, the same listening equipment and a configured client on the baseline. Start each run with the clip selected and the transport paused.

> Try two different endings. Leave the rest of the song alone. Listen to both, tell me which part of the song OverDAW checked and keep whichever version you prefer, including the original.

Start timing at the end of the prompt and stop at the first audible alternative. Separately record render time, requests for help, incorrect edits, the participant's explanation of verification and the reason for the final choice. Use the same render settings. Report incomplete trials alongside paired completion times. Explore whether at least five of six finish unaided and the median time falls by 25%. A participant keeping the original is a successful decision. Investigate any lost choice, unexpected write or change outside a verified range before wider rollout.
