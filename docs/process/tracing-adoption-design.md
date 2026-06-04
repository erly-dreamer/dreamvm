# Tracing crate adoption design

Replace the per-crate `DREAMVM_TRACE_*` env vars + `eprintln!` zoo
with structured `tracing::trace!` / `debug!` calls + `EnvFilter` /
`DREAM_LOG`. Closes task #73.

Read-only design report. Owner: post-v0.5 substrate sweep.

## Why

Every substrate-debugging session bolts on a new `DREAMVM_TRACE_*`
env var. Phase 6.3 burned ~half a session on diagnostic plumbing.
Structured spans + `tracing-subscriber`'s `EnvFilter` make timing
relationships first-class. The `dreamvm-logging` crate already
bridges OTP `:logger` events into `tracing`; the substrate traces
should route through the same pipeline.

## Inventory of current DREAMVM_TRACE_* env vars

| Env var | Reader(s) | Layer | Volume |
| ------- | --------- | ----- | ------ |
| `TRACE_DISPATCH` | dreamvm-interp/src/dispatch_trace.rs:152 + dreamvm-code-server/src/registry.rs:417 | L7 | hot |
| `TRACE_TRAPS` | dreamvm-resources/src/async_bif.rs:200 + dreamvm-bif-ssl/src/resource.rs:170 | L5 + L7 | warm |
| `TRACE_EXCEPTIONS` | dreamvm-sched/src/lib.rs:1341 | L7 | cold |
| `TRACE_EXIT_TO` | bif-erlang/process.rs:1166+1309, process/table.rs:1015, sched/lib.rs:1653, distribution/router.rs:789 | L6/L7/L8 | warm |
| `TRACE_SEND` | dreamvm-process/src/table.rs:457 | L6 | hot |
| `TRACE_REF_TO_LIST` | bif-erlang/process.rs:350 | L6 | warm |
| `TRACE_MONITOR_NODES` | bif-erlang/process.rs:1874+1960 | L6 | cold |
| `TRACE_ETS_PG` | dreamvm-ets/src/ets_bif_table.rs:60 | L7 | warm |
| `TRACE_TAIL_RETURN` | dreamvm-interp/src/lib.rs:4110+6265 | L7 | hot |
| `TRACE_RETURN` | dreamvm-interp/src/lib.rs:4711 | L7 | hot |
| `TRACE_FUNCINFO` | dreamvm-interp/src/lib.rs:4641 | L7 | cold |
| `TRACE_LISTENER_CLOSE` | bif-inet/tcp.rs:822+940, bif-ssl/tls.rs:1042+1161 | L6/L7 | cold |
| `TRACE_DIST_SEND` | dreamvm-cli/src/daemon_cmd.rs:1157 | L9 | warm |
| `TRACE_NODEUP` | dreamvm-node/src/node.rs:1867 | L9 | warm |
| `TRACE_PG_PAYLOAD` | dreamvm-distribution/src/router.rs:92 | L8 | warm |

## How tracing maps

Existing bridge in `dreamvm-logging`:
- `backend::bridge_to_tracing` maps OTP levels -> ERROR/WARN/INFO/DEBUG/TRACE.
- `subscriber::init` installs a global `tracing-subscriber` with
  `EnvFilter` honouring `DREAM_LOG` > `RUST_LOG` > default.
- `tracing` is already a workspace dep.

### Level assignments

- `TRACE_DISPATCH`, `TRACE_TRAPS`, `TRACE_TAIL_RETURN`,
  `TRACE_RETURN`, `TRACE_FUNCINFO` -> `tracing::trace!`
  (per-opcode / per-slot, highest volume)
- `TRACE_EXIT_TO`, `TRACE_SEND`, `TRACE_LISTENER_CLOSE`,
  `TRACE_DIST_SEND`, `TRACE_NODEUP`, `TRACE_PG_PAYLOAD`,
  `TRACE_ETS_PG`, `TRACE_EXCEPTIONS`, `TRACE_REF_TO_LIST`,
  `TRACE_MONITOR_NODES` -> `tracing::debug!`

