# OverDAW changes to plughost-core 0.4.2

Just enough for plughost-formats to build on Linux (the IPC ring is not used
there).

- `Cargo.toml`: rustix gains the `thread` and `time` features.
- `src/ipc/shared/clock.rs`: a Linux `platform` module using
  `CLOCK_MONOTONIC`, with nanosecond ticks.
- `src/ipc/shared/doorbell.rs`: Linux `wake`/`sleep` on a shared (not
  process-private) futex.
