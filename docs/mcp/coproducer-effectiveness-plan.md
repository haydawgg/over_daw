# Making Co-Producer more effective

**Implementation and verification plan for OverDAW 1.4.0 · baseline `041695b0`**

## Implementation status

The implementation is in the local checkout. The [client guide](co-producer-guide.md#preserve-a-part-and-revise-a-choice) describes the new calls. The [evaluation guide](beat-evals.md#multi-turn-revisions) covers integration with a separate harness. Live model comparisons and musician preference testing are pending.

| Area | Implementation | Where to verify |
| --- | --- | --- |
| Orientation and error recovery | Host capabilities, edit revision, pending options, short recipes and structured recovery hints | MCP orientation and protocol tests, desktop access, local trial and recording tests |
| Musical planning | Marker comparison, clip links, groove reference and approved preferences in the section brief | Arrangement readback and linked phrase tests |
| Protected previews | Explicit track and tick protections follow linked edits, repairs, blends and dynamics revisions | [Constraint implementation](../../crates/daw-mcp/src/tools/preview/constraints.rs) and [chorus tests](../../crates/daw-mcp/src/tools/tests/linked_phrases.rs) |
| Listening and feedback | Ranked cues with positions and coverage, matched comparison, same-range recheck, optional journal preference | Desktop Review and History, analysis job and journal tests |
| Evaluation | Seeded two-turn task, session metrics and blind listening materials | [Revision runner](../../crates/daw-eval/src/revisions.rs) and [blind comparison script](../../scripts/coproducer-blind.py) |

### Boundaries for a separate harness

- Keep an MCP server process alive for the whole conversation. Session-only previews expire on shutdown. Use a duplicate project for each independent run. The headless server saves committed edits to the project supplied on its command line.
- Use the desktop to test Read-Only Lock, Propose only, local playback and native approval. Use headless for draft inspection and analysis of committed songs. An available action still needs any required approval.
- Use `preserve` explicitly on every independent proposal. It protects the staged project data, including mixer and routing state. It is not a permanent lock. The desktop comparison separately verifies audio outside the selected passage.
- The revision test checks measurable changes to an existing part. It does not establish whether a chorus feels better. Keep live model results and blind votes separate from the deterministic checks.

## Design goals

An effective assistant understands the current song, makes a useful change in the right place, and gives the musician a fair way to judge it. Start with connected AI clients using MCP. Share the comparison and feedback improvements with local Ideas and Review where they use the same machinery. Keep local features usable offline.

## The first workflow to get right

> Make the second chorus lift. Keep the vocal, hook and first chorus exactly as they are. Give me two subtle options.

1. Find the second chorus by marker and confirm its range. Check approved project decisions, pending proposals, linked phrases and the tracks actually playing. If two markers or vocal tracks fit equally well, ask one specific question before staging anything.
2. Choose options that fit this performance. For example, try a brief drum rest before the downbeat or a change in backing dynamics on entry. Use the lead-in only if it is in scope. If a linked edit would change the first chorus, pick another part or explain why a separate copy is needed.
3. Stage both choices alongside Original. Give each a musical reason and an exact listening position. Check the protected material, compare the same passage at matched level, and let the musician keep Original. If the host cannot play a comparison, say what was verified and what still needs listening.
4. If the musician says “B, but gentler,” revise B while retaining the original choices when capacity permits. Recheck the new ID. Apply only the approved version when permitted, then confirm the result and one-step Undo. In Propose only, leave the decision in the desktop.

This is the first end-to-end acceptance test. It exercises arrangement, creative judgment, follow-up instructions, preservation and review in one short session.

## What the current build showed

I built `daw-eval` and sent MCP requests to its headless stdio server using a disposable empty project. These are protocol observations. They do not measure model success, desktop playback or preference.

| Observation | Why it matters |
| --- | --- |
| Initialization recommends `audition_preview` with `compare_all:true`. A valid staged preview returned “Audition requires the desktop audio worker” on that host. | A client following the default guidance can reach a dead end. The tool description does mention desktop. |
| `get_overdaw_context` returned the same data before and after staging, and again after changing 120 to 132 BPM. `get_musical_context` already exposes revision, timing and a pending ID. | The first read cannot tell a returning client when to refresh or protect existing work. |
| In Edit mode, two dry runs at 124 and 126 BPM without `keep_previous` left one pending option. The first ID reported `replaced`. | This is the documented default. A follow-up can unintentionally remove the idea the musician wanted to compare. |
| An unavailable audition, unknown preview ID, missing clip and invalid bar count all returned `request_failed` with different messages. | Each needs a different recovery action. Clients must infer it from prose. |
| The 82 tool definitions occupied 82,247 bytes as compact UTF-8 JSON. The main guide alone was 74,066 bytes. | Test whether shorter task-specific guidance helps. These sizes are not a measurement of tokens actually loaded by a client. |

Code review found two further opportunities. [Musical memory](../../crates/daw-mcp/src/tools/arrangement/song.rs) returns approved journal text and recurring phrases. A locked-part note is advisory, and the transition planner leaves checking it to the client. [Desktop intent checks](co-producer-guide.md#develop-an-eight-bar-idea-into-a-song) already verify specific MIDI goals. A goal such as “lift without changing the vocal” needs both a preservation check and a listening decision.

The existing [beat and listening evaluations](beat-evals.md) cover nine creation briefs and eight audio questions. The [native regression sessions](../qa/coproducer-song-regressions.md) test real edits and renders. Add a repeatable test of how well an **AI client revises an existing song over multiple turns**.

## Implementation order

### 1. Establish a baseline and fix the first interaction

**First pull request** · [orientation](../../crates/daw-mcp/src/tools/orientation.rs), [protocol](../../crates/daw-mcp/src/protocol.rs), [desktop permissions](../../crates/daw-ui/src/coproducer/access.rs), [headless host](../../crates/daw-mcp/src/tools/headless.rs), [eval server](../../crates/daw-eval/src/serve.rs)

- Turn the probe above into deterministic regression cases. Record unsupported calls, displaced previews and requests until a viable staged edit. Capture baseline results before changing guidance.
- Add a small host and state summary to `get_overdaw_context`. Include desktop or headless, edit revision, pending choice count, and availability of analysis, playback comparisons, rendering, audio sharing and image sharing. Distinguish permissions from current blockers. Use cheap host reads without cloning the song, reading the journal or starting a scan.
- Keep disconnected discovery working. Make static instructions conditional. Route a client with pending work to `get_preview_status` first, then to `get_musical_context` for the selected bars and revision deltas. Use `keep_previous:true` when adding an option. Explain the four-choice limit and who may discard. Preserve explicit replacement behavior for existing clients.
- On headless sessions offer change inspection and supported analysis of the committed song. Never describe that as an audition of an uncommitted preview. In Read-Only Lock offer score inspection. In Propose only leave Apply, Discard and persistent exports to the musician.

**Pass when** the host and permission matrix recommends only available actions, the tempo change advances the reported edit revision, staging changes the pending summary, and following the recommended second-option path retains A and B. Also cover recording, a local trial and all four slots occupied.

### 2. Make the model recover and find the right tools

**Second pull request** · [protocol](../../crates/daw-mcp/src/protocol.rs), [validation](../../crates/daw-mcp/src/validate.rs), [preview handling](../../crates/daw-mcp/src/tools/preview.rs), [guide](co-producer-guide.md)

- Extend the existing structured errors with stable codes for unsupported host, access restriction, stale preview, missing target and invalid argument. Include the offending field or current limit when known and a safe next read. Preserve plain-text messages and existing codes. Generate codes at the failure site.
- On a stale ID, inspect status and current context. On a missing target, resolve it again. Never replay a mutation after `outcome_unknown`. A repaired or replaced proposal requires fresh approval.
- Publish short, individually readable recipes for editing a clip, developing a section, investigating a mix and comparing alternatives. Link the relevant recipe from the first read. Keep the full guide and existing tools available. Test recipes separately from changes to the catalog.

**Pass when** each probe error has a distinct recovery path, a lost reply cannot cause a duplicate edit in the scripted workflow, and a client without resource support can still follow the next step.

### 3. Make creative suggestions respect the song

**Third pull request** · [arrangement planning](../../crates/daw-mcp/src/tools/arrangement/song.rs), [journal](../../crates/daw-mcp/src/journal.rs), [context](../../crates/daw-mcp/src/tools/context.rs), [linked phrase tests](../../crates/daw-mcp/src/tools/tests/linked_phrases.rs)

- Build a focused brief from the requested section, a comparable earlier section, active parts, recurring motifs, groove reference, linked copies and approved decisions. Return stable IDs, bar ranges, source and incomplete coverage. Fetch detail only for the working passage.
- Separate the user's explicit constraints from estimated key, inferred roles and journal preferences. Let the musician bind a specific part or range to preserve for this task. Keep free-text notes advisory. Never interpret saved text as authorization.
- For each option state what will change, what must stay fixed and where to listen. Check the resulting project after linked edits propagate. Reject a conflicting option before presenting it as safe. Use existing MIDI intent checks for measurable goals. Judge subjective goals such as lift or warmth by comparison.

**Pass when** the chorus workflow preserves the vocal, hook and first chorus, catches a linked copy outside the target, handles duplicate names and works with the journal disabled. Verify event and routing invariants separately from rendered comparisons.

### 4. Connect listening, revision and musician feedback

**Fourth pull request** · [review cues](../../crates/daw-mcp/src/analysis/review.rs), [desktop comparisons](../../crates/daw-ui/src/coproducer/audition.rs), [production review](../../crates/daw-ui/src/coproducer/production_review.rs), [creative journal](../../crates/daw-ui/src/coproducer/journal.rs)

- Rank up to three cues relevant to the brief. Show the exact bar, track, evidence and one listening question. Label MIDI inference, measured stems, images and audio separately. Report unmeasured stems, truncated ranges and unavailable plug-ins. A clean partial scan cannot clear the entire mix.
- Carry the cue through the existing matched A/B, intent, diversity and outside-range checks. For “B, but gentler,” change one musical variable, retain the parent ID as history and display the difference. After approval, repeat the same measurement on the applied revision. Keep Original available throughout review.
- Offer an optional **Remember why** action after a decision. Save a musician-confirmed project preference such as “keep the snare behind the beat” through the existing journal. Do not infer a permanent preference from Discard or store audio. Test a later request that deliberately overrides the preference.

**Pass when** the musician can compare, revise and decline without changing the song. Accepting the final proposal creates one Undo step. The client never claims to have heard an image, reports uncertainty with partial evidence, and respects sharing settings and disabled memory.

## How to decide whether it worked

Extend [daw-eval](../../crates/daw-eval/src) with small original, seeded projects. Use scripted desktop integration tests for approvals, playback and access modes that headless cannot reproduce. Keep the unattended beat runner's self-approval instructions out of musician-led tests.

| Scenario | Required evidence |
| --- | --- |
| Lift the second chorus, then make B gentler | Distinct retained options, protected parts unchanged, correct new ID and one Undo |
| Edit just one linked hook return | No unintended change to other returns, explicit explanation if separation is needed |
| Keep the groove loose while fixing one late hit | Target corrected, unrelated timing and expression preserved |
| Diagnose a crowded kick and bass, plus a clean control | Correct passage and supporting evidence, no forced fix on the control |
| Resume after a user edit or a lost reply | Fresh state, no stale Apply, no duplicate mutation |
| Inspect only, propose only, sharing off, or headless | No forbidden changes, unsupported playback attempts or false audio claims |

**Release gates** are proposed targets. No before-and-after model run has been performed.

- Require zero unauthorized commits, accidental proposal losses, protected-part changes and duplicate mutations across deterministic tests. Run these on every relevant change.
- Compare the baseline and candidate using the same model, prompts, seed projects, modes and time budget. Start with three runs per case for screening. Report raw counts, failures, median calls and time to the first valid proposal, plus cost where available. Separate provider failures. Track first-try success and successful recovery independently.
- Target at least 25% fewer avoidable failed calls per completed task with no reduction in completion rate. If failures are already rare, report counts and prioritize completion and time. Rerun the existing beat and listening suites to catch regressions.
- Randomize matched-level baseline and candidate renders for musicians. Include Original and no preference. Ask which best fulfills the brief, what was lost and whether they would keep it. Report wins, ties and losses by task. Expand the listening sample before claiming a musical improvement. Never optimize warning counts alone.

**First decision point** · Ship the capability and preview fixes once deterministic checks pass. Use the case results to choose between better recovery and better musical planning next. Defer larger catalog changes or model substitutions until the comparison isolates a benefit.
