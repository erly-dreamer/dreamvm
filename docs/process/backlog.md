# DREAM backlog

The durable v0.6 queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds
everything queued behind it.

v0.6 is the "give it a try; it should feel basically the same"
milestone (ADR 0020): full OTP parity, no known incompatibilities,
runs anything but NIFs via the symlinked interfaces, multi-node
Phoenix LiveView with cross-node presence, no DREAM-shaped extensions
in scope. Perf is a perceptible-LATENCY bar (not a throughput ratio)
and a REPORT not a gate; the dispatch closer (JIT), NIFs, and io_uring
are v0.7. **v0.6 EXIT criterion (ADR 0020): ships when the OTP-parity
backlog is empty + the multi-node Phoenix-LiveView demo is clean +
the symlinked interfaces are drop-in + no open fidelity regressions +
the state-residency experiment is resolved (gate-5 MET 2026-06-22 --
landed, ~5% tight-loop win).** => this differential-parity
backlog IS the v0.6 critical path. 1.0 follows v0.6 per ADR 0007. See
`docs/design/02-roadmap.md`.

> **PRIORITY (2026-06-15, sharpened by ADR 0020 2026-06-22): functional
> parity FIRST; the dispatch-ratio perf residual is v0.7.** The remaining
> work is dominated by Gate-1 functional-parity items (the `# v0.6-IN`
> section below). The Gate-2 perf residual (the interpreter dispatch cliff +
> parallelism) is reframed per ADR 0019/0020: the dispatch-bound throughput
> RATIOS are v0.7 (the JIT/perf release), NOT a v0.6 task. v0.6's perf bar is
> **perceptible latency on real interactions** (ADR 0020) -- a REPORT, not a
> gate -- measured on the Phase-0.5 application rig (which already passes on
> the real-app classes). The in-scope state-residency dispatch experiment
> (gate-5) is RESOLVED -- landed 2026-06-22 with a ~5% tight-loop win, see the
> `# Performance` section. The fidelity/perf line:
> scheduling / ordering / latency-CORRECTNESS gaps stay v0.6 FIDELITY (they
> violate "feels the same"); throughput ratios are v0.7. Analysis +
> path-to-parity live in the OWNER crate docs (`dreamvm-interp.md`
> "Gate-2 dispatch performance", `dreamvm-jit-cranelift.md` "Current
> state -> Gate-2", `dreamvm-sched.md` "Gate-2 parallelism -- R6") and the
> `# Performance` section at the end of this file. Do not pull dispatch-ratio
> perf levers ahead of parity work; DO fix latency-correctness fidelity bugs.

> **RULE -- delete-on-completion (no tombstones).** When a chunk
> LANDS, its backlog entry is **REMOVED** from this file. The durable
> record is the git commit plus the design / scope / crate doc -- never
> a "-> LANDED" / "DONE" / "CLOSED" / "RESOLVED" / "(done)" marker left
> in place here. Marking an entry done instead of deleting it is a
> process error; this file is forward-looking only and carries no
> history. A forward entry MAY name a landed prerequisite when it
> genuinely sharpens the remaining work (e.g. "build X on the now-landed
> Y seam"), but a past-tense done-record is not a forward entry.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
  This doc carries a one-line pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*;
  this doc is decided-not-done only.
- **Out of scope** items are named explicitly so a cold reader
  sees what we declined.

**Grooming** rides chunk boundaries: close done (delete the entry
per the rule above), reclassify stale, promote ripe. This doc is
forward-looking; tombstones belong in git.

## Classification

Per `docs/stewardship/scope-and-completeness.md` + ADR 0020 (the
v0.6 -> v0.9 milestone arc). Every live entry is one of:

- **v0.6-IN (BEAM-compat parity)** -- DREAM's observable behaviour
  diverges from C BEAM on a real `.beam` input. Must fix for v0.6.
- **v0.6-FIDELITY** -- a scheduling / ordering / latency-CORRECTNESS gap
  (ADR 0020): DREAM does a thing OTP never does (a process starves on the
  run queue, mailbox/signal ordering, a GC-pause latency spike). It violates
  "feels the same" regardless of throughput, so it is v0.6 even though it
  smells like perf. NOT to be confused with a throughput RATIO (that is v0.7).
- **v0.6-CONTINGENT -- ACCEPTABLE AS-IS, fix-on-trigger.** DREAM's behaviour
  on this input is ALREADY acceptable for v0.6 -- either a *result* that is
  BEAM-faithful at a different *cost*, or an honest `notsup`/`badarg`/
  documented-divergence where OTP would do more. These do NOT block v0.6 and
  are NOT a backlog we must clear; they convert to work only when a real
  trigger appears (a consumer hits the gap, or the perf bar measures the
  cost). Most never will. A cold reader should read CONTINGENT as "fine for
  now," not "owed."
- **v0.7+ (perf / native-code).** Throughput RATIOS, the dispatch cliff, the
  type-specializing JIT, NIFs, io_uring, NUMA bind -- the v0.7 perf/native
  release (ADR 0020). Named here so a cold reader does not mistake them for
  v0.6 blockers. v0.8 = Erlang<->Rust interop; v0.9 = beyond-BEAM.
- **NORTHSTAR (post-v0.6, 1.x).** The pure-Rust / erly-`NodeSubstrate`
  convergence (ADR 0011) + pre-1.0 structural cleanups. Not a numbered
  milestone; a separate post-v0.6 program.
- **ERLY-OWNED** -- the primitive belongs in `~/projects/erly/`, but this is
  now **IN SCOPE for us** (2026-06-19 decision): if it can be done on the erly
  side, it is our work too -- we do it. **CRITICAL: all erly-side work happens
  in an isolated erly git WORKTREE** (`git worktree add` off erly main), built +
  tested green there, and merged to erly main ONLY when verified non-breaking --
  because dreamvm consumes erly, so a half-broken erly main breaks dreamvm
  builds. After an erly merge, update + rebuild dreamvm against it. (Per the
  standing rule, push erly FIRST when authorized.)
- **v0.6-OUT** -- out of v0.6 scope per the reframe; named here
  so a cold pickup sees the decline (multi-tenant, WASM, embedded, the
  esock/`socket_nif` surface, Rust-native gen_server hosting, `:lcnt`).

## Milestone map (2026-06-22)

Shape of the ~160 live work items (excludes anti-coast Research threads
and the explicit "do-not-consume" declarations), after the ADR-0020 pass:

- **v0.6 (~115, ~70%)** -- parity + fidelity + usability + acceptance +
  pre-ship docs. This IS the bulk of the backlog; the v0.6 exit criterion is
  emptying it. Count != effort: most are small (one BIF, one error shape),
  but the weeks concentrate in TWO KEYSTONES:
  - **Chain A** -- booting `file_server_2` + `logger` + `timer` through the
    *real* kernel supervisor (Application/OTP). Gates a cluster: ~8
    observability items (SASL reports, `logger_olp`, `user_drv`), several
    Application/OTP items (AC boot, `Config.Provider`, `mix release
    --mode embedded`), and the file-I/O front door. Highest-leverage unblock.
  - **Erly-consumption substrate (~14 crates)** -- `erly-rpc-tokio`,
    `erly-erpc-host-tokio`, `erly-io-host-core`, the trace/profiling clients.
    The substrate for the remaining distribution / RPC / observability parity.
  Plus the headline acceptance: **multi-node Phoenix LiveView + cross-node
  presence** (pg / `Phoenix.Tracker` items + the acceptance harness).
- **CONTINGENT (~32, ~20%) -- acceptable as-is, NOT a queue to clear.** Mostly
  the crypto/`public_key` exotic-curve + PQC tail, `rand` algorithm variants,
  perf-gated knobs. DREAM's current honest-`notsup`/known-divergence behaviour
  is fine for "feels the same"; fix-on-trigger only.
- **v0.7+ (~13, ~8%).** Dispatch-ratio cliff, the JIT, NIFs, io_uring, `+stbt`
  NUMA bind, rustls-OCSP. See the `# Performance` section + scattered
  `(v0.7)`-tagged items.
- **NORTHSTAR (~3).** `dreamvm-etf`/`erly-etf` dedup + pre-1.0 cleanups.
- **OUT (~12).** Declined; named in the Classification list above.

---

# v0.6-IN -- BEAM-compat parity

> **TOP PRIORITY (2026-06-15): drop-in compat binaries.** Making `erl`,
> `erlc`, `escript`, `elixir`, `iex`, `mix`, etc. real binaries on a user's
> PATH that look + feel identical (same args/flags) is the lead
> functional-parity goal -- it is what makes DREAM a *drop-in* and is the
> gate to mix / rebar3 / Elixir dev-environment UX out of the box. The
> launchers mostly exist (basename dispatch + parallel `dream <sub>` share
> the same code; see `## Compat-binary tree` + `docs/design/
> compat-binary-tree.md`). The remaining FUNCTIONAL work, promoted to the
> front of the queue:
> - **CB-4 basename-dispatch + flag fidelity (the drop-in BEHAVIOUR)**
>   (spec'd in `docs/design/compat-binary-install-and-arity.md`, using
>   CB-4a's arity-scan base). The goal is NOT that DREAM ships a system
>   installer. It is that `erl`/`erlc`/... **behave identically when
>   basename-invoked from a user's PATH** (correct argv[0] dispatch +
>   faithful args/flags). **CB-4a**, **CB-4c**, and **CB-4f** are landed.
>   The remaining drop-in blocker is the **CB-4u** usability floor below.
>   **CB-4b** (FHS/`$ROOT` system-install layout) is DE-EMPHASISED.
>   A test PATH dir suffices for validation; a real installer is packaging,
>   not a v0.6 goal.
> - **CB-4u dev-tool USABILITY FLOOR (NOT deferred, rides with this
>   priority).** A compat binary that OOMs or hangs does not "work on
>   PATH". Distinguish two perf concerns: the Gate-2 *ratio* (within 1.5x
>   of C BEAM) is deferred polish; the *usability floor* (boot completes
>   in tolerable time + memory) is a functional prerequisite of the
>   drop-in goal and is NOT deferred.
>   **RE-MEASURED 2026-06-15 on current main (flip-ON default). Full
>   table + method in `docs/process/devtool-usability-2026-06-15.md`.**
>   The stale alarms are resolved:
>   - **Elixir OOM is STALE -- DROP THE ALARM.** `elixir -e
>     'IO.puts(:ok)'` completes in ~0.72s at ~436 MB RSS, exit 0. No
>     OOM, no blowup. The old "OOM under a 3 GB cap" was a stale
>     `ulimit`/cgroup cap, NOT a memory bug. There is no leak /
>     non-reclamation signal anywhere in the sweep. DREAM's footprint
>     is a flat ~190-470 MB/tool (~2.6-5x C BEAM), steady across repeats,
>     a static cost well inside the floor.
>   - **`rebar3 version` is now ~0.80s (was ~12s, ~15x faster), exit 0,
>     byte-identical output.** Non-issue.
>   - **`iex` now reaches and exits the IEx prompt path.** The hang was
>     an ordered-init-argument bug: `init:get_arguments/0` hid explicit
>     `-user elixir` and lost the source order that OTP `user_sup` uses
>     to decide whether `-noshell` or `-user` wins. `dream iex --version`
>     and `printf ':init.stop()\n' | dream iex` now exit 0.
>   USABLE today (fast, no OOM/hang, correct): `erl` boot (~0.49s),
>   `erlc` (~0.72s, `.beam` byte-identical), `escript` (~0.70s), `rebar3
>   version` (~0.80s), `rebar3 new lib` (~1.82s, all 6 files), `rebar3
>   compile` on the generated lib, `elixir -e`, `iex --version`, and
>   `dialyzer --version` (~0.65s).
>   No CB-4u usability-floor blocker is currently open from the latest
>   sweep. Newly surfaced compat-tool functional gaps still ride this
>   lane until the drop-in PATH story is ready.
>   dialyzer's erts-PLT full build remains the genuine per-instruction
>   cliff (known-glacial; a SUBSTRATE/ratio concern, not a usability-floor
>   question for `--version`, which passes). The irreducible "slower than
>   OTP" remainder is acceptable for v0.6 dev use; full speed = the JIT
>   (1.x). Goal: tools go from "barely runs / 12s" to "usable", NOT to
>   "as fast as OTP".
> The Gate-2 *ratio* / fib-microbench / make-it-as-fast-as-C-BEAM work is
> the SEPARATE DEFERRED concern -- see `# Performance (Gate-2) --
> DEFERRED`. Do NOT couple the functional drop-in work to the ratio; DO
> treat the usability floor (CB-4u) as part of it.

## Phase 0.5 -- aggregate application latency gate (ADR 0019/0020)

> The v0.6 perf commitment (ADR 0020, refining 0019): **perceptible LATENCY
> on real interactions** on a realistic mixed Phoenix/OTP app (compute + IO +
> messaging + GC) under MATCHED-`+S` load on a quiesced host, vs OTP 29.0.1
> BeamAsm. The GATING classes are the real-application ones (http/`/api/work`,
> presence, pingpong, and PubSub fan-out / GenServer at REALISTIC volumes);
> the dispatch-isolating synthetic proxies (fib, max-rate saturation) are
> reported as DIAGNOSTICS, NOT gates -- they are at the interpreter-vs-JIT
> structural floor (ADR 0018/0019/0020), which the JIT closes in v0.7. v0.6
> perf is a REPORT; what makes v0.6 ship is the OTP-parity backlog emptying
> (the exit criterion), with this rig confirming no perceptible-latency
> regression on real interactions. Design + plan: the rig extends
> `scripts/perf-phoenix-liveview-load.sh` + `crates/dreamvm-acceptance`.

Prerequisites: BOTH HOLD (verified 2026-06-19). Phoenix.Tracker crash fixed
(cross-module tail-HO-BIF closure dispatch; the map-comprehension hypothesis
was exonerated). Multi-scheduler N>1 WS serving CORRECT -- but STATIC (R6
socket-migration open, `dreamvm-sched.md`), so it does not scale under
serving; `+S1` is the honest per-thread gate.

Metric (decided, anti-cliff scope refined by ADR 0020): request-weighted
GEOMETRIC mean of per-class ratios (`r_c` = DREAM/CBEAM p99-latency, or
CBEAM/DREAM throughput for the saturation class). PASS = over the GATING
real-application classes, (aggregate <= 1.5) AND (no gating class `r_c` >
3.0, the anti-cliff floor) AND (zero request errors), GATED AT `+S1`. The
synthetic dispatch-bound proxies (fib, max-rate saturation) are
report-only DIAGNOSTICS and do NOT fire the anti-cliff (ADR 0020) -- their
breach is the expected interpreter-vs-JIT floor, closed in v0.7. `+S{4,32}`
are MANDATORY-to-run + report but inform the R6 scheduler lever, NOT the
verdict. Attribution is portable in-VM counters
(`erlang:statistics(scheduler_wall_time | garbage_collection | reductions)`,
identical on both VMs -- this host has no `perf`/`flamegraph`); an OS
flamegraph is an opt-in `PERF=1` confirmation where the host permits.

Rig SMOKE-VALIDATED end-to-end on the dev box (2026-06-19, light `+S1`
single point): boots both VMs, drives all 5 classes 0-errors, emits the
per-class table + verdict, exit-status correct. The first NOISY (not-the-gate)
data point is directionally ADR-0019-consistent + encouraging: the realistic
classes PASS (`http`/`/api/work` compute+GC+JSON+ETS = **0.968x, DREAM
faster**; presence 1.44x; pingpong 1.71x) while only the dispatch-bound
synthetic proxies breach the 3.0 cliff (saturation 44.5x, fanout 14x). This
is the empirical hint that a realistic app may land far closer than the
microbenches -- the quiet-box run is what decides it. Attribution is now wired
to probe the LIVE workload VMs (DREAM via `cluster rpc`, C BEAM via `erl_call`,
reductions + GC deltas around the load window), and the first live attribution
LOCALIZES the cliff to DISPATCH: on the saturation/fanout basket DREAM did 16.1x
the reductions (4.48B vs 278M) but only 0.01x the GC-words -- the residual is
the interpreter dispatch loop, NOT GC (C4 already handles that), empirically
corroborating ADR 0019. (DREAM scheduler-utilisation attribution reads `n/a` --
`erlang:system_flag(scheduler_wall_time, true)` raises `badarg`; see the
Observability gap.)

Rig infrastructure: BUILT (the `/api/work` endpoint + its differential test,
the `mixed`-mode load driver, the `scripts/perf-phase05-aggregate.sh`
orchestrator + `phase05_attribution.escript` + the `phase05_verdict.py`
geomean/3-condition math with a green offline self-test are all on `main`).
Remaining work:
- [ ] **The quiesced-host run (the actual gate measurement).** Run
      `scripts/perf-phase05-aggregate.sh` on a dedicated quiet box (mise OTP +
      release `dreamvm-cli` + acceptance ebins) and write
      `docs/process/perf-phase05-aggregate-<date>.md` (verbatim output, the
      `+S1` gating verdict, the `+S{4,32}` scaling axis, the per-class
      attribution table). The dev box is shared/noisy + has no `perf`, so the
      verdict is not trustworthy here -- this is the one step that needs a real
      host. Then flip `remaining-perf-rigs.md` S2 DESIGN-ONLY -> LANDED.
- [ ] Switch attribution sampling from the standalone-aligned-node form to
      in-daemon `-eval`/cluster-rpc sampling into the live node (the script's
      current form is portable + identical on both legs, but in-daemon is more
      faithful; documented in the escript header).
- [ ] Follow-on (CI hygiene, not the gate): an acceptance-tier N>1 WS-serving
      test so "0 errors at `+S32`" is CI-asserted, not just documented.

Honest expectation: likely FAILS at `+S1` on the saturation + fanout classes
(the per-class `r_c` > 3.0 ceiling fires), naming the dispatch/scheduler lever
on a real app -- the evidence ADR 0019 says re-arms substrate-vs-JIT. A pass
needs the dispatch cliff (`dreamvm-interp.md` "Gate-2 dispatch") and/or R6
socket migration (`dreamvm-sched.md`), not the JIT.

## Substrate / scheduler readiness

> **Governing direction: `docs/design/multi-scheduler-runtime.md` +
> ADR 0014 (accepted).** The N-thread runtime design is the authority:
> N dedicated OS threads, one scheduler/thread over a shared
> `Arc<Environment>`, tokio separate for trap futures; Chase-Lev
> work-stealing (`crossbeam-deque`); per-scheduler MPSC inbox for
> cross-scheduler send. The entries below are the residuals the runtime
> buildout did not close.

- **Boot-driver "retry on Drained" special-case accretion (design smell).**
  The synchronous boot driver (`-s`/`-run`/`-eval`/escript,
  `boot_executor`/`drive_until_exit`) answers "is the system genuinely
  quiescent vs just waiting on external IO/timers?" with an ad-hoc, growing
  retry-on-`Drained` list (trap futures, sockets, ports, receive-timer wake --
  each a separate point-fix). A unified predicate ("any process parked on an
  unresolved external condition -> not done") would close the class. The
  inverse failure is the open **B-CT-TSSPIN** bug (test_server timetrap
  busy-spins instead of parking -- the CT MVP gate). See
  `docs/process/design-review-2026-06-15.md` #2.
- **(v0.7 perf) Cross-table process migration mid-flight -- the parallelism residual
  (ADR 0014 "After R6").** A *running* process is not migrated between
  scheduler tables coherently: migrating a mid-flight I/O-bound process
  (acceptor/handler) stalls its connection, so the serving daemon keeps
  static placement (a process stays where it spawned). Consequence: at
  `+S N` serving work concentrates on the scheduler the app booted on (no
  cross-core spread), so the `+S32`-vs-`+S32` SATURATION ratio vs C BEAM
  is ~56x (DREAM single-effective-scheduler vs C BEAM's 32) even though
  serving is now correct. Closing this -- migrating a process WITHOUT
  losing its in-flight async I/O, then re-enabling steal in the daemon --
  is the headline Gate-2 parallelism lever -- BUT see the R6-increment-#2
  finding below: cross-core placement yields NO throughput on the serving
  workload (it is dispatch/copy-bound, not run-queue-bound), so this lever
  is de-prioritised behind dispatch/codegen + per-proc footprint. The
  `Stealer` seam (`PriorityQueue::stealers()` / `Pool::stealers()`) + the
  override directory are in place. The remaining genuine blocker is NOT a
  "socket-reader binding migration" primitive (sockets already follow the
  process by residency -- see below) but (a) preserving a `TrapWaiting`
  process's in-flight trap future across a move (ADR 0014 invariant #5,
  "trap futures never cross schedulers") and (b) the spawn-time
  migration-race fix below, plus the migration-FIFO-flush loom harness. Per
  ADR 0014 this is the H6 port-migration follow-on (ports also pin to their
  owner scheduler until it lands). See `multi-scheduler-runtime.md`
  "After R6".
  - **Spawn-placement balancing (M6) -- mechanism landed, daemon OFF, NO-WIN.**
    Built (`Scheduler::set_spawn_placement_enabled` + round-robin in
    `drain_spawn_intents`, proven by `tests/spawn_placement_balancing.rs`) but
    does NOT help serving: M6-ON gives no throughput (the workload is dispatch/
    copy-bound, not run-queue-bound) and a spawn-time migration RACE (link/
    monitor/signal forwarding around the override-publish window, NOT a socket
    sever -- sockets follow the process by residency) breaks serving at scale.
    Reverted to no shipped change (`DREAM_SPAWN_PLACEMENT=1` is the default-OFF
    repro). The migration-race hunt is correctly de-prioritised behind dispatch/
    codegen + per-proc footprint. Detail: `dreamvm-sched.md`. (M6 stays a usable
    load-spreader for compute trees whose children inherit no I/O.)
- **Per-seam loom harnesses (ADR 0014 DoD).** The harnesses named in the
  design's "loom concurrency-test DoD" (work-stealing deque integration,
  `DistInboxRouter` sharding, `PortTable` notify race,
  `AsyncBifVmState` isolation, migration-FIFO flush) still owe coverage.
  The `SocketDeliveryRegistry` harness is the template.
  (Also tracked under Test infrastructure.)
- **Mid-run preemption (JIT only).** The *interpreter* preempts at
  function boundaries (`LatencyPolicy::should_yield(fcalls <= 0)` ->
  `InterpError::Yielded`); the gap is **JIT Tier 1**, which does not
  generate yield-safe suspension points. Per ADR 0014 this does NOT
  block multi-scheduler; it slots into the same `Yielded`
  machinery when the JIT becomes a headline execution path.
- **ring's Gate-2 residual is NOT a per-slot sched/spawn lever -- localised
  + closed for the substrate lanes (2026-06-14).** A `dreamvm-sched` +
  `dreamvm-process` profiling pass measured that `ring` runs ~50-90 token
  hops per `run_one` slot (4000-reduction budget; `ring(100,1000)` =
  100 000 hops in 1 103 slots), so all per-slot overhead (the
  `ProcessBifCtx` rebuild's ~15 `Arc` clones + 2 `RwLock<Arc<_>>` reads,
  the trace/profile hooks, the heap-arena bracket) is amortised ~90x and
  is immaterial. Built + measured two candidate per-slot reductions (a
  generation-guarded snapshot cache for the `init_args`/dispatch-table
  RwLock reads; an `AtomicBool` fast-path gate for the unconditional
  `system_profile` emits): interleaved A/B (21 reps each) moved
  single-thread `ring(2000,2000)` by +0.4% (noise) -- **reverted** under
  "keep only what helps". Also confirmed the empty per-spawn collections
  already allocate nothing (Rust std lazy), and the `mailbox_tokens`
  64 B-`Option`-per-message queue costs ~1.4 ns/op (boxing saves ~0.2%).
  **Lever redirected:** ring's per-hop cost is the dispatch loop
  (`dreamvm-interp`, the ADR-0018 dispatch-encoding/IR-count lever) + the
  per-message `Term::copy_into` (`dreamvm-gc`/`dreamvm-term`), the same
  layers that bound fib/sieve -- not a distinct substrate lever. The
  per-slot `RwLock` reads stay a real N>1 contention point; revisit only
  with a multi-scheduler contention measurement. See
  `docs/process/perf-bar-current-2026-06-14.md` ("ring lever localisation")
  + `docs/crates/dreamvm-sched.md` / `dreamvm-process.md`.
- **gen_server's Gate-2 residual is NOT the process-side mailbox -- LEVER
  CLOSED (do not re-attempt; localised 2026-06-14, `dreamvm-process`/
  `dreamvm-mailbox` lane).** A profile-guided pass attacked gen_server's
  "mailbox + dispatch" residual from the mailbox data-structure side and
  closed it as a non-lever, with `erl_message.c` / `erl_proc_sig_queue.h`
  comparison: the save-pointer optimisation is present and BEAM-correct (no
  O(n^2) selective-receive re-scan), enqueue is O(1), the steady-state
  gen_server reply is a front match, and the whole mailbox round-trip is
  ~14 ns (criterion `mailbox/front_match`) against ~18-21 us/call (< 0.1%).
  The token-slot box lever was assessed at mailbox depth ~1 (~0.2% on ring)
  and redirected: it pays off only at FAN-OUT scale (landed -- see the
  fan-out send-envelope work in `docs/crates/dreamvm-process.md`).
  gen_server's residual is the **dispatch loop** (the OTP gen_server
  interpreted stack, ADR-0018 dispatch-encoding/IR-count) + the per-message
  `Term::copy_into` -- the same layers that bound ring/fib/sieve, NOT a
  distinct process-side lever. One genuine forward follow-up (NOT a Gate-2
  lever, do not chase): `Mailbox` remove-on-match is `VecDeque::remove(i)` =
  O(n) for a *mid-queue* match where OTP's linked-list
  `erts_msgq_unlink_msg_set_save_first` is O(1) -- a complexity-class
  divergence that only bites deep-prefix selective receive
  (`mailbox/back_match/1000` ~2.7 us), which gen_server does not exercise;
  the scope doc's standing "hold until profiling shows it matters" verdict
  is reaffirmed.

## GC + reduction model (K3 cluster)

The reduction-charging fidelity arc (target, gaps, ordered chunks,
observable-vs-latitude split) is decided in
`docs/design/reduction-cost-model.md`. The entries below are the
remaining work items.

- **Minor-GC `young_limit` / major-GC `old_limit` runaway in a long-running
  allocating process (latent; found 2026-06-20 during the escript-memory
  root-cause).** In `dreamvm-gc/src/heap.rs`: the minor-GC `young_limit` grows
  to fit total slot CHURN (garbage included), not survivors, and `old_limit`
  grows lockstep so a major sweep never fires -- so a process that allocates a
  lot of short-lived garbage over a long run accumulates promotions in the old
  region forever (heap monotonically grows even though live set is bounded).
  Prototyped + reverted during the escript fix because (a) fixing it did NOT
  reduce that blowup (the O(n^2) HAMT-copy in the map-update opcodes dominated,
  now fixed) and (b) it carries GC-correctness regression risk. Real latent
  bug; size `young_limit` to survivors + let `old_limit` decouple so a major
  sweep fires. Needs the GC-stress + `garbage_collect` battery to stay green.
- **Allocation-pressure GC trigger -- per-BIF budget RESIDUAL.** The
  mid-slot allocation-pressure trigger landed (a per-slot soft cap armed at
  `young_limit`; the interpreter's reduction-boundary check forces an early
  yield so the slot-boundary GC bounds the young gen) and the `need`-parameter
  question resolved (DREAM's slab-list arena has no contiguous-fit failure
  analogue; `grow_to_fit` snaps the post-GC limit to an oversized live set).
  *Residual:* only the per-BIF allocation budget -- a single mega-allocating
  BIF like `lists:seq/2` builds its list atomically (mirroring OTP's in-BIF
  `HAlloc`); the dispatch-loop trigger cannot interrupt mid-BIF. See
  `docs/design/reduction-cost-model.md` "Chunk 1 Residual 2".
