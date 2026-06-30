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
the state-residency experiment is resolved (gate-5).** => this differential-parity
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

# v0.6-IN -- BEAM-compat parity

> **TOP PRIORITY: drop-in compat binaries.** Making `erl`, `erlc`,
> `escript`, `elixir`, `iex`, `mix`, etc. behave identically when
> basename-invoked from a user's PATH (correct argv[0] dispatch + faithful
> args/flags) is the lead functional-parity goal. Remaining work:
> **CB-4 basename-dispatch + flag fidelity** (spec'd in
> `docs/design/compat-binary-install-and-arity.md`). **CB-4b** (FHS/`$ROOT`
> system-install layout) is DE-EMPHASISED -- a test PATH dir suffices for
> validation; a real installer is packaging, not a v0.6 goal. The **CB-4u**
> usability floor (boot completes in tolerable time + memory) is a
> functional prerequisite of the drop-in goal -- distinct from the Gate-2
> *ratio* (within 1.5x of C BEAM), which is deferred to v0.7. Newly-surfaced
> compat-tool functional gaps ride this lane until the drop-in PATH story
> is ready. dialyzer's erts-PLT full build remains a per-instruction cliff
> (a substrate/ratio concern, not a `--version` usability-floor question).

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

Remaining work (the rig itself -- `/api/work` endpoint + differential test,
`mixed`-mode load driver, `scripts/perf-phase05-aggregate.sh` +
`phase05_attribution.escript` + `phase05_verdict.py` -- is on `main`):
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

- **(low-priority cleanliness) Boot-driver "retry on Drained" special-case
  accretion.** The synchronous boot driver (`-s`/`-run`/`-eval`/escript,
  `boot_executor`/`drive_until_exit`) answers "quiescent vs waiting on external
  IO/timers" with an ad-hoc, growing retry-on-`Drained` list (trap futures,
  sockets, ports, receive-timer -- each a point-fix); a unified predicate ("any
  process parked on an unresolved external condition -> not done") would be cleaner.
  This is now CLEANLINESS-ONLY, not a bug: the B-CT-TSSPIN inverse failure
  (test_server timetrap busy-spin -- the CT MVP gate) is CLOSED -- the boot driver
  parks on a pending timer (locked by `boot_driver_parks_on_pending_timer_does_not_
  spin`). See `docs/process/design-review-2026-06-15.md` #2.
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
  parity. See `docs/process/v0.6-readiness-audit.md` Gate-2.

## Arena (C4 copying-collector)

- **Off-heap retention-store rule (standing discipline).** Any new long-lived
  `Term` store must detach at the boundary via `OffHeapTerm`/`copy_into(off_heap)`;
  a live-arena destination (mailbox send, trap-resume, ETS read copy-out) stays
  raw and is covered by the debug-build `Term::debug_assert_off_heap` checker.
- **Per-pool GC variation** (multi-scheduler concern).
- **Old-gen initial capacity.** Currently `2 * INITIAL_HEAP_SIZE`
  (466 slots); BEAM starts at 0. Subtle but observable.

## Term representation

- **Narrow `Term` follow-on N4 -- GOVERNED BY ADR 0013 (Accepted).**
  Remaining on the ADR 0013 roadmap (N0-N3 tagged-word flip done; N5 magic
  refs LANDED -- `Boxed::MagicRef` projecting as `ReprView::Ref` so
  `is_reference/1` is true for `ets:match_spec_compile` / `re:compile` /
  `binary:compile_pattern`, OTP-29 observable-matched): **N4** (bignum/float
  boxing perf guard). N4 is a PERF guard, not an OTP-parity gap -- gate it on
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
- **Refc-binary repr / zero-copy send -- bit-binary chunk 6.** The
  `BitBinary` `Arc<[u8]>` backing serves this; binary cloning on send is
  a measured Phoenix HTML broadcast cost. Perf follow-on, behind a
  criterion benchmark.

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
  including `eof` for a non-interactive node). REMAINING (v0.6-IN, scope locked
  2026-06-29): the interactive `-remsh` DEVICE on the remote node (real keystroke
  input) -- the remote-GL routing seam is complete; this is the remaining
  interactive `user_drv`/`prim_tty` device on the remote node, ORTHOGONAL to the
  routing seam. `-remsh` into a running node is a daily cluster-ops action and part
  of the multi-node "feels the same" story, so it is v0.6, not deferred. Builds atop
  the existing interactive tty stack (the local REPL `user_drv`/`prim_tty` is
  byte-exact over a pty). FORWARD CONSTRAINT (CB-6 `erl_call`): `erl_call` is a thin dist client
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

- **`process_flag(error_handler)` already wired**, but module-loaded
  dispatch fallback still needs more empirical coverage of Elixir's
  `Kernel.ErrorHandler` path.
- **(v0.7) `message_queue_data => off_heap` fragment storage.** The off_heap leg's
  v0.6 observables are done + differentially verified: `process_info(P,
  message_queue_data)` returns the mode, and an off_heap mailbox correctly bypasses
  the `max_heap_size` fold (on-heap victim killed, off_heap sibling survives vs OTP
  29). What remains is the perf optimization -- storing each message in a per-message
  heap fragment NOT scanned by the receiver GC -- which is only observable once the C4
  copying collector is live-wired (S3); the off_heap path is already coded behind
  `#[cfg(feature="unsafe-arena")]` (`copy_message_home -> Arena::off_heap`), dead code
  until the collector ships => v0.7. (`priority` low|normal|high|max is a SHIPPED v0.6
  fidelity feature -- the four-lane PriorityQueue with OTP's max/high-strict +
  normal/low 1:8 ratio, Task priority synced from flags at every re-enqueue.) See
  `docs/design/process-flag-priority-and-offheap.md`.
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

