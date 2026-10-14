# dreamvm-trace

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The container-independent core of DREAM's BEAM tracing substrate: the
`F_TRACE_*` flag types, the per-MFA match-spec storage + per-session trace
registries, and heap-independent timestamp snapshots. One home that the BIF
surface (`dreamvm-bif-erlang`, L6), the interpreter (`dreamvm-interp`, L7), and
the scheduler (`dreamvm-sched`, L7) all depend on, instead of each reaching up
into the BIF crate for the types and constants.

Keeping these primitives together lets the BIF surface, interpreter, and
scheduler share the trace model without depending upward on a VM-aware crate.

Selected tracee rows retain stable registration order and a non-repeating
publication revision in the same canonical row. A guard-free association probe
pins its exact session and prior row metadata; publication revalidates that
receipt before consuming a retained callback result. Replacement keeps route
ordering unchanged, while replacement, removal/reinsertion, and one-shot flag
clearing invalidate prior snapshots. Revision space is admitted before effects. Exhaustion is a distinct terminal
rejection; it cannot be retried as allocation refusal.
Prepared link-target changes expose whether their admitted row cohort is
nonempty, so scheduler consumers can invalidate native execution after a live
inherited target publication without inspecting private row state.

Future-process flags and their exact tracer association live only in
`selected_new_process_trace`. Its original session reservation qualifies
publication after return admission, and canonical birth inherits that same
default. The retired PID-only future-default pair and unused reader are
removed; no inverse future-process state remains.

Selected Port tracees use the same session registry, registration order and
publication revision as process tracees. Their original Port identity is
qualified before admission against the actual VM domain; the retained receipt
continues to qualify terminal retirement after that domain is sealed. Birth
prepares every session map seat, route and displaced-source slot under the
same guard that publishes the original inheritance. Ordinary driver start
publishes inheritance before Open/In callback suspension; later physical Live
publication reacquires the trace-before-Live fence without replaying that
original publication. Close preadmits
withdrawal storage before irreversible mutation. Port route snapshots retain
their exact session pins even when a destination is suppressed, and all pins
and arbitrary module state retire independently after registry loans.

Start scheduling routes derive from the original prepared birth changes,
including their retained associations and session reservations. Their complete
vector capacity is admitted before destinations are retained; no mutable
future-Port default is reread. Open lifecycle routes remain a distinct event
selection over that same original birth.

Prepared Port birth preadmits retirement storage for publication and failed
start withdrawal in the same owner. Failed-start cleanup qualifies the exact
original session and retains withdrawn associations for offguard retirement
after the original owed Out. This removal invalidates the actual stored
registration without publishing another one. It does not consume the monotonic
publication clock; any later insertion receives the next unused revision.

Port send and receive routes retain the original session message program.
Their consumer must apply that program and the module tracer callback before
publishing an event. The Port event subject is the original Port, never a PID
substitute. Open carries owner and the exact driver atom; closed carries the
original reason. All-domain `new` publication remains restricted until the
paired callback producers consume both process and Port masks atomically.
Session destroy and global disable withdraw the same Port associations and
future default; neither introduces an inverse membership owner.

