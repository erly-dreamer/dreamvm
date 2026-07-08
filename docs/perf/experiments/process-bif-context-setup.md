# Process BIF context setup

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, PULL tier -- full
record: `docs/perf/runs/zeek-triage-2026-07-02.md`). Adjacent to the measured
~11% `run_one` slot prologue -- the same build-a-Vec-when-nothing-to-drain
family the shipped drain fixes cut. Two INDEPENDENT moves, land separately:
(1) per-scheduler scratch for the ~5 per-slot output Vecs (clear-don't-realloc;
must not leak stale pids/module names across slots); (2) generation-stamped
dispatch-table snapshot cached on the scheduler so a slot skips the
module-registry lock read + Arc clones when no code loaded since the last slot
(environment.rs's "ArcSwap when a benchmark proves it" trigger is now ARMED --
perf works in-sandbox). Frame-pointer attribute BEFORE building, to size each
leg against the prologue.

## Status

The output-Vec scratch leg LANDED in two slices. First, `wakeups` and
`signal_wakeups` moved to per-scheduler scratch. Second, the cold
code-change queues (`loaded_modules` / `deleted_modules`) took the same
shape. A 2026-07-07 live audit found `spawn_requests` was dead context
plumbing: no producer populated it and no drain consumed it after the
spawn path moved to `Process::spawn_intent` plus `drain_spawn_intents`.
That field was deleted rather than given scratch storage. The cached immutable
handle and lazy rare-subsystem context legs are still research candidates.

The generation-stamped snapshot leg landed on 2026-07-08 as part of the
scheduler slot-context pass. Each scheduler now caches the module dispatch
snapshot and `init_args` `Arc`, refreshing only when the corresponding
environment generation changes. The same pass also folded several entry-side
same-pid process reads and added an empty dist-inbox fast path. See
`docs/perf/runs/scheduler-slot-context-cache-2026-07-08.md`.

This doc covers the per-slot cost of constructing `ProcessBifCtx`,
before the interpreter executes the first instruction in the slot.

## Result (wakeups + signal_wakeups reuse, landed)

Moved the `wakeups` and `signal_wakeups` output queues into per-
scheduler scratch (`Scheduler::wakeups_scratch` /
`signal_wakeups_scratch`). Each slot seeds them into `ProcessBifCtx` via
`mem::take` (the field type stays `Vec<Pid>`, unchanged); the
post-dispatch wakeup loops drain them with `.drain(..)` (order-identical
to the prior `for x in vec` consume) and hand the empty, capacity-
preserved buffer back to the scratch field. Mirrors the
`ProcessTable::pending_wakeups` restore pattern; the only difference is
where the persistent capacity parks between slots (a `Scheduler` field
here, since `ProcessBifCtx` owns the Vec for the slot and has no field
to hand back to).

Attribution is via an LD_PRELOAD malloc counter
(`~/dreamvm-test-perf/scripts/sched-wakeup-malloc-slope.sh`): the
per-round-trip malloc slope is deterministic and host-noise-immune,
which matters because a wall-clock A/B of a ~2-malloc/round-trip delta
is noise-bound on a busy host (needs quiet-host A/B). Measured on the
`pingpong` and `gs_pingpong` rigs:

- pingpong: 17.0 -> 15.0 mallocs / round-trip (exactly -2.0; two slots
  per round-trip, each previously allocating a fresh wakeups Vec on its
  first push).
- gs_pingpong: 120 -> 118 mallocs / round-trip (same -2 signal, buried
  in a heavier-dispatch rig).

Wall-clock: directional A/B was neutral-to-slightly-positive on a busy
host (pingpong N=200000, fixed 1.596s +/- 0.074 vs base 1.643s +/- 0.097;
sigma overlaps); needs a quiet-host run to resolve.

Semantics are byte-identical (drain order, loop site, and empty-between-
slots invariant are unchanged); N=1 unchanged; the scratch is per-
scheduler so no cross-scheduler contamination. The change reuses the
existing `ProcessBifCtx` Vec storage without adding fields to the ctx or
restructuring its layout, so it is orthogonal to the v0.8 table +
services split. The full `dreamvm-sched` suite (incl. the fairness /
ordering / migration oracles) stays green.

## Result (loaded_modules + deleted_modules reuse, landed)

Moved the code-change output queues into matching per-scheduler scratch
storage (`Scheduler::loaded_modules_scratch` /
`deleted_modules_scratch`). Each slot seeds the preserved buffers into
`ProcessBifCtx`; after dispatch, the scheduler builds the same reload set,
drains loaded modules into `register_module`, drains deleted
module names into `unregister_module`, and stores the emptied buffers
back on the scheduler.

The behavior contract is unchanged: loads still register before deletes,
a same-slot reload still wins over a delete, and no module name or
module `Arc` survives into the next slot because both vectors are drained
before being restored. This leg is intentionally a cold-path cleanup. The
pingpong malloc slope is not expected to move because these queues are
only populated by code loading and deletion; validation comes from the
`dreamvm-sched` code-loading, on-load, purge, and registry snapshot
tests.

## Current shape

Every scheduler slot builds a fresh `ProcessBifCtx`
(`crates/dreamvm-sched/src/run_loop/mod.rs:806`). That setup currently:

