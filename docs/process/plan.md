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

**SESSION 2026-07-03: `unsafe-jit` is DEFAULT-ON (ADR 0024) + two shipped
correctness bugs found & fixed.** The v0.7 headline milestone landed: the shipped
binary runs the type-specializing JIT, with self AND mutual recursion native
(Shape-1 unwind-to-interp increments 1+2), Tier-2 fixnum arith/comparison/Y-operand
fast paths, a PGO release recipe (~11-22% on top, beats the old interpreter build
everywhere measured), and the message-passing residual root-caused + fixed (the
hook prelude's speculative X-bank growth taxing the per-slot GC rootset).
Re-measured on final main: **fib 70x -> 19.3x vs OTP** (recursion no longer the
interpreter floor). Two correctness bugs found by running the first-ever +S
serving curve: the multi-scheduler serving STALL (steal leaking onto the serving
path -> misrouted replies; phase-scoped steal-off fix, compute intact) and an ETS
tid_term USE-AFTER-FREE (a missed arc-A shared source -> shipped UB on any
multi-scheduler ETS-heavy workload; one-line atomic fix, ASan-validated 5/5 + 9/9
matrix + analytic proof it was the unique violator). Both validated on the
acceptance battery (cluster 11/11, liveview_deep 9/9, 0 FAILED). Full trail:
`docs/perf/experiments/{jit-recursion-deopt,jit-net-win,pgo-release-build,serving-multisched-stall}.md`.
Remaining v0.7: R6 SERVING scale-out (ADR 0022 FIFO-safe migration -- serving runs
steal-off for correctness until then), cross-node dist ASan (cluster-gated), the
fun-closure lazy-detach design (meter landed), BOLT (no package), the zeek MAYBE
tail.

**PRIOR SESSION 2026-07-02: perf tooling unblocked; message-passing cut 2.75x.**
`perf`/`hyperfine` now work in-sandbox (user-space `task-clock:u`;
`RUSTFLAGS=-Cforce-frame-pointers=yes` + `perf --call-graph fp` for attribution).

*Message-passing (pingpong +S1, the exit-criterion class): 4686 -> ~1700ms = 2.75x,
28x -> 10.4x off OTP.* The wins, all `perf`-attributed: #31 trace-gate `Arc<VmRegistries>`
RMW (85% CPU at +S8; borrow-not-clone -> monotonic scaling, +S8 8x -- NOT steal
cadence as the old note guessed), arc-C ProcessTable + pool pid-keying (node-`Atom`
SipHash was ~45%; packed `(id,serial)` u64 + identity hasher), run-queue scrub
O(n)->O(1), system_profile per-schedule gate, `drain_spawn_intents` (scan values not
clone-per-pid), inline small-tuples (`Boxed::Tuple(SmallVec<[Term;4]>)`), and the
`which()` loader fix (check module existence without inflating; boot 427->409). The
`pending_dist_link_exits` **leak is FIXED** (accumulated on the escript/boot_executor
path; gated on the node being distributed) -- closes both a correctness leak and the
`get_mut_with_pending_dist_roots` per-slot cost.

*The JIT default-on question (unsafe-jit is the INTENDED default once proven a net
win):* quiet-box A/B -- **compute 1.64x win (robust), message-passing ~5-7% SLOWER**
at this point in the session (**NOW ~2% after the skip-bitmap -- see the CONTINUED
note below**). So the JIT is NOT YET a uniform net win: the residual is distributed
dispatch-loop bloat a runtime gate can't remove (a per-process cold-hook gate was
DISPROVED, never fires because mixed workloads compile >=1 leaf) + the recursion
cliff. Full map: `experiments/jit-net-win.md`. The top message-passing STRUCTURAL
lever was **arc-A atomic `Arc<Boxed>` refcount** (gen_server profile: `Term::clone`/
`drop` the largest non-dispatch cluster) -- NOW SHIPPED (see above), scoped in
`experiments/arc-a-refcount.md` (entangled with arc-B binary sharing).

*arc-B refc binaries SHIPPED (B-1):* `Boxed::Binary(Vec<u8>) -> Arc<[u8]>` + the
`bs_start_match` zero-copy share + the bridge (`deep_copy_word` no longer aliases the
outer `Arc<Boxed>`, so cross-thread binary sharing is on the inner atomic `Arc<[u8]>`).
Workspace 632/0; binary-match + 1MB-cross-process differentials byte-identical to OTP.
`experiments/arc-b-refc-binaries.md`. *arc-A refcount SHIPPED:* per-box refcount kind (bit-48 tag) -- process-local boxes are non-atomic `Rc` (the win), shared-cross-thread boxes (module literals + off-heap) atomic `Arc`. A blanket `Arc->Rc` heap-corrupted (ASan: UAF on a module literal); the per-box split is the fix. VALIDATED: workspace 632/0, four multi-scheduler ASan stress rigs clean at -S8, differentials byte-identical to OTP. Perf ~2-4% on message-passing (atoms/literals stay atomic). `experiments/arc-a-refcount.md`.

*JIT net-win (quiet-box A/B, both binaries incl. arc-A):* compute **1.64x faster**
(robust), message-passing was **~5-7% slower** -- **SUPERSEDED by the CONTINUED note
below: the skip-bitmap cut this to ~2%.** The residual still blocks a uniform
net-win default-on (distributed dispatch-loop bloat + the recursion cliff);
`experiments/jit-net-win.md` has the current map.

