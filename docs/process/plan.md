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

**v0.8 EXECUTION, Phase A (substrate closes).** The ordered buildout
is `docs/rust-interop/10-increments.md`; substrate-delta specs are
`docs/design/native-boundary-substrate.md` Part 3. **Wave 1 INTEGRATED
on main (2026-07-11): A0, A2 (+ADR 0030, per-class deviation-note
correction, wake_for_signal TrapWaiting arm), A3, A4 (+per-pass cap
review fix), A6, A7 -- all reviewed, all increment-id commits.** Plus
orchestrator fixups: system_info(allocator) atom -> dreamvm; C1/C3
breadcrumbs in 10-increments (A6 owner==self mapping; channel-alias
timeout-unregister obligation; bounded-lane idle-wake Notify); fixture
hygiene (gen-fixtures --force; 4 stale pre-fingerprint beams
regenerated, consumer suites green). **PHASE A CLOSED (2026-07-11 evening). A0-A7 all landed, reviewed,
pushed.** A5 (AwaitMailbox, ADR 0031) landed as state-on-Process
(mailbox_await + slot-entry resolution; the Trap(future) sketch was
corrected in substrate 3.2 -- Send futures cannot borrow the Inbox);
kill-storm gate green; the trap_exit-survivor semantics are
BEAM-faithful selective receive (unmatched converted EXIT stays
queued -- an await IS a receive boundary, resolving the A2-review
landmine's A5 half). **Phase B: B4 + B5 + B6 also landed** (perf-gate
net; test facade minus the adjudicated virtual-clock/persistent-VM
deferrals; term services minus the adjudicated iovec/improper-list
carve-outs -- every carve-out recorded in 10-increments/02/07/
open-questions, nothing silently dropped). The full-sweep red was
root-caused (NOT VM code): code_reload_diff's 40s internal subprocess
cap under 30+ parallel differential siblings; caps right-sized +
scoped nextest override, verified under the reproducing conditions.

**CONCURRENCY CAP (Daniel): max 2 subagent lanes** until quota
pressure eases.

NEXT: **B1+B3 (TermRef/Decode/DecodeRef + typestate Env -- the
borrow-law core) IN THE ORCHESTRATOR LOOP** per the model routing
(seeds: spikes/type-skeleton ui-tests promoted verbatim,
spikes/macro-grammar derives + six frozen rules; B4's PG gates stand
under it). Then B2 (+ the improper-list hand-off) gated on B1.
Phase C after; C3 carries the persistent-headless-boot seam + the
facade assertion cluster (B5 adjudication).

**Model routing (session orchestrator = fable).** Ceiling-or-horizon
items stay in the orchestrator loop or go to fable subagents:
A5 AwaitMailbox (wake-gate hybrid + save_ptr-undisturbed scan +
kill-storm gate), A2 dirty-cancel OTP-source semantics judgment,
B1 borrow-law core + B3 typestate-Env integration (folding the frozen
tribunal encoding into the real 4-param Env), D3's unsafe core +
the !Send-coroutine-vs-Send-slot decision, C1's supervisor-semantics
verification (significant/auto_shutdown), E5 acceptance assembly
(long-horizon integration). Everything else routes to opus subagents
(A0/A3/A4/A6/A7, B2/B4/B5/B6, C2-C7 bulk, D1/D2, E1-E4/E6/E7/E3b,
F1/F2), with orchestrator review at integration for public-surface
commitments. Sonnet for the purely mechanical (A0 rename class).

**Compaction/session-survival protocol (standing, for all of v0.8
execution).** Execution state never lives only in conversation:
(1) this *Now* section names the in-flight increments + next wave,
updated at every increment boundary; (2) each increment lands as
gate-clean commit(s) whose message names the increment id, so git
log alone reconstructs position; (3) the v0.8 READ-FIRST memory
entry is updated at phase boundaries; (4) subagent briefs are
persisted to files before dispatch, never prompt-only.

v0.7.0 cut record: `docs/perf/runs/v0.7-cut-2026-07-11.md`. The
delegable v0.8-parallel PERF queue (does NOT need fable): #75 Gate-2
A0, #69 bs-inline, #77 Box-Process, #66 socket single-build -- all
audited UNTOUCHED 2026-07-11; designs on the backlog's design shelf.

