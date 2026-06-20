# dreamvm-trace

Status: ready
Milestone: v0.6 (observability O8 -- extract the shared trace primitives out of
the `dreamvm-process` / `dreamvm-bif-erlang` scatter)
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The container-independent core of DREAM's BEAM tracing substrate: the
`F_TRACE_*` flag types, the per-MFA match-spec storage + per-session trace
registries, and the trace-message timestamp builders. One home that the BIF
surface (`dreamvm-bif-erlang`, L6), the interpreter (`dreamvm-interp`, L7), and
the scheduler (`dreamvm-sched`, L7) all depend on, instead of each reaching up
into the BIF crate for the types and constants.

Before O8 these primitives were scattered: the `F_TRACE_*` constants lived in
`dreamvm-process/src/trace_flags.rs`, and the registry types + match-spec
storage + timestamp builders lived inside the 3700-line
`dreamvm-bif-erlang/src/trace.rs` next to the BIF surface and the emit helpers.
The interpreter and scheduler both needed the flag constants and (for the
scheduler) the `SystemMonitorSnapshot` type, so they reached into
`dreamvm-process` and `dreamvm-bif-erlang` respectively. O8 collects the pure
primitives into this crate.

## What it owns

Three modules, all pure (no per-VM container, no I/O):

- `flags` -- the `F_TRACE_*` / timestamp-type bitmask constants (mirroring OTP's
  `erl_process.h` layout, with the timestamp-type bits in the low 3 bits) plus
  the flag-name <-> bitmask helpers: `flag_from_atom`, `flags_to_atoms`,
  `ts_type`, and the `TRACEE_FLAGS` / `TRACE_TS_TYPE_MASK` masks. These are the
  constants the call/send/receive/gc/scheduler dispatch hooks test against
  `Process::flags.trace_flags` (a raw `u32` on the PCB in `dreamvm-process`;
  this crate types the bits, the PCB stores the word).

- `registry` -- the per-MFA match-spec storage and the per-session trace
  registries:
  - `MatchSpecValue` (`Enable` / `Disable` / `MatchSpec(Term)`) -- the stored
    per-MFA pattern; the full match spec rides as a `Term` and is evaluated at
    the call site by the L7 interpreter via the shared `dreamvm-ets` TRACE
    dialect (O1).
  - `MfaKey` -- the `{module, function, arity}` pattern-table key (`arity =
    u32::MAX` is the wildcard).
  - `TraceRegistry` -- a session's name (for the `trace:session_info/1`
    `{Name, Index}` read-back) + pattern table + new-process flags +
    session-level tracer + `call_count` accumulators (`call_count_enabled` +
    `call_count_paused` + `call_counts`) + the per-process tracee membership map.
    `call_count_paused` mirrors OTP's `ERTS_BPF_COUNT` without
    `ERTS_BPF_COUNT_ACTIVE`: a `pause`d breakpoint stops incrementing but its
    counter stays readable via `trace_info({M,F,A}, call_count)` (what
    `cprof:pause/0` relies on); `false` clears all three.
  - `SessionMap` -- the per-VM `HashMap<u64, TraceRegistry>`; session 0
    (`SESSION_DEFAULT`) is the legacy `erlang:trace/3` path, IDs >= 1 are
    created/destroyed by `erts_internal:trace_session_create/destroy`.
  - `TraceSessionHandle` -- the opaque `ErasedResource` session handle Erlang
    callers hold (the `id` keys into the `SessionMap`).

- `message` -- the pure trace-message builders + the shared verdict/snapshot
  value types:
  - `timestamp_term(ts_type)` -- builds the NOW `{MS,S,US}` 3-tuple, the
    monotonic bare integer, or the strict-monotonic `{Time, Unique}` 2-tuple
    (OTP `write_timestamp`).
  - `finish_trace_message(elems, ts_type)` -- the single chokepoint every emit
    helper routes through: appends the timestamp and flips the head atom
    `trace` -> `trace_ts` when a timestamp flag is set (matching the default
    tracer NIF).
  - `CallTraceDecision` -- the per-call match-spec verdict (emit / message /
    return_trace / exception_trace / silent). The L7 interpreter computes it via
    the `dreamvm-ets` evaluator and the L6 emit helpers act on it.
  - `SystemMonitorSnapshot` -- the parsed `erlang:system_monitor/2` thresholds
    (`long_gc` / `large_heap` / `long_schedule` / `long_message_queue` /
    `busy_port` / `busy_dist_port`). The scheduler reads this at GC + slot
    boundaries; this is the shared value type, the *reader*
    (`get_system_monitor_snapshot`) stays in `dreamvm-bif-erlang` next to the
    `monitor_store()` static it parses.