Weak-session qualification first matches the original row's immutable name
and minted weak ID, then upgrades only that candidate. Runtime callers admit
original-handle custody before the upgrade. Session destruction retains the
handle and removed registry in the same call's cold cleanup source until loans
end. The handle independently contains its callback, tracer and callback
captures before reporting the first retirement incident.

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
    pattern. The registry retains an immutable erased program owner whose
    exact implementation is downcast by the interpreter. It stores no owning
    `Term`, `OffHeapTerm`, execution word, or heap coordinate.
  - `MetaPattern` and `MetaTracer`: the validated per-MFA meta source and its
    process, port, or module tracer selection. Meta records live in a table
    distinct from ordinary call patterns, matching OTP's separate
    `ERTS_BPF_META_TRACE` class. The call boundary consumes the canonical
    record independently of ordinary process call flags. Meta read-back uses
    the same record; a status callback that removes the tracer preserves the
    match source and leaves an explicit removed selection.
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
  - `SelectedTraceSessionIdentity`, `SelectedSessionTracer`, and
    `SelectedTraceSessionHandle`: the selected custom-session identity,
    detached tracer state, and magic-reference payload. Weak IDs are
    monotonic and remain stable when other sessions close. The registry holds
    only a weak handle edge. The strong payload's final retirement invokes a
    VM-supplied nonblocking cleanup callback after publication; that callback
    queues teardown rather than taking the registry lock in a destructor.
    An unarmed handle from a refused return never queues cleanup.
  - `SelectedTraceeAssociation` and `SelectedTraceDestination`: selected
    tracee membership retains a direct process, port, or module destination,
    or a weak edge to a custom session's tracer. Event snapshots upgrade the
    weak edge only while the session remains live and carry the detached module
    state through a source-free owner. The selected membership map is the only
    selected route source; the old PID-only map serves inverse callbacks.
    Admission reserves all target slots before flag and result publication.
    Ordinary trace calls retain OTP's live-tracer conflict rule. Match actions
    share the same preparation core but apply disable then enable masks and may
    replace the tracer. Their boolean result compares exact flags and tracer
    identity before one publication.
    Link-source clearing preparation validates memberships and revision space
    without calculating aggregate flags. Consumers publish the actual aggregate
    returned by clearing under the same retained registry guard.
    Link inheritance snapshots reserve their complete owned vector before
    cloning existing session handles. Source one-shot flags clear only after
    the ordered Link carrier publishes under the same registry write guard.
    Target changes apply in ascending source registration order, preserving
    OTP's prepended change signals and resulting trace membership order.
    Target membership and resulting event routes admit before signal removal.
    Call and message routes follow OTP's default-first, newest-custom-first
    session order.
    Message snapshots admit the registry-count output bound before upgrading
    weak destinations or retaining destination state and message programs.
    Eligibility prepasses must preserve this admission order; the current
    [measured alternatives](../perf/rejected/dreamvm-trace.md) trade sparse
    capacity savings for higher populated snapshot costs.


- `message`: the shared scalar snapshot values:
  - `snapshot_timestamp(ts_type)` samples OTP's NOW `{MS,S,US}`,
    monotonic integer, or strict-monotonic `{Time, Unique}` form without
    constructing a process term. The tracee freezes it while resident and
    the tracer destination builds the final event under its root inventory.
  - `SystemMonitorSnapshot`: rootless thresholds and flags retained in each
    trace session, including the legacy session. The scheduler copies
    configured sessions at an event boundary and routes each matching event
    to that session's receiver. A rootless message-queue configuration version
    invalidates a process's low-armed edge when the thresholds change; the
    process retains one low-armed entry per session. The VM-coupled reader stays in
    `dreamvm-bif-erlang`.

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
- `get_system_monitor_snapshot()` and the session fanout reader (read the VM's
  `SessionMap`);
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

The flag types, match-spec storage, and timestamp snapshots are used by four
crates across two layers. A layer-5 home keeps those dependencies pointed
downward and keeps VM registries and BIF dispatch out of the shared model.

## Trust + resilience posture

Pure data plus timestamp sampling; no untrusted input crosses this crate's boundary
(the BIF surface validates the `erlang:trace/3` flag list and match spec before
storing them). The timestamp sampler uses process-wide monotonic sources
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

Prepared target inheritance can withdraw its immutable route cohort before a
lexical lifecycle publication loan. The scheduler retains that same cohort
until the loan and registry guard end, including terminal refusal, so target
publication retires no route owner while the lifecycle coordinator is locked.

Call-pattern selection borrows its exact MFA key, skips empty surfaces and
constructs each wildcard key only after earlier probes miss. It retains
exact/function/module/all precedence separately for the local and global maps.

Call-pattern disable tombstones shadow broader patterns within their own
local or global surface. Clearing local breakpoint tracing while enabling
global export tracing does not suppress the global route. The selected call
route snapshot preserves this distinction before handing routes to dispatch.

Selected call-route snapshots construct their temporary MFA key only when a
canonical session has an eligible process call row or a meta-pattern lookup.
Meta routes remain independent of process call flags. The same registry loan
and exact/wildcard pattern precedence qualify every route; profile admission
remains independent of whether the resulting route cohort is empty.

Direct Port trace preparation retains the exact VM-qualified Port separately
from the process actor serving its original request. The original Port Home
FIFO head retains the same probe, completed callback and publication source.
Its session row and revision are sampled and revalidated under the canonical
trace guard, while other Home operations cannot overtake that head. Ordinary Port masks are
not filtered through the future-domain mask;
OTP applies the parsed direct mask unchanged. Explicit disable tracers replace
the remaining association, while absent disable tracers preserve it. The old
custom tracer is probed through generic enabled(trace_status, State, Port).
This prepared interface remains inactive until all canonical Live withdrawal
paths share the trace guard and the accepted event producers are joined.
