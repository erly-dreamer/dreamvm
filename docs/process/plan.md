# DREAM plan

The rolling-resolution plan. Forward-looking. Detail decreases with
distance from *Now*.

See `loop.md` for how to update this file. Per ADR 0005, per-crate
detail lives in `docs/crates/<name>.md`; this doc names work units
and points at the canonical detail rather than duplicating it.

## Update protocol

- *Now* holds the in-progress chunk plus its DoD. One chunk at a
  time per loop.md's single-stream rule.
- *Last completed* is capped at one item and overwritten on each
  chunk completion. Git log is the canonical history.
- A chunk is the DoD-reaching unit (the cohesive buildout commit
  per loop.md), not the commit count.
- *Recent discoveries* gets distilled and emptied at each loop
  step.
- *Eventually* points at the roadmap; do not duplicate the
  roadmap here.

## Now

**C5: smoke-test discipline pass (2 personas)**, then C6 release-
readiness walks, then C7 tag v0.2.0. The v0.2 substrate is shipped
(A1-A6 + B1/B2/B3a-c + C2/C3/C4 + C1's substrate). The headline
demonstration ships as the v0.1 factorial via the new scheduled
path -- factorial(20) -> 2432902008176640000 through `dreamvm-cli
run factorial.beam factorial:fact/1 20` exercises the loaded ->
spawn-via-Scheduler -> Dispatcher::run -> entry-exit path and
prints the correct integer. The originally-planned ring.beam
headline runs but returns a Pid instead of the count -- a focused
interp/ir-lowering debug item now tracked as v0.3 first chunk
(`v0.3 D1`).

## Last completed

**C1: dreamvm + dreamvm-cli scheduled integration** (2026-05-26).
Spawn-intent handoff (SpawnIntent on Process; Scheduler::
drain_spawn_intents creates Tasks); RunResult::Waiting +
WaitingForMessage handling; scheduler wakeup on message arrival;
run_entry result-capture; CLI routes through Vm::run_scheduled
for both single-process (factorial) and multi-process (ring)
modules. ring.erl + ring.beam fixture committed; ring.beam runs
but doesn't yet produce the right value (deferred to v0.3 D1).
v0.1 factorial headline still ships correctly via the v0.2
scheduled path -- substrate verified end-to-end.

## Up next

- **C5**: smoke-test discipline pass (2 personas) -- day-1 v0.3
  OTP-behaviour implementor + GC-stress evaluator. Reads the v0.2
  substrate; reports READY / AMBIGUOUS / BLOCKED per area.
- **C6**: release-readiness walks per ADR 0005 -- per-crate 7-item
  checklist; flip `Status: ready` where the walk clears; update
  the at-a-glance table in `docs/design/02-roadmap.md`. dreamvm
  + dreamvm-cli keep an explicit "ring.beam end-to-end correctness
  deferred to v0.3 D1" note in their Deferred sections.
- **C7**: tag `v0.2.0` -- workspace version bump, CHANGELOG entry
  (substrate complete + factorial headline + ring.beam deferred),
  README refresh, reflection + memory capture, tag.

## Soon

**v0.3 D1 (debug-first chunk)**: ring.beam end-to-end. The C1
substrate runs the bytecode; the entry process appears to return
the wrong register at function exit (or the receive never matches,
surfacing the Pid as the "result"). Needs a focused interp /
ir-lowering debug pass with a smaller reproduction case before
attempting the full ring. Could be one of:
- Function-exit register convention: `return` doesn't always pull
  from X[0]; case-of-K branches may leave the result in a
  different X register.
- receive-block dispatch: `WaitingForMessage` may resume in a way
  that bypasses the receive's pattern-match arm bodies.
- spawn-intent ordering: entry process may return before its
  spawned workers have a chance to enqueue + run, so the receive
  sees no messages and returns the pre-receive Pid value.

After D1: erly-concurrency Wave 2 (`erly-erldist-tokio`,
`erly-rpc-tokio`, `erly-epmd-tokio`) gates the rest of v0.3 per
the bootstrap doc's "Working on erly directly" pattern. If those
waves haven't landed when v0.3 starts, the agent picks up the
erly side themselves.

## Eventually

See `docs/design/02-roadmap.md` for the v0.2-v0.5 milestone arc.
v0.3 begins distribution + OTP behaviours. v0.4 lands the
Cranelift JIT. v0.5 ships the Phoenix LiveView clustered
acceptance test.

## Recent discoveries

- **ring.beam runs but returns wrong value** (C1). Substrate
  exercises end-to-end; the entry process returns a Pid where it
  should return an integer hop count. Same for N=1 K=0 (case-of-K
  match-zero arm). Tracked as v0.3 D1. Suspected: function-exit
  register convention with case + receive + post-spawn-sequence.

- xtask polish items deferred from A2 review (READY verdict;
  non-blocking):
  - Entry-fn naming inconsistency (`cmd_gen_fixtures` vs
    `gen_*_oracle`).
  - Cross-borrow of toolchain helpers (fixtures.rs -> oracle/mod.rs);
    cleaner: peer `toolchain.rs`.
  - `gen-interp-oracle` `fixtures_dir.exists()` is dead.
  - `oracle/bif.rs` + `oracle/interp.rs` near-duplicates; shared
    helper would collapse them.

- A5 review surfaced (deferred to C6 walk):
  - `Resource::with_value` recovers from poisoned Mutex and returns
    `Ok` while `is_closed()` returns `true`; asymmetric.
  - Re-entrant deadlock potential in `with_value`.
  - Three deferred entries in `dreamvm-resources` scope doc lean on
    disallowed "no consumer yet" framing per ADR 0005.

- A6 review (carried as Open questions in `dreamvm-gc` scope doc):
  - `F_NEED_FULLSWEEP` parity gap.
  - Old-gen pre-allocation cost at 100k processes.
  - `gc_major_inner` returns `Duration::ZERO` (cosmetic footgun).

- B1 partial-multi-monitor tracking (Open question in
  `dreamvm-process`): second monitor on same target leaves stale
  `monitors_out` entry. Fully fixed when signal queue lands at v0.3+.

- B3a/B3b/B3c open questions in `dreamvm-bif-macro` + `dreamvm-bif-
  traits` + `dreamvm-bif-erlang` scope docs:
  - Per-wrapper OnceLock allocates N copies of "rust_panic" atom
    (v0.5 trust-model review).
  - `#[bif(wants_process = true)]` macro extension for v0.3 when
    multi-threaded scheduler decides ProcessTable-access shape
    (Arc<Mutex<>> vs RefCell vs sharded). Until then, the 3 v0.2
    process BIFs (spawn/3, send/2, self/0) are hand-written in
    `ProcessBifTable` per the v0.2 partial-ADR-0003 exception.

- B2 v0.2 known divergences (in `dreamvm-sched` scope doc):
  - Strict priority drain (Max -> High -> Normal -> Low) without
    BEAM's 1:8 schedule_count ratio. Starves Normal under sustained
    High pressure. Fix needs per-process schedule_count counter,
    bundled with v0.3 multi-scheduler work.

## Open questions

- **erly-concurrency Wave 2 landing date.** DREAM v0.3 cannot
  start until `erly-erldist-tokio`, `erly-rpc-tokio`,
  `erly-epmd-tokio` ship at erly. v0.2 is insulated; confirm
  timing before v0.3 work begins. Per the bootstrap doc's
  "Working on erly directly" section, if those waves haven't
  landed when v0.3 starts, the agent picks up the erly side
  themselves.

- **ring.beam end-to-end correctness** (v0.3 D1). Tracked above
  in *Soon*.
