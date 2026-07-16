# 0016: BEAM observability surface -- scope + commitment

Status: Accepted
Date: 2026-06-12

## Context

A production-grade drop-in BEAM replacement must let the standard BEAM
observability tools observe it: `:dbg`, `:recon`, `observer_cli` /
`etop`, `:tprof`, `:seq_trace`, `erlang:system_monitor/2`, and the
introspection BIFs those tools drive (`process_info`, `statistics`,
`system_info`). The roadmap names this a v0.6 work cluster
(`docs/design/02-roadmap.md`, "Observability / introspection") but the
backlog carried it as scattered, under-specified entries across a dozen
sections. This ADR draws the boundary; `docs/design/beam-observability-
surface.md` is the full inventory + roadmap.

The surface is already substantially built: `erlang:trace/3` + `/4`
(OTP-27 sessions), `trace_pattern/3,4`, `trace_info/2`, seven trace
flags emitting end-to-end (`call`/`return_to`/`send`/`receive`/`procs`/
`gc`), `call_count`, `system_monitor` `long_gc`/`long_schedule`, local
`seq_trace`, ~40 `process_info` keys, and `statistics/1` +
`scheduler_wall_time` are all LANDED. This ADR governs *closing the
gaps*, not a greenfield build.

The governing tension (`docs/stewardship/beam-compatibility.md`):
tracing is "additive instrumentation that does not change behaviour
observed by user code" -- but the trace *messages are observable terms*
that a `.beam` tracer pattern-matches on. So the act of tracing is
additive while the message *shapes* are non-negotiable BEAM-compat
surface.

## Decision

**DREAM commits to the standard BEAM observability surface as v0.6-IN,
with the trace/monitor/seq_trace *message shapes* treated as BEAM-compat
surface pinned by an ADR-0008 differential oracle against OTP 29.0.1.**
The IN/OUT boundary:

