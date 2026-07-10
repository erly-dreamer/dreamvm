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

**v0.7 perf campaign: FIVE waves landed in one day (2026-07-10); post-compaction pickup below.**

THE DAY: 20 lanes dispatched, 18 landed, 2 honest negatives that saved
lanes. Waves: (1) R2 fast-resume seam + export-cache seqlock +
cranelift 0.133.1/MSRV 1.94 + sieve crash fix + erly Type-chunk Step 0;
(2) inline epoch guard + wake hints + reliable stack guard + Type-chunk
Step 1 + the daemon rig; (3) sieve native recursion + module-Arc share
+ borrow discipline + msgcopy decomposition + subsystem FIRST-baselines
(networking/binary/timer/counter -- never profiled before); (4a) the
gen_tcp deadlock two-bug fix + binary_parse de-boxing + counters
per-op + ETF-order adjudication + allocator experiment; (4b/5) FAIR
NATIVE-RESUME (callext -7.5% / fib -17.2% / mutual -14.0%), the
filter-cascade fix (sieve deep rows -79 to -83%), Term-native ETF
codec (-33%), cached atoms, socket bulk truth (binary 0.64x + TLS
0.49x DREAM-FASTER; accepted-socket active default fixed to OTP),
per-opcode dispatch cuts, the NIF perf floor, and TWO same-day P0
correctness fixes (the list-mode trap-result LEAK; the latched
JoinHandle trap race that was the REAL eval-wedge cause).

VALIDATION AT TIP: partitioned sweep 9688/9688 zero failures, doctests
green, acceptance 62/0 (see the final commits), gate green under 1.94
throughout. Evidence: one run doc per lane in docs/perf/runs/ dated
2026-07-10; docs/perf/status.md carries the analysis; the task list +
backlog "the process-row program" carry the ranked queue.

POST-COMPACTION PICKUP (in order):
1. FRESH FULL RE-BASELINE first (perf-throughput + perf-counters +
   perf-subsystems + perf-daemon + perf-macro on a quiet box) -- the
   wave-4b/5 wins are lane-measured; the status tables carry
   projections for callext/fib/sieve that need the real rows.
2. The fix-now-adjacent pair as ONE lane: file/pg latched-JoinHandle
   race + bounded off-slot list spines (same files; keep trap_io and
   trap_io_build in lock-step -- they crossed once already).
3. crypto AEAD -> ring::aead (28x, no-surprises class).
4. JIT bit-syntax walk THEN admission W3 (both compiler.rs; sequence).
5. Immediate atoms step-b (design-complete staged term-model lane).
6. jiffy profile; #37 socket list batch-cons (unblocked); TLS
   accept-default audit; Region::len cache; the allocator NO-FLIP
   confirmation (one mix-compile re-check).

OPERATIONAL RULES (hard-won today): target dirs NEVER on tmpfs (hard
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

**The 2026-07-09 structural perf batch (pushed `..051474a8`).** The
ideal-codegen study (`docs/perf/ideal/`), the codegen-fat lane
(re-descend capacity elision + hardware overflow flags: mutual 1.98x
FAIL -> 1.35x PASS, tailchain -17.7% instructions), the
CurrentProcessSlot substrate (behavior-neutral, adversarially
reviewed), the shim_store_bool cross-thread UAF fix (the ~20%
mix-compile heap-corruption abort -> 0/20; arc-A class instance #4),
the unsafe-jit opt-out build fix, status-row resizing + three new rigs
(perf-counters.sh, perf-macro.sh, resized perf-throughput.sh), the
zeek-branch distillation, and the full quiet-box re-baseline with the
boot-contamination correction. Five evidence-backed rejects recorded.
Two robustness bugs filed (sieve stack overflow open; mix-compile
corruption fixed).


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
