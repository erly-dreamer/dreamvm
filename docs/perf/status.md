# Performance status -- current measured state

> **v0.7.0 CUT (2026-07-11).** The cut binary re-baseline + full validation is
> `docs/perf/runs/v0.7-cut-2026-07-11.md`. Default allocator is now jemalloc
> (ADR 0028 increment 1): the compute board is unchanged (fib 0.99, mutual 1.03,
> tailchain 0.60; ring/gen_server slightly improved), and the term-churn rows
> banked the jemalloc win (etf 3.60->3.26, timer ~3.0->2.73 ins). The
> ADR-0023-amended ship gate (1.5x-class + the named-residual exception list) is
> met; the residuals (ring, gen_server, sieve, mix-compile, binparse, counters,
> etf, socket-list, timer) are each owned by a LANDED design and land
> v0.8-parallel / v0.9. Numbers below predating the cut inherit that run-doc.

The single living record of DREAM's CURRENT measured performance vs C BEAM
(OTP 29.0.1). Updated in place on each re-measurement; older dated snapshots are
not kept (git history has them). This doc is EVIDENCE/numbers only. The separate
homes:

- **The bar (target + discipline):** `docs/stewardship/performance-bar.md` +
  ADR 0019/0020 (v0.6 = perceptible LATENCY on real interactions, a REPORT not a
  gate; the dispatch-ratio is v0.7).
- **The levers (analysis + path-to-parity):** the owner crate docs --
  `docs/crates/dreamvm-interp.md` ("Gate-2 dispatch performance"),
  `docs/crates/dreamvm-jit-cranelift.md` ("Current state -> Gate-2"),
  `docs/crates/dreamvm-sched.md` ("Gate-2 parallelism -- R6").
- **The decision:** ADR 0017 (JIT Tier 2 deferred until narrow-`Term` landed --
  a template JIT over a boxed `Term` buys only ~2x; specialization needs the
  narrow word *first*). That precondition is now MET (the `Term` flip shipped),
  so for v0.7 the JIT is the live dispatch lever, not a deferred one
  ([[experiments/jit-tier2]]). ADR 0018 (the interpreter dispatch levers are
  exhausted), ADR 0013/0014 (the substrate program), ADR 0023 (the v0.7 bar).

> Convention: ratio = DREAM / C BEAM, **lower is better; <= 1.5 PASSES**; "46x"
> means DREAM is 46x slower. All numbers are verbatim from the committed rigs
> (`scripts/perf-throughput.sh`, `-spawn-rss.sh`, `-cold-start.sh`,
> `-dist-throughput.sh`, `-phoenix-liveview-load.sh`); no fabricated numbers.
> The application-latency aggregate run owed by earlier revisions of this doc
> has now been taken on the steward-cleared dev box. See
> `## Application-latency aggregate gate`.
>
> **`perf` works in-sandbox (updated 2026-07-08):** user-space sampling and
> hardware counters are available. Use `perf stat -r 5 -e
> cycles,instructions,branches,branch-misses` for A/B validation on the busy dev
> box, then use sampled profiles for attribution. Frame-pointer attribution
> (`RUSTFLAGS=-Cforce-frame-pointers=yes` plus perf call graphs) remains the
> primary way to locate hot allocations and `from_iter` rows.

## v0.7 status -- OTP-parity progress (2026-07-05)

**v0.7 = FULL OTP PARITY under a NO-SURPRISES bar** (anything a standard OTP 29 build
does, DREAM does too -- no `notsup`/`badarg`/stub where the reference succeeds).

**BEHAVIORAL-PARITY SURFACE VERIFIED-CLOSED (2026-07-05).** The OTP-parity gap-closure
build program the 2026-07-04 revision of this section listed as "remaining" is DONE:
the NIF surface is complete (socket/net, exotic crypto behind ADR-0026 `+C`, ssh,
native-records, zstd-streaming, erl_tracer, jiffy, re behind the libpcre2 ADR,
mnesia_frag, runtime_tools) + the real-world NIF-package tests pass. A latent-gap sweep
confirmed `cargo xtask bif-gap-sweep` is ZERO (sole out-of-domain residual
`wxe_util:queue_cmd/16`) and no hidden ssh-class gaps; the 3 gaps it found are all
resolved (dist_exit_link creation-fix, both ssh gaps closed by the general
active-mode-framing fix, rolling_upgrade_2pc re-classified NORTHSTAR = cross-node 2PC
is DREAM-beyond-BEAM). The DEEP SUBSTRATE that earlier revisions called "documented-
blocked" was BUILDABLE and SHIPPED: message_queue_data=>off_heap fragments, mid-run JIT
preemption, `+stbt` real CPU-affinity + full topology/7-spread-order/`cpu_topology`
parity (byte-identical to OTP), the multi-scheduler `statistics` run-queue/active-task
keys, `schedulers_online` surplus-thread parking, and busy_dist_port TRUE process-
suspend (ACTIVATED -- the accumulating erly producer flip is live; erly main advanced).

**Serving steal-ON now core-scales -- the last open scheduler item is CLOSED (2026-07-05,
`f2fa70a7`).** The ~1/36k orphaned gen_call reply (driven through 15 hops) was a spurious
`noproc` DOWN for a live migrated `{alias,demonitor}` monitor target -- monitor routing
trusted the pure `id%N` resolver over the inbox directory (the fix that landed for alias
REPLY routing, never applied to the monitor SIGNAL); fixed by directory-authoritative
monitor routing. `serving_steal_enabled()` defaults ON; serving scales 1584 -> 7562 rt/s
at +S4 (4.77x off the +S1 floor -- the full curve is in the R6-scheduler section).
Validated: saturation gate 5/5, full-workspace 727/0, acceptance 23/0. The perf-half is
a REPORT (ADR 0019/0020/0023). The compute dispatch cliff (the interp-vs-BeamAsm-JIT ratio, the
co-equal perf lever) is measured below -- a report, the JIT/dispatch-encoding work.
Beyond v0.7: erly-NORTHSTAR convergence (dist-pool, cross-node 2PC) is post-v0.7.

Numbers below are the 2026-07-05 re-measurement on the final main binary (no regression
across the v0.7 flip/substrate batch).

### SHIPPED -- the v0.7 headline (on main)
- **NIF native-code track (ADR 0025):** BifReturn->NativeOutcome boundary, registry
  unification, typed conversion, resources round two, dirty scheduler; `zstd`
  (compress/decompress) the first differentially-validated consumer. C-ABI
  permanently out. `experiments/nif-abi.md`.
- **`unsafe-jit` DEFAULT-ON (ADR 0024):** self + mutual recursion native; Tier-2
  fixnum arith/comparison/Y-operand fast paths. Opt-out = pure interpreter, CI-covered.
- **PGO release recipe (`just release-pgo`):** ~11-22% over plain release; the PGO'd
  JIT binary beats the plain interpreter on pure message-passing.
- **R6 compute half (steal-on-idle DEFAULT ON):** flat +S compute curve; the +S8
  regression (trace-gate Arc RMW) fixed; monotonic to +S16.
- **Compute microbenches off the interpreter floor:** fib 16.1x (was 70x; now JIT-native),
  sieve ~9.1x, factorial 0.36x (faster). 2026-07-05 re-measure, no regression. See the table.
- **Multi-scheduler substrate (2026-07-05, all SHIPPED):** message_queue_data=>off_heap
  fragments (C4-arena, per-message marker, ASan-clean); mid-run JIT preemption (yield-safe,
  equivalence-proven); `+stbt` real CPU-affinity + full topology/7-spread/`cpu_topology`
  (byte-identical to OTP); `statistics` run_queue_lengths/active_tasks/totals on real
  per-scheduler state; `schedulers_online` surplus-thread parking (default-safe); busy_dist
  TRUE process-suspend ACTIVATED (accumulating erly producer, fast-path 4.4us/send).

### CORRECTNESS HARDENING (the shipped-default config is now safe)
v0.7 ships moving collector (`unsafe-arena`) + `unsafe-jit` + N=CPU multi-scheduler as
the DEFAULT. This cycle closed the memory-safety + FIFO gaps that config exposes.
- **arc-A UAF class -- CLOSED.** Any Term stored in process-independent state must be
  off-heap-detached + atomic. Fixed across the cycle: ETS `tid_term`, `system_monitor`/
  `system_profile` opts, and (this batch, THIRD STRIKE) the three `system_flag`
  trace-config statics (cpu_topology / error_logger / system_logger). ASan-validated
  RED->clean (heap-UAF at `term.rs` raw_word via the read-back compare); a PERMANENT
  monitor/profile/logger-enabled ASan-matrix slice (`rigs/trace_config_uaf.escript`)
  now guards all five stores -- the slice compute/serving/ETS rigs never reached, which
  is how three of this class hid. Workspace grep confirms no other static-Term site.
  `serving-multisched-stall.md` THIRD STRIKE.
- **R6 cross-scheduler FIFO (ADR 0022) -- CLOSED, both paths.** The co-residency-flip
  per-sender FIFO break is fixed for message AND signal delivery (ingest-before-push the
  migration-stable producer, N>1-gated, +S1 byte-identical). Fold order nailed (messages
  + non-kill signals share one arrival deque -> ['m','s']; kill preempts via the hi-pri
  lane). ADR-0014 loom DoD green (7 scenarios incl. mixed msg+signal); mnesia
  contended-txn steal-on byte-matches OTP. `serving-multisched-stall.md` SEAM REPAIR.
- **K-A 5f node-global introspection (already on main):** is_process_alive/1 is
  node-global (`dreamvm-process/live_set.rs`); cross-process process_info/2 routes to the
  owner via the IntrospectRequest/Reply primitive. Closed the N>1 logger is_process_alive
  {badmatch,false} handler-death class (test un-ignored + green at N=2).
Net: moving-collector + N>1-default is memory-safe + FIFO-correct on main.

### CLOSED since the 2026-07-04 revision (were listed deferred; now done)
- **Old-heap-discard-on-major GC divergence -- CLOSED** (gc_info differential now
  OTP-faithful, the consumer alloc_pressure/hibernate asserts flipped to OTP shape).
- **EEP-76 priority messages -- CLOSED** (full N>1 cross-sched + priority
  monitor/link/exit + dist encode/decode).
- **ssh reader-starvation -- CLOSED** (was a MISDIAGNOSIS; the real cause was
  the general active-mode framing bug, and the same framing fix closed the ssh reverify AND
  the ssh-client-vs-foreign-daemon handshake, verified 19/19 vs a real OTP sshd).
- **+C time-warp mode -- done**; **native-record repr -- done** (full interp + JIT).
- **R6 SERVING steal-ON core-scale FLIP -- DONE (2026-07-05, `f2fa70a7`).** The ~1/36k
  orphan was a spurious `noproc` DOWN for a live migrated `{alias,demonitor}` monitor
  target (monitor routing trusted the pure `id%N` resolver over the inbox directory);
  fixed by directory-authoritative monitor routing. `serving_steal_enabled()` defaults ON.
  Serving now core-scales (1584 -> 7562 rt/s at +S4, 4.77x -- see the scale-out table in
  the R6-scheduler section). Validated: saturation gate 5/5, full-workspace 727/0,
  acceptance 23/0. The 15 hops are in `serving-multisched-stall.md`.

### DEFERRED / OUT-OF-v0.7 (genuinely not v0.7 blockers)
- **io_uring / dist small-msg RTT** (~1.46x near-bar, DREAM lever rejected, erly-owned);
  the compute **dispatch cliff** (the JIT/dispatch-encoding lever, the co-equal perf half,
  measured below); erly-NORTHSTAR convergence (post-v0.7). `investigate-later.md`.