- **(optional) signal-ordering chunk 4-5 residual.** The unified-inbox arrival-order
  reshape is LANDED end-to-end (chunks 1-3): behavior + in-place drain + the cleanup
  (parked-case branch deleted, orphaned `dreamvm_mailbox::Mailbox` +
  `dreamvm_process::SignalQueue` retired). Validated against the full workspace,
  conformance, GC-under-copying-collector, and multi-node Phoenix acceptance. Two
  optional tail items per `docs/design/signal-message-arrival-ordering.md`: chunk 4 --
  a criterion A/B re-confirmation of the message hot path (chunk 1 already measured
  ~27% faster, so this is corroboration, not a gate; the `Inbox` selective-receive
  micro-bench retired with the old mailbox benches is RE-ESTABLISHED as
  `dreamvm-process/benches/inbox_recv.rs`). chunk 5 -- optional `.beam`-fixture
  breadth for arrival-order edge cases. None block v0.6.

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
- **Retire the `put_chars`/`setopts`/`getopts` intercepts** that
  shadow OTP `io.beam`. The io_server protocol substrate (phases
  A-D) is in place; confirm it has proven solid before retiring.
- **`peer` module substrate -- residuals (the `standard_io` round-trip works).**
  Rechecked 2026-06-29 after B1 (`net_kernel:start`) landed. The `net_kernel`
  blocker is GONE: an eval-spawned worker calls `net_kernel:start([origin,
  shortnames])` -> `{ok, Pid}`, `node()` becomes `origin@host`, `is_alive()` is
  `true`. Each peer mode then hits a distinct, deeper residual:
  - **Default-dist `peer:start_link/1` -- DONE 2026-06-29.** A `dream` node starts a
    default-distribution peer child (`peer:start_link(#{name=>..., host=>...,
    args=>...})`) and the child connects back over Erlang distribution: `{ok, Pid,
    Node}` with the child in the origin's `nodes()`, byte-matching OTP 29.0.1
    (verified against two real `erl` nodes + the `peer_boot_concurrency_diff`
    acceptance test driving the real `peer:start_link/1` ->
    `started=peerchild@host|connected=true`, passing for real not self-skip). Two
    coupled substrate gaps were in the path, both closed:
    (A) BEAM-triggered outbound connect (connectnode lane): the daemon serve loop
    drains BEAM-triggered connect requests (`drain_beam_connect_requests`) + dials
    via `DreamNode::connect`; `net_kernel:connect_node/1 -> true`, `net_adm:ping ->
    pong`/`pang`. This was a BROADER v0.6 distribution-parity win, not peer-only --
    libcluster's epmd strategy + `:rpc` to an undialed node tripped the same wall.
    (B) Boot concurrency (peer-boot-concurrency lane): `start_custom_user_process`
    ran `peer:start/0` synchronously at `daemon_cmd.rs::run_node` BEFORE the dist
    serve loop, so the child's connect-back `gen_server:call(OriginProcess,
    {starting, node()})` deadlocked to `{'EXIT', timeout}`. Fix: gate the
    synchronous start to the non-distributed path (`config.node.is_none()` --
    standard_io peer unchanged); on the distributed path DEFER + SPAWN the `-user`
    process immediately before `run_until_signal` so the serve loop drives it
    concurrently with the dist receive loop (preserving the boot-order invariants:
    spawn lands AFTER the listener bind + `wait_sync_nodes` barrier + node-pool
    snapshot push). Plus a second fix: `gen.erl::do_call` monitors the remote PID
    BEFORE the request send, but DREAM only auto-connected the `{Name, Node}`
    monitor arm; the raw remote-PID monitor arm now also enqueues the dial + marks
    the node pending so the `[noconnect]` send buffers onto the forming connection
    (`dreamvm-bif-erlang/process.rs`).
    NATIVE-HOST OUTBOUND CONNECT -- DONE 2026-06-30 (interactive-dist-connect lane).
    On the SCRIPTED-BOOT path (Elixir / iex / release `.boot`, or any `erl` that
    injects `-boot no_dot_erlang`) the `dreamvm_net_kernel` BEAM shim is not started,
    so the NATIVE `net_kernel` host owns the name and replied `{error,not_supported}`
    to `{connect,_,Node}` -- so `net_kernel:connect_node/1` could not DIAL OUT. Fixed:
    the native host now parks the dial on a SHARED connect queue relocated to
    `dreamvm-resources` (`connect_queue`) -- the same queue the daemon serve loop
    already drains (`drain_beam_connect_requests`, no new drain wiring needed). Seam
    (Daniel-approved): `host-runtime(8)->resources(5)` downward, `bif-erlang(6)` stays
    a dev-only host-runtime dep (NOT promoted); `bif-erlang::lifecycle` keeps its
    front doors as liveness-gated shims delegating to the shared queue; the queue's
    reply is a `Box<dyn FnOnce(bool)+Send>` callback so resources stays tokio-free.
    `cargo xtask check-layers: ok`. Verified: `interactive_dist_connect_diff`
    (acceptance, OTP-vs-OTP oracle-gated) FAILED pre-fix (`{error,not_supported}`),
    PASSES after (`connect_node->true`, target in `nodes()`), byte-matching OTP
    29.0.1 on my own 2-node oracle. No regression (`beam_triggered`/`peer_boot` 1/0).
    THREE residuals surfaced (none blocking; all forward-looking):
    (a) **Distribution-STARTUP ordering -- DONE 2026-06-30 (dist-startup-ordering
    lane).** OTP brings net_kernel up from `-name`/`-sname` during kernel-app start,
    BEFORE `init` runs `-eval`/`-s`/`-run`; DREAM dispatched those MFAs at the shim
    phase BEFORE the dist bring-up, so a bare `-noshell -name X -eval` minimal boot
    had `is_alive()=false`, `whereis(net_kernel)=undefined`, `connect_node->ignored`,
    and a `net_kernel:start` there wedged BootExecutor. FIX (daemon_cmd.rs ONLY -- no
    sched/BootExecutor touch needed): on the DISTRIBUTED path, DEFER the shim
    `-eval`/`-s`/`-run` MFAs to run AFTER the full dist bring-up, concurrently with
    the serve loop (`spawn_erl_shim_flags_concurrent` inserted right before
    `run_until_signal`, gating the synchronous shim dispatch on `config.node.is_none()`
    -- mirrors the 2871ab7b `-user` deferral). The net_kernel:start-during-eval wedge
    DISSOLVED (the MFA no longer runs under the synchronous BootExecutor; net_kernel
    is already up). Subtle catch: a bare `erlang:spawn(M,F,Args)` bypasses the interp
    call-dispatch intercepts (broke `-s init stop`); fixed by wrapping each MFA as
    `erlang:spawn(erlang, apply, [M,F,Args])` (the apply/3 indirection fires the
    intercept, matching the boot driver). Verified: my own OTP differential
    `-noshell -name X -eval` -> `ALIVE=true NK=true CONNECT=true NODES=[target]`
    (was false/undefined/ignored/[]); non-dist path byte-identical; all 5 dist diff
    tests + conformance 5/0 + workspace 629/0. Subsumes the old "net_kernel
    boot-eval-DIRECT hang" residual.
    (b) **`-remsh` -- RESOLVED for v0.6 (corrected 2026-06-30).** Re-scoped after
    reading the AUTHORITATIVE `docs/process/user-drv-remsh-investigation.md` (STATUS:
    RESOLVED, all 4 phases landed 2026-06-06): there are TWO directions.
    * TARGET (`erl -remsh dream@host`, OTP client -> DREAM target) = the v0.6-IN
      capability = DONE. Phases A-D landed + tested (dreamvm_user_io registers as
      `user`; synchronous io_request round-trip; io:get_line/get_chars/get_until;
      -remsh passthrough). Post-dist-work re-verified 2026-06-30: a dream `-name`
      node has `whereis(user)=<pid>` + `is_alive()=true`, and the inbound connect +
      reply-OUT-over-dist paths (residual (c)) carry the cross-node shell io.
    * CLIENT (`dream erl -remsh n@host`, DREAM as the connecting client) = PRINCIPLED
      OUT-OF-SCOPE: it needs the full `user_drv` + `prim_tty:init/1` + `group` TTY
      controller stack, which a HEADLESS VM does not have (`prim_tty:init/1` would
      `undef`). Documented known limitation; the workaround is "use OTP `erl` as the
      remsh client." The earlier piped-`dream erl -remsh` HANG was this out-of-scope
      client direction -- NOT a v0.6 gap. No pty-harness lane needed.
    `-remsh` is v0.6-IN, so this is the one to nail down -- do NOT claim remsh works
    until proven on a pty.
    (c) **Inbound `net_adm:ping` to a scripted-boot node -- DONE 2026-06-30
    (inbound-ping-pong lane).** ON the v0.6 Phoenix-clustering headline (a peer
    pinging an Elixir/Phoenix dream node). Was HANGING (not `pang`): inbound CONNECT
    worked but `net_adm:ping`'s `'$gen_call' {is_auth, FromNode}` (infinity timeout)
    to the native-host `net_kernel` was never replied. ROOT CAUSE = reply-OUT: the
    inbound gen_call DID reach `serve()`, but `reply_gen_call` pushed a
    `HostOp::Reply` whose scheduler drain is a LOCAL `table.send(from_pid)` -- the
    caller pid is on the REMOTE pinger node, so the send returned false and the reply
    was silently dropped (that is exactly why the bare `IsAuth -> yes` serve() arm
    was inert). FIX (`dreamvm-node-substrate::reply_gen_call`): branch on
    `is_local_pid(from_pid)` -- LOCAL caller -> `HostOp::Reply` (unchanged); REMOTE
    caller -> route the reply over dist via `HostOp::Send`, mirroring OTP
    `gen:reply/2` (`[alias|Mref]` -> `DOP_ALIAS_SEND`, bare `Mref` -> `DOP_SEND`),
    reusing the existing `apply_host_send`/`pending_dist_sends` infra (scheduler drain
    + dist transport untouched). The `is_auth -> yes` arm landed HERE, now exercised
    by ping. Verified: `inbound_ping_diff` (acceptance, OTP-vs-OTP oracle-gated)
    FAILED pre-fix (hang), PASSES after; my own check: inbound OTP->DREAM ping=pong
    (the formerly-hanging setup), outbound dream->OTP ping=pong (no regression),
    workspace 628/0. Local-caller branch byte-identical so the daemon/peer/interactive
    paths are unregressed (beam_triggered_connect_diff 1/0). Zero erly changes.
    VERIFY-ITEM (Elixir-release): confirm a release boot brings dist up BEFORE
    `run_start_apps` -- a dist-dependent Application start callback running before
    L2659 would hit residual (a). (`-detached` flag rejection was FIXED earlier:
    `check_compat_flag_support` now classifies it `Passthrough` via
    `erl_shim_wants_shell`, mirroring `-nohup`/`-no_epmd`.)
    (d) **Elixir launcher dist flags -- DONE 2026-06-30 (elixir-dist-flags lane).**
    `dream elixir/iex --name X --cookie C` gave `nonode@nohost` (OTP gives a
    distributed node) -- `main.rs::elixir_erl_flags` dumped ALL user args after
    `-extra`, so OTP `bin/elixir`'s dist switches reached the `:elixir` CLI as plain
    (ignored) args instead of being translated to erl flags BEFORE `-extra`. FIX
    (dreamvm-cli only): ported `bin/elixir`'s parse loop
    (`parse_elixir_launcher_args` -> erl-pre / elixir-post / iex-mode, verified
    switch-for-switch vs `ELIXIR_CLI_DRY_RUN=1`): `--name`/`--sname` -> `-name`/
    `-sname`, `--cookie` -> `-setcookie`, `--erl "SW"` -> spliced, `--erl-config`/
    `--vm-args`/`--boot`/`--boot-var`/`--hidden`/`--logger-*-reports` translated, all
    BEFORE `-extra`; `-pa`/`-pz`/`-e`/`--no-halt`/`+iex` stay AFTER (Elixir-side); the
    injected `-boot no_dot_erlang` yields to a user `-boot`. `mix --name` correctly
    NOT distributed (`-S` terminates parsing, matching OTP `bin/mix`); the distributed
    path is `elixir -S mix --name`. Verified: my own `dream elixir --name` ->
    alive=true node=elx@127.0.0.1, `iex --sname` -> alive=true; diff test 4/0
    (failing-first proven); gate + workspace 630/0. `$ELIXIR_ERL_OPTIONS` env-var
    splice -- DONE 2026-06-30 (`1fb54c41`): honored in `assemble_elixir_launcher`
    (after `-pa`, before `-s elixir start_cli`, whitespace-split like `--erl`),
    verified `ELIXIR_ERL_OPTIONS="-name n@h"` -> distributed node. Two-node
    `dream elixir --name` CLUSTERING e2e-verified + guarded by
    `dream_elixir_cluster_diff` (ping->pong + Node.list + cross-node erpc).
    - **`erlang:port_close/1` link-exit -- FIXED 2026-06-29.** OTP's
      `erts_port_exit(BIF_P, 0, ...)` terminates the port with reason `normal`
      and propagates it over the open-time atomic owner<->port link; a trapping
      owner receives `{'EXIT', Port, normal}`, a non-trapping owner is unaffected.
      DREAM's `port_close` arm in `dreamvm-interp::try_intercept_port` discarded
      the owner and sent nothing, so `peer:init/1`'s `catch erlang:port_close(P),
      receive {'EXIT', P, _} -> ...` blocked forever. Fix is INTERP-LOCAL: the
      arm captures the closed port + owner from `port_close`, and after the
      `port_table` borrow ends, gates on the owner's `trap_exit` and delivers
      `{'EXIT', Port, normal}` via the existing `deliver_send` path (no
      `dreamvm-process`/`-sched` change). `dreamvm-port::ops::port_exit_message`
      builds the tuple. Isolated repro now byte-matches OTP (`normal`); a
      non-trapping owner stays alive with no message. Residual: under an active
      seq_trace token on the owner, `deliver_send` bumps the owner's send serial
      (the message path's caller-side update) -- a fully-faithful version would
      reuse `deliver_port_badsig`'s direct `push_with_token`, but that needs a
      `deliver_port_exit` sibling in the reserved `dreamvm-process` table. Covered
      by `crates/dreamvm-cli/tests/dream_port_exit_getifaddrs_diff.rs`.
  - **TCP alternative connection (`connection => Port` / `{Ip,Port}`)** -- the
    `{Port, _}` socket mode, distinct from `standard_io` and from default-dist
    (it is an alt-connection over a socket, so `nodes()` does NOT include the
    child). `prim_inet:async_accept/2` is already wired (`dreamvm-bif-inet`
    `n_async_accept_2`). The `inet:getifaddrs()` blocker BELOW is now FIXED, so
    `peer:maybe_listen/1` no longer crashes; the alt-connection child-spawn /
    accept path is UNVERIFIED beyond that.
    - **`inet:getifaddrs/0` -- FIXED 2026-06-29.** `peer:maybe_listen/1` calls
      `inet:getifaddrs()` -> default `inet` backend ->
      `prim_inet:getifaddrs(Socket)`, which `function_clause`d at
      `prim_inet.erl:1108` because DREAM's socket is `Ref`-shaped and the clause
      guards `is_port`. `inet:getifaddrs/0` was also broken standalone. Fix:
      native `inet:getifaddrs/0` BIF in `dreamvm-bif-inet`
      (`crates/dreamvm-bif-inet/src/getifaddrs.rs`) shadowing the Erlang path,
      walking the host's `getifaddrs(3)` and returning the OTP
      `{ok, [{Ifname, Ifopts}]}` shape. Byte-matches OTP 29.0.1 on the same host
      (interface names, flags, addrs, hwaddr). Covered by the diff test above +
      module unit tests.
- **`net_kernel:start/1,2` on-demand distribution (B1) -- residual follow-ups.**
  (B1 landed; mechanism in `docs/design/b1-net-kernel-start-on-demand-dist.md`.)
  - **DRY: collapse the duplicated dist-leg sequence.** `serve_on_demand_dist_step`
    (`daemon_cmd.rs`) inlines the same accept/flush/poll/disconnect legs as
    `run_until_signal`; collapse both into a shared `serve_dist_step(node,
    scheduler)` extraction when a clean acceptance gate (liveview + multi-node
    Phoenix) is available to re-validate the daemon loop (the design's preferred
    variant).
  - **`net_kernel:start` from the boot `-eval` expression itself hangs** (the
    layer-9 bring-up needs its own `block_on`, a nested-runtime panic inside
    `BootExecutor::drive_until_exit`). Works from any process the eval spawns / app
    / shell code. To make the direct boot-eval case work, give `drive_until_exit`
    an idle hook the daemon supplies to drain + bring up via `tokio::spawn`.
  (`dreamvm-bif-inet.md`, `dreamvm-cli.md`)
- `meck`, `proper`, `triq` verification once `apply_fun` trap+resume
  + `code:load_binary/3` + `function_exported/3` land.
- `stdlib:zstd` (OTP 28+ NIF-backed compression). No Rust impl in
  DREAM; would undef on any call.
- `kernel:erl_debugger` (OTP 28+ process debugger). Gated on
  `erts_internal:breakpoint/4` BIFs above.
- OTP 27+ native coverage BIFs: `code:coverage_support/0`,
  `code:get_coverage_mode/{0,1}`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:set_coverage_mode/1` -- real implementation
  (honest stubs are in place; `coverage_support/0` returns `false` so `cover.erl`
  falls back to the form-patch path without crashing).