- reads and clones the `init_args` snapshot from `RwLock<Arc<InitArgs>>`
  (`crates/dreamvm-sched/src/run_loop/mod.rs:812`).
- loads scheduler count for `system_info` replies
  (`crates/dreamvm-sched/src/run_loop/mod.rs:818`).
- seeds `wakeups`, `signal_wakeups`, `loaded_modules`, and
  `deleted_modules` from per-scheduler scratch via `mem::take`.
- clones the ETS registry, code server, code path, persistent-term table, and
  other `Arc` handles (`crates/dreamvm-sched/src/run_loop/mod.rs:832`).
- reads the module registry lock to clone the dispatch-table snapshot
  (`crates/dreamvm-sched/src/run_loop/mod.rs:839`).

The environment comments call out that `init_args` is read once per slot and
that `ArcSwap` was avoided until a benchmark proves the read lock matters
(`crates/dreamvm-sched/src/environment.rs:30`). The module registry is also
documented as a per-slot snapshot model
(`crates/dreamvm-sched/src/environment.rs:291`). The context itself carries many
subsystem handles and output queues
(`crates/dreamvm-interp/src/lib.rs:471`).

This is not covered by the dispatch notes. It is setup around dispatch rather
than interpreter dispatch mechanics.

## Candidate experiments

### Slot context attribution

Add disabled-default counters for:

- time spent building `ProcessBifCtx`
- `init_args` read-lock count and time
- module-registry read-lock count and time
- `Arc` clones by subsystem handle
- empty vector allocation count and capacity
- number of slots that actually call ETS, code, port, persistent-term, or
  higher-order BIF machinery
- number of slots that produce non-empty wakeup, signal-wakeup, spawn,
  loaded-module, or deleted-module queues

Expected upside: high for attribution. This tells us whether slot context setup
is invisible noise or a broad tax on short slots.

Risk: low if counters are gated and sampled.

### Per-scheduler slot scratch

Landed for the four live output queues:

- `wakeups`
- `signal_wakeups`
- `loaded_modules`
- `deleted_modules`

Any future `ProcessBifCtx` output queue should follow the same ownership shape:
hand temporary ownership to the dispatcher, drain at the existing scheduler
site, then return the capacity to scheduler scratch. Reusing capacity must not
preserve stale pids, module names, or module handles across slots.

### Cached environment handles

Cache immutable or rarely changing handles directly on the scheduler:

- ETS registry
- code server
- code path
- persistent-term table
- higher-order BIF table references
- scheduler count and scheduler id

The first version can still clone `Arc`s into the context, but avoid walking
through `self.env` and repeating unrelated setup work. Later versions can split
the context so more fields are borrowed from scheduler-owned state.

Expected upside: low per slot, medium if slot count dominates a workload.

Risk: low to medium. The danger is accidentally caching something that is meant
to be VM-local, scheduler-local, or generation-sensitive.

### Generation-stamped snapshots

Avoid per-slot lock reads for snapshots that rarely change:

- give module dispatch snapshots a generation number
- cache the last seen dispatch-table `Arc` on the scheduler
- refresh only when the generation changes
- give `init_args` the same shape, or move it to `ArcSwap` if a dependency is
  acceptable

Expected upside: medium on dispatch-heavy workloads with no code loading.

Risk: medium. Code loading, purge, and `init:get_argument/*` readback must see
the same slot snapshot semantics as today.

### Lazy rare-subsystem context

Split the context into:

- a small hot context needed by ordinary dispatch and process BIFs
- a rare extension loaded only when an intercepted module needs ETS, code,
  ports, persistent term, SSL higher-order helpers, or init args

Expected upside: medium if most slots never touch the rare fields.

Risk: medium to high. The current flat struct makes all capabilities visible to
the interpreter. A split context needs a clean failure mode for unit-test
callers and off-slot entrypoints.

## Fastest maintainable track

Start safe:

- add slot-setup counters
- preserve vector capacity with scheduler scratch
- cache obviously immutable handles
- add generation counters to module and init-arg snapshots
- split only fields with clear low-use attribution

## Fastest-period track

Only after attribution:

- `arc-swap` for read-mostly snapshots
- compact `SlotBifCtx` plus lazy extension object
- newer-Rust APIs for cheaper once-initialized state behind a compatibility gate
- target-specific TLS or pointer tricks only if the slot-current experiment
  proves TLS setup is also dominant

No unsafe is obviously needed for the first useful versions.

## Attribution plan

Bench:

- fib and sieve for dispatch-heavy short slots
- gen_server ping loops
- send-heavy local messaging
- ETS-free application-shaped request paths
- ETS-heavy and code-loading paths to prove rare fields stay correct
- short-slot workloads with different reduction budgets

Success criteria:

- slot context setup is measurable as a percentage of slot time
- vector allocation count falls without stale queue bugs
- module and init snapshots stop taking locks on unchanged generations
- code loading, purge, ETS, ports, persistent term, and init argument tests stay
  unchanged
- wall-clock improves on short-slot workloads without regressing long slots

## Notes

This sits next to [[experiments/module-registry-snapshots]] and
[[experiments/runtime-microstructure]], but the lever is broader. Those notes
cover module publication or scheduler microstructure. This note covers the cost
paid at every slot boundary just to assemble the interpreter's capability
surface.