### RETIRED AS STALE (verify-first confirmed already-satisfied)
The verify-first sweeps confirmed the parity-tail is already-satisfied on main; the
BEAM-shaped parity backlog (v0.6's gate) stays EMPTY. This cycle: pg per-scope
dispatch (wired) + pg demonitor-flush (already bytecode); fprof return_to (gate
already OTP-correct); system_profile runnable_procs (edge-triggered); Tracker.Shard
(fixed + regression-guarded by `cluster.rs`); seq_trace_token (full OTP 5-tuple,
`process.rs`); reconnect backoff (exponential, `node.rs`). Real-fix-landed alongside:
coverage BIFs (-> OTP badarg), error_handler module-not-found, backtrace_depth=0 floor.

### REMAINING BEFORE CUT
1. This batch's validation green (full workspace + `just acceptance`).
2. Re-run the perf meter on the final cut binary; refresh the tables below.
3. Tag.
(#5 rpc/erpc GL leg is already satisfied on main -- a newer, more-correct committed
differential test `rpc_io_redirection_diff.rs` [3-probe GL identity] + the companion
`remote_group_leader_io_sync_diff.rs`; only the separate `-remsh` pty leg remains,
deferred.)
No category-1 surprise remains.

---

## Message-passing hot path (`docs/perf/rigs/pingpong.escript`, +S1) -- 2026-07-02

The `pingpong` exit-criterion class (two processes exchanging 400K messages,
single scheduler -- pure dispatch + send + mailbox + process-table cost) profiled
and cut **2.75x** this session: **4686ms -> ~1700ms (28x -> 10.4x off OTP's 167ms)**.
The `perf`-attributed wins: the trace-gate Arc RMW, ProcessTable + pool
pid-keying (node-`Atom` SipHash was ~45% of CPU), the run-queue scrub gate, the
system_profile per-schedule gate, indexed pending-work drains, inline
small-tuples (`Boxed::Tuple(SmallVec<[Term;4]>)`),
and the `which()` loader fix. The `pending_dist_link_exits` single-node leak is
**FIXED** (accumulated on the escript/boot_executor path; gated on the node being
distributed) -- this also closed the `get_mut_with_pending_dist_roots` per-slot
GC-rootset fold it fed. Remaining structural: `Dispatcher::run` dispatch cost (the
JIT -- see `experiments/jit-net-win.md`) and the arc-A atomic `Arc<Boxed>` refcount
(`experiments/arc-a-refcount.md`, the top non-dispatch cluster on the gen_server
app profile). See `investigate-later.md`.

## arc-A per-box refcount (shipped 2026-07-02)

Boxed-term clone/drop no longer pays an atomic `Arc` RMW for PROCESS-LOCAL boxes (non-atomic `Rc`); only SHARED-cross-thread boxes (module literals + off-heap ETS/persistent_term) stay atomic `Arc`, via a per-box bit-48 tag. Validated UB-critical (four multi-scheduler ASan stress rigs clean at -S8; workspace 632/0; differentials byte-identical). Message-passing ~2-4% (pingpong 1700->1670, gen_server 3652->3496); modest because atoms/literals stay atomic -- scales with process-local non-atom box density. `experiments/arc-a-refcount.md`.

## The 4-lane parallel batch (merged 2026-07-02, consolidated quiet-box A/B)

Four parallel worktree lanes integrated + validated as one batch (workspace
635/0, unsafe-jit suites green, recursion tests green under the moving
collector, `just gate` clean). Interleaved min+median A/B
(`scripts/perf-ab-interleaved.sh`), pre-batch vs post-batch binaries:

- **JIT non-tail self-recursion (Shape-1 unwind-to-interp) -- the headline.**
  `fib(32)`: pre-batch JIT 657ms median (NEUTRAL vs interp 632 -- the
  documented recursion cliff) -> post-batch JIT **418ms = 1.57x**, interp path
  untouched (626). The JIT compute win now extends to recursive code.
  **Same-evening follow-on (increment 1b): Tier-2 Y-operand inline loads
  landed -- fib(32) 418 -> 274ms, another 1.53x; CUMULATIVE 657 -> 274 = 2.4x
  from the morning's cliff-neutral state.** Remaining headroom: the burst
  cadence sweep and mutual recursion (increment 2).
  `experiments/jit-recursion-deopt.md`.
- **Binary u64 bit-field fast paths**: extract ~19-67x per field on the
  criterion meter (1134ns -> 24ns at 64 bits), construct ~1.7-3.6x;
  OTP-pinned fixture + exhaustive fast-vs-BigInt property matrix.
  `experiments/binary-u64-fastpath.md`.
- **Hot papercuts** (10 items: signal_count O(1), wakeup-buffer reuse, GC scan
  scratch, io_reply gate, pid-clone, map multi-key, trace-sync fold, ...):
  pingpong 400K escript interp 2229 -> 2196 (~1.5%); gs_pingpong a wash within
  noise. Small but real; the value is also the removed per-slot O(n) scans.
- **Const-generic `run<const JIT: bool>` split + native-exec-density flip:**
  mechanism verified (msg-passing processes settle JIT=false; compute stays
  enabled; recursion unwinds count as native activity), 0-byte binary delta,
  and the JIT-vs-interp msg-passing gap NARROWED but did NOT zero: pingpong
  escript 9.3% -> 7.9%, gs_pingpong 5.6% -> 4.1% (this session's binaries).
  **Same-evening resolution (attribution rounds 1+2, `jit-net-win.md`):
  the residual was NEVER dispatch-loop code -- it was the hook prelude's
  speculative X-bank growth taxing the per-slot C4 rootset walk of every
  hook-touched process. Fixed (lazy growth inside the hook, only when native
  code runs): pingpong gap to interp now ~3.2%** (9.3% this morning). The
  ProcessImpl-layout hypothesis was probe-refuted along the way. Remaining
  ~3%: re-attribute only if the default-on bar demands it.
- **Holds:** gc_stress Tier-2 loop 448 -> 440 (intact), parscale JIT 793 ->
  786 (intact).

## RESOLVED: `unsafe-jit` is DEFAULT-ON (ADR 0024, 2026-07-02)

The question below is DECIDED: the shipped `dream` binary runs the JIT.
Evidence gate met same-day: compute multiples (1.64x parscale / 6x gc_stress /
2.56x fib), the compiled-subset 4-part correctness gate, the FULL acceptance
battery 0-FAILED on the JIT binary, and the residual characterized by three
attribution rounds as ~2-3% uniform binary-carrying cost on pure
message-passing (shape-identical profiles, +1.9% task-clock, no attributable
symbol). Opt-out: `--no-default-features --features
unsafe-arena,embedded-otp,embedded-elixir` (CI keeps it green). Flip
validation: gate clean under the new default, workspace 635/0, opt-out
builds. **And the carrying cost is now ERASED for release artifacts: the
`just release-pgo` recipe (`experiments/pgo-release-build.md`) trains on the
committed rigs and lands ~11-22% over the plain release (pingpong 2295->2043,
fib 285->222, gs_pingpong 4408->3781) -- the PGO'd JIT binary beats even the
plain INTERPRETER build on pure message-passing.** The section below is the
decision trail.

## The JIT default-on question (`experiments/jit-net-win.md`) -- 2026-07-02

`unsafe-jit` is the INTENDED default once proven a net win. Quiet-box A/B (both
binaries incl. arc-A): **compute 1.64x FASTER (robust; parscale 4526->2753); the
message-passing regression was ~5-7% but is now ~2% after the JIT skip-bitmap
landed** (per-module `OnceLock<Arc<[AtomicBool]>>` on `DreamModule` -> the per-call
skip check is one relaxed atomic load, replacing the thread-local
`RefCell<HashSet>+FxHash`; ~2-3% recovered, 13-round interleaved A/B). **NOTE the
compute win is LEAF-heavy only:** a fresh snapshot shows `fib` NEUTRAL under the JIT
(self-recursive -> runs in the interpreter, only leaves compile). The residual ~2%
message-passing gap is DISTRIBUTED dispatch-loop bloat (`cfg(unsafe-jit)` hook code
in the hot loop, no single hot symbol); the `#[cold]` outlining nudge was tried +
measured net-neutral, and a per-process runtime cold-hook gate was DISPROVED (mixed
workloads compile >=1 leaf). Two levers remain, both large: (1) the **recursion
deopt cliff** (`jit-recursion-deopt.md`) -- now the #1 JIT lever because it both
extends the compute win to RECURSIVE code (most real Erlang) AND is the default-on
correctness gate; (2) the **const-generic `run<const JIT: bool>` split** to zero the
~2% (a whole hook-free monomorphization; discovery problem unsolved). Full map:
`experiments/jit-net-win.md`.

## Compute microbenches (`perf-throughput.sh`) -- DIAGNOSTICS, not v0.6 gates

These are dispatch-isolating proxies; the oracle is BeamAsm-JIT, so the
comparison is interpreter-vs-JIT. Reported, not gated. Ratio = DREAM / C-BEAM
compute (lower is better); results matched on both VMs (no BEAM-compat
divergence). **Numbers below are the 2026-07-08 status rerun after the
runtime-BIF dispatch guard (`unsafe-jit` DEFAULT-ON, `REPS=11 WARMUP=1` via
`perf-throughput.sh` on this 32-core box).** Rows with sub-2ms C-BEAM compute
are noisy because a few milliseconds of DREAM startup-subtraction movement
dominates the ratio; focused A/B counters are the better change signal for
process-row tweaks. This is the plain release build, not the PGO build
(`experiments/pgo-release-build.md`).

**Row sizing (2026-07-09):** the `ring`, `sieve`, and `gen_server` status
workloads were resized in `perf-throughput.sh` to clear the sub-2ms
C-BEAM-compute floor-noise threshold -- `ring:run/2 1000 50000`
(`RING_K` 1000 -> 50000; `RING_N` unchanged, `ring.erl`'s `K` decrements
once per hop so hop count = `K`, not `N*K`), `SIEVE_N` 2000 -> 8000 (then
8000 -> 16000 on 2026-07-10 once the stack-overflow fix landed -- see the
sizing note below), and `GENSERVER_N` 1000 -> 10000. The table below IS
the resized-row baseline. Known follow-up: `tailchain` now needs the same
treatment (DREAM's raw time fell to the startup floor).

**`sieve` sizing note (updated 2026-07-10 evening).** The deep-recursion
stack-overflow crash (abort between N=9500 and N=10000) is FIXED: the
leaf-JIT recursion bounce now carries a native-stack red-zone guard
(`DREAM_JIT_STACK_RED_ZONE`, default 512 KiB; `docs/perf/runs/
sieve-overflow-and-alloc-2026-07-10.md`) that spills to the interpreter
instead of overflowing -- verified correct to N=100000 against OTP, with
a release-profile regression test wired as a dedicated preflight stage.
`SIEVE_N` is restored to 16000. The COST of correctness is a wall cliff
past the ~1200-native-level red zone where the recursion runs
interpreter-only: DREAM sieve wall is ~38ms at N=8000 (the old row,
IMPROVED by the drop-hook gate, -9.85% ins) but ~516ms at N=12000 /
~647ms at N=16000. The 63x N=16000 ratio below is therefore a
"newly-possible, correct-but-slow" row, not a regression of the old one;
the lever (unwind-spill to the heap yield state at the red zone instead
of NotCompiled) is queued as a wave-2 item.

Re-baselined 2026-07-10 LATE on the full-day integrated main
(`3ab52ca1`: waves 1-5 + AEAD/jiffy/bit-syntax-JIT/W3a/trap-seam/
3x GC de-quadratics/TLS-close/ssl-parity/HTTP-active/flatten-borrow),
REPS=11 on a genuinely QUIET box (load 2-3). **Six of nine rows run
FASTER than C BEAM on wall.** Full verbatim battery:
`runs/eod-battery-2026-07-10.md`.

| Workload | D-cmp ms | C-cmp ms | ratio (2026-07-10 LATE, quiet box) | status | Dominant cost |
| --- | ---: | ---: | ---: | --- | --- |
| ring | 34.62 | 15.89 | **2.18x** | FAIL | counters 3.39 ins; term-model + dispatch bound (the gen_server attribution applies) |
| sieve (N=16000) | 36.81 | 10.10 | **3.65x** | FAIL | was 24.83x this morning, 63x at dawn -- filter fix + native recursion + the GC de-quadratic family compounded; residual rides the term/dispatch programs |
| factorial | 224.92 | 654.73 | **0.34x** | PASS | DREAM faster (bignum) |
| fib | 42.18 | 54.29 | **0.78x** | PASS | DREAM FASTER on wall (counters 0.99 ins / 0.80 cyc -- BeamAsm parity) |
| gen_server | 71.70 | 11.51 | **6.23x** | FAIL | term-model bound (~18.3% clone/drop) + dispatch (~18.7%); the #59/#40/#58 program is the named lever (`genserver-machinery-2026-07-11.md`) |
| mutual | 7.56 | 11.72 | **0.65x** | PASS | DREAM FASTER on wall (counters 1.03 ins / 0.77 cyc) |
| tailchain (100M) | 76.32 | 105.39 | **0.72x** | PASS | DREAM faster (counters 0.60 ins) |
| callext | 17.70 | 29.02 | **0.61x** | PASS | DREAM faster |
| callext_bif | 13.30 | 32.78 | **0.41x** | PASS | DREAM faster |

Hardware-counter companion (`scripts/perf-counters.sh`, OTP pinned
`+S 1:1 +sbwt none`, per-VM boot subtracted, r=5, 2026-07-10 FINAL --
the box stayed busy through this re-baseline, so COUNTERS ARE THE
DETERMINATION for the wave-2 batch; the wall table above is the wave-1
evening run and gets its full re-run at the next quiet window. Wave-2
lane-level interleaved A/Bs (same-binary, same-load): callext -6.8%
ins / -18.1% cyc (inline epoch guard), ring -1.04% ins (wake hints +
receive-op borrow), R1b deterministic-negative-work (sub-noise
single-threaded). Read ins WITH cyc, never alone:

| Workload | ins ratio | cyc ratio | note |
| --- | ---: | ---: | --- |
| fib(37) | **0.99** | 0.79 | AT PARITY with BeamAsm (was 1.21 pre-wave-4b; fair native-resume) |
| mutual mf(40) | **1.03** | 1.04 | at parity (was 1.26) |
| tailchain(100M) | **0.61** | 0.74 | DREAM faster; stable |
| ring | **3.40** | 2.90 | first CLEAN row (RING_K resized 50000->750000; the old 3.64 rode an 83% OTP boot share) |
| gen_server | **8.89** | 7.53 | clean row (GENSERVER_N 100000->300000); machinery-bound, unchanged diagnosis |

(Table re-baselined 2026-07-10 post-wave-5 on `761ff12d` --
`runs/rebaseline-2026-07-10-post-wave5.md`. Busy box: ins is the
determination. Daemon front door, same run: fib 1.06 (was 1.40),
pingpong 9.5 (was 9.8), mixed 7.4 (was 7.6), all S-invariant.)

CAVEAT on earlier same-day claims: the 2026-07-09 morning cross-VM
counter comparison (fib "0.86x, faster than OTP") was BOOT-CONTAMINATED
-- whole-process counters with OTP's boot ~5x DREAM's instruction count.
The boot-subtracted truth is the table above (fib 1.21x). The counters
rig now enforces the subtraction and flags boot-dominated rows.

Macro sampler (`scripts/perf-macro.sh`, 2026-07-10 wave-2, wall, 3 rounds):

| Workload | DREAM med | C BEAM med | note |
| --- | ---: | ---: | --- |
| mix compile (plug_bandit app only) | 2.903 s | 0.403 s | **~7.2x (2026-07-10 FINAL, quiet box)** -- 8.3x -> 7.6x -> 7.2x across the day's waves |
| boot-to-halt | 0.013 s | 0.105 s | DREAM boots ~8x faster (single-binary bundle) |

WAVE-4a UPDATE (2026-07-10 FINAL, all integrated + gated): the gen_tcp
"deadlock" was TWO bugs, both FIXED -- a 10ms blind-sleep poll in the
boot-eval driver deaf to socket wakes (per-op gen_tcp cost 10ms ->
35-64us; the daemon/`dream run` paths were never affected) and
accepted sockets not inheriting the listener's explicit `{active,_}`
(a real hang from packet 1). The ssh reader-starvation entry in
known-limitations.md is DELETED (one leg closed earlier by the
active-mode framing fix, the other by this). Subsystem re-baseline on
the final binary: binary_parse 28.8x -> **22.3x** (in-place match
context + int-fast band/bor/bxor; residual = interpreter per-opcode
dispatch, the JIT bit-syntax lane), counters 18.6x -> **11.8x** (the
BIF built a fresh 16-shard AtomTable per call; orderings now
OTP-cited: counters `_nob`->Relaxed, atomics keep `_mb`->SeqCst),
etf/zlib/tls unchanged as expected. The ETF map-order finding was
adjudicated NOT-A-BUG (DREAM is always-canonical, byte-matching OTP
`[deterministic]`). ALLOCATOR EXPERIMENT: mimalloc/jemalloc behind
default-OFF flags; mimalloc wins every speed row (sieve -32% ins/-34%
RSS from GC-region churn, mix compile -7.1% ins, gen_server -3.2%)
with RSS costs on some rows; jemalloc confirms directionality and is
the leaner-RSS pick. The slab-pool lane is CANCELLED (the allocator
captures its ceiling at one-line risk). Flip decision packaged
separately (`runs/allocator-experiment-2026-07-10.md`); bulk socket
row re-sizing is now UNBLOCKED by the deadlock fix.

Daemon-shape baseline (`scripts/perf-daemon.sh`, FIRST baseline
2026-07-10: both VMs through their `erl -noshell -eval` front door at
matched +S, per-S boot baselines subtracted, OTP `+sbwt none`,
PINGPONG_N=400000 / FIB_N=36, r=5, busy box -- ins is the signal):

| Row | +S1 ins | +S2 ins | +S4 ins | reading |
| --- | ---: | ---: | ---: | --- |
| pingpong | 9.82 | 9.90 | 9.78 | INVARIANT across S: no cross-scheduler penalty (the R2 seam holds under a real pool); the gap is per-hop machinery |
| fib | 1.40 | 1.41 | 1.41 | compute control, flat; higher than the dream-run 1.21 because the erl front door carries more runtime |
| mixed (fib + pingpong co-resident) | 7.55 | 7.68 | 7.64 | co-residency costs ~nothing -- the R2a sanity signal |

The daemon baseline settles the attribution question: the process-row
gap in the production shape is MACHINERY (message copy, $gen_call
monitor/ref lifecycle, boxed-term alloc churn), not scheduling. That
is exactly what the wave-3 lanes attacked.

WAVE-3 UPDATE (2026-07-10, integrated + validated: partitioned sweep
9670/9670, acceptance 62/0): sieve native recursion mode LANDED --
sieve ins 0.35B/3.39B/4.09B at N=8000/12000/16000 (was
0.35B/5.01B/7.23B: -32%/-43% on the deep rows; residual = the
filter-shim 8192-cell fairness cap, adjudication queued); the
leaf-deopt module clone is now an Arc share (sieve-12000 -0.17% ins,
scales with module size); send/receive borrow discipline completed on
both interpreter and JIT sides (ring -0.17%; pid-clone removal
honest-neutral). Single-sched counters stable (fib 1.21, mutual 1.26,
tailchain 0.61, ring 3.63, gen_server 9.12).

SUBSYSTEM FIRST-BASELINES (2026-07-10, `scripts/perf-subsystems.sh` --
the never-profiled surfaces; full table + attributions in
`runs/subsystem-baselines-2026-07-10.md`): FAIL-class = binary_parse
**28.8x** (boxed match-context + Rc churn per bit-syntax field; ~3000
ins/field vs OTP ~170), counters:add **18.6x** (per-op cost: fresh
`ok` atom per return + all-SeqCst; ratio identical +S1 vs +S4),
etf_roundtrip **5.4x** ins / 9.2x cyc (intermediate erly_etf tree
copy), socket list-mode **3.75x** (per-byte consing), timer churn
~2.7x (soft). PASS = zlib 0.91x (parity; section-A zlib levers
declined on evidence) and tls_record **0.58x -- DREAM's rustls
handshake FASTER than OTP's ssl**. PARITY FINDINGS: a gen_tcp
receiver DEADLOCK under sustained one-directional load (fix-now, in
the backlog; blocks bulk networking baselines; broader than
known-limitations.md scoped). The ETF map-order finding was
ADJUDICATED NOT-A-BUG (2026-07-10): OTP's plain atom-key flatmap order
is atom-INTERNING order (not reproducible even OTP-to-OTP); DREAM
always emits the canonical order that byte-matches OTP
`[deterministic]` for every class -- now test-locked
(`runs/etf-map-order-parity-2026-07-10.md`).

WAVE-4b/5 UPDATE (2026-07-10 late, all integrated + gated; per-lane
run docs dated 2026-07-10 carry the evidence -- counter deltas below
are the lanes' interleaved A/Bs, a fresh full-rig re-baseline is owed
at the next session start):

- FAIR NATIVE-RESUME landed default-on: callext -7.5%, fib -17.2%,
  mutual -14.0% instructions (the run_one per-continuation-slot ctx
  rebuild -- 12.3% of fib -- replaced by ~0.6% of world-quiet gate
  consultation). Row projections: callext ~0.70x (DREAM faster),
  fib ~0.97-1.0x (AT PARITY), mutual ~1.08x.
- Filter-shim fairness backstop: sieve 12000/16000 -83%/-79% ins (a
  permanent demotion cascade, fixed); sieve-16000 projects to roughly
  1.0-1.3x wall from 24.8x this morning and 63x at dawn.
- Term-native ETF codec: etf row 5.37x -> 3.60x ins.
- Cached constant atoms (immediate-atoms step-a): counters -3.5% (to
  ~11.4x; the residual is the boxed-atom term model, step-b staged).
- Socket bulk TRUTH (post-deadlock-fix): binary bulk 0.64x + TLS
  0.49x = DREAM FASTER; list-mode 4.83x is the sole networking gap
  (its P0 leak is now fixed and the batch-cons lever unblocked);
  passive buffered recv ~23us/op (min 6.6us vs OTP 4.7us).
- Per-opcode dispatch: binparse -11% net (to 22.0x), pingpong -2.1%.
- NIF floor: crypto hash 0.95x PARITY, zstd 0.41x FASTER, crypto AEAD
  28x GROSSLY-OFF (RustCrypto aes-gcm library gap; ring::aead lever
  -- LANDED next session: 28.35x -> **2.10x** ins on-main-confirmed,
  `runs/crypto-aead-ring-2026-07-11.md`; residual = the boundary
  payload-copy tax, its own lane), jiffy 3.0x/6.6x over budget
  (-- LANDED next session: **2.09x ins / 2.81x cyc** via
  borrow-encode + Term-native decode,
  `runs/jiffy-memory-churn-2026-07-11.md`; residual = the term-build
  arena seam, boxed_alloc 21.6%, the converged structural lane).
- TWO correctness P0s found + fixed the same day: the list-mode
  trap-result LEAK (RSS +88MiB/round -> flat; class fix, in-slot
  builds + region homing) and the eval-path trap wedge
  (store-before-wake slots in trap_io AND trap_io_build). NB the
  "latched-JoinHandle race" MECHANISM narrative was later CORRECTED
  by lane FP's direct tokio probe (the latch does not reproduce on
  1.52.3; the operative fix was the missing completion WAKE) --
  correction note atop `eval-path-wedge-fix-2026-07-10.md` +
  `trap-slot-unification-2026-07-11.md`. The residual file/pg
  producers + bounded spines LANDED next session via the unified
  slot+wake seam (one helper in bif-inet; file/pg were a promptness
  gap, never a hang).
- NEGATIVES that saved lanes: GC region retention evaporated
  post-filter-fix; the mimalloc adoption case is VOID on the
  re-baselined 2x2 (flat ~3% ins for +5-14% RSS + a C dep) --
  recommendation NO-FLIP, flags stay opt-in; RECURSION_SCC_MAX
  unlocks nothing (corpus-proven).

RE-BASELINE 2026-07-10 POST-WAVE-5 (`761ff12d`,
`runs/rebaseline-2026-07-10-post-wave5.md` -- the full-rig counters
run the wave-4b/5 close-out owed; busy box, ins = determination):

- CONFIRMED on real rows: fib **0.99** ins / mutual **1.03** /
  tailchain **0.61** (compute at-or-better than BeamAsm parity);
  daemon front door fib 1.06 / pingpong 9.5 / mixed 7.4,
  S-invariant; etf 3.71; socket binary 0.57 / TLS 0.49 / zlib 0.92.
- ROW-SIZE CORRECTION: several rows had gone boot-dominated and
  UNDER-measured the true ratios. Clean-row truths: **binary_parse
  ~35.6x** (not 22.3x), **counters ~15.2x** (not 11.8x), ring
  **3.40x**, gen_server **8.89x**. The lane DELTAS were real
  (interleaved same-binary A/Bs); the absolute ratios were
  size-sensitive. perf-counters.sh + perf-subsystems.sh defaults
  resized; the resized rows are the rows of record.
- socket list-mode is QUADRATIC in packet size (1210/1980/3535
  ins/byte at 200K/400K/800K packets; 40.7x at 1.2MB) -- charlist
  segment-append during frame reassembly suspected; #37 updated
  (fix = assemble-binary + single in-region build).
- TWO new findings filed: TLS bulk 768KB-record intermittent
  connection drop (~2/6 runs, OTP clean -- FIX-NOW #56; rig TLS row
  held at 256KB) and a start_timer insertion wall gap (#57) --
  RE-SIZED same day by lane TI's counter evidence: NOT blocking
  (0 context switches, flat across N); the wall gap was the raw
  `-eval` probe's erl_eval DOUBLE-INTERPRETATION tax (~33x DREAM vs
  ~2x OTP -- hits every raw-expression `-eval` micro-probe); honest
  compiled-fixture timer marginal is 2.17x (boxed-term churn ->
  #40/#59), the wheel itself 0.72% of the op, no timer fix
  warranted. METHODOLOGY RULE: size subsystem probes from COMPILED
  fixtures, never raw `-eval` loops.
  `timer-insertion-blocking-2026-07-11.md`.
- Wall rigs (throughput/macro) still owed on a quiet box; the
  allocator #42 mix-compile re-check rides that window.

SAME-SESSION LANDINGS ON TOP OF THE RE-BASELINE (each verified on the
main binary at integration): socket list-mode 40.7x -> **2.68x** ins
(the "quadratic" was a GENERAL GC bug -- reclaim_dead swept via
cell_at(i), O(cells^2/slab); fixed by the saw_boxed pure-list skip +
the O(n) Region::cells() iterator, merged; per-byte now flat;
sockets were only the poster child -- `socket-list-dequadratic-
2026-07-11.md` + `gc-micro-leads-2026-07-11.md`, cumulative sieve
-12/-16% from the same pair; the latent Cheney-scan sibling
quadratic is filed); crypto AEAD 28.35x -> **2.10x** ins
(ring::aead routing; residual = boundary copy tax #58); jiffy 3.04x
-> **2.08x** ins (borrow-encode + Term-native decode; residual = the
term-build arena seam #59); binary_parse 35.6x -> **~18x** ins (JIT'd
bs_start_match3/4 + bs_match walk + native band/bor/bxor in the
Tier-2 fast path; residual = the per-field shim_bs_match call,
single digits needs the decode inlined, #61); admission W3a Y-reg
tuple ops (corpus accepted 209 -> 389, fib/sieve no-regression at
the ~0.02% floor); the trap-completion slot+wake seam unified with
file/pg completion wakes + five spine rows closed; #57 timer
re-sized (not blocking -- the erl_eval raw `-eval` probe tax;
compiled marginal 2.17x feeds #40/#59). Run docs dated 2026-07-11.

**Runtime-BIF dispatch guard 2026-07-08:** ordinary process-BIF call sites no
longer clone X-register arguments into `try_intercept_runtime_bif` before
falling through to cached process-BIF dispatch. Focused `gen_server`
(`ping_pong_bench:run/1 100000`) moved mean wall time 792.4 ms -> 777.9 ms,
with cycles 3.8617B -> 3.8077B and instructions 10.8933B -> 10.7808B. The
fresh focused profile no longer shows `try_intercept_runtime_bif` or the
argument-Vec construction rows in the visible top set. A trace pending-flag
follow-up was rejected because it improved short-ring counters only marginally
while eroding the cleaner gen-server signal. Details:
`docs/perf/runs/runtime-bif-dispatch-guard-2026-07-08.md`.

**Small tuple direct construction 2026-07-08:** interpreted `put_tuple` no
longer builds a temporary `Vec<Term>` for common arities before converting to
the inline small-tuple representation. Arity 2, 3, and 4 tuple construction now
uses direct constructors in both the interpreter and JIT tuple shim. OTP's
`put_tuple2` writes the arity and elements directly to the process heap; this
matches that shape for DREAM's inline tuple payload. Focused
`ping_pong_bench:run/1 100000` median moved 790 ms to 780 ms, with cycles
3.8461B to 3.7757B and instructions 11.2934B to 11.1803B. Focused long-ring
median moved 76 ms to 69 ms, with cycles 316.171M to 307.250M and instructions
812.211M to 803.827M. Post-change clone work under `put_tuple` fell from the
visible 2.63% profile row to 1.09%. Details:
`docs/perf/runs/small-tuple-direct-construction-2026-07-08.md`.

**Monitor alias demonitor fast path 2026-07-08:** `monitor/3` now recognizes
the exact `[{alias,demonitor}]` option list used by OTP `gen:call` before
falling back to the full option parser. Focused `ping_pong_bench:run/1 100000`
mean wall time moved 777.0 ms -> 768.8 ms, with cycles 3.8062B -> 3.7999B
and instructions 11.1804B -> 11.1764B. Long-ring counters were noisy-positive
(310.066M -> 306.154M cycles), while `rec_mutual:mf/1 40` stayed neutral as a
JIT/body control. The fresh profile no longer shows `parse_monitor_opts` in
the visible no-children report. Details:
`docs/perf/runs/monitor-alias-demonitor-fast-path-2026-07-08.md`.

**Process BIF static index 2026-07-08:** `ProcessBifTable::lookup` no longer
allocates owned module/function strings for dynamic process-BIF fallback
lookups. The table now indexes static registry names by module, function, and
arity, keeping the cached direct-site `process_bif_index` contract unchanged.
Focused `ping_pong_bench:run/1 100000` mean wall time moved 776.3 ms ->
752.9 ms, with cycles 3.8204B -> 3.7179B and instructions 11.1764B ->
10.9485B. `ring` and `rec_mutual` were mixed on cycles and wall time but
retired fewer instructions/branches. Details:
`docs/perf/runs/process-bif-static-index-2026-07-08.md`.

**Scheduler continuation predicate gates 2026-07-08:** same-process
continuation admission no longer checks the IP-trace thread-local when no
IP-tracer port exists, and it reads the default-off msacc, scheduler wall time,
system profile, and system monitor atomics directly instead of crossing small
helper functions. Focused A/B moved `ping_pong_bench:run/1 100000` median
800 ms -> 788 ms, with cycles 3.9001B -> 3.8287B. Focused long-ring median
moved 73 ms -> 69 ms, with cycles 301.698M -> 299.223M. `mutual` timing was
mixed, but instructions moved 3.2060B -> 3.1998B. The full status table above
is correctness-clean and keeps the same FAIL set: `ring`, `gen_server`, and
`mutual`. Details:
`docs/perf/runs/scheduler-continuation-predicate-gates-2026-07-08.md`.

**Native sieve list-filter helper 2026-07-08:** OTP BeamAsm fuses common
list-match pairs and lowers `rem` through native arithmetic with generic
fallback; DREAM now recognizes the exact compiler-generated helper for
`[X || X <- Rest, X rem P =/= 0]` and runs proper fixnum lists in one native
helper. Focused A/B moved `sieve:run/1 2000` median 30 ms -> 26 ms and
`sieve:run/1 8000` median 73 ms -> 37 ms. Hardware counters on the status-sized
row moved cycles 76.002M -> 62.001M and instructions 231.414M -> 140.767M.
The full status run moved `sieve` from 8.78x FAIL to 1.42x PASS. Details:
`docs/perf/runs/jit-list-filter-rem-loop-2026-07-08.md`.

**Focused re-measure 2026-07-08 after resident local monitor/demonitor
disjoint access:** OTP's `gen:call` path creates an alias monitor, sends the
request, receives the alias reply, and then calls `erlang:demonitor(Ref,
[flush])`. DREAM now uses the packed local-pid keys plus `HashMap` disjoint
mutable lookup for resident local `monitor` and `demonitor` instead of removing
and reinserting the observer process. Paired A/B against the saved pre-change
release binary moved `ping_pong_bench:run/1 100000` median 796 ms -> 784 ms
and `ping_pong_bench:run/1 300000` median 2375 ms -> 2305 ms. Hardware counters
on the 100000 row moved cycles 3.952793B -> 3.888825B, instructions 11.504170B
-> 11.415046B, branches 1.995140B -> 1.983452B, and branch misses 2.139M ->
1.940M. The status-sized `gen_server(1000)` row stayed neutral in focused A/B
and remains startup-subtraction sensitive. Details:
`docs/perf/runs/process-monitor-demonitor-disjoint-2026-07-08.md`.

**Rejected process-row probes 2026-07-08 after resident monitor/demonitor:**
receive-candidate ownership, borrowed local-pid send, scheduler VM ambient
splitting, alias active fast checks, and a zero/one same-label JIT `select_val`
fold were all reverted after focused A/B. The receive candidate and alias
paths were correctness-clean but raised the longer `ring` or `gen_server`
cycle/runtime signal. The same-label fold lowered `rec_mutual` instructions
but still raised cycles and wall time. The decision is to stop treating the
remaining process rows as a single clone or table-read problem. The next
process-row move should be a coherent process-op JIT or process-slot context
join covering `Send`, `LoopRec`, `RemoveMessage`, `Wait`, and `WaitTimeout`
together, with OTP receive semantics as the correctness guardrail. Details:
`docs/perf/runs/process-row-negative-probes-2026-07-08.md`.

**Process-op JIT admission gated 2026-07-08:** the first coherent generated
receive/send subset now exists as a lab path behind `DREAM_JIT_PROCESS_OPS`,
covering `Send`, `LoopRec`, `LoopRecEnd`, `RemoveMessage`, and `Wait`.
Enabled, it regressed `ring:run/2 1000 50000` from a 70 ms median to 90 ms,
and hardware counters rose from 771M to 1.077B instructions. The default-off
gate restores the normal leaf JIT path: gated `ring` measured 65 ms min,
68 ms median, and 771M instructions, while gated `gen_server` stayed at
760 ms min, 782 ms median, and 10.889B instructions. The lesson is that the
next process-row attempt needs native current-process slot state or typed/raw
receive state, not just C-ABI process shims. Details:
`docs/perf/runs/jit-process-receive-loop-gated-2026-07-08.md`.

**Status re-measure 2026-07-08 after process-op JIT gating
(`REPS=11 WARMUP=1`, correctness all-PASS):** `ring` is back at the recent
process/scheduler floor, 2.53x in this run. `gen_server` remains a process row
at 7.02x. `tailchain`, `callext`, and `callext_bif` are inside the bar, while
`fib` is barely outside at 1.51x and `mutual` remains outside at 1.81x.
Superseded by the native sieve list-filter status run above. Details:
`docs/perf/runs/status-throughput-process-jit-gated-2026-07-08.md`.

**Focused re-measure 2026-07-08 after current-process keyed receive paths and
resident local-pid USER send:** the change follows OTP's `c_p` receive shape and
its direct local process send path. Paired A/B against the saved pre-change
release binary moved the `ping_pong_bench:run/1 100000` minimum 794 ms -> 786 ms
with a flat 805 ms median. Hardware counters gave the decision signal: cycles
fell 3.943980B -> 3.921725B, while instructions stayed flat. `ring:run/2 1000
50000` counters moved harder: cycles 310.342M -> 307.467M, instructions
824.824M -> 811.916M, and branches 140.143M -> 138.424M. Branch misses rose
slightly on both rows, so this is a modest retained process-row move, not a
bar-crossing event. Details:
`docs/perf/runs/scheduler-current-pid-send-2026-07-08.md`.

**Focused re-measure 2026-07-08 after export call-site caching:** static
external user-code callsites now cache the resolved target module generation and
entry IP behind code-epoch plus module-table-snapshot validation, matching OTP's
export-entry shape without pinning purged code. Paired A/B against the saved
pre-change release binary moved `ping_pong_bench:run/1 100000` 797 ms -> 791 ms
median. Hardware counters were clearer: instructions 11.206863B -> 11.038259B
(-1.5%), cycles 3.915798B -> 3.888103B (-0.7%), and branch misses 2.762M ->
2.271M (-17.8%). `jit_callext_a:run/2` and `rec_mutual:mf/1` controls were
neutral. Details: `docs/perf/runs/export-call-cache-2026-07-08.md`.

**Rejected standalone lanes 2026-07-08:** the isolated JIT list/rem admission
attempt and the standalone receive-marker mailbox implementation were both
reverted after A/B. The list/rem branch admitted native fixnum `rem`, integer
not-equal tests, cold `erlang:error/1`, and Y-sourced `put_list`, but
`sieve:run/1` counters regressed despite noisy wall-time movement. The
receive-marker branch was correctness-clean and lazy-allocated marker maps, but
`ping_pong_bench:run/1 100000` counters moved cycles 3.870843B -> 3.956323B
and instructions 11.041829B -> 11.057015B because the reserve opcode still
probed `ProcessTable` to learn the common mailbox-empty result. Revisit receive
markers only with the RunningSlot/current-process inbox join, and revisit
`sieve` with a whole native list-loop proof. Details:
`docs/perf/runs/jit-list-rem-recv-marker-negative-2026-07-08.md`.

**Focused re-measure 2026-07-08 after internal FxHash indexes and borrowed
process-BIF args:** paired A/B against the immediately previous process-BIF
call-site-hint binary moved `ping_pong_bench:run/1 100000` 843.849 ms ->
801.987 ms (-5.0%) and status-size `ping_pong_bench:run/1 1000` 36.370 ms ->
32.302 ms (-11.2%). Hardware counters for the 100000 row moved instructions
11.813B -> 11.205B (-5.1%) and cycles 4.057B -> 3.999B (-1.4%). The full
status `gen_server(1000)` row is startup-subtraction sensitive on this busy
box; use the paired A/B and counters as the change signal. Details:
`docs/perf/runs/fxhash-process-bif-borrowed-args-2026-07-08.md`.

**Status re-measure 2026-07-08 after process-BIF call-site hints and HO
dispatch gates (`REPS=11 WARMUP=1`, correctness all-PASS):** `gen_server`
moved from the previous documented 7.10x run to 4.88x here. Focused
interleaved A/B on `ping_pong_bench:run/1 100000` moved 932.482 ms ->
836.020 ms, about -10.3%. The post-change profile has `BifTable::lookup` down
to 0.60%, `ProcessBifTable::lookup` at 0.37%, and the lists/maps/ssl HO-table
lookup rows no longer appear. `fib`, `tailchain`, `callext`, and `callext_bif`
are inside the 1.5x bar in this run; `mutual` is just outside at 1.52x.
Details: `docs/perf/runs/process-bif-callsite-hints-2026-07-08.md`.

**Status re-measure 2026-07-08 after scheduler continuation timing gates and
burst-cap tuning (`REPS=11 WARMUP=1`, correctness all-PASS):** `fib` is just
above the bar at 1.51x and `tailchain` remains inside the bar at 0.77x.
`mutual` is noisy in the full-suite ratio at 2.01x, but focused counters moved
in the intended direction. Against the immediate pre-change binary,
`fib:fib/1 37` instructions fell 4.8285B -> 4.7705B,
`rec_mutual:mf/1 36` fell 3.2987B -> 3.2621B, and
`jit_tailchain:run/1 100000000` fell 2.6826B -> 2.6509B. The post-change
profile no longer shows `clock_gettime` in the `fib` top rows. The adjacent
immediate-root filtering idea was rejected after it raised `fib` instructions
to 6.0396B. Details:
`docs/perf/runs/scheduler-continuation-timing-gates-2026-07-08.md`.

**Focused re-measure 2026-07-08 after scheduler continuation cache gates:**
same-process continuation bursts now retain `Running` status, reuse entry
trace/save-calls caches only when the process-table state still matches, and
skip diagnostics already proved disabled by the prior yield predicate. Focused
hardware counters moved across the compute recursion rows: `fib:fib/1 37`
cycles fell 1.0159B -> 0.9881B and instructions fell 4.7685B -> 4.6835B,
`rec_mutual:mf/1 36` cycles fell 0.6951B -> 0.6791B and instructions fell
3.2621B -> 3.2071B, and `jit_tailchain:run/1 100000000` cycles fell 0.6010B
-> 0.5872B and instructions fell 2.6524B -> 2.6052B. Post-change profiles
still put generated bodies first and scheduler continuation second, so the
next pass should reprofile before choosing generated-body control flow or the
larger scheduler slot join. Details:
`docs/perf/runs/scheduler-continuation-cache-gates-2026-07-08.md`.

**Focused re-measure 2026-07-08 after scheduler post-dispatch slot join:**
the scheduler now carries post-dispatch task facts through the slot epilogue
and combines yield resume-IP update, priority sync, and continuation cache
proof into one pool touch. Focused counters moved again on the compute
recursion rows: `fib:fib/1 37` cycles fell 0.9842B -> 0.9766B and
instructions fell 4.6845B -> 4.6684B, `rec_mutual:mf/1 36` cycles fell
0.6774B -> 0.6753B and instructions fell 3.2071B -> 3.1989B, and
`jit_tailchain:run/1 100000000` cycles fell 0.5859B -> 0.5783B and
instructions fell 2.6052B -> 2.5983B. Details:
`docs/perf/runs/scheduler-post-dispatch-slot-join-2026-07-08.md`.

**Status re-measure 2026-07-08 after JIT lower-bound subtract overflow cleanup
(`REPS=11 WARMUP=1`, correctness all-PASS):** `fib` moved from 2.04x in the
previous 11-rep status snapshot to 1.55x, with DREAM compute time moving from
100.87 ms to 77.18 ms. `mutual` moved from 2.23x to 1.72x, and `tailchain`
moved from 1.64x to 0.82x. Focused counters show the cleaner signal on the busy
host: `fib:fib/1 37` instructions fell 5.1796B -> 4.8286B,
`rec_mutual:mf/1 36` fell 3.5038B -> 3.2987B, and
`jit_tailchain:run/1 100000000` fell 3.6341B -> 2.6830B. Details:
`docs/perf/runs/jit-lower-bound-sub-overflow-2026-07-08.md`.

**Status re-measure 2026-07-08 after raw tail-cycle budget SSA
(`REPS=11 WARMUP=1`, correctness all-PASS):** `tailchain` moved from 2.35x in
the previous 11-rep status snapshot to 1.64x, with DREAM compute time moving
from 12.58 ms to 8.76 ms. Focused hardware counters show the stronger signal:
`jit_tailchain:run/1 100000000` cycles fell 1.2831B -> 0.8336B and
instructions fell 5.0742B -> 3.8560B. The generated ping/pong CLIF now carries
`fcalls` as SSA state instead of loading and storing the frame budget per hot
instruction. Details:
`docs/perf/runs/jit-raw-tail-budget-ssa-2026-07-08.md`.

**Status re-measure 2026-07-08 after typed fused recursion budget aggregation
(`REPS=11 WARMUP=1`, correctness all-PASS):** `fib` moved from 2.37x in the
previous 11-rep status snapshot to 2.04x, with DREAM compute time moving from
127.26 ms to 102.10 ms. `mutual` moved from 2.53x to 2.35x. Focused hardware
counters are stronger than the full-suite status signal: `fib:fib/1 37` cycles
fell 1.6796B -> 1.3362B and `rec_mutual:mf/1 36` cycles fell 1.0341B ->
0.8899B. Details:
`docs/perf/runs/jit-typed-fused-budget-aggregation-2026-07-08.md`.

**Status re-measure 2026-07-08 after scheduler pending-work indexing
(`REPS=11 WARMUP=1`, correctness all-PASS):** `ring` moved from 8.89x in
the previous 11-rep status snapshot to 3.14x, with DREAM compute time moving
from 16.77 ms to 4.34 ms. `callext` and `callext_bif` remain inside the
1.5x bar. The remaining misses are recursion, tail-chain, native-list, and
`gen_server` scheduler/mailbox work. Details:
`docs/perf/runs/status-throughput-pending-index-2026-07-08.md`.

**Status re-measure 2026-07-08 after fused cold-exit outlining
(`REPS=5 WARMUP=1`, correctness all-PASS):** the integrated release binary is
still correctness-clean. The recursion rows in this run are `fib` 2.71x,
`mutual` 2.46x, and `tailchain` 2.15x. On this busy host, the direct hardware
counter A/B is the better signal for this change; the status table is the
whole-suite trend and correctness check. Details:
`docs/perf/runs/jit-fused-cold-exit-outliner-2026-07-08.md`.

**Status re-measure 2026-07-08 after static append frame elision
(`REPS=11 WARMUP=1`, correctness all-PASS):** `callext` and `callext_bif`
are now inside the 1.5x bar, which confirms the raw `CallExt` hot-state work
and static nil append series moved the integrated release binary, not just the
focused A/B rows. The remaining JIT-shaped misses are `fib`, `mutual`, and
`tailchain`; `ring` and `gen_server` are process/scheduler work, and `sieve`
is native list recursion. Details:
`docs/perf/runs/status-throughput-2026-07-08.md`.

**Re-measure 2026-07-05 (`f2fa70a7`, post serving-flip; 11 reps):** no compute
regression -- the serving fix is monitor-routing, not compute. Correctness guard
**all-PASS** (DREAM == `erl` on every workload). That run's ratios
(same `powersave` governor, this box has always been powersave, so the ratios
are directly comparable, not a throwaway): ring **29.6x**, sieve **10.0x**,
factorial **0.36x**, fib **15.6x**, gen_server **6.3x**, and the JIT-lever rows `mutual`
**17.9x**, `tailchain` **58.5x**, `callext` **8.1x**. **PGO variant (`just release-pgo`,
all unsafe features + profile-guided, the best build):** ring 29.9x, sieve **6.6x**,
factorial 0.37x, fib **14.3x**, gen_server 6.4x, mutual **14.3x**, tailchain **37.5x**,
callext **7.5x**. PGO buys 7-36% (biggest on the loop-heavy tailchain/sieve/mutual),
correctness all-PASS. THE HONEST v0.7 GAP: even at the PGO best-case with all unsafe
features on, the JIT-native paths (fib/mutual ~14x) sit ~14x off C BEAM, and `tailchain`
37.5x shows general (non-self) tail-call chains are still interpreter-only. Performance
parity is a substantial remaining program (the Cranelift leaf-JIT vs BeamAsm gap). Backlog:
`# v0.7` PERF-PARITY LEDGER.

**Re-measure 2026-07-07 after fused-recursion typed hot state
(`REPS=5 WARMUP=1`, correctness all-PASS):** ring **7.04x**, sieve **3.24x**,
factorial **0.36x**, fib **5.88x**, gen_server **5.63x**, mutual **7.65x**,
tailchain **3.46x**, callext **5.68x**, callext_bif **4.48x**. The status-table
recursion rows moved materially: fib D-cmp is 289.50 ms and mutual D-cmp is
87.03 ms. Hardware counters confirm the `fib(37)` work reduction
(4.8898B -> 3.9193B cycles). The deeper `rec_mutual:mf(36)` instruction count
fell hard, but cycles stayed near 3.1B, so the next mutual target is branch
layout / shared-body dispatch, not more X/Y boxing cleanup.

**Re-measure 2026-07-07 after typed hot-frame SSA
(`REPS=5 WARMUP=1`, correctness all-PASS):** fib **4.98x**, mutual **5.41x**,
tailchain **4.07x**, callext **5.91x**, callext_bif **4.51x**. The recursive
status-table rows moved again: fib D-cmp is 244.63 ms and mutual D-cmp is
60.32 ms. Focused counters show `fib(37)` at 3.2804B cycles and
`rec_mutual:mf(36)` at 1.9317B cycles. The next fused-recursion target is
branch/control-flow layout, not frame-budget traffic.

**Re-measure 2026-07-08 after JIT cache lookup collapse
(`REPS=5 WARMUP=1`, correctness all-PASS):** fib **4.49x**, mutual **4.40x**,
tailchain **3.87x**, callext **6.11x**, callext_bif **4.24x**. The recursive
status-table rows moved again: fib D-cmp is 224.75 ms and mutual D-cmp is
48.51 ms. Focused counters show `fib(37)` at 3.0199B cycles and
`rec_mutual:mf(36)` at 1.7844B cycles. The branch-table continuation-dispatch
attempt was rejected because it raised retired instructions. The next
fused-recursion target is the broader native-entry and scheduler resume seam,
not another isolated cache probe.

**Re-measure 2026-07-08 after JIT native recursion yield
(`REPS=5 WARMUP=1`, correctness all-PASS):** fib **2.75x**, mutual **2.99x**,
tailchain **3.48x**, callext **6.50x**, callext_bif **4.33x**. The recursive
status-table rows moved again: fib D-cmp is 147.05 ms and mutual D-cmp is
33.05 ms. Focused counters show `fib(37)` at 2.0185B cycles and 6.8764B
instructions, and `rec_mutual:mf(36)` at 1.2016B cycles and 4.5155B
instructions. Fresh profiles no longer show boxed reconstruction in the top
rows. Generated fused bodies are now 45-50% of samples, with scheduler/slot
boundary cost next and `resume_native_recursion` visible at 1.26% on `fib`
and 3.11% on `rec_mutual`.

**Focused re-measure 2026-07-08 after immediate move shims:** user-module
`CallExt` moved materially while static-BIF `CallExt` stayed neutral.
Interleaved release A/B moved `jit_callext_a:run/2 5M` median 193 ms -> 132 ms.
Hardware counters moved cycles 0.922B -> 0.601B and instructions
3.046B -> 2.771B. `callext_bif_loop:run/2 5M` was neutral at 166 ms -> 163 ms,
with counters also neutral. The current `callext` profile is now generated
caller/callee body, move shims, integer guards, clone/drop, and epoch guard,
which points at typed raw hot state across simple user-module `CallExt` as the
next lane. Details:
`docs/perf/runs/jit-immediate-move-shims-2026-07-08.md`.

**Focused re-measure 2026-07-08 after raw `CallExt` hot state:** the simple
user-module callee path moved again. Interleaved release A/B against the
immediate-move baseline moved `jit_callext_a:run/2 5M` median 129 ms -> 65 ms.
Hardware counters moved cycles 0.603B -> 0.263B, instructions 2.771B ->
1.020B, and branches 0.567B -> 0.173B. The `callext_bif_loop:run/2 5M`
control row stayed retired-work neutral. The hot path now keeps raw X/Y state
through the loop branch label and simple `jit_callext_b:add/2`, with boxed
state materialized only at visibility and cold miss boundaries. Details:
`docs/perf/runs/jit-raw-callext-hot-state-2026-07-08.md`.

**Focused re-measure 2026-07-08 after static append nil-RHS peephole:** the
static-BIF `CallExt` row moved. Interleaved release A/B against the raw
`CallExt` baseline moved `callext_bif_loop:run/2 5M` median 169 ms -> 119 ms.
Hardware counters moved cycles 0.748B -> 0.557B, instructions 3.072B ->
2.451B, and branches 0.647B -> 0.477B. The user-module `jit_callext_a:run/2`
control row stayed retired-work neutral. The remaining `callext_bif_loop`
problem is boxed loop state around allocation, append failure, yield coherence,
and final visibility. Details:
`docs/perf/runs/jit-static-append-nil-peephole-2026-07-08.md`.

**Focused re-measure 2026-07-08 after static append nil-RHS validation cache:**
the same static-BIF row moved again. Interleaved release A/B against the
append-peephole baseline moved `callext_bif_loop:run/2 5M` median 131 ms ->
82 ms. Hardware counters moved cycles 0.569B -> 0.342B, instructions 2.451B
-> 1.534B, and branches 0.477B -> 0.302B. The user-module `jit_callext_a:run/2`
control row stayed retired-work neutral. Fresh profile shows the append walk is
gone from the top rows; generated loop code, scheduler `run_one`, deallocate,
and Y-frame moves are now the visible static-BIF work. Details:
`docs/perf/runs/jit-static-append-nil-cache-2026-07-08.md`.

**Focused re-measure 2026-07-08 after static append frame elision:** the
static-BIF row moved a third time. Interleaved release A/B against the
cached-append baseline moved `callext_bif_loop:run/2 5M` median 77 ms -> 63 ms.
Hardware counters moved cycles 0.341B -> 0.264B, instructions 1.534B ->
0.889B, and branches 0.302B -> 0.197B. The user-module `jit_callext_a:run/2`
control row stayed retired-work neutral. The generated code no longer carries
the local Y frame around the append site; remaining visible work is generated
loop code, scheduler seam, result clone/drop visibility, and the cached append
shim. Details:
`docs/perf/runs/jit-static-append-frame-elision-2026-07-08.md`.

**Focused re-measure 2026-07-08 after scheduler observability gates:** the
shared slot-boundary row moved. Interleaved release A/B moved
`fib:fib/1 37` median 410 ms -> 399 ms, `rec_mutual:mf/1 36` 257 ms ->
244 ms, and `jit_tailchain:run/1 100000000` 397 ms -> 390 ms. Hardware
counters moved with wall time: fib cycles 2.0185B -> 1.9571B, mutual cycles
1.2095B -> 1.1769B, and tailchain cycles 1.9312B -> 1.8833B. The current
`fib` profile no longer shows `get_system_monitor_snapshot_on` in the visible
top rows, and scheduler `run_one` is down to 14.51%. Details:
`docs/perf/runs/scheduler-observability-gate-2026-07-08.md`.

**Focused re-measure 2026-07-08 after default-empty scheduler drain gates:**
the same slot-boundary row moved again. Interleaved release A/B moved
`fib:fib/1 37` median 399 ms -> 387 ms, `rec_mutual:mf/1 36` 240 ms ->
234 ms, and `jit_tailchain:run/1 100000000` 379 ms -> 372 ms. Hardware
counters moved with wall time: fib cycles 1.9778B -> 1.9024B, mutual cycles
1.1743B -> 1.1530B, and tailchain cycles 1.8925B -> 1.8551B. The current
tailchain profile no longer shows `getenv` / `CStr`,
`PortTable::drain_port_messages`, or `os_signal_inbox::drain` in the visible
top rows. Details:
`docs/perf/runs/scheduler-default-empty-drain-gates-2026-07-08.md`.

**Focused re-measure 2026-07-08 after slot context caching and lookup
collapse:** hardware counters moved again on the shared slot-boundary row.
Against the post-drain baseline, fib cycles moved 1.9024B -> 1.8679B and
instructions 6.6346B -> 6.6059B; mutual cycles moved 1.1530B -> 1.1198B and
instructions 4.3654B -> 4.3515B; tailchain cycles moved 1.8551B -> 1.8234B
and instructions 9.8720B -> 9.8481B. The current tailchain profile no longer
shows `DistInboxReceiver::drain` in the visible top rows, and scheduler
`run_one` is 13.52%. Details:
`docs/perf/runs/scheduler-slot-context-cache-2026-07-08.md`.

**Focused re-measure 2026-07-08 after fused tail-cycle cold reboxing:**
tailchain's generated-body row moved hard. The fused two-member tail-cycle path
now keeps raw `(N, Acc)` state on the hot non-spent member edge and reboxes into
X slots only in the cold budget-spent block. Interleaved release A/B moved
`jit_tailchain:run/1 100000000` 360.6 ms -> 275.5 ms, 1.31x +/- 0.04 faster.
Hardware counters moved with it: cycles 1.8191B -> 1.3726B, instructions
9.8484B -> 5.3748B, and branches 1.6441B -> 0.8444B. Guardrails were clean:
`fib:fib/1 37` was counter-neutral and `rec_mutual:mf/1 36` was slightly
positive. The fresh tailchain profile has generated ping/pong at 46.08%
combined and scheduler `run_one` at 20.74%. Details:
`docs/perf/runs/jit-tailcycle-cold-rebox-2026-07-08.md`.

**Focused re-measure 2026-07-08 after native recursion seam state sharing:**
the entry/resume seam moved slightly, but did not change the ranking. The JIT
now shares typed continuation-site metadata with `Arc<[NativeRecursionSite]>`
and saves hot arity-1/arity-2 entry args with inline `SmallVec` storage.
Hardware counters against the post-cold-rebox baseline moved `fib:fib/1 37`
cycles 1.8716B -> 1.8521B and instructions 6.6051B -> 6.5436B;
`rec_mutual:mf/1 36` cycles 1.1205B -> 1.1089B and instructions 4.3453B ->
4.3020B; `jit_tailchain:run/1 100000000` cycles 1.3727B -> 1.3551B and
instructions 5.3745B -> 5.3537B. The focused profiles still put generated JIT
bodies first and scheduler `run_one` second. Details:
`docs/perf/runs/jit-native-recursion-seam-state-2026-07-08.md`.

**Focused re-measure 2026-07-08 after scheduler ambient slot state:** the shared
slot-boundary row moved. The scheduler now publishes the current pid and
executing bit together in slot-local state and skips the empty cross-scheduler
inbox lock. Hardware counters moved on all three hot rows: `fib:fib/1 37`
cycles 1.7857B -> 1.7541B, `rec_mutual:mf/1 36` cycles 1.0977B -> 1.0773B,
and `jit_tailchain:run/1 100000000` cycles 1.3580B -> 1.3381B. Details:
`docs/perf/runs/scheduler-slot-ambient-state-2026-07-08.md`.

**Focused re-measure 2026-07-08 after scheduler slot no-work gates:** the
remaining always-empty timer/trace/IP-tracer paths moved the counters again.
Interleaved release A/B moved `fib:fib/1 37` median 355 ms -> 351 ms and
`jit_tailchain:run/1 100000000` 275 ms -> 273 ms; `rec_mutual:mf/1 36` stayed
inside wall-time noise. Hardware counters moved consistently: fib cycles
1.7483B -> 1.7075B, mutual cycles 1.0816B -> 1.0559B, and tailchain cycles
1.3270B -> 1.2931B, with retired instructions down on all three rows. The
current tailchain profile no longer shows empty trace drains or IP-tracer
flushes in the visible top rows, and the remaining clock samples are scheduler
accounting rather than timer polling. Details:
`docs/perf/runs/scheduler-slot-no-work-gates-2026-07-08.md`.

**Focused re-measure 2026-07-08 after scheduler continuation ambient context:**
the same-process continuation helper moved again. `run()` and `run_entry()` now
reuse VM-scoped ambient state across a same-pid continuation burst while keeping
pid-bearing async slot state per dispatch. Interleaved release A/B moved
`fib:fib/1 37` median 265 ms -> 247 ms, `rec_mutual:mf/1 36` 189 ms -> 177 ms,
and `jit_tailchain:run/1 100000000` 173 ms -> 164 ms. Hardware counters moved
with wall time: fib cycles 1.2835B -> 1.1770B, mutual cycles 0.8435B ->
0.7831B, and tailchain cycles 0.8053B -> 0.7553B. The fresh `fib` profile no
longer shows inet inbox cleanup or native callback handle drop in the visible
top rows; `async_bif::clear_current_slot` remains because pid attribution still
clears per dispatch. Details:
`docs/perf/runs/scheduler-continuation-ambient-context-2026-07-08.md`.

**Focused re-measure 2026-07-08 after scheduler running slot state:** the
continuation helper moved again once the pid-bearing async attribution slot
joined the burst guard and slot-entry rare work became sampled scheduler state.
Interleaved release A/B moved `fib:fib/1 37` median 247 ms -> 240 ms,
`rec_mutual:mf/1 36` 168 ms -> 160 ms, and
`jit_tailchain:run/1 100000000` 162 ms -> 156 ms. Hardware counters moved with
wall time: fib cycles 1.1911B -> 1.1311B, mutual cycles 0.8004B -> 0.7782B,
and tailchain cycles 0.7516B -> 0.7255B. The fresh `fib` profile no longer
shows `async_bif::clear_current_slot` or the purge no-work row in the visible
top set. Details:
`docs/perf/runs/scheduler-running-slot-state-2026-07-08.md`.

**Quiet-host re-measurement is TURNKEY:** `docs/perf/quiet-host-measurement.md`
names the exact commands -- the JIT call-path criterion A/B
(`crates/dreamvm/benches/jit_call_paths.rs`, JIT-vs-interp for the S3d/S3e/S7
levers) and the DREAM-vs-OTP ratios (`scripts/perf-throughput.sh`, now with
`mutual`/`tailchain`/`callext` rows) -- plus where each result lands in this table.

**HEADLINE (2026-07-03): the recursion program shows up in the microbench floor.**
`fib` -- the documented "structural interpreter floor, recursion is
interpreter_only" for the whole arc -- is now **19.3x, down from ~70x** (D-cmp
3530 -> 1072ms, ~3.3x) because self-recursion compiles NATIVE (the Shape-1
unwind-to-interp increments 1+2 + Tier-2 Y-operand loads + burst tuning, all
landed 2026-07-02/03). `sieve` (~13-18x -> 8.13x) and `ring` (~130x -> 42x)
also improved materially across the arc's accumulated levers. The old "fib/sieve
are interpreter_only at floor" framing is RETIRED -- recursion is no longer the
interpreter floor; it is compiled.

**KEY FINDING (2026-07-01, still holds): `unsafe-jit` is WIN-OR-NEUTRAL on every
microbench, never a net loss.** (It was a net loss -- fib ~104x, sieve ~23-31x -- until the
`perf/jit-admission-policy` fix; see `experiments/jit-admission-policy.md`.) The
earlier "leaf-via-seam net loss" diagnosis was WRONG: recursion/loop functions
already fail region formation and are marked `interpreter_only` (never compiled,
never seam-executed) -- fib's `fib/1` and sieve's `sieve/1` + list-comp helper are
all recursive. The real loss was the per-call ADMISSION round trip (`function_at_ip`
+ `AtomIndex` clone + `Arc::clone` + dynamic dispatch + a `SipHash` cache probe) paid
on every call to those hot `interpreter_only` functions. Fixed with a three-way hook
outcome (`Ran` / `NotCompiled` / `InterpreterOnly`) + a per-module skip bitmap
(confirmed-`InterpreterOnly` call sites bypass the prelude via one relaxed atomic
load; originally a thread-local `RefCell<HashSet>+FxHash`, replaced by the
`DreamModule::jit_skip` bitmap 2026-07-02). These ratios are now the interpreter floor and the JIT no longer moves
them the wrong way. Beyond the loop-free non-recursive regions (1.6-3.7x,
`experiments/jit-s3-inter-function-inlining.md`), **S3b increment 1 has now landed
(`experiments/jit-s3b.md`): a SELF-TAIL-recursive loop -- the universal BEAM
iteration idiom -- now JIT-compiles as a native loop with a reduction-yield
backedge, ~28% faster than the interpreter** (`count:run(2e7)` 1160ms vs 1609ms) --
the first looping-workload win (was `interpreter_only` before), and it yields
correctly (proven fair on a single scheduler).

**Tier-2 increment 1 has now landed too (`experiments/jit-tier2.md`): fixnum
`+`/`-` specialize to an inline guarded native `iadd`/`isub` over the tagged word,
eliminating the `shim_bif2` dispatch that S3d had flagged as the remaining per-op
wall.** Measured (`arith_jit` bench, `unsafe-jit`): the straight-line fixnum-add
leaf `chain_add` JIT dropped ~22-32% (`n64` 5.8us -> 3.94us; raw ratio 7.2x ->
10.5x). **Increments 2-6 also landed**: the `IsLt`/`IsGe` comparison GUARDS (BEAM
lowers `<`/`>`/`=<`/`>=` guards to these) specialize to an inline signed `icmp`
when both operands are fixnums (~**13x** on `cmp_chain`); `erlang:*` joins the
arithmetic fast path (`imul` + `smulhi` overflow detection -> deopt to the interp
bignum on i64 overflow); the cross-op unboxed lattice keeps self-tail-loop
accumulators raw across the backedge (~17x on `lattice_loop`); and the
boolean-returning `Bif2` comparison form (`X = A < B`) now skips generic
`shim_bif2` dispatch (`bif_cmp_chain` n64 6.02us -> 4.16us, 29% faster). The
straight-line LEAF-function lattice also landed for non-loop fixnum-arith
chains (`chain_add` n64 3.25us -> 3.07us, 10% faster). Still to come: S3b
increments 2+ (mutual/general recursion via the S3d native-call stack;
loop-carried Y frames) or the next item chosen from fresh profile evidence.

## Memory -- per-process resident floor (`perf-spawn-rss.sh`)

~**4.0 kB/proc** (~1.7x C BEAM's ~2.4 kB), down from ~174 kB earlier this arc
(the per-process `BifTable`-Arc-clone fix ~126 kB + the X-register right-size
~8 kB + lazy X-bank growth). The footprint lever is spent for v0.6; the per-proc
case that triggered the X-register-scale CONTINGENT item is gone.

## Cold start, Class-4 (`perf-cold-start.sh`)

`kernel_boot_to_ready` (daemon, no app): **~80-122 ms** depending on host load,
STRADDLING the <100 ms bar (best runs clear it ~80-94 ms; loaded runs miss
~110-122 ms). The bare VM init (`scheduler_init`) is ~0.3 ms; the cost is the OTP
kernel boot on the switch interpreter. A quiesced host clears the bar; this is
the dispatch cliff on the boot path, not a separate gap.

## Phoenix LiveView under load, Class-1 (`perf-phoenix-liveview-load.sh`) -- the v0.6 app gate

The real v0.6 gate is the application aggregate (Application-latency), not the proxies.

| Mode       | Current (matched `+S 1`) | Verdict | Note |
|------------|--------------------------|---------|------|
| pingpong   | **~1.0x**                | PASS    | latency/RTT-bound; never saturates the server |
| fanout     | **~2.3x** deliveries / ~4.2x p50 | FAIL (modest) | PubSub 1->N amplification; within-reach dispatch+copy lever |
| saturation | **~26x**                 | FAIL    | matched-scheduler honest number (the earlier ~52-70x was a `+S1`-vs-`+S32` confound -- C BEAM's ~2-2.7x parallel scaling, not dispatch); same order as fib/sieve |

The load-bearing finding: the interpreter dispatch cliff DOES carry into the real
application path once a workload is throughput-bound (saturation), not just
RTT-bound (pingpong). The lever is the same dispatch-encoding / IR-count + per-
message mailbox/copy path -- NOT the JIT for fanout's within-reach part; the
saturation tail is the interpreter-vs-JIT floor (v0.7).

## Application-latency aggregate gate (+S1, run 2026-06-30) -- the v0.6 app REPORT

The ADR-0019 weighted mixed basket (compute + GC + JSON + ETS + messaging at
once) on the real `dream_acceptance` Phoenix app, DREAM vs OTP 29.0.1 at matched
`+S`. Verbatim run + full tables: `runs/app-latency-2026-06-30.md`.

**Verdict: FAIL at the +S1 gating pass (aggregate geomean 8.44; 0 errors).**
Expected per ADR 0019 -- this is a REPORT, not a ship-gate. The closers are v0.7.

Real-application latency classes, measured in ISOLATION (the true dispatch floor):

| class (isolated, `+S1`) | r_c (p99) | band |
|-------------------------|-----------|------|
| pingpong | **2.94x** | the coherent ~3x interpreter dispatch floor |
| http `/api/work` | **3.47x** | " |
| presence | **3.70x** | " |
| fanout | **3.89x** | " (DREAM 164ms vs C BEAM 42ms) |

The two mixed-basket "cliff" numbers are artifacts, NOT real-app pathologies:

- `saturation` 70x is the synthetic max-rate proxy -- a DIAGNOSTIC, not a gate
  (ADR 0020). Same family as fib/sieve; the interpreter-vs-JIT floor.
- `fanout` 96x in the basket is single-`+S1`-scheduler CO-LOAD STARVATION: the
  saturation class starves the fanout clients on one scheduler, inflating
  DREAM's fanout p99 from 164ms (isolated) to 1.76s (~11x). Not a pg-mesh bug.

Two levers, named by in-VM attribution + the scaling axis:

- **Dispatch density (JIT, v0.7):** DREAM burned **18.0x** the reductions of C
  BEAM at +S1 for less delivered work -- the per-op interpreter dispatch cost
  (the closer is the type-specializing JIT; ADR 0017/0018). NOTE: the narrow-
  `Term` width flip already shipped (`size_of::<Term>()==8`, compile-asserted),
  so this is NOT a `Term`-width problem; the residual representation cost is the
  boxed *interiors* (tuple/map/atom/binary still heap-`Box`, the secondary lever
  [[narrow-term-immediate-identity]] + the boxed-arena work in
  `investigate-later.md`). GC is NOT a factor (DREAM reclaimed 2.4M words vs C
  BEAM 857M; the C4 collector is not the bottleneck on this workload).
- **Parallel scaling (R6 scheduler) -- COMPUTE half LANDED (2026-07-01):**
  steal-on-idle migration is now DEFAULT ON. A compute-bound parallel bench (16
  independent CPU-bound workers) went from a FLAT curve (steal off: +S1 == +S2 ==
  12.3s) to 2.3x at +S4 (steal on) -- the flat-`+S` curve for compute-parallel work
  is CLOSED (`experiments/scheduler-decoupled-delivery.md`). **The SERVING path
  NOW core-scales too (2026-07-05, steal-on FLIPPED).** After ADR 0022's FIFO-safe
  migration + socket-follow + the final monitor-route fix (a spurious `noproc` DOWN
  for a live migrated `{alias,demonitor}` target -- `serving-multisched-stall.md` HOP 15),
  `serving_steal_enabled()` defaults ON. Measured saturation scale-out (32 clients,
  matched `+S`, steal-on; the same constant `powersave` governor as every prior run on
  this box, so the DREAM/C ratios and the +S scale-out shape are directly comparable):

  | `+S` | DREAM rt/s | scale-out vs +S1 | C BEAM rt/s | DREAM/C |
  |------|-----------:|-----------------:|------------:|--------:|
  | 1    | 1584       | (floor)          | 45947       | 29.0x   |
  | 4    | 7562       | **4.77x**        | 139961      | 18.5x   |
  | 8    | 11214      | 7.08x            | 183619      | 16.4x   |
  | 16   | 13407      | 8.47x            | 202070      | 15.1x   |

  PGO build (`just release-pgo`, all unsafe features + profile-guided -- the best
  variant, not the shipped default): +S1 1966, +S4 8769 (16.2x), +S8 13340 (14.1x),
  +S16 14405 (14.0x) rt/s -- +7-24% over default, **0 errors at every +S incl +S16**.

  Before the flip serving was steal-OFF -- FLAT at the ~1584 `+S1` floor regardless of
  `+S`; +S4 is now 4.77x above it. The 15-29x gap vs C BEAM (14-24x with PGO) is the dispatch cliff
  (channel `handle_in` on the interpreter vs BeamAsm), the documented co-equal perf
  lever, NOT the flip. 0 errors at +S{1,4,8}; +S16 showed 1 error in 69k (the gate is
  validated at +S4 5/5 -- a +S16 gate run is owed). **The +S8-compute regression is FIXED
  (2026-07-02):** `perf` pinned it to a shared-`Arc<VmRegistries>` refcount RMW on
  the per-local-call trace gate (85% CPU at +S8); reading the counter through a
  borrow (`with_current_or_fallback`) restored monotonic scaling (+S8 5522 -> 687ms,
  14.9x at +S16) -- NOT the distribution-quality cause the code-read guessed. See
  `investigate-later.md` and `experiments/scheduler-decoupled-delivery.md`. At +S32
  pingpong p99 still regressed (127 -> 185ms) -- a separate serving-path item.

METHODOLOGY (LANDED; see `experiments/meter-fix.md` + ADR 0023): the gating
basket is the real-app classes only (pingpong/fanout/presence/http); the
synthetic proxies (saturation, fib) are report-only DIAGNOSTICS, run isolated,
never co-load. BOTH meter-fix chunks have landed: (1) the verdict tooling
excludes `saturation`/`fib` from the aggregate, anti-cliff, and zero-error
condition (`perf_app_latency_verdict.py`, unit-test-proven); (2) the basket
recomposition stops co-loading the diagnostics -- `MixWeights::default()` is now
`[40,0,15,10,20]` so the mixed driver runs only the 4 real-app classes
concurrently, and the script drops weight-0 classes from the gate. The fanout
3.9x->96x co-load starvation is therefore gone by construction; the next live run
on a quiet host (owed -- needs the mise toolchain + acceptance ebins) will show
each gating class at its isolated-equivalent ratio. The +S1 figure is the
dispatch gate; +S{4,32} the scaling gate.

## RESOLVED: multi-scheduler serving stall -> serving core-scales (steal-on FLIPPED 2026-07-05)

The first-ever `SCHEDULERS={1,4,8,16}` saturation curve exposed a per-client
join-path race: at `+S > 1` individual WS clients stall FOREVER after connect;
on current main the trip rate is ~100% of clients (0 rt/s at S4/8/16), on
other binaries ~2% -- the per-binary rate is set by code LAYOUT, which is why
it survived every functional suite and cannot be bisected (a docs-only commit
flips the verdict). **ROOT-CAUSED + FIXED same day (phase-scoped steal)**: the erl-shim scaler
built the daemon's sibling schedulers with steal ON, and the dist-less serve
loop REUSED them as-is -- so serving ran with work-stealing the serve path
deliberately holds OFF; a stolen connection handler's socket + reply plumbing
severs (live evidence incl. a gen_call [alias|Ref] reply delivered to the
WRONG process and an eventual application_controller crash). Fix: one shared
`Arc<AtomicBool>` steal gate per SchedulerSet, flipped OFF at the shim->serve
handoff -- compute (escript/-eval) keeps steal ON and its scaling (parscale
~790ms restored; a first fix draft that blanket-disabled steal cost 4.1x and
was caught in review), and serving stayed correct at the S1 dispatch floor
(~1800 rt/s at any +S, 0 errors) as the shipped posture WHILE the migration
seam was hardened. **NOW SUPERSEDED (2026-07-05): steal-on is FLIPPED and serving
core-scales** -- the phase-scoped steal gate was the interim mitigation; ADR 0022's
FIFO-safe migration + socket-follow + the HOP-15 monitor-route fix made migration
safe, so `serving_steal_enabled()` defaults ON and the +S curve above (1584 -> 7562
at +S4, 4.77x) is the real measured scale-out. (The old "1911 -> 10800 rt/s" reading
that rode the UNSAFE migration was correctly voided; the curve above is the honest
steal-on-safe replacement.) The arena UAF that surfaced during the debug is now ALSO fixed: ASan
root-caused it to the ETS tid_term (a shared-cross-thread box minted
non-atomic under the flip -- a missed arc-A shared source), fixed by an atomic
`with_shared_boxes` mint, validated 0-ASan across 5 steal-on rounds (was a
run-1 hit). It was shipped UB on any multi-scheduler ETS-heavy workload,
independent of the serving stall. A follow-up triage (2026-07-03) re-ran the
migration-churn workload under ASan at the shipped defaults and confirmed the
UAF does NOT recur (22/22 clean) -- it WAS the tid_term box, not migration
term-sharing. That triage also FOUND + FIXED a distinct arena UAF of the same
class the earlier "analytic completeness" claim had declared closed:
`erlang:system_monitor/2` + `system_profile/2` stored their boxed opts term in a
process-independent Rust static without off-heap detach (the setter's major GC
frees the arena the stored term points into -> heap-use-after-free; ASan 5/5
abort -> 7/7 clean after `copy_into(off_heap)` at the store sites). The
completeness claim is corrected in the trail; the durable rule: ANY Term stored
in process-independent state must be off-heap-detached + atomic (enumerations of
"all such places" have now been wrong twice). Full trail:
`experiments/serving-multisched-stall.md`.

## Distribution throughput, Class-3 (`perf-dist-throughput.sh`)

Small-msg RTT **~1.15-1.46x** (median ~1.46x, host-noise-dominated -- on the bar
boundary, bound by the async round-trip machinery, NOT encode allocations; the
lever is erly-owned, the dist-client RTT path). Large-msg wire-format across the
64 KiB fragmentation boundary is correct (regression-tested). Within/near the
1.5x bar.

## Verdict + what closes it

- **PASS today:** factorial (compute), per-proc RSS (~1.7x), cold-start (on a
  quiesced host), dist small-msg, the pingpong app class.
- **IMPROVING (the v0.7 JIT closer is landing):** fib **70x -> 19.3x** and
  sieve **~15x -> 8.1x** as of 2026-07-03 -- the type-specializing JIT with
  native recursion (the v0.7 closer) is now moving the compute microbenches, not
  a floor anymore. ring (~130x -> 42x) improved on the scheduler/pid-keying
  arc; gen_server (~11x) is still mailbox+spawn-bound (the JIT can't touch that
  path). The Class-1 saturation/fanout app modes remain the app-side of the same
  dispatch cost. The v0.6-scoped INTERPRETER levers are EXHAUSTED (ADR 0018);
  the JIT is what is now closing the gap.
- **The closer is v0.7, LANDING:** the type-specializing cranelift JIT is
  DEFAULT-ON (ADR 0024) with self+mutual recursion native; PGO adds another
  ~11-22%. R6 serving-scaling is gated behind ADR 0022 FIFO-safe migration (the
  serving path runs steal-off for correctness until then). v0.6 shipped on
  functional parity + perceptible app LATENCY, NOT the dispatch ratio; v0.7 is
  closing the ratio.

## Residual follow-ons (no longer blocking the report)

The application-latency aggregate run is taken (2026-06-30, above). What remains is not a
measurement DEBT but two findings the run surfaced, tracked in `backlog.md`
`## Application-latency`:

- Meter-fix (`experiments/meter-fix.md`): the verdict-tooling exclusion of the
  synthetic diagnostics LANDED, and the basket-recomposition (stop co-loading
  them) LANDED too -- saturation is weighted 0 in the default basket. The only
  remaining meter-fix item is chunk 3 (attribution faithfulness: in-daemon
  cluster-rpc sampling). The owed live re-run on a quiet host will confirm the
  recomposed gating numbers.
- The parallel-scaling (R6) finding is the [[experiments/scheduler-decoupled-delivery]]
  + [[experiments/scheduler-socket-pin]] program -- a v0.7 headline (similar
  urgency to the JIT per ADR 0023), not a v0.6 question.