- `OTP_VERSION` file at install root for release tooling (`mix`,
  `kerl`, `mise`, `asdf` read it) -- folded into the CB-4b install layout
  (`docs/design/compat-binary-install-and-arity.md` section 2.2).
### Stdlib coverage gaps (2026-06-12)

OTP 29.0.1 BIF-backed exports cross-checked against DREAM's registries.
Remaining open gaps:

- **`zlib:set_controlling_process/2`** -- needs scheduler pid context
  (BIFs do not receive pid); low priority, deferred until a consumer.
- **`re` `{offset, N}` option** (latent) -- `run_inner` does not advance
  the scan to N (re-scans from 0); only matters if the `re.beam` `grun2`
  dispatch path is ever activated (DREAM handles `global` natively).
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
  per `docs/process/v0.6-keystones.md` K-B + `docs/design/ka3-ka4-native-file-front-door.md`.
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
  + leave-propagation; `pg_host_wiring`; the 3-node Phoenix.PubSub + Presence
  acceptance), and pg runs as REAL `pg.beam` bytecode with the native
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
  is DONE (CB-4a positional erlexec-arity scan, CB-4c basename dispatch for all 10
  frontends + `dreamvm link` relative symlinks, CB-4f flag-support classifier --
  all in `dreamvm-cli`, differential-tested vs OTP 29.0.1). REMAINING is the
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
  `docs/process/key-parity-sweep-2026-06-12.md`. The former fix-now keys
  are resolved: `statistics(garbage_collection)` is shape-correct
  (`{NGCs, WordsReclaimed, 0}`, not a gap) and `statistics(io)` now
  reports a live cumulative `{{input,In},{output,Out}}` summed over the
  port-driver bytes (`dreamvm_port::io_accounting`) and the console
  byte counters on `VmRegistries` (`io:format`/`io:put_chars` output +
  `prim_tty:read_nif` stdin input). Still uncounted: file/socket bytes
  via the `file`/`inet` BIFs (they bypass both chokepoints). Remaining
  context = the DEFER-to-multi-scheduler keys
  (`run_queue_lengths`/`active_tasks_all`/`microstate_accounting`),
  classified in the observability design section 4. Architectural
  non-fixes documented there too: `time_warp_mode`/`time_offset` (no
  multi_time_warp).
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
- **`return_to` over-emission FIXED (2026-06-29).** `return_to` now fires ONLY
  when returning from a callee that carried a `[local]` call-trace breakpoint AND
  the process holds the `return_to` flag -- the OTP gate (`local && F_TRACE_RETURN_TO`,
  `erl_trace.c:1300`; marker pushed at the call site in `beam_bp.c:1221`). The arm
  is recorded per-frame on the `ReturnTraceMark` (now carries `return_from` +
  `return_to` bits) by `local_call_trace` / the `call_ext` trace seams; `op_return`
  (+ the tail-call `TAIL_TRACE_RETURN_SENTINEL` path) consults the popped frame's
  mark instead of the bare process flag. `CallTraceDecision.return_to` carries the
  `local`-scope half from `maybe_emit_call_trace`. Verified byte-for-byte vs OTP
  29.0.1 across nested-call, tail-call, and `[call]`/`[return_to]`/`[call,return_to]`
  flag-combo `dream escript` differentials; covered by the rewritten
  `trace_hooks::return_to_trace_event_emitted` (now installs a real `[local]`
  breakpoint) + the two `trace_matchspec_oracle` return_to scenarios.
  FOLLOW-ON (minor, untested edge): a chain of MULTIPLE stacked locally-traced TAIL
  calls each emits its own `return_to` for the shared real target; OTP's
  `i_return_to_trace` collapses the walk. Single-traced-frame tail chains match
  exactly. Revisit only if a stacked-tail oracle demands it.