**v0.6-IN** (must close for production-grade): trace match-spec
evaluation (guards + the trace actions `return_trace`/`exception_trace`/
`message`/`caller`/`silent`/`enable_trace`/`disable_trace`/
`process_dump`, reusing DREAM's ETS match-spec evaluator); trace
timestamp flags (the `trace_ts` 5-tuple); scheduler `running`/`exiting`
events; `procs` event completeness + `set_on_*` inheritance; the full
`system_monitor/2` surface (`large_heap`, `busy_port`, `busy_dist_port`,
`long_message_queue`); cross-node `seq_trace` (`DOP_SEQ_TRACE_TOKEN`);
cross-process `process_info` completeness via a shared layer-7 snapshot
mechanism; `statistics(garbage_collection|io)` real counters; the
IP-tracer port (`dbg:trace_port(ip,...)`); `sys:get_state/get_status`
shape verification; and the trace differential oracle.

**v0.6-CONTINGENT** at the time of this decision: `running_procs` /
`running_ports` scheduler events and per-scheduler `statistics` keys. The
statistics dependency has since landed with the multi-scheduler runtime;
`run_queue_lengths`, `scheduler_wall_time`, active-task values, and microstate
accounting now report the configured scheduler set. OTP's profiler modules
consume the trace and statistics surfaces directly; they do not require a
separate collector BIF crate.

**v0.6-OUT** (not part of that milestone): the `observer` wx GUI front-end
(wxErlang bindings were not implemented; the node-side introspection surface it
queries is IN via `observer_cli`/`etop`); the `cpu_timestamp` trace flag;
`:dyntrace`/DTrace/SystemTap USDT probes (an opt-in C-VM alternative to
`erlang:trace`, required by no tool); a DREAM-specific OpenTelemetry /
structured-tracing surface (roadmap-OUT; `:telemetry` handlers fire per
the BEAM contract, but new DREAM-shaped APIs are out); lock-counter
profiling (`:lcnt` / `system_info(lock_counters)` -- DREAM's per-
scheduler lock-free topology per ADR 0014 has no OTP-shaped locks to
count). `erl_crash.dump` text emission is observability-adjacent but a
distinct backlog cluster, sequenced separately.

The roadmap is O1-O8 in the design doc, gated by real-`.beam` fixtures
and the trace oracle at each step; the `dreamvm-trace` crate extraction
is sequenced last (O8) -- it earns its place only once match-spec
evaluation and the IP-tracer port give it shared content (extracting
sooner is a single-user costume per `simplicity.md`).

## Consequences

### Positive

- `:dbg`, `:recon`, `observer_cli`, `etop`, `:tprof`, and `seq_trace`
  attach to and work against a DREAM node -- the operator-facing half of
  "drop-in BEAM replacement."
- Trace/monitor/seq_trace message shapes are oracle-pinned: no silent
  divergence on the observable terms a tracer matches.
- One layer-7 snapshot mechanism (O4) closes the cross-process
  `process_info` cluster *and* the `soft_purge`/`check_process_code`
  live-frame correctness item -- high leverage from one substrate chunk.
  The mechanism is decided in `docs/design/observability-o4-introspection.md`:
  an async self-serve introspection signal routed via the R1/R2
  `CrossSchedSignal` inbox (mirroring OTP's `process_info` request signal
  and `ERTS_PSTT_CPC` system task -- the target snapshots *itself* at its
  next reduction slot and replies, so no scheduler locks or shares another
  scheduler's `ProcessImpl`, honouring ADR 0014). `soft_purge` bundles into
  the O4 family as sub-chunk O4d (shared frame-reach substrate; distinct
  because its per-process op is a frame scan and its aggregation is
  fan-out/collect). O4 is N=1-shippable on the landed R1/R2 transport; only
  O4d's N>1 fan-out barrier co-designs with R6.
- The match-spec evaluator is shared between ETS and trace, mirroring
  OTP's `db_prog_match` (no second engine to maintain).

### Negative / risks accepted

- **Trace match-spec evaluation is real work** (the largest gap):
  DREAM stores but does not evaluate match specs today, so `:dbg`/
  `:recon` call traces currently fire unconditionally and show no
  returns. Mitigated by reusing the ETS evaluator.
- **`large_heap`** was blocked on the `garbage_collect/0` deferred-GC
  bug. RESOLVED: the self-GC BIFs now arm an immediate-slot-yield
  (`pending_self_gc` one-shot) so the slot-boundary GC collects with the
  caller's live frame as roots, matching OTP's synchronous BIF-body GC.
  This used the already-wired `DispatchStep::Yield` suspension path, not
  budget-based preemption (which remains a stub) -- so no dependency on
  that work after all. `system_monitor_large_heap_fires` is un-`#[ignore]`'d.
- At acceptance, per-scheduler statistics waited on the multi-scheduler
  runtime. That dependency is resolved; the maintained implementation state
  lives in `docs/design/beam-observability-surface.md`.
- **Trace-oracle determinism** requires normalising timestamps, pids,
  and refs, and choosing single-order workloads. Accepted: the oracle
  pins tuple arity + shape + ordering constraints, not wall-clock values
  or allocator-dependent byte counts.

### Neutral

- `dreamvm-trace` is a new crate (O8), landing with a scope doc per ADR 0005.
- wxErlang was outside the v0.6 observability milestone. The introspection
  surface owed by this ADR is identical to `observer_cli`'s, so that milestone
  incurred no GUI-specific work.

## Later clarification

The v0.6 wx exclusion was a scope choice, not an architectural frontend
constraint. DREAM now has interactive terminal support, and Rust
applications may compose graphical or custom command surfaces independently of
wxErlang. Native wx bindings remain unimplemented and are contingent on a real
consumer plus an integration design; they are no longer classified as a
permanent non-goal merely because this ADR omitted them.

The original profiler plan also assumed DREAM needed a native collector layer.
Implementation proved otherwise. OTP's `tprof`, `eprof`, `cprof`, `fprof`,
`msacc`, and `cover` modules drive ordinary trace, statistics, and code coverage
interfaces. The similarly named erly crates parse profiler output; they are not
runtime collectors. The empty `dreamvm-bif-runtime-tools` placeholder was
therefore retired. Current profiler support and its remaining file-trace
limitation are documented in `docs/profilers-guide.md`.

The multi-scheduler runtime also resolved this ADR's statistics deferral.
Normal-scheduler run queues, wall time, active tasks, and microstate accounting
are reported per configured scheduler, including offline workers where OTP does
so. `system_profile/2` has a separate N>1 delivery bug: sibling emitters still
use a scheduler-local mailbox path when the profiler may live elsewhere. That
BEAM-visible divergence is fix-now work, not a restored deferral.

## References

- `docs/design/beam-observability-surface.md` -- the full surface
  inventory, per-feature decision + OTP citation, oracle strategy, and
  O1-O8 roadmap (this ADR is the core commitment).
- `docs/design/observability-o4-introspection.md` -- the O4 layer-7
  snapshot architecture: the cross-process snapshot mechanism decision
  (async self-serve signal via the R1/R2 inbox), the process_info key
  inventory (local vs snapshot route), the soft_purge bundling call
  (sub-chunk O4d), the O4a-O4e chunked roadmap, and the R-series
  dependency.
- `docs/stewardship/beam-compatibility.md` (observability is additive,
  message shapes are compat surface),
  `docs/stewardship/scope-and-completeness.md` (IN/CONTINGENT/OUT
  classification).
- ADR 0008 (differential testing -- the oracle rule), ADR 0014
  (multi-scheduler -- the per-scheduler `statistics` deferral + lock
  topology), ADR 0005 (per-crate scope docs for the new crates).
- OTP source (OTP 29.0.1, `~/github/erlang/otp/`):
  `erts/emulator/beam/erl_bif_trace.c`, `erl_trace.c`, `erl_db_util.c`
  (match-spec engine), `erl_bif_info.c` (process_info keys);
  `lib/kernel/src/{trace,seq_trace}.erl`. Full line citations in the
  design doc.
