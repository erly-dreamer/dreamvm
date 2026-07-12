# DREAM plan

The rolling plan: *Now* plus the immediately-next item. Past items
are pruned; the doc stays small because the loop reads it every
session.

The **durable queue** -- decided-but-not-yet-done work behind *Now*
-- lives in `backlog.md`, not here. **Per-crate engineering detail**
lives in each crate's `docs/crates/<name>.md`. This doc carries
neither; it names the current work-unit and points at the others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem,
not a reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the milestone.
- *Last completed* is **capped at one item** and overwritten on
  each chunk completion -- not appended to. The git log is the
  canonical history.
- A "chunk" is the DoD-reaching unit, not the commit.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty section after a commit means the loop was not
  followed.
- Queued work behind *Now* goes to `backlog.md`. *Open questions*
  is for genuinely-undecided items only.

## Where DREAM is

**v0.6 shipped** (v0.6.0 tagged 2026-06-30, internal milestone gate). Full OTP
parity (no known incompatibilities), multi-node Phoenix LiveView with cross-node
presence (`just acceptance` 23/23), empty BEAM-shaped parity backlog. Perf was a
REPORT, not a gate.

**v0.7 shipped** (v0.7.0 tagged 2026-07-11, internal milestone gate): the
performance + native-code release. The ADR-0023-amended ship gate (1.5x-class +
the named-residual exception list) is met -- six of nine wall rows faster than C
BEAM, jemalloc default (ADR 0028), the SHIP-LIST parity items closed,
`bif-gap-sweep` at zero functional gaps. Cut record:
`docs/perf/runs/v0.7-cut-2026-07-11.md`.

**v0.8 is the current target: Rust<->BEAM interop + the test-suite / fuzzing
work.** The parity-or-better PERFORMANCE completion continues v0.8-parallel /
v0.9 (the named residuals, each owned by a landed design on the backlog's
hard-problem shelf). The perf program lab notebook is `docs/perf/`; the forward
backlog is `docs/process/backlog.md`. 1.0 follows the v0.6 production soak per
ADR 0007. See `docs/design/02-roadmap.md` for the milestone arc.

## Now

**v0.8 interop: Phases A-F all landed and pushed** (2026-07-12; sweep
10159/10159, gate + layers clean). The ordered buildout is
`docs/rust-interop/10-increments.md`; the live defect/gap register is
`docs/rust-interop/known-issues.md` (READ IT before picking up interop
work -- it is the source of truth for what is broken and what is merely
unbuilt).

What the last batch established, beyond the increments themselves: the
interop program has been an unusually productive BUG-FINDING exercise,
because building the demos forced code paths the unit suite never
reached. Six real VM defects surfaced and five are fixed:

- `erlang:hibernate/{0,3}` did not shrink the heap AND wedged on a
  queued message. OTP 29's `gen_server:loop_hibernate` calls
  `erlang:hibernate/0`, so **every idle `{noreply, State, hibernate}`
  server, every Phoenix channel, every idle LiveView held its full
  working set forever.** FIXED, with a self-asserting fixture verified
  against real OTP.
- Every native process leaked its BEAM heap without bound (5000 messages
  consumed, mailbox empty, 200k cells retained). FIXED with OTP's own
  answer: `message_queue_data = off_heap` forced at spawn.
- `erlang:prepare_loading` returned a TUPLE where OTP declares
  `-opaque prepared_code() :: reference()`, so `erlang:load_module/2`
  (which is OTP bytecode guarding `is_reference(Prep)`) raised
  `case_clause` where C BEAM returns `{module, Mod}`. FIXED.
- The fiber thread-pin: ADR 0033's `unsafe impl Send` was justified by
  the R5 pin, but R5 gives SCHEDULER-affinity and soundness needs
  THREAD-affinity -- and the dist-less daemon moves the whole
  `Scheduler` onto a fresh OS thread after boot. FIXED (deferred first
  poll) + ADR 0033 amended. Hardening the guard from `debug_assert!` to
  `assert!` immediately caught THREE more hosts with the same relocation
  shape.
- An A5 deadline inside a `proc_lib` gen_server raises `badarg` instead
  of `timeout` -- the process resumes at the WRONG IP. **NOT fixed**;
  diagnosed and filed, with an `#[ignore]`d regression test asserting
  the correct behaviour. This is the top open VM defect.

## Next

1. **The A5-deadline / wrong-IP defect** (known-issues, bugs section).
   A regression test is committed and `#[ignore]`d: un-ignore it and
   work the fix. The lane's diagnosis points at `resume_after_timeout`
   being called on EVERY wakeup in the drain, overwriting `task.interp.ip`.
2. **Acceptance element 4a**, blocked on a missing mechanism, not a bug:
   a Home-1 `TypedGenServer` callback cannot obtain a `Node`. The unblock
   is designed (`init_with_node`, splitting `spawn_gen_server`); the one
   real decision inside it -- blocking inside the C1 drive task -- wants
   an explicit adjudication rather than a drive-by commit.