### Span structure

Three natural span boundaries:

1. **Per-process dispatch slot** -- opened at top of
   `dispatch_loop`, fields `pid`, `module`. Wraps all per-call
   trace events in dreamvm-interp.
2. **Per-trap lifecycle** -- opened on `BifReturn::Trap`, closed on
   drain completion. Fields `pid`, `bif`. Across
   dreamvm-resources/sched.
3. **Per-BIF call** -- short-lived. Given volume, just `debug!`
   without a dedicated span is more pragmatic for signal-delivery
   sites.

### EnvFilter replaces DREAMVM_TRACE_*

```
DREAM_LOG=dreamvm_interp[dispatch]=trace,dreamvm_resources[trap]=trace,dreamvm_sched=debug
```

Crate-level targets suffice. The existing `DREAM_LOG > RUST_LOG`
filter chain in `subscriber::init` handles all of them.

### Ring buffer hook-in

`dreamvm-logging`'s ring captures OTP-bridged events, not substrate
`trace!` events. Substrate events bypass `dream_log_handler` and
flow directly into the `tracing` subscriber installed by
`subscriber::init`. The ring stays for application-level log events
only.

## Migration order

### Chunk 1: dreamvm-interp dispatch_trace.rs

Add `tracing` dep to `dreamvm-interp/Cargo.toml`. Replace all
`eprintln!` in `dispatch_trace.rs` with `tracing::trace!` events
(target `"dreamvm_interp::dispatch"`). Delete `trace_enabled()` /
`ENABLED: OnceLock<bool>`. Keep `TracePidGuard` + `CURRENT_PID`
thread-local; include `pid` as a `tracing::Span` field.

Migration shape per call site:

```rust
// Before:
if std::env::var("DREAMVM_TRACE_DISPATCH").is_ok() {
    eprintln!("dreamvm-dispatch pid={pid} {site} {module}:{function}/{arity} -> {outcome}");
}
// After:
tracing::trace!(
    target: "dreamvm_interp::dispatch",
    pid, site, module, function, arity, outcome = outcome.as_str(),
    "dispatch"
);
```

Remove `DREAMVM_TRACE_DISPATCH` env var. Update test docs in
`phase{3,4,5,6}_*_boot.rs` to point at `DREAM_LOG=dreamvm_interp=trace`.

### Chunk 2: dreamvm-interp lib.rs inline sites + code-server

- lib.rs:4110 (TAIL_RETURN), 4641 (FUNCINFO), 4711 (RETURN),
  6265 (TAIL_RETURN) -> `tracing::trace!`.
- code-server/registry.rs:417 (TRACE_DISPATCH timing) ->
  `tracing::debug!`.
- Remove `DREAMVM_TRACE_TAIL_RETURN`, `_RETURN`, `_FUNCINFO`.

### Chunk 3: trap substrate

- resources/async_bif.rs:200 -> `tracing::trace!` (target
  `"dreamvm_resources::trap"`). **Q1: see below.**
- sched/lib.rs:1341 (EXCEPTIONS) -> `tracing::debug!`.
- sched/lib.rs:1653 (EXIT_TO teardown) -> `tracing::debug!`.
- bif-ssl/resource.rs:170 (TRAPS) -> `tracing::trace!`.
- Add `tracing` dep to dreamvm-resources, dreamvm-sched, dreamvm-bif-ssl.
- Remove DREAMVM_TRACE_TRAPS, DREAMVM_TRACE_EXCEPTIONS.

### Chunk 4: remaining BIF + signal-path sites

- bif-erlang/process.rs (350, 1166, 1309, 1874, 1960) -> `debug!`.
  Drop name-match filter at call site; let `EnvFilter` target.
