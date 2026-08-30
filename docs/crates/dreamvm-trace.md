# dreamvm-trace

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The container-independent core of DREAM's BEAM tracing substrate: the
`F_TRACE_*` flag types, the per-MFA match-spec storage + per-session trace
registries, and the trace-message timestamp builders. One home that the BIF
surface (`dreamvm-bif-erlang`, L6), the interpreter (`dreamvm-interp`, L7), and
the scheduler (`dreamvm-sched`, L7) all depend on, instead of each reaching up
into the BIF crate for the types and constants.

Keeping these primitives together lets the BIF surface, interpreter, and
scheduler share the trace model without depending upward on a VM-aware crate.

## What it owns

Three modules, all pure (no per-VM container, no I/O):

- `flags`: the `F_TRACE_*` / timestamp-type bitmask constants (mirroring OTP's
  `erl_process.h` layout, with the timestamp-type bits in the low 3 bits) plus
  the flag-name <-> bitmask helpers: `flag_from_atom`, `flags_to_atoms`,
  `ts_type`, and the `TRACEE_FLAGS` / `TRACE_TS_TYPE_MASK` masks. These are the
  constants the call/send/receive/gc/scheduler dispatch hooks test against
  `Process::flags.trace_flags` (a raw `u32` on the PCB in `dreamvm-process`;
  this crate types the bits, the PCB stores the word).

- `registry`: the per-MFA match-spec storage and the per-session trace
  registries:
  - `MatchSpecValue` (`Enable` / `Disable` / `MatchSpec`): the stored per-MFA
    pattern. Default builds retain the validated term program used by the
    existing evaluator. Selected builds retain an immutable erased program
    owner whose exact implementation is downcast by the interpreter. The
    selected registry itself stores no `Term`, `OffHeapTerm`, execution word,
    or heap coordinate.
  - `MetaPattern` and `MetaTracer`: the validated per-MFA meta source and its
    process, port, or module tracer selection. Meta records live in a table
    distinct from ordinary call patterns, matching OTP's separate
    `ERTS_BPF_META_TRACE` class. DREAM retains this state but does not yet
    execute meta events or expose meta `trace_info` read-back.
  - `MfaKey`: the `{module, function, arity}` pattern-table key (`arity =
    u32::MAX` is the wildcard).
  - `OnLoadPattern`: the session's deferred `trace_pattern(on_load, ...)`
    request. Not keyed by MFA, because the subject names no function: it is
    the request the BIF surface replays at module scope every time a module's
    code becomes current, which is the only route by which an installed
    pattern reaches code loaded later. The fields mirror OTP's
    `on_load_trace_pattern_is_on`, `on_load_trace_pattern_flags` and the two
    separate match-spec slots one for one, because successive requests merge
    into them rather than replacing them and the merge is observable through
    `trace_info(on_load, Item)`.
  - `EventTracing`: the session's `send` / `'receive'` message-event pattern,
    mirroring OTP's `ErtsTracingEvent`. Not a table: a session holds exactly
    one slot per event class, which is why `trace:send/3` and `trace:recv/3`
    always answer `1`. Both slots default to on with no match spec, matching
    the `on = 1, match_spec = NULL` seed every session gets in
    `erl_bif_trace.c`. Nonempty source is retained for `trace_info` read-back,
    but the current emission path still consults only the slot's `on` bit and
    does not evaluate the source.
  - `TraceRegistry`: a session's name (for the `trace:session_info/1`
    `{Name, Index}` read-back) + independent global, local, and meta pattern
    tables + new-process flags + session-level tracer + call-profile pattern
    maps and accumulators + the per-process tracee membership map. Each
    call-profile map stores active, paused, and disabled states. A narrow
    disabled state shadows a broader wildcard without disabling sibling
    functions. A paused breakpoint stops accumulating but remains readable via
    `trace_info({M,F,A}, Class)`; `false` clears the selected accumulators.
    The local, meta, and profile tables together model OTP's one shared
    breakpoint per function and session: a `pause` or `restart` of an absent
    profile class installs nothing on a function with no breakpoint, but
    materializes that class as an active zeroed breakpoint on a function that
    already carries any other class, per covered function under wildcards.
  - `SessionMap`: the per-VM `HashMap<u64, TraceRegistry>`; session 0
    (`SESSION_DEFAULT`) is the legacy `erlang:trace/3` path, IDs >= 1 are
    created/destroyed by `erts_internal:trace_session_create/destroy`.
    Destruction returns the removed registry so the VM owner can retire its
    derived fast-path counters in the same critical section.
  - `TraceSessionHandle`: the opaque `ErasedResource` in a strong session
    handle's first tuple slot (the `id` keys into the `SessionMap`).