- **Trace match-spec actions that reshape the CURRENT triggering event take effect
  from the NEXT event (post-PAM simplification).** `{silent,_}` (pre-existing),
  `{enable_trace,_}`, `{disable_trace,_}` mutate flags read AFTER the current call
  event, so a flag change is observed from the next event, not retroactively on the
  triggering one. OTP re-reads flags for the current event post-PAM
  (`erl_trace.c:1280`). One follow-on spanning silent + enable + disable; low
  priority (the next-event observable is correct; only the triggering event differs).
- **SASL / `error_logger` reports -- SINGLE-NODE FIDELITY DONE; residual is
  acceptance-class only.** Empirically verified 2026-06-28 (`dream daemon --start
  sasl` vs `erl -boot start_sasl`, force-fresh binary, every report type diffed):
  PROGRESS / CRASH / SUPERVISOR reports + legacy `error_logger`
  (`error_report`/`info_report`/`warning_report`/`*_msg`) all render BYTE-IDENTICAL
  to OTP 29.0.1 (modulo per-VM pids/timestamps/heap) -- DREAM runs OTP's own
  `logger_std_h`/`proc_lib`/`supervisor`/`error_logger` `.beam` over the supervised
  `logger`. The crash-report stacktrace reflects the tail-undef fix (no spurious
  tail-caller frame). Guarded by `dream_supervisor_progress_report_field_set_matches_otp`
  (byte-diffs the supervisor progress-report field set vs OTP) + the existing KA-2
  routing suite. The ONLY remaining surface is multi-node / Phoenix-handler-install
  report routing -- an acceptance-class item, not a single-node BIF/report gap.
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

