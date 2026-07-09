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

**v0.7 perf campaign, next pickup (2026-07-09).** Continue the
performance-parity program from the completed next-wave batch. Behavioral
parity is verified closed; the remaining v0.7 half is still performance parity
under ADR 0023's parity-or-better bar. The measured gap remains structural:
interpreter dispatch plus Cranelift native-path breadth vs BeamAsm.

Current lane: close the remaining perf FAIL rows with profile-backed changes,
using focused wall time plus hardware counters before trusting status-sized
rows. The latest full status rerun after the scheduler continuation predicate
gate pass has `sieve`, `factorial`, `fib`, `tailchain`, `callext`, and
`callext_bif` inside the bar, with `ring`, `gen_server`, and `mutual` still
failing. The status-sized `ring` and `gen_server` rows remain
startup-subtraction sensitive; focused counters are the better A/B signal for
process-row changes.

Post-change profiles split the remaining misses by shape:

- `ring`: scheduler continuation first, then receive/send mailbox work
  (`op_loop_rec`, `op_send`, `op_wait`, `op_remove_message`) plus required
  boxed tuple send-copy cost.
- `gen_server`: dispatch plus term clone/drop and tuple/data ops; monitor and
  demonitor are no longer a single obvious map-churn target.
- `sieve`: whole native list-filter helper landed and moved the row to PASS.
- `mutual`: generated fused body first and scheduler continuation second. Do
  not pick another generated-body ABI experiment without a hot-offset proof.

Current pickup (2026-07-09, ideal-codegen study committed): the structural
pass is grounded in `docs/perf/ideal/` -- per-scenario actual-vs-ideal codegen
budgets from fresh DREAM dumps, OTP `+JDdump` dumps, and pinned counters.
Fresh anchor: fib is at 0.86x cycles vs OTP (FASTER; +6% instructions, IPC
4.2 vs 3.4); mutual at 1.18x cycles (+28% instructions, decomposed into named
codegen fat in `ideal/recursion-rows.md`); the scheduler slot seam (`run_one`
15-21% of every profile) plus the process rows are the center of gravity.
Committed lanes: L1 recursion-body codegen fat (in-place cont frame update,
capacity-check hoist via the burst bound, aggregated reduction charge), P1
CurrentProcessSlot substrate (the 2026-07-09 handoff's Recommendation 2,
behavior-neutral), R1 yield-state buffer pooling; then R2 same-process fast
resume (the fairness-honest default-on version of DREAM_JIT_FAST_RESUME) and
W classified wake hints (Recommendation 3) after P1/R1 integrate. The
native-stack fork (OTP's rsp-into-process-stack model) is DEFERRED with the
justification recorded in `ideal/recursion-rows.md`; re-evaluate only if L1
plus seam work leave mutual failing. Reduction-model verdicts (no monomorphic
re-weighting; spend the dividend on the yield path) are in
`ideal/reduction-model.md`. Macro-workload sampling (mix compile, concurrency
batteries, acceptance wall) rides each seam-lane integration per
`ideal/process-rows.md`.

Do not re-pick receive-candidate ownership as an isolated patch. It was
correctness-clean but regressed `ring` and `gen_server` counters. The same
batch rejected borrowed local-pid send, a scheduler VM ambient split, an alias
active fast check, and a zero/one same-label `select_val` fold. The common
lesson is that a local process-row tweak can reduce one visible symbol while
adding enough branch, layout, or ownership work to lose runtime. If the
process-op context design is not ready, perform generated-code hot-offset
inspection for `mutual` or a focused scheduler-seam pass for `ring`.

Do not re-pull raw tail `fcalls` threading, branch-table continuation dispatch,
cached-miss `CallExt` probes, receive markers, standalone list/rem admission,
immediate GC-root filtering, the rejected local-send-key fast lane,
receive-candidate ownership, borrowed local-pid send, alias active fast checks,
the scheduler VM ambient split, or typed continuation byte-offset length unless
a fresh profile explains the earlier negative or neutral A/B.

Recently closed perf lanes that should not be re-picked: large dense
small-integer `select_val` indexing, scheduler code-change Vec reuse,
binary-match u64 reader reuse, atom-name compares without BIF-local cache locks,
ETS table object counts for `info(size)`, the scheduler ambient slot-state
batch, the scheduler slot no-work gates, the scheduler running-slot state pass,
the JIT recursion-mode segment lattice, JIT exact small-integer branch/select
lowering, JIT lower-bound subtract overflow cleanup, the
`cranelift_jit::backend` release-log suppression, the
static `erlang:++/2` call_ext early BIF path, the direct static append dispatch path, the combined
call-profile gate, the direct append single-walk cost path, the direct
`CallExt` append opcode path, the nil-RHS append fast lane, local hot-guard
dispatch, the hot continue return-channel split, the append local-state split,
the JIT static append `CallExt` lowering, the JIT fixnum store drop skip, and
the JIT inline fixnum store, the ring pending-scan scheduler drain fix, the
scheduler continuation timing gate pass, the scheduler continuation cache gate
pass, the scheduler post-dispatch slot join pass, process-BIF call-site hints
with HO dispatch gates, the internal FxHash plus borrowed process-BIF args
pass, the static export call-site cache pass, current-process receive/send
plumbing, resident local monitor/demonitor disjoint access, standalone JIT
list/rem admission, native sieve list-filter helper admission, and standalone
receive markers.

Avoid re-pulling the `call_ext` borrowed-key / cached-miss fastpath until its
static-BIF regression is root-caused. The allocation target remains valid, but
the 2026-07-07 attempt was reverted after `callext_bif` A/B.

Definition of done for the next lane:

- Measure before changing, preferably with both the focused Criterion row and a
  release-binary interleaved A/B when the row can affect `perf-throughput`.
- Keep the change self-contained, fresh-eyes-review non-trivial code, and run
  the relevant focused tests before integration.
- Update the matching experiment / scope docs and route found-but-not-fixed
  items before moving another candidate into *Now*.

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

**Runtime-BIF dispatch guard (2026-07-08).** Ordinary process-BIF call sites
now skip `try_intercept_runtime_bif` argument cloning unless the MFA is one of
the runtime-state `erlang` or `erts_internal` intercepts. Focused
`gen_server` moved by wall time and counters, and the fresh profile no longer
shows the runtime-probe Vec construction rows. A trace pending-flag follow-up
was rejected after it eroded the cleaner gen-server signal. The full status
rerun is correctness-clean but noisy on the tiny startup-subtracted rows; use
focused counters for this change.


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