## What it does NOT own (the layer-5 boundary)

The per-VM-container-coupled glue stays in `dreamvm-bif-erlang` (L6):

- the `VmRegistries` container that *embeds* a `SessionMap` (it also holds the
  cookie store, node creation, scheduler wall-time -- not trace-only state, so
  it is not this crate's to own);
- the `emit_*_event` family (`emit_call_event`, `emit_send_event`,
  `emit_recv_event`, `emit_proc_event`, `emit_sched_event`, `emit_gc_event`,
  ...) -- they walk the per-VM `SessionMap` via `current_or_fallback()`, so they
  are bound to the L6 container;
- `maybe_increment_call_count` (reads the per-VM fast-path counters);
- `get_system_monitor_snapshot()` (reads the `monitor_store()` static);
- the `erlang:trace*` / `erlang:trace_pattern*` / `erlang:system_monitor*` BIF
  surface itself -- it is the BIF layer (ADR 0003).

That boundary is what pins this crate at **layer 5**: its only workspace
dependency is `dreamvm-term` (L4) (plus `erly-symbols`), so it sits below every
trace consumer (`dreamvm-bif-erlang` L6, `dreamvm-interp` L7, `dreamvm-sched`
L7) without a cycle. Crucially, `dreamvm-process` does NOT depend on this crate:
it stores the trace-flag word as a bare `u32` and never consumes the constants,
so moving `trace_flags.rs` out left `dreamvm-process` with no new edge.

### DAG justification

```
dreamvm-term (L4)
   ^
dreamvm-trace (L5)  <-- only edge: dreamvm-term + erly-symbols
   ^         ^         ^
bif-erlang  interp   sched
  (L6)       (L7)     (L7)
```

All three consumer edges point downward (L6/L7 -> L5). `dreamvm-trace` has no
upward edge and no same-layer edge, so it adds nothing to the same-layer DAG
check. `cargo xtask check-layers` is green.

## Why extract now (and not before)

The earlier observability design (section 6) deferred the extraction until O1
(match-spec evaluation) and O5 (`:dbg`/`recon` end-to-end) gave the crate *real*
shared content -- before that, a `dreamvm-trace` crate would have been a
single-user costume (per `simplicity.md`). With O1-O7 landed, the flag types,
the match-spec storage, and the timestamp builders are referenced from three
crates across two layers; the extraction is mechanical and the dep edges are
clean. This is that extraction.

## Trust + resilience posture

Pure data + pure builders; no untrusted input crosses this crate's boundary
(the BIF surface validates the `erlang:trace/3` flag list and match spec before
storing them). The timestamp builders use process-wide monotonic sources
(`Instant` epoch + an `AtomicU64` strict-monotonic unique counter); they cannot
fail and have no caps to enforce.

## References

- `docs/design/beam-observability-surface.md` -- O8 (this extraction) +
  section 6 (the deferral decision this lands).
- `docs/crates/dreamvm-bif-erlang.md` -- the BIF surface + emit helpers that
  depend on this crate.
- `docs/crates/dreamvm-process.md` -- the PCB `trace_flags` word these
  constants type.
- ADR 0001 (layered architecture), ADR 0003 (`#[bif]` surface stays in the BIF
  crate), ADR 0005 (scope doc before dependents).
- OTP source: `erts/emulator/beam/erl_process.h` (`F_TRACE_*`),
  `erl_trace.c` (`write_timestamp`, `erts_match_set_run_trace`),
  `erl_tracer_nif.c` (the trace-vs-trace_ts shape).