- **(v0.7 perf) Live-tagged x_reg root subset.** Both flip states currently root the
  full allocated X register file; OTP narrows to the `live` operand only,
  so DREAM over-conserves binaries in dead registers. The C12 narrowing
  (`resume_live_x_extent`, narrow to the resume op's live bound) was
  reverted because the resume op's bound does not reliably describe the live
  X extent at an arbitrary slot-boundary GC (it caused the GAP-9 UAF -- a
  missing root). Re-narrowing is a perf lever (~19% sieve N=5000) that
  reinstates only behind a sound, independently-verified live-X source; the
  full-rooting snapshot model is correct meanwhile. See
  `c4-copying-collector.md` 9.11.15 + the GAP-9 root cause.
- **Dispatch levers (interpreter) -- incremental gains banked, the structural
  gap is the LEVER STILL OPEN.** Several per-call dispatch costs have been paid
  down (the `ReturnFrame` shrink 112->32 B via a boxed trace mark; dropping the
  per-call `return_module` Arc clone (C16) via lazy `None`-frame stamping; the
  C14 cached `select_val` env check that closed the C4-flip fib regression),
  banking fib/sieve/list_walk wins -- detail in `docs/crates/dreamvm-interp.md`
  + `c4-copying-collector.md`. **Remaining intra-module gap** is the dispatch
  `match` tax (interpreter-vs-threaded-code structural cost) + genuine-move
  clones (`op_move`, `gc_bif2` owned args) that cannot be borrowed away. Gate 2
  still fails (sieve/fib/gen_server/ring); these incremental levers narrow but
  do not close the structural interpreter gap. The remaining stable-Rust
  encoding/IR levers are exhausted (superinstructions REVERTED, IR move-elim
  zero on the real corpus, threaded dispatch NO-GO -- see the v0.6-CONTINGENT
  dispatch-lever entries); per ADR 0018 the structural residual is a Gate-2
  design decision (see `docs/process/v0.6-readiness-audit.md` Gate-2), with the
  JIT (`dreamvm-jit-cranelift`) the only path to threaded-code parity.

## Arena (C4 copying-collector)

- **Off-heap retention-store rule (discipline, not a task).** Any new
  long-lived `Term` store must detach at the boundary via
  `OffHeapTerm`/`copy_into(off_heap)`; a live-arena destination (mailbox send,
  trap-resume, ETS read copy-out) stays raw and is covered by the debug-build
  `Term::debug_assert_off_heap` checker. The 3-layer enforcement (armed runtime
  checker, `OffHeapTerm` newtype on ets/persistent_term/timer, exhaustive
  `pending_dist_*` GC-rootset destructure) is in place.
- **Per-pool GC variation** (multi-scheduler concern).
- **Old-gen initial capacity.** Currently `2 * INITIAL_HEAP_SIZE`
  (466 slots); BEAM starts at 0. Subtle but observable.

## Term representation

- **Narrow `Term` follow-ons (N4, N5) -- GOVERNED BY ADR 0013
  (Accepted).** The tagged-word flip (N0-N3) landed; `Term` is now a
  tagged 8-byte word. Remaining on the ADR 0013 roadmap: **N4**
  (bignum/float boxing perf guard) and **N5** (magic refs -- the
  ETS-compiled-MS / `re:compile` / `binary:compile_pattern`
  `is_reference/1`-true fix, see the magic-ref item below; the boxed-ref
  payload gains a magic-payload slot + a `Ref -> program` side table).
  **Read ADR 0013 + `docs/design/narrow-term-n3-playbook.md` before
  touching any Term-representation / magic-ref / X-reg-scale item
  below;** Term-rep changes still serialize (no two run concurrent).

- **Native-record "always false" site inventory.** DREAM has no
  native-record (OTP 29) representation; the stance is encoded in
  FOUR places that must all flip together when the repr lands:
  `erlang:is_record/1,2,3` (dreamvm-bif-erlang `type_tests.rs`) and
  the `is_any_native_record` / `is_native_record` /
  `get_record_elements` / `is_record_accessible` opcode arms
  (dreamvm-interp). Each site cites this stance; this entry is the
  single list so the native-record chunk misses none.

- **`erts_debug:flat_size/1` hashmap (>32-key) residual.**
  `Term::heap_word_size` (`dreamvm-term::repr_view`) is now OTP-29
  byte-exact for every term shape EXCEPT large maps: a map with more
  than 32 keys becomes a HAMT in C BEAM, and `size_object` walks the
  collision-tree nodes (`1 + bitcount + header_arity` per node,
  `copy.c`). DREAM's large map is an `imbl::HashMap`, a different data
  structure, so the per-node geometry cannot be reproduced; large maps
  reuse the flatmap word shape as a faithful lower-bound (a 33-key map
  reports 70 vs OTP's 123). Repro: `erts_debug:flat_size(maps:from_list(
  [{I,0}||I<-lists:seq(1,33)]))` -> DREAM 70, OTP 123. Closing this
  needs DREAM to model the OTP HAMT node fan-out for the size walk only
  (the stored structure stays `imbl`); low-value (flat_size of big maps
  is rarely consumed at exactness) and gated behind a real consumer.
- **Bit-level binary residuals.** The `Repr::BitBinary` representation
  is built (see `docs/design/bit-level-binary-representation.md`).
  Remaining: the zero-copy-send perf follow-on below.
- **Refc-binary repr / zero-copy send -- bit-binary chunk 6.** The
  `BitBinary` `Arc<[u8]>` backing serves this; binary cloning on send is
  a measured Phoenix HTML broadcast cost. Perf follow-on, behind a
  criterion benchmark.

## Distribution

- **OTP-style reconnect backoff for `reconnect_dropped` (LOW PRIORITY refinement).**
  `DreamNode::reconnect_dropped` (`dreamvm-node/src/node.rs:2833`) + the daemon
  re-dial sweep (`daemon_cmd.rs:7330`) re-dial dropped peers on a FIXED 2s cadence.
  OTP grows the retry interval (net_kernel setup-timeout / connect retry). Refine:
  turn `dropped_peers: HashSet` into a map carrying next-attempt-time + attempt
  count; the sweep skips nodes whose backoff has not elapsed (cite `net_kernel.erl`
  setup-timeout). Reduces EPMD spam on dead peers. NOT a keystone (the
  reconnect-on-drop CORRECTNESS already works -- this is cadence polish). Touches
  only coordinator retry bookkeeping, never the wire/handshake/ETF path
  `cbeam_peer.rs` pins; gate on `cbeam_peer` + the dist surface staying green.
  (Surfaced closing C-6, which was otherwise already-shipped/misframed -- see
  `docs/process/v0.6-keystones.md` K-C C-6.)

> **Two-node harness LANDED (`ClusterLab`).** The 2-daemon /
> 2-node-differential residuals below are no longer blocked on test
> infrastructure: `crates/dreamvm-acceptance/tests/harness/cluster_lab.rs`
> boots N DREAM daemons on a shared embedded EPMD with the generic
> `cluster rpc <node> <M> <F>` control plane; r5b/r6/global_converge run on
> it. Remaining harness increment: the `NodeKind::CBeam` differential-peer
> path (a real `erl -name` peer on a private EPMD) for the daemon-level
> ClusterLab consumers that need a C BEAM oracle peer rather than two DREAM
> daemons.
>
> **Wire-format C-BEAM differential LANDED (`dreamvm-distribution`).** The
> wire-layer half of the C-BEAM-peer increment is done:
> `crates/dreamvm-distribution/tests/cbeam_peer.rs` stands up a real `erl
> -name` node on a private real C `epmd` (pinned mise OTP 29.0.1) and drives
> the actual dist protocol DREAM <-> C BEAM in both directions -- handshake +
> DFLAGS negotiation, ETF-over-dist, pid encode/decode (with creation, both
> directions), atom cache (`DFLAG_DIST_HDR_ATOM_CACHE`), and 256 KiB
> fragmentation (`DFLAG_FRAGMENTS`). No wire divergence found; the surfaces
> flagged as the likeliest real divergences are now pinned against a real C
> BEAM oracle, not just erly. The ClusterLab `NodeKind::CBeam` increment above
> is still open for the daemon-level / OTP-application consumers (mnesia,
> user-`alias/1` 2-node differential).

- **Dist `spawn_request` custom-tag + reply-mode options (PROMOTED -- blocks
  distributed mnesia, `erpc:multicall`, `rpc:multicall`).** `erts_internal:
  dist_spawn_request/4` parses only the `link` / `monitor` *atom* options from
  `Opts`; it ignores `{reply, error_only|no}`, `{reply_tag, T}`, and `{monitor,
  [{tag, T}]}` (the tuple-form OTP 24+ options). Consequence: the remote spawn
  always delivers a *success* `{spawn_reply, Ref, ok, Pid}` with the DEFAULT tag,
  where OTP under `{reply, error_only}` sends NO success reply and (for
  `{reply_tag, T}` / `{monitor, [{tag, T}]}`) delivers a CUSTOM-tagged
  spawn_reply / monitor-DOWN. `erpc:multicall`'s selective receive matches only
  the custom `{T, ReqId, ...}` tags, so the default-tagged reply never matches
  and the call blocks forever (infinity timeout). The chain that breaks:
  `erpc:multicall` (`lib/kernel/src/erpc.erl` `mcall_send_request/5`) <-
  `rpc:multicall/4` (`lib/kernel/src/rpc.erl:878`) <-
  `mnesia_monitor:negotiate_protocol_impl/2` (`lib/mnesia/src/mnesia_monitor.erl:150`)
  <- `mnesia_controller:connect_nodes2/3` (the `change_config(extra_db_nodes,
  [N])` schema merge). Net effect: **a 2-node mnesia cluster cannot form on
  DREAM** (`mnesia:change_config(extra_db_nodes, [N2])` hangs); the rest of
  distributed mnesia (ram/disc replication, cross-node transactions) is gated
  behind it and untested. `erpc:call` / `send_request` / `cast` and cross-node
  `gen_server:call` / link / monitor all work, so the fault is isolated to
  `spawn_request`'s option handling. Owning fix spans `dreamvm-bif-erlang`
  (`dist_spawn_request/4` -- parse `reply` / `reply_tag` / `monitor {tag,_}`,
  carry them on `PendingDistSpawnRequest`) + `dreamvm-distribution` (the
  `SpawnReply` delivery in `router.rs` -- use the custom reply tag, suppress the
  success reply under `error_only`) + `dreamvm-sched` (the live
  `apply_dist_events` SpawnReply path + the custom-tagged monitor-DOWN). The
  same `spawn_request/5` option gap also reproduces on a LOCAL (same-node) spawn
  -- the dist and local paths share the option-parse defect. **Failing-first
  oracle landed:** `crates/dreamvm-acceptance/tests/mnesia_dist.rs` (the
  irreducible `spawn_request` reproduction + the full 2-node mnesia replication
  surface, every step pinned to the OTP 29.0.1 oracle). OTP source authority:
  `erts/preloaded/src/erlang.erl` `spawn_request/5`; `erts/emulator/beam/dist.c`
  `erts_internal_dist_spawn_request_4`.
- **Distributed-spawn residuals.**
  - **`erts_link_dist_insert` failure window** (degenerate race): OTP
    sends `link_exit_noconnection` if the dist-link insert fails on a
    mid-spawn disconnect; DREAM's `dist_links.insert` cannot fail. Out
    of scope for single-tenant resilience; note only.
- **`rpc:call/4`** end-to-end. Requires `erly-rpc-tokio`
  integration + `user` process for I/O. ERLY-OWNED on the
  protocol side; DREAM wires it up. (`dreamvm-distribution.md` C3)
- **Distribution group leader + I/O routing.** The `user` process +
  remote IO group leader for distributed `io:format` and `rpc:call`
  output capture. The `DOP_GROUP_LEADER` opcode is wired; the full
  IO device routing defers until the `user` process is built.
- **Cross-node creation tracking across reconnects.** A remote node
  restarting *while* a peer holds its pids (and the dist connection
  never fully drops) requires per-peer-node creation history across
  reconnects. Promote when a real consumer hits it.
- **Cross-node `{alias, demonitor}` 2-node daemon differential.** The single-
  daemon legs are pinned (cross-node `demonitor(Ref, [flush])` differentially
  over a real TLS-dist wire; `DOP_ALIAS_SEND` wired both directions and
  exercised by every `cluster status`/`app-status` RPC). Remaining: a dedicated
  user-`alias/1` 2-node differential on `ClusterLab` (the `NodeKind::CBeam`
  peer path), only re-tests composition of already-pinned legs.
- **`TimerWheel::set_node` has no production caller** (dead-ish pre-1.0 API;
  only matters if dynamic dist-up via `net_kernel:start/1` ever lands, at which
  point DREAM's pre-dist sentinel-keyed timers would epoch-split where OTP's
  internal refs survive `setnode`).

## Process model + signals

- **`sequential_trace_token` live 5-tuple not reconstructable cross-process.**
  `{sequential_trace_token, [] | {Flags, Label, Serial, Sender, LastCnt}}`.
  DREAM now returns `[]` (correct OTP absent-token sentinel). The live
  5-tuple requires the sender Pid from `SeqTraceToken` (layer 7 state).
  Full implementation deferred until cross-process execution state is
  reachable at layer 6. OTP source: `erl_bif_info.c:2161`.
- **`process_flag(error_handler)` already wired**, but module-loaded
  dispatch fallback still needs more empirical coverage of Elixir's
  `Kernel.ErrorHandler` path.
- **Process flags stored-but-ignored audit.** `process_flag/2`
  accepts flags that DREAM stores but does not fully act on
  (`priority`, `async_dist`, `message_queue_data`). Re-audit
  periodically.
- **Newly-spawned process can starve >30ms under run-queue load
  (scheduler fairness tail).** Surfaced by the 2026-06-21 Elixir
  concurrency differential sweep (`Task`/`GenServer`/`Supervisor` etc;
  all *semantics* matched OTP exactly). A trivially-short
  `Task.async(fn -> exit(:bye) end)` task, when ~200 other (sleeping)
  processes are on the node, occasionally has NOT been scheduled to run
  at all ~30ms after spawn -- `Process.alive?(t.pid)` still returns
  `true` and no exit signals have been delivered. OTP runs the new
  process promptly every time. Reproducible at ~1/200 (0.5%), stable
  across runs. Pure-primitive repro (no Task internals):

  ```elixir
  {:ok, sup} = Task.Supervisor.start_link()
  for _ <- 1..200, do: Task.Supervisor.start_child(sup, fn -> Process.sleep(3000) end)
  Process.flag(:trap_exit, true)
  outcomes = for _ <- 1..200 do
    t = Task.async(fn -> exit(:bye) end)
    Process.sleep(30)
    {Process.alive?(t.pid), elem(Process.info(self(), :messages), 1) |> length()}
  end
  Enum.frequencies(outcomes)
  # OTP:   %{{false, 2} => 200}
  # DREAM: %{{false, 2} => 199, {true, 0} => 1}  -- the {true,0} is the bug
  ```

  Not a signal-delivery-correctness bug: an isolated `spawn_link` +
  `Process.monitor` of an `exit(:bye)` process delivers both
  `{:EXIT,_,:bye}` and `{:DOWN,_,_,_,:bye}` 100/100 once the child has
  actually run. The defect is purely run-queue fairness: a freshly
  runnable process is not guaranteed a slot within a bounded window
  when the queue is deep. Belongs to the multi-scheduler run-queue work
  (`docs/design/multi-scheduler-runtime.md`); the single-effective-
  scheduler run-queue ordering should still admit new arrivals
  promptly. `dream_elixir_concurrency_diff.rs`'s `task.shutdown_exit`
  probe sidesteps it by awaiting the link-exit deterministically rather
  than sleeping.

- **v0.6-FIDELITY -- scheduler run-queue ordering: gen:call reply
  wakes caller before supervisor processes linked EXIT signal.**
  In OTP, when process P exits via the controlled termination path
  (`sys:terminate` -> `gen:call` reply-then-exit), the supervisor
  linked to P processes P's EXIT signal -- and restarts P's child --
  before the `gen_server:stop(P)` caller unblocks from its monitor
  DOWN. In DREAM the caller unblocks first.

  Root cause: `sys:handle_system_msg` sends `gen:reply(From, ok)` (to
  unblock the `sys:terminate` call in `proc_lib:stop`) BEFORE calling
  `Mod:system_terminate` which exits the process. That reply delivery
  wakes the caller during P's final slot -- before `exit_process` runs
  -- pushing the caller to `pending_wakeups` ahead of the supervisor.
  On the next run_one cycle, the caller is dequeued first, receives the
  DOWN from its own monitor, `gen_server:stop` returns, and the caller
  calls `which_children(Sup)` -- all before the supervisor has had a
  slot to drain its EXIT signal and restart the child.

  Confirmed discriminant (OTP 29.0.1 vs DREAM):

  ```erlang
  {ok, Sup} = supervisor:start_link(...),  % has permanent child child_a
  {_, OldPid, _, _} = lists:keyfind(child_a, 1, supervisor:which_children(Sup)),
  gen_server:stop(OldPid),
  {_, C, _, _} = lists:keyfind(child_a, 1, supervisor:which_children(Sup)),
  C =:= OldPid.
  % OTP:   false  (supervisor already restarted child)
  % DREAM: true   (supervisor has not yet processed EXIT)
  ```

  `timer:sleep(0)` between stop and which_children fixes DREAM; the
  divergence is purely run-queue scheduling order, not signal delivery
  (signals are in the queue; the supervisor just has not been scheduled
  yet). `sys:terminate` alone (without gen_server:stop) shows the same
  divergence; raw `exit(Pid, kill)` + receive DOWN does NOT (both
  behave identically to OTP when using kill).

  Practical hit: `error_logger:delete_report_handler` + re-add
  sequence fails on DREAM. `logger_server:call_h_async` spawns a
  process that calls `gen_event:stop(error_logger)` then
  `supervisor:delete_child(logger_sup, error_logger)` without yielding;
  DREAM's `delete_child` finds the child still `running` (supervisor
  has not processed its EXIT yet) and returns `{error, running}`, so
  the child spec stays in the supervisor and the subsequent
  `error_logger:add_report_handler` call fails with `noproc` because
  the spec references a dead process PID.

  Owner: `dreamvm-sched`. Fix direction: ensure the `gen:call` reply
  send from the terminating process does NOT schedule the caller ahead
  of linked-process EXIT propagation. Options: (a) suppress the
  caller wakeup from the reply-send if the sending process is in
  its own termination sequence (defer to `exit_process`-driven wakeup
  where the supervisor appears first in `pending_wakeups`); (b) give
  `pending_wakeups` entries from `exit_process` link-propagation a
  priority bump so they are enqueued in front of any wakeup from
  message delivery in the same slot.

## BIF surface gap-fill (erlang module)

- **`decode_packet` unknown-header title-casing (FIXED 2026-06-22, test
  coverage gap closed).** OTP title-cases the `Name` (3rd) element of
  `{http_header, Bit, Name, Oname, Value}` for unknown HTTP headers (e.g.,
  `"AB-CD"` -> `"Ab-Cd"`, `"x-request-id"` -> `"X-Request-Id"`). DREAM was
  passing the raw wire bytes unchanged. Fixed by adding `http_header_title_case`
  in `crates/dreamvm-bif-erlang/src/decode_packet.rs` and expanding the
  `httph_unknown_header` test to cover all-uppercase and all-lowercase wire
  inputs. Practical impact on Bandit/Plug: absorbed (Bandit immediately
  `String.downcase/1`s all headers), but a real BEAM-compat defect. Fix
  committed in this session.
- **`erlang:ref_to_list/1` raised `badarg` on Resource terms (FIXED 2026-06-22).**
  OTP NIF resources are magic references at the C level (`_TAG_HEADER_REF`), so
  `ref_to_list/1` formats them as `#Ref<channel.id...>` via `term2list_dsprintf`
  (`erts/emulator/beam/bif.c:4449-4454`). DREAM stores resources as `Repr::Resource`
  (a separate term variant), so the `ReprView::Ref` match in `bif_ref_to_list_proc`
  fell through to `badarg`. Practical consequence: any gen_server crash whose
  state/last_message contains a resource (e.g., a TLS socket state from
  `dreamvm-bif-ssl`) triggered a secondary `{error,badarg}` in
  `Elixir.Inspect.Reference.inspect/2` via Elixir's Logger crash translator, since
  `is_reference/1` correctly accepts resources (BEAM compat) and protocol dispatch
  routes them to `Inspect.Reference`. Fix: resource arm in `bif_ref_to_list_proc`
  formats the Arc pointer as `#Ref<0.addr_lo.addr_hi.0>`. Failing test landed first
  (`ref_to_list_resource_returns_ref_charlist` in `dreamvm-bif-erlang/src/process.rs`).
  OTP ref: `erts/emulator/beam/erl_printf_term.c:493-506` (REF_DEF fall-through).
- **Fabricated-shape sweep for NIF-surface BIFs -- residuals.** The bug
  class: a shipped NIF-surface BIF whose contract was invented (return
  shape or argument acceptance diverges from the C `nif_funcs[]` impl) and
  then pinned by a test that drove an inner helper with a self-invented
  shape rather than the registered BIF with the OTP wrapper's exact call
  shape. `prim_buffer`, `prim_inet` shims, `erts_internal`, and
  `prim_file` were swept and verified clean (return shapes match the OTP
  C impls / wrapper reply shapes; tests drive the registered BIF through
  the real `BifTable` with the wrapper call shapes -- see
  `crates/dreamvm-bif-erlang/tests/{prim_buffer_bifs,erts_internal_bifs,
  prim_tty_nif_shapes}.rs`, `crates/dreamvm-bif-inet/tests/
  prim_inet_nif_shapes.rs`, and `crates/dreamvm-bif-file/tests/
  prim_file_bifs.rs`). The prim_file sweep re-probed the full path-op +
  time-opt + list_dir surface against the mise-pinned OTP 29.0.1, added
  the missing `prim_file:list_dir_all/1`, and documented the swept-clean
  status in `docs/crates/dreamvm-bif-file.md` (the `list_dir/1`
  undecodable-name skip was VERIFIED already OTP-faithful 2026-06-19 -- the
  skip-vs-keep-as-binary decision lives in `erly`'s encoding layer
  `encode_list_dir_ok`/`encode_list_dir_all_ok`, confirmed differentially vs
  C BEAM `+fnu`; the original "gap" was an `fs_ops`-in-isolation misread).
  The surviving erts_internal divergence (`prim_tty:wcswidth/1`
  arg-shape) is deferred under *NIF-surface sweep residuals* below.
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **Tracer side, still open**: IP-tracer port wiring. `call_time` /
  `call_memory` per-MFA accumulators are now implemented and `eprof` /
  `cprof` run correctly (differential-tested vs OTP 29.0.1).
- **`fprof` trace-event surface**: `fprof` runs as the real OTP module
  but needs `return_to` events + the `{cp, CP}` caller annotation on
  `call` events (the `{trace_ts, Pid, call, {M,F,Arity}, {cp, CP}, TS}`
  shape) + the file-writing tracer path. DREAM emits `call` / `procs`
  / `running` / timestamp today; `return_to` + `{cp, CP}` are the gap.
  DEFERRED -- a separate trace-completeness increment.
- **OTP 28+ `kernel:erl_debugger` full attach** (live breakpoint
  suspension + resume) on top of the existing
  `erts_internal:breakpoint/4` / `notify_breakpoint_hit/3` stubs.
  Promote when a consumer drives it.
- `erlang:system_flag(schedulers_online, N)` -- the single-scheduler
  contract is handled + pinned (accepts N=1, returns the prior value,
  `system_info(schedulers_online)` consistent, badarg for N=0/N>schedulers;
  full-VM test in `dreamvm-sched`). The residual is only the multi-scheduler
  online-count adjustment (N>1), which is tied to the multi-scheduler runtime
  (defaults N=1) -- a substrate item, not a BIF-surface gap.

## Stdlib BIFs

- **2026-06-19 differential-sweep residuals (small, promote-per-consumer).**
  A broad differential sweep this session closed dozens of real divergences
  (re/unicode/binary, float-shortest Ryu tie-to-even, lists error-class,
  ets semantics + EEP-54 cause keys, crypto poly1305 + md4, bit-syntax
  bignum-float overflow, `erlang:'--'/2` `=:=` vs `==`, math/datetime bounds,
  ssl cert decode + encode/sign, rand parity, zlib gzip OS byte, uri_string
  inet parsers, code-server load/which, atomics/counters 64-bit range, ports
  line/packet framing, timer monotonic-end, the try/after exception-class
  backbone bug). Residual gaps each degrade honestly (notsup/badarg, never a
  silent wrong answer), promote per consumer:
  - **Ports: `in` / `out` (direction) and `overlapped_io`** (Windows-only,
    accepted+ignored off-Windows) ARE implemented
    (`dreamvm-port/src/ops.rs:545`), as are spawn/spawn_executable, packet
    1/2/4, line, stream, exit_status, binary -- all match OTP. `{fd, In, Out}`
    (a non-spawning port over two already-open inherited descriptors) is now
    modeled too (B2): the safe-fd subset `In = 0` / `Out = 1`|`2` (the peer
    `{fd, 0, 1}` case) wires into the spawn-port reader/channel/write
    machinery; an arbitrary descriptor by number returns `badarg` (no safe
    no-`unsafe` wrapper -- see the peer bullet below).
  - **`code:which(M)` for genuinely-preloaded modules** returns a disk path,
    not the atom `preloaded` -- DREAM loads its "preloaded" set from real
    `.beam` files (no in-emulator blob). Substrate distinction, not a code-server
    bug. Also `code:M(NonAtom)` returns `badarg` where OTP raises
    `function_clause` (OTP's `code.erl` wrapper carries `when is_atom(M)`
    guards; DREAM has no Erlang wrapper layer) -- a principled wrapper-layer gap.
  - **json atom-keyed map encode order** follows DREAM's term order, not OTP's
    non-portable atom-table-index order (pinned as `known_divergence`; binary-
    and integer-keyed maps -- the real-world JSON case -- match byte-for-byte).
- **Map iteration order in `~p` / `maps:to_list` / `maps:keys` is NOT a
  BEAM-compat bug (do not chase).** DREAM iterates maps in stable term-sorted
  order; C BEAM iterates in an internal order driven by the runtime's own
  data structures, which has no portable oracle. Two distinct mechanisms,
  both confirmed against the OTP source:
  - **Small maps (flatmaps, <=32 entries):** `~p` walks the flatmap in
    stored-key order. Flatmap keys are sorted by `erts_cmp_flatmap_keys`
    (`erts/emulator/beam/erl_utils.h:267`), which for two atom keys returns
    `key_a - key_b` -- the raw `Eterm` value difference, i.e. the
    **atom-table-index** (interning order), NOT the atom name. So atom-keyed
    flatmaps print in an order that depends on which atoms the VM interned
    first (`#{c=>3,a=>1,b=>2}` prints `c,a,b` for the VM-preinterned `a/b/c`,
    but `#{ztag=>..,atag=>..,mtag=>..}` of fresh atoms prints alphabetically
    because the compiler's atom-chunk layout happens to be alphabetical).
    Non-atom flatmap keys (integers, strings, binaries, tuples) fall through
    to full `erts_cmp` term order and **match DREAM byte-for-byte**.
  - **Large maps (hashmaps/HAMT, >32 entries):** `~p` walks
    `erts_internal:map_next(0, Map, ...)` in HAMT hash-bucket order, which is
    scrambled for **every** key type -- integers, strings, AND binaries all
    print in hash order (`#{18=>18,4=>4,34=>34,...}`), not DREAM's clean
    term-sorted order. There is no portable HAMT oracle; matching it would
    mean forking the exact hash + tree layout (a costume).
  Erlang documents map iteration order as undefined, so no correct program
  may depend on it and there is no deterministic oracle to match -- DREAM's
  stable order is acceptable and arguably preferable. The only consequence is
  that exact-`~p`-byte differential comparisons of maps must normalise key
  order (or compare `maps:to_list` after a sort) for: any large (>32) map,
  and any atom-keyed small map. Small maps keyed only by integers/strings/
  binaries/tuples compare byte-for-byte. This is a test-oracle-curation
  point, not a runtime fix. Re-verified against pinned OTP 29.0.1 (down to
  the `erts_cmp_flatmap_keys` C source) plus a full pretty-printer
  differential corpus (wide-term wrapping, `~P`/`~W` depth truncation,
  floats, binaries, bitstrings, the printable-string heuristic, atom
  quoting, bignums, improper lists, `~ts`/`~tp` unicode, integer bases --
  all byte-identical; map order was the *only* divergence), 2026-06-21.
  ALSO surfaces in `logger_formatter` `{report, Map}`
  output: a multi-key atom-keyed report renders its `k: v, ...` pairs in
  DREAM's term-sorted order vs OTP's atom-table order (confirmed 2026-06-20
  during the logger/sasl sweep). The `logger` surface itself is byte-faithful
  -- this is the same non-chaseable map-order divergence flowing through the
  report formatter, not a logger bug. The
  `dream_logger_surface_diff` battery keeps report probes single-key to stay
  clear of it.
- **ETS `set` / `bag` iteration order is NOT a BEAM-compat bug (do not
  chase) -- same class as the map-order entry above.** A `set`-backed ETS
  table iterates (`first`/`next`, `tab2list`, `select`, `match`, `foldl`) in
  the order of its backing store: DREAM uses a Rust `HashMap`, C BEAM the
  `erl_db_hash.c` linear-hash bucket layout. OTP documents `set` order as
  *undefined* (`ets.erl`: "one key, one object, *no order* among objects";
  `ets:foldl` "traversed in an *unspecified* order"), so no correct program
  may depend on it. Unlike maps, C BEAM's `set` order *is* deterministic
  within a build -- but matching it byte-for-byte would mean forking
  `erl_db_hash.c`'s internal hash + bucket-split history, a costume with no
  behavioural payoff. Surfaces most visibly through `digraph` (its vertex /
  edge tables are ETS `set`s): `digraph:vertices/1` / `edges/1` and therefore
  the *exact sequence* `digraph_utils:topsort/1` / `preorder/1` / `postorder/1`
  return differ from C BEAM -- but `topsort/1` is documented to return "*a*
  topological ordering" (only guarantee: no out-neighbour earlier), and
  DREAM's order satisfies that contract (validated as a partial order, not an
  exact list). Every `digraph` *algorithm* result (strong components,
  condensation, reachability, BFS-shortest paths, acyclic cycle rejection) and
  the entire `sofs` relational-algebra surface (its canonical forms are
  `lists:sort`ed) are byte-identical. The `dream_digraph_sofs_diff` battery
  normalises order-sensitive probes (sets sorted, topsort validated
  structurally) for exactly this reason. Verified against pinned OTP 29.0.1,
  2026-06-20 during the digraph/digraph_utils/sofs sweep.
- `maps:filter/2` iterator argument -- intercepts for `map/2`,
  `filter/2`, `fold/3`, `foreach/2`, `filtermap/2` were dropped;
  auto-load path through `maps.beam` works, but no native fast path.
  Promote when perf bar measures it.
- `re:` exotic-PCRE2 residue (latent). The engine is now `fancy-regex`
  (DECIDED -- see docs/crates/dreamvm-bif-erlang.md *re: engine
  decision*); lookahead / lookbehind / backreferences / named groups
  match C BEAM (differential oracle: `tests/re_oracle.rs`). Residue
  fancy-regex does not express: PCRE2 recursion / DEFINE subroutines,
  `\R` / `\X`, possessive-quantifier edge cases, and the PCRE2-only
  compile options (`dupnames`, `dollar_endonly`, `bsr_*`, `ucp`, which
  are accepted-and-discarded with a warning). None are exercised by OTP
  stdlib / Elixir / Phoenix. Close (with a fresh ADR + a real trigger,
  per ADR 0009 for any C-FFI/libpcre2 route) only when a real consumer
  reaches one of these constructs.
- **`re` `{newline, cr|any}` conventions (engine limitation, honest notsup).**
  `{newline, lf}` (default), `{newline, anycrlf}`, and `{newline, crlf}` are
  now implemented. `{newline, anycrlf}` is an exact engine mapping
  (`RegexBuilder::crlf(true)`). `{newline, crlf}` (strict: only `\r\n` as
  terminator) is approximated by the same flag -- the residual gap is that
  bare `\r` and bare `\n` also act as anchors in the engine, AND `.` excludes
  both `\r` and `\n` unconditionally (OTP's strict-crlf `.` matches bare `\r`
  and `\n`). Correct for well-formed Windows text (pure `\r\n` terminators).
  `{newline, cr}` and `{newline, any}` are HONEST `notsup`: `re:compile`
  returns `{error, ...}` and inline-pattern `re:run` returns `nomatch`.
  Closing the `crlf` residual gap and implementing `cr`/`any` requires a
  different engine or a full pattern rewrite pass. Close with the C-FFI/
  libpcre2 ADR trigger when a real consumer reaches these edge cases.