OPERATIONAL RULES (hard-won 2026-07-11): target dirs NEVER on tmpfs (hard
guards in both repos); prune idle slot targets before dispatching
worktree lanes; RUSTUP_TOOLCHAIN=1.94.0 in shells whose env predates
the mise pin; tool-parented validation only (a host agent kills
detached processes); counters are the determination under load;
partitioned sweep + isolated re-runs is the flake protocol; nudge
idle-without-report lanes ONCE; clear the cherry-pick sequencer state
after manual conflict recovery (git cherry-pick --quit).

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

2026-07-09 batch rejects (evidence in `docs/perf/runs/`): yield-state
BUFFER pooling (the drop row is the sites `Arc<[NativeRecursionSite]>`,
not Vec traffic -- R1b is the surviving shape), SSA reduction charging
for GENERIC bodies (the charge is already one fused RMW and shims
mutate `frame.fcalls` in memory across every call; callext ceiling
<1%), fused-body reduction-charge consolidation (already fused into
the budget-threading register moves), continuation-dispatch frequency
reordering (fib's ids are 50/50; the select-fold anti-pattern), and
growth-push capacity-check removal (dead in production but only
removable by weakening overflow safety). Packed continuation words
remain rejected from 2026-07-08.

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

2026-07-10 gen_server-machinery reject: FxHash on the ErlRef-keyed
monitor/alias/timer runtime tables is INSTRUCTION-NEUTRAL (SipHash
vanishes from the cycles profile but hashbrown probe/Eq dominates ins
identically; the cycles "regression" was box noise -- ins is the
verdict). Do not re-try the hashing angle; the row is term-model
bound (~18.3% clone/drop -> #59/#40/#58) + dispatch (~18.7%, ADR
0018). `genserver-machinery-2026-07-11.md` has the full fresh
attribution; timer-tombstone and tokio-frame suspects closed there.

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

**The v0.8 interop design program, CLOSED and ratified (2026-07-11,
same day as the v0.7 cut).** `docs/rust-interop/` (17 docs) + ADR
0029 + `docs/why-dream.md`. Full re-derivation: ground-truth
verification against the shipped tree, adversarial review of every
major commitment (5 review lanes), five empirical spike lanes kept
in-repo under `spikes/` (type tribunal, macro grammar, fiber
corosensei + scheduler integration, eval cost, boundary matrix), and
an external prior-art sweep. Key adjudications: typestate Env ADOPTED
with the borrow law; NativeOutcome interpreter-internal; ref-only
`recv_refs`; eval-default cost ladder (measured 0.8-0.9x, estimate
was wrong in direction); fiber tier v0.8-EXPERIMENTAL; dirty-cancel
deviation NARROWED (poll-once-before-drop); assembly manifest SPLIT
from runtime dream.toml. Acceptance = the one-sentence Tokenboard
test + the non-gating "Hello, Mike" showcase (`09-acceptance.md`).
dreamvm-docs got its post-v0.7 drift pass (commit in that repo).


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

- **Dist-path exit to a trap-parked survivor may dodge the A2
  interrupt.** The A2 review surfaced it: `classify_exit_signal`'s
  trap_exit arm (dreamvm-process/src/signals.rs) converts an exit to
  a mailbox message; the interp path runs it at the TARGET's own
  drain (never TrapWaiting -- table.rs:5597 routes queued exits, so
  A2's interrupt fires first). But `deliver_exit_signal_with_token`
  is documented as the parked-case / DISTRIBUTION path -- if a
  dist-inbound exit reaches a TrapWaiting trap_exit=true target
  there, the EXIT becomes a mailbox message with NO pending signal
  left, `has_pending_observable_exit` goes false, and the interrupt
  path cannot see it: the survivor blocks in its never-resolving trap
  with the EXIT sitting unread (the promptness gap through a side
  door). The MAILBOX-AWAIT half is RESOLVED by A5's design (verified
  at review): an awaiting process is wake_eligible, so the converted
  EXIT wakes it, the slot-entry resolution drains + scans, and an
  unmatched EXIT staying queued while the await continues is
  BEAM-faithful selective-receive semantics -- an await IS a receive
  boundary. The PENDING-TRAP half (a genuine async-I/O trap, not an
  await) remains untraced: trace the dist inbound-exit route
  end-to-end before trusting either way; pre-existing, not introduced
  by A2.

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