These are the remaining cross-crate items (fix spans crates a single-crate agent
could not touch); each carries its OTP citation, fix location, and decision inline.

### BEAM-compat divergences (v0.6-IN)

- **pg per-scope host isolation -- cross-node multi-scope routing.** Single-node
  per-scope BIF dispatch is wired (each `dreamvm-bif-pg::host_dispatch` `bif_*`
  routes to the named scope via the `*_in` host methods; `subscriber_map` records
  the scope so subscriber-exit cleanup demonitors in the right scope). REMAINING
  (multi-scope CROSS-NODE, ACC+ERLY-gated):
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
- **Export dual-source-of-truth -- niche, decline pending a real consumer.**
  `function_exported/3` (ExpT-derived registry) vs external dispatch
  (`module.functions`): a HAND-MUTATED `.beam` (ExpT `fact/99`, body `fact/1`) could
  name a non-dispatchable export. Per the trust model, format crates trust bytes from
  the user's OWN toolchain, so a corrupted export table is outside the single-tenant
  threat model; the loader is OTP-faithful (validates ranges, not arity-vs-body).
  Investigated 2026-06-27 without surfacing an actionable real-world divergence.
  Decline unless a GENUINE consumer (not a hand-corrupted fixture) exhibits it.
- **inet `+fn` warning-mode honoring (sub-chunk, deferred with reason).** The inet
  option surface is now STRICT: truly-unknown `setopts` options return
  `{error,einval}` (OTP `prim_inet:enc_opt_val` -> throw, matched exactly for the
  bare-atom and non-atom-keyed-tuple paths; `binary`/`list` bare atoms stay `ok`),
  acceptance-validated (Phoenix/Bandit/ranch unaffected). The `+fnl`/`+fnu`/`+fna`
  flag's `w|i|e` warning-mode suffix is now parsed and carried as
  `VmFlags::filename_warning_mode` (and `+fnlw`/`+fnlx` now report latin1 like OTP,
  fixing a prior divergence). REMAINING: honoring the warning mode end-to-end -- the
  wrongly-coded-name channel in `list_dir` rendering -- which DREAM does not surface
  at all (renders undecodable names via per-byte latin-1 fallback). Spans
  `dreamvm-cli` + `dreamvm-bif-file` + erly `fs_ops` (the documented decodable-vs-
  undecodable gap) and is unobservable on the supported UTF-8 target; the carried
  config field is the handoff. Deferred with engineering reason, not abandoned.
