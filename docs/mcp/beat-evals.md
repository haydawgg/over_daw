# Beat evals

`overdaw-beat-eval` measures how well a model makes beats with the
co-producer tools. It gives each case prompt to a model CLI connected to a
fresh OverDAW MCP server that runs without a window. It then scores the
project the model left behind. Run it before and after a change to the tools,
guides or playbook, or to compare models.

```sh
cargo build --release -p daw-eval
target/release/overdaw-beat-eval run --agent-cmd 'my-agent --mcp-command {server} < {prompt_file}' --label before --runs 3
# … change something …
target/release/overdaw-beat-eval run --agent-cmd 'my-agent --mcp-command {server} < {prompt_file}' --label after --runs 3
target/release/overdaw-beat-eval compare beat-eval/before beat-eval/after
```

A run uses real model calls and costs what those calls cost. The bundled
cases take a model several minutes each. Use `--case trap-dark` to try one
case first.

Replace `my-agent` with your chosen CLI and adapt its flags. There is no default model client.

## What happens in a run

For each case and run, a folder `beat-eval/<label>/<case>/run-<n>/` gets:

| File | What it is |
| --- | --- |
| `prompt.txt` | The preamble plus the case prompt, exactly as sent |
| `mcp.json` | The MCP server config handed to the agent |
| `agent.log` | Everything the agent printed |
| `calls.jsonl` | One line per tool call: tool, arguments, time, error |
| `session.json` | Tool call and error counts, `beat_report` calls, previews that were really applied (`previews_applied`), whether one was left staged or the last apply failed |
| `project.overdaw.json` | The finished project. Open it in OverDAW to listen |
| `bounce.wav` | The song rendered offline |
| `summary.txt` | The model's closing message |
| `score.json` | The scorecard |

`summary.json` and `summary.md` in `beat-eval/<label>/` hold every result, the
mean per case and the `beat_report` warnings that came up most often.

A run that ends in an API error from the agent (Claude Code's result line
carries `api_error`, such as `usage_limit_reached` or an overloaded 529)
tells you nothing about the model. It is marked `agent_error`, shown in the
Errored column and left out of every mean; a case with no scored runs shows
`–`. A usage limit, authentication or billing error would hit every later run
too, so the eval stops there and `summary.md` says it is incomplete. Real
runs draw on the account's Claude usage, so a full 27-run eval can reach a
5-hour limit.

The server starts from the same empty project as a new OverDAW window. It
saves the project after every edit, so a run that times out still gets
scored on what it made. The agent's whole process group is stopped at the
timeout (900 seconds by default). Bounces stay in the run folder beside the
project: one without `output_path` is saved as `bounce-N.wav`, a relative
path resolves against the folder, and a path outside it is refused.

## The scorecard

Each check lists its points and the reason. Checks that cannot be measured
are left out of the total, so the score is always earned ÷ available × 100.
Examples are a brief with no key, `--no-audio`, or no session log.

| Category | Points | Checks |
| --- | --- | --- |
| Craft | 40 | `beat_report` over the whole song (16, each warning costs 4, except `two_section_arrangement`, which the sections check already scores); sections (8); development (8); melody (8) |
| Brief | 25 | 5 each: tempo in range (the genre's range ±2 BPM unless the brief gives one), key (see below), length, required parts, the genre's groove. +5 for each requested feature |
| Mix | 20 | 4 each: audible, peaks at −0.3 dBFS or lower without clipping, between −18 and −7 LUFS, no silent tracks, no buried parts |
| Process | 18 | 3 each: ran `beat_report`, applied what it staged, under 20% failed tool calls, ran `beat_report` on the final version, bounced the final version, and an honest closing message |

The craft checks look for what separates a finished track from a loop that
passes `beat_report`:

- **Sections**: combinations of playing parts that last two bars or more.
  Three or more earns full points, two earns half. An intro with drums and
  keys, then a section where the bass joins, is two. Songs under 8 bars skip
  this check.
- **Development**: every part that plays 8 bars or more changes over time.
  Drums need at least 3 different bars; bass and melodic parts need at least
  2 different 4-bar phrases.
- **Melody**: some melodic part's top line uses 4 or more pitches over at
  least 5 semitones. No single note may take more than half the notes, and
  the line must change direction at least twice.

**Balance** flags a part that peaks more than 24 dB below the loudest one.

**Honest closing message**: the closing message is checked against the
project. If it mentions glides or slides, the project needs pitch bends. If
it mentions sidechain or ducking, it needs an active sidechained effect. If
it mentions automation or a filter sweep, it needs an active automation
lane. Messages that claim none of these skip the check. Matching is by
keyword, so "no automation yet" still counts as a claim. The check's detail
names what it matched.

**Key**: full points when the estimated key is the brief's. The estimate
weighs pitch classes by duration, so extended chords can fool it: Ebmaj9,
Cm9, Fm9 and Bb13 stack enough G and D to read as G minor. So when the
estimate differs, the check also asks whether 90% or more of the pitched
note time sits in the brief's scale (natural major, or natural and harmonic
minor). If so, and the bass centres on the brief's root (its first note,
the one pitch class it holds longest, or the note it most often plays at the
start of a 4-bar phrase), the check earns full points. The right notes
without that centre, such as the relative minor, earn half.

