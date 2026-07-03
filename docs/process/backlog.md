# DREAM backlog

The durable v0.6 queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds
everything queued behind it.

**v0.6 CLOSED as a milestone gate (2026-06-30).** The five v0.6 gates
(ADR 0020) are met: no known incompatibilities, runs-anything-but-NIFs via
the symlinked interfaces, multi-node Phoenix LiveView with cross-node presence
(`just acceptance` 23/23 green), no fidelity regressions, and an empty
BEAM-shaped parity backlog. Perf is a REPORT not a gate (ADR 0020): the
application-latency aggregate rig was run 2026-06-30 and FAILS at +S1 as predicted --
the dispatch-ratio close (JIT) and the parallel-scaling close (R6) are v0.7,
not v0.6 blockers. v0.6 is an INTERNAL milestone gate, not a public release.

This file is now the **v0.7-and-beyond queue** plus the trigger-gated
CONTINGENT items and the permanent OUT-of-scope record. The v0.7 surface is
the perf release (the type-specializing JIT, the R6 scheduler-scaling lever,
NIFs, io_uring) + the standing differential-testing residuals. 1.0 follows
v0.6 per ADR 0007. See `docs/design/02-roadmap.md`.

> **PRIORITY (2026-06-15, sharpened by ADR 0020 2026-06-22): functional
> parity FIRST; the dispatch-ratio perf residual is v0.7.** The remaining
> work is dominated by Gate-1 functional-parity items (the `# v0.6-IN`
> section below). The Gate-2 perf residual (the interpreter dispatch cliff +
> parallelism) is reframed per ADR 0019/0020: the dispatch-bound throughput
> RATIOS are v0.7 (the JIT/perf release), NOT a v0.6 task. v0.6's perf bar is
> **perceptible latency on real interactions** (ADR 0020) -- a REPORT, not a
> gate -- measured on the application-latency application rig (run 2026-06-30: FAILS at
> +S1 as ADR 0019 predicted; the real-app latency classes sit at a coherent
> 2.9-3.9x isolated dispatch floor, closed by the v0.7 JIT + R6 levers; see
> `perf-status.md`). The in-scope state-residency dispatch experiment
> (gate-5) is resolved (see the `# Performance` section). The fidelity/perf line:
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

## TOP: test-suite parallelism / developer velocity

**Problem.** Integration validation (`cargo test --workspace` + `just
acceptance`) leaves most cores idle -- observed 2026-07-03: a single core at
~20% through the whole acceptance phase on a many-core box. The acceptance
suite is largely SEQUENTIAL and latency-bound (daemon boots, OTP-oracle `erl`
subprocesses, epmd/TLS handshakes, fixed retry/backoff sleeps), and several
diffs (the DETS oracle tests) are pinned `--test-threads=1`. Every integration
validation pays this wall-clock, so it compounds. This is a developer-velocity
lever (not a v0.6/v0.7 product gate), but it sits at the top because it taxes
every merge.

**Levers, cheapest first:**

1. **Run `cargo test --workspace` and `just acceptance` CONCURRENTLY in the
   validation flow.** They are independent and their resource profiles are
   complementary -- workspace is CPU-bound, acceptance is I/O/latency-bound --
   so overlapping them hides the acceptance idle time behind workspace
   compute. Orchestration change only (two background jobs, gate the merge on
   BOTH), no code. Do this immediately for the next integration.
2. **Parallelize the acceptance suite itself.** Most acceptance tests are
   independent daemon scenarios serialized only by RESOURCE COLLISION (fixed
   epmd ports, node names, TCP ports, tmp dirs, a shared OTP-oracle), NOT by
   inherent dependency. Give each test isolated ports + node-names + epmd
   instance + tmp dir so `cargo test` can fan them across cores. The
   `--test-threads=1` pin on the DETS/OTP-oracle diffs exists because they
   "flake under parallel cargo load" -- that is a resource-isolation bug to
   fix, not an inherent serialization.
3. **Adopt `cargo-nextest`** for workspace + acceptance: per-test process
   isolation, better parallel scheduling, and per-test timeouts (which would
   also have surfaced the DETS 610s hang as a timeout, not a wall-clock
   mystery). Evaluate against the OTP-oracle subprocess tests.
4. **Audit the `#[ignore]`d OTP-oracle-subprocess tests** (`just acceptance`
   runs them serially) for which can parallelize once (2) lands.

Owner: test-infra (see also `# Test infrastructure`). Gate for any change:
the differential/oracle tests must stay deterministic under the new
parallelism (isolation is the whole point -- a flake means isolation is
incomplete).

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

## v0.6 scope disciplines (2026-06-29)

Three rules sharpen what counts as v0.6-done. They govern grooming and
classification; apply them when promoting or demoting any entry.

1. **Perf root-cause rule.** A perf item is v0.6-DONE only if EITHER (a) it
   is fast enough, OR (b) we have root-caused EXACTLY why it is slow AND that
   cause is a known v0.7 fundamental (the interpreter dispatch cliff / 56-byte
   boxed `Term` -> the JIT, or multi-scheduler migration). "Slow, we never
   pinned why" is NOT a v0.6 exit -- it is v0.6 investigation work until the
   cause is known. Any easy + SAFE win we can take, we take in v0.6; only
   systematically-hard / larger-design / JIT-dependent residuals defer. Every
   v0.7 perf deferral below must carry an explicit root-cause attribution; an
   entry that cannot name its cause is mis-filed and is v0.6 investigation.

2. **"Can't byte-match" is not a deferral.** For a FUNCTIONAL surface, "we
   can't reproduce C BEAM's exact bytes" is never a reason to leave it
   unimplemented. A user hitting a dead-or-wrong-output feature is a worse
   divergence than a faithful implementation whose absolute VM-internal values
   (heap words, `code_size`, table bytes, GC/io counts) differ. Implement the
   behavior + shape; document the VM-internal values as such -- the posture
   taken for `statistics(io)` / `statistics(garbage_collection)`. This governs
   the break-menu state keys, `wcwidth` column math, and every other surface
   where a deferral cited "can't byte-match."

3. **100% BIF coverage bar.** v0.6 targets 100% of the BIF surface a STANDARD
   OTP 29 build exposes. Where OTP only provides a BIF through an OPTIONAL NIF
   that can be absent (socket_nif, zstd, exotic-curve crypto), DREAM matching
   the NIF-absent OTP behavior -- honest `notsup` with the exact error shape --
   COUNTS as covered (it is a real OTP build mode). The number we drive to ZERO:
   any BIF where DREAM `notsup`/`badarg`s but a standard build SUCCEEDS. Tooling:
   `cargo xtask bif-gap-sweep` + the stdlib-coverage sweep; the explicit gap
   list lives under `## BIF coverage to 100%` at the end of v0.6-IN. (Coverage
   != byte-match on VM-internal values.)

## Milestone map (2026-06-22)

Shape of the live work items (excludes anti-coast Research threads
and the explicit "do-not-consume" declarations), after the ADR-0020 pass
and the 2026-06-27 tombstone sweep. Specific item counts dropped -- they
rot after each sweep; the groomed backlog sections are the source of truth.

- **v0.6 (the bulk)** -- parity + fidelity + usability + acceptance +
  pre-ship docs. This IS the bulk of the backlog; the v0.6 exit criterion is
  emptying it. Count != effort: most are small (one BIF, one error shape),
  but the weeks concentrate in TWO KEYSTONES:
  - **Chain A (largely landed -- residuals now tracked individually below).**
    Booting `file_server_2` + `logger` + `timer` through the *real* kernel
    supervisor was the original keystone; the load-bearing parts have shipped:
    the supervised `logger` (SASL PROGRESS/CRASH/SUPERVISOR + legacy
    `error_logger` reports are single-node byte-identical to OTP 29.0.1), the
    native file front door (KA-3, byte-faithful `get_until` on every path), and
    the AC/OTP boot path. What remains is NOT a single keystone -- it is the
    individually-tracked v0.6-IN items: the observability trace crates
    (`dreamvm-trace` / `dreamvm-bif-runtime-tools`), `system_profile` residual
    emitters, multi-node report routing, and small Application/OTP polish (see
    the `## Observability`, `## Application / OTP`, and Distribution sections).
  - **Erly-consumption substrate (smaller than the original ~14-crate estimate)**
    -- `erly-erpc-host-tokio` + `erly-io-host-core` are WIRED (rpc/erpc + GL I/O
    work over dist; `erly-rpc-tokio` turned out unused); the remaining named
    consumers are `erly-dist-pool-tokio` (multi-peer pool/reconnect) + the
    trace/profiling clients. Much of the "distribution / RPC parity" this was
    scoped for is already shipped.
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

# v0.6 parity -- CLOSED (2026-06-30); residuals below are v0.7

> The BEAM-compat parity backlog is empty -- the v0.6 exit criterion. The
> compat-binary drop-in tree landed (`erl`/`erlc`/`escript`/`elixir`/`iex`/
> `mix` basename dispatch + flag fidelity, CB-4 + `dreamvm link`
> copy-anywhere; the boot-time usability floor is met). What remains under
> the v0.6-era headers below is v0.7: the perf REPORT + levers (Application-latency,
> Gate-2 ratio, R6 scheduler scaling, the JIT) and the standing
> differential-testing residuals. dialyzer's erts-PLT full build remains a
> per-instruction substrate cliff (a v0.7 ratio concern). FHS/`$ROOT`
> system-install layout is packaging, not a milestone goal.

## Application-latency -- aggregate application latency gate (ADR 0019/0020)

> **Perf work now lives in `docs/perf/`** -- the v0.7 program + bar (ADR 0023:
> parity-or-best-safe-Rust, not 1.5x), the lab notebook (`experiments/`), the
> dated runs (`runs/`), and the deeper-investigation queue
> (`investigate-later.md`). This was the "Phase 0.5" rig, renamed
> application-latency. The open residuals below are the meter-reconciliation
> work; the lever seeds are in `docs/perf/experiments/`.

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

The gate measurement was TAKEN on 2026-06-30 (steward-cleared dev box; the
report is `docs/perf/runs/app-latency-2026-06-30.md`, summary folded
into `perf-status.md`). The +S1 verdict is FAIL (aggregate geomean 8.44, 0
errors) -- as ADR 0019 predicted. The real-application latency classes cluster
at a coherent 2.9-3.9x ISOLATED floor (pingpong 2.94, http 3.47, presence 3.70,
fanout 3.89); the mixed-basket cliff numbers are the synthetic saturation
diagnostic (70x) + single-`+S1` co-load starvation inflating fanout to 96x (not
a pg-mesh bug -- isolated fanout is 3.89x). The methodology is now DECIDED (ADR
0023 + `docs/perf/experiments/meter-fix.md`): the gating basket is the real-app
classes only; synthetic proxies are isolated diagnostics. With the meter-math
shipped (`saturation` weighted 0 in `MixWeights::default()`, so the mixed driver
runs only the 4 real-app classes), the remaining work lives in
`docs/perf/experiments/meter-fix.md`:

- [ ] Switch attribution sampling from the standalone-aligned-node form to
      in-daemon `-eval`/cluster-rpc sampling into the live node (more faithful;
      portable today).
- [ ] Follow-on (CI hygiene, not the gate): an acceptance-tier N>1 WS-serving
      test so "0 errors at `+S32`" is CI-asserted, not just documented.

The parallel-scaling (R6) program: with the compute half shipped (steal-on-idle
migration, DEFAULT ON), what REMAINS is the SERVING half -- [[scheduler-socket-pin]]
(connection handlers are socket-pinned, so serving does not yet core-scale). See
`docs/perf/status.md`.

## Substrate / scheduler readiness

> **Governing direction: `docs/design/multi-scheduler-runtime.md` +
> ADR 0014 (accepted).** The N-thread runtime design is the authority:
> N dedicated OS threads, one scheduler/thread over a shared
> `Arc<Environment>`, tokio separate for trap futures; Chase-Lev
> work-stealing (`crossbeam-deque`); per-scheduler MPSC inbox for
> cross-scheduler send. The entries below are the residuals the runtime
> buildout did not close.