**CONTINUED 2026-07-02 (JIT dispatch net-win, 5 more commits merged, main green):**
(1) **JIT skip-bitmap** -- per-module `OnceLock<Arc<[AtomicBool]>>` on `DreamModule`
replaces the thread-local `RefCell<HashSet>+FxHash` per-call skip check with one
relaxed atomic load; **~2-3% recovered** on message-passing (quiet-box interleaved
A/B), cutting the regression from ~5-7% to **~2%**. (2) **JIT pdict-BIF admission
fix** -- found empirically: an escript boot under `unsafe-jit` misrouted
`erlang:get/1` (compiled `Bif1`/`Bif2` carrying pdict `BifRef`s hit the shim's
misroute stub, not the interp intercept -- a JIT-only correctness divergence, 11
raises vs interp's 0). Reject pdict `Bif1`/`Bif2` at admission; misroute 11->0 +
regression test. (3) `#[cold]` hook-outlining TRIED + measured net-neutral (3
batches disagreed on the noise floor) -> reverted (measure-first). (4) Snapshot:
**fib is NEUTRAL under the JIT (self-recursive -> runs in the interpreter, only
leaves compile); the 1.64x compute win is leaf-heavy `parscale` only.** So the
recursion cliff is the COMPUTE UNLOCK (most real Erlang is recursive), not just a
correctness nicety. `experiments/jit-net-win.md` has the current numbers.

**CONTINUED 2026-07-02 evening (the 4-lane batch is MERGED -- see the resolution
paragraph after the dispatch record below):**

**CONTINUED 2026-07-02 (parallel perf batch DISPATCHED, 4 lanes in flight):**
the two big levers below plus two queue items are being built concurrently on
agent-pool worktrees, to be consolidated with ONE quiet-box perf session after
all lanes land (no in-lane perf verdicts -- the box is saturated by builds):
`perf/jit-recursion-unwind` (slot-1: the Shape-1 unwind-to-interp spec now
concretized in `jit-recursion-deopt.md` -- the interp call_stack/y_stack IS the
side-table; instruction-boundary-faithful shims make every non-completing
instruction a valid resume point; burst-clamped native self-calls),
`perf/jit-const-split` (slot-2: `run<const JIT: bool>` monomorphization + a
native-exec-density slot-boundary flip -- the discovery heuristic the DISPROVED
binary gate lacked), `perf/binary-u64-fastpath` (slot-3: <=64-bit integer
bit-field extract/construct on a u64 accumulator, replacing the per-bit BigInt
walk), `perf/hot-papercuts` (slot-4: the investigate-later papercut bundle --
remove_by_pid gate, io_reply compare, localize_pid clone, get_map_elements
multi-key alloc, binary alloc-size, GC scratch reuse, inbox signal_count).
Integration order on land: recursion first, const-split rebases over it (both
touch the interp hook arms). A "Re-investigation queue" was added to
`investigate-later.md` (second-look candidates incl. two ARMED triggers:
atom-table read path + cross-sched MPSC are now measurable since steal-on
landed, and the S3d inline-policy debt marker that was documented but never
executed).

**RESOLUTION (same day): all four lanes landed, integrated on
`perf/batch-integration` (24 commits incl. two integration fixes), validated
(workspace 635/0 no-fail-fast; unsafe-jit suites green; recursion tests green
under the moving collector; gate clean) and MERGED to main.** Quiet-box A/B
verdicts (`status.md` "The 4-lane parallel batch" has the table): **fib(32)
JIT 657 -> 418ms = 1.57x -- the recursion cliff is CLOSED for non-tail
SELF-recursion** (all four validation-gate parts green; `jit-recursion-deopt.md`
increment 1 COMPLETE); binary u64 extract ~19-67x on the criterion meter;
papercuts ~1.5% on pingpong-interp; const-split mechanism verified but the
escript-rig msg-passing residual only narrowed (9.3%->7.9%, 5.6%->4.1%) -- the
remainder is NOT hook code, attribution item queued. Integration ALSO shipped
two fixes the lanes could not know about each other: recursion unwinds count as
native activity in the const-split's density pick, and `Trim` is now REJECTED
at JIT region admission (a latent Y-renumbering divergence the recursion lane's
Y-depth work exposed -- regression-tested). Also same day: the 135-doc
`zeek/perf-ideas` brainstorm was fully triaged (verdict record in
`runs/zeek-triage-2026-07-02.md`; 11 winners pulled into `experiments/` with
correction notes). Remaining JIT arc: mutual/general recursion (increment 2),
Tier-2 Y-operand inline loads (widens the fib win), the escript-rig residual
attribution.

**MILESTONE 2026-07-02 late: `unsafe-jit` is DEFAULT-ON (ADR 0024).** The
same-day arc completed the evidence gate: recursion cliff closed (fib 2.56x
cumulative), Y-operand inline loads, burst retune, lazy X-bank growth (the
msg-passing residual root-caused: it was the hook prelude widening every
touched process's bank into the per-slot rootset walk -- NOT dispatch code),
S3d inline-first policy, three attribution rounds ending in "uniform
binary-carrying cost, no attributable symbol", the armed lock triggers retired
measured-flat, and the FULL acceptance battery green on the JIT binary. The
shipped `dream` binary now runs the JIT; the interpreter-only build is the
documented opt-out (CI-covered). Remaining JIT arc (non-blocking): mutual
recursion increment 2, the fresh attributed levers in investigate-later
(take_next_queued_signal 14.1% of mscheduler_stress; DispatchStep/InterpError
drop glue ~11.6% of parscale -- codegen-fragile, C12-C16 care), PGO/BOLT as
the carrying-cost eraser.

**NEXT (all large, forward, now-characterized): (a) the recursion deopt cliff
(`jit-recursion-deopt.md`)** -- now the highest-value JIT lever: it both extends the
compute win to recursive code AND is the correctness gate for default-on. Large,
correctness-critical (wrong deopt = BEAM-compat violation behind `unsafe-jit`), NOT
rushed. **(a2) the JIT default-on dispatch refactor** -- a JIT-vs-plain loop
monomorphization (`run<const JIT: bool>`) selected per-process to erase the residual
~2% message-passing cost (the `#[cold]` nudge and the runtime cold-hook gate are
both exhausted; the const-generic split is the only lever left to zero it);
(b) **NIFs** (exit criterion, ABI decision NIF-0, `nif-abi.md`); (c) secondary
data-model: immediate atoms/pids (`narrow-term-immediate-identity.md`) would enlarge
arc-A's win (atoms currently stay atomic). The two data-model arcs (A+B) are DONE. NO
unmerged perf branches; main clean.

---

**BOTH v0.7 HEADLINE PERF LEVERS MERGED TO MAIN (2026-07-01).** The detailed
"BUILD UNDERWAY" narrative further down this section is PRE-MERGE history --
current state is:

- **R6 scheduler scaling -- COMPUTE half LANDED (steal-on-idle DEFAULT ON).** The
  mnesia wedge was two migration-completeness bugs (a stranded receive-after timer
  + a migrated-away delivery loss), not the ADR-0022 reorder. Validated green:
  mnesia 48/48 at S=2&S=4, workspace 632/0, real serving/LiveView acceptance,
  compute-parallel scaling flat->2.3x at +S4. **#31 (+S8 regresses) is now FIXED
  (2026-07-02, see the session bullet above -- it was the trace-gate Arc RMW, not
  steal cadence).** REMAINING (task #32): the SERVING half (socket-resource
  migration `experiments/scheduler-socket-pin.md` -- the relax landed; the
  +S{8,16,32} serving-scaling CURVE measurement needs a serving-load rig).
- **JIT: S3 + net-loss fix + S3b self-tail loops ALL LANDED; `unsafe-jit` in CI.**
  S3a inlining + scratch-reuse (1.6-3.7x over interp at realistic head sizes). The
  net-loss on fib/sieve is FIXED (`experiments/jit-admission-policy.md`): it was
  per-call admission overhead, not leaf-via-seam -- `unsafe-jit` is now win-or-
  neutral on every microbench. **S3b LANDED**: self-tail recursion compiles as a
  native loop with a reduction-yield backedge -- the first looping-workload win,
  ~28% faster than interp, proven fair (`experiments/jit-s3b.md`).
- **JIT Tier-2 INCREMENT 1 LANDED + MERGED (task #28 done).** Fixnum `erlang:+`/
  `erlang:-` (`GcBif2`/`Bif2`, X-register dst) now specialize to an inline
  fixnum-guarded native `iadd`/`isub` over the tagged word, replacing the
  `shim_bif2` dispatch S3d flagged as the per-op wall (`Term` is now
  `#[repr(transparent)]` for the inline slab load; a guard miss deopts the whole
  region; the drop-safe `shim_store_int` boxes via `Term::int` == `IntFastOp::eval`).
  Measured (`arith_jit`, `unsafe-jit`): straight-line fixnum-add leaf raw ratio
  7.2x -> **10.5x**; `gc_stress:run/2` self-tail loop **2.35x** faster than interp
  (up from S3b's shim-based ~28%). 47/47 jit differential + 634/0 workspace green.
  **Tier-2 increments 2 + 3 also landed**: (2, #34) `IsLt`/`IsGe` comparison GUARDS
  specialize to an inline signed `icmp` (both fixnum, else deopt) -- **~13x** on the
  `cmp_chain` bench; (3) `erlang:*` joins the arithmetic fast path (`imul` +
  `smulhi` overflow detection -> deopt to the interp bignum on i64 overflow), taking
  the `gc_stress:run/2` loop from 2.35x to **6.0x** (all three per-iteration
  arithmetic ops native). The Tier-2 arithmetic surface is now COMPLETE (add/sub/mul;
  div/rem correctly stay shim -- 0-divisor raise). **S3b iter_cost parity also
  landed**: the self-tail loop now charges the interpreter's real per-op reduction
  cost (`StandardCost::cost` -- 0 for guard tests / `LoopRec` / `Deallocate`) instead
  of the raw instruction count, so the JIT no longer over-yields on loops (reduction-
  density parity). NO unmerged perf branches. `experiments/jit-tier2.md`
  "Increment 1/2/3" + `jit-s3b.md`.
- **R6 SERVING HALF: the socket-pin relax LANDED + MERGED (task #32 done).**
  `holds_scheduler_bound_io` now pins ONLY port owners (OTP `ERTS_RUNQ_BOUND_FLAG`);
  the inet/UDP/TLS arms are gone, so connection handlers redistribute across
  schedulers -- the enabler for per-connection serving to scale off the acceptor.
  Sound because the shared tokio runtime + residency-filtered delivery make the
  socket FOLLOW the process (the `TrapWaiting` residual stays pinned via
  `is_migratable`). VALIDATED with the relax active: serving acceptance (cluster
  11/11, liveview_deep_wire 9/9, channels, liveview_wire, phoenix_features) +
  conformance + migration battery + workspace 632/0. The +S{8,16,32} serving-
  scaling CURVE measurement + steps 3-4 (spawn-placement, accept-side distribution)
  need a serving-load rig this box lacks -- follow-on (`scheduler-socket-pin.md`).
- **REMAINING v0.7 perf work.** #31 R6 steal cadence -- **FIXED 2026-07-02** (it was
  the trace-gate `Arc<VmRegistries>` refcount RMW, not steal cadence; see the
  session bullet at the top of Now); #33 S3b
  increments 2+ -- iter_cost parity DONE + loop-carried Y RESOLVED as a proven
  non-case (BEAM tail calls always clean their frame, so `y_open==0` at every
  self-tail backedge), leaving ONLY **mutual/general recursion** -- the deopt-
  side-table cliff (the native-call mechanism exists but recursion is unsound
  without yield-between-calls; any cap without a deopt side-table regresses the
  over-cap case, so it needs S6-style mid-function deopt reconstruction, a focused
  multi-step effort); and minor Tier-2 refinements deferred on a value/cost basis
  (the `<`/`>` BIF form `X = A < B` -- rare in hot code, adds unsafe surface; the
  cross-op unboxed lattice across the S3b backedge -- flush-before-yield, deferred
  by design). See `docs/perf/branches.md` + `status.md` + tasks #31/#33.

---

**v0.6.0 is tagged + done (2026-06-30, internal milestone gate). v0.7 -- the
performance + native-code release -- is the current target.** The goal is
parity-or-better (ADR 0023, dropping the v0.6 1.5x ceiling): as fast as C BEAM,
or as fast as safe Rust gets, unsafe wins behind feature gates; nothing off the
table including large refactors.

**The v0.7 perf program lives in `docs/perf/`** -- the goal (ADR 0023), the
meter (the application-latency rig + `status.md`), the experiment lab notebook
(`experiments/`, 9 seeded levers), the dated runs, and the deeper-investigation
queue (`investigate-later.md`, ~40 unmeasured structural wins). Perf branches are
`perf/<lever>` and KEPT until merged (the retention policy). A readability win
counts as a win even with a null perf result. **2026-07-01: the 5 merge-ready
efficiency levers MERGED to main** (ets-keyed-select, term-alloc-meter,
binary-match-onecopy, ets-info-size, instruction-shrink; full-workspace green
8752/0); the 2 headline structural branches below remain unmerged.
`docs/perf/branches.md` is the live ledger of what is still on a branch.

The two headline closers are **co-equal** (similar urgency, work in parallel):

- **R6 scheduler scaling -- BUILD UNDERWAY on `perf/decoupled-delivery`.** ADR
  0022 is ACCEPTED. Sub-chunks 1, 2, and **3 part A** are DONE on the branch
  (all tested): **(1)** the `Inbox` outer/inner split (the FIFO-sensitive core /
  plan Q1) -- isolation-tested AND **loom-proven** (harness #1's 3 scenarios
  green; Q6 retired); **(2)** the sharded `InboxDirectory` (`pid ->
  Arc<InboxProducer>`, mirrors `MigrationOverride`); **(3 part A)** the directory
  POPULATION -- `ProcessTable` publishes resident producers at spawn/migrate +
  scrubs at exit (gated on N>1; N=1 no-op), validated end-to-end (the directory
  handle IS the resident process's own producer; staging through it reaches the
  live inbox). Safe in isolation: nothing reads the directory yet, so zero
  delivery/FIFO impact. **Resume at sub-chunk 3 part B -- the FIFO-critical send
  reroute**: resolve the receiver's producer via the directory + stage directly +
  poke `wake_home` (`table.rs:2119`, `drain.rs:944`), delete forward-on-miss,
  then loom #6 + the mnesia contended-txn reproducer (S=2,4) + acceptance +
  criterion A/B before merge. Part B changes LIVE N>1 delivery and its
  correctness is a multi-daemon TIMING property (per-sender FIFO across
  migration) -- a unit test cannot catch the race, so it is a focused
  multi-daemon/quiet-host session. Plan:
  `docs/design/decoupled-delivery-plan.md`; logbook (on the branch):
  `docs/perf/experiments/scheduler-decoupled-delivery.md`. Then
  [[experiments/scheduler-socket-pin]] builds on it.
- **The type-specializing JIT (Tier 2)** -- the dispatch-ratio closer, unblocked
  now that narrow-`Term` shipped. BUILD UNDERWAY on `perf/jit-tier2`: **S0 +
  S0b COMPLETE** -- the full leaf-opcode-widening readiness chunk. S0: the 5
  type-test cohorts (`IsReference`/`IsPort`/`IsFunction`/`IsBoolean`/
  `IsBitstring`) + the `is_function` positive case. S0b: `IsFunction2` +
  `TestArity` (2-operand fun-arity / tuple-arity) + `SelectTupleArity` (the
  multi-way branch). **S1 COMPLETE** -- the data-access opcodes:
  S1a read-only (`GetTupleElement`/`GetHd`/`GetTl`/`GetList`; alloc-free, cold
  mismatch deopts) AND S1b allocating (`PutList`/`PutTuple`). S1b needed NO GC
  stack map (corrected): DREAM's GC is SLOT-BOUNDARY only, so a JIT'd allocation
  is identical to the interpreter's proven `put_*` (bumps the same slot-collected
  arena), and at the time the JIT was standalone. Plus the tag-guard
  `IsTaggedTuple` and the **entire map-op family**
  (`HasMapFields`/`GetMapElements`/`PutMapAssoc`/`PutMapExact` -- both reps; the
  `HamtMap` off-heap-insert discipline cleanly AVOIDED by JIT'ing the small-`Map`
  path and deopting `HamtMap` to the proven interp). **S7 has ALSO LANDED**: the
  JIT is now LIVE behind `unsafe-jit` (hotness counter, local/tail/cross-module
  leaf calls, frame-reuse) -- no longer standalone, and live-VM GC-survival held.
  **BUT the live-path A/B delivered the pivotal verdict: the leaf-via-seam is a
  NET LOSS (~2.4x slower); per-call re-entry overhead is the ceiling.** So
  `unsafe-jit` stays OUT of CI, and **S3 (inter-function inlining) is now THE
  keystone** -- a hot fn + its leaf callees in ONE native body so frame setup is
  paid once per hot region. S2 (reduction accounting) is NOT owed (loop-free
  leaves). What remains: **S3 (XL, the structural closer), then S4-S6 (Tier-2
  specialization, gated on S3)**; the leftover leaf ops (`MakeFun3` -- verified
  architectural, the stateful **bit-syntax** machines, **`Bif0`** -- lowest value)
  are minor and do not move the dispatch gap. [[experiments/jit-tier2]] +
  `docs/crates/dreamvm-jit-cranelift.md` carry the reconciled detail (on the
  branch).
  Orthogonal to R6 -- run alongside.

Plus **NIFs** ([[experiments/nif-abi]], decide the A/B/C ABI fork first). The
**meter-fix** is DONE (both chunks: verdict math + basket recomposition --
`saturation` no longer co-loads, so the rig measures real-app latency, not
co-load starvation; [[experiments/meter-fix]]). The differential-testing tail
runs in parallel (the backlog).

First action when resuming v0.7: both headline levers above are MERGED, so start
the NEXT lever -- **Tier-2** (the JIT dispatch keystone; S3 proved the shims are
the wall) on a fresh `perf/jit-tier2-core` branch off main; `dreamvm-types` gets
its first live consumer. A/B against `perf-throughput.sh` (safe + `unsafe-jit`) on
a quiet host. The R6 serving half (socket-pin) + S3b (loops/recursion) + the JIT
policy fast-follow are the other queued units (`backlog.md` / task #28).

The v0.6 keystone record below (C4 GC, substrate arcs, the K-A..K-F keystones)
is HISTORICAL -- all landed; durable detail in the design docs:

1. **C4 copying collector (`docs/design/c4-copying-collector.md`, S0-S5).**
   The cons-cell slab pool (allocation half) is in. The *collection* half --
   the reachability-tracing Cheney kernel (`Region`/`evacuate`/`cheney_collect`/
   `bulk_reclaim` in `dreamvm-gc::collector` over the raw-cons primitives in
   `dreamvm-term::arena_kernel`), the scheduler arena seam, the slot-stable
   boxed `Region`, the boxed-interior scan-and-rewrite (C1.5) + HamtMap off-heap
   decision (C1.6), the atomic cons flip + heap-model rewrite + boxed
   reclamation + `Arc<Boxed>` refcount (C2/C3), and the full cross-boundary
   off-heap detach discipline -- is **BUILT behind `unsafe-arena` (default OFF,
   byte-identical default build)**. The full build history is durable in the
   design doc (sections 9.0-9.11.14); only the current state lives here.

   **All CORRECTNESS blockers C2-C11 are CLOSED. The differential under the
   flip is now 54/54** -- `inets_probe`, the last failing binary, is GREEN and
   POISON-CLEAN (`DREAMVM_GC_LEAK_POISON` + `DREAMVM_GC_VERIFY`). C11
   (`docs/design/c4-copying-collector.md` section 9.11.14) built the
   C10-prescribed boxed-interior region verifier (it walks every old-region
   survivor's boxed-payload interiors; banked as a permanent GC-correctness
   guard with two unit tests), used it to RULE OUT the unrewritten-boxed-interior
   theory, and localised the residual with a per-op producer trace to the
   `lists:filtermap` continuation's `input` snapshot: it shares the caller's
   young arena cons cells and was NOT in the GC rootset at the PRE-INSTALL
   slot-boundary collection (it lived in the un-rooted `ApplyFunRequested` error
   value the BIF returns; the slot's GC runs BEFORE the scheduler installs the
   continuation). FIXED by detaching the continuation off-heap at run_one's
   pre-GC escape-detach point (a new `ApplyFunContinuation::detach_off_heap`,
   the SE-10/C6/C9 boundary discipline, exactly where `Ok(v)` returns and
   exceptions already detach). A real-fixture regression
   (`ho_bif_preempt::filtermap_cons_gc_survives`) covers the filtermap-over-cons
   shape under the flip. Miri: the collector suite (incl the new verifier tests)
   + the arena reuse guards are UB-clean + leak-free.

   **The perf lever is decisive** (release criterion, flip-OFF baseline vs
   flip-ON, byte-identical output): **sieve N=5000 2.24s -> 23.4ms (~96x)**,
   N=1000 ~28x; ring flat (-2%). ADR-0009 >=20% met with enormous headroom.

   **The fib PERF blocker is CLOSED (C14, `docs/design/c4-copying-collector.md`
   9.11.17), and a DIFFERENT, pre-existing blocker is now the sole default-ON
   gate.** C12 built the precise exact-rootset (sound, a ~19% GC-path win) but it
   moved fib 0% (fib never GCs); C13 then ran the codegen study and concluded the
   regression was an "irreducible `Dispatcher::run` layout effect" needing a
   hardware profiler. **C13 was WRONG.** C14 executed C13's prescribed attack --
   split `dispatch_instr` into a small HOT match (the ~19-op fib+sieve dynamic hot
   set) + a `#[cold] #[inline(never)] dispatch_cold` for the ~105 rare opcodes --
   and used it as the diagnostic instrument C13 lacked. The split shrank the hot
   loop 70KB -> 8.7KB and made its flip-size-delta collapse +1920 -> +16 bytes, yet
   fib still regressed -- REFUTING the layout hypothesis. With the hot loop now
   diffable, per-callee sizing found the real cause: `op_select_val` is 3.2x larger
   flip-ON (431 -> 1375 bytes, 3 -> 14 callqs) because its `#[cfg(unsafe-arena)]`
   `DREAMVM_GC_LEAK_POISON` diagnostic ran `std::env::var_os` on EVERY select_val
   (2.69M times on fib(30); fib's clause selection lowers to select_val). The env-
   table lock+scan was the regression. **Fix:** cache the env check once into a
   `OnceLock<bool>` (`leak_poison_enabled()`). fib flip-ON is now at parity /
   faster than flip-OFF (n25 -8%, n30 -3%). The dispatch split is KEPT for a
   separate ~8-12% absolute compute-bound win on BOTH flip states (it also speeds
   the current default flip-OFF build). Sieve win preserved (~14-41x).

   **C15 (`docs/design/c4-copying-collector.md` 9.11.18) CLOSED the sole
   remaining default-ON gate -- THE FLIP IS DEFAULT-ON, the v0.6 GC-spine perf
   milestone has SHIPPED.** C14's release-differential pass surfaced an intermittent
   arena UAF (`dialyzer_debug_info_probe`, ~25% repro, pre-existing) it hypothesised
   was the section-9.9.2 shared-HAMT-interior hazard. C15 PROVED that wrong (the C1.6
   HamtMap off-heap promotion was already complete + sound; the tripwire never fired;
   a deep-copy experiment did not move the crash) and root-caused the true bug with
   AddressSanitizer: a `heap-use-after-free` at `Region::bump` of a `Region` freed at
   `exit_process`. The SE-3 post-GC `current_arena` re-install dangled across process
   exit (context-OUT cleared the arena before the slot-boundary GC; the GC re-
   installed it; the process exited and freed its `Region`; the next out-of-slot
   `Term::cons` read the freed region). **Fix:** a second context-OUT `exit_arena()`
   after the GC block in `dreamvm-sched::run_loop`, so the slot always ends arena-
   null. Evidence: dialyzer 0/10 debug + 0/10 release (was ~25%), 0/8 poison + 0
   missed-root, ASan 0/10 (was 10/10), differential 54/54 single-threaded, Miri
   UB-clean (gc 22/0 + term 18/0), default workspace build green (only the pre-
   existing `erts_internal_purge_module` v0.5 stub fails), zero perf impact (88ms ==
   88ms A/B). `default = ["unsafe-arena"]` set on `dreamvm` + `dreamvm-cli`; the
   flip-OFF reference collector stays a `--no-default-features` build for the
   ADR-0008 oracle.
2. **Chain-A `file_server_2` boot via the kernel supervisor -- LANDED.**
   `file_server_2` boots through OTP's own `kernel_sup` and the
   supervision tree is OTP-shaped: the release-handler P0 gate
   (`release_handler_1:get_supervised_procs/0`) walks the tree end to end
   on DREAM and enumerates `file_server_2` + the full kernel child set
   (`crates/dreamvm/tests/get_supervised_procs_probe.rs`; the
   highest-risk silent-no-op trap is discharged). P1
   (`erl_prim_loader:read_file/1` smoke,
   `erl_prim_loader_read_file_probe.rs`) and P2 (full `.boot`
   instruction coverage -- COMPLETE; `beam_lib:chunks/2` streaming-file
   reads, `beam_lib_chunks_probe.rs`) are now also proven green, so
   **all three hard prerequisites P0-P2 are LANDED**. The downstream
   R-series gates only on the R5-R7 chunks: **R1 (single-node code-swap
   BIF parity), R2 (sys-chain round-trip fidelity), R3 (single-node
   `release_handler:install_release` end-to-end), R4 (`RELEASES`
   lifecycle + `make_permanent` / fallback), and the E1 erly-prep
   (`erly-release`) are now also LANDED.** R3 ran a real
   `systools:make_relup` relup (load_object_code + suspend + load +
   code_change + resume) over a live supervised gen_server v1 -> v2 on
   DREAM's interpreter -- the gen_server's post-upgrade state
   (`{2, v2, {"1", {extra, r3}}}`) matches C BEAM running the identical
   relup; it composes R1 + R2 with NO new interp / hot-seam code, and
   observes the `RELEASES` registry via `erly-release`
   (`crates/dreamvm/tests/r3_install_release_probe.rs`). R4 proved the
   `RELEASES` write-transition byte differential: the registry goes
   `[v2 unpacked, v1 permanent]` -> `make_permanent` `[v2 permanent, v1
   old]` -> fallback `[v2 old, v1 permanent]`, and the bytes DREAM's
   `io_lib` `~tp` writes (via OTP's own writer-format) are byte-identical
   to C BEAM at each step -- a raw-byte gate, achievable because the
   serialiser is OTP code on both sides
   (`crates/dreamvm/tests/r4_releases_lifecycle_probe.rs`). R4 also
   surfaced that `io:format/3` to a non-raw `file:open` device mis-routed
   to stdout; that classification bug is now FIXED -- a Pid device routes
   through the OTP io_protocol to the `file_io_server` streaming device
   (`crates/dreamvm/tests/io_format_to_file_device_probe.rs`). **R5 (distributed-app load +
   `sync_nodes` startup barrier) is fully LANDED -- R5a placement + R5b the
   2-daemon e2e.** R5a put the simplified `dist_take_control` /
   `find_start_node` rule in `dreamvm_dist_ac.erl`: at init it registers as
   each `{distributed,...}` app's controller via
   `application_controller:control_application/1`, and its
   `ac_start_application_req` handler starts the app on the primary node
   only (the first reachable node in the configured list), leaving it
   loaded-not-running on a standby node. It rides the real AC `.beam`
   controlled-app protocol (load + start round-trips) with NO Rust AC hook;
   proven both branches through the real AC in
   `crates/dreamvm/tests/r5_dist_app_placement_probe.rs` (OTP rule cited
   `dist_ac.erl:1067`). **R5b** landed the 2-live-daemon differential: the
   daemon boot path was reordered so `{distributed,...}` apps are excluded
   from the pre-`wait_sync_nodes` auto-start and started in a post-barrier
   pass (`run_deferred_distributed_apps`), with the `kernel:distributed` env
   held back until after `ensure_all_started(kernel)` (else kernel_sup starts
   the real OTP dist_ac, colliding on the `dist_ac` name) and the
   `kernel:sync_nodes_*` keys never seeded (DREAM's Rust barrier owns them).
   `wait_sync_nodes` also now drains inbound dist handshakes each iteration so
   two mutually-mandatory daemons actually connect. A `dreamvm-cli cluster
   app-status` RPC probe + the 2-daemon
   `crates/dreamvm-acceptance/tests/r5b_dist_app_placement.rs` (sharing one
   CB-5 embedded EPMD, no external `epmd`) assert `r5_dist_app` running on n1
   / loaded on n2 -- byte-identical to the committed C BEAM oracle
   (`fixtures/r5b/placement.oracle`, from `r5b_make_oracle.escript` on pinned
   OTP 29.0.1). Non-distributed boot proven unchanged (the 11-test
   `cfg(acceptance)` cluster.rs Phoenix suite + the AC-boot/start_apps probes
   all green). **R6 (distributed-app failover + takeover) is LANDED -- both
   R6a failover and R6b takeover green against C BEAM at every step.** R6a
   completes `dreamvm_dist_ac`'s `{nodedown, Node}` path: each standby marks
   the app `{failover, Node}` and re-runs `find_start_node` over the SURVIVING
   nodes, so only the elected new primary sends the AC the failover request
   (`do_start`); the load-bearing prerequisite was switching the standby's
   start reply from R5b's `not_started` to OTP's `{started, Node}` so the app
   is recorded in the AC's `running` list (filtered out of
   `which_applications/0`, so still reports loaded -- R5b oracle unchanged)
   where the failover handler can find it. R6b adds takeover: on
   `{nodeup, Node}`, a node holding the app `local` hands it back when `Node`
   is higher-priority (earlier in `[Nodes]`) by telling the AC `stop_it` and
   marking `{distributed, Node}`; the returning node reboots and re-places as
   primary. Proven by the multi-daemon kill/restart differential
   `crates/dreamvm-acceptance/tests/r6_dist_app_failover.rs` (placement ->
   `kill -9` n1 -> failover to n2 -> restart n1 -> takeover back) against the
   committed C BEAM oracle `fixtures/r6/failover.oracle`
   (`r6_make_oracle.escript`, real `peer` nodes, `erlang:halt` + `peer:start`
   + `application:takeover/2`); deterministic 3/3 locally. EPMD ownership
   pinned to the survivor (n2) so a `kill -9` of the primary never drops the
   name registry. No substrate bug surfaced. **R7 (the NodeSubstrate
   conformance assertion) is LANDED -- the whole R-series (R1-R7) is now
   COMPLETE.** R7 added `dist_ac_failover_takeover_rides_existing_seam_ops`
   to the C5 conformance battery
   (`crates/dreamvm-node-substrate/tests/conformance.rs`): it drives the
   `dist_ac` placement + failover/takeover membership exchange over the
   EXISTING `NodeSubstrate` seam ops (the C11 nodeup/nodedown forwarding via
   `apply_dist_events` into a `monitor_nodes` subscriber + a registered-name
   AC reply through trait `send`), asserting the OTP-observable outcomes
   through the real `ProcessTable` -- proving §3.3's "the seam needs no new
   capability for release handling" claim at the seam level. The dist_ac
   seam-op subset (four existing mechanisms, none new) is checked in beside
   the test as `DIST_AC_SEAM_OPS`. R7 adds seam-level coverage R5b/R6's
   daemon e2e does not isolate: those prove the failover *behaviour* against
   C BEAM, R7 proves it rides the *seam*. The deeper `global:trans`-
   serialised concurrent multi-app takeover races are deferred to a future
   `global`-host (C10) conformance item (NOT a seam-capability gap; §3.3
   holds). R2 proved the
   relup suspend -> change_code -> resume cycle on DREAM over real
   gen_server / gen_statem / supervisor `.beam`: `sys:get_status/1` returns
   the exact 5-element shape `release_handler_1` matches, the
   running->suspended->running transition holds, and `sys:change_code/4`
   dispatches the right-arity code_change per behaviour (gen_server /3,
   gen_statem /4, supervisor /3) -- differential against C BEAM
   (`crates/dreamvm/tests/r2_sys_chain_probe.rs`). It also surfaced an
   orthogonal `unlink + exit(P, kill)` exit-signal mis-routing bug (filed in
   `backlog.md`, NOT R2 scope). The two-version current/old model,
   `code:soft_purge/1`/`code:purge/1` (real per-process live-frame scan via
   the O4d orchestrator), `code:load_binary/3`/`erlang:finish_loading/1`/
   `code:delete/1`, and `erlang:check_old_code/1` were already correct;
   `erlang:check_process_code/{2,3}` was a stale `false`-returning stub and
   is FIXED (`try_intercept_check_process_code`, same live-frame scan).
   Proven by the three-test two-version upgrade scenario in
   `crates/dreamvm-sched/tests/purge_live_frame_oracle.rs`
   (soft_purge refuse-then-succeed, check_process_code detect-then-dead,
   purge kills-and-drops). Detail + sequencing:
   `docs/design/release-handling-and-dist-applications.md` §4.

The keystones are landed. The rest of the v0.6 close is queued in
`backlog.md` and sequenced in the readiness audit's "to declare v0.6
done" checklist, with functional compat ahead of deferred Gate-2 ratio
work.

## Remaining / next (forward-looking)

The *Now*-adjacent slice is the drop-in compat-binary path; full detail in
`backlog.md`, `docs/design/compat-binary-install-and-arity.md`, and the
dev-tool usability floor note.

1. **CB-4u functional tool blockers.** Keep sweeping for newly surfaced
   compat-tool functional gaps now that the IEx prompt hang is closed.
2. **Drain the v0.6-IN BIF/OTP-surface backlog** after the drop-in tool path
   is no longer hiding missing surfaces.
3. **Push both mains** (DREAM + erly), respecting the erly/DREAM
   atomic-landing discipline for any trait-shape commit.

## v0.6-IN worklist (ranked)

The parallel-fan-out driver. Ranked biggest/hardest first. This is an INDEX --
full detail lives in `backlog.md` at the named section anchor (no duplicated
descriptions). Gate: **CT** = `cargo test --workspace` (+`cbeam_peer`); **ACC** =
`just acceptance` / 2-node-daemon / liveview; **ERLY** = erly worktree; **DOCS**.
Effort: S/M/L/XL. Every lane writes a FAILING-FIRST test and confirms it fails on
origin before fixing (a passing failing-first = already-fixed -> groom, don't
double-fix). `[*]` = a code lane is already in flight.

### T1 -- keystones (gate the headline)
1. Chain A `file_server_2` sole front door (erly `get_until` + retire intercept) -- [ERLY+ACC | L] -- `## Application / OTP`
2. Phoenix.Tracker.Shard 3-daemon noproc race -- [ACC | L] -- `## pg`
3. Minor/major-GC young/old-limit runaway (latent) -- [CT | L] -- `## GC + reduction model`
4. user_drv interactive edit-chord differential + job-control verify `[*]` -- [ACC | S] -- `## Observability / introspection` -- stack SHIPPED (OTP user_drv/group/edlin on the prim_tty NIF surface); residual coverage only, no longer headline-gating
5. rpc:call/4 end-to-end + dist group-leader I/O routing -- [ERLY+ACC | L] -- `## Distribution`

### T2 -- substantial, mostly CT
6. pg per-scope host-isolation BIF-dispatch wiring -- [CT/ACC | M] -- `### BEAM-compat divergences`
8. native-record repr (`Repr::NativeRecord`) + put_record/6 -- [CT | XL, trigger-gated] -- `# Concrete v0.6-IN`
9. inet recv packet named modes / `{mode,list}` / active delivery `[*]` -- [CT | M] -- `### BEAM-compat divergences`
11. code-server boot-preloaded protocol registry `[*]` -- [CT | M] -- `## Code loading`

### T3 -- 2-node / cluster difftests to add (ACC)
17. pg dist-acceptor-wire oracle + `Signal::Down` cleanup -- [ACC/CT | M] -- `## pg`
18. LiveDashboard OS-data web-boot smoke -- [ACC | M] -- `## Observability / introspection`

### T4 -- medium code/wire (CT)
19. pg demonitor/2 self-mailbox flush -- [CT | M] -- `### BEAM-compat divergences`
20. export dual-source-of-truth (`function_exported/3`) -- [CT | M] -- `### BEAM-compat divergences`
21. process-flags stored-but-ignored audit -- [CT | M] -- `## Process model + signals`
22. fprof `return_to`/`{cp}` + IP-tracer port wiring -- [CT/ACC | M] -- `## BIF surface gap-fill` / `## Observability / introspection`
23. system_profile event hook points -- [CT | M] -- `## Production monitor hooks`
24. zlib:deflateParams/3 stream continuity -- [CT | M] -- `### Stdlib coverage gaps`
25. native coverage BIFs (`code:coverage_*`) -- [CT | M] -- `## Stdlib BIFs`
26. `.erlang` startup file (Chain C) -- [ACC | M] -- `## Compat-binary tree`
27. code_change/3 in hot reload -- [CT | M] -- `## Application / OTP`
28. rex gen_server auto-start on dist boot -- [ACC | S/M] -- `## Compat-binary tree`
29. ERTS break-menu info keys -- [CT | S/M] -- `## Observability / introspection`
30. mix test meck/`code:load_binary` + telemetry -- [ACC | M] -- `# Migration documentation`
31. erts_debug:flat_size big-map HAMT residual -- [CT | M] -- `## Term representation`
32. allocation-pressure per-BIF GC budget -- [CT | M] -- `## GC + reduction model`

### T5 -- small / cleanup (CT), parallel filler
33. fun `erlang:halt/0` via native HO BIF flush-drain -- [CT | S] -- `### BEAM-compat divergences`
34. `*_existing_atom` `.beam` end-to-end differential -- [CT | S/M] -- `### BEAM-compat divergences`
35. dynamic-apply Steps 3-4 residual -- [CT | S] -- `### BEAM-compat divergences`
36. inet strict-unknown-option flip -- [ACC | S] -- `### BEAM-compat divergences`
37. inet `+fnl`/`+fnu`/`+fna` warning-mode suffix -- [CT | S] -- `### BEAM-compat divergences`
38. re `{offset,N}` option -- [CT | S] -- `### Stdlib coverage gaps`
39. process_flag(error_handler) Elixir coverage -- [CT | S/M] -- `## Process model + signals`
40. old-gen initial capacity (BEAM starts at 0) -- [CT | S] -- `## Arena`
41. dispatch-trace consolidating helper -- [CT | S] -- `## Observability / introspection`
42. crash-report stacktrace depth/shape (investigate) -- [CT | S] -- `## Observability / introspection`
43. -eval/escript boot-tail stacktrace fidelity -- [CT | M] -- `## Observability / introspection`
44. retire put_chars/setopts/getopts intercepts -- [CT | S] -- `## Stdlib BIFs`
45. daemon banner `NodeTerminated` eprintln gating -- [CT | S] -- `### BEAM-compat divergences`
46. workspace Cargo version 0.4.0 bump -- [CT | S] -- `### BEAM-compat divergences`
47. bindings-aware oracle assertion + centralize test-fixtures dep -- [CT | S] -- `### Test-infra + oracle discipline`
48. sequential_trace_token live 5-tuple -- [CT | L] -- `## Process model + signals`
49. SASL reports + logger_olp full smoke (Chain A) -- [ACC | M] -- `## Observability / introspection`
50. reconnect backoff for `reconnect_dropped` -- [CT | S] -- `## Distribution`

### Fan-out grouping (non-conflicting lanes)
- **dreamvm-gc/term**: 3, 7, 31, 32, 40 (term-rep #7 SERIALIZES -- one at a time)
- **dreamvm-bif-inet/network**: 9, 16, 36, 37
- **dreamvm-bif-pg/host-runtime**: 6, 17, 19 (+ #2 tracker = own hard lane)
- **dreamvm-interp/sched (signals)**: 20, 21, 33, 34, 35, 41, 42, 48
- **dreamvm-cli/boot (App/OTP)**: 11, 26, 27, 28, 29, 43, 45, 46
- **observability/trace**: 12, 22, 23, 25
- **distribution/cluster (ACC)**: 13 -> 14/15, 5
- **erly worktrees**: 1 (`get_until`), 5 (rpc), 6 (cross-node scope tag)
- **test-infra**: 10 (loom), 47

Excluded (principled scope, NOT this worklist): the two scheduler run-queue
ordering FIDELITY items, B1/`net_kernel` + mnesia oracle residuals, the liveview
env-degradation entry, and the `# v0.6-CONTINGENT` / `# v0.6-OUT` / v0.7-perf tail.

## Last completed

**`+W` error_logger warning-map flag (BEAM-compat).** A rigorous re-verify of
three "deferred-with-reason" residuals found `+W` was MIS-CATALOGUED as a
deferred "driver warning knob" -- it is actually the `error_logger:warning_map/0`
flag (`erl_init.c case 'W'` -> `erts_error_logger_warnings`). DREAM hardcoded
`warning`; OTP returns `error`/`info`/`warning` per `+W e|i|w`. Fixed: renamed the
mis-named `driver_warning` -> `warning_map` through `dreamvm-config`, threaded the
parsed flag into a `dreamvm-logging` process-global the BIF reads. Pty-free
single-node differential `dream_warning_map_flag_diff` byte-matches OTP (verified
myself empirically too, force-fresh binary); gate 0, workspace FAILED=0 (616). The
other two residuals re-confirmed SOUNDLY DEFERRED with evidence: user_drv wcwidth
(OTP uses libc `wcwidth`, NOT UAX#11/`unicode-width` -- byte-match needs a libc
FFI / ADR-0021 decision, the backlog's proposed remedy was wrong, now corrected);
ERTS break-menu state keys (all six dump VM-internal sizes that differ in kind
from DREAM's Rust IR -- cannot byte-match).

**escript / `-eval` boot-tail stacktrace fidelity (BEAM-compat).** A caught
stacktrace in an escript / `-eval` bottomed out at DREAM's internal
`{dreamvm_boot_driver,handle_apply,3}` / `eval_script` (and an extra
`{erl_eval,do_eval_str,1}` on `-eval`) where OTP shows `{init,start_it,1,[]}` /
`{init,start_em,1,[]}` / `{init,do_boot,3,[]}` (`erts/preloaded/src/init.erl`).
Fix: `rewrite_boot_driver_tail` at the `build_stacktrace_term` seam substitutes
the faithful `init` tail when a boot-rooted process's frame vector bottoms out at
the driver tail (spawned/`proc_lib` processes untouched; serves both a caught
`Stack` and `current_stacktrace`). Two real differentials
(`dream_escript_boot_tail_stacktrace_matches_otp`,
`dream_erl_eval_boot_tail_stacktrace_matches_c_beam`) byte-match OTP; RED->GREEN
on a force-fresh binary; the undef differential (same seam) unregressed; gate 0,
workspace FAILED=0 (615).

**Tail-call `undef` stacktrace omits the tail-caller frame (BEAM-compat).** A
tail call to an undefined function (`call_ext_only`/`call_fun_last`/apply-last)
reuses the caller's CP, so by the time the missing callee raises `undef` the
tail-caller is gone from the stack -- C BEAM omits its frame; DREAM kept it. DREAM
already synthesizes the missing-callee top frame `{Mod,Fun,Args,[]}` correctly and
the non-tail caller frame correctly; ONLY the tail-caller retention diverged. Fix:
`Exception::omit_raise_site_frame` flag set at tail-dispatch sites, honored by
`build_stacktrace_term`. Real escript differential
(`dream_escript_undef_stacktrace_matches_otp`) byte-matches OTP across
call_ext/call_ext_only/missing-export/apply2/apply3/call_fun_last + the uncaught
exit reason; unit regression; gate 0. (PROCESS NOTE: I first WRONGLY rejected this
correct fix -- I tested a worktree binary I had not force-rebuilt and read stale
pre-fix bytes; corrected after a lane pushed back + I re-tested force-fresh. See
[[feedback_unit_test_vs_real_otp_differential]] -- the stale-binary trap gives
false NEGATIVES too.)

**`op_trim` GC hygiene + proper-tail-call surface bounded.** A follow-on probe of
the tail-call/fusion vein confirmed ALL other proper-tail-call cases are already
correct (intra/cross-module tail calls, tail `apply/2,3`, tail BIFs -- each flat-
in-N space + clean stacktrace, ops.tab cross-checked) -- `call_fun_last` was the
lone outlier. It found + fixed one ADJACENT space gap of a different shape:
`op_trim` only moved the `y_top` watermark, leaving dropped slots populated, so
under the copying collector (roots the whole live y_stack) a trimmed-away term
stayed pinned as a live root -- divergent from OTP's `i_trim` which physically
releases the words. Fix mirrors `op_allocate`'s grow-clear (nil the shrunk slots);
regression test `trim_clears_dropped_slot` RED->GREEN; GC rootset under
unsafe-arena green, workspace FAILED=0 (615). (Residual: the conservative
full-X-bank / whole-y_stack rootset scan is a documented C6/C9 v0.7 exact-rootset
perf lever, not a correctness gap.)

**Proper-tail-call fusion for fun calls in tail position (correctness + space).**
DREAM lowered a tail-position fun call (`call_fun | deallocate D | return`) to the
NON-tail `CallFun`, pushing a caller `ReturnFrame` where C BEAM's loader fuses the
triple into `i_call_fun_last` (`emu/ops.tab`). Two OTP-29-verified consequences:
(1) a spurious extra frame (e.g. `{gen,do_for_proc,2,_}`) in every crash report /
`process_info(current_stacktrace)` through a tail fun call -- now byte-matches OTP;
(2) a SPACE leak -- a 2M/20M-iteration tail-fun loop held ~840 MB growing with N,
now ~310 MB FLAT in N (O(N)->O(1), a real correctness fix, not cosmetic). Fix: a
length-preserving lowering peephole `fuse_call_fun_last` -> new `CallFunLast`/
`CallFun2Last` ops through DREAM's existing tail machinery (deallocate, no frame
push, tail dispatch). Failing-first `.beam` fixture (`call_fun_last_stacktrace`,
OTP oracle `clean` vs pre-fix `leaked`) + 4 IR unit tests; gate 0, workspace
FAILED=0 (615), `just acceptance` FAILED=0 (22, Phoenix = closure-heavy). (The
backlog's specific gen_statem 2-frame crash-report sub-claim was confirmed STALE
= genuine OTP shape; dispatch-trace + SASL residuals confirmed stale/deferred.)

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
- **`apply_fun` external-fun trap path -- DONE.** Multi-item
  `ets:foldl/foldr` (and the native lists/maps HO BIFs) now trap+resume
  across every item: `ApplyFunContinuation::EtsFold` carries the
  iteration state, `resume_ets_fold` re-`setup_closure_entry`s the next
  item, and a `.beam` callback that parks on a `receive` parks+resumes
  per item. Proven by `dreamvm/tests/ets_foldl_receive_park.rs`
  (5 items, 5 park+resume cycles) and `ho_bif_preempt.rs`. The sync
  fallback remains only for callbacks `setup_closure_entry` cannot lay
  out (native-BIF MFAs run inline / unloadable modules), which cannot
  park anyway.
- **Multi-scheduler residuals.** Cross-table process migration
  mid-flight is NOT wired (the `Stealer` seam is in place; the
  migration-FIFO-flush loom harness is owed), and the per-seam loom
  harnesses named in ADR 0014's DoD still owe coverage. Ports pin to
  their owner scheduler until migration lands. See
  `docs/design/multi-scheduler-runtime.md`.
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
