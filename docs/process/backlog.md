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

## Milestone map (2026-06-22)

Shape of the live work items (excludes anti-coast Research threads
and the explicit "do-not-consume" declarations), after the ADR-0020 pass
and the 2026-06-27 tombstone sweep. Specific item counts dropped -- they
rot after each sweep; the groomed backlog sections are the source of truth.

- **v0.6 (the bulk)** -- parity + fidelity + usability + acceptance +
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
- **Allocation-pressure GC trigger -- per-BIF budget residual.** The mid-slot
  allocation-pressure trigger landed; the residual is only the per-BIF allocation
  budget -- a single mega-allocating BIF like `lists:seq/2` builds its list
  atomically (mirroring OTP's in-BIF `HAlloc`), and the dispatch-loop trigger
  cannot interrupt mid-BIF. See `docs/design/reduction-cost-model.md` "Chunk 1
  Residual 2".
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

- **Narrow `Term` follow-ons (N4, N5) -- GOVERNED BY ADR 0013
  (Accepted).** Remaining on the ADR 0013 roadmap (the N0-N3 tagged-word
  flip is done): **N4**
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

- **ClusterLab `NodeKind::CBeam` differential-peer path -- remaining harness
  increment.** `cluster_lab.rs` boots N DREAM daemons on a shared embedded EPMD
  (`cluster rpc`); the wire layer is pinned against a real C BEAM peer by
  `dreamvm-distribution/tests/cbeam_peer.rs`. Open: a `NodeKind::CBeam` daemon-level
  peer (a real `erl -name` node on a private EPMD) for the consumers that need a
  C BEAM oracle peer rather than two DREAM daemons (mnesia, user-`alias/1` 2-node
  differential).
- **`mnesia_dist` 2-node daemon oracle -- clean-acceptance run owed.** The
  `#[ignore]`-gated 2-node mnesia surface
  (`crates/dreamvm-acceptance/tests/mnesia_dist.rs`, daemon-spawn) still needs a
  clean-env `just acceptance` / `-- --ignored` run to confirm replication
  end-to-end.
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
- **Cross-node `{alias, demonitor}` 2-node daemon differential.** Remaining: a
  dedicated user-`alias/1` 2-node differential on `ClusterLab` (the
  `NodeKind::CBeam` peer path); the single-daemon legs (`demonitor(Ref,[flush])`
  over a real TLS-dist wire, `DOP_ALIAS_SEND` both directions) are already pinned.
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

- **v0.6-FIDELITY -- signal-vs-message arrival ordering (non-parked targets).**
  DREAM splits a process's inbound queue: messages go straight to the mailbox,
  but typed signals (link-EXIT, monitor-DOWN) sit in a separate per-process
  signal queue converted to a mailbox message only at the receiver's next
  `LoopRec` (`op_loop_rec` -> `drain_signals`), appended to the mailbox TAIL.
  OTP keeps both in ONE arrival-ordered outer queue (`erl_proc_sig_queue.c`), so
  a signal that arrives before a message but is drained after the message is
  already in the mailbox is processed out of causal order. The PARKED
  (`Waiting`) trapping case -- `gen_server:stop` where the supervisor must
  observe the child EXIT before the caller's follow-up `which_children`, the
  `error_logger:delete_report_handler` re-add breakage -- is FIXED
  (`dreamvm-process` `exit_process` delivers a parked trapper's link-EXIT to the
  mailbox in causal order). It REMAINS for NON-PARKED (Runnable/Running)
  targets. Minimal repro (OTP `{exit,msg}` vs DREAM `{msg,exit}`, confirmed):
  trap_exit target T linked to W, made Runnable with run-queue order `[W, S, T]`;
  W exits (EXIT -> T's signal queue while T is Runnable, so the parked-only fix
  does not fire), S then sends T a message, T runs -> T sees the later message
  before the earlier EXIT. Observable but narrow (needs the queued-window race;
  idle gen_servers/supervisors are `Waiting`, the fixed case, so the realistic
  consumer-facing instances are covered; no known real consumer hits the
  residual). Full fix = unify signal+message into one arrival-ordered queue a la
  `erl_proc_sig_queue.c` (`dreamvm-process` mailbox/signal-queue + `dreamvm-interp`
  drain) -- a LARGE structural item, not surgical.

  Minor known follow-on from the parked fix (track, don't block): the fix removes
  the dead partner's link-set entry at the partner exit instant, whereas OTP
  removes it when the trapper PROCESSES the EXIT at its resume-receive -- so a
  cross-process `process_info(ParkedTrapper, links)` in the [partner-exit,
  trapper-resume] sub-slot window sees the link gone ~1 slot early (a link to an
  already-dead pid; no known consumer). Strictly better than leaving a stale
  dead-pid link lingering; subsumed by the unified-queue fix above.

## BIF surface gap-fill (erlang module)

- **NIF-surface sweep residual: `prim_tty:wcswidth/1` arg-shape.** The
  fabricated-shape sweep (`prim_buffer`/`prim_inet`/`erts_internal`/`prim_file`)
  is clean; the surviving divergence is `prim_tty:wcswidth/1`'s arg-shape, deferred
  under *NIF-surface sweep residuals* below.
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **Tracer side, still open**: IP-tracer port wiring.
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
- `erlang:system_flag(schedulers_online, N)` -- the multi-scheduler online-count
  adjustment (N>1) is tied to the multi-scheduler runtime; the single-scheduler
  contract is handled. A substrate item, not a BIF-surface gap.

## Stdlib BIFs

- **2026-06-19 differential-sweep residuals (promote-per-consumer).** Residual
  gaps each degrade honestly (notsup/badarg, never a silent wrong answer):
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
  - `prim_inet:async_accept/2` for the TCP alternative connection path (only
    `prim_inet:open/{3,4}` stubs exist) -- the `{Port, _}` socket connection mode,
    distinct from `standard_io`.
  - The default-dist `peer:start_link/1` end-to-end (child node spawns, connects
    back via epmd, `nodes()` includes it) requires a full DREAM daemon boot with
    `-sname` -- blocked on the `erl_distribution` / `net_kernel` boot path in
    DREAM's OTP-AC runner.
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
  - **`node(self())` / `node(PreStartLocalPid)` returns `nonode@nohost`** for an
    on-demand-started node: pids minted before the start carry the sentinel and
    `pid_gen` stays `nonode@nohost` (locality preserved). `node/0` is correct;
    `node/1` of a pre-start local pid diverges from OTP. Needs a pid-retag /
    node-index indirection (larger than B1's scope).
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
- **`code:delete/1` + `code:purge/1` do not invalidate the interpreter dispatch
  table** -- so DREAM serves stale code where OTP would miss and lazy-reload. The
  code-server promotes curr->old on `delete`, but `env.modules` (the dispatch
  table) has only `register`, never `remove`, so the next external call resolves
  the STALE copy directly -- no miss, no auto-load of a newer beam on the path.
  (The earlier "register boot-preloaded protocols in the code-server" framing was
  WRONG: the module IS registered then deleted by mix; the bug is the missing
  dispatch-table invalidation.) Observed via Elixir protocol consolidation:
  `Mix.Compilers.Protocol` deletes `Inspect`/`Enumerable`, prepends the
  consolidated beam, and relies on OTP's lazy reload-on-next-call; DREAM keeps the
  unconsolidated copy dispatch-resident so `Protocol.consolidated?(Inspect)` reads
  `false` vs OTP `true`. `consolidated?` is `M.__protocol__(:consolidated?)`, a
  DISPATCH call, so it REQUIRES the consolidated beam dispatch-resident -- the
  metadata cannot be fixed without changing what dispatch serves. `inspect` OUTPUT
  is already byte-identical (severity LOW-MED), but the same gap underlies any
  delete-then-lazy-reload pattern (meck, hot upgrade). Fix (core-invariant change):
  `code:delete`/`code:purge` invalidate the dispatch-table entry -- a
  `ModuleRegistry::remove` (CoW, mirror of `register`) + a `deleted_modules`
  channel on `ProcessBifCtx` drained by the run_loop + same-slot desplice -- so the
  next call misses -> auto-loads the prepended beam into BOTH code-server curr and
  dispatch. Regression surface to validate: meck/ExUnit redefinition, hot upgrade
  (`code_change`), crashdump module union, the auto-load short-circuit
  (`module_load.rs`). Failing-first = the `Protocol.consolidated?` differential
  RED->GREEN PLUS a direct non-protocol `code:delete`+reload differential.
  `dream_protocol_consolidation_matches_otp` (`dreamvm-cli`) pins the lib-dir half.

## Application / OTP

- **Chain A remainder (#36) -- `file_server_2` native host as the sole
  front door.** (The host seam (ADR 0015), install seam, daemon boot wiring,
  and `{open,...}` streaming-device drive are in place; the kernel-boot
  `file:path_consult/2` -> `file_server_2` -> `file_io_server` device path is
  green via `dreamvm_host_runtime::install_file_server_2` + `FileDeviceDriver`.)
  Remaining work:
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

- **(v0.7) The dispatch-loop perf wall (shared by the whole compat-tool tier).**
  rebar3, Elixir/iex, typer/dialyzer all boot through the same interpreter
  dispatch path; the usability floor is met (boots are fast, no OOM), so what
  remains is the Gate-2 *ratio* (~4.4-6.4x slower wall than C BEAM, ~2.6-5x RSS).
  Lever: the dispatch `match` tax + genuine move/store/construct clones
  (`op_move`, `put_list`, `put_tuple`); hot workload is `erl_scan`/`erl_parse`.
  Closing it un-ignores `dream_elixir_io_puts_matches_system` and unblocks
  `iex -S mix` / `mix test` / `mix release`. See the v0.6-CONTINGENT dispatch
  entries + `docs/process/rebar3-empirical-investigation.md`.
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

- **Dispatch-trace residuals.** `trace_send_bif` is sprinkled at six
  dispatch sites because no shared interp-side wrapper exists around
  `ctx.process_bif_table.dispatch` (different borrow/arg shapes per
  site) -- a future dispatch path can forget both traces; a
  consolidating helper is the follow-up. Minor: `Bif1`/`Bif2`/`GcBif`
  inline-BIF arms still emit no dispatch events (BIF-table only,
  lower diagnostic value), and the pid-id extraction idiom is
  inconsistent (`u64::from(..id())` vs `as u64`).
- **Crash-report stacktrace depth/shape (investigate-first).** The
  *depth/shape* observation (a `gen_statem` callback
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
- **`logger_std_h` SIZE-rotation gap (`dream_logger_handler_runtime_matches_otp`
  RED, `#[ignore]`d).** DREAM emits the std_h file-content lines then stops; the
  OTP oracle continues with the `max_no_bytes`-driven `rot.log.N` rotated file set
  + the downstream `logger_disk_log_h` lines. The gap is `logger_std_h`'s
  size-rotation not producing the rotated file set. Test:
  `crates/dreamvm-cli/tests/dream_logger_handler_runtime_diff.rs` (run `--ignored`).
- **`user_drv` + `group` full interactive stack.** The io_server protocol phases
  (user registration, sync io_request round-trip, `io:get_line`/`get_chars`,
  `-remsh` passthrough) and a minimal headless `user_drv`-shaped responder are in;
  the remaining deep work is the FULL interactive `user_drv` gen_statem + tty
  line-editor / job-control stack (a genuine `prim_tty`-backed REPL on a real tty),
  which rides the interactive-shell arc in plan.md. Largest daily-ops pain.
- **ERTS break-menu (Ctrl+C) info keys.** The BREAK menu + the exit/resume keys
  (`a`/`q`/`*`/`A`/`c`) are wired; an unrecognised key reprints the menu (nothing
  silently swallowed). RESIDUAL: the info/inspection keys are not yet wired -- add
  `p` -> proc info, `i` -> system info, `l` -> loaded modules, `v` -> emulator
  version, `d` -> distribution info, `D` -> db-tables, `k` -> process killer
  (`erts/emulator/beam/break.c::do_break`). Cheap first: `v`, then `l`/`i`
  (existing introspection BIFs).
- **LiveDashboard OS-data page full web-boot acceptance smoke.** The os_mon native
  backend + `:os_mon` no-op are in place; the residual is a full Phoenix
  LiveDashboard *web boot* that drives the OS-data page over HTTP and asserts the
  rendered metrics -- an acceptance-harness item (heavy + flaky, belongs with the
  cluster/Phoenix acceptance suite). Candidate when the harness grows a
  LiveDashboard page-render probe.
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

- **(opt-in) byte-for-byte deep verify of every committed `.beam`.** The
  `compile_pipeline` fingerprint (`check-fixture-provenance`) catches a config
  change but not a blob that drifts despite identical source + OTP + pipeline config
  (pure compiler non-determinism, which `+deterministic` is designed to prevent). A
  deep recompile-and-compare (~one erlc per fixture, ~288) is too slow for `just
  gate`; only worth it as an opt-in `cargo xtask verify-fixtures-deep`. Revisit only
  if a real same-config byte drift is observed.
- **`just acceptance` liveview reliability under accumulated local session state.**
  `liveview_socket_join_render_and_event_diff` passes 16/16 ISOLATED at N=1/N=2 but
  degrades to universal failure (`phx_join -> {"reason":"join crashed"}` +
  `{:ssl_error,_,:closed}`) after a long multi-hour orchestration session, even on
  origin code in fresh worktrees. The peer-child leak (now reaped by
  `PeerChildReaper`) was necessary-not-sufficient: killing all stray daemons/epmd
  does NOT restore it, so the root cause is a DEEPER resource degradation (candidates:
  tmpfs pressure / fd exhaustion / a leftover socket or Phoenix-build artifact). This
  BLOCKS local validation of any daemon-serve-loop change. Real fix: stronger
  per-test teardown + a per-run fresh-tmp / global daemon sweep; meanwhile trust
  liveview only on a fresh machine / CI.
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

These are the remaining cross-crate items (fix spans crates a single-crate agent
could not touch); each carries its OTP citation, fix location, and decision inline.

### BEAM-compat divergences (v0.6-IN)

- **`fun erlang:halt/0` via a native HO BIF skips the flush-drain.** A
  `fun erlang:halt/0` dispatched by a *native* HO BIF (e.g.
  `lists:foreach(fun erlang:halt/0, [x])`) reaches `apply_fun_inner`'s static-BIF
  arm, which takes the immediate `process::exit` body instead of arming the
  flush-drain. Add a `halt` flush-drain pre-check to the external-fun arm (mirror
  `try_arm_halt_via_apply`; `apply_fun_inner` already threads `ProcessBifCtx`).
  Unusual path; low priority.
- **`*_existing_atom` `.beam` end-to-end differential to add.** The
  `badarg`-on-absent behaviour is covered by constructed-input unit tests; the
  residual is a faithful end-to-end `.beam` differential (a literal atom present in
  the same module -> `list_to_existing_atom` succeeds) in the `dreamvm` integration
  crate -- the convenience `Vm::run_scheduled` harness builds a fresh atom table
  that does not share the loader's literals, so it cannot exercise the
  literal-present case.
- **Daemon banner residual:** `NodeTerminated` in `daemon_cmd.rs` drive
  thread uses raw `eprintln!` (not `daemon_enote!`) -- a crash path that
  should be gated on shell mode.
- **Workspace Cargo version is stale (0.4.0).** Leaks into
  `system_version`, the CLI boot/daemon banners, and the CBOR crashdump
  header. Bump `Cargo.toml workspace.package.version` when v0.6
  versioning is decided; the strings self-heal.
- **Dynamic-apply dispatch consolidation -- Steps 3-4 residual (`dreamvm-interp`).**
  Two narrow follow-ups remain on the consolidated `dispatch_resolved_mfa`
  choke-point: (Step 3) the HO-BIF top-level-tail-call `UnsupportedInstruction` arm
  -- a pathological edge (a bare HO BIF tail-called as a process's whole body),
  build on the existing `APPLY_FUN_TAIL_RETURN` frame; (Step 4) harden the
  `apply_fun_interp_fault` cold path to a typed `system_limit` (the fabricated
  `apply_fun_interp_fault:*` atom is a silent-divergence smell). Both non-blocking.
- **Distributed-spawn name/alias exit 2-node daemon differential.** Add a live
  `erl -name` peer doing `exit({global,Name},R)` / `exit(Alias,R)` / `demonitor`
  into a DREAM `-sname` daemon, asserting DREAM matches C BEAM (needs the
  `TEST_ERL_SNAME`-gated harness shape). The live-path name/alias exit resolution +
  monitor arm are covered by drain/collect-level unit tests only.
- **Self-mailbox sweep -- pg `demonitor/2` flush (last consumer).** The
  `sweep_self_mailbox` primitive + `flush_mailbox_matching` and the inet
  `controlling_process/2` flush leg are in; remaining is the **pg `demonitor/2`**
  consumer -- `Remove` queued `{Ref, join|leave, _, _}` from the caller's own mailbox
  (OTP `pg:flush/1`, `pg.erl:672`), wired the same way (an interp-intercept on
  `pg:demonitor/2` driving `flush_mailbox_matching` with a Remove predicate). Needs
  the pg BIF + interp; differential vs C BEAM with a join/leave queued before the
  demonitor.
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
- **Export dual-source-of-truth** (investigate first). `function_exported/3`
  answers from the ExpT-derived registry while external dispatch scans
  `module.functions`. A mutated `.beam` (ExpT `fact/99` vs body `fact/1`) yields a
  registry export naming no dispatchable function. The loader is OTP-faithful
  (`parse_export_table` validates ranges, not arity-vs-body). REPRODUCE the
  auditor's OTP-29 result (`function_exported(factorial,fact,99) -> false`) before
  acting -- it suggests OTP WOULD register the corrupted arity. Spans ir/sched/
  bif-erlang/interp.
- **inet option strictness residuals.** Consumer options
  (`reuseaddr`/`linger`/`mode`/`binary`/`list`/`packet`/`buffer`/`delay_send`/
  `packet_size`) apply/round-trip, and the full packet-mode surface
  (`{packet,line|1|2|4|http|http_bin|asn1|cdr|sunrm|tpkt|fcgi}`, `{mode,list}`
  char-list delivery, and active-mode `{active,_}` framed delivery) is honored on
  both the passive `recv` and active paths. Residuals: (a) flip truly-unknown
  options from lenient accept-and-ignore to strict `{error,einval}` (OTP
  `prim_inet:enc_opt` -> throw), gated on a `just acceptance` run (any leftover
  consumer-passed option becomes a hard error); (b) the `+fnl`/`+fnu`/`+fna` flag is
  wired, but its `w|i|e` warning-mode suffix is parsed-and-discarded (selects
  wrongly-coded-name reporting, a channel DREAM does not yet surface).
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