- **Time-warp modes: observable time surface MATCHES OTP; the only gap is
  `+C` mode selection (surveyed 2026-07-03, pinned OTP 29.0.1).** DREAM
  models a fixed monotonic epoch (`std::time::Instant` via
  `dreamvm-timer`) plus a boot-captured system offset, and reports the
  `multi_time_warp` family of keys honestly. Verified DREAM == OTP 29.0.1
  byte-for-byte (differential escript) on every observable time surface:
  `system_info(time_warp_mode)` = `multi_time_warp` (OTP 29's default --
  `erl_init.c::set_default_time_adj`, cited in
  `dreamvm-interp/src/dispatch/runtime_system_info.rs:794`);
  `system_info(time_offset)` = `volatile`; `system_info(time_correction)`
  = `true`; `time_offset/0` returns an integer and the invariant
  `system_time == monotonic_time + time_offset` holds;
  `monitor(time_offset, clock_service)` returns a real ref
  (`process.rs:3401`) and `demonitor([flush])` works. The offset never
  actually changes (fixed at boot), so no `{'CHANGE',Ref,time_offset,
  clock_service,_}` message ever fires -- but OTP's default node does not
  fire one within an observation window either (only a real OS-clock step
  moves it), so this is not observable in practice.
  The one real divergence is the **`+C Mode` emulator flag**: OTP honours
  it (`erl +C no_time_warp` -> `system_info(time_warp_mode)` = `no_time_
  warp`), whereas DREAM classifies `+C` as `RaiseNotYet`
  (`dreamvm-cli/src/daemon_cmd.rs:781`) -> WARN-and-ignore in normal mode,
  hard-error under `DREAM_STRICT_VM_FLAGS=1`, and *always* reports
  `multi_time_warp` regardless of the requested mode. So `+C
  multi_time_warp` coincidentally matches (DREAM already claims that mode)
  but `+C no_time_warp` / `+C single_time_warp` diverge: OTP switches the
  reported mode + tightens the monotonic-time/offset guarantees, DREAM
  ignores the request. Deeper honesty note: DREAM claims `multi_time_warp`
  (offset MAY change, monitor MAY fire) while behaving like `no_time_warp`
  (offset never moves) -- acceptable for a drop-in (OTP's offset also
  rarely moves) but the residual to close if virtual-clock/simulation work
  ever lands. Sizing (small): either (a) honour `+C no_time_warp`/
  `single_time_warp` by making `time_warp_mode`/`time_offset`/
  `tolerant_timeofday` reads reflect the requested mode, or (b) if the
  fixed-offset model is deemed the permanent supported mode, document that
  DREAM is effectively a no-warp-behaviour node that reports the OTP-
  default mode label, and decide whether `+C <non-multi>` should error
  loudly instead of being silently ignored. NOT blocking; low priority.