- **`rebar3 ct` failure noise: extra `test_server:ts_tc` separator printed to
  stdout on test failure (rebar3 only; NOT a standalone `dream ct_run` bug).**
  Under `rebar3 ct`, when a CT test fails DREAM prints an extra separator block
  that OTP suppresses:
  ```
  - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - -
  test_server:ts_tc at test_server.erl:1799 failed
  Reason: {test_case_failed, ...}
  - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - -
  ```
  Root cause: `ct_framework.erl:1004` calls `io:format(?def_gl, ...)` where
  `?def_gl = ct_default_gl` (OTP src `ct_util.hrl:28`). In OTP under rebar3,
  `ct_default_gl` forwards IO to its `ParentGL` (the rebar3 port connection),
  routing it to CT's HTML log and not stdout. In DREAM, `ParentGL` is DREAM's
  headless `user` IO server which outputs everything to stdout. Verified
  2026-06-22: in standalone `dream ct_run` both DREAM and OTP print an identical
  preamble separator block to stdout (not a divergence); the noise is specific to
  the rebar3 context where OTP's `ParentGL` is a port. The fix is either: (a) a
  `ct_default_gl` parent resolution heuristic for DREAM's headless mode, or (b)
  let `ct_default_gl`'s parent group leader silently drop `ct_error_notify` class
  output when no port ancestor is available. Test results and exit code are
  correct; this is cosmetic noise. (`dreamvm-sched.md` / `dreamvm_user_io.erl`)
- **Retire the `put_chars`/`setopts`/`getopts` intercepts** that
  shadow OTP `io.beam`. The io_server protocol substrate (phases
  A-D) is in place; confirm it has proven solid before retiring.