### Test-infra + oracle discipline (ADR 0008)

- **ClusterLab `NodeKind::CBeam` daemon-level differentials self-skip in
  loopback-constrained sandboxes -- CI runs them for real.** The
  `cross_node_alias_demonitor_diff` + `cross_node_exit_named_alias_diff`
  differentials boot a full DREAM daemon + a real `erl` peer and rely on the
  daemon-level auto-connect mesh (`cluster ping` pong both directions). In a
  sandboxed-loopback environment (e.g. the main-agent session host) that mesh
  does not form, so the tests SELF-SKIP GREEN (printing
  `SKIP ... connection never formed`) rather than fail -- the same posture as
  `mnesia_dist`. They run for REAL in CI / the worktree-agent environment (that
  is where the creation-normalization divergence was caught and the fix
  confirmed). DO NOT read a green `cargo test` of these in a constrained sandbox
  as a real C-peer pass -- check stderr for the SKIP sentinel. The in-sandbox
  DREAM<->C-BEAM proof is the WIRE-level `dreamvm-distribution/tests/cbeam_peer.rs`
  (`dream_connects_to_real_cbeam_and_round_trips`), which uses a direct
  `PeerConnection` (no daemon mesh) and passes for real here (full handshake23 +
  creation exchange). Possible follow-up: teach ClusterLab a loopback-robust
  C-peer connect (explicit `net_kernel:connect_node` from the erl side, or a
  hostname/epmd tweak) so the daemon-level differentials run in-sandbox too.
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

### Mix/Elixir empirical loop (2026-06-22): dreamvm-cli divergences

### Cleanups / low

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

# Migration documentation (v0.6 pre-ship)

User-facing documentation gaps. These do not gate the v0.6 code
work but block external evaluators and BEAM-user migration.

- **`mix test` against DREAM -- complex-suite residuals.** The first-day flow and
  a multi-module OTP-behaviour suite run green (`dream_elixir_mix_project_diff` over
  `tests/fixtures/otp_zoo`). Remaining UNVERIFIED, both needing hex deps:
  `meck`/`code:load_binary/3` mocking and `telemetry`-instrumented tests.
- **`tprof` end-to-end** -- gaps documented in the tprof probe;
  fold into `docs/profilers-guide.md` when closed.

## mnesia -- v0.6-IN drop-in state store (scope locked 2026-06-29)