- `message`: the pure trace-message builders + the shared verdict/snapshot
  value types:
  - `timestamp_term(ts_type)`: builds the NOW `{MS,S,US}` 3-tuple, the
    monotonic bare integer, or the strict-monotonic `{Time, Unique}` 2-tuple
    (OTP `write_timestamp`).
  - `snapshot_timestamp(ts_type)`: samples the same forms into a
    heap-independent scalar value. Selected owner exit freezes this snapshot
    while the tracee is resident and lets the tracer's heap build the final
    event.
  - `finish_trace_message(elems, ts_type)`: the single chokepoint every emit
    helper routes through: appends the timestamp and flips the head atom
    `trace` -> `trace_ts` when a timestamp flag is set (matching the default
    tracer NIF).
  - `CallTraceDecision`: the per-call match-spec verdict (emit / message /
    return_trace / exception_trace / silent). The L7 interpreter computes it via
    the `dreamvm-ets` evaluator and the L6 emit helpers act on it.
  - `SystemMonitorSnapshot`: the parsed `erlang:system_monitor/2` thresholds
    (`long_gc` / `large_heap` / `long_schedule` / `long_message_queue` /
    `busy_port` / `busy_dist_port`). The scheduler reads this at GC + slot
    boundaries; this is the shared value type, the *reader*
    (`get_system_monitor_snapshot`) stays in `dreamvm-bif-erlang` next to the
    `monitor_store()` static it parses.

## What it does NOT own (the layer-5 boundary)

The per-VM-container-coupled glue stays in `dreamvm-bif-erlang` (L6):

- the `VmRegistries` container that *embeds* a `SessionMap` (it also holds the
  cookie store, node creation, scheduler wall-time: not trace-only state, so
  it is not this crate's to own);
- the `emit_*_event` family (`emit_call_event`, `emit_send_event`,
  `emit_recv_event`, `emit_proc_event`, `emit_sched_event`, `emit_gc_event`,
  ...): they walk the per-VM `SessionMap` via `current_or_fallback()`, so they
  are bound to the L6 container;
- `maybe_increment_call_count` (reads the per-VM fast-path counters);
- `get_system_monitor_snapshot()` (reads the `monitor_store()` static);
- the `erlang:trace*` / `erlang:trace_pattern*` / `erlang:system_monitor*` BIF
  surface itself: it is the BIF layer (ADR 0003).

That boundary is what pins this crate at **layer 5**: its only workspace
dependency is `dreamvm-term` (L4) (plus `erly-symbols`), so it sits below every
trace consumer (`dreamvm-bif-erlang` L6, `dreamvm-interp` L7, `dreamvm-sched`
L7) without a cycle. `dreamvm-process` also points down to this crate for the
heap-independent selected exit timestamp snapshot. It still stores the PCB
trace-flag word as a bare `u32`; flag interpretation and VM route selection
remain outside the process layer.

### DAG justification

```
dreamvm-term (L4)
   ^
dreamvm-trace (L5)  <-- only edge: dreamvm-term + erly-symbols
   ^         ^         ^       ^
bif-erlang  process  interp   sched
  (L6)       (L6)    (L7)     (L7)
```

All four consumer edges point downward (L6/L7 -> L5). `dreamvm-trace` has no
upward edge and no same-layer edge, so it adds nothing to the same-layer DAG
check. `cargo xtask check-layers` is green.

## Why this is a separate crate

The flag types, match-spec storage, and timestamp builders are used by four
crates across two layers. A layer-5 home keeps those dependencies pointed
downward and keeps VM registries and BIF dispatch out of the shared model.

## Trust + resilience posture

Pure data + pure builders; no untrusted input crosses this crate's boundary
(the BIF surface validates the `erlang:trace/3` flag list and match spec before
storing them). The timestamp builders use process-wide monotonic sources
(`Instant` epoch + an `AtomicU64` strict-monotonic unique counter); they cannot
fail and have no caps to enforce.

## References

- `docs/design/observability/beam-observability-surface.md`: the runtime observability
  contract and ownership map.
- `docs/crates/dreamvm-bif-erlang.md`: the BIF surface + emit helpers that
  depend on this crate.
- `docs/crates/dreamvm-process.md`: the PCB `trace_flags` word these
  constants type.
- ADR 0001 (layered architecture), ADR 0003 (`#[bif]` surface stays in the BIF
  crate), ADR 0005 (scope doc before dependents).
- OTP source: `erts/emulator/beam/erl_process.h` (`F_TRACE_*`),
  `erl_trace.c` (`write_timestamp`, `erts_match_set_run_trace`),
  `erl_tracer_nif.c` (the trace-vs-trace_ts shape).