- **`peer` module substrate -- `standard_io` round-trip DONE.**
  `peer:start(#{connection => standard_io})` now round-trips end to end:
  `{ok, Pid, Node}` returns and `peer:call(Pid, erlang, node, [])` answers
  `Node`, matching OTP 29.0.1 (proved by the now-un-`#[ignore]`d
  `peer_start_standard_io_round_trip_matches_otp` integration test;
  `node =:= call`). Three pieces closed it, in order:
  1. **Self-spawn argv routing -- DONE.** `is_peer_self_spawn` -> `run_as_erl`
     (`dreamvm-cli/src/main.rs`) routes the peer child argv to the OTP-flag
     node-boot path instead of a clap usage error. NARROW gate: the adjacent
     `-user peer` pair plus a leading OTP flag (`peer:command_line/2` ends in
     `["-user", atom_to_list(?MODULE)]`, `lib/stdlib/src/peer.erl:1137`). Inert
     for `daemon --name X -name Y` forward-compat and `ct_run`'s `-sname ct`
     (bare name flags, never `-user peer`).
  2. **`-user <Mod>` user-process start -- DONE.** DREAM now honours OTP's
     `-user <Mod>` boot flag (`user_sup:check_flags/3` maps `{user, [User]}` ->
     `{list_to_atom(User), start, []}`, `start_user/3` does
     `apply(Mod, start, [])`, `lib/kernel/src/user_sup.erl:124,105`). DREAM
     bypasses `user_sup` (it installs `user` directly via
     `register_kernel_io_processes`), so the fix: when init args carry a custom
     `-user <Mod>` (non-`dreamvm_user_io`), `register_kernel_io_processes` brings
     up only `standard_error`/`user_drv`/`init`
     (`dreamvm_user_io:ensure_kernel_io_no_user/0`) and a post-shim
     `start_custom_user_process` (`daemon_cmd.rs`) applies `<Mod>:start/0` as the
     `user` process via `dreamvm_user_io:start_user_process/1` (mirrors
     `user_sup:wait_for_user_p/1`). The default boot stays byte-identical on
     `ensure_kernel_io/0`. For `-user peer` this runs `peer:start/0`, whose
     `io_server/0` opens the `{fd, 0, 1}` control port, registers `user`,
     and writes the `{started, node()}` handshake.
  3. **fd-port output flush -- DONE.** `Port::write` (`dreamvm-port`) now
     `flush()`es after `write_all` on the `{fd, 0, 1}` stdout handle. Without it
     a single quiet `port_command` (peer's lone `{started, node()}` handshake)
     sat unflushed in `tokio::io::stdout()`'s internal buffer until process exit
     or another write, so the origin's `peer:start/1` blocked to `timeout`. A
     chatty user process (multiple writes) masked the bug; peer is quiet.
  - **`open_port({fd, In, Out}, ...)` modeling -- DONE (B2).** The booted
    peer child runs `peer:io_server/0`, whose control channel is
    `open_port({fd, 0, 1}, [eof, binary])` -- a port backed by the running
    VM's *own* inherited stdin (fd 0) / stdout (fd 1), NOT a spawned
    subprocess. This is now modeled as a non-spawning port wired into the
    SAME reader-task / channel / write machinery as spawn ports
    (`dreamvm-port` `Port::open_fd_streams` / `Port::open_fd`,
    `PortTable::open_fd_port`, recognised in `ops.rs::open_port` via
    `fd_port_fds`), honoring `eof` / `binary` / `{packet, N}` / `line`.
    Safe-fd note: only the inherited STANDARD descriptors have a safe
    (no-`unsafe`) wrapper -- `In = 0` -> stdin, `Out = 1`/`2` ->
    stdout/stderr (the peer case is exactly `{fd, 0, 1}`); an arbitrary
    descriptor by number needs `unsafe` (`FromRawFd`), which the crate
    forbids, so it surfaces as `badarg` (loud, not silent). With self-spawn
    argv routing + the `-user <Mod>` user-process start + the fd-port flush all
    DONE (above), `peer:io_server/0` opens this control port, registers `user`,
    and the `standard_io` round-trip completes.
  - `prim_inet:async_accept/2` for the TCP alternative connection path
    (only `prim_inet:open/{3,4}` stubs exist) -- the `{Port, _}` socket
    connection mode, distinct from `standard_io`.
  - The default-dist `peer:start_link/1` end-to-end (child node spawns,
    connects back via epmd, `nodes()` includes it) requires a full DREAM
    daemon boot with `-sname` -- blocked on `erl_distribution` /
    `net_kernel` boot path in DREAM's OTP-AC runner.
- **`net_kernel:start([Name, shortnames])` fails with `eafnosupport` from the
  deliberate `prim_inet:open/{3,4}` stub** (`dreamvm-bif-inet/src/dispatch.rs:91-103`)
  -- the programmatic dist-start path `inet_tcp_dist:listen -> inet_tcp:listen ->
  inet:open_bind -> prim_inet:open/4`. Blocks `rebar3 shell --sname`, distributed
  eunit/CT, programmatic `net_kernel:start`. DESIGN VERDICT (2026-06-26):
  - NOT critical-path. The v0.6 multi-node Phoenix headline ships via the
    `dream daemon`, which BYPASSES prim_inet entirely (binds its OWN
    `erly_erldist_tokio::DistListener`, withholds `-name`/`-sname`/`-proto_dist`
    so OTP `net_kernel`/`net_sup` never boot, installs a native net_kernel
    surrogate -- `daemon_cmd.rs:2799,3737-3807,5994`). This gap is ONLY the
    BEAM-native programmatic path.
  - Implementing the `prim_inet` socket SURFACE (open+bind+listen+accept+
    controlling_process+send/recv+setopts+getstat+... as real inet PORTS the
    dist controller drives via `erlang:dist_ctrl_*`) is **DECLINED PERMANENTLY**:
    DREAM makes sockets as `Repr::Resource` via native BIFs, NOT the inet port
    driver (`dispatch.rs:51-77`); option (a) re-derives the whole dist stack
    `dreamvm-distribution`/`dreamvm-node` already implement natively. Multi-week,
    single-user.
  - The RIGHT path is to INTERCEPT `net_kernel:start/1,2` (in `dispatch_net_kernel`,
    `interp/lib.rs:2946`) to stand up DREAM's OWN listener the way the daemon does.
    Real cost = factor the daemon dist serve-loop (accept + `DreamNode::poll_all`
    + link/exit/monitor drains, `daemon_cmd.rs:7705-8115`, coupled to `run_node`'s
    `block_on` loop) into an on-demand net-kernel host startable from a LIVE
    scheduler (the `SupervisedNetKernelHost` seam is named at `daemon_cmd.rs:3732`
    but daemon-coupled today). **STAGE-1 SPIKE DONE 2026-06-26: VERDICT =
    CONTAINED, B1 is a v0.6 lane (NOT a rabbit hole).** The feared deep
    scheduler<->tokio rework is UNNEEDED -- the co-drive mechanism already ships:
    the non-daemon drive thread (`drive_scheduler_until_signal` daemon_cmd.rs:6546,
    enter-guarded std::thread :6708) already does `handle.block_on(async{...})` in
    `do_park_for_io` (`dreamvm-sched/run_loop/mod.rs:3177`); the dist legs
    (`poll_all`, `flush_pending_dist_*`) are already standalone fns
    (daemon_cmd.rs:7337-8431); the daemon's serve loop (`run_until_signal`
    daemon_cmd.rs:7180) co-drives reductions + dist SEQUENTIALLY on one thread
    (block_in_place :7282 then awaited dist legs) so R1 is a NON-hazard (no
    concurrent `&mut scheduler`); `SupervisedNetKernelHost` already names the
    connection-control leg as `not_supported` (additive); the no-collide guard
    template exists (`install_native_net_kernel_host` skips when registered
    daemon_cmd.rs:6121). FACTORING PLAN: (1) extract the `run_until_signal` body
    into `serve_dist_step(node, scheduler, ...)`; (2) add `Option<DreamNode>` +
    a single-shot activation channel to the drive thread, on activate build via
    `DreamNode::with_epmd(...).listen(addr)` (port 0 = ephemeral + epmd), and
    `handle.block_on(serve_dist_step(...))` per iter when `Some`; (3) add a
    `net_kernel:start/1,2` arm in `dispatch_net_kernel` (interp/lib.rs:2946,
    intercept at lib.rs:11774) pushing the activation + `{ok,Pid}`. Failing-first:
    eval/escript with NO `-sname` -> `net_kernel:start([n1,shortnames])` then
    `net_adm:ping('peer@host')` vs a real `erl -sname peer` (shape already in the
    `r5b/r6/dist_exit_link` oracle escripts). TWO follow-ons (NOT Stage-1
    blockers): node-identity re-stamp (nonode@nohost -> n1@host; mirror the
    `creation: AtomicU32` swap at `pid_gen.rs:60`) + N>1 reconciliation (the
    pre-existing N=1-dist boundary the daemon already lives with). Gate on the
    literal `net_kernel:start` MFA (the prior too-broad gate regressed daemon
    forward-compat + ct_run); keep `just acceptance` (11/0 multi-node Phoenix) +
    `cbeam_peer.rs` green + the intercept INERT in the daemon.
    **IMPLEMENTATION ATTEMPT 2026-06-26 -- REVERTED, B1 is HARDER than the spike
    said.** Finding (a) -- the `serve_dist_step` extraction -- was a FALSE ALARM,
    now EXONERATED. Its acceptance gate showed `liveview_socket_join_render_and_
    event_diff` "join crashed", and a single A/B (extraction fail vs origin pass)
    looked like a cadence regression -- but the REPEAT-COUNT disproved it:
    code-identical origin (`6bbf4767`, only docs differ) fails liveview 5/5 in the
    SAME conditions where it passed 1/1 earlier in the session. The variable is the
    LOCAL ENVIRONMENT degrading over a long session (leftover daemons + tmpfs
    pressure -- liveview is the heaviest, most resource-sensitive acceptance test),
    NOT the code. METHODOLOGY LESSON: for environment-fragile tests, even
    same-session repeat-counts are unreliable because the ENVIRONMENT ITSELF DRIFTS
    over time -- attribution needs a fresh/CI environment, not just a fresh
    worktree; do NOT revert/blame code on a single A/B of a known-flaky test (a
    teammate correctly challenged the attribution). The extraction was reverted
    (harmless -- low-value seam) and NOT re-landed (not worth it); it is NEITHER
    proven-regressing NOR proven-safe and would need re-validation in a clean
    environment if ever re-derived. See the Test-infrastructure entry on liveview
    acceptance fragility. NOTE: the full debug
    `cargo test --workspace` (incl. cbeam_peer) PASSED -- liveview is
    `--cfg acceptance`-gated, so daemon-loop changes MUST be gated on `just
    acceptance` (isolated; clean orphan epmd/daemons first -- ~45 leaked over a
    long session masked/aggravated this). (b) steps (2)+(3) are a substantial
    TOWER, not contained: the `net_kernel:start` intercept can't return `{ok,Pid}`
    synchronously (it runs in `run_one`; can't block_on/wait -> needs interp
    yield-boundary control-flow plumbing, the `ip`/`fcalls`/`dispatch_module`
    flush at lib.rs:8842 isn't reachable from a value intercept), and node-restamp
    is NOT the AtomicU32 one-liner -- `local_node()` returns `&Atom`, so interior
    mutability ripples an owned-return change across ~10 prod + ~60 test sites
    (incl. hot `bif_node`). NET: B1 is a focused-session item (cadence-safe
    serve-loop refactor + interp yield-boundary + `local_node()` refactor + epmd
    acceptance test), NOT a quick v0.6 lane. Reverted to origin; nothing landed.
    **GATE-BLOCKED LOCALLY 2026-06-26 (proven, not asserted).** B1's serve-loop
    lane changes the drive loop, whose NO-REGRESSION gate is `just acceptance`
    (liveview). That gate is currently UNUSABLE in this dev box: liveview fails
    3/3 (and earlier 5/5) on ORIGIN code with all daemons cleaned -- the local env
    degraded over a multi-hour session to where the heaviest acceptance test fails
    universally regardless of code (see the Test-infrastructure liveview entry).
    So B1's lanes 1+2 (interp yield-boundary + `local_node()`) are gate-independent
    but PREMATURE without lane 3's consumer (net_kernel:start), and lane 3 can't be
    no-regression-validated here. B1 therefore needs a FRESH env (CI / clean
    machine / reboot) where `just acceptance` is reliable -- it is gate-blocked,
    not deferred-by-choice. Status for v0.6: the ONE known OTP-parity item left;
    do it first in a fresh focused session with a working acceptance gate.
    **DESIGN-COMPLETE 2026-06-26 -- both "walls" DISSOLVED; see
    `docs/design/b1-net-kernel-start-on-demand-dist.md` (verified file:line cited,
    ready to execute).** Wall 1 (interp yield-boundary) needs NO new primitive --
    the existing TRAP path (`bif_trap_step` -> `Trapped` -> `resume_completed_traps`,
    lib.rs:~15221) IS the yield-resume mechanism; the intercept returns
    `bif_trap_step(oneshot_future, is_tail)`. Wall 2 (`local_node()` ~70-site
    owned-return ripple) is NOT NEEDED -- the daemon runs production distribution
    with `PidGenerator::node()` permanently `nonode@nohost`; the BIF-observable
    `node()` is the already-runtime-mutable `VmRegistries.live_node` (`seed_live_node`,
    lifecycle.rs:738), and wire identity comes from `LocalNodeIdentity::resolve` at
    the send boundary -- B1 just reuses the daemon's `seed_*` re-stamp. So B1 is
    NOT a tower: a trap-intercept arm (Lane A, gate-independent) + a `None`-guarded
    activation branch in `drive_scheduler_until_signal` + a `serve_dist_step`
    extraction (Lane C). CADENCE is safe BY CONSTRUCTION (the activation branch is
    `None` for non-dist code -> byte-identical drive loop). The ONLY gate dependency
    is Lane C's serve_dist_step EXTRACTION (touches the daemon serve loop) -- and
    the design gives an INLINE-DUPLICATION fallback that makes even Lane C
    gate-independent (DRY cost). So with the duplication variant B1 is fully
    implementable WITHOUT the broken local gate; with the extraction variant it
    wants a clean-box `just acceptance`. Execute per the design.
  - **The `peer:start(#{connection => standard_io})` round-trip (B2 fd-port +
    `-user <Mod>` start + fd-port flush) is DONE (above), independent of this
    `net_kernel:start` gap.** This programmatic-dist gap remains for
    `peer:start_link/1` over the default (TCP) connection.
  (`dreamvm-bif-inet.md`, `dreamvm-cli.md`)
- `meck`, `proper`, `triq` verification once `apply_fun` trap+resume
  + `code:load_binary/3` + `function_exported/3` land.
- `stdlib:zstd` (OTP 28+ NIF-backed compression). No Rust impl in
  DREAM; would undef on any call.
- `kernel:erl_debugger` (OTP 28+ process debugger). Gated on
  `erts_internal:breakpoint/4` BIFs above.
- OTP 27+ native coverage BIFs: `code:coverage_support/0`,
  `code:get_coverage_mode/{0,1}`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:set_coverage_mode/1` -- real
  implementation. Honest stubs are in place (`coverage_support/0`
  returns `false` so `cover.erl` falls back to the form-patch path
  without crashing); native coverage support is the remaining work.
- `OTP_VERSION` file at install root for release tooling (`mix`,
  `kerl`, `mise`, `asdf` read it) -- folded into the CB-4b install layout
  (`docs/design/compat-binary-install-and-arity.md` section 2.2).
### Stdlib coverage gaps (2026-06-12)

First-pass sweep: OTP 29.0.1 exports cross-checked against DREAM's
BIF_REGISTRY + PROCESS_BIF_REGISTRY + ETS_BIF_REGISTRY for all
high-value modules. Only BIF-backed (nif_error stub in OTP source)
functions missing from DREAM are classified v0.6-IN; pure-Erlang
functions auto-load from the OTP code path and are only blocked when
their BIF dependencies are absent. Methodology: live `erl` probe for
export lists; OTP source (`~/github/erlang/otp/`) for BIF-backend
verification; OTP source map `nif_error` lines -> function names.

Two sweeps ran (first-pass high-value modules; second-pass filename/
file/unicode/re/zlib/lower-priority). Most surfaced gaps were fixed in
the v0.6 stdlib batches (git log has the per-function detail). REMAINING
OPEN gaps:

- **`erts_internal:spawn_request/4`** -- PROMOTED: the `erpc:multicall`
  consumer surfaced it (distributed mnesia). The defect is the option-parse gap
  (`{reply, error_only|no}` / `{reply_tag, T}` / `{monitor, [{tag, T}]}`
  ignored), shared by the local and dist spawn_request paths. Tracked under
  `## Distribution` -> "Dist `spawn_request` custom-tag + reply-mode options",
  with the failing-first oracle `tests/mnesia_dist.rs`.
- **`zlib:set_controlling_process/2`** -- needs scheduler pid context
  (BIFs do not receive pid); low priority, deferred until a consumer.
- **`zlib:deflateParams/3` stream continuity** -- OTP's NIF calls the live
  `deflateParams` on the `z_stream` so pre- and post-params chunks form one
  inflatable stream. DREAM resets the encoder, producing independent streams.
  `flate2` with C zlib returns `Z_STREAM_ERROR` from `deflateParams` when
  `next_out` is NULL (post-`compress_vec` state). Fix requires switching to
  `flate2` with the `zlib-rs` feature (its `set_level` works post-flush) or
  adding FFI to provide a temp output buffer before the call.
- **`re` `{offset, N}` option** (latent) -- `run_inner` does not advance
  the scan to N (re-scans from 0); only matters if the `re.beam` `grun2`
  dispatch path is ever activated (DREAM handles `global` natively).
- **`net_kernel:dflag_unicode_io/1`** -- ERLY-OWNED (route to
  `erly-net-kernel-tokio` if a distribution consumer surfaces it).

Modules confirmed gap-free / pure-Erlang-auto-load: `math`, `lists`,
`maps` (HO paths deferred separately), `calendar`, `proplists`, `dict`,
`sets`, `ordsets`, `gb_trees`, `gb_sets`, `queue`, `io_lib`, `filename`,
`string` (unicode API), `sasl`/`release_handler`, `observer`
(`observer_backend` headless data path), `runtime_tools` (`dbg`,
`scheduler`, `msacc`, `system_information`).
(`mnesia`/`inet_db`/`dets`/`logger`/`file`/`re`/
`zlib`/`unicode`/`net_kernel` swept this campaign; `dialyzer`/`typer` drop-in
verified.)
(`zip`/`erl_tar` confirmed clean; `zlib` full BIF surface re-swept -- 2
divergences fixed: `inflateEnd` data_error on incomplete stream, `deflateEnd`
data_error on buffered input; `safeInflate` need_dictionary now returns value
not exception per OTP contract.)

### stdlib runtime_tools / observer / sasl sweep (2026-06-21)

Per-BIF differential sweep of the previously NOT-YET-SWEPT surfaces vs
OTP 29.0.1. Differential test: `dream_stdlib_runtime_tools_diff`
(6 test functions, all green).

Findings:

- **`observer_backend:sys_info/0`** -- CLEAN. 39-key proplist matches OTP.
- **`observer_backend:get_table_list/2`, `vsn/0`, `get_port_list/0`,
  `get_socket_list/0`** -- CLEAN. Byte-identical to OTP.
- **`observer_backend:socket_info/0`** -- NOT a divergence. Calls
  `socket:info()` which requires the `prim_socket` NIF (esock). Both
  DREAM and an esock-disabled OTP crash on `maps:take(counters, ...)` --
  OTP-faithful. Excluded from test.
- **`dbg` lifecycle** (start/tracer/p/tp/tpl/ltp/ln/ctp/ctpl/stop) --
  CLEAN.
- **`scheduler:sample/0`, `sample_all/0`, `utilization/1,2`,
  `get_sample/0`** -- CLEAN. Shape matches OTP (values vary).
- **`msacc:available/0`** -- `false` in DREAM (no NIF) vs `true` in
  OTP. Expected. `start/stop/reset` shape (boolean) matches OTP.
- **`release_handler:which_releases/0,1`** -- CLEAN after sasl start.
- **`system_information:sanity_check/0`** -- CLEAN.
- **`system_information:load_report/2` (pre-built data)** -- CLEAN.
  The zero-arg form deferred (see below).

Deferred:
- **(v0.7 perf -- dispatch cliff) `system_information:load_report/0`** -- crashes DREAM's boot-driver
  watchdog. Root cause: `erl_parse:parse_term/1` on the ~158K-token
  `system_information` dump takes ~14s in DREAM vs ~34ms in OTP (400x
  slower). Manifestation of the known Gate-2 dispatch perf wall
  (`erl_scan`/`erl_parse` hot path). The gen_server path works (tested
  via `load_report/2` with pre-built term). Fix tracks the Gate-2
  dispatch lever.

### Headless observability data backends: observer_backend / etop / os_mon (2026-06-21)

Deep differential sweep of the observer/etop/os_mon DATA collection
paths vs OTP 29.0.1. Differential test: `dream_observer_backend_osmon_diff`
(3 test functions, all green).

Surfaces swept:
- **`observer_backend:procs_info/1`** -- CLEAN. Chunk-delivery protocol
  correct; reassembled list non-empty.
- **`observer_backend:etop_collect/1`** -- CLEAN. `#etop_info` record
  (9-element tuple, tag + 8 fields) and `#etop_proc_info` (8-element
  tuple) match OTP exactly on arity, field types, and memi key set
  (`total`/`processes`/`ets`/`atom`/`code`/`binary`).
- **`observer_backend:fetch_stats/2`** -- CLEAN. Periodic stats loop
  delivers `{stats, 1, SchedWallTime, {{input,In},{output,Out}}, MemList}`
  matching OTP message shape.
- **`os_mon` application** -- CLEAN. `application:ensure_all_started(os_mon)`
  starts cleanly (DREAM's `os_mon:init/1` intercept returns an empty
  child list so the supervisor boots with no C-port children);
  `application:stop(os_mon)` stops cleanly.
- **`memsup:get_memory_data/0`** (with os_mon running) -- KNOWN
  DOCUMENTED DEVIATION. OTP returns `{Total, Alloc, {WorstPid, Bytes}}`
  from a live process scan; DREAM returns `{Total, Alloc, undefined}`
  (system-only shape). The triple arity + Total/Alloc plausibility are
  asserted; Worst is not compared. Tracked in backlog
  (`## Known deviations` section of `docs/crates/dreamvm-bif-os-mon.md`).
- **`memsup:get_system_memory_data/0`** -- CLEAN. All required keys
  present (`total_memory`, `free_memory`, `system_total_memory`, plus
  `available_memory`, `buffered_memory`, `cached_memory`, `total_swap`,
  `free_swap`); `system_total_memory == total_memory` on Linux.
- **`memsup:get_os_wordsize/0`** -- CLEAN. Returns 64 on x86_64.
- **`memsup:get_check_interval/0`, `get_sysmem_high_watermark/0`,
  `get_procmem_high_watermark/0`, `get_helper_timeout/0`** -- CLEAN.
  All return OTP default-config integers.
- **`disksup:get_disk_data/0`** -- CLEAN. Non-empty list of
  `{Id::string(), KiBTotal, Capacity%}` with root mount `"/"` present.
- **`disksup:get_disk_info/0`** -- CLEAN. Non-empty list of
  `{Id, KiBTotal, KiBAvailable, Capacity%}` with `KiBAvailable <= KiBTotal`.
- **`disksup:get_disk_info/1`** (single path) -- CLEAN. Returns a
  single-entry list for a valid path.
- **`disksup:get_check_interval/0`, `get_almost_full_threshold/0`** --
  CLEAN. Return `1_800_000` and `80` respectively.
- **`cpu_sup:avg1/0`, `avg5/0`, `avg15/0`, `nprocs/0`** -- CLEAN.
  Non-negative integers (sunify-scaled for avgs; total-process-count
  for nprocs).
- **`cpu_sup:util/0`** -- CLEAN. Returns a float in `0.0..100.0`.
- **`cpu_sup:util/1` with `[]`** -- CLEAN. Returns `{all, Busy::float(),
  NonBusy::float(), []}` with `Busy + NonBusy ~= 100.0`.
- **`cpu_sup:util/1` with `[detailed]`** -- CLEAN. Returns
  `{[CPUIDs], [{State::atom(), Pct::float()}], [{State::atom(), Pct::float()}], []}`.
  CPU IDs list is NOT the atom `all`; it is the list of integer CPU
  indices (verified against OTP source and live oracle).
- **`cpu_sup:util/1` with `[per_cpu]`** -- CLEAN. Returns
  `[{CPUId::int(), Busy::float(), NonBusy::float(), []}]`.
- **`etop:start/1` text report** (sort=memory, sort=reductions) -- CLEAN.
  Column header line contains `Pid`, `Reds`, `Memory`, `MsgQ`, `Current`;
  separator and report-header lines match OTP format. Sort ordering
  confirmed correct (highest-memory / most-reductions process at top).
- **`os:version/0`** -- CLEAN. Returns `{Major, Minor, Release}` (3-tuple of
  non-negative integers); on Linux parses `/proc/sys/kernel/osrelease` via the
  OTP `get_number` algorithm (three successive splits on `.`, stop at first
  non-digit). Verified against OTP 29.0.1 (returns `{7,0,12}` on this host).
  BIF-table dispatch tests added to `dreamvm-bif-erlang/tests/os_cmd_type_getpid.rs`
  (`version_0_is_a_non_negative_integer_triple`,
  `version_0_matches_proc_osrelease_parse_on_linux`).
- **`os:perf_counter/{0,1}`** -- CLEAN. `/0` returns a positive monotonically
  increasing integer in native units (nanoseconds, 1e9 Hz on 64-bit Linux);
  `/1` converts to the given time unit via the same `convert_time` path as
  `erlang:convert_time_unit/3`, unknown units raise `badarg`. Verified
  against OTP 29.0.1. BIF-table dispatch tests added
  (`perf_counter_0_is_a_positive_integer`,
  `perf_counter_0_is_monotonically_non_decreasing`,
  `perf_counter_1_millisecond_is_a_non_negative_integer`,
  `perf_counter_1_second_is_a_non_negative_integer`,
  `perf_counter_1_unknown_unit_is_badarg`,
  `perf_counter_1_millisecond_is_consistent_with_perf_counter_0`).

### Observability empirical sweep: recon / statistics / system_info allocators (2026-06-22)

Empirical differential loop: real recon 2.5.x + escript probe on DREAM vs
OTP 29.0.1. All recon data surfaces clean (proc_count, proc_window,
proc_info, bin_leak, get_state, node_stats, node_stats_print). One fix
landed (statistics run_queue, see below). Three allocator-info shapes
remain divergent.

**FIXED (committed):**
- **`erlang:statistics(run_queue)` returned total process count** -- was
  returning `process_table.len()` (e.g., 32) instead of the number of
  processes WAITING in the scheduler run queue (correct: 0 on idle single-
  scheduler). Caused `recon:node_stats` to print `{run_queue, 32}` and
  `run_queue_lengths` to display as the charlist `" "` (ASCII 32 = space).
  Same bug affected `run_queue_lengths`, `run_queue_lengths_all`,
  `total_run_queue_lengths`, `total_run_queue_lengths_all`, `run_queues`.
  Fix: return 0 for the full run-queue key family (correct for
  single-scheduler DREAM where the executing process is running, not
  waiting). Oracle: `dreamvm-sched/tests/run_queue_oracle.rs` +
  `run_queue_probe.beam` fixture.

**OPEN:**
- **`erlang:system_info({allocator, sys_alloc})` returns `false`** -- OTP
  returns a 3-element proplist: `[{versions, [Vsn]}, {options, [Opts]},
  {mbcs, [...]}, ...]`. DREAM returns `false` (unrecognised tuple key).
  `recon_alloc:memory/1` and `recon_alloc:fragmentation/1` both call
  `system_info({allocator, X})` for each allocator in
  `alloc_util_allocators`; DREAM crashes them with `{badmatch, false}`.
  Root: `{allocator, Name}` tuple key is not dispatched in
  `dreamvm-interp/src/dispatch/runtime_statistics.rs`
  `system_info_value`. Needs shape research against OTP
  `erts/emulator/beam/erl_bif_info.c` (`am_allocator` arm) -- the
  response is a complex per-allocator stats proplist; stub `sys_alloc`
  and the other `alloc_util_allocators` list with plausible-shape empty
  blocks first, real values follow.
- **`erlang:system_info({allocator, mseg_alloc})` returns `false`** --
  same root cause as `sys_alloc`; OTP returns a different shape (mmap
  segment allocator stats). Same fix track.
- **`erlang:system_info({allocator, erts_mmap})` raises `badarg`** -- OTP
  returns `[{supercarrier, [{...}]}, {default, [{...}]}]` (2-element
  proplist). DREAM raises `badarg` instead of `false`, suggesting
  `erts_mmap` hits a different dispatch branch. Same root/fix track.

  Priority: medium. Unblocks `recon_alloc` for any production memory
  diagnosis. The BIF caller surface is `dreamvm-bif-erlang`
  `system_info_1`; the tuple dispatch lives in
  `dreamvm-interp/src/dispatch/runtime_statistics.rs`.
- **`erlang:system_info(procs)` raises `badarg`** -- OTP returns a UTF-8
  binary dump of all process state (the `am_procs` arm in
  `erl_bif_info.c`). DREAM hits an unhandled arm and raises `badarg`.
  Caller: diagnostic / observer tooling only; no application code uses
  this directly. Fix: add `"procs"` arm in
  `dreamvm-interp/src/dispatch/runtime_system_info.rs` that walks the
  process table and formats a BEAM-compatible proc dump binary. Priority:
  low; negligible user impact.
- **`erlang:system_info(check_io)` returns `[]`** -- OTP returns a list
  of poll-set proplists (one per poll thread, with keys `name`, `primary`,
  `kernel_poll`, `memory_size`, `total_poll_set_size`, `lazy_updates`,
  `pending_updates`, `batch_updates`, `concurrent_updates`, `fallback`,
  `max_fds`, `active_fds`, `poll_threads`). DREAM returns `[]` (the
  arm exists but emits an empty list). DREAM uses tokio I/O, not ERTS
  poll sets; the arm should return a single stub proplist that has the
  correct shape with zeroed counters so recon / observer do not crash on
  it. Priority: low; observer / recon shape-compat only.

  (Both `procs` and `check_io` found in Round 5 Ecto/data-stack loop
  2026-06-22.)

### Stdlib data-structure differential sweep (2026-06-14)

Empirical differential sweep of the collection/data-structure surface
against OTP 29.0.1 through the FULL dispatch path (real `.beam` compiled
by OTP `erlc`, run via `dreamvm-cli run --pa <stdlib>/ebin`, output
diffed against `erl -noshell`). Exercised: `lists` (foldl/foldr/
mapfoldl/keyfind/keystore/keytake/keysort/usort/uniq/flatten/zip/zip3/
unzip/splitwith/partition/split/sublist/search/enumerate/join/merge/
merge3/umerge/subtract/seq + the key* family + mixed-type term-ordering
sort), `maps` (fold/map/filter/filtermap/foreach/merge_with/intersect/
intersect_with/groups_from_list 2+3/from_keys/update_with/take/with/
without/iterator+next/badkey classes/from_list-dedup/merge-right-wins),
`sets`/`ordsets`/`orddict`/`dict`/`gb_trees`/`gb_sets`/`queue`/
`proplists`/`array`/`calendar` core + edge ops, `string` (lexemes/split/
trim/pad/uppercase/lowercase/casefold/to_graphemes/length/slice/find/
replace/titlecase/equal-ci/take + nth_lexeme/concat/chr/str), `binary`
(split/replace/matches/match/copy/part/encode_hex 2-arity/decode_hex/
first/last/at/bin_to_list/longest_common_prefix/trim_all).

- **`+pc unicode` runtime flag** -- the `~p` printable-list heuristic
  splits latin1-vs-unicode predicates correctly (default `latin1` per
  OTP's `printable_range`); a runtime `+pc unicode` flag to widen the
  predicate is the remaining follow-up. **Erly-first blocker:** wiring
  the flag through DREAM's `io_format` needs `erly-io-lib` to first
  expose a printable-range-aware format entry point (a
  `format_with_printable_range` + `PrintableRange` surface). An earlier
  DREAM-side attempt referenced that erly API before it existed and was
  dropped; do the erly side first, then DREAM consumes it (erly-first
  per `docs/stewardship/erly-boundary.md`).
- **`~ts`/`~tp` non-ASCII output residuals (the `-noshell` standard_io
  latin1 down-code SHIPPED).** Under `-noshell`/non-tty piped output DREAM
  now down-codes `io:format("~ts",...)` to latin1 byte-for-byte like C BEAM:
  the root cause was `dream erl` hardcoding `args.shell = true`, which made
  OTP `user_sup` start the interactive UTF-8 `user_drv` instead of the dumb
  latin1 `user`. Fixed by computing `shell` from the flags
  (`erl_shim_wants_shell`) so `-noshell` routes to the dumb `dreamvm_user_io`
  server, which now down-codes per OTP `prim_tty:char_to_latin1/2`
  (threshold `>= 512` -> `\x{HEX}` escape, else low-byte truncate; 233->`e9`,
  300->`2c`, 8364->`\x{20AC}`). Differential-pinned (`dream_noshell_encoding_diff`).
  The same latin1 down-code now also covers `io:put_chars/2` and the Elixir
  `IO.puts`/`IO.write` paths: explicit-device `io:put_chars(standard_io,...)`
  previously short-circuited straight to host stdout as raw UTF-8 (the
  `io:format("~ts",...)` GL path already down-coded). Fixed by routing the
  `standard_io` / `standard_error` device atoms through their io_server (OTP
  `io:request/3` `standard_io -> group_leader()` / `whereis/1`), with the
  headless `dreamvm_user_io` server writing its host output via private
  `dreamvm_host_stdout`/`_stderr` sentinels to avoid the resolution self-loop.
  Differential-pinned (`dream_elixir_io_latin1_diff`). The `-noshell` escript
  path is also fixed (routes to headless latin1 `dreamvm_user_io`, not
  `user_drv`); `io:put_chars/3` export-surface divergence resolved (BIF
  removed; both differential-pinned in `dream_noshell_encoding_diff`).
  Remaining residual: the `+pc unicode` `~p` printable-range (erly-first,
  `erly-io-lib`). For a real interactive tty both VMs use prim_tty/utf8 and
  already MATCH -- the residual is non-ASCII piped/escript output only.
- **NOTE (dreamvm-cli, NOT this crate):** `dreamvm-cli run` does not
  auto-discover the OTP stdlib `ebin` on the default code path, so a
  module calling a pure-Erlang stdlib fn (e.g. `lists:map/2`,
  `lists:foldl/3` -- which are NOT native HO BIFs; the native HO set is
  only sort/2,usort/2,merge/3,umerge/3,filtermap/2,zipwith/3,zipwith3/4)
  returns `undef` unless `--pa <stdlib>/ebin` is supplied. The daemon /
  `erl` / acceptance paths resolve it; only the bare `run` convenience
  default is affected. Low priority CLI default-codepath polish.

- `rand:` native module (`dreamvm-bif-erlang::rand_mod`) residual surface.
  The core seeded-reproducibility spine is OTP-faithful (verified vs pinned
  OTP 29.0.1): `exsss`/`exrop`/`exsp` `uniform/0,1` + `uniform_s/1,2` (incl.
  the `?uniform_range` integer path and the `uniform_range/4` multi-word
  bignum path for `N > 2^58`), `normal/0,2,3`, the `[S0|S1]` improper-list
  state shape, and `export_seed/0` round-trip all byte-match C BEAM. Residual
  gaps, none blocking the named reproducibility bar:
  - **Handler-map closures + `max` key:** DREAM's handler map omits the
    `next`/`uniform`/`uniform_n`/`jump` fun values (cannot build callable
    funs from the BIF surface) and adds a `max` key to the 58-bit algs that
    OTP only carries on legacy `max`-based ones. Data fields match; the
    closures are unrepresentable until the BIF surface can mint fun values.

## Network / TLS

- **`socket`/`prim_socket` NIF module genuinely absent (scoped gap, 2026-06-20).**
  OTP's modern `socket:*` API (and `gen_tcp` with `{inet_backend, socket}`'s
  underlying NIF) is backed by the ~30k-line `socket_nif.c` -- distinct
  multi-crate infra, out of v0.6 scope (same boundary as the `prim_inet:open`
  port-driver stub). DREAM loads the real `socket.beam`/`prim_socket.beam`
  bytecode whose `nif_*` bodies hit `nif_error(notsup)`, so `socket:*` now
  degrades EXACTLY like an esock-disabled OTP build (a first-class OTP mode):
  `socket:open(inet,stream,tcp)` -> `{error,{invalid,{protocol,tcp}}}`,
  `which_sockets` -> `[]`, `info` -> `{error,{load,not_supported}}`,
  `supports`/`is_supported` -> notsup -- NEVER a silent wrong answer. The fix
  was running `prim_socket`/`prim_net` `on_load` at boot (the `erl_init`
  static-NIF analogue, in `dreamvm_boot_driver`) so the persistent_term tables
  populate. **`gen_tcp`/`gen_udp` with `{inet_backend, socket}` already works**
  (DREAM's gen_tcp BIFs shadow the module, so the backend option is a no-op).
  Promote a real `socket_nif` host only if a consumer needs the `socket:*` API
  directly (gated `dream_socket_module_diff.rs`).

- **ssh DREAM-client <-> FOREIGN (OTP/OpenSSH) daemon under load: the escalated
  reader-starvation cliff.** The handshake itself works (DREAM's client completes
  the full PQ-hybrid kex `mlkem768x25519-sha256` against a foreign OTP daemon,
  exec round-trip echoes); the SOLE residual is the escalated single-scheduler
  reader-starvation / dispatch-cliff -- an idle stall to `{error,timeout}` and,
  only under heavy long-lived-daemon contention, an occasional strict-kex
  send/recv sequence desync that is the same delivery-timing race (a buffered
  read straddling the active-once re-arm), not a framing/crypto fault. Tracked
  with the escalated Gate-2 dispatch-cliff item; do NOT re-open as a
  crypto/negotiation bug (`dream_ssh_client_handshakes_against_otp_daemon` stays
  `#[ignore]`d on it). NOTE: the active-mode reader-waker seam itself is wired
  and verified -- the TLS reader (`dreamvm-bif-ssl::spawn_tls_socket_reader`)
  pokes the same per-VM `SocketDeliveryWaker` the gen_tcp reader does, and an
  idle-parked `{active, once}` owner is woken promptly under the real
  `Scheduler::run_entry` loop (regression
  `crates/dreamvm/tests/tcp_active_idle_park_liveness.rs`, OTP 29.0.1
  differential `{delivered, ~800}`). So the residual ssh stall is the
  single-scheduler dispatch-cliff above, NOT a missing active-mode delivery wake.
- **Ranch echo round-trip probe** -- static investigation complete;
  B1 (prim_tty kernel supervisor) and B2 (file_server_2) are the
  ordered blockers. Once both land, un-ignore the ranch probe and
  confirm no additional BIF gaps. See
  `docs/process/ranch-verify-investigation.md`.
- TLS session resumption (correctness-acceptable today; perf
  CONTINGENT).
- SNI server-side `{sni_fun, F}` callback -- rejected at `ssl:listen`
  time with honest error; full crossing of the tokio/rustls boundary
  into an Erlang fun deferred.
- OCSP stapling -- knob landed (warns + proceeds); rustls
  integration deferred. See Security primitives section.

## File I/O

> The `NodeSubstrate`-over-`ProcessTable` seam (ADR 0015,
> `docs/design/node-substrate-over-process-table.md`) is built and the
> file *surface* is OTP-faithful and closed. The remaining structural
> gate -- booting `file_server_2` *through the kernel supervisor* -- is
> tracked under Application / OTP (Chain A remainder).

- Async file I/O off scheduler thread (currently blocks). Trigger:
  profiler shows file I/O blocking a scheduler thread. (Long-running I/O
  *inside* the host task offloads to the tokio blocking pool via
  `BifReturn::Trap`, as the current streaming `prim_file` ops already do.)

## Code loading

- `.boot` `$ROOT` / `$<Var>` placeholder resolution. ERLY-OWNED on
  the `erly-boot-script` side; DREAM consumes.
- Cover-compiled module support.
- Boot-preloaded protocol modules are not tracked in the code-server
  registry, so `code:is_loaded/1` reports `false` and `code:delete/1`
  is a no-op for them -- which breaks reconsolidation. `Inspect` and
  `Enumerable` are loaded during DREAM's boot (used while starting
  Elixir) into a not-registered resident slot. When Elixir's
  `Mix.Compilers.Protocol` writes the consolidated beam and calls its
  `reload/1` (= `:code.purge/1` + `:code.delete/1`) before re-querying
  the protocol, DREAM's `delete` returns `false` (no registry entry),
  the stale pre-consolidation copy stays resident, and
  `Protocol.consolidated?(Inspect)` reads `false` where OTP reads
  `true`. INVISIBLE to dispatch -- `inspect` output is byte-identical
  to OTP (the protocol corpus + `dream_elixir_stdlib_diff` confirm);
  only the consolidation-metadata query diverges. The lib-dir half of
  the consolidation divergence is FIXED (`resolve_dream_root` now
  honours `$DREAM_OTP_ROOT`, so `code:lib_dir/0` is correct and
  project-local + post-boot stdlib protocols consolidate); this entry
  is the remaining boot-module registry gap. Repro (mix project,
  DREAM vs `mise exec elixir`, after `mix compile`):
  `:code.is_loaded(Inspect)` -> DREAM `false`, OTP
  `{file, ".../consolidated/Elixir.Inspect.beam"}`;
  `:code.delete(Inspect)` -> DREAM `false`, OTP `true`;
  `Protocol.consolidated?(Inspect)` -> DREAM `false`, OTP `true`.
  Fix: register the boot-preloaded module set in the code-server
  registry (`curr` slot with the loaded-from path) at boot so
  `is_loaded` / `delete` / reload-on-consolidation behave like OTP.
  Pinned at the lib-dir level by
  `dream_protocol_consolidation_matches_otp` (`dreamvm-cli`), which
  asserts the FIXED contract and deliberately omits the two
  boot-preloaded protocols.

## Application / OTP

- **Chain A remainder (#36) -- `file_server_2` native host as the sole
  front door.** The host SEAM (ADR 0015), the *install* seam, the
  *daemon boot wiring*, AND the `{open, ...}` streaming-device drive all
  landed: `dreamvm_host_runtime::install_file_server_2` boots the file
  host into a live `Scheduler` and installs a `FileDeviceDriver` that
  gives each `file_io_server` device pid a `ProcessTable` mailbox slot
  and routes its `io_request` / `file_request`s through
  `FileHost::handle_device_event` (proven end-to-end on the native host
  by `crates/dreamvm-host-runtime/tests/file_open_device_read_line.rs`:
  `{open}` -> device pid -> `get_line` x2 -> `close`). The kernel-boot
  path serving `file:path_consult/2` -> `file_server_2` -> the
  `file_io_server` device is green (`net_adm_host_file_probe`,
  `file_io_server_probe`). The remaining work:
  1. **erly device `get_until` (the `path_consult` / `consult` /
     `dets` blocker on the NATIVE host).** The erly `file_io_server`
     device (`erly-file-host-core::device`) serves `get_line` /
     `get_chars` / `put_chars` / `setopts` / `getopts` / `position` /
     `close`, but NOT the `{get_until, Enc, Prompt, Mod, Fun, Args}`
     io_request that `io:read/2,3` (and thus `file:path_consult/2`,
     `file:consult/1`, `dets`) drives. Until the erly device gains
     `get_until` (route to the erly agent-pool, NOT a fork; the
     tokenizer-apply shape is `file_io_server.erl` `get_chars/8` ->
     `get_until` `io_lib:Fun`), `net_adm:host_file/0` / `path_consult`
     work ONLY via the kernel-boot OTP `file_io_server` (which the
     probes use), never via the bare-VM native host. The native host's
     `file:open/2` -> `file:read/2` / `file:read_line/1` /
     `io:get_line/2` path already works (the get_line/get_chars surface).
  2. **The native host as the sole front door** -- retire OTP's
     `file_server` boot child + the interp's `dispatch_file_bif`
     intercept together. A deliberate sequenced swap (the daemon install
     is a no-collide guard today: it installs the native host ONLY when
     `file_server_2` is unbound, i.e. the bare-VM path; when `kernel`
     boots, OTP's `kernel_sup` `{file_server, start_link, []}` is the
     front door and a double-register would regress boot). Parked until
     the native device reaches full `file_io_server` parity (chunk 1).
  - NOTE: `file:get_cwd/0`, `file:read_file/1`, etc. are intercepted
    natively by `dispatch_file_bif` and never reach `file_server_2`, so
    the xmerl autoload smoke (`xmerl_scan` -> `file:get_cwd/0`) already
    passes WITHOUT the host (its stale `#[ignore]` was removed).
- **`global:trans`-serialised concurrent multi-app takeover races.** The
  deeper rolling upgrade across 3 nodes + net partition + heal needs
  cluster-wide `global:trans` serialisation. A future `global`-host (C10)
  conformance item, NOT a NodeSubstrate seam-capability gap (§3.3's
  no-new-capability claim holds; the R-series positional handoff is
  correct for the single-distributed-app scope). See
  `docs/design/release-handling-and-dist-applications.md`.
- **`code_change/3`** callback invocation in hot reload.
- **`sys` module surface** -- verified loadable; pure-Erlang routes
  through gen_server system-message dispatch. Watch for
  `format_status/2` callback edge cases.
- **`ERL_DIST_PORT` inbound EPMD bypass** (skip EPMD registration
  entirely per OTP 23+ `-start_epmd false`; the outbound bypass
  works). Promote when a consumer needs zero-EPMD operation.
- **`Config.Provider` runtime injection -- DONE (KA-5).** The runtime
  `application:set_env/3`-after-boot path works on the launcher routes
  (`dream elixir`/`dream iex`/`dream mix`): a `Config.Reader.read!` of a
  `config/runtime.exs` merged into application env via the real
  `application_controller` reads back identically to OTP-29
  (`Application.get_env` round-trip diffed green). KA-5 also closed the
  scripted-`erl` asymmetry: `dream erl -noshell -eval/-run/-s` now injects
  `-boot no_dot_erlang` like the basename-`erl` shim, so the real AC boots
  on every scripted Erlang path too (`dream_ka5_real_ac_boot_diff`).
  Booting a full embedded `mix release` via `dream daemon --boot
  <release>/start.boot` is now ALSO done (`dream_mix_release_embedded_boot`,
  differential vs OTP-29): the four gaps that blocked it are closed --
  (1) `{path,Dirs}` `$RELEASE_LIB` boot-var expansion (`--boot-var` /
  `-boot_var Var Dir` threaded into `BootExecutor`); (2)
  `erl_prim_loader:get_cwd/0` intercepted to `prim_file:get_cwd/0` (the
  embedded `code_server:init/3 -> absname` path needs it); (3) the boot
  driver now DISCARDS `{apply,...}` return values per OTP
  `init.erl::eval_script` (was crashing on `start_boot`'s benign
  `{already_started,compiler}`); (4) `sys.config`/`.app` env spliced into
  `ac_tab` from within the boot script right after
  `kernelProcess(application_controller)`, so `Config.Provider:boot/0`
  reads the `elixir` `config_provider_init` map and applies
  `config/runtime.exs`. End-to-end: deps reach `started`, runtime config
  applies (`Application.get_env` = the runtime value), a released module
  fn is callable, the node shuts down clean -- byte-identical to OTP.

## pg (Phoenix.PubSub / Phoenix.Tracker substrate)

- pg interpreter wiring: `Signal::Down` -> caller-pid sentinel
  cleanup pending scheduler context slot.
- pg dist-acceptor-wire oracle.
- **`Phoenix.Tracker.Shard` noproc race in 3-daemon cluster**
  (#tr-1 / #tr-2). Revised diagnosis: a Tracker.Shard
  crash-and-restart cycle triggered by cross-node pg/Tracker
  heartbeat traffic arriving right after dist connections establish.
  Existing retry loop in `cluster.rs` is a workaround. Next step:
  `DREAMVM_TRACE_EXIT_TO=Elixir.Phoenix.Tracker.Shard` in a 3-daemon
  run to confirm and identify the crash reason. Investigation notes
  in `docs/process/tracker-noproc-investigation.md`.

## Compat-binary tree

> **DECIDED -- see `docs/design/compat-binary-tree.md`.** That design
> inventories the full OTP binary surface, audits DREAM's current state
> against the real `dreamvm-cli` code, decides the architecture for each
> binary (native multi-call `dream` + basename symlinks / ERLY-OWNED host
> / OTP-`.beam`-consumed launcher), and sequences chunks CB-0..CB-11.

Remaining chunk sequence (priority by tooling unblock; full DoD in the
design). The launcher seams for `erlc` / `escript` / `elixir`/`iex` /
`dialyzer`/`typer` / `ct_run` and the embedded EPMD (CB-5) are in place;
the open work is the boot/dispatch perf wall and the P1/P2 ops chunks:

- **The dispatch-loop perf wall (shared by the whole compat-tool tier).**
  rebar3, Elixir/iex, and typer/dialyzer all boot through the same
  interpreter dispatch path. RE-MEASURED 2026-06-15 (current main,
  flip-ON; see `docs/process/devtool-usability-2026-06-15.md`): the
  earlier cliff is GONE for the usability floor -- `rebar3 version`
  ~0.80s (was ~12s; the O(1) cross-module-call cache + cons-spine
  borrow-walk + read-only-operand borrow reader landed it), and Elixir
  `-e` boots in ~0.72s at ~436 MB with NO OOM (the "OOM under a 3 GB cap"
  was a stale ulimit, not a memory bug). What remains is the Gate-2
  *ratio* (~4.4-6.4x slower wall than C BEAM, ~2.6-5x RSS) -- deferred
  polish, not a usability blocker. Remaining
  lever: the dispatch `match` tax + the genuine move/store/construct clones
  (`op_move`, `put_list`, `put_tuple`); fib(35) DREAM ~2.9s / C BEAM 0.15s.
  Hot workload is `erl_scan`/`erl_parse` during `.app` parsing (687 KB
  `erl_parse.beam`). This is the Gate-2 dispatch lever (see the
  v0.6-CONTINGENT dispatch entries); closing it un-ignores
  `dream_elixir_io_puts_matches_system` and unblocks `iex -S mix` /
  `mix test` / `mix release`. Detail in
  `docs/process/rebar3-empirical-investigation.md`.
- **P1 dist/ops:** CB-4 install layout + `which erl` + basename dispatch
  + erlexec-arity table (**spec'd -- see
  `docs/design/compat-binary-install-and-arity.md`**: the per-flag arity
  table from `erlexec.c` that fixes the `-env FOO -noshell` divergence via
  a positional value-grouping scan; the `$ROOT`-shaped install +
  `which erl` -> `dream` symlink decision; the busybox basename dispatch +
  asdf/mise plugin (kerl out); chunks CB-4a arity table -> CB-4b install
  layout -> CB-4c symlink wiring, CB-4d `erts-<vsn>` shim CONTINGENT) ->
  CB-6 `erl_call` subcommand (over `erly-rpc-tokio`).
- **P2 contingent / own sub-design:** CB-7 `heart` native helper, CB-8
  `run_erl`/`to_erl` (both CONTINGENT), CB-9 `dialyzer`/`typer` residual
  (own sub-design `docs/design/dialyzer-typer-compat.md`: the launcher +
  DT-1..DT-5 drop-in are verified; DT-6 full-PLT *perf* stays deferred --
  the erts build is ~525x C BEAM on the interpreter, cost not capability),
  CB-10 `ct_run` (own sub-design `docs/design/ct-run-compat.md`: launcher
  reuses the multi-`-s` seam with the `ct_run.c` `-config`->`-ct_config`
  rename pass, no `-boot`; the DT-CT-1 launcher is in place, the remaining
  gate is B-CT-IOFMT in §10 -> then DT-CT-2 MVP differential vs prebuilt
  suite -> DT-CT-3 log/HTML sanity -> DT-CT-4 runtime suite compile
  (shares the `compile:file` source prereq with typer DT-5 / dialyzer
  DT-2) -> DT-CT-5 realistic single-node suite; DT-CT-6 distributed CT /
  hooks / cover deferred), CB-11 asdf/mise plugin. `gleam` is external
  (DREAM provides the targets; smoke after the launcher seams).

Items the design deliberately does NOT own (kept here):

- **VM flag wiring from `vm.args`**: `+Bd`/`+Bi`/`+Bc` (break mode),
  `+W`, `+K`, `+M*`. Accepted, logged, explicitly not wired: break
  mode (Ctrl-C handler shape fixed at v0.5; wiring requires SIGINT
  handler install at daemon startup) and driver warning mode (`+W`; port
  layer not wired to a warning-level knob).
- **`.erlang` startup file** (#101) -- the `.boot`-script path works
  (script ends with `{apply,{c,erlangrc,[]}}`); the lazy-load path
  (no `--boot`) is blocked on Chain C eager-stdlib: stdlib not preloaded,
  so `c:erlangrc/0` would `{error,nofile}` from `code:ensure_loaded(c)`.
  OTP source: `lib/stdlib/src/c.erl::erlangrc/0,1`. (`read_erlang_startup_file`
  stub at `daemon_cmd.rs:2620`.)
- **`rex` gen_server auto-start** on distributed node boot (prerequisite
  for `rpc:call` via the legacy `rex` path; `erl_call -a`/CB-6 does not
  strictly need it).

## Observability / introspection (BEAM-shaped only)

> **The BEAM observability surface is DECIDED -- see ADR 0016 +
> `docs/design/beam-observability-surface.md`.** That design consolidates
> the scattered `erlang:trace/3`, `trace_pattern`, `system_monitor`,
> `seq_trace`, `system_profile`, cross-process `process_info`,
> `statistics`/`scheduler_wall_time`, `:dbg`/`:recon`/`observer_cli`/
> `etop`/`:tprof`, and tool-attach entries into one IN/CONTINGENT/OUT
> boundary + the O-roadmap + the trace differential-oracle strategy.
> The entries that remain below are *adjacent* surfaces the design
> deliberately does NOT own (Rust-side logging, DREAM-internal dispatch
> tracing, crash stacktraces, the io_server / SASL / logger kernel-boot
> stack).

- **Statistics key-parity context (subsumed by ADR 0016).** Per-key
  detail + OTP 29.0.1 citations in
  `docs/process/key-parity-sweep-2026-06-12.md`. The fix-now keys
  (`statistics(garbage_collection|io)`) and the DEFER-to-multi-scheduler
  keys (`run_queue_lengths`/`active_tasks_all`/`microstate_accounting`)
  are classified in the observability design section 4. Architectural
  non-fixes documented there too: `time_warp_mode`/`time_offset` (no
  multi_time_warp). `kernel_poll` was NOT an architectural non-fix --
  DREAM's reactor is tokio/epoll, so it now returns `true` matching OTP
  29 (the legacy `+K` opt-in was removed; kernel poll is always on).
- **NIF-surface sweep residuals.** From the prim_*/erts_internal
  fabricated-shape sweep:
  - **`prim_tty:wcswidth/1` arg-shape** -- OTP C NIF takes a binary of
    4-byte-LE wchar_t; DREAM takes a codepoint-integer list. Not on any
    boot path (internal uses go through wcwidth); fixing would break
    DREAM's own callers -- coordinate if ever wired.
- **Fixture-shape audit sweep for case-identity folding.** OTP 29
  erlc folds `case Call of V -> V end` into a tail call and
  known-fun invocations into direct calls; the d1c suite was proving
  precedence on one opcode site while claiming five. Sweep other
  fixture-based tests that use the case-identity trick to claim
  non-tail position (erlang_runtime_bifs.rs already uses arithmetic
  pins; the rest of the tree is unaudited).

- **`dbg`-server boot crash on `dbg:tpl`/`dbg:tp` (residual; iex/recon
  call-tracing blocker).** The chartered bare `[local]` call-trace MESSAGE
  emit is FIXED -- `erlang:trace_pattern({M,F,'_'}, true, [local])` +
  `erlang:trace(Pid, true, [call])` now delivers `{trace, Pid, call,
  {M,F,Args}}` (regression-guarded by the `tpl_bare_local` fixture/oracle in
  `dreamvm-sched`, OTP 29.0.1-matched; the prior tail-call gap closed earlier).
  A SEPARATE root-cause divergence was also fixed:
  `erts_internal:trace_session_create/3` returned a bare resource, but OTP's
  `session()` is `{StrongRef, {Name, Index}}` (`kernel/src/trace.erl`); dbg /
  :recon / `trace:process|function` pattern-match that 2-tuple, so the bare
  resource crashed `trace:session_create/3`. Now returns the OTP-shaped tuple
  (`session_id_from_term` accepts strong-handle + weak-ref forms); the
  `trace_session_smoke` fixture pins the shape in real bytecode.

  The call-trace WHITELIST divergence behind the `do_tp` flood is FIXED. OTP
  treats call-trace patterns as a strict whitelist: a `{trace,_,call,_}` message
  fires only for a function carrying a trace breakpoint (one installed by
  `erlang:trace_pattern/3` / `trace:function/4`). DREAM previously implemented a
  "trace-all when no pattern" simplification -- the `call` flag alone traced
  every call -- so the live `dbg` server flooded its own tracer with traces of
  its OWN internals (`dbg:do_tp`, `dbg:req`, `lists:foreach`, `rpc:call`, ...)
  called in the window between `dbg:p(self(), call)` and `do_tp`'s pattern
  install, drowning the real `M:F/A` event. `call_trace_active` /
  `registry_mfa_pattern` / `registry_mfa_trace_active` now return suppress/false
  when no pattern covers the MFA (incl. the no-pattern session); the
  `sessions_with_patterns == 0` fast-path returns false (perf-neutral, no extra
  lock). The VM call-trace path is byte-exact vs OTP 29.0.1 end-to-end:
  `erlang:trace_pattern(MFA,[{'_',[],[]}],[local])` + `erlang:trace(W,true,
  [call,{tracer,T}])` delivers exactly `{trace, W, call, {M,F,Args}}` (no flood)
  on a separate worker, matching `erl`. Regression-guarded by the
  `tpl_whitelist` fixture/oracle in `dreamvm-sched` (failing-first vs main).

  The live-`dbg`-server residual is FIXED. The two hypotheses on file
  (dbg relay/handler not forwarding; parked tracees not picking up the
  session flag) were both WRONG -- a logging-patched `dbg.beam` proved the
  dbg tracer process received NOTHING (so the relay never had anything to
  forward), and `trace_info(W, flags)` confirmed the parked worker's `call`
  flag WAS armed. The real root cause was the EMPTY match-spec: `dbg:tpl(M, F,
  [])` (and `dbg:tp`) installs the pattern with an empty list `[]`, which OTP
  treats as the "shortway of specifying `[{'_', [], []}]`" -- enable the call
  breakpoint with NO match program, tracing unconditionally
  (`erts/emulator/beam/erl_bif_trace.c::erts_bif_trace_pattern_helper`,
  `if (is_nil(Pattern) || Pattern == am_true) { on = 1; }`). DREAM's
  `parse_match_spec` lumped `Nil` with `Cons` and routed `[]` through
  `MatchSpecValue::MatchSpec(nil)` -- a ZERO-clause match program that matches
  nothing, so the per-call match-spec evaluation returned `emit = false` and
  silently suppressed every traced call. The non-empty-MS smoke
  (`dbg_trace_smoke`) never caught it because it installs a real match-spec.
  Fix: `parse_match_spec` maps the empty list `[]` to `MatchSpecValue::Enable`
  (a non-empty list stays a real per-call match-spec). This unblocks `:dbg`,
  `:recon_trace`, `observer_cli` call tracing, and `et` end-to-end. Regression-
  guarded failing-first by the `dbg_tpl_empty_ms` fixture +
  `dbg_tpl_empty_ms_oracle` in dreamvm-sched (OTP 29.0.1-matched: the tracer
  receives exactly one `{trace, W, call, {M,F,[7]}}`; returns `[]` on main).
  Owner: dreamvm-bif-erlang. Note:
  `erlang:match_spec_test/3` (the `dbg:lint_tp` / `ets:test_ms` validation BIF,
  and the prior et `trace_global` crash) is IMPLEMENTED (interp
  `runtime_match_spec`, reusing the dreamvm-ets match-spec engine, byte-exact vs
  OTP 29.0.1 for table/trace/error/return_trace/message shapes).
- **Dispatch-trace residuals.** `trace_send_bif` is sprinkled at six
  dispatch sites because no shared interp-side wrapper exists around
  `ctx.process_bif_table.dispatch` (different borrow/arg shapes per
  site) -- a future dispatch path can forget both traces; a
  consolidating helper is the follow-up. Minor: `Bif1`/`Bif2`/`GcBif`
  inline-BIF arms still emit no dispatch events (BIF-table only,
  lower diagnostic value), and the pid-id extraction idiom is
  inconsistent (`u64::from(..id())` vs `as u64`).
- **Crash-report stacktrace depth/shape (investigate-first).** The `{file,
  Line}` location slots now populate from the module `Line` chunk. RESIDUAL,
  investigate-first: the *depth/shape* observation (a `gen_statem` callback
  crash report carried only
  `[{gen_statem,terminate,7,_},{proc_lib,init_p_do_apply,3,_}]` with no frames
  from the deeper raising site) is a separate capture-point question -- those
  two frames are what OTP itself reports for that crash (the callback's own
  stack was unwound before `terminate` ran), so verify against an OTP
  differential before treating it as a DREAM gap rather than the genuine OTP
  shape.
- **`-eval` stacktrace bottom-frame fidelity (low; `dreamvm-cli` erl shim).**
  An exception raised + caught inside an `-eval` expression
  (`erl -noshell -eval 'io:format("~p~n",[catch erlang:error(boom)]), halt()'`)
  carries `{erl_eval,do_eval_str,1,[{file,"erl_eval.erl"},{line,2462}]}` as the
  bottom stack frame where C BEAM carries `{init,start_it,1,[]}`. Root cause:
  DREAM dispatches `-eval` through `erl_eval:eval_str/1` (`do_eval_str`),
  whereas OTP's `init:start_it({eval,Bin})` scans the form and calls
  `erl_eval:exprs/2` directly under `init:start_it/1`. The synthetic-init-frame
  machinery already caps this for the badarg-propagation case
  (`dream_erl_eval_init_stop_badarg_reports_init_frame`), but not for a
  user-`catch`'d trace. The faithful fix is to make `-eval` mirror
  `init:start_it` (scan + `parse_exprs` + `erl_eval:exprs`) instead of
  `eval_str` -- which would also align eval-error propagation (start_it raises;
  eval_str catches-and-returns `{error,_}`). Deferred: narrow (bottom frame
  only, `-eval` only, caught-and-inspected only), no crash, and the fix is a
  non-trivial boot-instruction refactor. (A separate, even narrower nuance:
  for a bare `catch erlang:error(X)` evaluated purely in `erl_eval`, DREAM adds
  a top `{erlang,error,[X],[]}` frame OTP omits; absent once the call sits in a
  compiled function, so it is an erl_eval-internal apply-frame detail, recorded
  here for completeness.)
- **escript boot-tail stacktrace fidelity (low; `dreamvm-cli` escript shim).**
  The escript-main process's stacktrace tail carries
  `{dreamvm_boot_driver,handle_apply,3,...}` + `{dreamvm_boot_driver,eval_script,1,...}`
  where C BEAM carries `{init,start_it,1,[]}` + `{init,start_em,1,[]}` +
  `{init,do_boot,3,[]}`. The escript analogue of the `-eval` bottom-frame entry
  above; surfaces only in a stacktrace captured at the top level of `main/1`
  (e.g. a `sys:replace_state` crashing-fun `{'EXIT',{_,St}}` the script inspects,
  or the *client* stacktrace in a `gen_server` crash report whose caller is the
  escript main process). Bounded: escript-main process only -- any `proc_lib`-
  spawned OTP process (the whole supervision tree) already shows the correct
  `{proc_lib,init_p_do_apply,3,...}` / `{proc_lib,init_p,...}` tail byte-for-byte
  (verified on a fresh worktree binary vs OTP 29.0.1). Same synthetic-boot-frame
  family as the `-eval` entry; the faithful fix mirrors `init:start_it`/`do_boot`
  through the escript boot path. No crash, never observed by spawned processes.
  Synthetic-frame injection into the caught `Stack` term in `handle_apply`
  was investigated and ruled out: the issue is the *real BEAM call stack* of
  the escript-main process, not the error term. Injecting into the error term
  would not affect `erlang:process_info(self(), current_stacktrace)` or
  `erlang:get_stacktrace()` calls from user code. The faithful fix requires
  routing the escript main through OTP's own `init:start_it` / `do_boot`
  call chain, which is a non-trivial boot-infrastructure refactor.
- **Trace-tool attach (`:dbg`, `:recon`/`:redbug`, `:tprof`, `:fprof`/
  `:eprof`/`:msacc`/`:cprof`, `:lcnt`, `observer_cli`/`etop`) -- all
  classified in ADR 0016 / the observability design** (roadmap O1-O8):
  `:dbg`/`:recon`/`observer_cli`/`etop` are IN (gated on match-spec
  evaluation + the IP-tracer port + cross-process `process_info`); the
  profiling collectors are ERLY-OWNED wrapped by a future
  `dreamvm-bif-runtime-tools`; `:lcnt` is OUT (DREAM's per-scheduler
  lock-free topology has no OTP-shaped locks to count). Verification
  probes already exist (`dbg_tracer_probe`, `recon_probe`,
  `tprof_probe`, `observer_cli_bif_surface`).
- **SASL error reports + legacy `error_logger` shape.** Routes
  through OTP's gen_event mechanism; full path needs Chain A
  kernel boot (event manager). Not a BIF surface gap.
- **`logger_olp` full smoke** -- BIF primitives verified; the
  full end-to-end smoke needs OTP `timer` server + live `logger_sup`
  -- blocked on Chain A.
- **`logger_std_h` + `logger_olp` substrate** -- allow OTP's
  default handler to run. Requires `logger_sup` + `logger_olp` as
  real supervised kernel processes (Chain A).
- **`dream_logger_handler_runtime_matches_otp` PRE-EXISTING RED
  (`logger_std_h` size-rotation file set).** Surfaced during KA-5's
  regression sweep; confirmed PRE-EXISTING on the base commit (stash
  A/B: RED with the KA-5 src changes stashed), so NOT a KA-5/AC-boot
  regression. On the `--include-ignored` run DREAM emits the std_h
  file-content lines then STOPS -- the OTP oracle continues with the
  `ROTFILE rot.log` + `rot.log.0..2` set (50 events, `max_no_bytes` +
  `max_no_files` armed) and the downstream `logger_disk_log_h`
  wrap/halt/content/config-shape lines. So the gap is `logger_std_h`'s
  SIZE-rotation (the `max_no_bytes`-driven `rot.log.N` cycling) not
  producing the rotated file set; the disk_log lines never run because
  the rotation section aborts the driver first. `dream_logger_surface`
  / `_runtime` / `_formatter` (the KA-1 gate trio) are all GREEN -- this
  is the heavier handler-runtime battery only. Test:
  `crates/dreamvm-cli/tests/dream_logger_handler_runtime_diff.rs`
  (`#[ignore]`d, run with `--ignored`).
- **`user_drv` + `group` full stack.** The io_server protocol
  phases (user registration, sync io_request round-trip,
  `io:get_line`/`get_chars`, `-remsh` passthrough) are in; the full
  user_drv/group stack rides the interactive-shell arc in plan.md.
  Largest daily-ops pain. The headless `shell:start_interactive/1`
  raw-mode probe (the `etop`-text blocker) is CLOSED: `dreamvm_user_io`
  now installs a minimal `user_drv`-shaped responder (`start_user_drv/0`,
  via `ensure_kernel_io/0`) that answers `{start_shell, Args}` with OTP's
  exact value for the headless case (`{error, enotsup}` for
  `{noshell, raw}` on a non-tty, `ok` for cooked), so
  `etop:start([{output, text}, ...])` reaches its text report instead of
  exiting `noproc`. Differential-pinned (`dream_etop_user_drv_diff`). The
  remaining deep work is the FULL interactive `user_drv` gen_statem + tty
  line-editor / job-control stack (a genuine `prim_tty`-backed REPL on a
  real tty), which the responder does NOT implement -- it intentionally
  answers `{error, enotsup}` for any non-`noshell` initial shell rather
  than half-starting a driver it cannot bring up.
- **ERTS break-menu (Ctrl+C) info keys.** The Ctrl+C ERTS BREAK menu is
  wired (`dreamvm-cli::daemon_cmd::handle_break_signal`, differential-pinned
  by `dream_iex_ctrlc_break_diff`): Ctrl+C on an interactive tty REPL renders
  OTP's exact `BREAK:` menu, `a`/`q`/`*` HALT the VM (exit 0), `A` halts with
  an abort-with-dump notice (exit 1), and `c` continues back to the prompt.
  Root cause was `prim_tty:tty_init/2` using `cfmakeraw` (clears `ISIG`), so the
  kernel never raised SIGINT and the `0x03` byte reached `user_drv` as data
  (`exit(group, interrupt)` -> `** (EXIT) interrupted`); now the termios mask
  matches OTP (leaves `ISIG` on) and the cli SIGINT handler renders the menu.
  Ctrl+G JCL `q`(uit) also halts cleanly now (`erlang:system_info(break_ignored)`
  returns `false` instead of raising, which had crashed `user_drv:switch_cmd/3`).
  RESIDUAL: the info/inspection keys are not yet wired -- `a`/`c` (the exit/resume
  must-haves) are. An unrecognised key reprints the menu (OTP's "Invalid option"
  path) rather than acting, so nothing is silently swallowed. To match OTP fully,
  add: `p` -> proc info, `i` -> system info, `l` -> loaded modules, `v` -> emulator
  version, `d` -> distribution info, `D` -> db-tables, `k` -> process killer
  (`erts/emulator/beam/break.c::do_break` dispatch). Cheap first: `v` (a fixed
  version line) and `l`/`i` (existing introspection BIFs).
- **LiveDashboard OS-data page full web-boot acceptance smoke.** The
  `os_mon` native backend + the `:os_mon` application no-op are closed
  (O-1..O-6; the `os_mon_callback/0` MFA sequence returns real data
  end-to-end). The residual is a full Phoenix LiveDashboard *web boot*
  that drives the OS-data page over HTTP and asserts the rendered metrics
  -- an acceptance-harness item (heavy + flaky, belongs with the
  cluster/Phoenix acceptance suite), not an os_mon-backend gap. Candidate
  when the acceptance harness grows a LiveDashboard page-render probe.
- **`+stbt` scheduler bind type** -- NUMA-aware CPU affinity.
  Multi-socket production hardware suffers L3 cache misses without
  this. Deferred to v0.7: approach is `core_affinity` crate +
  tokio's `on_thread_start` hook. Requires multi-scheduler substrate.

## Security primitives

### TLS hardening (single-tenant)

- **OCSP stapling** -- knob landed; full implementation deferred.

  The `[tls] stapling = true` knob and `{stapling, ...}` SSL option
  both parse correctly. When `stapling = true` is requested, DREAM
  emits a `tracing::warn!` once per call and proceeds without stapling.

  Implementation path (rustls integration):
  1. Custom `rustls::server::ResolvesServerCert` wrapping
     `ResolvesServerCertUsingSni`, attaching cached `OcspResponse`
     DER blob to each `CertifiedKey` from `resolve()`.
  2. Background task fetches OCSP responder URL from leaf cert's AIA
     extension, updates cached response before `nextUpdate` expires.
  3. Pass to `ServerConfig::with_cert_resolver`.
  4. Client-side stapling via custom `ServerCertVerifier`.
  5. Wire `TlsConfig::stapling` from `dreamvm-config` into
     `dreamvm-bif-ssl`.

### Crypto API surface

- **Password hashing strategy** (see Crypto cluster).

### `:public_key` surface

- **`public_key` encode-direction residuals (2026-06-19).** `der_encode/2`,
  `pem_encode/1`, `pem_entry_encode/2,3`, and `sign/3,4` now land byte-exact vs
  OTP 29.0.1 for RSA/EC private + public keys and SPKI (see
  `dreamvm-bif-crypto`). EC-public-key SPKI encode is byte-exact for the three
  NIST prime curves P-256/P-384/P-521 (differential goldens vs OTP 29.0.1 --
  `ec_spki_encode_p{256,384,521}_byte_exact_otp`); a non-`namedCurve` ECParam or
  unmodelled key type raises honest `notsup`. The remaining DEFERRED residual,
  raising honest `notsup`/`badarg`: `'Certificate'`/`'OTPCertificate'` re-encode
  -- the decode side lossily renders validity times + extension values, so a
  byte-exact round-trip is impossible without a non-lossy cert decoder first.
  Promote per consumer.
- **`public_key:pkix_path_validation/3` leaf -- residual non-standard
  cert algorithms.** The `crypto:verify/{5,6}` leaf is now correct for
  RSA + ECDSA cert signatures (any digest x any wired curve; the
  digest-curve hard-coupling that silently raised `notsup` on common
  pairings like P-256/SHA-384 is fixed and KAT-verified against OTP
  29.0.1). The call chain is documented explicitly in
  `docs/crates/dreamvm-bif-crypto.md` ("The `crypto:verify/5` ->
  `pkix_path_validation/3` chain"). Residual leaf gaps that still break
  a non-standard chain, each raising loud `notsup` (not a silent wrong
  answer): (a) DSS / ed448 / Ed25519ph / ML-DSA leaf signature
  algorithms -- `crypto:verify` supports `rsa`/`ecdsa`/Ed25519 (the
  **Ed25519 EdDSA leaf is resolved**: `crypto:verify(eddsa, none, ...)`
  via `ed25519-dalek`, KAT-verified against OTP 29.0.1 + RFC 8032 --
  see "EdDSA (Ed25519) sign/verify" in the crate scope doc); (b)
  RSASSA-PSS certs that demand a distinct MGF1 md (the `rsa` crate ties
  MGF1 to the signing digest -- see "Bounded PSS residual"). Promote
  per consumer: ed448 / Ed25519ph cert chains need a maintained ed448 /
  prehash-Ed25519 verify backend; ML-DSA needs a PQC backend. Out of
  immediate v0.6 web-PKI scope.
- **`crypto:verify/sign(ecdsa, ...)` exotic-curve backend gap (a real backend
  gap, not a class bug).** The error-class parity + the wired-curve set
  (P-256/384/521, KAT-verified vs OTP 29.0.1) are correct. Residual: the
  Koblitz / brainpool / binary ECDSA families (secp256k1, secp192r1,
  brainpoolP*, sect*/c2*, ...) have no Rust backend and raise an honest
  `error:notsup` where OTP succeeds. Promote per consumer (no internal consumer
  drives them today; RustCrypto's `k256` would back secp256k1 if one appears).
  `unwired_ecdsa_curve_error` already classifies them, so the day a backend
  lands only the wired-curve match arms change.
- **PKCS#8 der_decode residuals.**
  - Still honest-`notsup` (deferred per consumer): legacy
    PBES1/DES-EDE3/AES-192.
  - SubjectPublicKeyInfo deep-decode covers RSA + EC SPKI key types; the
    residual: DSA / ML-DSA / ML-KEM / SLH-DSA SPKI deep-decode raises honest
    `notsup`. Promote per consumer.
- **PKCS#12 parsing** (#75) -- `.p12` / `.pfx` cert bundle loading.
  v0.6-CONTINGENT (trigger: operator with PKCS#12 provisioning).

## Production monitor hooks

> Classified in ADR 0016 / the observability design (section 2 +
> roadmap O3 for the monitor surface; `system_profile` is a STUB today,
> v0.6-IN for `runnable_procs`/`scheduler`/`exclusive` emission). Fix
> locations below.

- **`{busy_port, true}` + `{busy_dist_port, true}` live trigger.** The
  `system_monitor` option + message shape exist; what remains is the
  actual back-pressure instrumentation on the port + dist send paths
  (DREAM has no port back-pressure today, so the signal never fires).
  The live trigger pairs with ADR-0014 dist work.
- **`system_profile` event hook points.** `runnable_procs`,
  `scheduler` activity, `exclusive` mode. `ProcessStatus`
  transitions exist; profiling channel hooks don't.

## Rust-substrate OOM safety

- **`std::alloc::set_alloc_error_hook`** -- feature-gated `oom-hook`
  infrastructure is in place; stabilise once Rust
  `alloc_error_hook` (#51245) ships stable.

## Other resilience

- **`cancel_timer` thread safety** under multi-scheduler.
  `dreamvm_timer` wheel has no documented thread-safety contract;
  latent bug for multi-scheduler chunk. CONTINGENT on multi-
  scheduler landing.

# Hot upgrade lifecycle

The existing `release_handler` / `relup` / `appup` entry is
ERLY-OWNED but the BIFs + behaviour callbacks it needs are spread
across other clusters. This section names them as a coherent set.

## Release handler dependencies

- **Add `file:rename/2` + `file:make_link/2` to the release-handler
  smoke list explicitly** (both implemented under Chain F).

## Cluster semantics doc

- **`code:atomic_load/1` cluster meaning** -- "atomic" is single-
  node; cross-node atomicity requires `sync_nodes` in relup OR the
  DREAM 2PC path. Document when `atomic_load` lands.
- **DREAM 2PC vs OTP `release_handler` division of labour** --
  `release_handler` is per-node; DREAM's 2PC is a parallel DREAM-native
  fast path. They don't bridge today. Document the division.
  Investigation notes in `docs/design/atomic_load-cluster-semantics.md`.
- **`restart_emulator` in relup = clean shutdown in DREAM.** No in-
  process restart loop (heart-driven path is OUT); rely on
  systemd/Docker restart policies. Fail loudly on
  `restart_new_emulator` with `{error, no_erts_upgrade_path}`.

# Test infrastructure

- **Stale `.beam` fixture blobs FIXED 2026-06-26 via a `+deterministic` refresh.**
  27 committed blobs (`dreamvm_net_kernel.beam` + 26 in `dreamvm-test-fixtures/`)
  were regenerated against the pinned OTP 29.0.1. ROOT CAUSE: they predated the
  `erlc +deterministic` flag the fixture pipeline now uses (`compile_erl` runs
  `erlc +deterministic`, added in the "xtask gen-fixtures fix" change); their
  `.erl` source hashes never changed, so `gen-fixtures` kept skipping them and
  their pre-deterministic bytes stuck. The refresh is BEHAVIOUR-NEUTRAL: the
  executable `Code` and `AtU8` (atom-table) chunks are byte-identical old-vs-new
  across all 27 blobs; only the `CInf` / `Dbgi` / `Line` metadata chunks shrink
  (deterministic stripping of absolute build-machine paths + timestamps). It is
  provably an improvement -- deterministic committed blobs, no leaked build paths,
  smaller. Verified green with the new blobs: `dreamvm-sched` + `dreamvm-interp`
  (1051 passed / 0 failed), `dreamvm` unicode + proc_lib oracle consumers (6 + 23
  / 0 failed), `check-fixture-provenance` + `verify-fixtures` (288 ok).
- **Compile-PIPELINE drift now caught (`compile_pipeline` fingerprint).** The
  `+deterministic` drift class -- a `.beam` whose `.erl` is unchanged but whose bytes
  no longer match current output because a COMPILE FLAG / config changed (no OTP bump)
  -- is now caught: `.provenance.toml` records a `compile_pipeline` fingerprint (the
  exact erlc flags + scrubbed env, single source of truth in `xtask/src/fixtures.rs`
  `ERLC_FIXTURE_OPTS`/`ERLC_SCRUBBED_ENV`), and `check-fixture-provenance` fails loud
  (`STALE PIPELINE` / `MISSING PIPELINE`) when the recorded fingerprint differs from
  the current pipeline. `gen-fixtures` treats a pipeline change like an OTP change
  (recompile + rewrite provenance). Cheap: no recompile at gate time. This was the
  actual root cause of both prior drifts (a flag change, not an OTP bump).
- **Residual (lower value): byte-for-byte deep verify of every committed `.beam`.**
  The fingerprint catches a CONFIG change. It does NOT catch a blob that drifts despite
  identical source + OTP + pipeline config (pure compiler non-determinism), which
  `+deterministic` is specifically designed to make impossible. Closing that residual
  needs a deep recompile-and-compare (~one erlc per fixture, ~288) -- too slow for
  `just gate`; only worth it as an opt-in `cargo xtask verify-fixtures-deep`. Not
  pulled in: no evidence of a non-determinism class the fingerprint + `+deterministic`
  miss. Revisit only if a real same-config byte drift is ever observed.
- **`just acceptance` inter-test resource leakage (2026-06-24).** Under the full
  serialized acceptance run at the N=CPU default, `liveview_socket_join_render_and_event_diff`
  intermittently fails with `phx_join -> {"reason":"join crashed"}` + an
  `{:ssl_error, _, :closed}` Bandit/ThousandIsland WebSocket crash. NOT a LiveView
  N>1 correctness bug: the test passes 16/16 ISOLATED at both N=1 and N=2 (the
  headline workload is reliable at the new default). The flake is suite-interaction
  -- leftover daemons / epmd / ports / node state from the heavy preceding tests
  (mnesia, ssh, the cluster suites) bleeding into the LiveView test in the
  serialized sequence. FIX: stronger per-test teardown (kill stray daemons + epmd,
  release ports/node names) between acceptance tests, or a fixed inter-test
  settle/cleanup step. Quality item for the headline gate's reliability, not a flip
  blocker. **STRONGER THAN "intermittent" UNDER LONG-SESSION DEGRADATION (observed
  2026-06-26):** after a multi-hour orchestration session that spawned many
  daemons, `liveview_socket_join_render_and_event_diff` failed 5/5 ISOLATED on
  origin code in BOTH fresh worktrees (slot-1 had passed 1/1 earlier the same
  session) -- i.e. the flake became UNIVERSAL as global state accumulated (~11
  leftover dreamvm/beam daemons + /tmp tmpfs at ~68%), independent of code or
  worktree. This made it briefly LOOK like a code regression (it falsely flagged a
  serve_dist_step refactor -- see B1 above) until a code-identical repeat-count
  exonerated the code. SPECIFIC LEAK IDENTIFIED: the 11 leftover daemons were all
  `dreamvm -sname peer_* -user peer` -- PEER CHILD nodes from the
  `peer:start(standard_io)` tests (the round-trip + dbg spawns) that are NOT reaped
  on teardown (peer:stop / test drop does not kill the child node). They hold node
  names + epmd registrations + ports and accumulate across runs. NEW teardown gap
  from the peer work this session -- the peer tests must kill their spawned child
  daemons on exit (an EpmdGuard-style Drop that SIGKILLs the child pid). LESSON:
  liveview acceptance is NOT a reliable LOCAL gate
  under accumulated session state; trust it only on a FRESH machine / CI / after a
  full daemon+tmpfs cleanup. The teardown fix (kill stray daemons/epmd + a settle
  step, ideally a per-run fresh-tmp + global daemon sweep) is the real fix.
  **DEGRADATION PERSISTS AFTER DAEMON CLEANUP (2026-06-26):** killing ALL stray
  `dreamvm`/`epmd` (0 left) did NOT restore liveview -- it still fails 3/3 (and
  5/5) on origin code in fresh worktrees. So the root cause is DEEPER than leaked
  daemons (candidates: tmpfs at ~68% / fd exhaustion / a leftover socket or
  Phoenix-build artifact / some global resource the heavy LV test exhausts over a
  long session). Cleaning daemons is necessary-not-sufficient; the local box needs
  a fuller reset (reboot / fresh tmp) to make `just acceptance` trustworthy again.
  This currently BLOCKS local validation of any daemon-serve-loop change (B1).
  **TEST-TEARDOWN FIX LANDED (2026-06-26):** `peer_start_standard_io_round_trip_
  matches_otp` now binds a `PeerChildReaper` RAII guard (mirrors the `EpmdGuard`
  reap-on-drop pattern) before driving the round-trip. The test uses a
  deterministic, process-unique node name (`dream_peer_rt_<pid>`, vs the old
  `peer:random_name()`) so the guard's `pkill -9 -f "sname <name> -user peer"` is
  scoped to exactly that test's child. The guard fires on drop -- pass, fail, OR
  panic -- so the committed test no longer leaks a child even when assert_cmd's
  `.timeout()` SIGKILLs the parent `erl` on a wedged round-trip. Proven: clean pass
  leaves no child; a forced 10s-timeout wedge (parent SIGKILLed before `peer:stop`)
  leaves no child after the guard drops. Most of the original 11 leaked children
  were also manual `peer_dbg_*` debug spawns from root-causing -- one-off artifacts,
  not the committed test.
  **SYSTEMATIC GAP FIXED (2026-06-26):** DREAM's `standard_io` peer child now
  self-halts when its origin dies *uncleanly* (SIGKILL / crash), matching C BEAM.
  The original hypothesis (a `dreamvm-port` / `tokio::io::stdin()` EOF-propagation
  break) was WRONG: end-to-end tracing showed the whole EOF chain already works --
  the fd reader detects EOF, emits `PortMessage::Eof`, the scheduler delivers
  `{Port, eof}` to the io_server, the receive matches, and `erlang:halt(1)` fires
  and arms the halt-drain to `RunResult::HaltRequested(1)`. The break was in
  `dreamvm-cli`'s distributed idle driver `run_until_signal`: on a forced exit
  (`HaltRequested` / `NodeTerminated`) it UNCONDITIONALLY `task.await`ed the
  in-flight off-tick dist-accept task, which on an idle `-sname` node is parked on
  an inbound connection that never arrives -- blocking the process exit forever
  (child reparents to PID 1). Fix: abort that accept task on the forced-exit path
  (its teardown-reattach purpose is moot when hard-exiting). Failing-first
  regression test: `peer_standard_io_child_self_halts_on_unclean_origin_death`
  (`crates/dreamvm-cli/tests/integration.rs`) -- boots the child over a pipe,
  closes the write-end without `peer:stop`, asserts exit code 1 within 30s. Latency
  residual: the child halts in ~0.1-4s (idle-select backstop), not instantly,
  because `run_until_signal`'s idle select does not wake on the port `data_notify`;
  prompt wakeup would wire that notify into the select (minor, non-blocking).
- **`loom` concurrency harnesses.** The full list and per-chunk
  mapping is governed by ADR 0014 / `multi-scheduler-runtime.md`
  ("loom concurrency-test DoD"): cross-scheduler MPSC inbox (FIFO +
  no-loss), work-stealing deque integration, `DistInboxRouter`
  sharding, `PortTable` notify race, `AsyncBifVmState` isolation,
  migration-FIFO flush. The `SocketDeliveryRegistry` harness is the
  template. DoD on every multi-scheduler substrate chunk.
- **Property differential oracle xtask** -- given a proper property
  module, run against pinned OTP + DREAM, compare outcomes. Extends
  differential discipline to composition-level correctness.
- **Rust proptest expansion** to `dreamvm-interp` (load+call
  soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc`
  (reachability preservation), `dreamvm-distribution` (ETF round-
  trip identity). Proptest already a workspace dep.
- **`proper_statem` / `proper_fsm` stateful unlock** requires
  `erlang:trace/3` (landed) + `apply_fun` trap+resume.
- **`two_sessions_with_different_patterns_each_receive_own_events`
  is flaky** under parallel test execution; trace registry global
  state contention. Passes in isolation. Root fix is the test
  harness sharing VmRegistries across tests. Workaround:
  `cargo test ... -- --test-threads=1` for trace tests, or serialize
  via `serial_test` per-binary mutex.
- **Daemon-spawn / OTP-oracle contention flakes.** ~20 tests that
  boot a real `dreamvm-cli daemon` subprocess or spawn a live OTP
  `escript`/`erl` oracle flake under the parallel `cargo test
  --workspace` harness (CPU/resource contention causes
  timeout/empty-output failures) but pass deterministically in
  isolation. Gated with `#[ignore]` (reason: "daemon-spawn /
  OTP-oracle subprocess; flakes under parallel cargo load"). Run
  via `cargo test -- --ignored` or `just acceptance`. Proper fix:
  serialize the OTP-oracle subprocess invocations (one escript at a
  time per binary, or per-test-binary `--test-threads=1`), or give
  daemon boot a longer/adaptive timeout under detected load.
# Erly consumption

Net-new erly crates DREAM should consume for v0.6. Each names a
specific v0.6 use case + wire-up location.

- **`erly-rpc-tokio`** -- `rpc:call/4` substrate. Wire in
  `dreamvm-distribution`.
- **`erly-io-host-core`** -- substrate-generic `io_protocol` group-
  leader host. Required for distributed `io:format`, `rpc:call`
  output capture, eunit io capture. Wire into a new `dreamvm-bif-io`
  or fold into `dreamvm-host-runtime`.
- **`erly-erpc-host-tokio`** -- erpc `SPAWN_REQUEST` handler.
  Required for `erpc:call/4` (Elixir's default RPC). Wire into
  `dreamvm-host-runtime`.
- **`erly-dist-pool-tokio`** -- async multi-peer connection pool +
  reconnect + fan-out. Wire into `dreamvm-node`. Solves the
  auto-reconnect + `DistInboxRouter` items.
- **`erly-trace-events`** + **`erly-tracer-client`** -- OTP binary
  trace file reader + IP-tracer client. Wire into new `dreamvm-trace`
  crate.
- **`erly-fprof-tokio`** + **`erly-eprof-tokio`** +
  **`erly-msacc-tokio`** + **`erly-cprof-blocking`** +
  **`erly-cover-blocking`** -- profiling/coverage async clients.
  Wire into new `dreamvm-bif-runtime-tools`.
- **`erly-crashdump`** -- OTP `erl_crash.dump` reader. Already wired
  as the round-trip oracle for `dreamvm-logging`'s `emit_text` (DREAM's
  hand-rolled OTP-text emitter).
- **Swap `dreamvm-logging::emit_text` to `erly-crashdump-encode`**
  (Chunk 3 residual). BLOCKED on an erly-side change:
  `erly_crashdump::CrashDump<'a>` -- the encoder's input -- has no
  public constructor (reader-output-only, `pub(crate)` internals), so
  DREAM cannot build it from its owned `CrashDump` model. The
  encoder is wired as a dev-dep and fenced against `emit_text` for
  field-equivalence (`crashdump.rs::tests::fence`); the swap is
  mechanical once erly grows a public `CrashDump` builder/constructor.
  Unblocking step: add that builder to `erly-crashdump` (erly pool
  slot + erly main merge), then convert `dreamvm_logging::CrashDump ->
  erly_crashdump::CrashDump<'_>` in a thin `emit_text` wrapper (keep
  the signature so `daemon_cmd.rs` is untouched) and keep the
  DREAM-only `recent_log` section emitted DREAM-side. The fence test
  guarantees the swap is non-regressing.
- **`erly-process-info-tokio`** + **`erly-system-info-tokio`** --
  async cross-node introspection clients. Wire into
  `dreamvm-host-runtime` for cluster-ops queries.
- **`erly-persistent-term-tokio`** -- async cross-node
  `persistent_term` queries. Wire into `dreamvm-host-runtime`.
- **`erly-global-tokio`** -- async `global` registered-name
  queries. Wire into `dreamvm-host-runtime`.
- **`erly-anchor-tokio`** -- peer-side cleanup-on-disconnect.
  Required for tracing teardown on observer disconnect.
- **`erly-net-kernel-tokio`** -- async client for
  `net_kernel:get_state`, `connect_node`. Wire into `dreamvm-node`.
- **`erly-code-host-core`** -- substrate-generic `code_server` host.
  Required when peers query DREAM's code server via
  `{code_call, Pid, Req}`. Wire into `dreamvm-host-runtime` or new
  `dreamvm-bif-code-host`.

## Erly-side roadmap items DREAM should track

- **`erly-etf` is the leading 1.0 candidate per erly's plan.**
  `dreamvm-etf` + `dreamvm-distribution` + `dreamvm-bif-erlang` +
  `dreamvm-loader` all depend. Ensure DREAM's thin wrappers are
  clean before erly-etf hits 1.0 (Hyrum's Law kicks in).
- **`erly-sys` oracle is the last unfinished ADR-0008 oracle** per
  erly's plan. DREAM's `sys:get_state`/`replace_state`/`get_status`
  items depend.
- **Phase 9.5 capability triplets active in erly** (`erly-code` +
  `erly-code-blocking`, `erly-port-info` + `erly-port-info-blocking`).
  When erly ships `erly-code-blocking`, DREAM's
  `dreamvm-host-runtime` should pick it up rather than reinventing
  the wire codec.

## Erly crates NOT to consume (preempting future questions)

- `erly-node-blocking`, `erly-erldist-blocking`,
  `erly-dist-pool-blocking`, `erly-rpc-blocking` -- blocking-runtime
  variants; DREAM is tokio.
- `erly-genserver-*`, `erly-supervisor-host-*` -- DREAM runs OTP
  `.beam` files through interp; consuming Rust-native gen_server
  hosting would bypass interp + break BEAM-compat.
- `erly-erl-ast`, `erly-erl-rewrite`, `erly-core-erlang`,
  `erly-spec*`, `erly-types*` (direct) -- static-analysis tools;
  only earn place if Tier 2 JIT triggers.
- `erly-cluster*` (full surface) -- operator control-plane tools,
  not node-participant. DREAM is a participant.
- `erly-mnesia`, `erly-dets`, `erly-disk-log`, `erly-ets-snapshot`
  -- offline file readers, not runtime modules.

# Crate organization

## New crates

- **`dreamvm-trace`** (layer 6/7). Owns trace flag types, trace-
  event emission helpers used at dispatch sites, IP-tracer port
  resource type, per-MFA match-spec entry storage, `call_time` +
  `call_count` accumulators. `dreamvm-bif-erlang` exposes the BIF
  surface that delegates.
- **`dreamvm-bif-runtime-tools`** (layer 6). Wraps `erly-fprof`,
  `erly-eprof`, `erly-msacc`, `erly-cprof`, `erly-cover` exposing
  them as BIF surfaces matching the OTP `runtime_tools` application
  boundary.
- **`dreamvm-compat-bins` umbrella crate (one `[[bin]]` per tool) --
  DECLINED.** `docs/design/compat-binary-tree.md` chose a single multi-call
  `dream` binary + basename symlinks (busybox pattern; simplicity.md)
  instead. OTP's own tools share a single launcher shape; twelve `main`s
  buy nothing. Named here so a cold reader sees the decline.

## Crate splits

- **`dreamvm-sched` god-object decomposition** (also under
  Substrate). Split into `dreamvm-sched` (run loop), `dreamvm-env`
  (code/atoms/modules/ets), `dreamvm-controllers` (AC / boot).
  Land before multi-scheduler.

## Crates to branch (mirror ADR 0012 pattern)

- **`dreamvm-types`** (84-line scope doc, v0.6-CONTINGENT). Built
  for JIT Tier 2 which only lands if the perf bar demands it.
  Recommendation: move to a `tier2-prep` branch, remove from `main`,
  re-pull when the perf measurement triggers Tier 2 work. Needs an
  ADR.

## Crates to audit

- **`dreamvm-etf` vs `erly-etf` overlap.** DREAM ships `dreamvm-etf`
  alongside the `erly-etf` it consumes. Why both? Research thread:
  walk `dreamvm-etf` exports and decide per-symbol: upstream /
  DREAM-side / merge into `dreamvm-distribution`. Not blocking v0.6
  but worth a clean-up pass when other distribution work touches it.

# Concrete v0.6-IN items with known fix locations

- **`put_record/6` (opcode 189) -- OTP 29+ native-record creation.**
  Stub landed: modules with opcode 189 load cleanly and a stale call
  raises `error:{badrecord, Id}`. Full impl rated XL: requires
  `Repr::NativeRecord` in `dreamvm-term`, GC integration, per-VM
  `ErtsRecordEntry` table staged across code loads, module-load-time
  registration. Trigger: a real OTP 29 consumer compiles with native
  records (`is_native_record` always branches away in current OTP
  stdlib). See `docs/process/opcode-coverage-audit-2026-06-06.md`.

## Audit round 2 (2026-06-11): cross-crate items with fix locations + decisions

An independent two-round audit landed dozens of in-crate fixes plus a
build wave. These are the remaining items whose
fix spans crates a single-crate agent could not touch; each carries its
OTP citation, fix location, and decision inline. `DECISION:` marks a
direction already settled.

### Critical (corrupts running processes / production paths)

### BEAM-compat divergences (v0.6-IN)

- **`fun erlang:halt/0` via a native HO BIF skips the flush-drain.**
  The normal `halt` flush-drain landed (the three dynamic-apply sites);
  the gap is a `fun erlang:halt/0` dispatched by a *native* HO BIF (e.g.
  `lists:foreach(fun erlang:halt/0, [x])`) reaching `apply_fun_inner`'s
  static-BIF arm, which takes the immediate `process::exit` body instead
  of arming the flush-drain. `apply_fun_inner` now threads the
  `ProcessBifCtx` (see the resolved dynamic-apply gap below), so the
  unblocker is in place; what remains is adding a `halt` flush-drain
  pre-check to the external-fun arm (mirror `try_arm_halt_via_apply`).
  Unusual path; low priority.
- **`*_existing_atom` `.beam` end-to-end differential follow-up.** The
  `badarg`-on-absent fix SHIPPED (`AtomTable::existing{,_latin1}` + all-paths
  routing through `ctx.atom_table` at the bif1/bif2/gc_bif + apply + CallExt
  sites; the four BIFs stay registered as misroute stubs because they are OTP
  `ubif`s resolved to a `BifRef` at *load* time -- deleting them breaks
  `erl_scan` loading). Behaviour is covered by constructed-input unit tests
  against a real node `AtomTable` + `rebar3_probe` exercising it through the
  scheduler. Residual: a faithful end-to-end `.beam` differential (a literal
  atom present in the same module -> `list_to_existing_atom` succeeds) belongs
  in the `dreamvm` integration crate -- the convenience `Vm::run_scheduled`
  harness builds a fresh atom table that does not share the loader's literals,
  so it cannot exercise the literal-present case.
- **Daemon banner residual:** `NodeTerminated` in `daemon_cmd.rs` drive
  thread uses raw `eprintln!` (not `daemon_enote!`) -- a crash path that
  should be gated on shell mode.
- **Workspace Cargo version is stale (0.4.0).** Leaks into
  `system_version`, the CLI boot/daemon banners, and the CBOR crashdump
  header. Bump `Cargo.toml workspace.package.version` when v0.6
  versioning is decided; the strings self-heal.
- **Dynamic-apply dispatch consolidation -- Steps 3-4 residual (the core
  SHIPPED; spans `dreamvm-interp` only).** The `dispatch_resolved_mfa`
  choke-point landed (Steps 1-2): the direct + the 5 dynamic apply sites
  (`Apply`/`ApplyLast`, external-fun `call_fun`, `erlang:apply/2,3`) now share
  ONE intercept chain, the `*_for_apply` shadows are deleted (-1779 lines), and
  the two real Gate-1 divergences are CLOSED + differential-tested vs OTP 29.0.1
  (`apply(erlang,hibernate,...)` + `apply(code,{purge,soft_purge},...)` now match
  the direct call; `apply(maps,iterator,Fun)` fun-order too --
  `tests/apply_intercept_dispatch.rs`). Remaining narrow follow-ups: (Step 3)
  the HO-BIF top-level-tail-call `UnsupportedInstruction` arm -- a pathological
  edge (a bare HO BIF tail-called as a process's whole body); the
  `APPLY_FUN_TAIL_RETURN` frame already exists to build on. (Step 4) harden the
  `apply_fun_interp_fault` cold path to a typed `system_limit` (the fabricated
  `apply_fun_interp_fault:*` atom is a silent-divergence smell). Both are
  non-blocking.
- **Distributed-spawn name/alias exit 2-node daemon differential**
  (residual; the live-path name/alias exit resolution + the monitor arm
  landed, covered by drain/collect-level unit tests only). Add a live
  `erl -name` peer doing `exit({global,Name},R)`/`exit(Alias,R)`/
  `demonitor` into a DREAM `-sname` daemon, asserting DREAM's behaviour
  matches C BEAM. Needs the `TEST_ERL_SNAME`-gated harness shape (search
  the existing 2-node daemon-differential tests for the pattern). The
  arity-vs-arglist-badarg part of this entry was retired: empirically
  (OTP 29.0.1) and per `erts/emulator/beam/bif.c:1068`
  `erts_internal_spawn_request_4`, an arity-vs-arglist *mismatch* is NOT
  a `badarg` -- the C BIF only checks `is_atom(M)`/`is_atom(F)`/proper
  `ArgList`, then spawns the doomed child (success spawn_reply) which
  crashes `undef` async. The real gap was the missing local
  `erts_internal:spawn_request/4` BIF (a local `spawn_request` faulted
  `undef` at the call site); now landed in `dreamvm-bif-erlang`.
- **Self-mailbox sweep -- pg `demonitor/2` flush (the last consumer; primitive
  + inet leg SHIPPED).** The `Process::sweep_mailbox`/`ProcessTable::sweep_self_mailbox`
  primitive + `ProcessBifCtx::flush_mailbox_matching` shipped, and the inet
  `controlling_process/2` flush is wired (via the interp-intercept pattern,
  forwarding OTP's `tcp_sync_input/3` message shapes to the new owner; ssl
  needs no flush, confirmed -- both legs closed). REMAINING: the **pg
  `demonitor/2`** consumer -- `Remove` queued `{Ref, join|leave, _, _}` from
  the caller's own mailbox (OTP `pg:flush/1`, `pg.erl:672`), wired the same way
  (an interp-intercept on `pg:demonitor/2` driving `flush_mailbox_matching`
  with a Remove predicate). Needs the pg BIF + interp; differential vs C BEAM
  with a join/leave notification queued before the demonitor.
- **pg per-scope host isolation -- BIF-dispatch wiring (host half shipped).**
  The host half is done (`dreamvm-host-runtime` keeps one independent `PgHost`
  per scope + scope-explicit `*_in` methods; default-scope shims keep existing
  consumers unchanged). REMAINING seam: `dreamvm-bif-pg::host_dispatch` extracts
  the scope atom (`extract_scope_atom(&args[0])`) but then DROPS it -- it calls
  the default-scope `handle.join(group, pids)` etc. Wire each `bif_*` to convert
  the extracted scope `&str` to an `erly_symbols::Atom` and call the `*_in`
  method instead, so `pg:join(s1, ...)` reaches the `s1` registry.
  `enable_peer_broadcast` /
  `peer_message` (the node-coordinator inbound + the `SupervisedPgHost`
  registered-name forwarding) must learn each scope's name so multiple
  `SupervisedPgHost`s (one per registered scope name) route inbound REG_SENDs to
  the right scope -- today only the default scope is registered. Cross-node
  `ToPid` outbound capture also loses the originating scope (`CapturedSend` has no
  scope tag, erly-layer): single-scope is correct via the default fallback;
  multi-scope `ToPid` convergence needs `CapturedSend` to carry the scope (a
  separate erly seam). (The `demonitor/2` flush half is the self-mailbox sweep
  above, a separate item.)
- **Export dual-source-of-truth** (investigate first). `function_exported/3`
  answers from the ExpT-derived registry while external dispatch scans
  `module.functions`. A mutated `.beam` (ExpT `fact/99` vs body `fact/1`) yields a
  registry export naming no dispatchable function. The loader is OTP-faithful
  (`parse_export_table` validates ranges, not arity-vs-body). REPRODUCE the
  auditor's OTP-29 result (`function_exported(factorial,fact,99) -> false`) before
  acting -- it suggests OTP WOULD register the corrupted arity. Spans ir/sched/
  bif-erlang/interp.
- **inet option strictness (residual: the strict-unknown flip + `{packet,N>0}`
  framing).** The closed-socket `setopts/getopts -> {error,einval}` leg and the
  consumer-option audit+implement chunk are both DONE
  (`dreamvm-bif-inet/src/tcp.rs` + `resource.rs`, OTP-cited, 6 tests). The
  acceptance stack is Thousand Island/Bandit (not cowboy/ranch); the options it
  + ranch/cowboy pass that DREAM silently dropped now apply or round-trip:
  `reuseaddr`/`linger` (real `SO_REUSEADDR`/`SO_LINGER` via `socket2`),
  `mode`/`binary`/`list`, `packet`, `buffer`, `delay_send`, `packet_size` (soft
  store + getopts round-trip). Residuals: (a) flip truly-unknown options from
  lenient accept-and-ignore to strict `{error,einval}` (OTP `prim_inet:enc_opt`
  -> throw), gated on a `just acceptance` run since any leftover consumer-passed
  option would become a hard error; (b) recv-path framing -- **`{packet,line}`
  and `{packet,1|2|4}` are now honored on the passive `recv` path** (`socket_recv_framed`
  + `SocketInner::recv_buf`, OTP-cited, differential vs OTP 29.0.1, 9 tests,
  2026-06-19). Remaining: the `{packet,http|http_bin|asn1|cdr|...}` named modes
  (a larger token-machine follow-on -- promote per consumer; inets `httpd` /
  raw-`gen_tcp` HTTP servers), `{mode,list}` (recv delivers binaries not char
  lists), and active-mode `{active,_}` delivery (still raw for all packet modes).
  (The `+fnl`/`+fnu`/`+fna` filename-encoding flag is wired through
  `file:native_name_encoding/0`; **residual:** the `w|i|e` warning-mode suffix
  is parsed but discarded -- it selects wrongly-coded-name reporting, a channel
  DREAM does not yet surface. (The `list_dir/1` undecodable-name skip it once
  referenced is NOT a gap -- already OTP-faithful, verified 2026-06-19.))
### Resilience / infra


### Test-infra + oracle discipline (ADR 0008)

- **Oracle regenerators -- pg + logger stay spot-check BY DESIGN
  (principled-deferred).** The Required-tier generators are full/partial
  regenerators driving the pinned OTP over the committed input set; pg +
  logger remain spot-check generators because their entanglement (documented
  in `crates/xtask/src/oracle/mod.rs`, spot-check generators section) is not
  reproducibly drivable. The `oracle_tag` -> `otp_expr` harness is available
  for a future migration if the entanglement is ever resolved.
- **jiffy compat residuals (separate v0.6 jiffy-compat items).** DREAM
  implements only `jiffy:encode/1` + `jiffy:decode/1` (no arity-2 variants), so
  all of jiffy's encode/decode OPTIONS (`return_maps`, `uescape`, `pretty`,
  `force_utf8`, `use_nil`, `dedupe_keys`, `copy_strings`,
  `escape_forward_slashes`, `return_trailer`) are out of the current surface.
  Closing the documented divergences (EJSON-tuple decode default, lenient
  integer-key / improper-list / bigint encode, the `invalid_json` vs
  `invalid_literal` atom) and the option matrix are promote-per-consumer.
- **test-harness bindings-aware oracle assertion.** `assert_matches_oracle` calls
  `parse_term_notation` with EMPTY bindings, so oracle entries with `Pid(N)`/`Ref(N)`
  placeholders are SKIPPED. The harness already has `parse_term_with_bindings` +
  `TermBindings`; wire a bindings-aware entry point end-to-end through the
  bif-erlang/process oracle drivers (populate bindings, stop skipping).
- **Centralize `dreamvm-test-fixtures` dev-dep** in `[workspace.dependencies]`
  (spans 13 crates + root). Mechanical; partial conversion is worse than none.

### Gleam empirical loop (2026-06-22): divergences

- **`application_controller` not started in `erl -noshell -eval` mode
  (Gleam DIV-1) -- FIXED.** Gleam's generated runner (`hello_gleam@@main:run_module/1`)
  calls `application:ensure_all_started(hello_gleam)` which routes through
  `gen_server:call(application_controller, ...)`. DREAM's lazy-load path
  (no `--boot`) did not start kernel or AC when the `erl` shim was invoked
  via Gleam's form (b): `erl -pa <ebins> -eval Module:run(M) -noshell -extra`.
  OTP always starts AC via `start.boot`. Fix: `run_as_erl_tool` now injects
  `-boot no_dot_erlang` when no `-boot` is present and the flags include
  `-eval`, `-run`, or `-s` (scripting-mode invocations that need AC). Pinned
  by `dream_gleam_application_controller_diff.rs`. Fixed in `dreamvm-cli`.
- **DREAM startup latency 10x slower than OTP for short-lived noshell evals
  (Gleam DIV-2).** `erl -noshell -boot no_dot_erlang -eval 'io:format(...)...'`
  takes ~1.2s on DREAM vs ~0.1s on OTP. Gleam's CLI uses this command to
  probe the OTP version and boot-dir at startup, spawning 20+ concurrent
  instances per `gleam build`/`gleam run` invocation. Root: DREAM's boot-script
  executor runs the full `no_dot_erlang.boot` (21 instructions: kernel+stdlib
  primLoads, application start_boot) whereas OTP's ERTS runs it natively in
  ~100ms. The practical effect is Gleam's one-time toolchain discovery is
  slow; subsequent `gleam run`/`gleam test` invocations (which use the Gleam
  build cache for the actual compilation step) pay the boot latency only once
  per CLI invocation. Not a correctness issue. Owner: v0.7 cold-start
  performance arc (same as the broader dispatch-ratio gap).

### Mix/Elixir empirical loop (2026-06-22): dreamvm-cli divergences

- **`elixir -e` / `mix run -e` with embedded newline fails with a
  forward-compat parse error (D1).** When the shell passes a string
  containing a literal `\n` as a `-e` argument (e.g. `$'line1\nline2'`),
  `elixir_erl_flags` places it after `-extra` in the `erl_flags` Vec.
  `erl_flags_to_vm_args_text` serialises the Vec to line-oriented
  vm.args text but `vm_args_escape_arg` does NOT escape `\n`, so the
  value splits across two vm.args lines. `parse_vm_args` then sees the
  second fragment as a new line's first token -- which doesn't start
  with `-` or `+` -- and raises `VmArgsError::MalformedFlag`. OTP has
  no vm.args round-trip here; the flags are kept as a Vec. The correct
  fix is to bypass the text round-trip: parse `erl_flags` directly as
  `(flag, values)` pairs for the fields `projected_vm_args` and
  `configure_init_args` need, or filter to only those flags before
  serialising. Fix location: `crates/dreamvm-cli/src/daemon_cmd.rs`
  `erl_flags_to_vm_args_text`/`vm_args_escape_arg` (or the callers:
  `projected_vm_args`, `configure_init_args`). OTP reference: `erlexec`
  keeps the argv Vec and does not serialise to vm.args text for this
  path. Confirmed: `mix run --no-start -e $'IO.puts("line1")\nIO.puts("line2")'`
  returns exit code 2 on DREAM, 0 on OTP. `crates/dreamvm-cli`.
- **`erlang:system_info(schedulers)` and `schedulers_online` return 1
  on DREAM; OTP returns CPU count (D9).** `scheduler_count` defaults to
  `config.scheduler.scheduler_count.unwrap_or(1)` in `daemon_cmd.rs`.
  OTP defaults to `nproc` (the host CPU count). Downstream effect:
  `System.schedulers_online/0` returns 1, ExUnit sets `max_cases: 2`
  (schedulers * 2) instead of the OTP default `max_cases: 64`, so
  async test suites run serially and take 10-270x longer. The fix is to
  read `num_cpus` (or `std::thread::available_parallelism`) when no
  explicit `+S` flag is present. Fix location: `crates/dreamvm-cli`
  `SchedulerSet::build` or the `scheduler_count` default in
  `DaemonConfig`. Note: the `--erl '+S N'` workaround does NOT work
  because `--erl` args are forwarded after `-extra` and reach the
  Elixir runtime, not DREAM's VM flag parser.
- **`erlang:halt/{0,1,2}` delivers DOWN to monitors before VM exits
  (D28).** When a process calls `erlang:halt(0)` under DREAM's
  halt-drain model, the calling process is terminated via
  `DispatchStep::Halt` which exits it with `ExitReason::Normal`. This
  causes the scheduler to deliver `{DOWN, Ref, process, Pid, normal}`
  messages to any processes monitoring the caller. In OTP,
  `erlang:halt` calls `erts_halt` which invokes `erts_exit` directly
  -- no per-process exit occurs, so no DOWN messages are delivered.
  Observable symptom: `elixir -e ':erlang.halt(0)'` emits
  `** (EXIT from #PID<0.53.0>) normal` to stderr. Root cause: Elixir's
  `Kernel.CLI.exec_fun` spawns a monitor on the eval process; when the
  eval process exits "normally" via DREAM's halt-drain (instead of the
  VM hard-exiting), the monitor parent receives `{:DOWN, ref, _, _,
  :normal}` and calls `print_error({:EXIT, pid}, :normal, [])`.
  The same prints `:init.stop()` does NOT trigger because `:init.stop`
  follows the OTP shutdown path (init sends exit signals through the
  supervision tree) rather than arming the halt-drain on the caller.
  Fix location: `dreamvm-interp` `terminate_caller_at_halt_site` /
  `dreamvm-sched` process exit path -- instead of exiting the halt
  caller as `:normal`, suppress monitor DOWN delivery for the halt
  path, or route halt through a fast-exit that bypasses the normal
  monitor-teardown path. This is deeper than GAP-12 (which handles the
  caller-process slot end); requires the scheduler to recognise that a
  halt-caller's exit should NOT propagate DOWN to monitors.

### Cleanups / low

- **Remaining RSA-PSS gaps** (`dreamvm-bif-crypto`): distinct `{rsa_mgf1_md, X}`
  where X != signing digest -> `notsup` (the `rsa` crate ties MGF1 to the signing
  digest); a true RFC-8017 MAX-salt (`-2`) verifier. Documented in the crypto
  scope doc; promote when a strict consumer appears.
- **`dream run` term printer does not pretty-print.** It emits a term flat on
  one line; OTP's `io:format("~p", [Term])` line-wraps large lists/maps once they
  cross the default print width (one element per line, leading-space indent). The
  VALUES are identical -- this is print framing only -- but it means `dream run`
  stdout is not byte-for-byte comparable to bare `erl` `~p` output without
  whitespace canonicalisation (the soak harnesses strip whitespace before
  diffing). Promote if a byte-exact `dream run` CLI-output differential is ever
  wanted. `crates/dreamvm-cli` (the run-path term printer).
### ERLY-OWNED (route to erly agent-pool)

- **Loader accepts the OTP-20 legacy `Atom` chunk that C BEAM rejects.**
  `erly-beam-format::iff.rs::select_atom_chunk` falls back to the latin-1 `Atom`
  chunk; C BEAM rejects with `BEAMFILE_READ_OBSOLETE_ATOM_TABLE`.
# Cross-cutting design observations

- **Opcode coverage at 91.7% (132 active; 11 unsupported).** The
  coverage audit (`docs/process/opcode-coverage-audit-2026-06-06.md`)
  surfaced 11 gaps: `set_tuple_element/3` (pre-OTP-29 `.beam` only;
  zero impact on OTP 29 compiled code), `executable_line/2` and
  `debug_line/4` (coverage-instrumentation-only), native-record opcodes
  187/188/190/191 (stubbed as always-branch; no widespread OTP stdlib
  use yet), and `put_record/6` (opcode 189, Large). The Concrete items
  section above has the actionable entry for opcode 189.
- **The "stub returns wrong value silently" class of bug** is the
  recurring trap. Each is "accept and return plausible value" rather
  than "fail honestly." **Discipline:** when adding or auditing a
  BIF, the decision tree is (a) implement real semantics, (b) return
  honest error (`badarg`, `not_implemented`), or (c) document the
  stub and add a sweep entry -- never silently lie.
- **v0.6 backlog clusters are not dependency-sequenced.** Multi-
  scheduler substrate is a prerequisite for K3 reduction model, GC
  root-set narrowing, signal queue MPSC, per-VM isolation; term
  repr (bit-level binaries) blocks several `bs_*` opcodes;
  `apply_fun` external-fun trap path unblocks telemetry intercept
  removal. The flat-cluster shape does not make these chains
  explicit. Build a dependency DAG before the next big substrate
  chunk if sequencing becomes the bottleneck.
- **Memory entries for v0.5 / closed phases accumulate.** Memory
  at `~/.claude/projects/-home-devuser-projects-dreamvm/memory/` has
  substantial v0.5-era project entries. Periodic grooming: archive
  v0.5 phase entries; keep durable methodology entries.
- **`apply_fun` substrate complexity smell.** The trap+resume
  substrate landed across a long arc. The shape where DREAM tries to
  fit BEAM's process-yield semantics into Rust async is fundamentally
  lossy. **Worth a design review** when the next substantial
  substrate touch comes through.
- **`BifReturn` / `Result` pattern-match fragility.** The unsafe-jit
  shims missed wrapping `BifReturn::ApplyFunCall` in `Ok(...)`.
  `BifReturn` enum has 3 variants (`Term`, `Trap`, `ApplyFunCall`)
  all wrapped in `Result`, giving 4 effective shapes to match.
  Consider: is `BifReturn` the right type, or should the trap +
  apply-fun paths surface differently?
- **"Single-tenant correct" assumption masking real bugs.** Several
  `// single-tenant is fine` comments mark spots where the assumption
  may not hold under multi-VM tests. Sweep + reclassify under
  per-VM isolation (now Phase 2 landed).
- **Daemon argv-parsing pipeline has too many entry points.**
  vm.args + CLI flags + trailing `--` passthrough + `--sys-config` +
  `dream.toml` + env vars all converge on the same config. Document
  a precedence table before adding the next set of v0.6 knobs.
- **Per-surface key parity (process_info / statistics / port_info /
  system_info) re-verifies on every OTP bump** -- the checklist
  lives in `docs/process/otp-bump-procedure.md`; `bif-gap-sweep`
  catches new MFAs but not new keys on existing BIFs.
- **BIF-layer stubs left in place after interp intercept overrides.**
  `#[interp_override_ok]` acknowledges intentional dual paths. Audit
  any new interp intercept for corresponding BIF-layer stub.
- **Two distinct `Pid` types confuse caller-signature mechanics.**
  `dreamvm_term::Pid` (in-VM packed) vs `erly_symbols::Pid` (raw
  identity). Conversions are `pid.inner().clone()` one way and
  `dreamvm_term::Pid::new(erly_pid)` the other. Document the
  convention at the `wants_process` macro doc + add a compile-time
  check that the parameter type is the expected one.

# Migration documentation (v0.6 pre-ship)

User-facing documentation gaps. These do not gate the v0.6 code
work but block external evaluators and BEAM-user migration.

- **`mix test` against DREAM -- complex-suite residuals.** The first-day flow
  (`mix new` -> `mix compile` -> `mix test`), a GenServer-using multi-module
  project, AND a multi-module OTP-behaviour suite (GenServer with the full
  callback set owning `:ets` + Agent + Task/`Task.Supervisor` + Elixir
  `Registry` with monitor-driven cleanup + `Supervisor` `:one_for_one`
  crash-restart + `assert_receive`/`refute_receive` + `setup`/`on_exit` +
  `@tag`-exclusion + doctest) all run GREEN matching C BEAM -- the last is the
  committed `dream_elixir_mix_project_diff` differential over the
  `tests/fixtures/otp_zoo` project. That sweep root-caused + fixed a real
  divergence: `erlang:error/2,3` with `Args = none` (the shape Elixir `raise`
  lowers to) put the literal atom `none` in the stacktrace top-frame arity slot
  instead of the integer arity, which corrupted every Elixir crash report
  (Logger fell back to the raw `** (stop)` dump). Remaining UNVERIFIED, both
  needing hex deps: `meck`/`code:load_binary/3` mocking and
  `telemetry`-instrumented tests.
- **`tprof` end-to-end** -- gaps documented in the tprof probe;
  fold into `docs/profilers-guide.md` when closed.

---

# v0.6-CONTINGENT -- gated on perf bar

Lands only if `docs/stewardship/performance-bar.md` measurement
says it does. "We might need this someday" is not a trigger.

- **JIT Tier 2** (type-specialized dispatch) + `dreamvm-types`
  lattice consumer. **DECIDED: DEFER, substrate-first (ADR 0017).**
  The bar is MEASURED (4/5 workloads FAIL) and the root cause is the
  56-byte boxed `Term` (ADR 0013), which the substrate program
  (narrow-`Term`, multi-scheduler ADR 0014, dispatch-loop) attacks
  directly -- a layer below the JIT. Decisive evidence (ADR 0017): C
  BEAM's own JIT (BeamAsm) is a template/copy-patch JIT that buys ~2x
  over the OTP interpreter; DREAM's gap is 17x-1500x, so it is a
  representation cost, not a missing JIT, and a template JIT cannot
  close it. Tier 2 is NOT pursued until the substrate wins land and the
  bar is RE-MEASURED under the multi-scheduler daemon; it triggers only
  if a workload still misses 1.5x *and* the residual is
  dispatch-attributable (not GC/alloc/message-passing/scheduling, which
  Tier 2 does not fix). Full reasoning + trigger + Tier 2 definition in
  ADR 0017; `docs/crates/dreamvm-jit-cranelift.md` + `dreamvm-types.md`.
- **JIT y_stack model port** -- only if JIT grows cross-catch
  unwinding.
- **JIT readiness sequencing (current state -> Gate-2).** The Tier 1
  JIT is standalone (no `dreamvm_jit` reference in interp/sched) and
  leaf-only. The single-operand type-test cohort (`IsPid`/`IsList`/
  `IsNil`/`IsNonemptyList`/`IsTuple`/`IsMap`/`IsFloat`/`IsNumber`/
  `IsBinary`) now lowers (removed nine whole-function deopts; each a
  predicate shim mirroring `dispatch::guards::is_*`, equivalence-tested).
  Ordered remaining increments, per the "Current state -> Gate-2" section
  in `docs/crates/dreamvm-jit-cranelift.md`: (1) more cheap leaf cohorts
  (`IsReference`/`IsPort`/`IsFunction`/`IsBitstring`/`IsBoolean`, then
  arity-shaped `IsTaggedTuple`/`TestArity`/`SelectTupleArity`) -- shim +
  arm + equivalence test each, NO scheduler wiring; (2) data-access opcodes
  (`Get*`/`Put*`) -- need alloc shims that touch the GC; (3) **GC
  safepoints** -- the per-basic-block stack-map decision is recorded but
  NOT emitted; prerequisite for any allocating/non-leaf JIT and the
  largest correctness gap; (4) reduction accounting (the entry below);
  (5) inter-function calls (`Call*`) -- first scheduler-integration
  increment, needs JIT->JIT ABI + JIT->interp trampoline + yield-safe
  suspension; (6) scheduler hot-loop integration (hotness counter, tiering
  policy, `unsafe-jit` in a build with ADR-0009 evidence). **DEFER per ADR
  0017/0018: NOT the Gate-2 critical path.** The measured residual is
  interpreter-dispatch-shaped (switch-vs-threaded-code) + X-reg footprint,
  both below the JIT and ahead of Tier 2 in priority; a Tier 1 shim JIT
  still pays the boxed-term/shim-call cost per op. Steps 1-2 are
  worthwhile cheap readiness investment; steps 3-6 are large and gated on
  the trigger.
- **IR instruction-count lever (Move elimination / operand
  pre-resolution) -- ASSESSED, NO SAFE WORK (ADR 0018).** ADR 0018 names
  this as a shovel-ready stable-Rust dispatch lever ahead of the JIT
  (fewer instructions lowered == fewer dispatches). Assessed in
  `dreamvm-ir`: **no safe elimination exists on the real corpus.** erlc's
  SSA pipeline already runs liveness-driven copy/dead elimination
  (`ssa_opt_live` -- repeatedly -- plus `ssa_opt_cse`/`ssa_opt_dead`, then
  `beam_ssa_pre_codegen`/`beam_trim`; OTP `lib/compiler/src/`), so the
  bytecode DREAM lowers carries no redundant moves. A full-corpus scan
  (164 modules, ~20k instrs, ~3k `Move`s) found 0 self-moves and 0 safe
  dead-dst moves; locked in as a regression test
  (`safe_move_elimination_opportunities_are_zero_on_the_real_corpus`,
  with a non-vacuity companion). Operand pre-resolution is already fully
  exploited (`Operand` is a 2-variant enum read by a single match +
  register index; atoms/BIFs/literals pre-resolved; labels via the dense
  `LabelOffsets` array -- the "A3" win). Safety note for any future
  reactivation: the flat-stream `label_offsets`/`line_map` are
  offset-keyed (removal must rewrite them), and many ops read X regs
  IMPLICITLY (`Send`, `Apply`/`CallFun`/`PutTuple`/`Raise`) so a
  named-operand-only liveness check is unsound. Reactivates only if a
  loader/erlc change reintroduces redundant moves (the regression test
  goes non-zero). Full write-up: `docs/crates/dreamvm-ir.md`
  ("Move-elimination assessment"). The encoding axis (superinstructions) was
  attempted and reverted (see the next entry) and switch->threaded dispatch is
  NO-GO (`docs/design/threaded-dispatch-feasibility.md`), so the ADR-0018
  interpreter dispatch levers are now exhausted -- the residual is a Gate-2
  design decision, not a fresh lever.
- **Superinstruction dispatch-encoding lever (ADR 0018, encoding axis) --
  ATTEMPTED, REVERTED, CODEGEN-BOUND NO-WIN (2026-06-14).** ADR 0018's
  highest-priority interpreter dispatch lever. Pair-frequency analysis (a
  throwaway thread-local adjacent-opcode-pair profiler over the real
  fib(28) and list_walk(2000) `.beam` fixtures driven through
  `call_function_with_policy`) found the dominant fusable pair on the
  compute-bound path is **`move; move`** (~9.1% of fib's adjacent pairs;
  `move` singles ~18.2% of all fib dispatches -- the OTP compiler emits
  back-to-back arg-shuffle moves before every recursive `call`, e.g. fib's
  `move X0,Y0; move X1,X0`). Markers (`Label` ~18.2% + `Line` ~4.5%) are
  even more frequent but are metadata no-ops whose fusion would touch
  reduction accounting, out of a pure-encoding lane. Implemented the fusion
  as an **in-dispatch lookahead** inside `op_move` (no new IR enum variant,
  so no out-of-scope `dreamvm-ir` edit): after a `move`, peek the next
  instruction and, if it is also a `move`, execute it in the same dispatch
  turn (charging its reduction so `fcalls` stays bit-identical). It worked
  *by construction* -- the profiler confirmed fib's total dispatches fell
  11.31M -> 10.28M (~9.1%) and every `move->move` pair collapsed -- and all
  behaviour suites stayed green (interp 300 + oracle 2; sched; dreamvm 64;
  both flip states; real `.beam` C-BEAM oracles = the ADR-0008
  behaviour-preservation proof). **But wall-clock REGRESSED the headline
  fib bench under `--features unsafe-arena`: fib28 +8% to +19.5%
  (p<0.05, reproduced)**, while list_walk improved ~7%. An `if let`
  pair-only variant regressed fib even harder. This is the same
  irreducible inlined-hot-loop codegen sensitivity documented for C12/C13
  and the boxed-`Result` attempt: `op_move` is inlined into `run`'s ~70 KB
  hot loop, and the added lookahead branch perturbs LLVM's layout of the
  call-bound path by more than the saved dispatches buy back. A 9.1%
  dispatch-count REDUCTION produced a wall-clock LOSS. Per the lane's
  measure-driven discipline (no-win => revert), the working tree was
  restored byte-identical to baseline. **Lesson:** dispatch-count is not a
  proxy for wall-clock in this codegen-fragile loop; the encoding axis is
  closed for the interpreter. switch->threaded dispatch (`become`/`musttail`)
  -- the one remaining ADR-0018 lever that could restructure the loop itself --
  was then probed and ruled NO-GO (nightly-only + compiler-crash-flagged AND
  measured ~1.4-1.8x slower on DREAM's `&mut Dispatcher` shape;
  `docs/design/threaded-dispatch-feasibility.md`). With the encoding axis
  closed and threaded dispatch NO-GO, the v0.6-scoped interpreter dispatch
  levers are EXHAUSTED -- the residual is the Gate-2 design decision (reframe
  vs re-architect; v0.6-readiness-audit ESCALATION box). Full write-up:
  `docs/crates/dreamvm-interp.md` ("Superinstruction encoding lever").
- **JIT reduction accounting (Tier 1)** -- correctness item
  (currently 0 reductions = JIT can spin infinitely). **IN, not
  CONTINGENT** despite living in JIT scope.
- **JIT `BifReturn::Trap` shim correctness** -- correctness; same.
  **IN.**
- **X-register file scale / per-process memory floor -- LEVER DE-TRIGGERED
  (no longer footprint-justified).** The per-proc RSS gap was paid down from
  ~174 kB to ~4.0 kB (~70x -> ~1.7x C BEAM) by sharing the global `BifTable`
  via `Arc` (was a ~126 kB per-process deep clone) plus lazy X-bank allocation
  (initial 16 slots, grow on demand, capped at 1024). The remaining (heavier)
  OTP-faithful lever -- a scheduler-shared X-register array save/restored at
  the park/resume context switch (OTP's `ErtsSchedulerData.x_reg_array` /
  `arg_reg`) -- and narrow-`Term` NaN-boxing stay available, but the trigger
  is now the spawn-TIME axis (ring), NOT memory: at ~4.0 kB/proc (~40 MB at
  10k procs, well below the 32 kB floor estimate) the footprint case is gone.
  Authoritative measurement: `docs/process/perf-bar-current-2026-06-14.md`.
- **CATree ETS backend.** Trigger: concurrent ETS contention
  appears under multi-scheduler.
- **Lock-free atom-table read path** (hazard-pointer). Trigger:
  atom intern throughput in profiles.
- **HAMT transition for maps > 32 entries.** Functionally correct
  today; performance diverges on large maps. Trigger:
  Phoenix.Presence with many users in perf bar.
- **`decentralized_counters` for ETS.** Trigger: counter contention.
- **TLS session resumption.** Correctness-acceptable; trigger:
  high-connection-rate deployment.
- **Acceptor pool single-mutex.** Phase 6.2 fix deadlock; scale-out
  remains. Trigger: load characterisation.
- **Per-pool GC variation.** Trigger: pool-policy diversity in
  scheduler design.
- **`unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-mailbox-
  linked-list`.** Per ADR 0009: feature-gated, default off, requires
  criterion evidence >=20% improvement on a realistic workload.
- **`compile_pattern/1` perf-bar measurement** -- the Aho-Corasick
  implementation is in; measure against the bar when the perf
  sweep runs.
- **Streaming / mmap `.beam` load path.** Trigger: load time in
  benchmarks.
- **`SelectVal` Box<[...]>** vs Vec. Trigger: criterion data.

## Perf-bar measurement infrastructure -- remaining rigs

The exact C-BEAM-relative compute/memory harnesses
(`scripts/perf-throughput.sh`, `scripts/perf-spawn-rss.sh`) exist; the
authoritative post-flip verdict and per-workload levers live in
`docs/process/substrate-progress-post-n3.md` and the v0.6 readiness
audit. The ETS-contention, multi-scheduler-contention, and cold-start
criterion rigs have landed (`crates/dreamvm-ets/benches/ets_ops.rs`,
`crates/dreamvm/benches/sched_contention.rs`,
`crates/dreamvm/benches/cold_start.rs` -- see the bench header for how to
run + which trigger/bar each informs; pointer also in
`docs/stewardship/performance-bar.md`). The cold-start rig measures the
Class-4 boot-to-ready latency (bare scheduler-init floor vs full OTP
kernel boot to ready: kernel_sup + code_server + file_server_2 up);
run it with `cargo bench -p dreamvm --bench cold_start`.

The **Class-3 distribution-throughput rig**
(`scripts/perf-dist-throughput.sh` + the `dist_storm` driver
`crates/dreamvm-cli/examples/dist_storm.rs` + the in-process codec floor
`crates/dreamvm-etf/benches/dist_codec.rs`). It measures DREAM's dist
client (msgs/sec, RTT p50/p95/p99) against a C-BEAM `erl` responder,
with a C-BEAM `erl` rpc loop as the baseline -- the ratio is the
Class-3 bar verdict (small leg measured ~1.15x, within 1.5x). It feeds
the dist arm of the JIT-Tier-2 evidence + the Class-3 regression gate.
Two findings it surfaced: the outbound-fragmentation 64 KiB defect (now
fixed in erly's shared codec + proven green by
`crates/dreamvm-distribution/tests/dist_fragmentation_wire_format.rs`)
and the bare-daemon-runs-no-rex responder bound (both recorded in
`docs/design/remaining-perf-rigs.md` Section 1.7). The remaining
perf-rig work that still gates CONTINGENT triggers:

- **Dist-throughput large leg vs live C BEAM** -- run
  `scripts/perf-dist-throughput.sh` with `PAYLOAD_LARGE >= 65536`
  against a live C BEAM peer to confirm the throughput rig completes
  across the fragmentation boundary end-to-end (the wire-format
  correctness is already proven by the regression test + erly's OTP
  differential; this is the live-peer-rig leg).

- **Dist small-msg throughput -- straddle reframed, lever measured +
  rejected (2026-06-14).** The small leg is NOT a stable ~1.6x miss: a
  re-measurement put C/D at 1.18x-1.77x, median ~1.45-1.47x,
  host-noise-dominated (sibling load) -- on the bar boundary, not below
  it. The intuitive "per-message encode/copy" lever was implemented on
  the erly branch `perf-dist-small-msg-zerocopy`
  (`Connection::send_into` eliminating the fresh-Vec-then-copy into
  `write_buf`, plus a reused inbound read buffer replacing the per-poll
  4 KiB `BytesMut`; wire bytes byte-identical, erly tests green) and an
  **interleaved A/B (6 passes each) showed NO movement (C/D 1.47x both)**.
  The 8-byte RTT is dominated by the async round-trip machinery (oneshot
  channel-hop + `select!` driver loop + read/write syscall count, p50
  ~16 us), not encode allocations. `dreamvm-distribution` has no leverage
  (its `DistTransport` is a pass-through into the erly dist-client stack).
  The actionable lever is therefore ERLY-OWNED (async RTT path) -- routed
  below; the zero-copy cleanup is preserved on its branch but not merged
  (it does not move this bar). See
  `docs/process/perf-bar-current-2026-06-14.md` Section 4.

- **Phoenix-under-load load rig** (Class-1) -- blocks the HAMT large-map
  trigger + the X-register-scale trigger + the Class-1 bar. Specified in
  `docs/design/remaining-perf-rigs.md` Section 2 (setup, workload,
  measurement, bar thresholds + triggers, and the MANDATORY
  resource-guard discipline -- `systemd-run MemoryMax` + bounded counts +
  timeouts, because the dispatch cliff makes heavy runs a box-killing
  runaway risk). A standalone release-readiness-walk script, not
  `just preflight`. **BUILT + DEEPENED 2026-06-14** -- the rig exists
  (`scripts/perf-phoenix-liveview-load.sh`, 4 modes) and the numbers are in.

- **Class-1 SATURATION lever -- the dominant new Gate-2 application FAIL
  (2026-06-14).** The deepened Class-1 rig's `saturation` mode (a pipeline
  of in-flight ping/pong requests per client) shows DREAM **~52-70x slower**
  than C BEAM on saturated throughput (DREAM ~1870 rt/s vs C BEAM
  ~98k-131k rt/s, rock-stable across runs) -- the SAME order as the
  fib/sieve dispatch microbenches. The synchronous `pingpong` mode PASSES
  (~1.0x) only because it is latency/RTT-bound and never saturates the
  server. **This is the load-bearing finding: the interpreter dispatch
  cliff DOES carry into the real application path once the workload is
  throughput-bound, not just RTT-bound.** The lever is the SAME one
  `perf-bar-current` names for fib/sieve/ring: dispatch-encoding / IR
  instruction-count reduction + the per-message mailbox/copy path -- NOT
  the JIT. The Class-1 `fanout` mode (PubSub broadcast amplification,
  1 publish -> N LV diffs) is a more modest ~2-3x, the within-reach part of
  the same dispatch+copy lever. See
  `docs/process/perf-phoenix-liveview-load-2026-06-14.md`.
- **Class-1 fan-out envelope residual is DISPATCH-bound, not copy-bound
  (2026-06-14).** Re-measured after the large-binary message-copy share +
  the `copy_into` immediate fast path: fan-out and saturation moved by ZERO
  within noise. The fan-out payload is below the 64-B on-heap-binary share
  cutoff (the broadcast is the tiny tuple `{:bump, 1}`, the LV diff a sub-64-B
  on-heap binary, both copied inline) and saturation carries no binaries; the
  per-delivery residual is interpreter re-render + diff + serialize + N
  scheduler hand-offs -- pure dispatch. The copy lever (a huge absolute win)
  is spent for this payload size; closing fan-out/saturation needs the
  dispatch-encoding / IR-count lever + scheduler/mailbox.
- **Class-1 large-payload fan-out follow-up (crate-source, owed).** The
  Phoenix load rig (`scripts/perf-phoenix-liveview-load.sh` + `ws-load-client`)
  has no `--payload-size` knob, so it cannot exercise the LARGE-payload fan-out
  shape (big assigns / large JSON frames) where the large-binary message-copy
  share IS the correct fix. Add a payload-size knob to the driver so the rig
  measures the share-eligible fan-out shape (crate-source, not docs).
- **Class-1 measurement gaps (rig follow-ups).** browser render has no
  headless browser; cross-node fan-out/presence is measured single-node only.
  Each is a rig-extension, not a Gate-2 lever. (The Tracker `down_replicas/1`
  heartbeat crash that previously blocked presence churn was the cross-module
  HO-BIF tail-call dispatch bug, fixed 2026-06-14 -- see
  `docs/process/tracker-presence-investigation-2026-06-14.md`; guarded by the
  `cross_module_ho_fun` regression test.)

---

# ERLY-OWNED -- IN SCOPE (do it in erly worktrees)

erly-side work is now IN SCOPE (see Classification). **Flow:** one isolated
erly git worktree per chunk (off erly `main`), `just gate`+`just preflight`
green there, merge to erly main ONLY when verified, THEN `cargo build` the DREAM
consumer to confirm the seam. APIs must land in erly main FIRST before DREAM
references them (path-dep to the same checkout; the prior `+pc` attempt failed
by referencing an erly API before it existed). DREAM consumes erly via path deps
to `~/projects/erly` -- a broken erly main breaks every DREAM build.

**ACTIONABLE erly frontier (scoped 2026-06-19, all verified-open in erly source):**
- **Wave 1 (self-contained leaves, no DREAM change):** DONE 2026-06-19. The
  `.boot` `$ROOT`/`$<Var>` resolver shipped to erly main as
  `erly_boot_script::resolve_paths(lookup)` (sans-io, OTP `init.erl::fix_path`
  parity). DREAM-side consume is gated on the daemon populating
  `CodePathSources::boot_paths` (today empty -- see
  `dreamvm-code-server/src/boot.rs::path_dirs`); not dead-code-wired until a live
  consumer exists. (The `list_dir` leaf was a non-issue -- already OTP-faithful.)
- **Wave 2 (additive erly API + trivial DREAM consume; erly-first ordering):**
  - **`+pc unicode` `~p` printable-range wiring** -- the erly-io-lib latin1
    default is DONE on main (`as_printable_codepoints` + `is_printable_latin1`,
    oracle-backed; `[256]`->`[256]`, `[233]`->`"e-acute"` confirmed vs OTP). The
    unicode-range path exists but is unreached: write.rs notes "No consumer wires
    `+pc unicode`." RESIDUAL = thread a `PrintableRange::Unicode` selector from a
    DREAM `+pc unicode` flag into `print_single_line`. M/S, erly API tweak +
    DREAM flag consume. (A prior `fix-printable-latin1-range` branch was discarded
    2026-06-19 -- superseded by main's split.)
  - **Obsolete `Atom`-chunk signal** -- `erly-beam-format::iff::decode_atom_table`
    (silently falls back to the legacy latin-1 `Atom` chunk; surface it as a
    `BeamError`/enum-flag so the DREAM loader can reject like C BEAM
    `BEAMFILE_READ_OBSOLETE_ATOM_TABLE`). S/S.
- **Wave 3 (ownership/API design, then mechanical DREAM swap):**
  - **`erly-crashdump` public `CrashDump` builder** -- add an owned/builder
    constructor (today reader-output-only via `from_bytes`), then DREAM swaps
    `dreamvm-logging::emit_text` -> `erly-crashdump-encode` (fence guards
    non-regression). M (the lifetime/ownership design is the work; 1.0 candidate).
- **Wave 4 (the seam -- design-first):**
  - **`file_io_server` device `get_until`** -- `erly-file-host-core::device::io_request`
    has no `get_until` arm; it needs to APPLY an Erlang `{Mod,Fun,Args}` tokenizer,
    which the sans-io device cannot do -> add a request/response shape that
    SURFACES the tokenizer-MFA + buffered data to DREAM to apply via interp.
    HIGHEST DREAM-value (the Chain-A native-host front-door blocker; retires the
    OTP `file_server` boot child + `dispatch_file_bif` intercept) at HIGHEST
    risk. L, coordinated erly+DREAM, design pass first.

**NOT erly-side work (don't redo):** `rpc:call/4`/`:erpc` (erly state machine
already done; DREAM wires `erly-rpc-tokio` into `dreamvm-distribution`); the
profiling collectors (`fprof`/`eprof`/`msacc`/`cprof`/`cover` crates already
exist in erly; DREAM consumes into a future `dreamvm-bif-runtime-tools`); the
dist small-msg zero-copy (perf, not functional -- on erly branch
`perf-dist-small-msg-zerocopy`); `net_kernel:dflag_unicode_io` (deferred, no
consumer); map `~p` order (not a bug).

Below: the routing map (OTP feature -> erly crate). When v0.6 surfaces a gap
not in the frontier above, route to erly + scope it as a worktree chunk.

- `:erpc` / `rpc:call/4` -> `erly-rpc-tokio`.
- **Dist small-msg RTT lever** -> `erly-rpc-tokio` / `erly-erldist-tokio`.
  The Class-3 small-msg bar straddle (median ~1.46x) is bound by the async
  round-trip machinery, NOT encode allocations (measured -- see the
  perf-rig section above). The lever is the dist-client RTT path:
  the per-call oneshot channel-hop + `select!` driver-loop scheduling +
  read/write syscall count per round-trip. The zero-copy encode cleanup
  (`send_into` + reused read buffer) is on the erly branch
  `perf-dist-small-msg-zerocopy` (sound, wire-identical, tests green) but
  does not move the bar; merge it on its own efficiency merits via the
  erly gate/pool, not as the small-msg fix.
- `.boot` `$ROOT` resolution -> `erly-boot-script`.
- `:fprof` -> `erly-fprof`, `erly-fprof-tokio`.
- `:eprof` -> `erly-eprof`, `erly-eprof-tokio`.
- `:msacc` -> `erly-msacc`, `erly-msacc-blocking`, `erly-msacc-tokio`.
- `erl_crash.dump` generation -> `erly-crashdump`.
- `release_handler` scaffolding -> `erly-release`.
- Cluster ops primitives -> `erly-cluster*`.
- `erly_symbols::Pid` atomicity -> `erly-symbols`.
- `system_info` / `process_info` cross-node primitives ->
  `erly-system-info*`, `erly-process-info*`.
- `port_info` cross-node -> `erly-port-info*`.
- `sys` module host -> `erly-sys*`.
- `net_kernel` host -> `erly-net-kernel*`.
- `global` / `global_group` host -> `erly-global*`.
- `persistent_term` primitives -> `erly-persistent-term*`.
- Pure-Rust OTP-service convergence (`NodeSubstrate` seam) ->
  `erly-node-substrate`, `erly-node-substrate-conformance`,
  `erly-supervisor*`, `erly-genserver*`, `erly-app-runtime*`.

Verify erly-prep before consuming new erly surface (check erly's
`docs/process/plan.md` *Last completed* or erly `main`).

---

# v0.6-OUT -- explicitly out of scope

Named here so a cold pickup sees what we declined. Not deferred;
permanently out of v0.6.

- **Multi-tenant primitives.** Per-tenant atom partitioning, ETS
  quotas, reduction budgets, sandbox policies, audit log.
- **WASM, embedded microcontroller, unikernel.**
- **DREAM-specific OpenTelemetry stack.** Telemetry handlers fire
  correctly per BEAM contract; new DREAM-shaped surfaces are out.
- **C NIF ABI compatibility.** Curated Rust reimplementation
  remains the strategy; per-NIF surface ships as needed.
- **Reimplementing every OTP module from scratch.** DREAM consumes
  the OTP `.beam` files where possible; native fast paths only
  where measured.
- **`gen_sctp:*`** unless a consumer appears.
- **wxErlang GUI bindings.** Headless only.
- **`mFn:M:F/A`** for proprietary VM extension hooks.

Reclassified from OUT to CONTINGENT (the "no consumer" deferral
didn't hold up to scrutiny):

- **`:mnesia`** -- CONTINGENT (trigger: any application using
  mnesia for state).
- **`:ssh` + `:ssh_sftp`** -- CONTINGENT (trigger: any operator
  who wants SSH-based introspection or any application using SSH).
- **Atom GC** -- CONTINGENT (trigger: production node with long-
  running adversarial input). Default `+t 1048576` limit is real
  and breachable.
- **Adversarial bytecode hardening (single-tenant resilience).**
  CONTINGENT (trigger: any production deployment loading bytecode
  from non-trusted sources). Multi-tenant isolation is out; basic
  resilience against a misbehaving `.beam` is not. Per
  `resilience.md`: "DREAM is user-facing infrastructure; a crashing
  VM is worse than a typed error."

---

# Research threads (dispatch as backlog thins)

When `plan.md` *Now* + *Up next* + the regular backlog above are
exhausted, dispatch a research thread BEFORE declaring done.
Each is a named lead that surfaces net-new backlog entries.

## 1. Stdlib coverage sweep
Enumerate every module + exported function in OTP 29.0.1 stdlib
(`erts/preloaded/`, `lib/stdlib/`, `lib/kernel/`). Cross-check
against DREAM's coverage. Surface unmet entries.
Trigger: anytime; cumulative.
First sweep landed 2026-06-12: findings in `## Stdlib BIFs / Stdlib
coverage gaps (2026-06-12)` above. The 2026-06-20 campaign swept
`file`/`unicode`/`re`/`zlib`/`net_kernel`/`mnesia` (+ binary, string,
math, ETF, integer/bitop, term-ordering, ets, bit-syntax, lists, maps,
crypto, ssl, timer, decode_packet, inet_db, dets, logger, eldap, snmp,
diameter, megaco, ftp, tftp, xref, dialyzer, json, etc.). The 2026-06-21
campaign swept `filename`, `sasl`/`release_handler`, `observer`
(`observer_backend` headless path), `runtime_tools` (`dbg`, `scheduler`,
`msacc`, `system_information`). All clean; one deferred:
`system_information:load_report/0` crashes the boot-driver watchdog
(Gate-2 perf wall -- `erl_parse` 400x slower than OTP JIT; gen_server
path itself works). No modules remain NOT-YET-SWEPT at per-BIF
resolution in this thread.

## 2. Tooling persona empirical loop
Install DREAM via mise. Run a BEAM developer's first-day flow:
`mix new myapp`, `mix deps.get`, `iex -S mix`, `mix test`,
`mix release`. Surface every break.
Trigger: after compat-binary phase lands; rerun on each iteration.

## 3. Observability smoke test
Attach `observer_cli` to a running DREAM node. Surface every
introspection BIF that errors or returns wrong shape. Repeat for
`:dbg`, `:recon`, `:fprof`.
Trigger: after the observability surface lands; rerun on regressions.

## 4. Phoenix-feature empirical loop
Drive the next Phoenix feature trace: channels, sessions, ecto /
dbconnection, presence under heavy churn. Surface the next BIF cliff.
First investigation round landed (`docs/process/phoenix-feature-investigation.md`).
Trigger: after each previous round lands.

Round 2 landed 2026-06-14 (acceptance lane). Net-new coverage, all
differential vs OTP 29.0.1, real app + real `curl` clients, no mocks:
- **HTTP/2 over TLS** (`crates/dreamvm-acceptance/tests/http2.rs`):
  server-side ALPN negotiates `h2` end-to-end (WORKS, proven). The
  HTTP/2 *request* is BLOCKED by the interp sub-byte `bs_match`
  fall-through bug (see `## Interp correctness (P0)`); the test asserts
  ALPN and documents the request blocker as a pending state that
  auto-tightens once the interp fix lands.
- **Plug pipeline + Phoenix.Router** (plain JSON API, non-LiveView),
  **Jason encode + decode** (Plug.Parsers round-trip), **Telemetry**
  (attach + execute + handler counter), **Task** async/await, and
  **DateTime/Calendar** -- all WORK, byte-identical to C BEAM
  (`crates/dreamvm-acceptance/tests/phoenix_features.rs`). New app
  modules: `FeatureController`, `FeatureMetrics`, `/api` routes.
- **Crash / 500 path**: a deliberately-crashing controller action
  yields HTTP 500 and the listener survives subsequent requests --
  matches C BEAM (same test).
Surfaced gaps: the P0 interp bit-match bug (above) and
`dream elixir <script>` on-the-fly compile (under `## Stdlib BIFs`).

Round 3 landed 2026-06-22. Broad differential sweep (~25 surface categories)
vs OTP 29.0.1 + Elixir 1.20.0-rc.6, single-node, BIF-level probes. Net-new
coverage (full probe list in `## BIF surface gap-fill` and `## Crypto API
surface`):
- **`decode_packet` unknown-header title-casing (FIXED):** raw wire bytes
  passed through unchanged instead of title-casing; now fixed with
  `http_header_title_case`. 4 new tests. (See `## BIF surface gap-fill`.)
- **PASS -- all other surfaces:** Phoenix.PubSub subscribe/broadcast,
  Phoenix.Presence track/untrack/list (churn to 20 processes), Phoenix.Channel
  join/push, Plug query string parsing (duplicate keys, empty values, encoded
  chars), Plug.Conn header casing, chunked transfer encoding, GenServer,
  Supervisor, ETS (set/bag/ordered_set, select/match, update_counter), Registry,
  Task/Task.Supervisor, Process (monitor/link/send_after/trap_exit), Jason
  encode/decode, `binary.encode_hex/decode_hex`, `base64.encode/decode`,
  `crypto.hash` (SHA/MD5), `Enum.group_by/chunk_every`, `Map.merge/3`,
  `:ets.select/2` match specs, `Process.monitor` + `{:DOWN,...}`,
  `System.system_time/monotonic_time`, `Plug.Crypto.MessageVerifier` (including
  cross-VM token compatibility), `:erlang.term_to_binary/binary_to_term`
  round-trips (maps compare equal despite ordering differences), `phash2` of
  maps (XOR-fold is order-independent, matches OTP exactly).
- **Known non-bugs confirmed:** Map key iteration order (`Map.keys/1`) differs
  from OTP for atom-keyed maps (lexicographic vs atom-table-index), but is
  documented as acceptable in the map-ordering note below and `phash2` is
  immune. `term_to_binary` of atom-keyed maps produces different bytes from
  OTP in theory, but Plug.Crypto tokens are cross-VM compatible (the binary
  encodes order explicitly; decode rebuilds faithfully).

Round 4 landed 2026-06-22. Mix/Elixir empirical loop vs OTP 29.0.1 +
Elixir 1.20.0-rc.6, single-node, real hex deps (jason 1.4, decimal 2.1).
- **PASS -- broad surface:** `mix deps.get`, `mix compile`, `mix test`
  (20/20 including async, on_exit, assert_raise, capture_io,
  capture_log, start_supervised, @tag/@moduletag exclusion, doctests),
  `mix format --check-formatted`, `mix run -e` (single-line), GenServer/
  Supervisor/DynamicSupervisor lifecycle (restart, kill/restart),
  Registry (unique), Application env (put/get/delete/fetch_env!),
  Stream (filter/map/take/iterate/unfold), Task.async_stream,
  Process dictionary (put/get/delete/get_keys), :io.format / :io_lib,
  DateTime/NaiveDateTime, term_to_binary round-trips, binary_to_atom,
  :code.all_loaded, timeout patterns (receive after, GenServer timeout).
- **Confirmed divergences (filed above):** D1 (`elixir -e` multiline
  fails), D9 (`schedulers`/`schedulers_online` returns 1, ExUnit
  max_cases = 2 not 64), D28 (`erlang:halt` emits spurious
  `** (EXIT from #PID) normal` to stderr via monitor DOWN delivery).
- **Known non-bugs confirmed:** SortedMap atom-key ordering in JSON
  encode (`Jason.encode(%{name: ..., age: ...})` key order differs from
  OTP) -- already documented. String-keyed map output matches OTP.

Round 5 landed 2026-06-22. Ecto/DBConnection/data-stack + broader
Elixir data/concurrency empirical loop vs OTP 29.0.1 + Elixir
1.20.0-rc.6 (no SQLite NIF; pure-Elixir surfaces only -- ecto_sqlite3/
exqlite not in hex cache). 158-test Mix project at /tmp/dream_ecto_loop
(deps symlinked from jestation); all 158 pass on DREAM after fixes.
- **PASS -- broad surface:** Ecto.Schema reflection (fields/types/
  associations/embeds/schema_prefix), Ecto.Changeset (cast, validate_*,
  traverse_errors, apply_action, put_assoc), Ecto.Query AST (from/where/
  select/order_by/limit/offset/join/group_by/having/lock/distinct/
  fragment/subquery/union), Ecto.Multi (append/prepend/merge/error path),
  DBConnection mock-pool (checkout/checkin/execute/3-tuple return),
  `:queue` (all BIF ops), `:gb_trees` (balance/insert/lookup/to_list/
  from_orddict/largest/smallest), `:digraph` + `digraph_utils` (acyclic
  check, topsort, cyclic components), `:counters` + `:atomics` (inc/dec/
  add/cas/get/put/info), `:persistent_term` (get/put/get-all/erase/info),
  large binary message passing (1 MB, 10 MB, 50 MB across process),
  GenStage producer/consumer backpressure, Decimal arithmetic,
  Ecto.Type custom casts, `erlang:system_info/1` for garbage_collection
  / heap_sizes / schedulers / word_size / version / otp_release keys.
- **FIXED (committed on worktree branch):**
  - `erlang:system_info(heap_sizes)` returned `undefined` (missing arm);
    now returns the 137-entry GC table as an integer list matching OTP
    29.0.1 exactly. Fix: added `heap_sizes_slice()` pub fn to
    `dreamvm-gc/src/heap.rs`, re-exported, added `"heap_sizes"` arm in
    `dreamvm-interp/src/dispatch/runtime_system_info.rs`. Unit test added
    that spot-checks first, middle, and last entries against OTP oracle.
  - `dreamvm-gc` `NUM_HEAP_SIZES` was 138 (off by one). OTP 29.0.1 on
    64-bit stops the Fibonacci+20% growth table at `i=137` because
    `heap_sizes[138]` would exceed `max_heap_size = (1<<53)/8`. Fixed
    to 137; added `HEAP_SIZE_MAX_WORDS` const; oracle assertions added
    to existing `heap_sizes_table_matches_otp` test.
- **Open divergences (new):**
  - `erlang:system_info(procs)` raises `badarg` on DREAM; OTP returns a
    UTF-8 binary dump of all process states (`erl_bif_info.c` `am_procs`
    arm). Priority: low (diagnostic/observer only; no application code
    calls it). File under BEAM-compat system_info surface.
  - `erlang:system_info(check_io)` returns `[]` on DREAM; OTP returns a
    list of poll-set proplists (one per I/O poll thread: poll+epoll x3,
    with `name`, `primary`, `kernel_poll`, `memory_size`, `max_fds`,
    `active_fds`, `poll_threads`, etc.). DREAM's tokio I/O is not
    poll-set visible to the ERTS interface. Priority: low (recon_alloc /
    observer only). Stub with `[[{name, erts_poll}, {primary, epoll},
    {kernel_poll, false}, {memory_size, 0}, {total_poll_set_size, 0},
    {lazy_updates, false}, {pending_updates, 0}, {batch_updates, false},
    {concurrent_updates, false}, {fallback, false}, {max_fds, 0},
    {active_fds, 0}, {poll_threads, 0}]]` for shape-compat.
- **Confirmed pre-existing (not re-filed):** D9 (`schedulers` /
  `schedulers_online` returns 1); allocator tuple keys (filed in
  Observability sweep 2026-06-22).

Round 6 landed 2026-06-22. Phoenix LiveView deep wire protocol + channel
lifecycle empirical loop vs OTP 29.0.1 / Phoenix 1.8.7 / LiveView 1.1.30 /
Bandit 1.11.1, single-node. New test file:
`crates/dreamvm-acceptance/tests/liveview_deep_wire.rs` (9 tests, all PASS
after fixes).
- **PASS -- full LV wire lifecycle:**
  - `phx_leave` on LV socket: client leave acknowledged with phx_reply
    status "ok"; `phx_close` (from `{:socket_close,...}` to transport)
    arrives before phx_reply -- matches OTP message ordering (LV channel
    sends socket_close then reply to same transport_pid, FIFO).
  - `push_event` from `handle_event`: bundled in phx_reply
    `response.diff.e` array, NOT a separate frame. Matches LV V2 protocol
    (`phoenix_live_view/lib/phoenix_live_view/diff.ex` @events :e key).
  - `push_event` from `handle_info`: separate "diff" push with null ref,
    `{"e":[["name",{payload}]]}`. Matches LV V2 server-push path.
  - `push_event` + diff in same reply: counter diff AND events array both
    present in single phx_reply. Correct bundling.
  - `phx_error` on LV crash: `[join_ref, join_ref, topic, "phx_error", {}]`
    (both ref slots carry join_ref -- per `phoenix/lib/phoenix/socket.ex:834`).
    Correct behavior confirmed.
  - Phoenix heartbeat: null-ref heartbeat on "phoenix" topic acknowledged
    with phx_reply status "ok". Matches `Phoenix.Socket.heartbeat/1` path.
  - `phx_leave` on UserSocket Channel (non-LV): acknowledged correctly.
  - Rendered diff structure: `%{integer_key => dynamic, "p" => parts,
    "s" => fingerprint}` shape -- int keys for dynamic slots, "p" for
    static parts map, "s" for top-level fingerprint. All present.
  - Presence diff triggers re-render: second WS joining increments the
    present-count dynamic slot on the first WS's topic.
- **FIXED (committed in this round):**
  - `erlang:ref_to_list/1` raised badarg on Resource terms: see entry in
    `## BIF surface gap-fill (erlang module)` above.
- **Observations confirmed NOT divergences:**
  - `phx_close` before `phx_leave` reply: correct OTP ordering (LV sends
    socket_close then reply to same PID; socket processes them FIFO).

## 5. OTP-version-bump dry run
Run all DREAM tests against the next OTP minor; surface every
divergence.
Trigger: when the OTP bump becomes ripe (Phoenix-dep forcing).

## 6. Perf bar measurement sweep
Run the v0.6 perf workloads (Phoenix LiveView under load, ring/fib/
sieve/gen_server/ets compute, dist throughput, cold start) against
current main. Record numbers. First v0.6 criterion baseline landed
(`docs/process/perf-bar-baseline-2026-06-06.md`); ring, sieve, and
gen_server ping-pong criterion benches added.
Trigger: after substrate cleanups land; rerun on each substrate chunk.

## 7. Cluster ops smoke
Drive `release_handler` rolling upgrade across 3 nodes; net
partition + heal; node drain; dynamic add / remove. Plan doc at
`docs/process/cluster-ops-smoke-plan.md`. Remaining piece: full
release_handler end-to-end, gated on Chain A.
Trigger: after `release_handler` scaffolding + Chain A land.

### Sweep results

The 2-node `dreamvm-cli daemon` cluster sweep (connectivity, RPC,
distributed processes, pg, distributed-app placement, and the OTP
`global` nodeup map-Info exchange, resolver/locker handshake, and full
register/sync/whereis/registered_names convergence) is validated live
against real daemons and differential vs an OTP 29.0.1 `erl -name`
cluster. The forward cluster-ops backlog is the full `release_handler`
end-to-end smoke described above; the churn-survival and `global`
convergence gates stay in acceptance as regression coverage.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`. Cliff map +
empirical re-runs in `docs/process/rebar3-empirical-investigation.md`.

State: `rebar3 version`, `rebar3 new lib mylib`, and `rebar3 compile` run
green. Open blockers: none for `new` or `compile`. Forward surface: `shell`,
`eunit`, `ct`, `release` not yet exercised through the loop.

Use `REBAR_OFFLINE=1` to skip the inets/httpc dep-fetch cliff (not required
since the drain fix -- `rebar3 new` boots the inets tree cleanly now -- but
still useful for hermetic runs).

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime. Static dependency analysis landed at
`docs/process/dialyzer-empirical-investigation.md`; the launcher +
sequence + readiness in `docs/design/dialyzer-typer-compat.md`.
Trigger: after dialyzer scoping pass lands.

The dialyzer/typer drop-in (launcher + DT-1..DT-5: build PLT on DREAM,
analyze, typer source mode -- byte-exact vs C BEAM, both VMs) is verified;
the committed differential `crates/dreamvm-cli/tests/dream_dialyzer_diff.rs`
(`#[ignore]`d, minutes on the interpreter) covers DT-3 + DT-4. The only
residual is **DT-6 full-PLT perf** (CONTINGENT): the erts PLT build is
~525x C BEAM on the interpreter -- a cost boundary, not a capability gap;
it rides the Gate-2 dispatch lever, not a dialyzer-specific fix.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM. Empirical investigation landed
(`docs/process/ct-run-empirical-investigation.md`, archaeology;
superseded by `docs/design/ct-run-compat.md`).

The `ct_run` launcher (DT-CT-1) and the CT runtime blockers it surfaced
(native dist boot, application_controller `unset_env`, `integer_to_list/2`
radix-pad, boot-MFA group-leader, top-level/HO-callback trapping tail-call,
`erlang:append_element/2`, and the `io:format/3` function-form io_request to
pid devices) are all in place. C BEAM oracle re-captured 2026-06-15:
`ct:run_test/1` -> `{2,2,{0,0}}`. (The OTP `ct_run` CLI binary crashes early
in this sandbox -- `*** Terminating erlang` after "Common Test starting", a
no-tty `-s` shell artifact -- so `ct:run_test/1` is the authoritative C BEAM
oracle per the design doc.)

**Discovery sweep (2026-06-22):** DT-CT-1 GREEN, DT-CT-2 GREEN, DT-CT-3 GREEN.
The comprehensive `discovery_SUITE` (DT-CT-4, `dreamvm-cli` integration,
oracle `{5,3,{1,0}}`) covers all CT surfaces and confirms: init/end callbacks,
require'd config, ct:pal/log routing, ct:comment, ct:fail, crash, {skip,_},
groups, and per-testcase timetrap override + over-budget case. DREAM matches
OTP exactly. The timetrap reason-term divergence recorded at DT-CT-3 filing
(`failed: {timetrap_timeout,2000,[]}` vs OTP's `failed: timeout`) is FIXED:
the `process_info(Pid, [current_stacktrace, dictionary])` list-of-keys
cross-process form now works. The `ct_default_gl` stdout noise (filed below)
only manifests under rebar3, NOT in standalone `dream ct_run` -- verified.

Remaining forward work:
- **DT-CT-5**: runtime suite compile (shares `compile:file` prereq with typer
  DT-5 / dialyzer DT-2).
- **DT-CT-6**: distributed CT / hooks / cover -- deferred.
- Per-case HTML/content sanity (pass/fail pages, captured testcase IO) --
  not yet asserted in the acceptances.

## 11. Stress / soak
Run a representative Phoenix app for N hours under sustained mixed
load. Watch for memory leaks, FD leaks, process-table growth,
atom-table growth, signal-queue growth. Three gate durations (S1 1h,
S2 8h, S3 24h) and measurement metrics defined in
`docs/process/stress-soak-plan.md`.
Trigger: as v0.6 approaches readiness (S1 before each readiness-walk).

### VM-core soak empirical loop (fast companion to the readiness gate)
The full-Phoenix-cluster soak above is the readiness gate; this is its
fast VM-core companion. `scripts/soak.sh` drives sustained, varied churn
through the headless `dream run` path against committed `.beam` fixtures
(`soak_spawn_churn`, `soak_mailbox`, `soak_ets_churn`, `soak_gc_churn`,
`soak_closure_churn`, `ring`), diffing each workload's deterministic return
value against the mise-pinned OTP 29.0.1 and sampling peak RSS for leak
signal. Runs in minutes; no cluster needed. `SCALE=quick|full`.
Trigger: rerun on each substrate chunk + before each readiness-walk.

### Dist-churn + GC-dialyzer soak companions
Two focused soaks that target the memory-safety-batch shapes the VM-core
loop does not exercise:
- `scripts/soak-dist.sh` -- a real 2-daemon DREAM cluster (kernel+stdlib
  booted, embedded EPMD) under sustained inbound `global-converge` RPC +
  nodeup/nodedown churn for many rounds, asserting both daemons SURVIVE
  every round (the inbound-churn SIGSEGV + wakeup-loss wedge area) and hold
  RSS (leak check end-vs-baseline). The soak analogue of the committed
  `dreamvm-acceptance` `global_converge` survival gate, at heavier load.
  `ROUNDS=N`.
- `scripts/soak-gc-dialyzer.sh` -- the GAP-9/11/14 dialyzer-shape rootset
  path: drives the committed `ets_foldl_*` / `foldl_closure_env_test`
  fixtures through `dream run --pa <otp ebins>`, byte-exact vs OTP across
  many rounds + a `via_wrapper(N)` ladder forcing slot-boundary GCs
  mid-fold. `ROUNDS=N`, `LADDER=...`.
Trigger: rerun with `soak.sh` on each substrate / GC / dist chunk.

## 12. Migration documentation smoke
Walk the BEAM-user-to-DREAM migration path with the
`docs/dream-toml-schema.md`, `docs/mix-release-guide.md`,
`docs/operator-observability.md`. Surface every doc gap.
Trigger: pre-1.0 sweep.

---

# Methodology / cross-session observations

Design lessons that should bias future decisions. Reference material,
not work items. (Dispatch / worktree / integration lessons live in
`orchestration.md`, not here.)

- **Bias substrate-decision-time toward smoke-test discipline.**
  `docs/process/smoke-test-discipline.md` is underused. "If I move
  trap state onto Process, what does a Phoenix-dev persona see
  differently?" pulls UX concerns earlier than the empirical loop.
- **Multi-scheduler-readiness audit on each substrate change.**
  Every substrate refactor asks: "would this be different if I knew
  multi-scheduler was coming v0.6?" Bias the simpler refactor that
  way.
- **Minimal-daemon test rigs.** A minimal-daemon harness that
  exercises the run-loop + a single trapping BIF + dist accept
  without booting LiveView catches substrate bugs in minutes.
- **Re-examine the BIF intercept-vs-auto-load boundary.** Each
  intercept (ssl, gen_tcp, logger, io) is a future divergence risk.
  Intercept fewer things; lean on auto-load + trap substrate.
- **Intercept-shadows-real-code is recurring design debt.** Each
  new intercept declares its trigger-to-remove in the comment; each
  removal measures the boot stays green after.
- **Intercepts can mask MISSING FIXTURES.** Before deferring an
  intercept removal as "blocked on substrate," try removing against
  a test VM with the OTP modules the intercept would call preloaded.
- **"No internal consumer yet" is not a valid deferral reason for
  BEAM-compat behaviour.** The audience is `.beam` files compiled
  by real Erlang / Elixir / Gleam, not DREAM's own roadmap.
- **Sync `Handle::block_on` in a BIF body is a substrate smell.**
  Freezes every other BEAM process. For sync syscalls, use
  `std::net`; for genuine async, use `trap_io`.
- **Wholesale rewrites must port forward existing fixes.** Any
  non-trivial rewrite that touches the same surface as a recent
  load-bearing fix should grep for the fix's symbols before
  submitting; the fix's commit should land a unit test that pins it.
- **Bad-BIF-in-supervised-process cascade is a real diagnostic
  trap.** A symptom of "WS silent for 60s" can root-cause as a
  match-spec gap raising badarg 4 layers up in the supervision tree.
- **Test-fixture identity must be cluster-unique, not VM-unique.**
  Anything that crosses node boundaries must include `node()` or
  `System.system_time/1`; `System.unique_integer([:positive])` is
  per-VM.
- **LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses the
  channel auto-forward to WS.** Cross-node LV test assertions should
  target rendered diff content, not the underlying
  `Phoenix.Socket.Broadcast` shape.
- **Match-spec gaps surface as restart-loop crashes, not loud BIF
  failures.** Crashes inside gen_server hot paths get rate-limited
  by logger; symptoms look like flakes.
- **Backlog observations that name a divergence must be verified
  against OTP before action.** Several "X diverges from OTP"
  entries during prior sweeps turned out misdiagnosed; always
  cite the OTP source line before opening a fix chunk.
- **`ct_run_*_matches_c_beam_oracle` tests are `#[ignore]`d** (6 tests
  in `crates/dreamvm-cli/tests/integration.rs`). They spawn real CT
  daemon processes (each taking tens of seconds and multiple TCP ports)
  and flake under `cargo test --workspace` parallel load -- not a
  correctness regression, a resource-contention artifact. Run them via
  `cargo test -p dreamvm-cli --test integration -- ct_run --ignored`
  or `just acceptance`. To un-ignore them, either add `serial` test
  serialization (via `cargo-nextest` or a `std::sync::Mutex` gate) or
  move them to a dedicated acceptance binary run with `--test-threads=1`.
- **`dream_profiler_trace_diff` tests intermittently see EMPTY DREAM
  escript output** (`crates/dreamvm-cli/tests/dream_profiler_trace_diff.rs`:
  call_count / cprof / eprof diffs). The failure is always shaped
  `otp=<correct values> dream=<empty>` (e.g. `left: Some("2") right: None`)
  -- the call-count VALUES never diverge; the `dream escript` subprocess
  occasionally emits NO stdout at all (~10% rate, reproduces even at
  `--test-threads=1`). Running the same probe escript directly under
  `dream escript` reproduces the empty-output flake in isolation, so it is
  a `dream escript` boot/exit flake, NOT a profiler-correctness or
  call-count-pollution regression. Verified pre-existing on a pristine tree
  (HEAD with no source delta) during the K-B / KA-1 work, so it is
  unrelated to the lazy-timer keystone. Root-cause the empty-stdout escript
  exit (a halt(0) racing stdout flush, or a boot-pump exit before the
  io:format drains) and pin it; until then the profiling diffs are a
  flaky gate, not a deterministic one.

---

# Single-binary OTP bundle -- follow-ups + hardening (2026-06-24)

The embedded-OTP single binary SHIPPED (`dreamvm`, feature `embedded-otp`
default-on; see `docs/process/v0.6-keystones.md` is NOT where this lives -- the
design + status is in the auto-memory `project_single_binary_otp_bundle.md`).
Open items found during/after the build:

- **Elixir's own `.beam` is NOT embedded** (the elixir/iex/mix symlinks dispatch
  but Elixir stdlib is not self-contained). Follow-on: embed Elixir's beam for
  full `mix`/`iex` self-containment (Daniel scoped v0.6 to "OTP erlang code").
- **epp `-include_lib` materializes headers to a TEMP FILE** (epp opens non-raw,
  needs a `file_io_server` device, not a raw fd). Works, but a smell: per-include
  temp-file write + cleanup-on-kill risk. Follow-up: a proper in-memory
  `file_io_server` device backed by the embedded blob.
- **Tiny-exec-wrapper fallback** for filesystems without symlink support (the
  `dreamvm link` alternative) -- documented, not implemented.

# Multi-scheduler (N=CPU default) residuals -- v0.7 / follow-up (2026-06-24)

The N=CPU default SHIPPED after closing the cross-scheduler bug cluster
(5/5b/5c/5d/5e/5f/5g/5h + node-global is_process_alive + the process_info
request/reply primitive). Known residuals (detail in
`docs/process/v0.6-keystones.md` K-A):

- **io-strand / reader-starvation dispatch cliff** under HEAVY N>1 contention:
  the io-reply leg of the migration strand can lose a trailing `io:format` line
  (`dream_mnesia_deep_diff` flaked under full-acceptance load; retry-absorbed by
  real tests today). A real output-loss-under-load bug at the shipped default;
  v0.7 / chunk-8 (socket-resource migration) territory.
- **socket-holder steal-pin scaling ceiling.** 5h pins socket-resource holders
  NON-stealable (the v0.6-lite mitigation for the socket-migration hazard), so
  socket-bound work (connection handlers) cannot rebalance across schedulers --
  a serving-throughput ceiling at N=CPU until full socket-resource migration
  lands (chunk 8 / v0.7).
- **`suspend_process`/`resume_process` of a SIBLING-owned pid: unbuilt** at N>1
  (debugger-only). The cross-scheduler request/reply RESUME primitive now EXISTS
  (built for process_info); these need their own `Suspend`/`Resume` signal+ack
  on it. Small follow-up.
- **The test suite runs at N=2, never high-N.** The `cfg!(debug_assertions)`
  `DEBUG_TEST_PIN=2` keeps the workspace suite at 2 schedulers (exercises N>1,
  avoids the 32-thread fork-bomb). A bug that only manifests at HIGH N (16/32)
  would NOT be caught (the 32-thread host-SIGKILL during the chunk-6 probe was a
  hint). Worth a PERIODIC `+S {8,16,32}` sweep of the key suites.
- **Flake-gate accumulation audit.** The growing `#[ignore]`d daemon-spawn /
  cluster set is gated as "contention flake, passes isolated." The logger
  episode proved a gated "flake" can MASK a real deterministic bug (it was an
  N>1 is_process_alive crash, not a flake). Periodically RE-VERIFY each gated
  test is a true contention flake, not a masked bug. Root fix = the acceptance
  inter-test resource cleanup (filed under Test infrastructure).

# Standing background threads

Ongoing context; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probes at
  `crates/dreamvm/tests/phase{3,4,5}_*_boot.rs` are on the regular
  gate (un-ignored by Chain A infrastructure). They serve as
  regression guards for the OTP boot path.
- **Erly drift watch.** `../erly` changes under us; build breaks on
  upstream API drift are expected -- accommodate minimally on the
  dreamvm side, do not fix erly, route genuine erly concerns to
  the erly workspace.
- **North star (post-v0.6).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on `NodeSubstrate` seam) + DREAM's VM
  substrate. See ADR 0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`.

---

# Performance (Gate-2) -- dispatch-ratio residual is v0.7; one v0.6 lever open

Per the PRIORITY note at the top + ADR 0019/0020: the dispatch-bound
throughput RATIOS are v0.7 (the JIT/perf release), not a v0.6 task. v0.6's
perf bar is perceptible latency on real interactions (a REPORT, not a gate).
This section is the backlog's single pointer-home; detailed analysis +
path-to-parity live in the OWNER crate docs. Do NOT pull dispatch-ratio
levers ahead of parity; DO fix latency-correctness fidelity bugs (those are
v0.6, see the fidelity/perf line below).

> **SCOPE: the RATIO is v0.7, usability + fidelity are v0.6.** Deferred to
> v0.7 = *competitiveness* (within 1.5x of C BEAM / dev tools as FAST as OTP
> / the fib microbench). NOT deferred = (a) the dev-tool *usability floor*
> (boot completes in tolerable time + memory, no OOM, no hang -- a functional
> prerequisite of the drop-in compat-binary priority, CB-4u); (b) any
> scheduling / ordering / latency-CORRECTNESS *fidelity* gap (ADR 0020) --
> the newly-spawned-process starvation tail, mailbox ordering, monitor/signal
> timing, GC-pause latency spikes. A tool that OOMs or a scheduler that
> starves a runnable process is a v0.6 bug; a tool that merely runs slower
> than OTP is the v0.7 ratio.

**Reframed bar (ADR 0019/0020 -- DECIDED, no longer "reserved for Daniel"):**
the bar is per-workload-class and v0.6's commitment is perceptible LATENCY on
the real-application aggregate (Phase 0.5), not the dispatch ratios. The
dispatch-dominated proxies (fib + message-saturation + sieve + ring) are
tracked DIAGNOSTICS -- the oracle is BeamAsm-JIT (`emu_flavor=jit`), so the
comparison is interpreter-vs-JIT and 1.5x is structurally unreachable by any
v0.6-scoped interpreter lever. The dispatch cliff is ~26x/thread saturation,
~46x fib. The real dispatch closer (the type-specializing JIT) is v0.7.

- **State-residency dispatch (RESOLVED 2026-06-22; gate-5 met; banked for
  v0.7).** The experiment LANDED (`ip`/`fcalls` hoisted into register-resident
  loop-locals, writeback at boundaries via an inlined bridge): asm confirmed
  the per-iteration reload, and a quiesced interleaved wall-clock A/B measured
  a clean **~5% win on tight dispatch loops** (fib28 -4.8%, list-walk -5.3%,
  8/8 rounds) with NO regression elsewhere (ring -0.1% flat; gen_server within
  variance, 4/8 rounds faster). Banked v0.7-facing findings: (a) the
  interpreter had ~5% more road than "levers exhausted" implied, but (b)
  x-registers were left POINTER-RESIDENT (a `&mut self` borrow conflict) -- the
  next state-residency lever, and (c) ring being flat shows the boundary
  flush/reload bridge is not a general message-passing tax, so the remaining
  big dispatch gap is still the JIT's to close. Owner `dreamvm-interp.md`.
- **The dispatch cliff -- other cheap squeezes (owner: `dreamvm-interp.md`
  "Gate-2 dispatch performance").** Opportunistic, narrow, never close: sound
  exact-X-register rootset (~19% sieve, reclaims the C12-revert cost --
  needs an interp-lowering live-X source); reduction/yield-check batching;
  immediate fast-path tightening. EXHAUSTED + proven insufficient (do not
  re-attempt): IR move-elim (erlc pre-coalesces), operand pre-resolution
  (done), inline superinstructions (codegen-layout regression),
  switch->threaded dispatch (NO-GO: nightly + measured regression, see
  `docs/design/threaded-dispatch-feasibility.md`).
- **The real ceiling-raiser: the JIT -- v0.7 (owner: `dreamvm-jit-cranelift.md`
  "Current state -> Gate-2").** A tiered cranelift method JIT (GC stack
  maps, deopt, non-leaf call ABI, reduction accounting) that keeps unboxed
  values in registers is the only path to ~2-4x and the real dispatch-ratio
  closer. Multi-quarter; the v0.7 perf/native-code release (with NIFs +
  io_uring), NOT v0.6. JIT *correctness* items (reduction accounting /
  anti-spin / `BifReturn::Trap` shim) stay v0.6-IN independent of the perf
  defer. Design v0.7's NIF native-call ABI as ONE boundary with v0.8's
  Rust<->BEAM interop (ADR 0020).
- **Parallelism / R6 (owner: `dreamvm-sched.md` "Gate-2 parallelism").**
  DREAM scales negatively with cores on serving (static placement); R6
  (socket-resource migration so a process keeps in-flight async I/O across
  schedulers) is scaling-hygiene, NOT a per-thread-gap closer. Required
  before any "app workloads pass under parallel load" claim is honest.
- **Phase 0.5 -- the aggregate application latency rig.** The v0.6
  perceptible-latency confirmation (ADR 0019/0020) -- a REPORT, not a hard
  1.5x throughput gate. Full design, metric, attribution, and the sequenced
  work items live in the `## Phase 0.5 -- aggregate application latency gate`
  section under `# v0.6-IN`. Decided: geomean-of-per-class-ratios over the
  GATING real-app classes, gated at `+S1`, in-VM counter attribution; the
  synthetic dispatch proxies (fib, max-rate saturation) are report-only
  diagnostics and do not fire the anti-cliff. Their breach is the expected
  interpreter-vs-JIT floor -- the evidence that the JIT (v0.7) is the closer.

Scattered perf prose elsewhere in this file (the `## Substrate` R6
entries, the `## GC + reduction model` dispatch-match-tax entry) is
subsumed here -- those entries carry the per-site detail; this section is
the priority + the map.
