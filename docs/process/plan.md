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

**v0.7 is the current target: the performance + native-code release.** The goal
is parity-or-better (ADR 0023, dropping the 1.5x ceiling). The program -- goal,
meter, experiment lab notebook, deeper-investigation queue -- lives in
`docs/perf/`; the forward backlog is in `docs/process/backlog.md` (now the
v0.7-and-beyond queue). 1.0 follows v0.6 after the API soak per ADR 0007. See
`docs/design/02-roadmap.md` for the milestone arc.

## Now

**v0.7 perf campaign, next-wave batch (2026-07-07).** Continue the
performance-parity program from the four landed perf waves. Behavioral parity
is verified closed; the remaining v0.7 half is still performance parity under
ADR 0023's parity-or-better bar. The measured gap remains structural
(interpreter dispatch plus Cranelift native-path breadth vs BeamAsm), so this
batch maximizes measured progress while preserving BEAM-observable behavior.

Candidate lanes are crate-disjoint and measure-first:

- `dreamvm-jit-cranelift`: broaden Tier-2 lattice eligibility so base-case
  exits do not make recursive-case accumulator loops inert.
- `dreamvm-interp` / `dreamvm-bif-erlang`: narrow `call_ext` dispatch overhead
  where the existing static BIF hint still falls through costly intercept or
  process-BIF lookup work.
- `dreamvm-bif-lists`: borrow-stream `lists:delete/2` and investigate the
  harder `lists:subtract/2` first-occurrence removal shape.
- `dreamvm-process`: reduce `Process::new` spawn cost via heap capacity /
  collection initialization work, gated by the spawn-footprint meters.

Definition of done:

- Each lane reads its scope docs, performs the v0.8 interop conflict-check,
  profiles or benchmarks before changing, and either commits a scoped win with
  local gates green or reports why the lever should be dropped.
- Non-trivial code changes receive a fresh-eyes review before integration.
- The batch integrates linearly into main, `just preflight` passes on the
  integrated result, and the quiet-window comparative A/B is recorded under
  `docs/perf/runs/`.
- Landed queue entries are deleted or rewritten as remaining follow-ons, scope
  docs and experiment docs are current, and found-but-not-fixed observations
  are routed before the plan returns to a clean pickup point.

---

**v0.6 keystone history** (C4 copying collector, Chain-A `file_server_2`
boot, the R1-R7 release-handling series) is durable in the design docs:
`docs/design/c4-copying-collector.md` (S0-S5 + C2-C15),
`docs/design/release-handling-and-dist-applications.md` (R-series), and the
probe/test files they cite. Pruned from this doc per the update protocol
(2026-07-03); git history carries the full arc.


## Remaining / next (forward-looking)

The forward queue behind *Now* is `backlog.md` (the v0.7-and-beyond queue)
plus `docs/perf/investigate-later.md` (unmeasured perf levers). The
v0.7 differential-tail worklist below is the parallel-fan-out INDEX into
backlog anchors; it fills sessions the NIF track cannot parallelize into.

(The v0.7 forward queue is `backlog.md` `# v0.7`; the ranked parity-tail
worklist that used to live here is retired -- everything landed, stale-retired,
or ADR-decided.)

## Last completed

**v0.7 perf campaign -- four waves of parallel perf levers (2026-07-06).** Drove
the performance-parity half forward via a PM-orchestrated parallel-subagent
cadence (crate-disjoint lanes per wave, fresh-eyes review where non-trivial,
A/B-verified in the quiet inter-batch windows). Headline: the **JIT recursion
arc CONVERGED** -- every unbounded JIT shape (self-tail, mutual, cross-module
CallExt, tail cycles) now has a yield-safe native lowering, plus the Tier-2
cross-op unboxed lattice (~17x JIT-vs-interp on a lattice-active loop). The
`tailchain` ledger row moved 50.99 -> 26.80 (the native tail-cycle lowering),
`gen_server` 8.65 -> 5.44, `ring` 34.27 -> 30.87; every measured row a win or
neutral vs the session-start baseline. Other landed levers: ETS
`read_concurrency` (hash + ordered_set sharding), `lists` + `maps` borrow-
streamed iteration, Process struct rare-state hoist (1688 -> 880 B, -48%
cumulative across two waves), SpawnDefaults lock-free, ProcessBifCtx wakeup-Vec
reuse, `call_ext` MFA interning, live-pid set sharding. A fresh-eyes review
caught + closed a silent i64 Add/Sub overflow in the JIT lattice (the prior
tests were inert -- exercising the slab path, not the lattice) -- the discipline
working as intended. Behavioral side: the `re` exotic-PCRE2 + newline residues
were found ALREADY CLOSED (c-pcre2 shipped) -- ADR 0027 formalizes, stale
backlog entries deleted. The absolute ratios are still far from the 1.5x bar on
compute-heavy rows (the structural JIT-shim-per-op + dispatch cliff remain); a
truly-quiet re-measure for `status.md` is owed (host has unavoidable background
load). Campaign status + open next-wave candidates in `investigate-later.md`
"v0.7 perf campaign -- status"; the W1+W2 A/B in `runs/wave12-ab-2026-07-06.md`.
Forward: more JIT Tier-2 breadth, the remaining per-lever follow-ons, the
non-perf OTP-parity residuals (debugger substrate, custom-epmd creation).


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
