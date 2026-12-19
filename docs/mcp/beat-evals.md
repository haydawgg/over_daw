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
| Craft | 40 | `beat_report` over the whole song: each warning costs 6 |
| Brief | 30 | Tempo in range (the genre's range ±2 BPM unless the brief gives one), estimated key (half points for the relative key), length, required parts, and the genre's groove |
| Mix | 20 | The bounce is audible, peaks at −0.3 dBFS or lower without clipping, sits between −18 and −7 LUFS, and has no silent tracks |
| Process | 10 | The model ran `beat_report`, applied what it staged, and fewer than 20% of its tool calls failed |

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
claude -p <prompt> --mcp-config mcp.json --strict-mcp-config \
  --allowedTools mcp__overdaw --output-format stream-json --verbose
```

It only connects to the eval server and is allowed only its tools. Add
`--model` to pick a model, or `--agent-arg` for any other Claude Code
argument. The cost and turn count from Claude Code's result line go into the
summary.

Claude Code runs in the run folder, and it still loads `CLAUDE.md` files from
that folder's parents and your user settings. Put `--out` outside your
projects so their instructions don't reach the model.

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
`min_bars` and `parts` (`drums`, `bass`, `melodic`). Use your own file with
`--cases`. `overdaw-beat-eval cases` lists them.

## Other commands

- `score PROJECT --case ID` or `--brief JSON` scores any saved project,
  including one made in the desktop app. Add `--session` with a
  `session.json` for the process checks.
- `serve --project FILE` runs the headless MCP server on stdio for scripted
  sessions. `--start demo` or `--start FILE` picks the starting project, and
  `--samples DIR` gives `search_samples` a library to search. Only built-in
  instruments and effects are available: there is no audio device, recorder
  or plug-in scan.