Promoted from CONTINGENT: a large fraction of real Erlang/OTP apps use mnesia
for state, so "drop-in" implies it. DREAM already has `dream_mnesia_deep_diff`
coverage; the explicit v0.6 scope, each driven to a real OTP 29.0.1 differential:
- **Local tables -- VERIFIED byte-identical.** `ram_copies` / `disc_copies` /
  `disc_only_copies` create + schema; `set` / `ordered_set` / `bag`; `write` /
  `read` / `delete` / `match_object` / `select` / `index_read`; dirty ops
  (`dirty_write` / `dirty_read` / `dirty_index_read` / `dirty_select` /
  `dirty_match_object` / `dirty_update_counter`). Covered by
  `dream_mnesia_advanced_diff` (RAM schema) + `dream_mnesia_deep_diff` (disc
  schema, cross-restart persistence) + `dream_mnesia_ops_diff`.
- **Transactions -- VERIFIED byte-identical (single-scheduler + non-contended).**
  `transaction/1` commit + abort + exception-abort/rollback, `transaction/2`
  retry-budget arity (int + `infinity`), `activity`, `sync_transaction`, nested
  transactions, write/sticky_write/read lock MODES; read-your-writes inside a
  transaction; explicit lock acquisition (`lock({table|record},read|write)`,
  `read_lock_table/1`, `write_lock_table/1`); the transaction-vs-dirty isolation
  boundary; lock-free concurrent (disjoint-key) transactions. Single-process and
  one-contended-writer surface in `dream_mnesia_advanced_diff` +
  `dream_mnesia_concurrency_diff`.
  - **Contended transactions -- FIXED for v0.6 via the ADR-0022 bridge.** N
    transactions serializing on a single write-locked key now commit all N
    byte-identical to OTP under >=2 schedulers. This previously wedged (a
    non-deterministic subset never committed; no lost updates, but the wedged
    ones never progressed). The 2026-06-29 root cause was NOT a cross-scheduler
    wakeup gap (the bare-`receive` wakeup fires -- pinned by `dreamvm-sched`'s
    `cross_sched_bare_receive_wakeup`) but steal-on-idle process MIGRATION
    breaking per-sender-pair message FIFO: a transaction process migrating
    between scheduler tables mid-protocol had its inbound messages split across
    the old home's forward-on-miss and the new home's direct route, reordering
    them and corrupting the locker/tm handshake. The v0.6 fix is the ADR-0022
    placement-only bridge (`dreamvm-sched` `steal_enabled` defaults OFF ->
    migration disabled on every shared path including `dream escript`). Now in
    the battery (un-`#[ignore]`d): `dream_mnesia_concurrency_diff.rs`'s
    `dream_mnesia_contended_txn_cross_scheduler_matches_otp` (`DREAM_SCHEDULERS=2`).
- **Distributed -- VERIFIED on a live 2-node DREAM cluster.** The
  `mnesia_dist.rs` battery boots two real `dreamvm` daemons over real dist and
  drives each probe against the OTP 29.0.1 oracle:
  - `change_config(extra_db_nodes, [N])` cluster form + `system_info(
    running_db_nodes)` agreement; create-time replicated `ram_copies` /
    `disc_copies` placement + replicated transactional / `sync_transaction` /
    `dirty` read/write both directions + `wait_for_tables`
    (`two_node_mnesia_replicates_matching_otp`).
  - `add_table_copy(Tab, N, ram_copies)` ONLINE replication (create on N3 alone
    -> add a copy to N4: pre-existing rows carry across, both-direction writes
    flow through the new copy, duplicate add aborts `{already_exists, Tab, N}`);
    `set_master_nodes/1,2` (all / per-table / clear -> `ok`); and a
    partition/heal convergence at the release-handler bar
    (`two_node_mnesia_add_table_copy_set_master_partition_matching_otp`).
  - Partition mechanism note: a bare `erlang:disconnect_node/1` between two
    ClusterLab daemons does NOT yield an observable sustained partition -- the
    daemons are mutual cluster seeds and `dreamvm-node`'s `ReconnectBackoff`
    re-dials a freshly-dropped LIVE peer on the next sweep, so the link self-heals
    in a sub-second blip and mnesia never sees a lasting `nodedown`. That is
    DREAM's additive libcluster-style daemon auto-heal (a documented ADDITIVE
    divergence from OTP's `net_kernel`, which leaves `disconnect_node` severed
    until demand/nodeup -- NOT a mnesia gap). The battery therefore drives the
    partition with a hard `kill9` (sustained outage: mnesia observes the real
    `nodedown` and drops the peer from `running_db_nodes`; survivor keeps serving
    its replica) and heals via `restart` + `change_config(extra_db_nodes, [N])`
    (membership reconverges, the table re-replicates onto the returned node, a
    post-heal write flows across). Both tests `#[ignore]` (2-node daemon spawn;
    run via `just acceptance` / `cargo test -- --ignored`) and self-skip green in
    a loopback-constrained sandbox.
- **Fix-on-trigger (note):** the fragmented-table `mnesia_frag` deep API beyond
  basic frag access; the `mnesia_frag` parallel-load flake is a harness
  contention artifact, not a behaviour gap.
Deliverable: a dedicated mnesia conformance battery + scope doc. Local-table +
single-node transaction differential has LANDED (advanced/deep/ops/concurrency
diff files, incl. the contended-transaction case fixed for v0.6 by the ADR-0022
placement-only bridge); the distributed-replication battery has LANDED
(`mnesia_dist.rs`: cluster form + create-time replication + `add_table_copy` +
`set_master_nodes` + partition/heal, all driven on a live 2-node DREAM cluster
against the OTP 29.0.1 oracle). The standalone scope doc consolidating the mnesia
surface has LANDED 2026-06-30: `docs/design/mnesia.md` (architecture seam, the
full v0.6 scope by leg, the conformance battery index, the ADR-0022
contended-txn fix, residuals). mnesia v0.6 scope COMPLETE.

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

