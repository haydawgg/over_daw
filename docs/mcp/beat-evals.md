# Beat evals

`overdaw-beat-eval` measures how well a model makes beats with the
co-producer tools. It gives each case prompt to a model CLI connected to a
fresh OverDAW MCP server that runs without a window. It then scores the
project the model left behind. Run it before and after a change to the tools,
guides or playbook, or to compare models.

```sh
cargo build --release -p daw-eval
target/release/overdaw-beat-eval run --label before --runs 3
# … change something …
target/release/overdaw-beat-eval run --label after --runs 3
target/release/overdaw-beat-eval compare beat-eval/before beat-eval/after
```

A run uses real model calls and costs what those calls cost. The bundled
cases take a model several minutes each. Use `--case trap-dark` to try one
case first.

## What happens in a run

For each case and run, a folder `beat-eval/<label>/<case>/run-<n>/` gets:

| File | What it is |
| --- | --- |
| `prompt.txt` | The preamble plus the case prompt, exactly as sent |
| `mcp.json` | The MCP server config handed to the agent |
| `agent.log` | Everything the agent printed |
| `calls.jsonl` | One line per tool call: tool, arguments, time, error |
| `session.json` | Tool call and error counts, `beat_report` calls, whether a preview was left staged |
| `project.overdaw.json` | The finished project. Open it in OverDAW to listen |
| `bounce.wav` | The song rendered offline |
| `summary.txt` | The model's closing message |
| `score.json` | The scorecard |

`summary.json` and `summary.md` in `beat-eval/<label>/` hold every result, the
mean per case and the `beat_report` warnings that came up most often.

The server starts from the same empty project as a new OverDAW window. It
saves the project after every edit, so a run that times out still gets
scored on what it made. The agent's whole process group is stopped at the
timeout (900 seconds by default).

## The scorecard

Each check lists its points and the reason. Checks that cannot be measured
are left out of the total, so the score is always earned ÷ available × 100.
Examples are a brief with no key, `--no-audio`, or no session log.

| Category | Points | Checks |
| --- | --- | --- |
| Craft | 40 | `beat_report` over the whole song (16, each warning costs 4); sections (8); development (8); melody (8) |
| Brief | 25 | 5 each: tempo in range (the genre's range ±2 BPM unless the brief gives one), estimated key (half for the relative key), length, required parts, the genre's groove. +5 for each requested feature |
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

The final-version checks use the edit revision. They fail if the model
edited after its last `beat_report` or bounce.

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

`--agent claude` (the default) runs Claude Code in print mode:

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

## Other commands

- `score PROJECT --case ID` or `--brief JSON` scores any saved project,
  including one made in the desktop app. Add `--session` with a
  `session.json` for the process checks, and `--summary` with the model's
  closing message for the honesty check.
- `serve --project FILE` runs the headless MCP server on stdio for scripted
  sessions. `--start demo` or `--start FILE` picks the starting project, and
  `--samples DIR` gives `search_samples` a library to search. Only built-in
  instruments and effects are available: there is no audio device, recorder
  or plug-in scan.
