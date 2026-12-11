# Design — Compiled Routing Plan (Plan 5.1)

Status: **latency model live; master sidechain aligned (pass 4).** The mixer
computes the path model below every block (`graph.rs::path_latencies`) and
applies per-node output-edge and per-send-edge compensation; the stage maxima
are gone. `routing_plan.rs` remains the off-thread compiler and is
cross-checked against the live table in tests. Master-insert sidechain taps
are now re-timed from the source's output to each insert's input, including
earlier master insert latency. Still open from this design: walking a
precompiled flat plan instead of the per-block bitmask sort, and a sample-level
audit of every track/group/return sidechain tap (the master path is covered by
`master_sidechain_tap_is_retimed_to_the_master_arrival`).

## Goal

Replace the mixer's per-block routing walk and fixed latency stages with a
plan compiled off the audio thread:

- Nodes: instruments, groups, returns, master.
- Edges: output bus, sends, sidechain taps.
- Off-RT work: cycle check, topological order, per-node latency, per-edge
  compensation delays, buffer binding.
- RT work: walk a flat `[PlanStep; 64]` array, process each node, add its
  output into a pre-bound target buffer, apply the step's delay, and hit the
  master tap at the end.

## Latency model

For each node `n`:

- `own(n)` = instrument + insert latency for instruments, insert latency for
  buses (already available from `ClapPluginRack::track_latencies`).
- `children(n)` = nodes whose output bus or send targets `n`.
- `out(n) = own(n) + max(out(child) for child in children(n))`, with no
  children meaning 0.
- `master_max = max(out(n) for n with no output bus)`.
- An edge `n -> target` is delayed by
  `max_child_latency(target) - out(n)`, where `master` is a virtual target.

This makes every path arrive at the master at `master_max`, supports nesting,
and is a superset of the current stage-based maths. Existing flat projects
keep the same relative alignment; absolute reported latency may drop because
the old scheme added group+return stages to paths that used only one of them.
Goldens skip `output_latency_frames`, so they should stay bit-identical;
verify with the corpus before deleting the old path.

## Buffers and delays

- A node's output is written into its target's input buffer (group, return,
  or master scratch) at the end of its step.
- Node output compensation uses one `CompensationDelay` per node whose
  capacity is the largest edge delay it needs. Live engines grow these on
  demand through the existing `DelayGrowRequest` path.
- Sends need one delay per `(node, return)` edge. Rather than 8 lines per
  channel, compile a send-edge table `(source_node, return_node, frames)` and
  size a small pool of delay lines for the project's actual send edges
  (bounded by 64 × 8, but normally a handful). Offline renders preallocate;
  live engines grow.
- Zero-delay edges get no line and copy straight through.

## Plan swap and lifetime

- `RoutingPlan` is `Box<[PlanStep]>` plus bound buffer ids; compiled by the
  UI/engine host whenever routing, sends or plug-in latency changes.
- Deliver through a new `Command::SwapRoutingPlan(Box<RoutingPlan>)`.
- The audio thread swaps the pointer, keeps the old plan alive until the
  next block boundary, and retires it through `Garbage::RoutingPlan`.
- Track ids stay the plan keys; slot indices are resolved at compile time.
- Cycle rejection stays in `Project::set_output_bus` / `set_send_level`; the
  plan compiler asserts and falls back to the previous plan if validation
  fails (defensive, never panics on RT).

## Phases

1. Build the plan compiler and a test-only renderer that runs it beside the
   current walk; null-diff all goldens at −120 dBFS.
2. Add per-edge compensation for output buses; verify nested and flat tests,
   then flip the default and keep the old path behind a test switch.
3. Add per-send delays; verify send-heavy and sidechain fixtures.
4. Delete the per-block topo sort and the fixed `instr/group/return` stage
   sums; keep the single `master_max` compensation.
5. Re-bless only fixtures whose absolute latency changed; update the status
   document and `AUDIT_FINDINGS.md`.

## Open questions

- Whether `master_max` should include the master insert latency; today the
  master insert is outside PDC and shared by every path, so it can stay
  excluded.
- Whether frozen tracks should expose their baked latency in the plan or
  report zero (today frozen chains are skipped).
- Whether to keep 64-slot fixed arrays or move to a 128-node plan for future
  sub-bus support; 64 matches `MAX_TRACKS` and is enough for the current
  model.
