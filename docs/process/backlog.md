# DREAM backlog

The durable v0.6 queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds
everything queued behind it.

v0.6 is the production-grade BEAM replacement milestone: full OTP
parity, no known incompatibilities, comparable-or-better perf vs
C BEAM, no DREAM-shaped extensions in scope. 1.0 follows v0.6 per
ADR 0007. See `docs/design/02-roadmap.md`.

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

Per `docs/stewardship/scope-and-completeness.md`:

- **v0.6-IN (BEAM-compat parity)** -- DREAM's observable behaviour
  diverges from C BEAM on a real `.beam` input. Must fix for v0.6.
- **v0.6-CONTINGENT** -- DREAM's *result* is BEAM-faithful; the
  *cost* differs. Lands only if the perf bar in
  `docs/stewardship/performance-bar.md` measures the gap.
- **ERLY-OWNED** -- primitive belongs in `~/projects/erly/`;
  DREAM consumes via thin wrapper.
- **v0.6-OUT** -- out of v0.6 scope per the reframe; named here
  so a cold pickup sees the decline.

---

# v0.6-IN -- BEAM-compat parity

## Interp correctness (P0)

- **RESOLVED -- Failed sub-byte literal `bs_match` corrupted the binary
  offset seen by the next function clause (`dreamvm-interp`, P0).** Root
  cause was `bs_get_tail` (`dispatch::binary::get_tail`) mutating the
  match-context register. OTP's `bs_get_tail`
  (`erts/emulator/beam/emu/bs_instrs.tab`, `bs_get_tail.execute`) builds
  the tail from `sb->start..sb->end` and writes ONLY `$Dst` -- it never
  advances `sb->start` nor writes the context register back. A failable
  sub-byte clause lowers to `bs_get_position` (save) -> `bs_match` ->
  `bs_set_position` (restore on fail) -> `bs_get_tail`, and the
  fall-through clause reads `byte_size(Ctx)` on the SAME register (OTP
  computes `NBYTES(sb->end - sb->start)`). DREAM (a) wrote the advanced
  context back, and (b) under the `unsafe-arena` flip aliased the
  register's `Arc<Boxed>` context and advanced it in place
  (`tagged::clone_word` shares; no COW in `boxed_mut`), so the
  fall-through saw zero remaining bits (`{fallthrough,0}` vs OTP's
  `{fallthrough,1}`). Fix: `get_tail` takes an INDEPENDENT owned context
  via `Term::into_repr_owned`, advances that, and writes only `$Dst` --
  the source register is never borrowed mutably nor written. Correct in
  BOTH flip states. Differential proof: fixture `bs_match_fail_restore`
  (`crates/dreamvm-test-fixtures/sources/bs_match_fail_restore.erl`),
  dedicated test `crates/dreamvm-interp/tests/bs_match_fail_restore.rs`
  + 14 oracle entries in `interp_oracle.toml`, byte-for-byte vs OTP
  29.0.1 across the minimal repro, an HPACK-shaped leading-bit dispatch,
  nested matches, a partial-then-fail match, and successful matches.
  Failing-first confirmed (`{fallthrough,0}` before, `{fallthrough,1}`
  after). The original repro:
  ```erlang
  f(<<2#001:3, _/bitstring>>) -> matched;
  f(B) when is_binary(B)      -> {fallthrough, byte_size(B)}.
  %% f(<<130>>):  OTP -> {fallthrough,1}   DREAM (pre-fix) -> {fallthrough,0}
  ```
  This was the HTTP/2 blocker: hpax's `decode_headers` is built entirely
  on such failable sub-byte clauses, so the fix unblocks HPACK header
  decoding end-to-end (the `http2.rs` acceptance Leg 2 path; ALPN/`h2`
  already worked per Leg 1). See the interp scope doc section
  "v0.6 -- `bs_get_tail` fail-restore invariant (P0 HTTP/2)".

## Substrate / scheduler readiness

> **Governing direction: `docs/design/multi-scheduler-runtime.md` +
> ADR 0014 (accepted).** The N-thread runtime design is the authority:
> N dedicated OS threads, one scheduler/thread over a shared
> `Arc<Environment>`, tokio separate for trap futures; Chase-Lev
> work-stealing (`crossbeam-deque`); per-scheduler MPSC inbox for
> cross-scheduler send. The entries below are the residuals the runtime
> buildout did not close.

- **Multi-scheduler (`+S > 1`) inbound-IO serving -- FIXED (2026-06-14,
  ADR 0014).** `+S > 1` could not serve inbound WS/TCP: every client got
  0 roundtrips and sibling threads stormed `entry.rs:602` tokio panics on
  teardown. Three coupled defects, all fixed: (1) the per-VM
  `socket_delivery` registry + `inet_async` inbox were drained
  destructively by EVERY scheduler each slot, so a sibling that did not
  own a connection's process consumed and dropped its `{ssl,_,_}` /
  `{inet_async,_}` message -- now drained owner-resident-only
  (`drain_where(|p| table.contains(p))`); (2) BEAM-spawned processes live
  on the spawning scheduler but the `pid.id() % N` resolver named a
  different home, so cross-scheduler sends to them routed to the wrong
  sibling and dropped -- `drain_spawn_intents` now publishes each child's
  REAL home into the override directory so routing agrees with residency
  (replaces the M3 re-home, which moved mid-flight IO processes and stalled
  them); `try_route_cross_sched` also pokes the destination notify so a
  parked sibling drains promptly; (3) the daemon disables steal-on-idle
  MIGRATION (migrating a mid-flight `ssl:transport_accept`/recv-blocked
  process stalls that connection) and wakes-then-joins siblings on
  shutdown (the teardown timer panic). Verified: `+S 1/4/32` serve
  Phoenix WS with 0 errors, pingpong at parity vs C BEAM (~1.0x), 0
  panics. See `docs/crates/dreamvm-cli.md` + `perf-bar-current-2026-06-14.md`.
- **Cross-table process migration mid-flight -- the parallelism residual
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
  - **Spawn-placement balancing (M6) attempted 2026-06-14 -- mechanism
    landed, daemon OFF; ROOT CAUSE CORRECTED + NO-WIN (R6 increment #2,
    2026-06-14).** The mechanism is built
    (`Scheduler::set_spawn_placement_enabled` + round-robin in
    `drain_spawn_intents`) and proven to spread load
    (`tests/spawn_placement_balancing.rs`), but does NOT help serving. The
    PREVIOUS root cause ("re-homing severs the inherited socket because its
    reactor registration is bound to the acceptor's scheduler") was investigated
    and is **WRONG**: the tokio runtime is ONE shared multi-thread runtime that
    every scheduler only `Handle::enter()`s, all socket reader/accept/recv
    futures are `handle.spawn`ed onto it (so they run on the IO pool, not a
    scheduler), and active-mode delivery / async-accept completion / the
    passive-recv trap all live on VM-wide shared state drained by residency
    (`ProcessTable::contains(owner)`) -- so sockets FOLLOW the process across a
    re-home. There is no "reactor-registration-follows-the-process" primitive to
    build; the only scheduler-bound socket state (an in-flight trap on a
    `TrapWaiting` process) is already PINNED by `is_migratable()`. What actually
    breaks M6-ON serving is a **spawn-time migration RACE, not a sever**: errors
    track concurrency deterministically (3 @ +S4, 7 @ +S8 per run, 32 @ +S32 =
    collapse; a sever would fail 100% -- instead 4759 trap resumes succeeded @
    +S4 with 3 failures), and the crash is an Elixir `gen_server` report failing
    in `Inspect.Reference.inspect/2` (monitor/ref in a bad state during the
    handoff -- a race in link/monitor/signal forwarding around the M6
    override-publish window). **M6-ON also gave NO throughput** (291 rt/s @ +S8 <
    838 baseline @ +S32), confirming the workload is dispatch/copy-bound, not
    run-queue-bound. **Verdict: no-win, reverted to no shipped change** (daemon
    stays static, M6 OFF; a `DREAM_SPAWN_PLACEMENT=1` default-OFF env gate is the
    reproduction harness). The genuine next step is the migration-race hunt
    (NOT socket-resource migration), and it is **correctly de-prioritised**
    because closing it yields no throughput on this workload -- the dominant
    Gate-2 levers are dispatch/codegen + per-proc footprint, not cross-core
    placement. M6 remains a usable load-spreader for compute trees whose children
    inherit no I/O.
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
- **Live-tagged x_reg root subset (flip-OFF default only).** The
  flip-OFF default GC root set still includes all 1024 x_regs; OTP
  narrows to the `live` operand only. Over-conserves binaries in dead
  registers. The flip path (`unsafe-arena`) is DONE -- C12's
  `resume_live_x_extent` narrows to the resume op's live bound
  (c4-copying-collector.md 9.11.15); porting the same model to the
  flip-OFF default is low-priority (snapshot model is correct either way).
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

- **Bit-level binary residuals.** The `Repr::BitBinary` representation
  is built (see `docs/design/bit-level-binary-representation.md`).
  Remaining: the zero-copy-send perf follow-on below.
- **Refc-binary repr / zero-copy send -- bit-binary chunk 6.** The
  `BitBinary` `Arc<[u8]>` backing serves this; binary cloning on send is
  a measured Phoenix HTML broadcast cost. Perf follow-on, behind a
  criterion benchmark.

## Distribution

- **Distributed-spawn residuals.**
  - **DREAM-as-INITIATOR + true two-DREAM-daemon.** DREAM driving
    `spawn_request/4` as the initiator end to end from inside a running
    daemon (not just the unit paths), and a full two-DREAM-daemon pair.
    Needs the acceptance suite to gain a second live DREAM daemon with a
    control-plane (pairs with the alias/monitor + timer-ref two-node
    residuals below). Candidate when the acceptance harness grows.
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
  user-`alias/1` 2-node differential -- 2-daemon-harness-gated, only re-tests
  composition of already-pinned legs.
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

## BIF surface gap-fill (erlang module)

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
  undecodable-name skip is an ERLY-OWNED `fs_ops` gap deferred there).
  The surviving erts_internal divergence (`prim_tty:wcswidth/1`
  arg-shape) is deferred under *NIF-surface sweep residuals* below.
- **RESOLVED `erlang:spawn_monitor/3` (M,F,A form) -- now registered
  (`dreamvm-bif-erlang`, fixed 2026-06-14).** OTP exports both
  `spawn_monitor/1` and `spawn_monitor/3` (`erts/preloaded/src/erlang.erl`:
  `spawn_monitor(M,F,A) when is_atom(M), is_atom(F), is_list(A) ->
  erlang:spawn_opt(M,F,A,[monitor])`). `bif_spawn_monitor_3` was added,
  mirroring `bif_spawn_monitor_1`'s shim-over-spawn_opt pattern: it builds a
  `[monitor]` opts list and delegates to `bif_spawn_opt_4_inner`, so the
  MFA-spawn + atomic-monitor wiring is shared and the monitor is established
  at PCB creation (no race window). Returns `{Pid, MonitorRef}`; non-atom
  M/F or non-list A raise `error:badarg`. Registered at arity 3 in
  `PROCESS_BIF_REGISTRY`. Failing-first proof: 5 tests in
  `crates/dreamvm-bif-erlang/tests/process_bifs.rs` (registration, `{Pid,Ref}`
  shape + symmetric monitors_in/out, atomic-monitor DOWN-on-exit carries the
  returned ref, badarg on non-atom M and non-list A) all fail
  "not found in ProcessBifTable" without the registration entry, pass with it.
- **Spawn-family arity sweep vs OTP 29.0.1 (`erlang.erl` + `bif.tab`,
  done alongside spawn_monitor/3).** Confirmed every OTP spawn/process true
  BIF + relied-upon wrapper arity is registered: `spawn/3`, `spawn/1`,
  `spawn_link/3`, `spawn_link/1`, `spawn_opt/4`, `spawn_opt/2`,
  `spawn_monitor/1`, `spawn_monitor/3` (NEW), `erts_internal:spawn_request/4`,
  `erts_internal:dist_spawn_request/4`, `erts_internal:spawn_system_process/3`,
  `monitor/2`, `monitor/3`. The remaining OTP arities (`spawn/2`, `spawn/4`,
  `spawn_link/2,4`, `spawn_monitor/2,4`, `spawn_opt/3,5`) are the Node-form /
  distributed-spawn wrappers in `erlang.erl` that lower to the local true
  BIFs already present + the dist-spawn path; no local-spawn hole remains.
  FILED below: `erlang:spawn_request_abandon/1` (deferred -- DREAM's
  spawn_request delivers its reply synchronously before the BIF returns, so
  there is never an in-flight request to abandon; promote per-consumer if a
  genuine async-spawn-cancel pattern lands).
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **Tracer side, still open**: IP-tracer port wiring; `call_time`
  per-MFA accumulator (`:eprof` substrate). DEFERRED.
- **OTP 28+ `kernel:erl_debugger` full attach** (live breakpoint
  suspension + resume) on top of the existing
  `erts_internal:breakpoint/4` / `notify_breakpoint_hit/3` stubs.
  Promote when a consumer drives it.
- `erlang:system_flag/2` remaining surface: `schedulers_online`
  (currently only `system_logger`, `fullsweep_after`, `min_heap_size`,
  `min_bin_vheap_size`, `backtrace_depth`, `microstate_accounting`,
  `cpu_topology` handled). `observer` writes `schedulers_online`
  interactively; substrate gap is single-scheduler.

## Stdlib BIFs

- **`io_lib:format/2` with `~F.P.PadModC` based-integer control raises
  `bad argument` (`dreamvm-bif-erlang` / io_lib, found 2026-06-14).**
  `io_lib:format("~2.16.0b", [130])` -> OTP 29.0.1 returns `"82"`;
  DREAM raises `bad argument` in `io_lib:format/2`. The field-width +
  precision + pad-char form of the `b`/`B` (based-integer) control is
  unsupported. Differential repro (escript / `dream escript`):
  `io_lib:format("~2.16.0b", [130])`. Common in hex-dump / encoding
  helpers; surfaced while building an HPACK differential. Plain
  `~.16b` works; only the padded field-width form fails.