- process/table.rs (457, 1015) -> `debug!`.
- bif-inet/tcp.rs, bif-ssl/tls.rs (LISTENER_CLOSE) -> `debug!`.
- distribution/router.rs (EXIT_TO, PG_PAYLOAD) -> `debug!`.
- node/node.rs (NODEUP) -> `debug!`.
- cli/daemon_cmd.rs (DIST_SEND) -> `debug!`.
- ets/ets_bif_table.rs (ETS_PG) -> `debug!`.
- Remove all remaining DREAMVM_TRACE_* vars.
- Update `docs/crates/` scope docs + plan/backlog cross-refs.

## Backwards-compat / cohabitation

During migration: keep `DREAMVM_TRACE_*` vars per-crate as each
crate migrates. Old + new paths NOT carried across merges -- remove
the eprintln + env-var check in the same PR that adds the tracing
call.

**Removal timeline**: once all call sites in a given crate are
migrated, the corresponding env var is dead. Remove in the same
chunk. Document the replacement directive in
`docs/crates/<crate>.md`.

**Breaking change for operators**: anyone running
`DREAMVM_TRACE_DISPATCH=1 cargo test` switches to
`DREAM_LOG=dreamvm_interp=trace`. Audit `phase{3,4,5,6}*` test
files for env-var strings in panic messages and update them.

## Cost considerations

- `tracing`'s callsite interest: single atomic load + branch when
  disabled. Comparable to OnceLock bool check.
- `eprintln!` pattern today pays an `env::var` allocation on every
  hot call (e.g. `TRACE_TAIL_RETURN` at lib.rs:4110 on every
  non-tail return). Strictly worse than tracing's atomic check.
- Span enter (`.enter()`) has ~10-40 ns overhead for a disabled
  span (allocates a span ID). Use `enabled!()` guard for per-process
  span in tight interpreter loops.
- `EnvFilter` re-evaluates per event that passes the callsite check.
  Production default `DREAM_LOG=info` -> callsite check returns
  "disabled" immediately; filter never consulted.

**Bottom line**: correctly-written `tracing` call sites are equal
to or cheaper than the OnceLock pattern, strictly better than raw
`std::env::var` calls.

## Multi-scheduler readiness (v0.6)

`tracing::Subscriber` is designed for this. `set_global_default`
installs once; shared across threads via `Arc`. `tracing-subscriber`
registry + layers are `Send + Sync`. Per-thread context (current
span stack) stored in thread-local `LocalSpanStack` -- no
contention.

The dispatch span should NOT be `.enter()`ed across an `await`
boundary; use `tracing::Instrument` for async spans (trap futures).
Existing `dispatch_loop` is synchronous in its slot body so this
applies only to BIF futures.

## Open questions

**Q1**: foundation-crate rule. `dreamvm-resources` is L5. Per
`resilience.md` "no logging from foundation crates" -- L5 should not
emit. Resolve before Chunk 3: trace the trap drain at the L7
call site (`dreamvm-sched`) rather than inside `dreamvm-resources`?
The drain happens in the scheduler anyway. Decision: emit
`tracing::trace!` at the scheduler's `resume_completed_traps`
not in `async_bif::drain` itself.

**Q2**: `TRACE_EXIT_TO` name-match filter. Today the env var value
is a registered name string; only exit signals targeting that name
emit. `EnvFilter` has no field-value filter at the subscriber level
without a custom Layer. Options: (a) emit all exit-signal debug
events level-gated, accepting the volume; (b) custom Layer with
`on_event` field inspection. Decide before Chunk 4.

**Q3**: substrate trace events in crashdumps. `dreamvm-logging` ring
captures OTP events, not substrate `trace!`. If operators want
substrate trace data in crashdumps, a separate ring (or a second
layer on the subscriber) is needed. Scope before any chunk lands.

**Q4**: `DREAMVM_TRACE_DISPATCH` documented in test panic messages
(phase3/4/5/6 boot probes). These are user-visible strings. Chunk 1
must update all of them to `DREAM_LOG=dreamvm_interp=trace`. Audit
test files for the string before opening the PR.
