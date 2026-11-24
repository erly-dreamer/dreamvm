# `erly-trace`

**Layer:** 2 (sans-I/O BEAM trace events, profilers, and coverage models)

## Purpose and ownership

`erly-trace` decodes and aggregates BEAM trace messages (`trace` and `trace_ts`), `ttb` binary trace logs, profiler state machines (`cprof`, `eprof`, `fprof`, `msacc`), `cover` chunks/exports, and `instrument` allocator/carrier maps.

## Boundaries

- **In scope:** Pure-Rust event decoding, call-graph/hot-spot aggregation, and offline trace file parsing.
- **Out of scope:** Live RPC session setup over distribution sockets (`erly-inspect`) and in-VM trace-flag dispatch (`dreamvm-core-exec`).

## Testing

Differential trace, profiler, `ttb`, `cover`, and `instrument` oracle suites against pinned OTP.