- **`dream elixir <script>` / on-the-fly Elixir `.exs` compile is broken
  (`dreamvm-cli` / interp / code-server, found 2026-06-14).** ANY `.exs`
  run via `dream elixir` (even `IO.puts("hi")`) fails with
  `(UndefinedFunctionError) function Module.ParallelChecker.verify/1 is
  undefined or private. Did you mean: * verify/1 * verify/2` from
  `Code.require_file/2`. The "Did you mean verify/1" while reporting
  verify/1 as undefined points at a dispatch / module-version / purge
  mismatch on a runtime-compiled module (the Elixir compiler's
  ParallelChecker), NOT a missing function. Precompiled Elixir `.beam`
  (e.g. the prod Phoenix acceptance app) runs fine -- only on-the-fly
  `.exs` compilation hits this. Does not affect the acceptance gate
  (precompiled beams). Scope spot-check whether `dream iex` /
  `dream mix compile` share the path. Sibling-owned crate; filed from
  the acceptance lane.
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
- **Retire the `put_chars`/`setopts`/`getopts` intercepts** that
  shadow OTP `io.beam`. The io_server protocol substrate (phases
  A-D) is in place; confirm it has proven solid before retiring.
- `prim_tty:isatty/1`: intercept in place; real check deferred.
- `zlib:*` -- verify full OTP `zlib.beam` coverage on the next
  consumer touch (the common surface is implemented via flate2).
- **`peer` module substrate.** Remaining:
  - The `peer:start_link/1` end-to-end test (child node spawns,
    connects back, `Node.list()` includes it) requires a full DREAM
    daemon boot with `-sname` -- blocked on `erl_distribution` /
    `net_kernel` boot path in DREAM's OTP-AC runner.
- `xmerl` auto-load verification (rebar3 hex.pm manifest parsing).
  Pure Erlang but uses binary pattern matching; `xmerl_scan` calls
  `file:get_cwd/0` which requires `file_server_2` (Chain F +
  Chain A). Re-test once Chain A AC lands.
- `net_adm:ping/1` + `names/0,1` (gated on `rpc:call` from
  ERLY-OWNED cluster).
- **escript run-past-halt (drain-design divergence).** A script `main` that
  prints *after* `erlang:halt(N)` emits that output under DREAM where OTP
  (immediate halt) would not -- DREAM's flush-drain lets the calling process
  run to quiescence. CB-2 made the *exit code* faithful (first-writer-wins on
  the halt arming); the stdout-after-halt gap remains. Closing it means
  terminating the calling process at the halt site, which touches the shell
  `q().` path and `init:stop` -- a bounded but cross-cutting scheduler change.
  See `docs/process/escript-verify-investigation.md` (residual section).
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

- **`erts_internal:spawn_request/4`** -- deferred; promote when a real
  consumer (`peer`/`erpc`/proc_lib) fails an acceptance test.
- **`erlang:spawn_request_abandon/1`** -- deferred (filed alongside the
  2026-06-14 spawn-family sweep). DREAM's `spawn_request/4` delivers its
  success reply to the caller's mailbox synchronously before the BIF
  returns, so there is never a still-pending request to abandon: a faithful
  `spawn_request_abandon/1` would always return `false`. Promote when a
  genuine async-spawn-cancel consumer pattern lands (would require making
  the local spawn_request reply itself async first).
- **`zlib:set_controlling_process/2`** -- needs scheduler pid context
  (BIFs do not receive pid); low priority, deferred until a consumer.
- **`zlib:deflateParams/3` mid-stream continuity** -- true in-stream
  level change needs live Sync/Full flush in the base streaming impl.
- **`re` `{offset, N}` option** (latent) -- `run_inner` does not advance
  the scan to N (re-scans from 0); only matters if the `re.beam` `grun2`
  dispatch path is ever activated (DREAM handles `global` natively).
- **`net_kernel:dflag_unicode_io/1`** -- ERLY-OWNED (route to
  `erly-net-kernel-tokio` if a distribution consumer surfaces it).

Modules confirmed gap-free / pure-Erlang-auto-load: `math`, `lists`,
`maps` (HO paths deferred separately), `calendar`, `proplists`, `dict`,
`sets`, `ordsets`, `gb_trees`, `gb_sets`, `queue`, `io_lib`, `filename`,
`string` (unicode API). NOT-YET-SWEPT at per-BIF resolution (research
thread; mostly Chain-A-blocked pure Erlang): `sasl`/`release_handler`,
`observer`, `runtime_tools`, `inet_db`, `mnesia`, `dets`, `logger`,
`dialyzer`/`typer`.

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