- **(low-priority cleanliness) Boot-driver "retry on Drained" special-case
  accretion.** The synchronous boot driver (`-s`/`-run`/`-eval`/escript,
  `boot_executor`/`drive_until_exit`) answers "quiescent vs waiting on external
  IO/timers" with an ad-hoc, growing retry-on-`Drained` list (trap futures,
  sockets, ports, receive-timer -- each a point-fix); a unified predicate ("any
  process parked on an unresolved external condition -> not done") would be cleaner.
  CLEANLINESS-ONLY, not a bug (the prior test_server-timetrap busy-spin is gone --
  the boot driver parks on pending timers). See
  `docs/process/design-review-2026-06-15.md` #2.
- **(v0.7) Cross-table process migration mid-flight -- the parallelism residual
  (ADR 0014 "After R6").** A *running* process is not migrated between scheduler
  tables coherently: migrating a mid-flight I/O-bound process (acceptor/handler)
  would stall its connection, so the serving daemon keeps static placement (a
  process stays where it spawned), concentrating `+S N` serving work on the boot
  scheduler. De-prioritised behind dispatch/codegen + per-proc footprint:
  cross-core placement yields no throughput on the serving workload (it is
  dispatch/copy-bound, not run-queue-bound). The `Stealer` seam
  (`PriorityQueue::stealers()` / `Pool::stealers()`) + override directory are in
  place; the remaining blocker is preserving a `TrapWaiting` process's in-flight
  trap future across a move (ADR 0014 invariant #5) + the spawn-time
  migration-race fix + the migration-FIFO-flush loom harness. The H6
  port-migration follow-on (ports also pin to their owner scheduler until it
  lands). See `multi-scheduler-runtime.md` "After R6".
  **Migration is DISABLED in v0.6 (ADR-0022 placement-only bridge).**
  `dreamvm-sched`'s `steal_enabled` defaults OFF because the per-scheduler-inbox
  delivery transport breaks per-sender-pair message FIFO across a process move
  (the mnesia contended-transaction wedge, root-caused 2026-06-29 -- see the
  `## mnesia` section). The proper fix is **ADR-0022's decoupled per-process
  delivery** (the `Inbox` producer becomes pid-addressable lock-free MPSC; a
  cross-scheduler send enqueues DIRECTLY into the receiver's `Inbox`, so there is
  one ordered queue + one consumer and FIFO holds by construction; forward-on-miss
  + the per-scheduler-inbox delivery drain are removed). Once that lands, migration
  is ALWAYS FIFO-safe and `steal_enabled` returns to default-ON (and the
  daemon compute path's `steal_on` returns to `n > 1`). The migration MECHANISM is
  intact and exercised by its harnesses (`steal_on_idle`, `migration_handoff`,
  `fairness_redistribution_oracle`) via explicit `set_steal_enabled(true)`; only
  the production default is off. DECISION (2026-06-29): the ADR-0022 decoupled
  build is DEFERRED to early-v0.7 -- the bridge makes v0.6 CORRECT, and the build's
  payoff (re-enabling work-stealing safely) only buys back compute-parallel
  SCALING, which is dispatch-cliff/JIT-bound = v0.7-perf-territory; so it is the
  right v0.7 enabler, not a v0.6 requirement. Scoped bounded (~3-6 days, loom-proven
  70%->85% on the risky `ingest()` fold/save_ptr-under-concurrent-enqueue invariant;
  full plan + size in `docs/design/decoupled-delivery-plan.md`, loom harness
  `crates/dreamvm-resources/tests/loom_decoupled_inbox.rs`). When it lands, also fold
  in the `port_close` `deliver_port_exit_signal` seq_trace-faithful sibling (reserved
  `dreamvm-process`).
- **Mid-run preemption (JIT only).** The *interpreter* preempts at
  function boundaries (`LatencyPolicy::should_yield(fcalls <= 0)` ->
  `InterpError::Yielded`); the gap is **JIT Tier 1**, which does not
  generate yield-safe suspension points. Per ADR 0014 this does NOT
  block multi-scheduler; it slots into the same `Yielded`
  machinery when the JIT becomes a headline execution path.
- **(v0.7) ring / gen_server Gate-2 residual = dispatch loop, not a substrate
  lever.** Profiling localised both to the dispatch loop (`dreamvm-interp`,
  ADR-0018 dispatch-encoding/IR-count) + the per-message `Term::copy_into`
  (`dreamvm-gc`/`dreamvm-term`) -- the same layers that bound fib/sieve, not a
  per-slot sched/spawn or mailbox-data-structure lever. Two open follow-ups,
  neither a Gate-2 lever: the per-slot `RwLock` reads are a real N>1 contention
  point (revisit with a multi-scheduler contention measurement); and `Mailbox`
  remove-on-match is `VecDeque::remove(i)` = O(n) for a *mid-queue* match where
  OTP's `erts_msgq_unlink_msg_set_save_first` is O(1) -- only bites deep-prefix
  selective receive, held until profiling shows it matters.

## GC + reduction model (K3 cluster)

The reduction-charging fidelity arc (target, gaps, ordered chunks,
observable-vs-latitude split) is decided in
`docs/design/reduction-cost-model.md`. The entries below are the
remaining work items.

- **Old-heap-discard-on-major generational-model divergence** (surfaced by the
  2026-07-03 old-gen-initial-capacity fix; NOT bundled there -- larger, higher
  risk). OTP DISCARDS the old heap on every major (fullsweep) collection
  (`erl_gc.c:1820,2024` set it back to NULL), so `garbage_collection_info`'s
  `old_heap_block_size` returns to 0 after a fullsweep. DREAM's major instead
  "compacts survivors into a fresh old generation" (keeps survivors in old) and
  floors `old_limit` at `INITIAL_HEAP_SIZE`, so `old_heap_block_size` stays
  non-zero. Distinct from the spawn-time initial-capacity item (that one is
  fixed: old starts NULL, sized on first tenure). A real `process_info` /
  `garbage_collection_info` differential gap after any process has done a
  fullsweep; the fix is a generational-model change (major must release old),
  so verify failing-first + scope carefully. Owner: `dreamvm-gc`.
  - **VERIFIED failing-first (2026-07-03).** Host OTP 29.0.1 after a `major`
    GC: `old_heap_block_size == 0`, `old_heap_size == 0`. OTP source confirmed:
    `major_collection` "DISCARD the old heap" -> sweeps all live into a fresh
    single YOUNG heap and frees old (`OLD_HEAP = OLD_HTOP = OLD_HEND = NULL`,
    `erl_gc.c:2020-2025`). DREAM's `gc_major_refs`/`gc_major_arena` do the
    INVERSE: survivors land in `old`, young is emptied, `old_limit` floored at
    `INITIAL_HEAP_SIZE`. Reproduction committed (RED): `gc_major_discards_old_
    heap_like_otp` (dreamvm-gc, `#[ignore]`d until the model change lands so the
    gate stays green). Reporting wiring is direct: `old_heap_block_size <-
    ProcessHeap::old_limit`, `old_heap_size <- ProcessHeap::old_len`
    (dreamvm-process/src/process.rs:2355/2358, dreamvm-bif-erlang/src/process.rs
    :5511/5513), so no separate reporting change is needed once the model frees
    old.
  - **Scoping (CHECKPOINTED -- not landed in the observability sweep; needs a
    dedicated GC pass).** Aligning the fullsweep to OTP touches 4 code paths:
    `gc_major_refs` (safe) + `gc_major_arena` (the `unsafe` region path -- must
    install survivors into `young_region` not `old_region`, a UAF-sensitive
    arena-pointer change) + `hibernate`/`hibernate_roots` (which explicitly
    shrink `old_limit` today). The post-fullsweep sizing must move from
    `adjust_old_after_fullsweep(old_limit,...)` to sizing `young_limit` (OTP's
    `adjust_after_fullsweep` sizes HEAP_SIZE) with `old_limit = 0`; getting that
    exactly right is required to avoid trading the `old_heap` divergence for a
    new `heap_size`/`total_heap_size` one. `old_full()` already treats
    `old_limit == 0` as not-full, so the next-GC cadence is already handled (the
    first post-major minor re-tenures young->old, matching OTP's high-water
    promotion). ~10 existing tests pin the current placement and must flip in
    BOTH feature configs (`gc_major_collects_old_and_young`, the two hibernate
    tests, `gc_major_shrinks_old_limit_*`, the `max_old_seen` trigger tests).
    Recommend landing as a dedicated `gc/old-heap-discard` pass validated under
    both the default and `unsafe-arena` builds + the `DREAMVM_GC_VERIFY` arena
    tripwires, not bundled.
- **(not v0.6 -- OTP-faithful as-is) per-BIF allocation budget.** The mid-slot
  allocation-pressure trigger landed (`reduction-cost-model.md` "Chunk 1
  Residual 2", gates green). It bounds bytecode cons allocation but does NOT
  interrupt a single mega-allocating BIF (`lists:seq/2` builds its whole list
  atomically) -- and per the design doc that MIRRORS OTP, where the BIF's own
  `HAlloc` is the only in-BIF GC point. So there is no OTP-parity gap here; a
  per-BIF allocation budget would be an ADDITIVE-beyond-OTP resilience feature
  (bound a pathological single-BIF allocation), not a v0.6 fidelity item.
  Promote only with a real single-tenant-resilience driver.
- **(v0.7) Live-tagged x_reg root subset.** Both flip states root the full
  allocated X register file; OTP narrows to the `live` operand only, so DREAM
  over-conserves binaries in dead registers. Re-narrowing is a perf lever (~19%
  sieve N=5000) but reinstates only behind a sound, independently-verified live-X
  source (the C12 `resume_live_x_extent` narrowing caused the GAP-9 UAF); the
  full-rooting snapshot model is correct meanwhile. See `c4-copying-collector.md`
  9.11.15 + the GAP-9 root cause.
- **(v0.7) Dispatch lever (interpreter) -- structural gap.** The remaining
  intra-module gap is the dispatch `match` tax (interpreter-vs-threaded-code
  structural cost) + genuine-move clones (`op_move`, `gc_bif2` owned args). The
  stable-Rust encoding/IR levers are exhausted; per ADR 0018 the structural
  residual is the JIT (`dreamvm-jit-cranelift`), the only path to threaded-code
  parity. See ADR 0019/0020 + `docs/perf/status.md`.

## Arena (C4 copying-collector)

- **Off-heap retention-store rule (standing discipline).** Any new long-lived
  `Term` store must detach at the boundary via `OffHeapTerm`/`copy_into(off_heap)`;
  a live-arena destination (mailbox send, trap-resume, ETS read copy-out) stays
  raw and is covered by the debug-build `Term::debug_assert_off_heap` checker.
- **Per-pool GC variation** (multi-scheduler concern).

## Term representation

- **Narrow `Term` follow-on N4 -- GOVERNED BY ADR 0013 (Accepted).**
  The remaining item on the ADR 0013 roadmap (N0-N3 + N5 landed): **N4**
  (bignum/float boxing perf guard). N4 is a PERF guard, not an OTP-parity gap -- gate
  it on
  the perf bar (likely v0.7/contingent). **Read ADR 0013 +
  `docs/design/narrow-term-n3-playbook.md` before touching any
  Term-representation / X-reg-scale item below;** Term-rep changes still
  serialize (no two run concurrent).
  - N5 residual (deep edge case): a `term_to_binary` round-trip demotes a magic
    ref to a program-less ordinary ref (OTP rehydrates the magic NIF resource
    via custom ETF). Promote only if a real consumer serializes a compiled
    pattern across the wire and re-runs it.

- **Native-record "always false" site inventory.** DREAM has no
  native-record (OTP 29) representation; the stance is encoded in
  FOUR places that must all flip together when the repr lands:
  `erlang:is_record/1,2,3` (dreamvm-bif-erlang `type_tests.rs`) and
  the `is_any_native_record` / `is_native_record` /
  `get_record_elements` / `is_record_accessible` opcode arms
  (dreamvm-interp). Each site cites this stance; this entry is the
  single list so the native-record chunk misses none.

- **`erts_debug:flat_size/1` large-map (>32-key) = principled BEAM-compat
  limitation (NOT a fixable gap).** `heap_word_size` is OTP-29 byte-exact for
  every term shape except large maps. A >32-key map is a HAMT in C BEAM and
  `size_object` walks the node tree (`1 + bitcount + header_arity` per node,
  `copy.c`). The node GEOMETRY is modelable (verified to match OTP exactly for
  value-typed keys at N=33/34/64/100/256/1000), BUT the trie SHAPE is set by
  `erts_internal_hash` of each key, which for immediates (atoms/pids/ports/refs)
  hashes the RAW TAGGED Eterm = a runtime atom-table INDEX / node slot, not the
  name. DREAM's atom indices differ from OTP's, so atom-keyed HAMT geometry is
  NON-REPRODUCIBLE -- proven empirically: the same logical atom-keyed 40-map gives
  154 vs 150 depending ONLY on how many unrelated atoms were interned first (the
  shape moves with OTP's atom indices). Atom-keyed maps (Elixir structs, config,
  JSON) are the dominant >32 case, so exact match is FUNDAMENTALLY IMPOSSIBLE
  regardless of effort. DREAM returns a faithful flatmap-shaped lower-bound (33-key
  map: 70 vs OTP 123). Value-typed-key (int/float/bignum/binary) maps ARE
  reproducible but only via a ~500-line bit-exact `make_internal_hash` port +
  ongoing OTP-version sync -- and STILL wrong for any atom key -- so disproportionate
  for a low-usage debug BIF. Documented as a known limitation in `erts_debug.rs`. If
  a real consumer ever needs closer values, OTP's own `HASHMAP_ESTIMATED_HEAP_SIZE`
  (~3.8*N, within ~2%) is the available approximation; exactness is not on the table.
- **Refc-binary repr / zero-copy send -- B-1 SHIPPED (arc B, 2026-07-02).**
  `Boxed::Binary` now carries `Arc<[u8]>` (the `BitBinary` backing generalized),
  so binaries SHARE their bytes on a cross-process copy (Arc bump, O(1)) instead
  of byte-copying, and `bs_start_match` shares the subject (zero-copy match-start).
  `experiments/arc-b-refc-binaries.md`. RESIDUAL: B-2 -- offset-sharing byte-aligned
  sub-binaries (`binary:part` / `split_binary` still copy the slice; the match
  context is already `Arc<[u8]>`-ready). Perf follow-on, behind a bench.

## Distribution


- **Distributed-spawn residuals.**
  - **`erts_link_dist_insert` failure window** (degenerate race): OTP
    sends `link_exit_noconnection` if the dist-link insert fails on a
    mid-spawn disconnect; DREAM's `dist_links.insert` cannot fail. Out
    of scope for single-tenant resilience; note only.
- **Distribution group leader + remote I/O routing -- residuals.** The `user`
  process (`dreamvm_user_io.erl`, full io_request protocol) + `DOP_GROUP_LEADER`
  + caller-relative GL resolution over `spawn_request` are all wired; `rpc:call/4`/
  `:erpc` run OTP's own code over dist (BEAM-native, via `erly-erpc-host-tokio` +
  `erly-io-host-core`; `erly-rpc-tokio` is NOT used), and the GL-redirection
  differential 4/4 vs C BEAM; and BOTH directions of remote-GL I/O are SYNCHRONOUS
  -- `io:format`/`fwrite` OUTPUT and `io:get_line`/`get_chars` INPUT now route to
  the remote GL and await the `{io_reply}` (error-surfacing + ordering + returned
  Data all match OTP; the routing seam delivers whatever the remote GL replies,
  including `eof` for a non-interactive node). REMAINING (`-remsh` TARGET, verify-item
  -- NOT a confirmed device gap): the `user` process + synchronous io_request
  round-trip + `io:get_line`/`get_chars` routing that an `erl -remsh dream@host`
  session needs on the TARGET node are all wired (`user-drv-remsh-investigation.md`,
  RESOLVED). Per OTP source the target needs NO local `user_drv`/`prim_tty` device --
  the remsh'd shell's io routes to the CLIENT's `group`, which owns the tty (an earlier
  backlog claim of a "remote-node interactive device gap" was misdiagnosed against
  OTP's remsh architecture). What is NOT yet proven end-to-end is a real interactive
  remsh session over a pty (line editing / history / completion on the remsh'd shell);
  a pty-harness check is owed before claiming remsh-target fidelity. (The DREAM-as-
  remsh-CLIENT direction `dream erl -remsh n@host` is principled OUT-OF-SCOPE -- needs
  the full local `user_drv`/`prim_tty`/`group` TTY stack a headless VM lacks.)
  FORWARD CONSTRAINT (CB-6 `erl_call`): `erl_call` is a thin dist client
  with no io-server, so a remote `io:format` whose group_leader is the erl_call
  client will BLOCK (OTP-faithful -- OTP blocks on an alive-but-non-replying GL
  too); erl_call must ship its own io-server (or callers must not redirect a remote
  GL to it).
- **Cross-node creation tracking across reconnects.** A remote node
  restarting *while* a peer holds its pids (and the dist connection
  never fully drops) requires per-peer-node creation history across
  reconnects. Promote when a real consumer hits it.
- **`TimerWheel::set_node` has no production caller** (dead-ish pre-1.0 API;
  only matters if dynamic dist-up via `net_kernel:start/1` ever lands, at which
  point DREAM's pre-dist sentinel-keyed timers would epoch-split where OTP's
  internal refs survive `setnode`).

## Process model + signals

- **EEP-76 priority messages (OTP 28): REAL GAP -- surface partly present,
  semantics absent (surveyed 2026-07-03, pinned OTP 29.0.1).** DREAM
  accepts the enabling *options* but implements none of the priority
  *semantics*, and rejects/mis-validates parts of the send surface.
  Note the survey corrected the entry's own framing: there is **no**
  `process_flag(priority_messages, true)` in OTP -- grep of
  `erts/preloaded/src/erlang.erl` + the whole tree finds no such flag.
  Priority reception is enabled only per-relationship via a *priority
  alias* (`alias([priority])`), a *priority link* (`link(P,[priority])`),
  or a *priority monitor* (`monitor(process,P,[priority])`); a message is
  sent *as* priority only via `erlang:send(Dest,Msg,[priority])` or
  `erlang:exit_signal(Dest,Reason,[priority])` (not via `!`, which is
  always ordinary -- verified: sending `!` to a priority alias is a normal
  message). Semantics: every priority message/signal is received ahead of
  *all* ordinary ones regardless of arrival order
  (`erts/emulator/test/signal_SUITE.erl:priority_messages_order` expected
  list -- prio group first in send order, then the ordinary group).
  Verified DREAM vs OTP 29.0.1 divergences (differential escripts):
  1. `erlang:send/3` with `[priority]` -> **badarg** in DREAM (OTP: `ok`).
     Root: `parse_send_opts` (`dreamvm-bif-erlang/src/process.rs:1152`)
     whitelists only `noconnect`/`nosuspend` and badargs anything else --
     it predates the OTP-28 `priority` option.
  2. `process_info(P, priority_messages)` -> hardcoded `{_, false}`
     (`process.rs:5632`). OTP returns `true` once the process has any
     priority-reception enabler active (verified: `true` immediately after
     `alias([priority])` on self; OTP src `erl_bif_info.c:2320`
     `FS_PRIO_MQ`).
  3. Priority *receive ordering* unimplemented: the unified Inbox
     high-priority lane carries kill signals only, so priority messages
     (once sendable) would land FIFO. No priority queue in the mailbox.
  4. `erlang:exit_signal/3` exists (`process.rs:9763`) and returns `true`,
     but does **not validate its option list** -- `[bogus]` returns `true`
     where OTP badargs; the `[priority]` effect is inert.
  5. `erlang:exit/3` (the deprecated OTP-28 options form) is **undef** in
     DREAM (OTP: `true`).
  6. `alias([priority])` / `link(P,[priority])` / `monitor(process,P,
     [priority])` are surface-accepted (correct: no badarg, ref/`true`
     returned) but semantically inert -- no reception is enabled.
  Sizing (medium, receive-semantics surface): a priority lane in the
  process mailbox scanned before the ordinary queue on every `receive`;
  enable-state tracking (per link/monitor/alias) surfaced through
  `process_info(priority_messages)`; `parse_send_opts` + `exit_signal/3`
  option plumbing to route `[priority]` sends/signals into the lane; add
  `exit/3`; priority-alias exit-signal routing. Distribution carries a
  hopefull-encoded priority marker (`signal_SUITE:priority_messages_
  hopefull_encoding` / `..._old_nodes`) -- a follow-on wire leg. OTP's own
  docs flag priority messages as "very seldom needed," so this is a niche
  but genuine parity gap on the pinned reference; not blocking, but not
  covered.
- **(v0.7) `message_queue_data => off_heap` fragment storage.** The v0.6 observables
  (`process_info(P, message_queue_data)` mode + the `max_heap_size` fold bypass) are in
  place; what remains is the perf optimization -- storing each message in a per-message
  heap fragment NOT scanned by the receiver GC -- only observable once the C4 copying
  collector is live-wired (S3). The off_heap path is already coded behind
  `#[cfg(feature="unsafe-arena")]` (`copy_message_home -> Arena::off_heap`), dead until
  the collector ships => v0.7. See `docs/design/process-flag-priority-and-offheap.md`.
- **Newly-spawned process scheduling-latency tail under run-queue load --
  re-measure on a clean/CI host.** The 2026-06-21 report (a `Task.async` child not
  run within 30ms ~1/200 under ~200 sleeping procs, N=CPU) did NOT reproduce on a
  clean host (2026-06-27): spawn-to-run latency stayed <=9.5ms even under 1.5x core
  oversubscription, never_ran=0 across thousands of reps at N=1/2/4/32. The original
  30ms was almost certainly measured under heavy sustained host load (the
  environment-fragility pattern). A RELATED cross-scheduler wakeup-loss was found +
  fixed in passing: the timer-park `do_park_until_next_timer` ignored
  `sched_inbox_notify`, so a timer-parked scheduler (the common case -- any pending
  `receive..after`/`Process.sleep`/`start_timer`) missed every cross-scheduler poke
  (Send to a local pid, migration handoff, link/monitor/exit signal) until its own
  timer fired -- now woken, byte-symmetric to `do_park_for_io`. The RESIDUAL tail is
  load-dependent + architectural: bounded park intervals + the 3-hop async
  steal/migration handoff (probe -> MigrateRequest -> grant -> Migrate -> install,
  each a poke) stacking under core oversubscription = the documented broader
  multi-scheduler "proactive wakeup-other poking" rework
  (`docs/design/multi-scheduler-runtime.md`). Re-measure on a clean/CI host before
  investing; the bounded ms-scale tail may already be acceptable.
  `dream_elixir_concurrency_diff.rs`'s `task.shutdown_exit` probe awaits the
  link-exit deterministically rather than sleeping.

- **(optional) signal-ordering chunk 4-5 residual.** Two optional tail items on the
  unified-inbox arrival-order reshape (chunks 1-3 landed), per
  `docs/design/signal-message-arrival-ordering.md`: chunk 4 -- a criterion A/B
  re-confirmation of the message hot path (corroboration, not a gate; bench at
  `dreamvm-process/benches/inbox_recv.rs`); chunk 5 -- optional `.beam`-fixture breadth
  for arrival-order edge cases. None block v0.6.

## BIF surface gap-fill (erlang module)

- **NIF-surface sweep residual: `prim_tty:wcswidth/1` arg-shape.** The
  fabricated-shape sweep (`prim_buffer`/`prim_inet`/`erts_internal`/`prim_file`)
  is clean; the surviving divergence is `prim_tty:wcswidth/1`'s arg-shape, deferred
  under *NIF-surface sweep residuals* below.
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **OTP 28+ `kernel:erl_debugger` full attach** (live breakpoint
  suspension + resume) on top of the existing
  `erts_internal:breakpoint/4` / `notify_breakpoint_hit/3` stubs.
  Promote when a consumer drives it.
- `erlang:system_flag(schedulers_online, N)` -- the multi-scheduler online-count
  adjustment (N>1) is tied to the multi-scheduler runtime; the single-scheduler
  contract is handled. A substrate item, not a BIF-surface gap.

## Stdlib BIFs

- **2026-06-19 differential-sweep residual (promote-per-consumer).** Degrades
  honestly (never a silent wrong answer): **json atom-keyed map encode order**
  follows DREAM's term order, not OTP's non-portable atom-table-index order
  (pinned as `known_divergence`; binary- and integer-keyed maps -- the real-world
  JSON case -- match byte-for-byte).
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
  point, not a runtime fix. It ALSO surfaces in `logger_formatter`
  `{report, Map}` output (a multi-key atom-keyed report renders its pairs in
  DREAM's term-sorted order vs OTP's atom-table order) -- the same
  non-chaseable map-order divergence, not a logger bug; the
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
  structurally) for exactly this reason.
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
- **`put_chars`/`setopts`/`getopts` native BIFs (investigated 2026-07-03,
  item 44): LEAVE as native, not a stale shim.** Re-read against the current
  `io_format.rs` (not the v0.5-era state this entry described): the "intercept"
  already delegates to the real io_server protocol (`{io_request, From,
  ReplyAs, {setopts, Opts} | getopts | {put_chars, Enc, Chars}}` +
  trap-for-reply) whenever the target is a live distinct process --
  `standard_io` (when the group leader differs from the caller),
  any registered-name / Pid device. The remaining native-only paths
  (`standard_error`, `user`, direct stdout/stderr writes with no distinct GL)
  are a DELIBERATE carve-out, not an oversight: `user_drv.erl:225` (the
  pinned OTP 29.0.1 kernel source) calls `io:setopts(standard_error, [{encoding,
  Encoding}, ...])` during interactive boot, before `user`/`standard_error`
  can safely round-trip a self-referential `io_request` -- forwarding it
  would deadlock the interactive driver at startup. Full retirement needs a
  real fix to that boot-order constraint (a `user`/`standard_error` process
  that can answer its own setopts before it is fully up), not a small
  cleanup; verified failing-first is not applicable here since there is no
  gap, just a documented reason to keep the native front door.
- **`peer` module substrate -- residuals.** `standard_io` and default-dist
  `peer:start_link/1` both work (the child connects back over Erlang distribution and
  appears in the origin's `nodes()`). Remaining:
  - **`port_close` seq_trace-faithful exit signal (reserved-crate residual).** A
    trapping port owner receives `{'EXIT', Port, normal}` correctly, but under an
    active seq_trace token on the owner the `deliver_send` path bumps the owner's send
    serial (the message path's caller-side update); a fully-faithful version reuses
    `deliver_port_badsig`'s direct `push_with_token`, which needs a `deliver_port_exit`
    sibling in the reserved `dreamvm-process` table -- fold in with the
    decoupled-delivery build.
- **`net_kernel:start/1,2` on-demand distribution (B1) -- residual follow-ups.**
  (B1 landed; mechanism in `docs/design/b1-net-kernel-start-on-demand-dist.md`.)
  - **DRY: collapse the duplicated dist-leg sequence.** `serve_on_demand_dist_step`
    (`daemon_cmd.rs`) inlines the same accept/flush/poll/disconnect legs as
    `run_until_signal`; collapse both into a shared `serve_dist_step(node,
    scheduler)` extraction when a clean acceptance gate (liveview + multi-node
    Phoenix) is available to re-validate the daemon loop (the design's preferred
    variant).
  (`dreamvm-bif-inet.md`, `dreamvm-cli.md`)
- `meck`, `proper`, `triq` verification once `apply_fun` trap+resume
  + `code:load_binary/3` + `function_exported/3` land.
- `stdlib:zstd` (OTP 28+ NIF-backed compression). No Rust impl in
  DREAM; would undef on any call.
- `kernel:erl_debugger` (OTP 28+ process debugger). Gated on
  `erts_internal:breakpoint/4` BIFs above.
- OTP 27+ native coverage BIFs: `code:coverage_support/0`,
  `code:get_coverage_mode/{0,1}`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:set_coverage_mode/1`. **BIF-surface parity
  landed**: the family now byte-matches the mise-pinned OTP 29.0.1 host oracle
  for every input DREAM can reach. `coverage_support/0 -> false` (the one forced
  divergence -- no native substrate -- which routes `cover.erl:has_native_
  coverage/0` to the working form-patch fallback). The other five NO LONGER
  return synthetic happy values (`[]`/`ok`/`none`, which matched no real OTP
  build): `get_coverage/2` and `reset_coverage/1` raise `badarg` (OTP data/reset
  only for an instrumented module; DREAM instruments none, so every input
  badargs); `get_coverage_mode/1` returns `none` for a loaded module and
  `badarg` for a non-atom/unloaded module; `set_coverage_mode/1` returns the
  previous mode (`none`) for a valid mode atom and `badarg` otherwise;
  `get_coverage_mode/0 -> none`. Both dispatch paths updated
  (`dreamvm-interp::dispatch_code_bif` has code-server context for the loaded
  gate; the `dreamvm-bif-erlang` bif0 stub matches the context-free cases).
  Verified: `dispatch_code_bif_coverage_bifs_match_non_native_otp`
  (dreamvm-interp) + the six stub tests (dreamvm-bif-erlang). Residual (needs a
  substrate feature, not a BIF-surface change): actual native coverage
  COLLECTION -- `coverage_support/0 -> true` + load-time instrumentation + per-
  line/function counters. No consumer (cover works via the fallback); deferred
  until one exists.
- `OTP_VERSION` file at install root for release tooling (`mix`,
  `kerl`, `mise`, `asdf` read it) -- folded into the CB-4b install layout
  (`docs/design/compat-binary-install-and-arity.md` section 2.2).
### Stdlib coverage gaps (2026-06-12)

OTP 29.0.1 BIF-backed exports cross-checked against DREAM's registries.
Remaining open gaps:

- **`zlib:set_controlling_process/2`** -- needs scheduler pid context
  (BIFs do not receive pid); low priority, deferred until a consumer.
- **`net_kernel:dflag_unicode_io/1`** -- ERLY-OWNED (route to
  `erly-net-kernel-tokio` if a distribution consumer surfaces it).

### Observability backends -- residuals

- **(v0.7) `system_information:load_report/0`** crashes DREAM's boot-driver
  watchdog: `erl_parse:parse_term/1` on the ~158K-token dump takes ~14s vs OTP's
  ~34ms (the Gate-2 dispatch wall on the `erl_scan`/`erl_parse` hot path). The
  gen_server `load_report/2` path works. Tracks the Gate-2 dispatch lever.
- **`memsup:get_memory_data/0` known deviation** -- OTP returns
  `{Total, Alloc, {WorstPid, Bytes}}` from a live process scan; DREAM returns
  `{Total, Alloc, undefined}` (system-only). Tracked in
  `docs/crates/dreamvm-bif-os-mon.md`.

### Stdlib data-structure differential sweep (2026-06-14)

Remaining residuals from the data-structure / encoding differential sweep:

- **NOTE (dreamvm-cli, NOT this crate):** `dreamvm-cli run` does not
  auto-discover the OTP stdlib `ebin` on the default code path, so a
  module calling a pure-Erlang stdlib fn (e.g. `lists:map/2`,
  `lists:foldl/3` -- which are NOT native HO BIFs; the native HO set is
  only sort/2,usort/2,merge/3,umerge/3,filtermap/2,zipwith/3,zipwith3/4)
  returns `undef` unless `--pa <stdlib>/ebin` is supplied. The daemon /
  `erl` / acceptance paths resolve it; only the bare `run` convenience
  default is affected. Low priority CLI default-codepath polish.

- `rand:` native module (`dreamvm-bif-erlang::rand_mod`) residual surface.
  The seeded-reproducibility spine is OTP-faithful; residual gaps, none blocking
  the named reproducibility bar:
  - **Handler-map closures + `max` key:** DREAM's handler map omits the
    `next`/`uniform`/`uniform_n`/`jump` fun values (cannot build callable
    funs from the BIF surface) and adds a `max` key to the 58-bit algs that
    OTP only carries on legacy `max`-based ones. Data fields match; the
    closures are unrepresentable until the BIF surface can mint fun values.

## Network / TLS

- **OTP 29 default-on PQ-hybrid TLS group: verify rustls coverage
  (2026-07-03).** OTP 29 turns the post-quantum hybrids on by default --
  the SSH side (`mlkem768x25519-sha256` kex) is already proven against a
  foreign OTP daemon (see the ssh entry below); the TLS side
  (`x25519mlkem768` as a default-offered group) is unverified. Confirm the
  pinned rustls provider negotiates the hybrid group for dist-over-TLS /
  `ssl:*` against a default-configured OTP 29 peer, or document the
  classical-group fallback loudly. Differential: TLS dist handshake vs a
  default-config OTP 29 node.

- **`socket`/`prim_socket` NIF module genuinely absent (scoped gap, 2026-06-20).**
  OTP's modern `socket:*` API (and `gen_tcp` with `{inet_backend, socket}`'s
  underlying NIF) is backed by the ~30k-line `socket_nif.c` -- distinct
  multi-crate infra, out of v0.6 scope (same boundary as the `prim_inet:open`
  port-driver stub). DREAM loads the real `socket.beam`/`prim_socket.beam`
  bytecode whose `nif_*` bodies hit `nif_error(notsup)`, so `socket:*` now
  degrades EXACTLY like an esock-disabled OTP build (a first-class OTP mode):
  `socket:open(inet,stream,tcp)` -> `{error,{invalid,{protocol,tcp}}}`,
  `which_sockets` -> `[]`, `info` -> `{error,{load,not_supported}}`,
  `supports`/`is_supported` -> notsup -- NEVER a silent wrong answer
  (`gen_tcp`/`gen_udp` with `{inet_backend, socket}` works, since DREAM's gen_tcp
  BIFs shadow the module). Promote a real `socket_nif` host only if a consumer
  needs the `socket:*` API directly (gated `dream_socket_module_diff.rs`).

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
- TLS session resumption (correctness-acceptable today; perf
  CONTINGENT).
- SNI server-side `{sni_fun, F}` callback -- rejected at `ssl:listen`
  time with honest error; full crossing of the tokio/rustls boundary
  into an Erlang fun deferred.
- OCSP stapling -- knob landed (warns + proceeds); rustls
  integration deferred. See Security primitives section.

## File I/O

> The file *surface* is OTP-faithful over the `NodeSubstrate`-over-`ProcessTable`
> seam (ADR 0015, `docs/design/node-substrate-over-process-table.md`); the
> remaining structural gate -- booting `file_server_2` *through the kernel
> supervisor* -- is tracked under Application / OTP (Chain A remainder).

- Async file I/O off scheduler thread (currently blocks). Trigger:
  profiler shows file I/O blocking a scheduler thread. (Long-running I/O
  *inside* the host task offloads to the tokio blocking pool via
  `BifReturn::Trap`, as the current streaming `prim_file` ops already do.)

## Code loading

- `.boot` `$ROOT` / `$<Var>` placeholder resolution. ERLY-OWNED on
  the `erly-boot-script` side; DREAM consumes.
- Cover-compiled module support.

## Application / OTP

- **(v0.7) KA-4 -- native `file_server_2` host as the SOLE file front door.**
  DESCOPED from v0.6 to v0.7: the v0.6 functional gap is closed -- KA-3 landed
  native `get_until` via the `NodeSubstrate::request_apply` VM-apply trampoline,
  so `file:consult` / `path_consult` / `io:read/2,3` / `dets` are served
  byte-faithfully on EVERY path (native host + kernel-boot OTP `file_io_server`),
  per `docs/design/ka3-ka4-native-file-front-door.md` (Chain-A / K-B).
  KA-4 is the remaining architectural-purity cleanup (sub-flips KA-4a/KA-4b):
  retire OTP's `kernel_sup` `{file_server, start_link, []}` boot child + the
  interp's `dispatch_file_bif` whole-file intercept together so the native host
  is the one front door. HIGH risk for LOW value at v0.6 -- the daemon install is
  a no-collide guard today (native host installs ONLY when `file_server_2` is
  unbound), so there is no correctness gap, only a double path; gated on the perf
  bar measuring the double-path cost. NOTE: `file:get_cwd/0`, `file:read_file/1`,
  etc. are intercepted natively by `dispatch_file_bif` and never reach
  `file_server_2`.
- **`global:trans`-serialised concurrent multi-app takeover races.** The
  deeper rolling upgrade across 3 nodes + net partition + heal needs
  cluster-wide `global:trans` serialisation. A future `global`-host (C10)
  conformance item, NOT a NodeSubstrate seam-capability gap (§3.3's
  no-new-capability claim holds; the R-series positional handoff is
  correct for the single-distributed-app scope). See
  `docs/design/release-handling-and-dist-applications.md`.
- **`sys` module surface** -- verified loadable; pure-Erlang routes
  through gen_server system-message dispatch. Watch for
  `format_status/2` callback edge cases.
- **`ERL_DIST_PORT` inbound EPMD bypass** (skip EPMD registration
  entirely per OTP 23+ `-start_epmd false`; the outbound bypass
  works). Promote when a consumer needs zero-EPMD operation.
## pg (Phoenix.PubSub / Phoenix.Tracker substrate)

- **pg dist-acceptor-wire oracle (deferred-with-reason, NOT a behavioural gap).**
  A FORMALIZED oracle for the native `PgHost` dist acceptor -- a Z3 scope boundary
  (`docs/crates/dreamvm-bif-pg.md:209-213`) deferred behind C5 (TLS dist) + D3
  (canary/rollback). Real cross-node pg wire behaviour is already covered without it
  (`pg_cross_node_convergence` -- two real DreamNodes over real dist, both directions
  + leave-propagation; `pg_host_wiring`; `pg_cross_node_multiscope_diff` -- a real
  2-node daemon differential of DREAM's live bytecode pg against a genuine OTP-29
  C BEAM peer, proving per-scope multi-scope convergence + isolation byte-match;
  the 3-node Phoenix.PubSub + Presence acceptance), and pg runs as REAL `pg.beam`
  bytecode with the native
  `PgHostBifDispatch` deliberately UNWIRED (wiring the native intercept would SHADOW
  working bytecode -- see [[project_pg_demonitor_flush_already_bytecode]]). Promote
  only if the native substrate path is revived; otherwise retire with it.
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

- **(v0.7) The dispatch-loop perf wall (shared by the whole compat-tool tier).**
  rebar3, Elixir/iex, typer/dialyzer all boot through the same interpreter
  dispatch path; the usability floor is met (boots are fast, no OOM), so what
  remains is the Gate-2 *ratio* (~4.4-6.4x slower wall than C BEAM, ~2.6-5x RSS).
  Lever: the dispatch `match` tax + genuine move/store/construct clones
  (`op_move`, `put_list`, `put_tuple`); hot workload is `erl_scan`/`erl_parse`.
  Closing it un-ignores `dream_elixir_io_puts_matches_system` and unblocks
  `iex -S mix` / `mix test` / `mix release`. See the v0.6-CONTINGENT dispatch
  entries + `docs/process/rebar3-empirical-investigation.md`.
- **P1 dist/ops:** CB-4 drop-in basename-dispatch + erlexec arity/flag fidelity
  landed (positional erlexec-arity scan, basename dispatch for all 10 frontends +
  `dreamvm link` relative symlinks, flag-support classifier). REMAINING is the
  non-v0.6 packaging tail: **CB-4b** (FHS/`$ROOT` install layout -- DE-EMPHASISED;
  a test PATH dir suffices for validation, a real installer is packaging) and
  **CB-4d** (`erts-<vsn>` shim -- CONTINGENT). Plus **CB-6** `erl_call` subcommand
  (over `erly-rpc-tokio` -- ERLY). (One benign out-of-spec-table residual: the
  broader `+s*/+h*/+r*/+z* <val>` / `+pc`/`+pad`/`+c true` families consume a token
  in `erlexec` but the shim's positional scan treats them as arity-0 -- shell-
  decision-neutral + classifier-neutral since their values are bare words, and the
  actual VM-flag application is delegated to `dreamvm_config::parse_vm_flags`; widen
  the spec's `+` table only for completeness if a consumer needs it.)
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
  `+K`, `+M*`. Accepted, logged, explicitly not wired: break
  mode (Ctrl-C handler shape fixed at v0.5; wiring requires SIGINT
  handler install at daemon startup, and `+Bi`/`+Bd`/`+Bc` are only
  observable via a live pty -- do not destabilise the v0.5 handler).
- **`.erlang` in the interactive REPL (residual).** The scripted (`-noshell`)
  default `dream erl` boot now evaluates `$HOME/.erlang` via `c:erlangrc/0`
  before the `-s`/`-eval`/`-run` shim, matching OTP's `start.boot` (pinned by
  `dream_dot_erlang_startup_diff`; the auto-injected `no_dot_erlang` stands in
  for `start.boot`, so `daemon_cmd::read_erlang_startup_file` adds the erlangrc
  apply back on the `eval_erlangrc` path). The INTERACTIVE REPL is the residual:
  `user_drv` starts consuming input concurrently with boot, so erlangrc's in-VM
  effects are not reliably in place before the first evaluated line (verified:
  `code:add_pathz`/`persistent_term:put` in `.erlang` are visible to
  `dream erl -noshell` but NOT to the piped interactive REPL, where OTP shows
  both). Fixing it means gating the interactive shell's first input-eval on
  erlangrc completion in the interactive-shell boot flow. OTP source:
  `lib/stdlib/src/c.erl::erlangrc/0`.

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

- **Crash-report term-print depth (`error_logger_format_depth`) is boot-time
  only; `limit_term/1` never truncates (investigated 2026-07-03, item 42).**
  Split from the ACTUAL stacktrace-depth question (which checked out clean:
  `erlang:system_flag(backtrace_depth, N)` byte-matches OTP including the
  `N=0` floor-of-one-frame edge case, now covered by
  `dream_backtrace_depth_zero_diff.rs`). The residual is a DIFFERENT
  mechanism: `error_logger:get_format_depth/0` reads a Rust-side singleton
  seeded once at boot from `sys.config`, not a live
  `application:get_env(kernel, error_logger_format_depth, _)` (confirmed:
  `application:set_env(kernel, error_logger_format_depth, N)` at runtime is
  invisible to DREAM but takes effect immediately under OTP), and
  `error_logger:limit_term/1` is unconditional identity (never applies
  `io_lib:limit_term/2` truncation), so a crash report with a configured
  depth limit prints LONGER (never wrong, never shorter) than OTP's. Both
  are deliberate, documented tradeoffs (`dreamvm-logging/src/bifs.rs`) --
  fixing them means either threading live `application:get_env` reads
  through the `BifFn` calling convention (no ETS/process handle today) or
  implementing `io_lib:limit_term`-equivalent recursive truncation. Promote
  when a consumer actually configures `error_logger_format_depth` and
  observes an untruncated report.
- **Statistics key-parity context (subsumed by ADR 0016).** Per-key
  detail + OTP 29.0.1 citations in
  `docs/process/coverage-status.md`. The former fix-now keys
  are resolved: `statistics(garbage_collection)` is shape-correct
  (`{NGCs, WordsReclaimed, 0}`, not a gap) and `statistics(io)` now
  reports a live cumulative `{{input,In},{output,Out}}` summed over the
  port-driver bytes (`dreamvm_port::io_accounting`) and the console
  byte counters on `VmRegistries` (`io:format`/`io:put_chars` output +
  `prim_tty:read_nif` stdin input). Still uncounted: file/socket bytes
  via the `file`/`inet` BIFs (they bypass both chokepoints). Remaining
  context = the DEFER-to-multi-scheduler keys
  (`run_queue_lengths`/`active_tasks_all`/`microstate_accounting`),
  classified in the observability design section 4. (The old
  "`time_warp_mode`/`time_offset` architectural non-fix" note is
  SUPERSEDED: the 2026-07-03 time-warp survey verified the observable
  time surface matches OTP 29.0.1 byte-for-byte -- see the time-warp
  entry in `## Substrate / scheduler readiness`; only `+C` mode
  selection diverges.)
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

- **Trace-tool attach (`:dbg`, `:recon`/`:redbug`, `:tprof`, `:fprof`/
  `:eprof`/`:msacc`/`:cprof`, `:lcnt`, `observer_cli`/`etop`) -- all
  classified in ADR 0016 / the observability design** (roadmap O1-O8):
  `:dbg`/`:recon`/`observer_cli`/`etop` are IN (gated on match-spec
  evaluation + the IP-tracer port + cross-process `process_info`); the
  profiling collectors are ERLY-OWNED wrapped by a future
  `dreamvm-bif-runtime-tools`; `:lcnt` is OUT (DREAM's per-scheduler
  lock-free topology has no OTP-shaped locks to count). Verification
  probes already exist (`dbg_tracer_probe`, `recon_probe`,
  `tprof_probe`, `observer_cli_bif_surface`). NOTE: the call-trace match-spec
  action surface is now complete -- `{message}`/`{return_trace}`/`{silent}`/
  `{caller}`/`{process_dump}` (O1), `{exception_trace}` exception_from (O1f), and
  `{enable_trace}`/`{disable_trace}` (O1g) all evaluate at the call site
  (`trace_matchspec_oracle`, 13 scenarios, OTP-29 differential).
- **`return_to` trace -- stacked-tail-call follow-on (minor, untested edge).** A chain
  of MULTIPLE stacked locally-traced TAIL calls each emits its own `return_to` for the
  shared real target, where OTP's `i_return_to_trace` collapses the walk.
  Single-traced-frame tail chains match exactly. Revisit only if a stacked-tail oracle
  demands it.
- **Trace match-spec actions that reshape the CURRENT triggering event take effect
  from the NEXT event (post-PAM simplification).** `{silent,_}` (pre-existing),
  `{enable_trace,_}`, `{disable_trace,_}` mutate flags read AFTER the current call
  event, so a flag change is observed from the next event, not retroactively on the
  triggering one. OTP re-reads flags for the current event post-PAM
  (`erl_trace.c:1280`). One follow-on spanning silent + enable + disable; low
  priority (the next-event observable is correct; only the triggering event differs).
- **SASL / `error_logger` report routing -- multi-node residual.** Single-node report
  fidelity is in place (DREAM runs OTP's own `logger_std_h`/`proc_lib`/`supervisor`/
  `error_logger` `.beam` over the supervised `logger`; byte-identical to OTP 29.0.1).
  The remaining surface is multi-node / Phoenix-handler-install report routing -- an
  acceptance-class item, not a single-node BIF/report gap.
- **Interactive `user_drv`/`group` residual coverage.** OTP's real
  `user_drv`/`group`/`edlin`/`shell` run on the `prim_tty` NIF surface
  (`dreamvm-bif-erlang/src/prim_tty.rs`); the REPL has pty/pipe differentials, all
  byte-exact vs OTP over a real pty (which also guards terminfo `tigetstr`/`tputs` +
  `wcwidth` column math against drift): ctrl-C break, TAB completion/listing, edit
  chords (Ctrl-P history + Ctrl-A/Ctrl-D cursor), job control (`^G` multi-shell
  start/list/connect + SIGWINCH rewrap + SIGSTOP/SIGCONT resume), ONLCR, smoke,
  wide + combining column math (the libc `wcwidth(3)` FFI under ADR 0021,
  `src/wcwidth_ffi.rs` with a `Once`-guarded `setlocale(LC_CTYPE,"")` mirroring
  OTP's `setlocale_nif`, makes column math byte-match the SAME host's C BEAM glibc
  tables in every locale regime; guarded by
  `dream_erl_lineedit_diff.rs::wide_char_cursor_columns_match_otp` + the
  regime-aware unit oracle `wcwidth_matches_host_libc_tables`). OPEN (residual):
  `prim_tty:wcswidth/1` arg-shape differs from OTP (codepoint-int list vs OTP's
  4-byte-LE wchar_t binary) -- off all boot paths; fixing it breaks DREAM callers,
  deferred. (The literal Ctrl-Z keystroke can't be driven under a headless
  orphaned-pgrp pty -- a kernel rule, not a DREAM gap; manual-verified.)
- **ERTS break-menu (Ctrl+C) -- residuals after the state-key + input-surface
  landing.** All state-access keys now render live
  DREAM state in the OTP `break.c` layout via the VM-introspection seam: the break
  handler (`dreamvm-cli::daemon_cmd`) round-trips a
  `dreamvm_node_substrate::SubstrateQuery::BreakInfo` to the scheduler thread over
  the authoritative-read hatch (the same request/reply primitive `process_info`'s
  cross-thread liveness reads use, ADR 0015 C10), and `Scheduler::render_break_info`
  (`dreamvm-sched::break_info`) walks the live process table / code server / ETS
  registry and replies. Wired: `l` (loaded: `Current code:`/`Old code:` totals +
  per-module sizes), `i` (system info: live atom/process/module/ETS counts under a
  DREAM-native banner), `p` (proc info: `=proc:` blocks with State/Spawned as/Current
  call/Message queue/Reductions/Stack+heap), `d` (distribution: `=node:<sysname>` +
  `=no_distribution` for a local node), `D` (db-tables: `=ets:` blocks with
  Table/Name/Objects/Type). Absolute numbers are DREAM-native (heap words, IR-derived
  code sizes, table object counts) and labelled as such -- the `statistics(io)`
  posture. The FULL `do_break` input surface is now swept, not just the visible
  letters: the hidden keys `o` (port info -> live port count) and `m` (no-op
  return) are accepted (not "Invalid option"), and the CONTROL paths match OTP --
  Ctrl+D exits (OTP runs the break in cooked mode where Ctrl+D is canonical EOF ->
  `erts_exit(0)`; DREAM reads raw, maps the 0x04 byte to the same exit) and a
  SECOND Ctrl+C exits (OTP's re-entrant `break_requested` -> `erts_exit(ERTS_INTR_
  EXIT)` -> exit 0; DREAM mirrors it with a sibling SIGINT watch task, since the
  synchronous read loop on the tokio signal task cannot otherwise observe the
  second SIGINT). `\n`/`\r` loop without reprint; unrecognised keys reprint
  "Invalid option" + menu. Proof: 7 `dreamvm-sched` unit tests over
  `render_break_info` + 5 end-to-end PTY diffs (`break_menu_l_dumps_loaded_modules`,
  `break_menu_v_prints_emulator_version`, `iex_ctrlc_raises_break_menu_and_a_halts`,
  `break_menu_ctrl_d_exits`, `break_menu_second_ctrl_c_exits`) driving the keys
  through real `iex` over a PTY.
  RESIDUALS (DREAM-native limits, documented in-code): (1) `k` (process killer)
  renders the OTP "Process Information" header + the live process listing but is
  READ-ONLY -- the interactive `(k)ill (n)ext (r)eturn` sub-loop needs a multi-key
  read/dispatch protocol threaded back through the break handler (follow-up); (2)
  `d` renders the local node's sysname + distributed-vs-not verdict but NOT the
  connected-node/dist-entry enumeration -- that table is owned by the `DreamNode`
  task in the daemon loop, not the scheduler this seam reaches; (3) `o` renders the
  live port COUNT, not OTP's per-port `=port:` blocks (the port table exposes no
  per-port snapshot). Both `k`/`d`/`o` are honest partial-but-real renders, not
  blank screens.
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

- **`public_key` `'Certificate'`/`'OTPCertificate'` re-encode -- deferred residual.**
  `der_encode/2`/`pem_encode/1`/`pem_entry_encode/2,3`/`sign/3,4` land byte-exact for
  RSA/EC keys + SPKI; the remaining residual raises honest `notsup`/`badarg`:
  `'Certificate'`/`'OTPCertificate'` re-encode -- the decode side lossily renders
  validity times + extension values, so a byte-exact round-trip needs a non-lossy
  cert decoder first. Promote per consumer.
- **`public_key:pkix_path_validation/3` leaf -- residual non-standard cert
  algorithms.** The `crypto:verify/{5,6}` leaf covers RSA + ECDSA + Ed25519;
  residual leaf gaps each raise loud `notsup`: (a) DSS / ed448 / Ed25519ph / ML-DSA
  leaf signature algorithms; (b) RSASSA-PSS certs demanding a distinct MGF1 md (the
  `rsa` crate ties MGF1 to the signing digest -- see "Bounded PSS residual").
  Promote per consumer: ed448 / Ed25519ph need a prehash backend, ML-DSA a PQC
  backend. Out of immediate v0.6 web-PKI scope.
- **`crypto:verify/sign(ecdsa, ...)` exotic-curve backend gap (a real backend
  gap, not a class bug).** The wired-curve set (P-256/384/521) is correct;
  residual: the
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

- **(v0.7) `{busy_port, true}` + `{busy_dist_port, true}` live trigger.** The
  `system_monitor` option round-trips and the message shape is pinned + already
  OTP-29-correct (a 4-tuple `{monitor, SusPid, busy_(dist_)port, Port}` with a BARE
  port term -- OTP 29 dropped the old `{Node, Port}` dist form; `build_busy_port_
  monitor_msg`, `dreamvm-sched/.../helpers.rs`, already builds the bare form). The
  trigger itself is ~5% of the work; it only means anything atop a port-output-queue
  back-pressure SUBSTRATE that DREAM does not have: `port_command` writes
  synchronously to the host fd (no sized output queue -- `busy_limits_*` are parsed-
  then-discarded, `port_info(queue_size)` reads 0), and there is no busy-port flag /
  per-port suspend list / suspend-sender-on-busy / resume-on-drain (the only VM
  suspend is the `erlang:suspend_process/2` debugger BIF, not port flow-control). Per
  OTP: byte-size watermark hysteresis (`erl_port_task.c`) + `erts_save_suspend_
  process_on_port` (`io.c`) for ports; `dep->qsize` vs `erts_dist_buf_busy_limit`
  (1 MB, `+zdbbl`) for dist (`dist.c`). DESCOPED to v0.7: this is flow-control / perf-
  shaping (a new scheduler suspend/resume axis) + brushes the scheduler suspend path,
  belongs with v0.7 perf/scheduler/io_uring -- NOT v0.6 OTP-fidelity. Honestly
  degraded today (no badarg, no silent wrong answer; the rare monitor message just
  never fires), so v0.6's bar is met. 5-chunk plan: port queue+watermark -> busy
  flag+suspend/resume -> busy_port trigger+diff -> dist qsize back-pressure -> busy_
  dist_port trigger+diff.
- **`system_profile` residual emitters + async dispatch.** `runnable_procs` is
  correct: an edge-triggered `{profile,Pid,active|inactive,Mfa,Ts}` fires on a TRUE
  runnable<->non-runnable transition (a reduction-budget yield stays runnable and
  emits nothing), gated cheap-when-off, matching OTP 29.0.1. OPEN: (1) `scheduler`
  emits per reduction-slot, not on scheduler-thread sleep/wake -- needs the daemon
  park/wake seam + an N=CPU active-scheduler count (substrate); (2) `runnable_ports`
  + `exclusive` -- DREAM ports are host-driven I/O tasks (not reduction-scheduled),
  and OTP's `exclusive` (a modifier marking a proc inactive during a synchronous
  port call) has no analogue in DREAM's port-call model; substrate-gated; (3)
  profile/system messages deliver SYNCHRONOUSLY (`deliver_external` wakes the target
  inline) vs OTP's async system-message dispatcher (`enqueue_sys_msg_unlocked`
  `SYS_MSG_TYPE_SYSPROF`) -- a self-profiling process that blocks on `receive`
  self-wakes on its own profile message; the proper fix routes profile/system msgs
  through an OTP-style async dispatcher.

## Rust-substrate OOM safety

- **`std::alloc::set_alloc_error_hook`** -- feature-gated `oom-hook`
  infrastructure is in place; stabilise once Rust
  `alloc_error_hook` (#51245) ships stable.

## Other resilience

- **`cancel_timer` thread safety** under multi-scheduler.
  `dreamvm_timer` wheel has no documented thread-safety contract;
  latent bug for multi-scheduler chunk. CONTINGENT on multi-
  scheduler landing.
- **Native panic contract residuals P3-P7 (P1/P2 are in plan.md's Now,
  2026-07-03).** After P1 (catch at the `RustProcess` drive -> exit
  `{rust_panic, Msg}`) and P2 (own the tokio host-task JoinHandles, handle
  `is_panic` -- today a panicking host task dies silently) land: P3
  poisoned `Resource<T>` = DEAD resource (poison => force-close, serve
  "already closed", never torn state) and P7 catch_unwind around resource
  `T::drop` (leak > abort) land with NIF-3 (resources); P4
  `{rust_panic, TruncatedMsg}` (bounded, ~256 bytes) replacing the bare
  `rust_panic` atom lands with the native-process tier; P5 backtrace
  capture crash-path-only; P6 the daemon panic hook currently writes a
  full crashdump (overwriting the previous) + a stderr line for every
  CAUGHT, recovered BIF panic -- noisy, and it masks real crashes; gate
  the hook so isolated-dispatch catches don't dump.
- **Proactive sweep: raw process-heap Terms in Rust statics (the arc-A
  class, third strike prevention -- 2026-07-03).** The trace-config UAF
  (system_monitor/profile, fixed) was the SECOND missed violator of "any
  Term in process-independent state must be off-heap-detached + atomic."
  Candidates seen but not chased: the stdlib `SYSTEM_LOGGER` /
  `ERROR_LOGGER` / `CPU_TOPOLOGY` `OnceLock<Mutex<Term>>` statics -- their
  write paths move (no concurrent clone), but a reader cloning out while
  the setter GCs would dangle under the moving collector. Sweep every
  `static`-stored `Term` in the workspace against the rule, and add a
  monitor/profile/logger-ENABLED slice to the periodic arc-A ASan matrix
  permanently (the compute/serving rigs never set one, which is how the
  last one hid).
- **The four event inboxes are unbounded with no backpressure**
  (per-socket delivery mpsc, inet-async inbox, dist inbox, connect
  queue -- all drained per slot). Under a flood each grows without limit
  until the next drain; pure memory-growth risk. Boundedness, or at least
  a depth metric, deserves a look independent of the NIF track
  (2026-07-03 survey).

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

- **(opt-in) byte-for-byte deep verify of every committed `.beam`.** The
  `compile_pipeline` fingerprint (`check-fixture-provenance`) catches a config
  change but not a blob that drifts despite identical source + OTP + pipeline config
  (pure compiler non-determinism, which `+deterministic` is designed to prevent). A
  deep recompile-and-compare (~one erlc per fixture, ~288) is too slow for `just
  gate`; only worth it as an opt-in `cargo xtask verify-fixtures-deep`. Revisit only
  if a real same-config byte drift is observed.
- **Embedded-OTP subprocess diff tests flake under heavy concurrent cargo-test
  load.** The ~379MB embedded-OTP binary cold-boots per subprocess; under a heavy
  parallel `cargo test --workspace` several race and one exceeds the harness ~30s
  subprocess timeout -> killed -> EMPTY DREAM output -> "all keys DREAM-missing"
  failures with a NON-deterministic victim across runs (each passes 1/1 in
  isolation). Load artifact, not a behavioural break. Fix: serialize the
  subprocess-heavy diff tests (or raise their timeout / speed embedded boot
  further); meanwhile re-run any empty-output victim in isolation to confirm. NOTE:
  the acceptance/liveview gate itself WORKS on a clean env (liveview_wire / cluster /
  multi_peer_remote_monitor / mnesia_dist all green serialized) -- validate
  daemon/acceptance changes serialized on a clean env, NOT under parallel load.
  (`liveview_deep_wire` is now wired into the `just acceptance` recipe with a
  per-run fixture recompile, so a stale gitignored `_build` beam can no longer make
  the harness serve old code -- the earlier 3 deep_wire push_event timeouts were
  exactly that, a 12-day-stale fixture, NOT a VM gap; push_event/server-push is
  byte-correct.)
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

- **erly `erly-io-lib` broken intra-doc links fail erly's `doc` preflight
  stage** (`write.rs:36`, `PrintableRange`/format links; pre-existing from
  erly base `3278ebe7`, confirmed unrelated by two 2026-07-03 erly lanes).
  Fix in the next erly session so the doc stage stops crying wolf.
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

- **`dreamvm-oracle-format` leaf crate (2026-07-03, from the dreamvm-test
  facade).** `dreamvm-test` reuses `dreamvm-test-harness` for the
  committed-TOML oracle format, which drags the full committed fixture set
  into every out-of-tree consumer's dependency graph. Split the
  parser/assert core (load_oracle / parse_term_notation /
  assert_matches_oracle / CallResult) into a tiny leaf crate both depend
  on. Promote when the first out-of-tree consumer exists; noted in
  `docs/crates/dreamvm-test.md`.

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

# Concrete v0.7 residuals with known fix locations (none blocked v0.6)

- **`put_record/6` (opcode 189) -- OTP 29+ native-record creation.**
  Stub landed: modules with opcode 189 load cleanly and a stale call
  raises `error:{badrecord, Id}`. Full impl rated XL: requires
  `Repr::NativeRecord` in `dreamvm-term`, GC integration, per-VM
  `ErtsRecordEntry` table staged across code loads, module-load-time
  registration. Trigger: a real OTP 29 consumer compiles with native
  records (`is_native_record` always branches away in current OTP
  stdlib). See `docs/process/coverage-status.md`.

## Audit round 2 (2026-06-11): cross-crate items with fix locations + decisions

These are the remaining cross-crate items (fix spans crates a single-crate agent
could not touch); each carries its OTP citation, fix location, and decision inline.

### BEAM-compat divergences (v0.7 differential residuals)

- **`+fnl`/`+fnu`/`+fna` warning-mode honoring end-to-end (deferred with reason,
  NOT an inet item).** The `w|i|e` warning-mode suffix parse landed (carried as
  `VmFlags::filename_warning_mode`; `+fnlw`/`+fnlx` report latin1 like OTP).
  REMAINING: honoring the warning mode end-to-end -- the wrongly-coded-name
  channel in `list_dir` rendering -- which DREAM does not surface at all (renders
  undecodable names via per-byte latin-1 fallback). Spans `dreamvm-cli` +
  `dreamvm-bif-file` + erly `fs_ops` (the documented decodable-vs-undecodable
  gap) and is unobservable on the supported UTF-8 target; the carried config
  field is the handoff. Deferred with engineering reason, not abandoned. (The
  inet strict-unknown-option work this bullet was formerly bundled with is CLOSED
  -- see `dreamvm-bif-inet.md` getopts/setopts strictness.)
### Test-infra + oracle discipline (ADR 0008)

- **`dreamvm-cli/tests/support` migration (item 47, started 2026-07-03).**
  ~114 of the ~120 files in `dreamvm-cli/tests/` still hand-roll their own
  byte-identical copies of `mise_otp_root()` / `dream_bin()` / `tempdir()`
  instead of the new shared `tests/support/mod.rs` (which also adds
  `normalize_escript_module_names`, a bindings-aware helper that strips the
  escript compiler's non-deterministic per-run module-name suffix so a full
  OTP-vs-DREAM output diff doesn't spuriously fail on it -- previously each
  test worked around this ad hoc, usually by scraping one output line
  instead of comparing the whole thing). Only the two differential tests
  from the item-39/42 lane (`dream_custom_error_handler_diff.rs`,
  `dream_backtrace_depth_zero_diff.rs`) were migrated as the proof-of-concept;
  migrating the rest is a mechanical, low-risk-per-file, high-file-count
  cleanup -- do it opportunistically when touching a given test file, not as
  a dedicated sweep (thin value per file, real risk of a bulk mechanical
  pass introducing an unreviewed regression across 100+ files at once).
- **jiffy compat residuals (separate v0.6 jiffy-compat items).** DREAM
  implements only `jiffy:encode/1` + `jiffy:decode/1` (no arity-2 variants), so
  all of jiffy's encode/decode OPTIONS (`return_maps`, `uescape`, `pretty`,
  `force_utf8`, `use_nil`, `dedupe_keys`, `copy_strings`,
  `escape_forward_slashes`, `return_trailer`) are out of the current surface.
  Closing the documented divergences (EJSON-tuple decode default, lenient
  integer-key / improper-list / bigint encode, the `invalid_json` vs
  `invalid_literal` atom) and the option matrix are promote-per-consumer.
### Gleam empirical loop (2026-06-22): divergences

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

### Cleanups / low

- **Unpicked-branch review (2026-07-03 audit residue).** The branch audit
  deleted 93 verifiably-merged local branches (both repos); these survivors
  held commits NOT patch-present on main and needed a per-branch decision.
  The VERIFY-THEN-DROP set was adjudicated by CONTENT (patch-ids differ after
  rework) and DROPPED -- all seven dreamvm branches + the trivial erly one were
  confirmed landed-reworked or superseded on main and deleted: decode_packet /
  monitor-`{tag,T}` / gen_udp / code-server ops (rewrite in `decode_packet.rs` +
  `process.rs::monitor_setup` + interp `dispatch_code_bif`), erpc+io daemon
  hosts (`daemon_cmd.rs::install_native_erpc_host` / `install_native_io_host`),
  KA-0/KA-1 (reworked to a LAZY timer: `keystone_kb_boot_readiness.rs` +
  `keystone_kb_logger_olp_lazy_timer.rs` -- the branch's eager-timer approach
  was deliberately rejected), D1 (`erl_flags_to_vm_args` direct token build) +
  D9 (`system_info(schedulers)` reports the real plumbed `SchedulerInfo`
  count via Chain S, superseding the branch's faked `reported_scheduler_count`),
  io_reply `{error,_}` -> `conv_reason_exception` + float_to_list 256-byte cap /
  negative-scientific (`stdlib.rs`), erpc-multicall noconnection reply_tag
  synthesis (`daemon_cmd.rs` + `rpc_erpc_surface_diff.rs`, carve-out now empty),
  and the phase6.3 thread-split WIP (dead-end, superseded by ADR 0014's N-thread
  runtime). erly `worktree-agent-a65ba6bd...` (5 doc/comment fixes) all present
  on erly main. `preserved/livedashboard-os-data-smoke` ADJUDICATED SUPERSEDED
  2026-07-03 (the identical test + fixture edits landed on main via a superset
  commit with the deps-compile fixture fix; verified green 4/4 with real
  LiveDashboard prereqs; branch deleted, worklist #18 removed). Remaining HOLD
  (work for OPEN backlog items):
  `worktree-agent-af354a85...` (rpc/erpc GL io-redirection differential --
  worklist #5), `worktree-agent-abc9e8f6...` (logger rotation/OLP -- worklist
  #49), `probe/ssh-handshake-blockers` (the open ssh reader-starvation
  residual). erly `perf-dist-small-msg-zerocopy` KEPT and promoted to a measured
  lever in `docs/perf/investigate-later.md` (dist zero-copy send; the
  read-buffer-reuse half already landed on main, the `Connection::send_into`
  zero-copy-encode half is the live candidate -- author measured it NULL on the
  small-message 1.5x bar, unproven on bandwidth/high-fanout). Remote calls for
  Daniel: erly `origin/lila/wishlist-changes` (merged) + `origin/lila/unknown`
  (fully picked) are remote-deletion candidates; zeek's remotes have unpicked
  commits -- keep.
- **Remaining RSA-PSS gaps** (`dreamvm-bif-crypto`): distinct `{rsa_mgf1_md, X}`
  where X != signing digest -> `notsup` (the `rsa` crate ties MGF1 to the signing
  digest); a true RFC-8017 MAX-salt (`-2`) verifier. Documented in the crypto
  scope doc; promote when a strict consumer appears.
- **(promote-if-wanted, NOT BEAM-compat) `dream run` `~p` pretty-print wrap.**
  DREAM already renders the `~p` GRAMMAR byte-for-byte; it emits a term flat on
  one line, where OTP's `io_lib_pretty` line-wraps large lists/maps once they
  cross the default print width (one element per line, leading-space indent). The
  VALUES + grammar are identical -- this is print framing only (CLI debug output,
  not `.beam` execution behaviour) -- but it means `dream run`
  stdout is not byte-for-byte comparable to bare `erl` `~p` output without
  whitespace canonicalisation (the soak harnesses strip whitespace before
  diffing). Promote if a byte-exact `dream run` CLI-output differential is ever
  wanted. `crates/dreamvm-cli` (the run-path term printer).
# Cross-cutting design observations

- **Protect the accidental determinism property (2026-07-03).** The shipped
  substrate is close to simulation-ready by construction: clock-free timer
  wheel, one time epoch, per-scheduler exclusive ownership, explicit
  cross-scheduler channels. The property erodes one ad-hoc
  `Instant::now()` at a time -- exactly during active perf work. Cheap
  standing invariant for new substrate code: take `now` as a parameter or
  route through `dreamvm_timer`'s clock; effects through named channels;
  no ambient randomness in scheduler-owned state. A sim harness itself is
  a far-future decision; the invariant is what keeps it purchasable.
- **Opcode coverage at 91.7% (132 active; 11 unsupported).** The
  coverage audit (`docs/process/coverage-status.md`)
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
  per-VM isolation.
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

# Migration documentation (pre-public-release / v0.7)

User-facing documentation gaps. These did not gate the v0.6 milestone
(an internal gate, not a public release); they block external evaluators
and BEAM-user migration, so they ride the v0.7 / pre-1.0 docs pass.

- **`mix test` against DREAM -- complex-suite residuals.** The first-day flow and
  a multi-module OTP-behaviour suite run green (`dream_elixir_mix_project_diff` over
  `tests/fixtures/otp_zoo`). Remaining UNVERIFIED, both needing hex deps:
  `meck`/`code:load_binary/3` mocking and `telemetry`-instrumented tests.
- **`tprof` end-to-end** -- gaps documented in the tprof probe;
  fold into `docs/profilers-guide.md` when closed.

## mnesia

The mnesia surface, the architecture seam (real OTP `mnesia.beam` over DREAM's
ETS/dets/disc_log/file/scheduler), the v0.6 scope by leg (local tables, transactions
incl. the ADR-0022-bridged contended case, distributed 2-node replication), the
conformance battery index, and the residuals are consolidated in
`docs/design/mnesia.md`. Forward residual (fix-on-trigger only): the fragmented-table
`mnesia_frag` deep API beyond basic frag access (the `mnesia_frag` parallel-load flake
is a harness contention artifact, not a behaviour gap).

**Env-specific test blocker (NOT a code gap, verified pre-existing 2026-07-04):** the
distributed `two_node_mnesia_add_table_copy_set_master_partition_matching_otp` battery
(`dreamvm-acceptance --test mnesia_dist`, `#[ignore]`d) fails at the HEAL step on this
box's loopback sandbox -- the cluster forms and `add_table_copy` / `set_master` pass, but
the partition/heal (hard kill9 -> restart -> `change_config(extra_db_nodes)` rejoin)
`rpc:call(mnesia_dist_driver, heal)` times out after 6 probes (~205s). VERIFIED
pre-existing: a clean origin/main build fails identically in the same env, so it is not a
regression; and ENV-specific: the test's own commit notes it "self-skips green in a
loopback-constrained sandbox" and "Verified: 2 passed on a live cluster." This box's
loopback is partially-capable (forms the cluster, reaches heal) so the test does NOT
self-skip -- it runs the heal and times out. Fix-on-trigger: investigate the loopback
kill9->restart->epmd-pinned-rejoin timing (survivor-pinned epmd + ReconnectBackoff
re-dial interplay), or tighten the self-skip so a heal-incapable sandbox skips rather
than fails. Not a v0.7 blocker.

## BIF coverage to 100% (scope discipline #3)

The explicit gap list, driven to zero. The number that must reach zero: any BIF
where DREAM `notsup`/`badarg`s but a STANDARD OTP 29 build SUCCEEDS.

The sweep is now interp-aware (`cargo xtask bif-gap-sweep`). It consults the
`INTERP_DISPATCH_BIFS` allow-list in `crates/xtask/src/bif_gap_sweep.rs` -- the
hand-mirrored set of `erlang:*` MFAs served by interp-dispatch intercepts,
dispatch-loop opcodes (`apply`/`spawn`), or `erlang.beam` wrappers backed by a
registered `erts_internal`/native BIF -- so those no longer over-report. The
2026-06-29 run dropped from 46 false "missing" MFAs to a TRUE residual of 7
(empirically confirmed live: the surviving `erlang:*` MFAs raise `error:undefined`
from the `nif_error` stub on DREAM where OTP returns a value or `badarg`; rerun
the sweep + spot-check before treating any as actionable).

The `erlang:*` residual is at ZERO (`cargo xtask bif-gap-sweep` reports no
DREAM-notsup-but-standard-OTP-succeeds `erlang:*` MFA; the interp-intercept MFAs are
in the `INTERP_DISPATCH_BIFS` allow-list). The sole sweep residual is
`wxe_util:queue_cmd/16` -- OUT-OF-DOMAIN (wx GUI NIF; raises `error:undef` on a headless
OTP 29 build too, so not an "OTP-succeeds" gap; leave visible, not actionable).

REMAINING work to keep the tracked count (DREAM-notsup-but-standard-OTP-succeeds) at
zero is whatever the crypto/`re`/`jiffy`/stdlib clusters surface -- each then either
implemented or classified honest-`notsup`-matching-an-OTP-build-mode with a citation:
- the crypto / `public_key` exotic-curve + PQC tail (implement where a Rust backend
  exists -- e.g. `k256` for secp256k1 -- else honest `notsup`);
- `jiffy` arity-2 + option matrix; `re` PCRE2 residue + `{newline, cr|any}`;
- the per-module residuals under `## Stdlib BIFs` / `## BIF surface gap-fill`.
NIF-absent surfaces (`zstd`, `socket`/`prim_socket`) stay honest-`notsup`-matching
-a-NIF-absent-OTP-build -- COVERED per the bar, not gaps. The sweep is wired to
re-surface drift on a future OTP bump; rerun it (and update `INTERP_DISPATCH_BIFS` if
an intercept is added/removed) to refresh the residual.

---

# v0.6-CONTINGENT -- gated on perf bar

Lands only if `docs/stewardship/performance-bar.md` measurement
says it does. "We might need this someday" is not a trigger.

- **JIT Tier 2** (type-specialized dispatch) + `dreamvm-types`
  lattice consumer. **ACTIVE** -- the ADR-0017 defer condition
  (substrate-first) is now MET: narrow-`Term` shipped, and Tier-2
  increments 1-3 have landed (fixnum `+`/`-`/`*` + `<`/`>=` comparison
  guards specialize to inline native ops over the tagged word). The old
  "17x-1500x gap = representation cost, a template JIT can't close it"
  reasoning is superseded: DREAM's is a SPECIALIZING JIT and it
  demonstrably helps (compute 1.63x on parscale). The live program is
  tracked in `docs/perf/experiments/` (jit-tier2, jit-net-win,
  jit-recursion-deopt), NOT here. Forward remainder for the default-on
  decision (`unsafe-jit` as the eventual default): a QUIET-HOST net-win
  A/B (message-passing is ~2%, needs confirming off a saturated box;
  `jit-net-win.md`) + the recursion correctness cliff
  (`jit-recursion-deopt.md`). See `docs/crates/dreamvm-jit-cranelift.md`.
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
- **Interpreter dispatch encoding axis -- CLOSED, do NOT re-attempt.** The two
  ADR-0018 encoding levers are both ruled out: superinstruction fusion (`move;move`
  in-dispatch lookahead) cut fib dispatch-count 9.1% but REGRESSED wall-clock (+8%
  to +19.5%, reproduced) -- the same codegen-fragility as C12/C13 (`op_move` inlined
  into `run`'s ~70 KB hot loop; a dispatch-count drop is not a wall-clock proxy
  here); and switch->threaded dispatch (`become`/`musttail`) is NO-GO (nightly-only,
  compiler-crash-flagged, ~1.4-1.8x slower on the `&mut Dispatcher` shape). So the
  interpreter dispatch lever is exhausted; the closer is the JIT. Full write-ups:
  `docs/crates/dreamvm-interp.md` + `docs/design/threaded-dispatch-feasibility.md`.
- **JIT reduction accounting (Tier 1)** -- correctness item
  (currently 0 reductions = JIT can spin infinitely). **IN, not
  CONTINGENT** despite living in JIT scope.
- **JIT `BifReturn::Trap` shim correctness** -- correctness; same.
  **IN.**
- **X-register file scale / per-process memory floor -- DE-TRIGGERED on memory.**
  Per-proc RSS is ~4.0 kB (~1.7x C BEAM), below the 32 kB floor estimate, so the
  footprint case is closed (measurement: `docs/perf/status.md`). The heavier
  OTP-faithful lever (a scheduler-shared X-register array save/restored at the
  park/resume context switch, OTP's `ErtsSchedulerData.x_reg_array`) + narrow-`Term`
  NaN-boxing stay AVAILABLE, but the trigger is now the spawn-TIME axis (ring), not
  memory.
- **CATree ETS backend.** Trigger: concurrent ETS contention
  appears under multi-scheduler.
- **Lock-free atom-table read path** (hazard-pointer). Trigger:
  atom intern throughput in profiles.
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

> **The rigs are the meter; the perf home is `docs/perf/`** (rig designs:
> `docs/design/remaining-perf-rigs.md`; how-to-read: `docs/perf/README.md`).
> Follow-on rig work is tracked alongside the levers it feeds in
> `docs/perf/experiments/`.

The exact C-BEAM-relative compute/memory harnesses
(`scripts/perf-throughput.sh`, `scripts/perf-spawn-rss.sh`) exist; the
authoritative post-flip verdict and per-workload levers live in
`docs/perf/status.md` and the v0.6 readiness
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

- **Dist small-msg throughput -- the actionable lever is ERLY-OWNED (async RTT
  path).** The small leg is on the bar boundary (median ~1.45-1.47x,
  host-noise-dominated), not below it. The DREAM-side "per-message encode/copy"
  lever was measured + REJECTED (an interleaved A/B showed NO movement): the 8-byte
  RTT is dominated by the async round-trip machinery (oneshot channel-hop + `select!`
  driver loop + syscall count, p50 ~16 us), not encode allocations, and
  `dreamvm-distribution` is a pass-through into the erly dist-client stack. So do
  NOT re-attempt DREAM-side; the lever lives on the erly async RTT path (routed
  below). See `docs/perf/status.md` Section 4.

- **Phoenix-under-load load rig** (Class-1) -- blocks the HAMT large-map
  trigger + the X-register-scale trigger + the Class-1 bar. Specified in
  `docs/design/remaining-perf-rigs.md` Section 2 (setup, workload,
  measurement, bar thresholds + triggers, and the MANDATORY
  resource-guard discipline -- `systemd-run MemoryMax` + bounded counts +
  timeouts, because the dispatch cliff makes heavy runs a box-killing
  runaway risk). A standalone release-readiness-walk script, not
  `just preflight`. The rig exists (`scripts/perf-phoenix-liveview-load.sh`,
  4 modes); use it for the owed quiet-host re-runs.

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
  `docs/perf/status.md`.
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
  Each is a rig-extension, not a Gate-2 lever.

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
- **Wave 1 -- DREAM-side `.boot` `$ROOT`/`$<Var>` consume.** The erly resolver
  (`erly_boot_script::resolve_paths`, OTP `init.erl::fix_path` parity) exists on
  erly main; DREAM-side consume is gated on the daemon populating
  `CodePathSources::boot_paths` (today empty --
  `dreamvm-code-server/src/boot.rs::path_dirs`), not wired until a live consumer
  exists.
- **Wave 2 (additive erly API + trivial DREAM consume; erly-first ordering):**
  - **`+pc unicode` `~p` printable-range wiring** -- the erly-io-lib unicode-range
    path exists but is unreached (write.rs: "No consumer wires `+pc unicode`").
    RESIDUAL = thread a `PrintableRange::Unicode` selector from a DREAM `+pc unicode`
    flag into `print_single_line`. M/S, erly API tweak + DREAM flag consume.
- **Wave 3 (ownership/API design, then mechanical DREAM swap):**
  - **`erly-crashdump` public `CrashDump` builder** -- add an owned/builder
    constructor (today reader-output-only via `from_bytes`), then DREAM swaps
    `dreamvm-logging::emit_text` -> `erly-crashdump-encode` (fence guards
    non-regression). M (the lifetime/ownership design is the work; 1.0 candidate).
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

## 5. OTP-version-bump dry run
Run all DREAM tests against the next OTP minor; surface every
divergence.
Trigger: when the OTP bump becomes ripe (Phoenix-dep forcing).

## 6. Perf bar measurement sweep
Run the v0.6 perf workloads (Phoenix LiveView under load, ring/fib/
sieve/gen_server/ets compute, dist throughput, cold start) against
current main. Record numbers.
Trigger: after substrate cleanups land; rerun on each substrate chunk.

## 7. Cluster ops smoke
Drive `release_handler` rolling upgrade across 3 nodes; net
partition + heal; node drain; dynamic add / remove. Plan doc at
`docs/process/cluster-ops-smoke-plan.md`. Remaining piece: full
release_handler end-to-end, gated on Chain A.
Trigger: after `release_handler` scaffolding + Chain A land.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`. Cliff map +
empirical re-runs in `docs/process/rebar3-empirical-investigation.md`.

Forward surface: `shell`, `eunit`, `ct`, `release` not yet exercised through
the loop. (`REBAR_OFFLINE=1` skips the inets/httpc dep-fetch for hermetic runs.)

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime. Static dependency analysis landed at
`docs/process/dialyzer-empirical-investigation.md`; the launcher +
sequence + readiness in `docs/design/dialyzer-typer-compat.md`.
Trigger: after dialyzer scoping pass lands.

Residual: **DT-6 full-PLT perf** (CONTINGENT) -- the erts PLT build is ~525x
C BEAM on the interpreter, a cost boundary that rides the Gate-2 dispatch lever,
not a dialyzer-specific fix.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM. Empirical investigation landed (archaeology; superseded by `docs/design/ct-run-compat.md`).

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

The embedded-OTP single binary (`dreamvm`, feature `embedded-otp` default-on)
is shipped. Open follow-ups:

- **Embedded Elixir stdlib -- residuals.** `dreamvm` self-contains the pinned Elixir
  stdlib (feature `embedded-elixir`). Residuals (both expected, not blockers): (1)
  hex/mix PROJECT deps are still per-project, not embedded -- only the stdlib is
  bundled; (2) the embedded `-elixir_root` uses a clean `<root>/lib` (no `bin/..` shim,
  since archive keys are `lib/...`), so `mix release`'s `Code.delete_paths` eex-prune
  edge may differ from disk Elixir -- the core `elixir`/`iex`/`mix` CLI surface is
  unaffected.
- **Gleam embedding -- NOT the same shape (declined, with reasoning).** Unlike OTP
  and Elixir, Gleam has no system-installed runtime stdlib for DREAM to bundle: the
  `gleam` compiler is an external Rust binary, and a compiled Gleam program vendors
  `gleam_stdlib` (a hex dep) into its OWN build output as plain `.beam` that runs on
  bare OTP. DREAM already runs Gleam-compiled `.beam` (it is just BEAM bytecode), so
  there is nothing VM-level to embed analogous to the OTP/Elixir stdlib. The only
  conceivable analog -- bundling `gleam_stdlib.beam` -- is a per-project dependency,
  not a system runtime, so it does not belong in the binary. Revisit only if a
  concrete "run a Gleam build with zero on-disk deps" need appears.
- **epp `-include_lib` materializes headers to a TEMP FILE** (epp opens non-raw,
  needs a `file_io_server` device, not a raw fd). Works, but a smell: per-include
  temp-file write + cleanup-on-kill risk. Follow-up: a proper in-memory
  `file_io_server` device backed by the embedded blob.
- **Tiny-exec-wrapper fallback** for filesystems without symlink support (the
  `dreamvm link` alternative) -- documented, not implemented.

# Multi-scheduler (N=CPU default) residuals -- v0.7 / follow-up (2026-06-24)

> **The parallel-scaling (R6) program is now seeded in `docs/perf/`** -- see
> `experiments/scheduler-decoupled-delivery.md` (the steal re-enabler) +
> `scheduler-socket-pin.md` (serving scaling). The flat-+S root is two
> redistribution mechanisms switched OFF, not a missing primitive. Residuals
> below feed those seeds.

The N=CPU default is shipped. Known residuals (multi-scheduler, K-A):

- **io-strand / reader-starvation dispatch cliff** under HEAVY N>1 contention:
  the io-reply leg of the migration strand can lose a trailing `io:format` line
  (`dream_mnesia_deep_diff` flaked under full-acceptance load; retry-absorbed by
  real tests today). **LIKELY the same root cause as the +S>1 serving stall
  (2026-07-03): steal migration corrupts cross-scheduler reply delivery.** Now
  mitigated for the daemon serving path (steal-off), but the underlying
  migration-delivery seam is the ADR 0022 follow-up. See
  `docs/perf/experiments/serving-multisched-stall.md`.
- **serving does not core-scale (updated 2026-07-03).** The old "pin
  socket-holders non-stealable" mitigation was RELAXED by R6 #32 -- which
  UNMASKED a correctness disaster: a stolen connection handler severs its
  scheduler-pinned socket I/O and MISROUTES its gen_call replies (the serving
  stall), and the churn tripped an ETS tid_term use-after-free -- both found +
  fixed 2026-07-03. Serving now deliberately runs STEAL-OFF (correct, at the S1
  dispatch floor). Serving core-scaling returns only when ADR 0022's FIFO-safe
  migration + socket-follow repairs the delivery seam (the true remaining R6
  half). `docs/perf/experiments/serving-multisched-stall.md`.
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

> **MIGRATED to `docs/perf/`.** The v0.7 perf program (the type-specializing
> JIT keystone, the R6 scheduler-scaling co-headline, narrow-Term residual,
> dispatch levers, cold-start, dist/io_uring, NIFs) is seeded in
> `docs/perf/experiments/`; the bar is ADR 0023 (parity-or-best-safe-Rust); the
> deeper unmeasured data-model wins (atomic-refcount, boxed-term arena, flat
> tuples, refc binaries, ErlPid keying, ETS keyed-select) are in
> `docs/perf/investigate-later.md`. The text below is retained as orientation.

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
the real-application aggregate (Application-latency), not the dispatch ratios. The
dispatch-dominated proxies (fib + message-saturation + sieve + ring) are
tracked DIAGNOSTICS -- the oracle is BeamAsm-JIT (`emu_flavor=jit`), so the
comparison is interpreter-vs-JIT and 1.5x is structurally unreachable by any
v0.6-scoped interpreter lever. The dispatch cliff is ~26x/thread saturation,
~46x fib. The real dispatch closer (the type-specializing JIT) is v0.7.

- **(v0.7) State-residency dispatch -- next lever.** The first state-residency
  experiment (hoisting `ip`/`fcalls` into register-resident loop-locals) banked a
  ~5% tight-loop win; the next lever is the x-registers, still POINTER-RESIDENT
  behind a `&mut self` borrow conflict. The remaining big dispatch gap is the
  JIT's to close. Owner `dreamvm-interp.md`.
- **The dispatch cliff -- cheap squeezes, SPLIT by scope discipline #1
  (owner: `dreamvm-interp.md` "Gate-2 dispatch performance").** Narrow wins that
  never close the cliff (the JIT does), triaged:
  - **v0.6-IN (easy + safe, take them):** reduction/yield-check batching;
    immediate fast-path tightening. Known-cause, low-risk, no representation
    change -- per discipline #1 these are v0.6, not deferred.
  - **v0.7 (known-but-risky):** the sound exact-X-register rootset (~19% sieve,
    reclaims the C12-revert cost) needs an independently-verified interp-lowering
    live-X source; the last attempt caused the GAP-9 UAF, so it stays v0.7 behind
    a sound mechanism, not a quick win.
  - **EXHAUSTED + proven insufficient (do not re-attempt):** IR move-elim (erlc
    pre-coalesces), operand pre-resolution (done), inline superinstructions
    (codegen-layout regression), switch->threaded dispatch (NO-GO: nightly +
    measured regression, `docs/design/threaded-dispatch-feasibility.md`).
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
- **Application-latency -- the aggregate application latency rig.** The v0.6
  perceptible-latency confirmation (ADR 0019/0020) -- a REPORT, not a hard
  1.5x throughput gate. Full design, metric, attribution, and the sequenced
  work items live in the `## Application-latency -- aggregate application latency gate`
  section under `# v0.6-IN`. Decided: geomean-of-per-class-ratios over the
  GATING real-app classes, gated at `+S1`, in-VM counter attribution; the
  synthetic dispatch proxies (fib, max-rate saturation) are report-only
  diagnostics and do not fire the anti-cliff. Their breach is the expected
  interpreter-vs-JIT floor -- the evidence that the JIT (v0.7) is the closer.

Scattered perf prose elsewhere in this file (the `## Substrate` R6
entries, the `## GC + reduction model` dispatch-match-tax entry) is
subsumed here -- those entries carry the per-site detail; this section is
the priority + the map.