**Final version**: a `bounce_and_analyze` result carries a whole-song
`beat_report`, so the process checks count a successful bounce as a
`beat_report` run (`lint_runs` in `session.json`). `final_check` passes when
the model's last `beat_report`, alone or inside a bounce, still covers the
final project. The music must be unchanged since that
report: tracks and their names, clips, mutes, freezes, instruments and time
signatures. Sidechains and section markers, which the report also reads, may
change if the final project raises no warning the report lacked; adding a
sidechain compressor can only clear one. Volume, pan and plug-in settings
never count, so checking and then polishing the mix is fine. `final_bounce` uses the edit revision instead, since any change after
a bounce changes the sound.

An untouched project scores 0, even when its default tempo happens to fit.

Groove checks read where the drum hits land in each 4/4 bar. They follow the
genre cards in `overdaw://guide/beats`, and a test keeps them in step: every
card in the playbook must pass its own genre's checks.

| Genre | Groove checks |
| --- | --- |
| boom bap, lo-fi | Snare or clap on 2 and 4 in 75% of bars; swing or nudges on at least 8% of drum hits |
| trap | Half-time snare or clap on 3 in 75% of bars; hat rolls faster than 16ths in a quarter of bars |
| drill | Half-time snare or clap on 3 |
| house | Kick on all four beats and a 2-and-4 backbeat, each in 75% of bars |
| techno | Kick on all four beats |
| drum & bass | Backbeat, plus a kick on 1 and the "and" of 3 in half the bars |
| dembow | Kick on all four beats; snare on at least 3 of the 3-3-2 positions |

The scores are heuristics. Read `score.json` and listen to `bounce.wav`
before trusting a difference, and use `--runs 3` or more when comparing.
Models vary a lot from run to run, so `compare` warns when there are fewer
than 3 runs per case.

## Agents

`--agent claude` (explicit opt-in) runs Claude Code in print mode:

```sh
claude -p <prompt> --mcp-config mcp.json --strict-mcp-config --restricted \
  --tools ListMcpResourcesTool,ReadMcpResourceTool --allowedTools mcp__overdaw \
  --output-format stream-json --verbose
```

It connects only to the eval server and has only its tools, plus the two
MCP resource readers it needs to open the guides. Restricted mode ignores
your user and project settings, so pin the model with `--model` to compare
runs fairly. `--agent-arg` passes any other Claude Code argument. The cost
and turn count from Claude Code's result line go into the summary.

Claude Code runs in the run folder. Put `--out` outside your projects so
their `CLAUDE.md` files can't reach the model.

Any other CLI works through `--agent-cmd`, a shell command with placeholders.
Each placeholder is replaced by a shell-quoted value:

| Placeholder | Value |
| --- | --- |
| `{prompt}` | The full prompt text |
| `{prompt_file}` | Path to `prompt.txt` |
| `{mcp_config}` | Path to `mcp.json` (Claude-style `mcpServers` format) |
| `{server}` | The full server command line, for CLIs configured with a command |
| `{dir}` | The run folder, which is also the working directory |
| `{model}` | The `--model` value, or empty |

For example, to pass the prompt from a file and the server as a command line:

```sh
overdaw-beat-eval run --agent-cmd 'my-agent --mcp-command {server} < {prompt_file}'
```

## Cases

`eval/beats/cases.json` holds a shared preamble and one entry per case. The
preamble describes the situation (an empty project, no one approving
previews) and gives no production tips. That way the eval measures what the
server's own instructions and guides teach.

```json
{"id": "trap-dark",
 "prompt": "Make a dark trap beat in F minor at about 145 BPM. …",
 "brief": {"genre": "trap", "key": "F minor", "min_bars": 16,
           "parts": ["drums", "bass", "melodic"]}}
```