3. **The `:elixir` application boot gap.** DREAM runs Elixir's evaluator
   fine but cannot `defmodule`, because no profile boots an application
   controller. A boot-PROFILE gap, not a capability gap. "An embedded
   DREAM that cannot start OTP applications" is a surprise, and NO
   SURPRISES is the bar.

Everything else forward-looking is in `backlog.md` and
`known-issues.md`. Do not re-derive it here.
## Remaining / next (forward-looking)

The forward queue behind *Now* is `backlog.md` (the v0.7-and-beyond queue)
plus `docs/perf/investigate-later.md` (unmeasured perf levers). The
v0.7 differential-tail worklist below is the parallel-fan-out INDEX into
backlog anchors; it fills sessions the NIF track cannot parallelize into.

(The v0.7 forward queue is `backlog.md` `# v0.7`; the ranked parity-tail
worklist that used to live here is retired -- everything landed, stale-retired,
or ADR-decided.)

## Last completed

**v0.8 interop Phases A-F, landed and pushed (2026-07-12).** The four
closing lanes: the fiber thread-pin soundness fix (+ acceptance element 8
green against a DEBUG daemon), the test-ergonomics ladder, acceptance
elements 4b/5/6, and Phase F (hibernation semantics + memory budgets).
Plus `Node::compile_and_load` and `DreamConfig::erl_libs`, which together
make the embedding story real: an embedded DREAM could previously reach NO
BEAM module at all.

The rung that reshaped the ladder: **DREAM hosts the OTP compiler
in-memory.** `erl_scan` -> `erl_parse` -> `compile:forms/2` -> load, all
executing INSIDE DREAM -- no `erlc` subprocess, no tempfiles, no toolchain.
Verified, not assumed: the in-VM image is BYTE-FOR-BYTE identical to C
BEAM's from the same entry point. This collapsed rungs 1-3 and DECLINED
rung 2 (proc-macros) outright: a proc-macro cannot boot DREAM, so with the
runtime rung in place it buys only compile-time syntax errors while making
the BEAM toolchain a build dependency.

THE LAW that comes with it, and it matters: bytes compiled BY DREAM are
NOT an independent reference. The ADR 0008 differential oracle and the
real-`.beam` fixture spine keep using the pinned `erlc`; a DREAM bug must
not be able to land on both sides of the comparison and cancel out. (En
route: `erlc` is not even a valid BYTE-comparable reference -- it compiles
a file through `epp`, so its image carries chunks `compile:forms/2` never
produces. The honest reference is OTP running the same entry point, which
is the ADR 0008 shape anyway.)

## Scope decisions (v0.5 -> v0.6 carry-forward)

- **OTP-AC is the boot driver** (ADR 0012). The Rust-AC was
  retired from main; preserved on `rust-ac` branch. Revival
  requires a fresh ADR with a real trigger.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host`
  + `erly-io-lib`.
- **Acceptance harness extends to v0.6**: from "Phoenix boots"
  to "Phoenix runs production-grade under load" -- concurrent
  sessions, cross-node Presence churn, rolling reload mid-traffic,
  partition+heal, BEAM-developer first-day flow.

## Known landmines

Surface when a chunk reaches them. Detail in `backlog.md`.
(Dispatch/worktree landmines live in `orchestration.md`.)

- **Bit-syntax non-ASCII correctness sweep.** The `Inspect.Reference`
  non-ASCII codepath + `json:decode` non-ASCII still want a bit-syntax
  correctness sweep against the `Repr::BitBinary` interpreter (probed
  clean in isolation; see backlog).
- **C4 collector flag-day is the `Term`-rep exclusion window.** No other
  `Term`-touching chunk may run concurrent with the C4 cons-variant
  ownership flip (the RAII-cons -> GC-owned young-heap flag-day). The
  remaining Term-rep work (N4 bignum/float guard, native-record)
  serializes around it (ADR 0013 / the N3 playbook).
- **Phase 1b pty test race.** One path hangs on the dev-container pty's
  master-to-slave forwarding limit. `#[ignore]`'d; un-ignore once the
  substrate change is confirmed sound under the multi_thread runtime.
- **`Inspect.Reference` non-ASCII node-name residual.** The production
  `ref_to_list` divergence is fixed (numeric channel_no); the remaining
  low-priority residual is non-ASCII node names hitting ArgumentError via
  Elixir's `IO.iodata_to_binary`.
- **CLI panic on user-supplied input** -- UX failure; partially
  addressed (too-long app name now returns usage error).

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section. Resolved questions are removed -- the
decision's durable home is its ADR + the design / scope doc, not a
"DECIDED" record left in place here.

(None open. The recent narrow-`Term`, JIT-Tier-2, NodeSubstrate-seam,
multi-scheduler, and observability decisions are settled in ADRs
0013-0017 and the design docs they cite.)

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