TRUE residual (2026-06-29) -- the burn-down list. The six `erlang:*` BIFs are
now CLOSED (implemented + differential-verified against OTP 29.0.1):
- `erlang:delete_module/1`, `erlang:call_on_load_function/1`,
  `erlang:port_get_data/1`, `erlang:port_set_data/2` -- served as interp-dispatch
  intercepts (`delete_module`/`call_on_load_function` in
  `dispatch::runtime_code_loading`; the port-data slot in `try_intercept_port` +
  a `PortTable` `OffHeapTerm` slot). `delete_module/1` drops the module from the
  interp dispatch table (the `code:delete` `desplice_and_track_deleted` hook).
- `erlang:dist_get_stat/1`, `erlang:setnode/2` -- `#[bif]` honest-`badarg` stubs
  (DREAM never enters `dist_util`/`net_kernel`; node activation is daemon-driven).
  The sweep auto-detects these via `BIF_REGISTRY`, so its `erlang` residual
  already dropped 6 -> 4.

ALLOW-LIST FOLLOW-ON (xtask-owned, not done here per lane boundary): the four
interp-intercept MFAs are empirically closed but the sweep still counts them
because they are not in the `INTERP_DISPATCH_BIFS` allow-list in
`crates/xtask/src/bif_gap_sweep.rs`. Append these four (sorted) to take the
sweep's `erlang` residual to 0:
`("erlang", "call_on_load_function", 1)`, `("erlang", "delete_module", 1)`,
`("erlang", "port_get_data", 1)`, `("erlang", "port_set_data", 2)`.

- `wxe_util:queue_cmd/16` -- OUT-OF-DOMAIN (wx GUI NIF). Not an "OTP-succeeds" gap:
  it raises `error:undef` on a headless OTP 29 build too. Leave visible; not
  actionable for parity.

The six `erlang:*` BIFs are closed; remaining work is the allow-list append above
plus whatever the crypto/`re`/`jiffy`/stdlib clusters surface. Each is then either
implemented or classified honest-`notsup`-matching-an-OTP-build-mode with a
citation. Known clusters already itemized elsewhere in this file feed it:
- the crypto / `public_key` exotic-curve + PQC tail (implement where a Rust
  backend exists -- e.g. `k256` for secp256k1 -- else honest `notsup`);
- `jiffy` arity-2 + option matrix; `re` PCRE2 residue + `{newline, cr|any}`;
- the per-module residuals under `## Stdlib BIFs` / `## BIF surface gap-fill`.
NIF-absent surfaces (`zstd`, `socket`/`prim_socket`) stay honest-`notsup`-matching
-a-NIF-absent-OTP-build -- COVERED per the bar, not gaps. Deliverable: drive the
tracked count (DREAM-notsup-but-standard-OTP-succeeds) to zero -- the six
`erlang:*` BIFs are closed (above); remaining is the `INTERP_DISPATCH_BIFS`
allow-list append plus whatever the crypto/`re`/`jiffy`/stdlib clusters surface.
The sweep is wired to re-surface drift on a future OTP bump; rerun it (and update
`INTERP_DISPATCH_BIFS` if an intercept is added/removed) to refresh the residual.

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
against DREAM. Empirical investigation landed
(`docs/process/ct-run-empirical-investigation.md`, archaeology;
superseded by `docs/design/ct-run-compat.md`).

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

- **Embed Elixir's `.beam` -- SHIPPED (2026-06-29).** `dreamvm` now self-contains
  the pinned Elixir stdlib (feature `embedded-elixir`, default-on; build override
  `DREAM_EMBED_ELIXIR_ROOT`), mirroring `embedded-otp`. `build.rs` packs Elixir's
  `lib/{elixir,eex,ex_unit,iex,logger,mix}/ebin` (+ `include`/`priv`) into
  `embedded_elixir.zip` (~6.9 MB; binary ~79 MB with OTP+Elixir) reusing the OTP
  packer verbatim -- same self-invalidating pack stamp + a version-vs-`mise.toml`
  guard (the mise `-otp-<major>` suffix is stripped before comparing the pin to the
  install's `VERSION`; verified to fail the build on a wrong-version root). The
  `EmbeddedOtp` cached-`ZipArchive` lookup is shared, not duplicated: the type now
  carries its virtual root (`EMBEDDED_OTP_ROOT` / `EMBEDDED_ELIXIR_ROOT`), and
  `CodePath` registers both blobs and routes each virtual path to the archive that
  owns it (no per-lookup re-parse). Runtime resolution: when no on-disk Elixir is
  found, `elixir_root_flags` emits `-elixir_root <EMBEDDED_ELIXIR_ROOT>/lib`, whose
  `elixir:start/2` `code:add_pathsa`s the sibling ebins under the virtual root;
  those resolve from the blob. PROVEN self-contained in-sandbox: `dream iex
  --version` and `dream elixir -e` (Enum/IO/Kernel/String/Map) run with NO disk
  Elixir on PATH and no `DREAM_*_ROOT`, byte-identical to the mise disk Elixir.
  Residuals (both expected, not blockers): (1) hex/mix project deps are still
  per-project, not embedded -- only the stdlib is bundled; (2) the embedded
  `-elixir_root` uses a clean `<root>/lib` (no `bin/..` shim, since archive keys
  are `lib/...`), so `mix release`'s `Code.delete_paths` eex-prune edge may differ
  from disk Elixir -- the core `elixir`/`iex`/`mix` CLI surface is unaffected.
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

The N=CPU default is shipped. Known residuals (detail in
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