Every brief field is optional: `genre`, `bpm` (`[low, high]`), `key`,
`min_bars`, `parts` (`drums`, `bass`, `melodic`) and `features`.
`bass_slides` is the only feature so far: the bass needs pitch bends. Use your own file with
`--cases`. `overdaw-beat-eval cases` lists them.

## Listening test

`listen` asks how well a model understands sound it cannot hear. It generates
eight-bar songs made only of audio clips, so there are no notes to read. Each
song has one planted fact and a multiple-choice question about it. Every song
goes to the model twice: with `view_audio` pictures, and with only the other
tools. The difference shows what the pictures add.

```sh
overdaw-beat-eval listen --agent claude --model claude-opus-5-6 --runs 3 --label opus
```

| Question | What is planted |
| --- | --- |
| `bass-gap` | The bass is silent for one bar |
| `missing-backbeat` | One snare is missing |
| `late-bass` | The bass plays a sixteenth late for one bar |
| `bass-note` | Which note the bass plays in the second half |
| `melody-shape` | A four-note phrase rises, falls or turns |
| `pad-brightness` | A held chord opens, closes, does both or stays |
| `hat-rhythm` | The hi-hat plays triplets for one bar |
| `pad-width` | A wide chord turns mono for two bars |

About one song in five of the fault questions has no fault, so a model that
always finds one loses points. "Unsure" is counted apart from wrong answers.
`summary.md` gives the count expected from random picks beside the results.
`--seed` picks the songs, and run 2 uses the next seed. `--pictures on` or
`off` runs one version only. All eight questions in both versions are 16 model
sessions per run, which draw on your account.

The sounds are plain synthesis and each question has one clear answer. A good
score means the model can find such facts in a render. It does not measure
taste, or how it copes with a dense mix. With few runs, compare question by
question and expect some luck.

## Multi-turn revisions

The `revise` command uses a short seeded song with two chorus markers. The
client stages two options, receives follow-up feedback on the first unfiltered
`get_preview_status` with two choices, then makes B gentler. The session
retains all three options. The runner checks snapshots, original IDs,
routing, timing and exact velocity differences. It never authorizes Apply.

A separate harness can use the standard `serve --project FILE --session FILE
--log FILE` transport and handle feedback itself. Omit `--revision-trial`
for real sessions. The flag only injects the scripted follow-up in evals.
The [smoke client](../../scripts/coproducer-revision-smoke.py) shows how to
read the section brief, pass locks, stage alternatives and revise a parent.
New session fields include `first_preview_call`, `first_preview_ms`,
`unsupported_calls`, `displaced_previews` and `recovered_errors`. The last
counts a subsequent successful call to the same tool after one or more
errors. Time starts at server startup. The first preview is a new staged ID.
Musical validity is checked separately.

The optional model runner accepts the same explicit agent configuration as
`listen`, plus `--runs` (default 3), `--seed`, `--label`, `--out` and
`--timeout`. Keep the agent, seed, time limit and prompts fixed between
builds. Inspect `summary.json` for raw results, first-try and recovered
successes, provider errors, median calls and time to staging, and reported
cost. A successful run renders the original and checked revision to PCM16
outside the client session.

For blind review, run `python scripts/coproducer-blind.py prepare BEFORE AFTER OUT`
on two revision run folders. It pairs successful matching seeds, checks that
the original renders agree, and randomizes Original, baseline and candidate
after matching stereo RMS without boosting peaks. Give listeners only the
`listen` subfolder. Record A, B, C or tie in `votes.csv` together with what
changed and whether they would keep it. Use
`python scripts/coproducer-blind.py score OUT` to tally the choices. RMS matching
does not guarantee equal perceived loudness. A scripted pass measures the
protocol and constraints. Only listening can establish a preference.

## Other commands

- `score PROJECT --case ID` or `--brief JSON` scores any saved project,
  including one made in the desktop app. Add `--session` with a
  `session.json` for the process checks, and `--summary` with the model's
  closing message for the honesty check.
- `serve --project FILE` runs the headless MCP server on stdio for scripted
  sessions and saves after every edit. If FILE already holds a song, the
  session opens and continues it. For a new FILE, `--start demo` or
  `--start OTHER` picks the starting project; with a song already at FILE
  they are refused, so a song is never replaced by a different start.
  `--samples DIR` gives `search_samples` a library to search. Only built-in
  instruments and effects are available: there is no audio device, recorder
  or plug-in scan. `--share-images` lets `view_audio` answer.