- **RESOLVED (this crate, dreamvm-bif-lists):** `lists:zip/2`, `zip3/3`,
  `unzip/1`, `unzip3/1` raised `badarg` on unequal-length / improper /
  non-list / wrong-tuple-shape input; OTP raises `function_clause` (the
  native BIFs short-circuited where OTP's pure-Erlang clause match fails).
  Fixed to lockstep clause-faithful traversal; pinned by new exception
  oracle entries (`zip_2_unequal_*`, `zip_2_empty_vs_full`,
  `zip_2_nonlist_right`, `zip3_3_unequal`, `zip3_3_nonlist`,
  `unzip_1_nontuple_elem`, `unzip_1_wrong_arity_elem`,
  `unzip3_1_nontuple_elem`), generator-validated against live OTP.
- **RESOLVED (`~p` printable-list heuristic -- the fix was in
  `erly-io-lib`, NOT `dreamvm-term`):** DREAM rendered an integer list
  as a string literal whenever every element was a valid Unicode
  codepoint, but OTP's `~p` does so only for printable **Latin-1** under
  the host `printable_range` (default `latin1`, the `+pc` flag). Repro
  was `io:format("~p~n",[[256]])` -> OTP `[256]`, DREAM `"Ā"`;
  `[97,776]` -> OTP `[97,776]`, DREAM `"ä"`. The original backlog note
  guessed the fix lived in `dreamvm-term`'s Display, but the
  `io:format("~p")` path runs through `dreamvm-bif-erlang::io_format ->
  erly_io_lib::format -> write::as_printable_codepoints`, which was using
  the unicode predicate instead of `printable_latin1_list/1`. Fixed: the
  pretty path now uses the latin1 predicate (`0x20..=0x7E`, `0xA0..=0xFF`,
  named escapes `\t\n\v\f\r\b\e`); `io:printable_range/0` corrected to
  return `latin1` (was `unicode`). Differential oracle regenerated vs
  OTP 29.0.1 with the boundary table; `dreamvm-bif-erlang` io_format
  tests assert the same through the real `format_to_string` path. (The
  separate `dreamvm-term` Display predicate is conservative
  ASCII-only -- it never over-renders -- so it was not the bug; map `~p`
  iteration-order is benign per OTP leaving it unspecified.) A
  `+pc unicode` runtime flag remains a follow-up; the
  latin1-vs-unicode predicate split is already in place.
- **NOTE (dreamvm-cli, NOT this crate):** `dreamvm-cli run` does not
  auto-discover the OTP stdlib `ebin` on the default code path, so a
  module calling a pure-Erlang stdlib fn (e.g. `lists:map/2`,
  `lists:foldl/3` -- which are NOT native HO BIFs; the native HO set is
  only sort/2,usort/2,merge/3,umerge/3,filtermap/2,zipwith/3,zipwith3/4)
  returns `undef` unless `--pa <stdlib>/ebin` is supplied. The daemon /
  `erl` / acceptance paths resolve it; only the bare `run` convenience
  default is affected. Low priority CLI default-codepath polish.

Result: the collection/data-structure stdlib surface is OTP-faithful.
One real compat gap found + fixed in-crate (zip/unzip error class);
the remaining diffs are display-only (`~p` heuristic, term crate) with
byte-identical values.

## Network / TLS

- **Ranch echo round-trip probe** -- static investigation complete;
  B1 (prim_tty kernel supervisor) and B2 (file_server_2) are the
  ordered blockers. Once both land, un-ignore the ranch probe and
  confirm no additional BIF gaps. See
  `docs/process/ranch-verify-investigation.md`.
- `inet:controlling_process/2` caller-pid check (`{error, not_owner}`)
  + mailbox flush. Requires caller-pid threading into the BIF
  dispatch surface (cross-cutting change touching every BIF crate's
  `BifFn` type).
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
- **`global` module** auto-loads and runs through interp unchanged;
  single-node `register_name`/`whereis_name` round-trips (see
  `dreamvm-sched/tests/global_smoke.rs`). On a live 2-daemon cluster
  (kernel app boots the global supervisor tree through interp; Chain A
  AC is NOT a blocker here) `global_name_server` IS running on both
  nodes and -- after the map-shaped-nodeup fix -- accepts the nodeup
  (0 "unexpected message" warnings, validated 2026-06-15). The
  nodeup-Info-shape blocker is RESOLVED (was: DREAM emitted the legacy
  proplist; OTP 29's `global_name_server` requires the map Info
  `#{connection_id := CId}`). **Multi-node registry CONVERGENCE is not
  yet PROVEN end-to-end on DREAM**, blocked by two dist+sched runtime
  defects -- repeated inbound dist RPC wedges the kernel processes
  (wakeup-loss the debug-only wedge-sentinel masks) and SEGFAULTS the
  daemon under connection churn. Full validation, OTP convergence
  differential, deterministic repro, and the two filed runtime gaps
  are under §7 *Cluster ops smoke -> Sweep results*. Also needs
  `erlang:system_info(creation)` system_info key (backlogged
  separately under BIF surface gap-fill).
- **`global_group` module**: cluster partitioning. Same status as
  `global`.
- **`global:trans`-serialised concurrent multi-app takeover races.** The
  release-handling R-series (`release_handler` / `relup` / `appup` +
  distributed-app placement / failover / takeover, R1-R7) is closed; the
  remaining gap is the deeper rolling upgrade across 3 nodes + net
  partition + heal that needs cluster-wide `global:trans` serialisation.
  This is a future `global`-host (C10) conformance item, NOT a
  NodeSubstrate seam-capability gap (§3.3's no-new-capability claim holds;
  R6's deterministic positional handoff is correct for the
  single-distributed-app scope and matches C BEAM). See
  `docs/design/release-handling-and-dist-applications.md`.
- **`code_change/3`** callback invocation in hot reload.
- **`sys` module surface** -- verified loadable; pure-Erlang routes
  through gen_server system-message dispatch. Watch for
  `format_status/2` callback edge cases.
- **`init:stop/1` non-integer fall-through** -- verify the
  `init.beam` stop pathway against Chain A AC boot.
- **`mix release` embedded mode** -- `VmConfig::boot.boot_mode`
  stored + `Scheduler::run_one` autoload gate wired per integration
  tests. Verify with a real `mix release --mode embedded` flow once
  Chain A AC lands.
- **`ERL_DIST_PORT` inbound EPMD bypass** (skip EPMD registration
  entirely per OTP 23+ `-start_epmd false`; the outbound bypass
  works). Promote when a consumer needs zero-EPMD operation.
- **`Config.Provider` runtime injection** -- `application:set_env/3`
  called after boot. Requires AC proper boot (Chain A file_server_2
  phase).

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
- **`Phoenix.Tracker.State.down_replicas/1` crash -- MAPS-LANE
  HYPOTHESIS REFUTED; rerouted (SINGLE-node, `nonode@nohost`).**
  Surfaced by the Class-1 fan-out / presence load rig
  (`scripts/perf-phoenix-liveview-load.sh`,
  `perf-phoenix-liveview-load-2026-06-14.md`): once 2+ presences are
  tracked, the Tracker's 1500ms heartbeat raises
  `FunctionClauseError in Phoenix.Tracker.State.down_replicas/1` with the
  bare KEY tuple `{nonode@nohost, vsn}` as the arg. The ORIGINAL
  diagnosis -- "the `for {replica, :down} <- replicas` generator yields
  the key instead of a `{key, value}` pair, a DREAM map-enumeration
  bug" -- was a HYPOTHESIS and is now DISPROVEN by differential
  `.beam` execution. Mechanism traced: Elixir `for {K,V} <- Map`
  does NOT use the `K := V <- Map` map-generator opcode; it lowers to
  `Elixir.Enum.reduce/3`, which for a plain map calls
  **`maps:fold(Fun, Acc, Map)`** with `Fun(K, V, Acc)` (verified via
  `beam_disasm` of `Elixir.Enum.beam`, label 623 -> `call_ext
  maps:fold/3`). DREAM runs `maps.beam`'s `fold/3` body via the
  iterator protocol (`iterator/1` + `next/1` + `fold_1/4`, native
  `erts_internal:map_next/3`). Drove the EXACT shapes through DREAM
  (the `dreamvm` Vm loading the real Elixir+stdlib `.beam`): `for
  {k,v} <- Map`, `for {replica,:down} <- replicas, do: replica`, and
  the struct form `down_replicas(%State{replicas: replicas})` -- over
  both flatmap (3 entries) and HamtMap (40 entries) reps, with 2-tuple
  keys. ALL match OTP 29.0.1 exactly: pairs come out as `{Key,Value}`,
  the down-filter yields the down KEYS. **The maps/interp enumeration
  is correct; it is NOT the down_replicas defect.** Locked in by the
  committed `map_enum_tuplekey` real-`.beam` fixture (5 oracle entries,
  every enumeration lowering, green default + `unsafe-arena`). The
  live crash means `down_replicas/1` receives a bare `{node,vsn}`
  where a `%State{}` is expected -- i.e. the State struct is corrupted
  / mis-passed UPSTREAM (Tracker merge/clock/delta logic, or dist
  term decode of a received `replicas` map). REROUTE the
  investigation off the maps lane: trace the actual caller arg with
  `DREAMVM_TRACE_EXIT_TO=Elixir.Phoenix.Tracker.Shard` (or instrument
  the heartbeat) to find where a replica name is substituted for the
  State at a `down_replicas(state)` call site. Repro:
  `MODE=fanout CLIENTS=2 BUMPS=4` with the publish settle raised above
  1500ms, or `MODE=presence`. The C4 flip / X-reg work is unrelated.

## Compat-binary tree

> **DECIDED -- see `docs/design/compat-binary-tree.md`.** That design
> inventories the full OTP binary surface, audits DREAM's current state
> against the real `dreamvm-cli` code, decides the architecture for each
> binary (native multi-call `dream` + basename symlinks / ERLY-OWNED host
> / OTP-`.beam`-consumed launcher), and sequences chunks CB-0..CB-11.
> Verified already-done (retired from this list): `-eval`/`-s`/`-run`
> dispatch (`run_erl_shim_inner` dispatches `erl_eval:eval_str`; the stale
> in-code "Gap" doc-comment has been corrected), `-args_file` expansion,
> multi-`-config` last-wins, release-layout discovery.

Chunk sequence (priority by tooling unblock; full DoD in the design):

- **P0 build/run loop:** ~~CB-0 named-boot resolver~~ **DONE** (`-boot
  start_clean`/`no_dot_erlang` resolve via `init.erl::get_boot/2`'s search;
  `resolve_boot_value` + `extract_boot_flag` in `daemon_cmd.rs`).
  ~~CB-1 `erlc`~~ **DONE (compiles end-to-end)**: `dream erlc foo.erl`
  produces a `.beam` behaviourally identical to OTP-erlc's output
  (`tests/dream_erlc_compile.rs`). The two substrate fixes that closed it
  also unblock CB-2/CB-3 on the IO side: (1) the daemon registers a faithful
  headless kernel IO tree (`standard_error` -> host stderr + `user`,
  idempotent, via `dreamvm_user_io:ensure_kernel_io/0` from
  `register_kernel_io_processes`) so `erl_compile`'s
  `group_leader(whereis(standard_error), _)` no longer badargs -- the full
  `prim_tty`-backed `user_drv`/`standard_error` stack is a documented
  follow-up (see "user_drv + group full stack" below); (2) `term_to_binary/2`
  accepts the OTP-26+ `deterministic`/`local` options (the `beam_asm`
  literal-table pass uses `[{minor_version,2},deterministic]`). Then ->
  ~~CB-2 `escript`~~ **DONE (all three script kinds run)**: `dream escript`
  + the `escript` basename run OTP's `escript.beam` on source / beam /
  archive (basename + `-escript main`) scripts, matching OTP-29 stdout +
  exit code (`tests/dream_escript_run.rs`). Launcher
  `main.rs::escript_erl_flags` + `parse_shebang_args` (the `%%!`-row splice);
  substrate fixes: primary-archive ROOT module resolution
  (`code_path.rs` Case 4), `halt/N` first-writer-wins exit code
  (`maybe_arm_halt_drain`), launcher quiet-mode (`QUIET_LAUNCHER`). `rebar3`
  now launches end-to-end; `erlang:phash/2` landed (clears `dict:store/3` in
  `init_config/0`); `erl_prim_loader:read_file/1` now serves the primary
  archive (clears `application:load(rebar)` -> `application:get_env(rebar,
  providers)` -> the `{badmatch,undefined}` in `rebar3:run_aux/2`), so
  `dream escript rebar3 version` runs to completion (`rebar 3.25.1 on
  Erlang/OTP 29`). Next cliff is a PERF cliff: app-loading drives an
  `erl_scan`/`erl_anno` tight loop that takes ~90s for `version` (see
  `rebar3-empirical-investigation.md`). Then -> ~~CB-3 launcher~~
  **CB-3 LAUNCHER DONE; BOOT PERF-BLOCKED**: `elixir`/`iex` are dedicated
  launchers (`main.rs::elixir_erl_flags`/`iex_erl_flags`), no longer
  pass-through `OTP_SHIM_NAMES`. `elixir` -> `-noshell -boot no_dot_erlang
  -elixir_root <root>/lib -pa <root>/lib/elixir/ebin -s elixir start_cli
  -extra`; `iex` -> `-user elixir +iex`. `discover_elixir_root`
  (`DREAM_ELIXIR_ROOT` or `elixir`/`iex` on PATH). Elixir's `.beam` set is
  consumed (ADR 0012): `-elixir_root` honoured via `init:get_argument` so
  `elixir:start/2` `code:add_pathsa`'s the sibling ebins; injected `-boot
  no_dot_erlang` starts `application_controller` (without it the boot dies
  `{noproc, application_controller}`). Bounded smoke
  (`tests/dream_elixir_smoke.rs`): boot LOADS Elixir + reaches
  `application:ensure_all_started(elixir)`, then hits the dispatch/memory
  cliff (OOM-aborts in ~2s under a 3 GB cap -- same root as rebar3 ~90s /
  typer ~10 GB). **CB-3 next step = the dispatch-loop perf lever** (no
  launcher/code-path/BIF gap remains on the boot path; `mix` launcher DONE);
  then un-ignore `dream_elixir_io_puts_matches_system`.
  Unblocks `iex -S mix` / `mix test` / `mix release`. The dispatch lever
  is THE shared wall for the whole compat-tool tier (rebar3, Elixir/iex,
  typer/dialyzer all hit the same cliff). Several sub-levers have already
  landed (cross-module call resolution O(n)->O(1) cache; cons-spine
  borrow-walk; per-opcode read-only-operand borrow reader -- detail +
  measurements in `docs/process/rebar3-empirical-investigation.md`
  POST-O(1)-WIN section), bringing rebar3 `version` 90s -> 12s and making
  Elixir `IO.puts(:ok)` complete (was OOM). **Remaining:** the 457-arm
  dispatch `match` + the genuine move/store/construct clones (op_move,
  put_list, put_tuple); fib(35) DREAM ~2.9s / C BEAM 0.15s (~20x raw
  compute gap). Hot workload is `erl_scan`/`erl_parse` during `.app` file
  parsing (687KB `erl_parse.beam`); largest single intra-module gap: 0.75s
  in `erl_scan` between two cross-module dispatch events.
- **P1 dist/ops:** CB-4 install layout + `which erl` + basename dispatch
  + erlexec-arity table (**spec'd -- see
  `docs/design/compat-binary-install-and-arity.md`**: the per-flag arity
  table from `erlexec.c` that fixes the `-env FOO -noshell` divergence via
  a positional value-grouping scan; the `$ROOT`-shaped install +
  `which erl` -> `dream` symlink decision; the busybox basename dispatch +
  asdf/mise plugin (kerl out); chunks CB-4a arity table -> CB-4b install
  layout -> CB-4c symlink wiring, CB-4d `erts-<vsn>` shim CONTINGENT) ->
  CB-5 `epmd` daemon **(DONE)**: the production `dreamvm-cli daemon`
  self-hosts EPMD via the ERLY-OWNED `erly-epmd-host-tokio::EpmdHost`
  (not client-only) -- standard-mode embed on the configured address,
  `--epmd-mode auto|embedded|external` toggle (default `auto`, OTP
  first-node-starts-epmd parity), bypass + external paths preserved. See
  `docs/crates/dreamvm-cli.md` (## Embedded EPMD) and
  `crates/dreamvm-cli/tests/embedded_epmd.rs`. -> CB-6 `erl_call`
  subcommand (over `erly-rpc-tokio`).
- **P2 contingent / own sub-design:** CB-7 `heart` native helper, CB-8
  `run_erl`/`to_erl` (both CONTINGENT), CB-9 `dialyzer`/`typer` (own
  sub-design `docs/design/dialyzer-typer-compat.md`: launcher reuses the
  CB-1 `-run` seam; chunks DT-1 launcher (DONE: `dialyzer`/`typer` native
  launchers, `main.rs::dialyzer_erl_flags`/`typer_erl_flags`) -> DT-2
  debug_info->Core (DONE: `dialyzer_debug_info_probe.rs`) -> DT-3 MVP
  differential vs prebuilt PLT (DONE: `dream_dialyzer_diff.rs`, byte-exact
  vs OTP 29.0.1 under `--no_indentation`; closed the `erlang:phash/2`,
  `ets:give_away/3`-delivery, and `ets:info(_,memory|owner|heir|id|node)`
  gaps en route) -> DT-3a default-indent warning byte-exactness (**root
  cause GAP-8: `re:run` rejected iolist subjects,
  `dreamvm-bif-erlang/src/re.rs`; RESOLVED 2026-06-14 -- subject path now
  flattens full `iodata()` via `stdlib::collect_iolist`, DT-3a closed at
  the `re:run` level**) -> DT-4
  PLT-build on DREAM (write path + staleness; **BLOCKED 2026-06-14 on
  GAP-9 `--build_plt --apps erts` UB-panic in interp/gc unsafe-arena +
  GAP-10 `--build_plt <single.beam>` -> `exit(calling_self)` interp
  process-registration; both FILED**) -> DT-5 typer source mode
  (`compile:noenv_file`); DT-6 full-PLT perf deferred), CB-10 `ct_run`
  (own sub-design
  `docs/design/ct-run-compat.md`: launcher reuses the multi-`-s` seam
  with the `ct_run.c` `-config`->`-ct_config` rename pass, no `-boot`;
  chunks DT-CT-1 launcher (DONE: `ct_run_erl_flags` + basename/subcommand
  dispatch + flag-rename pass, 9 unit tests; the empirical run found the
  B-DIST blocker, now RESOLVED -- CT boots distributed via native dist,
  next gate is B-CT-AC; see §10) -> DT-CT-2 MVP differential vs prebuilt suite
  (one pass + one fail, summary `{Ok,Failed,{US,AS}}` + exit code) ->
  DT-CT-3 log/HTML sanity -> DT-CT-4 runtime suite compile (shares the
  `compile:file` compiler-on-source prereq with typer DT-5 / dialyzer
  DT-2) -> DT-CT-5 realistic single-node suite; DT-CT-6 distributed CT /
  hooks / cover deferred), CB-11 asdf/mise
  plugin. `gleam` is external (DREAM provides the targets; smoke after
  CB-0/CB-1/CB-2).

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
  multi_time_warp), `kernel_poll` (false vs true).
- **`system_info` build-identity keys -- RESOLVED.** The introspection
  sweep (2026-06-14, differential vs OTP 29.0.1 `erl_bif_info.c`) found four
  tool-relevant `system_info/1` keys raising `badarg` where OTP returns a
  deterministic value: `build_type`/`emu_type` -> atom `opt` (release build;
  `erl_bif_info.c:2799-2822`), `emu_flavor` -> atom `emu` (interpreter
  dispatch, not BEAMASM; `:2824-2831`), `driver_version` -> charlist `"3.3"`
  (`erl_driver.h:71-72`), `nif_version` -> charlist `"2.18"`
  (`erl_nif.h:67-68`). `crashdump_viewer`/recon build banners + code-loading
  read these. Closed in `dreamvm-interp::dispatch::runtime_system_info` with
  failing-test-first unit coverage (charlist round-trip + atom shape). The
  `process_info/{1,2}`, `statistics/1`, and remaining `system_info/1` key
  surfaces were re-diffed against OTP's full `pi_args[]`, statistics spec,
  and `system_info_1` arms and are key-complete (no further `badarg`-on-
  valid-key gaps). The vm-tuning-guide's stale `+W -> system_info(
  driver_version)` claim was corrected in the same pass.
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
- **`user_drv` + `group` full stack.** The io_server protocol
  phases (user registration, sync io_request round-trip,
  `io:get_line`/`get_chars`, `-remsh` passthrough) are in; the full
  user_drv/group stack rides the interactive-shell arc in plan.md.
  Largest daily-ops pain.
- **LiveDashboard OS-data page full web-boot acceptance smoke.** The
  `os_mon` native backend + the `:os_mon` application no-op are closed
  (O-1..O-6; the `os_mon_callback/0` MFA sequence returns real data
  end-to-end). The residual is a full Phoenix LiveDashboard *web boot*
  that drives the OS-data page over HTTP and asserts the rendered metrics
  -- an acceptance-harness item (heavy + flaky, belongs with the
  cluster/Phoenix acceptance suite), not an os_mon-backend gap. Candidate
  when the acceptance harness grows a LiveDashboard page-render probe.

## Daemon lifecycle + systemd

- **`logger_disk_log_h` file handler** -- OTP's rotating file log
  backend (`max_no_bytes` + `max_no_files`). Required for file-
  based logging (vs stderr-only). Dependency: `disk_log:*` + file
  write.

## Cgroup + NUMA + resource awareness

- **`+stbt` scheduler bind type** -- NUMA-aware CPU affinity.
  Multi-socket production hardware suffers L3 cache misses without
  this. Deferred to v0.7: approach is `core_affinity` crate +
  tokio's `on_thread_start` hook. Requires multi-scheduler substrate.

## Security primitives

### TLS hardening (single-tenant)

- **ALPN -- server `{alpn_preferred_protocols}` + client option name (RESOLVED).**
  A real-Phoenix/TLS sweep found two BEAM divergences in the ALPN surface, both
  closed in `dreamvm-bif-ssl`: (1) `ssl:listen/2` parsed no ALPN option at all,
  so a Phoenix/Bandit HTTPS server could never negotiate `h2`
  (`ssl:negotiated_protocol/1` always returned `protocol_not_negotiated`); (2)
  the *client* `ssl:connect` path matched the *server* option name
  (`alpn_preferred_protocols`) instead of OTP's client-only
  `alpn_advertised_protocols`, silently dropping a real OTP client's ALPN list.
  Now wired with the correct side-specific names (server advertises +
  first-match-selects; client offers), differential-tested vs OTP 29.0.1.
  See `docs/crates/dreamvm-bif-ssl.md` "ALPN" section. OTP: `ssl.erl:1805`
  (server), `ssl.erl:1409` (client), `ssl_config.erl:1200`
  (`assert_client_only`).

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
  - **Intermediate cipher-info shape divergence (documented, niche).**
    DREAM's `pem_decode/1` returns an encrypted entry's cipher-info as
    `{<<CipherName>>, <<FullEncPkiDer>>}` (re-parsed at decrypt time) vs
    OTP's `{CipherName, #'PBES2-params'{...}}` record. The common
    `pem_entry_decode(Entry, Password)` path is OTP-correct; only code
    that manually destructures the PBES2-params record observes it.
  - Still honest-`notsup` (deferred per consumer): legacy
    PBES1/DES-EDE3/AES-192.
  - SubjectPublicKeyInfo deep-decode covers RSA + EC SPKI key types; the
    residual: DSA / ML-DSA / ML-KEM / SLH-DSA SPKI deep-decode raises honest
    `notsup`. Promote per consumer.
- **PKCS#12 parsing** (#75) -- `.p12` / `.pfx` cert bundle loading.
  v0.6-CONTINGENT (trigger: operator with PKCS#12 provisioning).

### Binary_to_term safety (single-tenant)

- **`binary_to_term/2 [safe]` full atom-creation restriction.**
  Requires a tag-scanning pass before decode (fun-term rejection
  and `max_depth`/`max_size` caps are already enforced). Promote
  when a consumer relies on atom-creation restriction.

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
- ~~**`dreamvm-compat-bins`** umbrella crate (one `[[bin]]` per tool)~~
  -- **REJECTED** by `docs/design/compat-binary-tree.md` in favour of a
  single multi-call `dream` binary + basename symlinks (busybox pattern;
  simplicity.md). OTP's own tools share a single launcher shape; twelve
  `main`s buy nothing.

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
- **Daemon banner residual:** `NodeTerminated` in `daemon_cmd.rs` drive
  thread uses raw `eprintln!` (not `daemon_enote!`) -- a crash path that
  should be gated on shell mode.
- **Workspace Cargo version is stale (0.4.0).** Leaks into
  `system_version`, the CLI boot/daemon banners, and the CBOR crashdump
  header. Bump `Cargo.toml workspace.package.version` when v0.6
  versioning is decided; the strings self-heal.
- **Dynamic-apply intercept gaps -- the non-runtime families remain (Gate-1).**
  The runtime-state arm is wired (`apply_fun_inner`'s external-fun arm threads
  the `ProcessBifCtx` through the pdict + runtime-state intercepts + the
  `ProcessBifTable`, so `fun erlang:get/1` etc. handed to a native HO BIF
  dispatches like a direct call; `interp_intercepts_via_higher_order_bif_apply_fun`).
  REMAINING: the non-runtime intercept families (code / init / file / port /
  persistent_term CallExt intercepts) are still unreachable via dynamic apply
  -- e.g. `apply(persistent_term, get, [K])` from erl_eval. Sweep the same way
  (add the intercept arms to the apply/2,3 + Apply-opcode + call_fun +
  apply_fun_inner sites). Pinned by the `#[ignore]`'d
  `pdict_via_higher_order_bif_apply_fun` / `erlang_runtime_bifs.rs`.
- **Match-spec `IsFunctionArity` requires a literal N at compile time.**
  OTP compiles guard-BIF args as general expressions, so
  `{is_function, '$1', '$2'}` is plausibly legal but a DREAM compile
  error. Unverified -- probe first.
- **Match-spec `ets:match_spec_run/2` caller-pid residual.** The
  do_catch body model + guard_tab + arithmetic comparators landed; the
  registry path (`EtsRegistry::match_spec_run`, no caller pid)
  guard-fails `self/0`/`node/0`. Thread a caller pid into it if a real
  consumer needs them there (OTP runs `match_spec_run` in the calling
  process).
- **Hoist a `Term`-level tuple-record predicate.** The is_record
  guard arm added a layer-legal but heavy `dreamvm-ets` ->
  `dreamvm-bif-erlang` dep edge (pulls loader/flate2/chrono into
  ets's build closure). The established sharing pattern for type
  tests is a `Term::is_*` helper in `dreamvm-term`; moving the
  tuple-record predicate there and pointing both consumers at it
  drops the edge. Three-crate refactor; deliberately deferred.
- **ETS compiled match-spec must be a magic ref -- GOVERNED BY ADR 0013
  (chunk N5).** `ets:match_spec_compile/1` returns `{'$dream_ms', Spec}`
  (a tuple); OTP returns a MAGIC REF (`erts_db_make_match_prog_ref`), and
  `ets:is_compiled_ms/1` checks it. `ets:is_compiled_ms/1` itself now SHIPS
  against the current tuple repr (recognizes the `{'$dream_ms', Spec}` wrapper
  whose embedded spec compiles; raw lists / non-MS terms are false) -- what
  remains in N5 is making the wrapper an UNFORGEABLE magic ref so it answers
  `is_reference/1`-true and cannot be hand-constructed. Observable via
  `is_reference/1`. Same
  representation class as `re:compile`, `binary:compile_pattern`, and zlib
  stream handles (all `Repr::Resource` where OTP uses `reference()`) -- ONE
  cross-cutting work item. ADR 0013 folds it into the narrow-Term redesign:
  the boxed-ref payload gains a magic-payload slot + a `Ref -> program`
  side table, so these return real `is_reference/1`-true refs. Sequenced as
  N5, after the boxed-ref variant lands. See ADR 0013 §3.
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
- **interp HO-BIF trap-resume substrate.** A `.beam` fun passed to a
  native HO BIF (`lists:sort/2`, `filtermap/2`) parking on `receive`
  trips the `apply_fun` fault instead of trap-resuming. The substrate
  half (`setup_closure_entry`/`ApplyFunCall`, interp lib.rs ~4604-4660)
  is still deferred. (Related: the `apply_fun` substrate smell in the
  cross-cutting observations.)
- **`controlling_process/2` mailbox flush.** Owner-gate done in inet+ssl, and
  the process-BIF dispatch path resolves `ssl:controlling_process/2`; the
  remaining gap is the FLUSH (re-deliver queued `{tcp,..}`/`{ssl,..}` from old
  owner to new), which needs cross-process mailbox access in `dreamvm-sched` --
  part of the shared "scheduler mailbox-manipulation from a BIF" capability
  below.
- **Scheduler mailbox-manipulation capability** (unblocks several): pg
  `demonitor/2` flush, `controlling_process/2` flush. All need a way for a BIF
  to drain/rewrite another process's mailbox via the scheduler. Design it once.
  (Dist `DemonitorPName` does NOT need this -- it only removes a `monitors_in`
  entry on the named process; done in the live-path name/alias resolution
  chunk above.)
- **pg per-scope host isolation + `demonitor/2` flush.** `PgHostHandle`
  (`dreamvm-host-runtime`) has no scope parameter, so pg scopes collapse onto
  one host (OTP `pg:start_link(s1)`+`s2` are independent). DECISION: add a scope
  param to the host API. The demonitor flush is the mailbox-manipulation item.
- **Top-level bare tail-call into a trapping BIF -> `UnsupportedInstruction`.**
  OTP rewrites heavy tail-BIF sites into a resumable `i_call_ext + deallocate_return`
  frame; DREAM's `Deallocate + CallExtOnly` with an empty stack has no frame to
  resume into. FIX: synthesize a top-level resume frame (interp substrate).
- **Export dual-source-of-truth** (investigate first). `function_exported/3`
  answers from the ExpT-derived registry while external dispatch scans
  `module.functions`. A mutated `.beam` (ExpT `fact/99` vs body `fact/1`) yields a
  registry export naming no dispatchable function. The loader is OTP-faithful
  (`parse_export_table` validates ranges, not arity-vs-body). REPRODUCE the
  auditor's OTP-29 result (`function_exported(factorial,fact,99) -> false`) before
  acting -- it suggests OTP WOULD register the corrupted arity. Spans ir/sched/
  bif-erlang/interp.
- **inet option strictness.** DECISION: (a) closed-socket
  `setopts/getopts -> {error,einval}` -- do it (low Phoenix risk). (b) `setopts`
  unknown-option strictness: the leniency masks UNIMPLEMENTED options, not
  truly-unknown ones, so the chunk is "audit which options Phoenix/Cowboy pass
  that DREAM ignores -> IMPLEMENT those -> then make truly-unknown strict (einval)",
  gated on a `just acceptance` run.
  (The `+fnl`/`+fnu`/`+fna` filename-encoding flag is wired through
  `file:native_name_encoding/0`; **residual:** the `w|i|e` warning-mode suffix
  is parsed but discarded -- it selects wrongly-coded-name reporting, a channel
  DREAM does not yet surface; tied to the `list_dir/1` undecodable-name
  SkipInvalid residual in `docs/crates/dreamvm-bif-file.md`.)
- **`binary_to_term` compressed-payload atom interning** (narrow residual): the
  new `etf::intern_atoms` (shipped this session) skips `COMPRESSED_EXT`, so a
  compressed non-safe payload's novel atoms still don't reach the node table.
  Needs the erly-etf decompress-then-walk helper (see ERLY-OWNED).

### Resilience / infra

- **Restore OTP default `logger_std_h` handler.** Currently suppressed, so
  `logger:get_handler_ids/0` omits `default`. Needs logger_olp/logger_sup
  overload-protection supervision in the scheduler/boot substrate.

### Test-infra + oracle discipline (ADR 0008)

- **Oracle regenerator arc -- COMPLETE for the actionable tier; pg + logger
  remain spot-check BY DESIGN.** Every Required-tier oracle generator is now a
  FULL or PARTIAL regenerator driving the pinned OTP over the committed input
  set (exception, bif, interp, crypto, lists, maps, process, mailbox, gc, zlib,
  counters, code_server, application, jiffy -- all wired verify-only into
  `gen-all-oracles`; `curated = true` + `curated_reason` carve-out per ADR 0008
  for genuinely-non-reproducible entries). REMAINING, principled-not-actionable:
  **pg + logger stay spot-check generators by design** -- their entanglement
  reasons are documented in `crates/xtask/src/oracle/mod.rs` (spot-check
  generators section), and the `oracle_tag` -> `otp_expr` harness is available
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

### Cleanups / low

- **`float_to_list_scientific20` duplication.** `dreamvm-bif-lists::construction.rs`
  duplicates the exponent fix-up in `dreamvm-bif-erlang::stdlib::format_scientific_otp`;
  hoist one copy into `dreamvm-term` (shared dep).
- **Remaining RSA-PSS gaps** (`dreamvm-bif-crypto`): distinct `{rsa_mgf1_md, X}`
  where X != signing digest -> `notsup` (the `rsa` crate ties MGF1 to the signing
  digest); a true RFC-8017 MAX-salt (`-2`) verifier. Documented in the crypto
  scope doc; promote when a strict consumer appears.
### ERLY-OWNED (route to erly agent-pool)

- **Loader accepts the OTP-20 legacy `Atom` chunk that C BEAM rejects.**
  `erly-beam-format::iff.rs::select_atom_chunk` falls back to the latin-1 `Atom`
  chunk; C BEAM rejects with `BEAMFILE_READ_OBSOLETE_ATOM_TABLE`.
- **`[safe]` must decompress `COMPRESSED_EXT` before the safe atom check.**
  OTP decompresses first (`external.c:1744/1758`) then applies the safe check on
  the inflated stream. erly owns the zlib framing; needs an erly-etf decompress
  helper the dreamvm-etf prescan/intern can call (unblocks the compressed
  `binary_to_term` residual above).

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

- **`mix test` against DREAM** explicit empirical scenario entry.
  Distinct blockers: `apply_fun` for ExUnit, `telemetry` for
  instrumented tests, `code:load_binary/3` for `meck`.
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

The **Class-3 distribution-throughput rig has LANDED**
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
- **Class-1 measurement gaps (rig follow-ups).** presence churn is BLOCKED on
  the DREAM Tracker upstream-corruption bug (see `down_replicas/1` under pg);
  browser render has no headless browser; cross-node fan-out/presence is
  measured single-node only. Each is a rig-extension, not a Gate-2 lever.

---

# ERLY-OWNED -- route to erly

Primitives DREAM consumes via thin wrapper. When v0.6 surfaces the
gap, route to erly's backlog.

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
coverage gaps (2026-06-12)` above. Modules not yet swept at per-BIF
resolution: `file`, `filename`, `unicode` (sub-fn level), `re`,
`zlib`, `sasl`, `observer`, `runtime_tools`, `inet_db`, `net_kernel`,
`mnesia`, `dets`, `logger`.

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
Surfaced gaps: the P0 interp bit-match bug (above), `io_lib:format`
`~F.P.PadModC` based-integer control, and `dream elixir <script>`
on-the-fly compile (both under `## Stdlib BIFs`).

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

### Sweep results (2026-06-14, real multi-daemon DREAM cluster)

Booted real 2-node `dreamvm-cli daemon` clusters (private EPMD,
plaintext + TLS dist) and exercised the clustered-app + operator
operation surface against the just-landed dist reply-routing fix.
Differential vs an OTP 29.0.1 `erl -name` cluster where relevant.
Verdict: **the distributed-operations surface is SOLID after the
reply-routing fix -- every op works EXCEPT OTP `global` multi-node
convergence**, which has one precise root cause filed below.

WORKING (validated live against real daemons):

- **Connectivity** -- `net_adm:ping` (`cluster ping`), EPMD discovery
  + dist handshake (plaintext + mTLS), `nodes/0`, `monitor_nodes`
  nodeup/nodedown. Proven by `cluster.rs` formation/crash,
  `tls_mesh`, `partition_heal`, `dynamic_member`.
- **RPC round-trip + return-value correctness** -- `rpc:call/4` over
  real dist returns the right value from the remote node (this is the
  cousin of the just-fixed `gen_server:call`-over-dist reply path).
  Validated end to end by R5b/R6 (`cluster app-status` reads
  `application:which_applications/0` + `loaded_applications/0` return
  values over RPC, differential vs the committed C BEAM oracle -- both
  GREEN, ~120s each) and `cluster status` (`erlang:nodes/1` +
  `erlang:statistics(uptime)` return values). The reply-routing fix
  is confirmed: replies are no longer lost on distributed nodes.
- **Distributed processes** -- cross-node `spawn_request/4`
  `[link]`/`[monitor]`, remote-pid death -> `DOP_EXIT` /
  `DOP_MONITOR_P_EXIT`, `exit/2` to a remote pid, link/unlink,
  nodedown -> `{'EXIT', _, noconnection}`. Live 2-daemon differential
  GREEN (`dist_exit_link_e2e`, `dist_spawn_link_monitor`,
  `multi_peer_remote_monitor`).
- **pg** (Phoenix.PubSub substrate) -- join/leave/get_members
  replicate across nodes; group membership converges on dynamic
  join/leave. GREEN (`dynamic_member`). pg matches the bare 2-tuple
  `{nodeup, Node}` so it is unaffected by the global gap below.
- **Distributed application bits** -- `application:which_applications`
  on a remote node via RPC, distributed-app placement / failover /
  takeover. GREEN (R5b/R6).

RESOLVED -- **the `global` nodeup Info-shape mismatch is FIXED and
validated end-to-end on a live 2-daemon cluster.** OTP's
`global_name_server` (kernel 11.0.1) subscribes with
`net_kernel:monitor_nodes(true, #{connection_id => true})` and its
nodeup `handle_info` clauses require EITHER `Node =:= node()` OR a
**map** Info `#{connection_id := CId}` (`global.erl:1433`). The
map-shaped-nodeup fix ("fix(dist): map-shaped nodeup Info for
monitor_nodes MAP subscribers") makes
`apply_nodeup_to_subscribers` (sched
`run_loop/helpers.rs`) + `deliver_nodeup` (distribution
`router.rs`) emit `#{connection_id => CId, node_type => visible}` to
map-info subscribers and keep the proplist for legacy LIST
subscribers, keyed on `ProcessFlags.monitor_nodes_with_map_info_count`
(set by `bif_process_flag({monitor_nodes, MapOpts}, _)` when the
MapOpts has no `list` marker). Verified live (2026-06-15, real
`dreamvm-cli daemon` 2-node cluster, OTP ebins on `[code] paths`,
`start_apps = ["kernel","stdlib"]`):
  - `global_name_server` IS running on both DREAM nodes
    (`rpc:call(N, erlang, whereis, [global_name_server])` ->
    `<X.17.0>` on each). The earlier "gated on Chain A AC
    auto-starting the global supervisor tree" note is OBSOLETE -- the
    kernel app's boot starts global's server through interp unchanged.
  - **ZERO** `global_name_server received an unexpected message`
    warnings on either node's log (was 2x per node before the fix).
    Instrumented `bif_process_flag`: global (pid 17) subscribes via
    the tuple MAP form (`opts={connection_id => true}`,
    `wants_map_info=true`); the nodeup-drain delivers it
    `with_info=1 with_map=1` -> the map-shaped nodeup. Global accepts
    it. The proplist failures seen on first boot were a STALE
    pre-fix binary; a clean rebuild on the fix branch shows 0.
  - OTP differential (the convergence reference, captured live this
    session): an OTP 29.0.1 2-node `peer` cluster
    (`global:register_name(myglobal, Pid1)` on n1 -> `yes`,
    `global:sync()` both, `global:whereis_name(myglobal)` on n2 ->
    the n1 pid, `global:registered_names()` -> `[myglobal]`,
    `converged=true`). DREAM must match this.

RESOLVED -- **the wakeup-wedge + the inbound-churn SIGSEGV are FIXED
and the fix is VALIDATED end-to-end on a live 2-daemon cluster under
sustained inbound RPC churn.** The two dist+sched defects that
previously blocked the convergence proof ("fix(sched,process): close
the dist-load wakeup wedge + the inbound-churn SIGSEGV") are gone.
Verified live (2026-06-15, slot-4, real `dreamvm-cli daemon` 2-node
cluster, OTP ebins, `start_apps=["kernel","stdlib"]`, embedded EPMD):
6 rounds of `dreamvm-cli cluster global-converge` (each: a fresh
hidden-node dist handshake issuing `erlang:whereis` + `global:sync` +
read-only `global` calls -- the exact short-lived-inbound-connection
shape that previously segfaulted) -> **BOTH daemons survived every
round: 0 wedge-sentinel lines, 0 segfaults, 0 panics, both alive at
the end.** Committed as the survival invariant of the
`global_converge` acceptance test (`crates/dreamvm-acceptance/
tests/global_converge.rs`), which fails loud (with the OS exit status)
if either daemon dies during the churn. The earlier "filed not fixed"
gap (wedge masked by the debug-only `check_wedge_invariant` sentinel +
the unsafe-arena UAF segfault) is closed.

GAP FILED (NEW -- the residual gate on convergence; runtime crates,
not acceptance-harness-owned, so filed not fixed) -- **OTP `global`
never completes the nodeup-driven `init_connect` / resolver-locker
exchange, so `known`/`synced` stay EMPTY and `global:register_name/2`
hangs.** With the wedge + segfault gone I drove the full
register/sync/whereis sequence on the live cluster and pinpointed why
the registry does not converge:
  - Repro (deterministic): boot 2 DREAM daemons (OTP ebins,
    `start_apps=["kernel","stdlib"]`, embedded EPMD), then
    `dreamvm-cli cluster global-converge gn1 gn2 --epmd-address ...`.
    `erlang:whereis(global_name_server)` -> a live pid on n1 (OK), then
    `global:register_name(myglobal, Pid)` HANGS (probe times out;
    daemons stay alive -- a clean hang, NOT a crash).
  - Localised via the DREAM-native RPC probe (NOT an OTP escript -- an
    OTP hidden control node's `net_adm:ping` into DREAM hangs
    separately; the DREAM prober's own dist path is the authoritative
    driver here):
    * `global:info/0` (local `gen_server:call`) on n1 -> OK.
    * n1-originated cross-node `gen_server:call({global_name_server,
      n2}, info)` -> OK. So name-addressed cross-node delivery (the
      `gen_server:multi_call` shape `set_lock` uses) WORKS.
    * `gen_server:call(global_name_server, get_known)` and
      `get_synced` -> **`[]` (empty) on BOTH n1 AND n2.**
    * `global:sync()` on both nodes -> returns `ok`, but `get_known` /
      `get_synced` are STILL `[]` afterwards. sync is a no-op because
      global considers itself connected to zero global peers.
  - Root cause: `global:register_name/2` (`global.erl:452-466`) does
    `gen_server:call(global_name_server, {registrar, Fun})`; the
    registrar runs `trans_all_known(Fun)` (`global.erl:1728`) whose
    lock-node set is `[node() | get_known()]`. With `get_known() = []`
    the lock loop (`set_lock_known`, `global.erl:1737`) never settles
    and `register` blocks. `known` is populated by `handle_nodeup`
    (`global.erl:2981`), which on a map-shaped `{nodeup, Node,
    #{connection_id := CId}}` does `gen_server:cast({global_name_server,
    Node}, {init_connect, ...})` + spawns a resolver; the resolver +
    the_locker then exchange `{lock,...}` / `{exchange,...}` messages
    **PID-to-PID** (direct `Pid ! Msg` between the two nodes' locker
    processes, plus `gns_volatile_send`). That exchange never
    completes on DREAM, so `known` never gets the peer. The nodeup
    map-shape itself is correct (global accepts it, 0 unexpected-msg
    warnings -- validated separately); the breakdown is the
    subsequent resolver/locker exchange.
  - Likely suspects (for the fix lane): (1) the cross-node
    `gen_server:cast` to a remote registered name (`reg_send` of the
    `init_connect` message) on nodeup, or (2) the PID-to-PID
    `the_locker`/resolver message exchange across dist (the
    `monitor`/`{lock,...}` round-trip), or (3) `insert_lock`'s
    `erlang:monitor(process, Pid, [priority])` (`global.erl:2109` --
    the `[priority]` monitor option). Owners: `dreamvm-distribution`
    (reg_send-cast + PID-to-PID dist delivery on nodeup) /
    `dreamvm-sched`. Also still needs `erlang:system_info(creation)`
    (filed separately) for full global parity.
  - Differential reference (OTP 29 2-node `peer` cluster, captured
    live 2026-06-15): `register_name(myglobal, Pid1)` -> `yes`,
    `whereis_name(myglobal)` on n2 -> the n1 pid, `registered_names()`
    -> `[myglobal]` on both, `CONVERGED: true`. DREAM must match.
  - The `global_converge` acceptance test carries an
    `EXPECT_CONVERGENCE` flag (currently `false`): it asserts the
    churn-survival invariant today and, when this gap closes, the
    probe's full register/sync/whereis convergence assertion flips on
    (the test PANICS if convergence lands while the flag is still
    `false`, forcing the flag + this entry to be updated).

GAP FILED (minor, harness/CLI ergonomics) -- **`dreamvm-cli cluster
ping|nodes|status` ignore the EPMD address.** Only `cluster
app-status` exposes `--epmd-address`; the other three subcommands
hardcode `127.0.0.1:4369` (`ProbeArgs` has no flag; `DreamNode::start`
+ `probe_status`'s `ConnectOptions::default()` both default to 4369)
and do not honour `ERL_EPMD_PORT`, so they cannot probe a cluster
running on a private/embedded EPMD on an ephemeral port (the CB-5
embedded-EPMD shape the acceptance harness + R5b/R6 use). Fix
(`dreamvm-cli` crate): add `--epmd-address` to `ProbeArgs` and thread
it into `DreamNode::with_epmd` / `ConnectOptions.epmd_address`, exactly
as `AppStatusArgs` already does. Low risk; operator-ergonomics only.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`. Cliff map +
empirical re-runs in `docs/process/rebar3-empirical-investigation.md`.

State (re-validated 2026-06-15, slot-4, OTP-29 rebar3 3.25.1, both VMs):
- `rebar3 version` -- green, byte-identical, exit 0.
- `rebar3 new lib mylib` -- **GAP-R1 + GAP-R3 RESOLVED** (slot-2,
  2026-06-15). GAP-R3: the reused-`zlib`-stream offset panic
  (`zlib_mod::decompress_with_dec` indexed `&input[offset..]` by the
  cumulative `dec.total_in()`, overrunning the 2nd chunk's slice) fixed by
  capturing a per-call baseline and indexing by the DELTA; same fix applied
  to the deflate helpers `compress_all_with_enc` / `compress_sync_flush`. A
  companion BEAM-compat divergence was fixed alongside: `deflate(Z,_,sync)`
  was routed through the `Finish` path (closing the stream every sync); now
  routed to `compress_sync_flush` (`FlushCompress::Sync`) to keep the stream
  open per OTP. Differential proof (OTP 29.0.1 oracles, red-before-green):
  `reused_inflate_stream_matches_otp_no_offset_panic` +
  `reused_deflate_stream_matches_otp_no_offset_panic`. `rebar3 new` no longer
  panics in zlib and advances past the template-archive inflate; it now hits
  a NEW non-zlib blocker (`run queue drained while boot driver still alive`,
  exit 3 -- a boot-driver/scheduler liveness fault involving a Port,
  interp/sched tier) so it does not yet emit its 6 files. That residual
  blocker is to be FILED for the interp/sched owner.
- `rebar3 compile` (premade project) -- still **GAP-R2**:
  `{badfun,"<appdir>"}` from `rebar_compiler:analyze_all/2` ->
  `rebar_compiler_dag:populate_sources/5`'s `rebar_parallel:pool(fun
  erlang:apply/2, ...)` worker pool. SHARPENED (simple cross-process /
  external-fun shapes pass; needs the full pool shape). Compounded by
  DREAM's `erlang:raise/3` TRUNCATING the rethrown stack (origin frames
  lost). Sibling-owned (`dreamvm-interp` / `dreamvm-process`). FILED.

Use `REBAR_OFFLINE=1` to skip the inets/httpc dep-fetch cliff. Next:
file the boot-driver/scheduler liveness blocker surfaced by `rebar3 new`
(interp/sched tier), then GAP-R2.

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime. Static dependency analysis landed at
`docs/process/dialyzer-empirical-investigation.md`; the launcher +
sequence + readiness in `docs/design/dialyzer-typer-compat.md`.
Trigger: after dialyzer scoping pass lands.

State (empirical loop 2026-06-14, OTP 29.0.1): **dialyzer builds nothing
new but the READ path is a drop-in.** `dream dialyzer --plt <prebuilt>
<mod.beam>` boots OTP's `dialyzer.beam`, reads a C-BEAM-built classic
PLT, analyses, and emits warnings + exit codes byte-exact with C BEAM
under `--no_indentation` (clean -> exit 0 `done (passed successfully)`;
spec/typing discrepancy -> exit 2 with identical warning text). DT-1/2/3
are green. Three runtime-crate gaps found by pushing past DT-3 (all FILED
in the design doc; none is a `dreamvm-cli` gap -- the launcher is
faithful):

- **GAP-8 (closes DT-3a): `re:run/2,3` reject iolist subjects. --
  RESOLVED.** Crate `dreamvm-bif-erlang`, `src/re.rs`. The SUBJECT path
  (`term_to_bytes`) now delegates to the crate-canonical
  `stdlib::collect_iolist` (== `erlang:iolist_to_binary/1`), so a deep
  `iodata()` iolist (the kind `erl_pp:form` returns), a shallow iolist,
  and an improper-tail-binary iolist all flatten the way OTP's C BIF does
  (`erts_iolist_size` + `erts_iolist_to_buf`, `erl_bif_re.c:1691,1702`).
  Integers > 255 still `badarg` (matches OTP). High bytes are latin1, not
  UTF-8, without the `unicode` option; capture offsets stay byte-oriented
  (downstream `Subject::decode`). Differential unit tests vs OTP 29.0.1
  cover binary/string/shallow/deep/improper/latin1 subjects + the exact
  DT-3a `pp_spec` deep-iolist case (`run_dt3a_pp_spec_deep_iolist_subject_matches_otp`),
  failing-first proven. DT-3a is closed at the `re:run` level: dialyzer's
  `pp_spec` -> `re:run(<iolist>, ...)` now returns `{match,...}` instead
  of `badarg`, so the wrapped signature is produced and the
  default-indentation warning text matches. The PATTERN path is unchanged
  (a non-UTF-8 / iodata *pattern* is a separate, out-of-scope gap).
- **GAP-9 (blocked DT-4): `--build_plt --apps erts` aborts (Rust UB). --
  RESOLVED (slot-1, 2026-06-14) + RE-VERIFIED (slot-2, 2026-06-15). Crate:
  `dreamvm-sched` (the X-register rootset narrowing), NOT the collector or
  interp `Arc` accounting.** Re-verification: a real `dream dialyzer
  --build_plt --output_plt p.plt --apps erts` against the pinned OTP 29.0.1
  boots clean, reaches `Creating PLT ...`, runs `Reading files and computing
  callgraph... done in 62.84 secs` + `Removing edges... done` -- the boot
  UAF is gone. It now fails at the *next* blocker, GAP-11 (below), in the
  ETS->dict conversion, not in the boot. The
  flip-ON daemon aborted non-unwinding (`slice::from_raw_parts_mut requires
  the pointer to be aligned and non-null`, or nondeterministically a null
  deref in `boxed_mut`) early in the dialyzer PLT-build boot fan-out (before
  "Creating PLT", crashdump 0 processes). ASan (an earlier slot-1 pass)
  attributed it to a heap-use-after-free in the generational minor-GC scan.

  **FINAL ROOT CAUSE -- a missing root, not a missed forwarding.** Both
  prior hypotheses were wrong: it is NOT an interp/`dreamvm-bif-erlang`
  boxed-`Arc<Boxed::Fun>` over-release (slot-4 hypothesis), and NOT a
  collector forwarding miss in `drain_pending` / `pending_old_cons`
  (slot-1 ASan-attribution hypothesis). It is a **rootset-completeness bug
  in `dreamvm-sched`**: the C12 X-register narrowing dropped live registers.

  **How it was pinned (cheap, deterministic).** A new
  `DREAMVM_GC_LEAK_POISON`-gated, O(freed-ranges) tripwire in
  `dreamvm-gc::collector::evacuate_word` (`debug_dangle_tripwire`) fires the
  instant a cons classified "not from-space" addresses a slab a prior minor
  GC freed (recorded in the existing freed-range registry; under LEAK_POISON
  slabs are leaked, so the check is sound and the real UAF is masked, letting
  the diagnostic surface). It is O(freed-ranges) per old-cons classification,
  vs the prior `verify_region_has_no_young_pointers` which is O(region)/GC
  and too slow to reach the crash window. On the repro it fired during
  **`root-evacuation`** (a thread-local scan-context tag named the phase),
  and the already-wired C9 missed-root finder (`run_loop/mod.rs`) named the
  holder: **`x_regs[12..16]` held live cons values with `owner == the
  collecting process itself`, "omitted from the GC rootset."**

  **The mechanism.** Under the flip the slot-boundary GC narrowed the X
  rootset to `resume_live_x_extent(resume_op)` on a reduction-exhaustion
  yield (C12, design 9.10.1 / 9.11.15), on the premise that the resume op's
  arity/`live` operand bounds every live X register (OTP's
  `p->arity`-at-context-switch). The dialyzer boot fan-out disproved that for
  DREAM: live cons values sat in `x_regs[12..16]` above a resume-op bound
  below 12. Those young cells were never promoted, were bulk-reclaimed with
  the from-space, and the next slot's GC re-encountered the now-dangling X
  register and dereferenced a freed slab -> the SIGSEGV. The non-determinism
  (2/3 SIGSEGV, 1/3 dialyzer "internal error") is the classic UAF
  reused-memory window. (This also explains why `reclaim_dead`-stub bisection
  and `soak_closure_churn` both failed to discriminate it: neither perturbs
  the X-rootset extent.)

  **The fix.** Revert C12: under `unsafe-arena`, root the FULL allocated X
  register file (`effective_hint = None`), mirroring the C6 Y-stack decision
  exactly -- the exact live X extent at an arbitrary slot-boundary GC point
  is not reliably recoverable from the resume op in DREAM (the same
  conclusion C6 reached for the Y stack: a deep proc_lib/gen_server/supervisor
  chain leaves live values the watermark/op-operand does not describe).
  `crates/dreamvm-sched/src/run_loop/mod.rs`. Conservative-correct against a
  silent UAF; the narrowing was a perf lever (~19% sieve N=5000), reinstated
  only behind a sound, independently-verified live-X source. The collector's
  forwarding invariant was always sound -- it rewrites every root + interior
  it is handed; its missing precondition was rootset completeness, owned by
  the scheduler, now restored. The flip-OFF (`--no-default-features`,
  ADR-0008 oracle) path keeps the recorded-hint model, unchanged.

  **Proof.** With the fix, `dream dialyzer --build_plt --apps {kernel,erts}`
  no longer aborts in the boot: 10/10 no-poison runs reach "Creating PLT"
  with 0 panics (pre-fix: SIGSEGV every run). Under LEAK_POISON + the C9
  finder the tripwire stays silent (0 hits, was many). New regression test
  `old_boxed_interior_young_edge_is_rewritten_across_consecutive_minor_gcs`
  (`dreamvm-gc::collector`) pins the boxed-interior old->young edge across
  consecutive minor GCs (the inets/dialyzer shape), Miri-clean. `cargo test
  -p dreamvm-gc -p dreamvm-term` green in all three feature states; the
  differential oracle unaffected.
- **GAP-10 (blocks DT-4): `--build_plt <single.beam>` ->
  `exit(calling_self)`.** Crate `dreamvm-interp` (process registration):
  a `gen_server:call` target resolves to the caller's own pid
  (`gen.erl:231`) where OTP exits 0. A registered name resolving to self.
  (Not re-reached 2026-06-15: GAP-11 fires first on every codeserver path.)
- **GAP-11 / GAP-14 (RESOLVED 2026-06-15, slot-1; crate `dreamvm-interp`
  -- the native `ets:foldl/3` HO-BIF tail-call resume path). Was the
  DOMINANT dialyzer blocker; gated DT-4 build AND regressed DT-3 read.**
  `ets:foldl/3` corrupted a heap-record accumulator when the fold was
  reached via a TAIL call (`call_ext_only`) AND the callback body ran a
  deep cross-module call (`dict:store/3`) that forced a slot-boundary GC
  mid-fold. It blocked the PLT build AND the analysis read path because
  `dialyzer_codeserver:ets_dict_to_dict/1` (`dialyzer_codeserver.erl:
  121-122`) is exactly `ets:foldl(fun({K,V},D) -> dict:store(K,V,D) end,
  dict:new(), Table)`, sitting in its own function (so the `ets:foldl` is
  tail-called from `get_contracts`/`finalize_*`). On DREAM it raised
  `{badrecord, []}` / `{badrecord, 1}` / `{badrecord, ok}` in
  `dict:get_slot`/`fold_dict` -- a `--build_plt` run died at
  `dialyzer_codeserver.erl:122` with `{badrecord, ok}` right after
  "Removing edges... done".

  **ROOT CAUSE (the symptom the slot-2 entry + the GAP-14 brief described:
  a gen_server-reply-shaped / stray value landing where the accumulator
  should be).** The `call_ext_only` ETS HO-BIF dispatch arm hand-rolled
  the closure-entry frame handling instead of using the shared
  `ho_tail_apply_fun_call` helper (which the lists/maps tail arms use). It
  popped the `APPLY_FUN_RETURN_SENTINEL` that `setup_closure_entry` had
  JUST pushed and mistook it for the caller frame, setting `resume_ip =
  closure_entry_ip`. On fold completion the sentinel handler jumped back
  to the closure ENTRY (not the caller), re-running the closure head
  (`fun({K,V}, Acc)`) against the accumulator -- the head match then
  failed on the acc list (an `is_tuple`/`test_arity` miss -> `func_info`
  -> `function_clause`, or a `dict` internal `{badrecord, ...}`). The arm
  also never re-pushed the sentinel, leaving the closure return without a
  barrier. The cur_module commit (`78fac559`) was a partial fix that
  addressed only the cross-module `cur_module` restore, not this
  resume_ip/sentinel-frame defect. **FIX:** route the `call_ext_only` ETS
  arm through `self.ho_tail_apply_fun_call(cont)`, identical to the
  lists/maps tail arms -- it pops the sentinel, inspects the real caller
  frame below it to compute `resume_ip` (a real `return_ip`, or
  `APPLY_FUN_TAIL_RETURN`), and re-pushes the sentinel. The non-tail
  (`call_ext`) ETS arm was always correct (`resume_ip = outer_resume_ip`).
  Bisection (minimal differential): an `ets:foldl + dict:store` fold runs
  correctly INLINE (passes through the non-tail arm) but crashes when
  lifted into a separate tail-called function -- isolating the tail arm.
  `lists:foldl` (pure Erlang, no native continuation) and a direct fun
  call both work. Verified failing-first + differential vs OTP 29.0.1
  (`via_wrapper` fails pre-fix with `{badrecord, [{1,10}]}`, passes after,
  matching OTP byte-for-byte; `inline` control always passes).
  **Regression:** `dreamvm-interp/tests/ets_foldl_tail_call_resume.rs`
  (fixture `ets_foldl_tail_call_resume_test`), green flip-ON + flip-OFF.
  PLT-build status: a mini 2-module `--build_plt` now COMPLETES on DREAM
  and writes a structurally-valid classic PLT (`plt_info` reads it back,
  warnings byte-match OTP). DT-4 write path is unblocked; DT-3 read-path
  regression is resolved (the same `ets_dict_to_dict` conversion).
- **GAP-12 (RESOLVED 2026-06-15, slot-3; crate `dreamvm-interp`):
  `erlang:halt/0,1` does not terminate the calling process.** Code after
  `erlang:halt(N)` still executed; the OS exit code was correct but the
  synchronous "nothing runs after halt" contract was violated. Repro:
  `go(_) -> io:format("B~n"), erlang:halt(0), io:format("A~n").` -- DREAM
  printed B then A; OTP prints only B. This was *why* `dream dialyzer
  --version` / `--help` crashed with `{badmatch,ok}` at
  `dialyzer_cl_parse.erl:43`: the version/help clauses
  (`dialyzer_cl_parse.erl:265-273`) do `io:format(...), erlang:halt(0)`; on
  DREAM the halt returned `ok`, fell through, and the `{Command,Opts}=` match
  at line 43 failed on `ok`. ROOT CAUSE: `maybe_arm_halt_drain` (the flush=true
  integer-status path) armed the VM-wide drain (`ctx.halt_request`) but then
  returned `Some(Ok(ok))` to the caller, so the calling process kept executing
  to run-queue quiescence -- the `ok` was the dialyzer `{badmatch, ok}`. FIX:
  added `ProcessBifCtx::halt_caller` (per-caller fate, distinct from the VM-wide
  `halt_request` drain that `init:stop` also arms but which IS async). The
  flush=true halt path now sets `halt_caller = true`; the four runtime-BIF
  intercept sites (the two `finish_intercept_value_or_halt` calls + the two
  apply-path inline checks) read it after dispatch and finalize the slot as a
  normal process exit (`DispatchStep::Halt`) instead of returning `ok` and
  advancing past the call -- no bytecode after `halt` runs in the caller, while
  the drain STILL flushes other processes' io before the OS exit (existing drain
  tests stay green). Matches OTP `halt_2` -> `erts_halt` (never `BIF_RET`s to
  its caller; `erts/emulator/beam/bif.c`, `erts/emulator/beam/erl_process.c`).
  Failing-first proof: two real-fixture differential tests
  (`erlang_halt_terminates_caller_at_halt_site`,
  `erlang_halt_no_badmatch_ok_from_caller_continuation` in
  `dreamvm-sched/tests/halt_drain.rs`) FAIL with the fix reverted (the
  `error(after_halt_ran)`/`{badmatch, ok}` signatures) and PASS with it. Green
  both flip states. Verified end-to-end: `dream dialyzer --version` now prints
  `Dialyzer version v6.0` and exits 0 (no `{badmatch, ok}`).
- **GAP-13 (FIXED 2026-06-15, slot-4; crate `dreamvm-cli`):
  `erl_prim_loader:get_loader_config/0` -> `badarg` on a relative
  `-pa`/`-pz`.** A relative code-path dir (`-pa .`) made
  `code_server:absname/1` -> `erl_prim_loader:get_cwd/0` ->
  `get_loader_config/0` raise `badarg` (`erl_prim_loader.erl:223`,
  `persistent_term:get(erl_prim_loader)` on an unseeded key) -> boot
  drains (exit 3); an absolute `-pa` worked (it skips `absname`).
  ROOT CAUSE: the `{efile, undefined}` loader-config seed
  (`seed_prim_loader_config`) ran ONLY on the `--boot` path
  (`run_boot_script`); the lazy-load flow left the persistent_term unset.
  In C BEAM the emulator starts `erl_prim_loader` (efile mode) BEFORE
  `init`/`code_server`, so `get_loader_config/0` always answers regardless
  of boot mode. FIX: call `seed_prim_loader_config` unconditionally in
  `run_node` (right after `configure_code_path`), before any boot/start
  path runs, so every mode is seeded; the gated `--boot` call is removed.
  OTP ref: `erts/preloaded/src/erl_prim_loader.erl` (`start_efile/1` ->
  `set_loader_config({efile, undefined})`, `get_loader_config/0` =
  `persistent_term:get(?MODULE)`). Verified failing-first: pre-fix
  `dream erl -noshell -pa . -run relpa go x` drained (exit 3,
  `erl_prim_loader:get_cwd` undef); post-fix it prints
  `relpa_loaded_from_relative_pa` byte-identical to C BEAM (exit 0), and
  relative `-pz` + relative subdir `-pa` likewise. Regression test:
  `daemon_cmd::tests::seed_prim_loader_config_installs_efile_undefined`.

Next levers: ~~GAP-8~~ DONE; ~~GAP-9 (DT-4 boot UAF)~~ RESOLVED + verified;
~~GAP-11/GAP-14 (`ets:foldl/3` tail-call resume accumulator corruption;
gated DT-4 build AND regressed DT-3 read)~~ **RESOLVED 2026-06-15 (slot-1)
-- DT-4 `--build_plt --apps erts` now COMPLETES + writes a valid PLT**;
then GAP-10 (single-beam `calling_self`); ~~GAP-12 (`erlang:halt`
non-termination, blocked `--version`/`--help`)~~ RESOLVED 2026-06-15
(slot-3); ~~GAP-13 (relative `-pa`)~~ FIXED 2026-06-15 (slot-4); then DT-5
typer source mode. DT-6 full-PLT perf stays deferred.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM. Empirical investigation landed
(`docs/process/ct-run-empirical-investigation.md`, archaeology;
superseded by `docs/design/ct-run-compat.md`).

**DT-CT-1 launcher: RESOLVED.** `ct_run` is now a dedicated
`dreamvm-cli` launcher (`ct_run_erl_flags` + basename dispatch +
`Command::CtRun`). It assembles the NORMAL_MODE argv
`-sname ct -s ct_run script_start -s erlang halt <translated flags>`
with the full `ct_run.c:281-302` flag-rename pass (`-config` ->
`-ct_config`, `-decrypt_key`/`-decrypt_file` -> `-ct_*`, `-erl_args`
-> the `-ct_erl_args` marker, `-name`/`-sname` -> the node flag).
9 unit tests cover the assembler; both `ct_run` (symlink/basename)
and `dream ct_run` (subcommand) fire it. The launcher itself is
GREEN end-to-end up to the first runtime blocker below.

**Empirical run (2026-06-14, OTP 29.0.1).** A real
`trivial_SUITE.erl` (2 pass / 2 fail across a top-level + a
`groups/0` group; `init_per_suite`/`end_per_suite`) was compiled on
C BEAM and run both ways:
- **C BEAM oracle:** `ct:run_test/1` -> `{2,2,{0,0}}` (2 ok, 2
  failed), full timestamped logdir tree (index.html, all_runs.html,
  per-suite ctlog.html, ct_default.css + jquery assets, totals.info).
  Exit 0 (the programmatic API; the `ct_run` exit-code contract is
  `1` for failed cases via `halt(ExitStatus)`).
- **DREAM (2026-06-14 cont'd):** the launcher fires, flags reach
  `init:get_arguments/0`, `ct_run`/`common_test` modules auto-load,
  **distribution boots via DREAM's native dist** (B-DIST RESOLVED),
  `Common Test v1.31 starting` prints, the AC `unset_env` call returns
  (B-CT-AC RESOLVED, below), `io_lib:format("~4.10.0B",...)` returns
  `"2026"` (B-CT-IOLIB RESOLVED, below), and CT brings up its **whole
  framework server tree** -- `ct_util_server`, `ct_event`,
  `ct_config_server`, `ct_default_gl`, `ct_logs`, `test_server_io`,
  `cth_log_redirect`, the two `file_io_server` log fds.
- **DREAM (2026-06-15, slot-2 -- B-CT-GL + B-CT-TRAP RESOLVED + verified):**
  CT no longer deadlocks. It writes the **complete logdir tree matching
  C BEAM's structure** (`index.html`, `all_runs.html`, `ct_default.css` +
  jquery, the timestamped `ct_run.ct.<ts>/` dir with `totals.info` /
  `ctlog.html` / `index.html`, and the per-suite
  `trivial_SUITE.logs/run.<ts>/` with `init_per_suite.html`, `suite.log`,
  `suite.log.html`) -- so GAP-2 (filelib/HTML output) and GAP-3
  (group-leader io capture) are **effectively closed**. CT then reaches
  **actual testcase execution** (`test_server:run_test_case_apply/1`) and
  fails on the FIRST testcase apply with **`erlang:append_element/2`
  undefined** (B-CT-APPEND, RESOLVED below).
- **DREAM (2026-06-15, slot-3 -- B-CT-APPEND RESOLVED + verified; NEW gate
  B-CT-IOFMT):** With `erlang:append_element/2` landed (commit
  `feat(bif-erlang): erlang:append_element/2`), a real
  `dreamvm-cli ct_run -no_auto_compile -dir suites -suite trivial_SUITE
  -logdir <d>` (same 2-pass/2-fail suite, OTP 29.0.1) now boots dist,
  writes the full log tree, AND reaches `init_per_suite` execution
  (append_element is no longer the blocker). It then fails on the FIRST
  `ct_logs:init_tc/1 -> tc_io_format/3` `io:format(group_leader(), ...)`
  call with **`badarg`** -- the format string is the deep iolist
  `["$tc_html", Format0]` that DREAM's `io:format/3` cannot handle
  (B-CT-IOFMT, below). `init_per_suite` fails, all 4 cases **auto-skip**.
  suite.log records `=== TEST COMPLETE, 0 ok, 0 failed, 4 skipped of 4
  test cases`; suite.summary `{summary,{0,0,0,4,...}}`. **DREAM tally:
  `{0,0,0,4,...}`. C BEAM oracle (`ct:run_test/1`): `{2,2,{0,0}}`
  (re-verified live this session: `TEST COMPLETE, 2 ok, 2 failed of 4
  test cases`, full log tree).** CT does NOT yet complete the suite
  end-to-end matching the oracle; the SOLE remaining gate is B-CT-IOFMT
  (`dreamvm-bif-erlang`, sibling-owned). The launcher is GREEN.

### Gap roadmap surfaced by the CT run (precise repros)

- **B-DIST (RESOLVED 2026-06-14; crate: `dreamvm-cli` erl-mode dist-boot
  wiring).** `ct_run` (and any `-sname`/`-name` erl-mode tool) always
  boots distributed. The old `run_as_erl` path left `-sname`/`-name` in
  the OTP init args, so OTP's *stock* `net_kernel`/`erl_distribution`
  started as BEAM processes; `inet_tcp_dist:listen/2` ->
  `prim_inet:open/3`, which DREAM **stubs to `{error, eafnosupport}`** (a
  deliberate kernel-`on_load` stub: `dreamvm-bif-inet/src/dispatch.rs`,
  "DREAM creates sockets via native BIFs, not the port driver") -> first
  line `Protocol 'inet_tcp': register/listen error: eafnosupport` ->
  `net_kernel:init` exits -> `net_sup` `{'EXIT',nodistribution}` ->
  `kernel` app crashes in `ensure_all_started(kernel)`. CT never started.
  **Fix (the daemon-path mirror):** on the erl-mode `-sname`/`-name` path,
  `configure_init_args` now **withholds** `-name`/`-sname`/`-proto_dist`
  from the OTP init args whenever DREAM owns native dist
  (`config.node.is_some()`), so OTP's `erl_distribution:start_link/0`
  reads `init:get_argument(sname|name)` as absent and returns `ignore` --
  `net_sup`/`net_kernel` never start, the `prim_inet` stub is never
  reached. DREAM's native dist (the `SupervisedNetKernelHost`/`DreamNode`
  acceptor + EPMD the daemon uses) provides distribution instead. This is
  exactly what `daemon --name X` already did implicitly (the clap flag
  never reaches the BEAM init args). `run_node` additionally qualifies a
  bare short name (`-sname x` -> `x@<hostname>`) into the `name@host`
  `DreamNode` requires (via `local_hostname_for_node`, the
  `/proc/sys/kernel/hostname` / `gethostname(2)` value). OTP refs:
  `lib/kernel/src/erl_distribution.erl:37-38,110-132`. **Verified live:**
  `dream -sname dreamtest` -> qualifies `dreamtest@<host>`, registers with
  EPMD (`epmd -names` shows it), stays alive, no `eafnosupport`;
  `dream ct_run ...` -> `Common Test v1.31 starting`. Non-dist paths
  (`dream -eval`, `dream erlc`, no `-sname`) stay `nonode@nohost`
  unchanged; the `daemon --name dnode@host` path is unaffected (already
  `@`-qualified). 3 new unit tests (`configure_init_args_withholds_*` /
  `_keeps_sname_*`) cover the init-arg withholding. See
  `docs/crates/dreamvm-cli.md` **## erl-mode native distribution (B-DIST)**.
- **B-CT-AC (RESOLVED 2026-06-14 cont'd; crate: `dreamvm-sched`/interp
  application_controller).** The `application:unset_env(common_test,
  decrypt)` -> `gen_server:call(application_controller, {unset_env,...})`
  no longer times out: the live process snapshot from a current
  `dream ct_run` run shows `application_controller` up and idle
  (`status=Waiting mbox=0`) and CT progresses well past `script_start`
  into the framework-server startup (all of `ct_util_server`,
  `ct_event`, `ct_config_server`, `ct_logs`, `test_server_io` come up).
  No `unset_env`/`gen_server,call` timeout appears anywhere in the run.
  CT now blocks one step further downstream at **B-CT-GL**.
- **B-CT-IOLIB (RESOLVED 2026-06-14 cont'd; closed by `integer_to_list/2`,
  commit "fix(bif-erlang): integer_to_list/2 ...").** `ct_logs:
  log_timestamp/1` does `lists:flatten(io_lib:format("~4.10.0B",[2026]))`
  through OTP's `io_lib.beam` -> `io_lib_format.beam` (the
  `~N.P.PadB`-with-pad path). **Verified:** on DREAM via the OTP
  `io_lib.beam` chain, `io_lib:format("~4.10.0B",[2026])` -> `"2026"`
  and `io_lib:format("~4.10.0B",[59])` -> `"0059"` -- byte-identical to
  C BEAM. The `~B` radix/pad path bottoms out in `integer_to_list/2`,
  which now exists, so the prior `badarg` is gone. (Repro:
  `dream erl -noshell -pa <d> -run <mod> go` where `<mod>` flattens those
  two formats; both match the C BEAM oracle.)
- **B-CT-GL (RESOLVED 2026-06-14, verified 2026-06-15 slot-2; crate:
  `dreamvm-sched` boot_executor + `dreamvm-process` spawn-GL fallback /
  interp `user` registration).** Fix landed (`fix(sched): boot-MFA
  process group_leader = user io server`). Verified: CT no longer
  deadlocks on the io_request, the spawned runner tree's io reaches the
  captured log files (the per-suite/per-run HTML log tree is produced),
  and CT progresses all the way to testcase execution (now blocked on
  B-CT-APPEND, not GL). Original diagnosis below.
  The process that runs the boot MFA (`-s`/`-run`, and
  the `ct_run:script_start` chain underneath the launcher) had its
  `group_leader()` left as **self** instead of the registered `user`
  io server. Cascade: `ct_run:script_start1` (and every CT runner it
  spawns) inherits that self-GL, so its first `io:format`/`io:put_chars`
  posts an `{io_request, From, Ref, {put_chars,...}}` to the boot-MFA
  process -- which is parked in its own top-level `receive` (waiting for
  the test result), is NOT an io server, and never sends `{io_reply,...}`.
  The io caller goes `TrapWaiting` forever; with the whole CT tree
  eventually parked, the run queue drains and the boot executor reports
  `run queue drained while boot driver still alive`. **This is the same
  wedge previously filed as B-RUN-DRAIN; root cause is now identified as
  the GL misassignment, not a `-run` drain race.**
  **Root cause in code:** `dreamvm-process/src/table.rs:1947-1956`
  inherits the parent's GL but falls back to **the parent's own pid**
  (`or_else(|| Some(p_pid.clone()))`) when the parent has no GL; and the
  boot driver process spawned in
  `dreamvm-sched/src/controllers/boot_executor.rs:277` (via
  `scheduler.spawn(... SpawnOpts::default())`) has **no GL at all**,
  so it self-reports and seeds the whole tree with a self-GL.
  **Fix direction (sibling-owned):** after kernel boot registers `user`
  (`dreamvm_user_io` -> `register(user, ...)`), set the boot-MFA /
  boot-driver process's `group_leader` to `whereis(user)` -- exactly as
  OTP's `init` runs `-s`/`-run` MFAs in a process whose GL is the `user`
  server. **OTP-verified oracle:** under C BEAM
  `erl -noshell -pa <d> -run <mod> go` with
  `go() -> GL = group_leader(), io:format("~p~n",[{GL,
  process_info(GL,[registered_name]), whereis(user)}])` prints
  `{<0.70.0>, [{registered_name,user}], <0.70.0>}` -- the boot-MFA GL
  IS the `user` process. DREAM prints `PARENT_GL=<36.0> self=<36.0>`
  (GL == self). **Repro:** any `dream erl -noshell -pa <d> -run <mod> go`
  where the MFA `spawn`s a child that calls `io:format` -- the child's
  io deadlocks (its GL is the non-io-server boot process). A trivial
  `gltest:go/0` reproduces it without any of CT.
- **B-CT-TRAP (RESOLVED; crate: `dreamvm-interp`).** A top-level
  tail-call trapping BIF with no return frame (a spawned `fun` whose
  body ends in `io:format(...)`) previously raised
  `UnsupportedInstruction { name: "trap_from_top_level_tail_call" }`
  -> scheduler `PANIC`. Reducing the real shapes against the dispatcher
  found TWO cases. (1) **Spawned fun (empty stack):** `spawn(Fun)`
  decomposes the closure into a `SpawnIntent::Mfa`
  (`dreamvm-bif-erlang::bif_spawn_opt_2`), so the child runs the
  closure's generated function as an ordinary MFA with an empty call
  stack -- already covered by the entry-MFA `trap_terminating_top_level`
  fix (`top_level_trapping_tail_call.rs`). Now pinned for the `spawn`
  path by `spawned_fun_trapping_tail_call.rs::go/1` (drives the spawned
  CHILD to a `normal` exit). (2) **HO-BIF callback (reachable
  divergence):** a trapping BIF inside an `ets:foldl/3` / `lists:*` HO
  callback runs on a fresh slot with the fold/map continuation in
  `Process.pending_apply_fun` and an empty call stack; the pre-fix
  `None`/sentinel terminal arms `Halt`ed after the FIRST trapping
  element -- `ets:foldl/3` over 3 rows returned `1` where C BEAM returns
  `3`. Fix: route every empty-stack / sentinel-on-stack terminal through
  `return_terminal` (resume the HO continuation when
  `pending_apply_fun` is non-empty, else `Halt`); make
  `trap_terminating_top_level` arm `resume_via_sentinel_return` (not
  `terminate_on_resume`) when a continuation is pending; symmetric
  `trap_terminating_sentinel` for the sentinel-on-stack edge.
  Differential (`= 3` vs C BEAM) + failing-first verified by
  `crates/dreamvm/tests/spawned_fun_trapping_tail_call.rs`. The CT
  runner path (testcase bodies tail-calling into io) no longer panics on
  this shape; B-CT-GL (boot-MFA group leader) remains the dominant CT
  blocker. Source: `crates/dreamvm-interp/src/lib.rs` `return_terminal`
  / `trap_terminating_top_level` / `trap_terminating_sentinel` and the
  `op_return` / `tail_return_step` / `op_call_ext` / `op_call_ext_only`
  terminal arms.
- **B-CT-APPEND (RESOLVED 2026-06-15, slot-2; verified slot-3; crate:
  `dreamvm-bif-erlang`).** `erlang:append_element/2` was undefined on
  DREAM. `test_server:run_test_case_apply/1` (`test_server.erl:413`)
  builds every testcase apply-tuple with `erlang:append_element(Args,
  Extra)`. Fixed (commit `feat(bif-erlang): erlang:append_element/2`;
  `dreamvm-bif-erlang/src/stdlib.rs`, == `insert_element(tuple_size(T)+1,
  T, E)`; OTP `bif.c append_element_2`). **Verified:**
  `erlang:append_element({a,b}, c)` -> `{a,b,c}` on DREAM (matches OTP);
  CT now passes the append_element apply-tuple build and reaches
  `init_per_suite` execution -- the blocker moved one step downstream to
  B-CT-IOFMT.
- **B-CT-IOFMT (RESOLVED 2026-06-15, slot-1; crate:
  `dreamvm-bif-erlang`).** `io:format/{2,3}` + `io:fwrite/{2,3}` to an
  io-server (pid) device now forward the OTP function-form io_request
  `{put_chars, unicode, io_lib, format|fwrite, [Format, Args]}` with
  `Format`/`Args` UNEVALUATED (`io_format.rs::format_to_io_pid`), routed
  from `format_and_write`'s `IoServer` arm and the explicit-pid arms of
  `bif_io_format_3`/`bif_io_fwrite_3`. Local rendering is kept ONLY for
  the `Stdout`/`Stderr`/`PrimFileFd` fast paths. The deep-iolist Format
  (`["$tc_html", Fmt0]`) no longer badargs BIF-side -- it reaches the io
  server intact. OTP refs verified against source: `lib/stdlib/src/io.erl`
  io_request clauses `{format,F,A} -> bc_req(Pid,
  {put_chars,unicode,io_lib,format,[F,A]},false)` (io.erl:1752-1753),
  `{fwrite,F,A}` (io.erl:1754-1755), `bc_req/3` returns the request
  unchanged for a modern io_server (io.erl:1734-1738);
  `lib/common_test/src/test_server_gl.erl:307` matches the 5-tuple and
  strips `["$tc_html",Format0]`. Failing-first proven (reverting the
  routing fails the function-form + deep-iolist + gl_routing tests).
  Coverage: `io_format.rs` `pid_device_routing_tests`
  (`io_format_3_to_pid_device_sends_function_form_unevaluated`,
  `io_format_3_to_pid_device_deep_iolist_format_does_not_badarg`,
  `io_fwrite_3_to_pid_device_sends_fwrite_function_form`) + updated
  `gl_routing_tests`. The original analysis follows.
  `io:format/3` to an
  io-server (group-leader pid) device diverges from OTP: DREAM **renders
  the format string locally** (`io_format.rs::format_and_write` ->
  `format_to_string`) for ALL devices and sends the **rendered** 3-tuple
  io_request `{put_chars, unicode, Binary}`. OTP's `io:format(Pid, Fmt,
  Args)` does NOT render client-side: it sends the **function-form**
  io_request `{put_chars, unicode, io_lib, format, [Fmt, Args]}`
  (io.erl:794 `o_request` -> io.erl io_request clause
  `{format,F,A} -> bc_req(Pid,{put_chars,unicode,io_lib,format,[F,A]},
  false)`), forwarding `Fmt`/`Args` **unevaluated** so the io server runs
  `io_lib:format` itself.
  **Why CT needs it:** `ct_logs:tc_io_format/3` (`ct_logs.erl:1280-1283`)
  does `io:format(group_leader(), ["$tc_html", Format0], Args)` -- the
  format string is a **deep iolist** prefixed with the magic `"$tc_html"`.
  The GL is `test_server_gl`, whose `io_req/3`
  (`test_server_gl.erl:307-313`) pattern-matches the function-form request
  `{put_chars,Enc,Mod,Func,[Format,Args]}`, strips `["$tc_html",Format0]
  -> Format0`, then applies `Mod:Func(Format0, Args)`. DREAM never sends
  that shape AND, worse, `format_string` raises `badarg` on the deep
  iolist `["$tc_html",Format0]` (walks it expecting integer codepoints,
  hits the `"$tc_html"` sub-list, returns `None`) BEFORE any send. So
  `ct_logs:init_tc/1` raises `badarg`, `init_per_suite` fails, and all 4
  testcases auto-skip. **DREAM tally `{0,0,0,4,...}` vs C BEAM
  `{2,2,{0,0}}`.**
  **Repro (no CT needed):** on DREAM `io:format(user, ["$tc_html",
  "x ~p~n"], [world])` -> `badarg`; also `io:format(user, ["plain ",
  "~p~n"], [42])` -> `badarg` (DREAM rejects ANY deep iolist format
  string sent to a pid device). On C BEAM these go to a *plain* `user`
  device and also error (because `user`/`io_lib:format` reject deep iolist
  formats), but CT works because the device is `test_server_gl` which
  pattern-matches the function-form request and handles `"$tc_html"`
  specially -- it never calls `io_lib:format` on the wrapped iolist. A
  flat format string (`io:format(user, "flat ~p~n", [7])`) works on
  DREAM.
  **Fix (sibling-owned, `dreamvm-bif-erlang`):** for an `IoServer` (pid)
  device, do NOT render locally; send the function-form io_request
  `{put_chars, unicode, io_lib, format, [Format, Args]}` with `Format`/
  `Args` forwarded unevaluated as terms (let the io server format). Keep
  local rendering only for the `Stdout`/`Stderr`/`PrimFileFd` fast paths
  (which do not run an io server). This restores OTP's protocol shape and
  lets custom io servers (test_server_gl, and any user io server doing
  `Mod:Func` dispatch) work. OTP refs: `lib/stdlib/src/io.erl:163-172`
  (`o_request` builds `{format,Format,Args}`), io.erl `io_request`
  `{format,...}` -> `{put_chars,unicode,io_lib,format,[F,A]}`;
  `lib/common_test/src/test_server_gl.erl:307-313`;
  `lib/common_test/src/ct_logs.erl:1280-1283`. This is the only thing
  between DREAM's `ct_run` and the `{2,2,{0,0}}` tally.
  (Secondary, downstream of the abort: after the auto-skip the run still
  writes index/all_runs/totals but the `-s erlang halt` terminator does
  not stop the boot driver -- the run ends with `apply
  dreamvm_boot_driver:run/1 exceeded slot budget`, a known halt-path
  issue, and `test_server_ctrl` logs an `exception error: shutdown`
  CRASH REPORT as the runner tears down. Both are downstream of the
  B-CT-IOFMT abort, not separate CT gaps.)
- **B-EVAL-SCAN (MINOR; crate: `dreamvm-cli`/interp `-eval`).** A
  `-eval` string containing single-quoted atoms + nested parens
  (`ct:run_test([{dir,"suites"},...]), init:stop().`) failed in
  DREAM's boot-driver `erl_eval:eval_str/1` with
  `{illegal, string}` from `erl_scan` -- the eval-string scanner
  mishandled the expression C BEAM's `-eval` accepts verbatim.
  Worked around by using a compiled driver module + `-run`. Worth a
  targeted differential on `-eval` scanning of quoted-atom/string-mixed
  expressions.

The previously-named blocker (Chain A `file_server_2` for the full
ct_log path) is downstream of CT actually running -- the log/HTML output
(DT-CT-3, GAP-2) is unreachable until CT runs cases. `file_server_2` and
the per-log `file_io_server` fds are already up (observed in the current
run as live host pids), so the log-write substrate is **verified ready**
(2026-06-15 slot-2: the full per-suite/per-run HTML log tree is produced
by a real DREAM `ct_run`). B-CT-GL and B-CT-TRAP are RESOLVED.

**Gap roadmap (current, ordered):**
1. **B-CT-IOFMT** -- RESOLVED 2026-06-15 (slot-1). `io:format/{2,3}` +
   `io:fwrite/{2,3}` to an io-server (pid) device now send OTP's
   function-form io_request `{put_chars, unicode, io_lib, format|fwrite,
   [Fmt, Args]}` (formatting deferred to the io server) instead of
   rendering locally. The deep-iolist `["$tc_html", Fmt0]` Format reaches
   the server unevaluated (no BIF-side badarg). `dreamvm-bif-erlang`. The
   CT-side end-to-end re-verification of the `{2,2,{0,0}}` tally is owned
   by the CT lane (this fix removes the BIF-protocol blocker; CT run is
   not reachable from this crate's worktree).
2. **B-CT-APPEND** -- RESOLVED + verified (`erlang:append_element/2`;
   CT now reaches `init_per_suite` execution). `dreamvm-bif-erlang`.
3. **B-CT-GL** -- RESOLVED + verified (boot-MFA GL is `user`; CT no
   longer deadlocks, the log tree is produced). `dreamvm-sched`/`-process`.
4. **B-CT-TRAP** -- RESOLVED (top-level / HO-callback tail-call BIF traps
   park+resume instead of panicking). `dreamvm-interp`. NOTE: a *distinct*
   `ets:foldl/3` accumulator-corruption bug for a **deep pure-Erlang**
   callback body (`dict:store/3`) is still open -- see §9 GAP-11; not yet
   hit on the CT path (CT stops at B-CT-IOFMT first), but it is the
   dialyzer dominant blocker.
5. With B-CT-IOFMT closed, **DT-CT-2** (the MVP differential) should run:
   a prebuilt `trivial_SUITE` (2 pass / 2 fail across a top-level case +
   a `groups/0` group, `init_per_suite`/`end_per_suite`) must produce
   `{2,2,{0,0}}` + the timestamped logdir tree, matching the captured
   **C BEAM oracle** (`ct:run_test/1` -> `{2,2,{0,0}}`, verified live
   2026-06-15: `TEST COMPLETE, 2 ok, 2 failed of 4 test cases`). Then
   **DT-CT-3** (log/HTML sanity) is largely already met -- the tree is
   produced; remaining is the per-case pass/fail HTML once cases run.

Trigger: B-DIST + B-CT-AC + B-CT-IOLIB + B-CT-TRAP + B-CT-GL + B-CT-APPEND
are all RESOLVED. The sole remaining gating fix is **B-CT-IOFMT**
(`io:format/3` function-form io_request to pid devices, `dreamvm-bif-erlang`).
DT-CT-2 runs as soon as it lands. (Note for the `ct_run` *CLI* exit-code
differential: the
OTP install in this headless env boots an interactive eshell on the
`ct_run` CLI path and exits 0 without running cases unless driven via
`ct:run_test/1`; the reliable oracle is the programmatic `{2,2,{0,0}}`.
GAP-12 `erlang:halt` non-termination (now RESOLVED, slot-3) also affected
the `-s erlang halt` CLI terminator -- see §9.)

## 11. Stress / soak
Run a representative Phoenix app for N hours under sustained mixed
load. Watch for memory leaks, FD leaks, process-table growth,
atom-table growth, signal-queue growth. Three gate durations (S1 1h,
S2 8h, S3 24h) and measurement metrics defined in
`docs/process/stress-soak-plan.md`.
Trigger: as v0.6 approaches readiness (S1 before each readiness-walk).

### VM-core soak empirical loop (2026-06-14, flip-ON default build)
The full-Phoenix-cluster soak above is the readiness gate; this is its
fast VM-core companion. `scripts/soak.sh` drives sustained, varied churn
through the headless `dream run` path against committed `.beam` fixtures
(`soak_spawn_churn`, `soak_mailbox`, `soak_ets_churn`, `soak_gc_churn`,
`soak_closure_churn`), diffing each workload's deterministic return value
against the mise-pinned OTP 29.0.1 and sampling peak RSS for leak signal.
Runs in minutes; no cluster needed. `SCALE=quick|full`.

**Result: CLEAN. Zero correctness defects, zero leaks, zero new aborts.**
Every workload's output matched OTP byte-for-byte (GC count delta is the
only VM-internal field, excluded from the diff). All RSS bounded; the
spawn leak ladder per-proc marginal is flat-to-decreasing. Evidence
(`SCALE=full`, this build):

- **Spawn churn** `soak_spawn_churn:run(200,500)` -- 100k short-lived
  `spawn_monitor` children. `{ok,100000,0}` == OTP: every DOWN delivered
  (no lost/dup DOWN), process count returns to baseline (0 drift, no
  zombie leak). Pushed to **2,000,000** children (`run(2000,1000)`):
  `{ok,2000000,0}`, rc=0, peak RSS 627MB (drains per batch, bounded).
- **Mailbox flood** `soak_mailbox:run(50,5000)` -- 250k msgs many-to-one.
  `{ok,250000,true}` == OTP: no message loss + per-sender FIFO held.
- **ETS churn** `soak_ets_churn:run(200,1000)` -- 600k ops over
  set/ordered_set/bag. `{ok,20200100000,{0,0,0,true}}` == OTP: round-trip
  integrity, all tables empty after (no leaked tuples), ordered ascending.
- **GC churn** `soak_gc_churn:run(300,4000)` -- build+discard large
  list/map/binary each round. Checksum `7352544000` == OTP across 12
  collections: data integrity across GC; no C15-class arena corruption.
- **Closure-env churn** `soak_closure_churn:run(500,500)` -- 250k
  env-capturing closures stored in cons cells + invoked across a spawn
  boundary (the GAP-9 `Boxed::Fun` term shape). `{ok,12653750000}` == OTP
  on 8/8 repeated heavy runs. Pure closure churn does NOT independently
  trip GAP-9 (GAP-9 needs the dialyzer-PLT-build boot fan-out specifically).
- **Ring** `ring:run(1000,5000000)` -- 5M token hops through 1000 procs.
  `5000` == OTP, rc=0, peak RSS 20.5MB: no loss, no scheduler wedge.

**GAP-9 corroborated (runtime-crate defect, NOT fixed here -- sibling lane
owns interp/bif).** The documented deterministic repro `dream dialyzer
--build_plt --apps erts` against the pinned OTP root aborts in the boot
fan-out (right after "kernel IO tree registered", before the PLT build).
Independently reproduced on this build: 2/3 runs **SIGSEGV (exit 139, core
dump)**, 1/3 exit 3 (dialyzer "internal error", no crash). The
non-determinism is exactly the UAF reused-memory window GAP-9 diagnoses
(the corruption sometimes lands on a deref = segfault, sometimes is benign
enough that dialyzer reports an internal error). See the GAP-9 entry above
for the full root-cause (boxed-`Arc<Boxed::Fun>` over-release in
interp/bif). Verdict: the runtime is stable under sustained spawn /
message / ETS / GC / closure churn; the sole abort surfaced is the
already-tracked GAP-9, no new stability or correctness defect.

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

---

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
