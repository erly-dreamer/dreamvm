# Decoupled delivery -- the steal re-enabler (R6 part 1)

- **Lever**: decouple message *delivery* from scheduler *placement* (ADR 0022),
  so cross-table process migration is per-sender-FIFO-safe by construction and
  steal-on-idle can be turned back ON.
- **Branch**: `perf/decoupled-delivery` (open; ADR 0022 ACCEPTED 2026-06-30)

## STATUS (2026-07-01): RESOLVED -- steal-on-idle is now the DEFAULT

Both steal-on wedges were fixed (lost receive-after timer + migrated-away delivery
loss -- migration-completeness bugs, NOT the ADR-0022 delivery reorder), validated
green at every testable layer (mnesia 48/48 at S=2 AND S=4, workspace 632/0, REAL
multi-node serving/LiveView acceptance), and `steal_enabled` is flipped default ON.
The v0.6 placement-only bridge is retired. Details below.

**MEASURED WIN (2026-07-01) -- the lever DELIVERS the parallel-scaling it exists
for.** Compute-bound parallel workload (16 independent CPU-bound worker process
trees, no sockets, spawned on the acceptor's scheduler; best-of-3 wall time, release
build, 32-core host):

  +S | steal OFF (v0.6 bridge) | steal ON (default)
  ---+-------------------------+-------------------
  1  | 12283 ms                | 12373 ms
  2  | 12287 ms  (FLAT)        |  6713 ms  (1.84x)
  4  | (flat, workers pinned)  |  5360 ms  (2.31x)
  8  |                         |  7583 ms  (steal-churn regresses past +S4)

Steal OFF is FLAT (+S2 == +S1: all 16 workers stay on the spawner's scheduler, N-1
idle -- the exact defect the lever targets). Steal ON scales to ~2.3x at +S4. This
is the R6 headline: the flat-+S curve for compute-bound parallel work is closed.
(The +S8-regresses-vs-+S4 caveat noted here -- and originally blamed on "steal/
migration churn" -- was NOT churn. **FIXED 2026-07-02 (#31):** `perf` pinned it to
a shared-`Arc<VmRegistries>` refcount RMW on the per-local-call trace gate, fixed by
reading the counter through a borrow; scaling is now monotonic through +S16. See
`../investigate-later.md` "Scheduler: compute-parallel scaling regressed" and
`dreamvm/examples/parscale.rs`. The serving daemon is unaffected: connection
handlers are socket-pinned and do not migrate.)

## ROOT CAUSE CORRECTION (2026-07-01) -- the dominant wedge was a LOST TIMER, not a reorder

A per-scheduler wedge probe (staged-len watchdog + parked-mailbox dump +
save_ptr / force-wake discriminators, all reverted after use) plus VM
introspection (`process_info` `current_stacktrace` on the stuck workers)
DEFINITIVELY re-root-caused the steal-on mnesia contended-txn wedge. It is NOT
the message-delivery reorder ADR 0022 assumed. Every wedged worker was parked in
`timer:sleep/1` inside `mnesia_tm:restart/9` (the transaction retry backoff), with
its restart-protocol messages (`{restarted,Tid}` / `{tid_released,Tid}`) correctly
queued behind a sleep that NEVER RETURNED. The probe ruled out, in order: delivery
loss (staged == ingested, DROP=0), un-ingested staging (total_staged == 0 at
wedge), and wakeup gaps (force-waking every scannable-Waiting proc did not clear
it). The stall was the `receive ... after T` timer.

**Mechanism**: a `receive...after T` arms a timer whose live entry lives in the
OWNING scheduler's per-table `TimerWheel`; the process holds only the ref + resume
IP. `pack_for_migration` moved the `Process` but left the wheel entry stranded on
the origin -- it fired there with the process gone (a silent no-op in
`expire_timers`) and NEVER fired on the destination. Any process stolen while
parked in a timed receive hung forever. This is the SAME class as the timer bug but
was invisible to the delivery-reorder framing.

**Fix (LANDED, commit "fix(sched): migrate the receive-after timer with the
process")**: carry the deadline on the `Process` (`receive_timeout_deadline`);
`pack_for_migration` cancels the stale origin wheel entry, `install_migrated`
re-arms it on the destination wheel. Regression test
`receive_after_timer_migrates_with_the_process` (fails without the fix). This took
the steal-on S=2 gate from ~50% wedge to ~90% pass.

**Residual (2026-07-01, FIXED) -- a migration DELIVERY LOSS, not a save_ptr
desync.** The rare (~10%) steal-on straggler was root-caused with a ZERO-I/O
in-memory `save_ptr`-transition ring + a producer-staged peek (an `eprintln` trace
perturbed timing and hid the Heisenbug; `process_info` hid it too -- the ring did
not). The stranded worker (in `receive_release_tid_acc`) had ONLY `{restarted}` in
its deque with `save_ptr` CORRECTLY advanced past it, AND an EMPTY producer -- the
`mnesia_locker` `{tid_released}` reply it was waiting for was NEVER DELIVERED. So the
earlier "save_ptr desync" hypothesis was WRONG (the `save_ptr=1` was correct
behaviour); it is a genuine message loss.

Cause: `home_is_local` (and `try_route_cross_sched`) resolve residency via the
STATIC `home_of` resolver (`pid.id() % N`), which does NOT track migration. A pid
whose pure home is THIS scheduler but has been stolen away is reported self-owned, so
the send takes the local direct-push, which MISSES the now-absent process and
silently DROPS the message. (The earlier `R6DROP` probe read 0 because it ran on the
TIMER wedge, before that fix -- those workers were in `timer:sleep`, not this loss.)

Fix (LANDED, commit "reroute a send to a migrated-away pure-home-local pid"): in
`deliver_to_local_pid_routed`, when the target is absent here but the authoritative
`InboxDirectory` still holds it, stage into its migration-stable producer + Wake its
real home instead of dropping. Directory-absent = genuinely dead -> the direct push
misses -> `None`, the OTP dead-pid no-op (preserved). N=1 byte-identical. FIFO-safe.
Regression test `migrated_away_pure_home_here_reroutes_via_directory_not_drop`.

**With BOTH fixes (receive-after-timer migration + this delivery-loss reroute) the
mnesia contended-txn reproducer passes 48/48 with `steal_enabled` ON at S=2 AND
S=4** (was ~50% wedge before the timer fix, ~10% before this). The B.2/B.3 "single
delivery path" framing turned out NOT to be what these wedges needed -- both were
migration-completeness bugs (per-scheduler state -- a timer, a residency resolution
-- not travelling correctly with a stolen process), which the ADR-0022 delivery-
reorder analysis had misdiagnosed. (The B.2 producer/directory infra is NOT wasted --
the directory is now LOAD-BEARING as the authoritative live-residency map the
delivery-loss reroute consults.)

**Steal-on validation done in-sandbox (2026-07-01), all GREEN with `steal_enabled`
flipped ON**: (1) mnesia contended-txn 48/48 at S=2 AND S=4; (2) the FULL
`cargo test --workspace` = 632 test-blocks ok / 0 FAILED -- including the
`dreamvm-node-substrate` conformance battery + all `dreamvm escript` differential
integration tests, the surface that historically caught cross-scheduler regressions.
BUT that is NOT sufficient to flip the default: the K-A N=CPU-flip Presence regression
(a cross-scheduler monitor-DOWN drop) was INVISIBLE to the workspace tests and caught
ONLY by the acceptance suite's Phoenix Presence test. That suite SELF-SKIPS green ONLY
when unprovisioned (missing release binary / ebins / epmd) -- it is NOT unrunnable
in-sandbox. Provisioned correctly (`DREAM_CLI_BIN` -> the built daemon, `mise` OTP +
epmd, `MIX_ENV=prod mix compile` ebins), the REAL serving-path acceptance RUNS here.

**(3) REAL serving-path acceptance, GREEN with `steal_enabled` ON (2026-07-01)** --
provisioned + actually executed (durations prove it, not self-skip): `cluster` 11/11
in 76.2s (a 3-node TLS-dist cluster: formation, TLS handshake, kill -9 nodedown,
plaintext-prober pang), `liveview_wire` 1/1 8.4s, `liveview_deep_wire` 9/9 75.6s (the
deep Phoenix LiveView wire surface), `channels` 1/1 8.2s. This is the EXACT serving /
Presence / LiveView path the N=CPU-flip regression hid in, now green under steal-on.

**DECISION (2026-07-01): `steal_enabled` FLIPPED default ON.** The correctness is
proven across every testable layer -- compute (mnesia 48/48 at S=2 AND S=4), the full
workspace (632/0), AND the real multi-node serving/LiveView acceptance (all green with
steal ON). The two migration-completeness fixes (lost receive-after timer + migrated-
away delivery loss) are general, so they cover the serving path's migratable processes
(socket-holding handlers stay pinned and do not migrate). The N=CPU-flip lesson
("default-flips need the acceptance suite on a clean env") is HONOURED, not bypassed --
the suite was run, provisioned, on the real serving path, and passed. Steal-on-idle
migration is now the default, closing the flat-+S curve for compute-bound parallel
workloads (the R6 headline lever).

- **Status**: BUILD UNDERWAY. Sub-chunks 1 (Inbox split, loom-proven), 2
  (`InboxDirectory`), 3-part-A (directory population), **3-part-B.1 (consumer
  `ingest`)**, and **3-part-B.2 (the full FIFO-critical reroute: delivery family
  -> producer via the single seam + `Wake` hint + `Signal::Demonitor` +
  `io_reply`-at-ingest + Monitor dead-target oracle + the directory install/
  back-fill + the synchronous `(home, producer)` directory)** all LANDED. **N=1 is
  green (full workspace + the mnesia contended-txn differential vs OTP 29.0.1,
  40/40).** BUT the real B.2 gate -- flipping `steal_enabled` ON and running the
  reproducer UNDER migration -- FAILED (26-39/40, occasional 0/40): residual
  migration-delivery reorder races remain. `steal_enabled` stays default OFF (the
  bridge holds; no regression). **NEXT: B.3 -- unify local delivery through the
  producer at N>1** (kill the dual-path reorder), then re-run the steal-on gate.
  See "Part B.2 -- the steal-on gate FAILED (residual races)" below. ADR 0022
  *Accepted*; plan in `docs/design/decoupled-delivery-plan.md`. This is a focused
  multi-daemon lane (the races only surface under live migration on a quiet host).

## Current state -- why stealing is OFF (the flat-+S serialization root)

R1-R6 + the migration series M1-M5 all LANDED (see `dreamvm-sched.md`,
"Multiple schedulers and migration"): the
parallel machinery works and is loom+stress proven. **But steal is forced OFF**
(`dreamvm-sched/src/lib.rs:722,812`; daemon re-asserts `steal_on=false`,
`daemon_cmd.rs:6987`). Reason: the per-scheduler MPSC inbox is the *delivery*
point (`drain.rs:929`), so when a receiver migrates V->T mid-protocol, a sender
resolving the OLD home enqueues into V (forward-on-miss, drains LATE) while one
resolving the NEW home enqueues into T (drains EARLY) -- two delivery paths at
different slot boundaries **reorder the receiver's inbound stream**, breaking
per-sender FIFO. The `schedwake` investigation (2026-06-29) root-caused this as
the mnesia contended-txn wedge at N>=2.

**The serialization root**: BEAM `spawn` is local (child runs on the spawning
scheduler), so every connection handler is born on the acceptor's scheduler;
then steal-on-idle (pull) is OFF (this defect) and spawn-placement (push, M6) is
OFF (the same forward-on-miss FIFO race). So N-1 schedulers idle while one runs
the whole pipeline -> throughput flat across +S.

## Hypothesis

Replace the per-scheduler-inbox-as-delivery-point with a **per-process MPSC
`Inbox` producer** (one ordered queue, one consumer, stable across migration --
ADR 0022 decisions 1-4): migration becomes FIFO-safe by construction, so
`steal_enabled` flips back ON and idle siblings pull runnable compute children
off a busy scheduler. **Expected gain: closes the flat curve for compute-bound /
independent-process-tree parallel workloads.** Does NOT by itself fix serving
(handlers hold sockets -> pinned; see [[scheduler-socket-pin]]) -- but it is the
prerequisite enabler for it.

## Sub-chunks (ordered, from the plan)

1. **(M) DONE (in isolation) 2026-06-30.** `Inbox` outer/inner split
   (`dreamvm-process/src/inbox.rs`): `InboxProducer` = thread-safe
   `Arc<Mutex<Vec<InboxEntry>>>` outer producer (the sanctioned first cut,
   mirroring `cross_sched::Channel`) + `Inbox::producer()` (a migration-stable
   cloneable handle) + `Inbox::ingest()` folding outer->inner via the existing
   `push_message`/`push_signal`, so the arrival-order/save_ptr/high-prio-kill
   fold is reused UNCHANGED. Behaviour-preserving by construction (ingest =
   deferred batch push at the tail; never disturbs `save_ptr`). The FIFO-sensitive
   core (plan Q1) -- the plan's riskiest unknown (Q6) is now de-risked in
   isolation: 6 tests prove the arrival-order fold, the in-place signal->message
   fold landing at the signal's arrival slot post-ingest, high-prio-kill routing,
   the m_buf `save_ptr` invariant, and 4-thread concurrent `Send`+`Sync`
   delivery. NOT yet wired into the send path (sub-chunks 3-4). Full crate +
   benches + clippy green. **Q6 is now LOOM-PROVEN, not just isolation-tested**:
   loom harness #1 (`dreamvm-resources/tests/loom_decoupled_inbox.rs`, the
   pre-existing risk-retirement prototype `decoupled_inbox.rs`) passes all 3
   scenarios green under exhaustive interleaving -- concurrent-enqueue FIFO +
   save_ptr selective receive, the in-place fold's arrival position, and kill
   preemption. The real `Inbox::ingest` was refined to the prototype's single-lock
   take-then-route shape, so the shipped impl matches the loom-proven model.
2. **(S) DONE 2026-06-30.** Sharded `pid -> Arc<InboxProducer>` directory
   (`dreamvm-process/src/inbox_directory.rs`, `InboxDirectory`), a deliberate
   mirror of `MigrationOverride` (`cross_sched.rs:686`): 16-way `RwLock<HashMap>`
   shards, `is_empty()` atomic fast-path guard, `pid.id()%SHARDS` indexing,
   exit-scrub lifecycle. Value is `Arc<InboxProducer>`; published at spawn (any
   live process can receive cross-scheduler), N=1-byte-identical (population
   gated on N>1 by the sub-chunk-3 wiring -> at +S1 `is_empty()` stays true, `get`
   short-circuits with no lock). Standalone-tested (6 tests). NOT yet wired into
   spawn/exit/send -- that lands WITH the sub-chunk-3 reroute so writes + reads
   arrive together (no dead writes).
3. **Part A (directory population) DONE 2026-06-30; Part B (send reroute) NEXT.**
   - **Part A (write-only, safe in isolation -- nothing reads the directory yet,
     so zero delivery/FIFO impact).** `ProcessTable` holds an
     `Option<Arc<InboxDirectory>>` (`install_inbox_directory`, mirroring
     `install_cross_sched_outbox`; `None` at +S1) and maintains it across the
     lifecycle: `spawn_impl` + `install_migrated` publish the resident process's
     `inbox.producer()` (idempotent re-set on migration); `exit_process` +
     `remove_process_halted` scrub it in the SAME path that removes the `Process`
     (the temporary monitor/observer remove+reinsert dances are deliberately NOT
     hooked, so the directory tracks exactly the live set). N=1 byte-identical
     (every set/remove is a `None`-guarded no-op). 2 tests: the directory's handle
     IS the resident process's own producer (`Arc::ptr_eq`) + staging through it
     reaches the live inbox after `ingest`; the +S1 no-directory path is a no-op.
     Full crate 175/0 + clippy green.
   - **Part B split into B.1 (consumer ingest) + B.2 (the reroute), after the
     send path was fully mapped 2026-07-01.** Mapping the path surfaced three
     design points the "one hard commit" framing under-specified; see the
     "Part B design (resolved 2026-07-01)" section below. B.1 is landed; B.2 is
     the FIFO-critical, multi-daemon-gated change.
   - **Part B.1 (consumer-side ingest) DONE 2026-07-01.** Nothing consumed the
     staged buffer yet -- `Inbox::ingest` had NO production call site, so a staged
     entry was invisible. Wired it at the top of `drain_signals` (dreamvm-interp),
     the universal pre-observation hook every receive scan (`op_loop_rec`) and
     every reduction-boundary drain funnels through: one ingest there folds
     cross-scheduler arrivals (messages AND signals -- the `Inbox` is unified) in
     true arrival order before the process observes either. + an `InboxProducer`
     `staged_len` `AtomicUsize` guard (maintained under the lock, read lock-free)
     so a nothing-staged ingest is one relaxed atomic load, not a lock (the ADR's
     "empty ingest is the only N=1 cost, must not regress" guard, mirroring
     `InboxDirectory::len`). N=1 byte-identical; proven by an interp test staging a
     `Link` through the producer and asserting the receive-after drain ingests +
     applies it. dreamvm-process 175/0, dreamvm-interp 425/0.
   - **Part B.2 (the FIFO-critical reroute) LANDED 2026-07-01 -- but NOT yet
     sufficient to flip steal on.** The whole delivery family
     (Send/Exit/Link/Unlink/UnlinkAck/Monitor/Demonitor/MonitorDown/GroupLeader)
     now routes through the receiver's producer via the single
     `try_route_cross_sched` seam + a payload-free `Wake(pid)` hint; the
     `Signal::Demonitor` variant, the `ProcessTable::ingest` consumer (with the
     io_reply intercept moved to ingest-time), the Monitor dead-target directory-
     absence oracle, and the `wire_scheduler_refs` directory install + back-fill
     all landed. `InboxDirectory` stores `pid -> (home, producer)` published
     synchronously at spawn/migration, and the `Wake` posts to that home (closes
     the spawn-window wake-drop race). **N=1 byte-identical: full workspace green +
     the mnesia contended-txn differential vs OTP 29.0.1 passes 40/40 with steal
     OFF.** See "Part B.2 -- the steal-on gate FAILED (residual races)" below for
     why steal stays OFF.
4. **(M, mostly deletion)** strip the second delivery path (forward-on-miss
   `drain.rs:819-849`, `pending_migration_arrivals`, override-publish-for-delivery).
5. **(S)** two semantic touches: `Demonitor` -> queued `Signal::Demonitor`;
   `Monitor`-on-dead-target -> directory-absence liveness oracle.
6. **(M)** loom DoD: extend harness #1 to model outer->inner `ingest` vs
   concurrent enqueue + the save_ptr/signal-fold invariant; harness #6 simplifies.
7. **(S)** flip + measure: re-enable `steal_enabled` on the daemon compute path;
   criterion A/B.

## Part B design (resolved 2026-07-01)

Mapping the live send path (`table.rs` `deliver_to_local_pid_routed` /
`send_with_token`, `drain.rs` `apply_local_cross_sched_signal`) resolved the
shape of the reroute. Four load-bearing decisions:

### 1. Delivery vs wakeup are two mechanisms, not one

The per-scheduler MPSC inbox does two jobs today, welded together: it carries
the message/signal PAYLOAD (ordering) AND it is how a parked target becomes
runnable (the drain does `push_signal` + `pending_wakeups.push(pid)`). ADR 0022
splits them:

- **Delivery (ordered, migration-stable):** stage the message/signal DIRECTLY
  into the receiver's `Arc<InboxProducer>` via the directory. One ordered queue,
  one consumer -> per-sender FIFO by construction, regardless of migration.
- **Wakeup (unordered hint):** the sender still cannot reach the target's
  `pending_wakeups` (it is the owning scheduler's `&mut` state). So the
  per-scheduler inbox SURVIVES, carrying only a lightweight `Wake(pid)` hint (ADR
  0022 decision 5: "the inbox survives as a wakeup transport"). The owning
  scheduler drains a `Wake(pid)`, and for a resident target does `ingest()` +
  `pending_wakeups.push(pid)`. A `Wake` hint is **order-independent** -- it says
  only "this pid may have new inbox entries," which is idempotent -- so it is
  FIFO-safe even when it races migration or arrives stale, UNLIKE today's
  message-carrying forward-on-miss. A lost/late `Wake` is a liveness bug (the
  target wakes late), recovered by the next reduction-boundary ingest and by
  `install_migrated` ingesting on arrival; it can never reorder messages.

This is why the reroute is FIFO-safe where the current transport is not: the
only thing that can now race migration is a wakeup HINT, and hint order does not
matter.

### 2. The DELIVERY family reroutes; the COORDINATION family stays

`CrossSchedSignal` mixes two kinds. Only the first reroutes through the producer:

- **Delivery (-> producer):** `Send` (`stage_message`) and the per-process
  signal deliveries `Link`/`Unlink`/`UnlinkAck`/`Monitor`/`Demonitor`/
  `MonitorDown`/`Exit`/`GroupLeader` (`stage_signal`). These all reduce to "push
  into the target process's `Inbox`" today, so they are exactly what the producer
  is for. Message-vs-signal arrival order is why they must all move TOGETHER (a
  same-sender `P ! msg` then `exit(P, R)` must not split across two transports).
- **Coordination (stays on the per-scheduler inbox):** `IntrospectRequest`/
  `IntrospectReply` (process_info -- needs the owning scheduler to read/park
  against the live `Process`), `CheckProcessCode`, and `MigrateRequest`/`Migrate`
  (the placement protocol itself). These act on the scheduler/table, not a
  process inbox, and are not ordered against a process's message stream, so they
  keep their current path unchanged.

### 3. Owning-scheduler-only logic moves to the consumer side

Three things the drain does today run on the OWNING scheduler because pushes used
to happen there. Two can be pre-computed by the sender; one must move to ingest:

- **Exit reason `Term -> ExitReason`** (`term_to_exit_reason_sched`): pure ->
  the sender converts before `stage_signal(Signal::Exit{..})`.
- **Dead-target detection** (`Monitor` on an absent pid -> immediate `noproc`
  DOWN): becomes the **directory-absence liveness oracle** (folds in sub-chunk
  5). `directory.get(target) == None` means the target is dead ANYWHERE in the
  cluster of schedulers (the directory holds every live process), so the sender
  detects it directly and routes the `noproc` DOWN to the watcher -- strictly
  simpler than today's "route to the target's home and have it detect absence."
- **The `io_reply` intercept** (`send_with_token`, `table.rs:3306`): CANNOT be
  sender-side -- it touches the target's `proc.io_reply_waiters` AND table state
  (`self.demonitor`, `self.pending_dist_demonitors`). It moves to **ingest time
  on the owning scheduler**: when the owning scheduler ingests a staged
  `{io_reply, Ref, Reply}` message, it runs the intercept against the resident
  proc + table. This is its natural home -- it is a receiver-side concern that
  only ran at send-time because sends used to be applied by the owning
  scheduler's drain. Same-scheduler (resident-target) sends keep the direct
  `send_with_token` push with the inline intercept UNCHANGED (the N=1 path); only
  the cross-scheduler stage defers the intercept to ingest.

### 4. Consumer ingest choke point (LANDED, B.1)

`drain_signals` is the single pre-observation hook. Ingest there folds staged
messages+signals before every receive scan and every reduction-boundary signal
drain. Done in B.1.

### B.2 sub-steps (each validated as far as it allows; the reroute itself needs
the multi-daemon gate)

- **B.2a** Introduce the `Wake(pid)` `CrossSchedSignal` variant + its drain arm
  (`ingest` resident target + `pending_wakeups`); forward-on-miss for a `Wake`
  becomes a trivial re-poke (order-free). Unit-testable.
- **B.2b** Reroute `Send` in `deliver_to_local_pid_routed`: cross-scheduler ->
  `directory.get(target)?.stage_message` + `Wake(pid)` hint + `wake_home`.
  Directory-absence = dead -> drop (OTP dead-pid no-op).
- **B.2c** Move the `io_reply` intercept to ingest time on the owning scheduler.
- **B.2d** Reroute the signal-delivery family (Link..GroupLeader) through
  `stage_signal`, with the sender-side Exit-reason conversion + the Monitor
  dead-target directory oracle.
- **B.2e** MULTI-DAEMON GATE: mnesia contended-txn reproducer un-ignored, green
  at S=2 AND S=4; acceptance suite; criterion A/B (N=1 send-path no-regress).

## Part B.2 -- the steal-on gate FAILED (residual races, 2026-07-01)

B.2a-d landed and the N=1 gate is green. Flipping `steal_enabled` default ON
(sub-chunk 7) and running the contended reproducer under migration is the real
B.2e gate -- and it FAILED: `workers_done` came back 26-39/40 (should be 40),
with an occasional TOTAL wedge (0/40). So the reroute is correct N=1 but does NOT
yet make steal-on-idle migration safe. `steal_enabled` was reverted to default
OFF (the v0.6 bridge holds; no regression). Findings from the debugging pass
(instrumented probes on the live `dreamvm escript` reproducer at `+S2`):

- **Spawn-window Wake-drop (FIXED).** A `Wake` posted to the pure `home_of` of a
  just-spawned child (whose residency override lags to `drain_spawn_intents`)
  lands on the wrong scheduler, is dropped, and strands the parked child. Fixed by
  publishing `pid -> (home, producer)` in the directory synchronously at spawn and
  posting the `Wake` to that home. Confirmed via a "Wake non-resident" probe:
  eliminated the spawn-window drops -- but the reproducer STILL wedges.

- **Dual-delivery-path reorder (ROOT of the residual wedge -- my reroute violates
  the ADR's core invariant).** ADR 0022's guarantee is ONE ordered queue, ONE
  consumer. My B.2 implementation kept TWO paths: a SAME-scheduler send direct-
  pushes into the inbox deque (`send_with_token` / local `push_signal`), a CROSS-
  scheduler send stages into the producer (folded later at `ingest`). When a sender
  MIGRATES onto the target's scheduler mid-stream, its newer delivery takes the
  direct-push path while its OWN earlier delivery still sits un-ingested in the
  producer -- the next `ingest` folds the earlier one BEHIND the newer, reordering
  that sender's stream and corrupting the `mnesia_locker`/`mnesia_tm` handshake
  (hence the total wedge). Two partial mitigations were tried on the branch and
  REVERTED (unproven on a hot path): (a) ingest-before-local-push in
  `deliver_to_local_pid_routed`, then (b) the same folded into `send_with_token`
  itself (with a `deliver_or_intercept` extraction to break the ingest recursion).
  Neither closed the wedge (still 27-40/40), because the SIGNAL path has the exact
  same dual-path hazard (gen_server:call's monitor/DOWN + the reply) and there are
  many local `push_signal` sites -- so patching per-site is fragile.

- **The real fix is the ADR-0022 "single delivery point" in full -- B.3.** At N>1
  route EVERY delivery, message AND signal, same-scheduler too, through the
  receiver's producer, so there is exactly ONE ordered queue with one visibility
  point (`ingest`) and NO direct-push path to race. Concretely: when a directory
  is installed, `deliver_to_local_pid_routed` and the local signal-delivery sites
  stage into the producer + wake (local wake is a `pending_wakeups` push, not a
  cross-sched `Wake`) instead of direct-pushing; the resident target ingests at its
  next `drain_signals` / when scheduled. Design points to settle: (1) SELF-send +
  synchronous internal patterns need the message visible at the next receive --
  `drain_signals` already ingests before every scan, so a self-send stages then is
  seen at the receive (verify no code reads the mailbox between a local send and
  the receive without an intervening ingest); (2) the io_reply intercept already
  moved to ingest-time, so a local io_reply staging is fine; (3) N=1 stays direct-
  push (no directory) -- byte-identical; (4) the same-scheduler local-wake must
  flip `Waiting -> Runnable` (it already does via `pending_wakeups` +
  `drain_table_signal_wakeups`). This is a substantial, hot-path rework with broad
  blast radius -- a dedicated multi-daemon debugging session (each fix re-runs the
  reproducer at S=2 AND S=4 on a quiet host), NOT a tail-of-session patch.

This is a focused multi-daemon debugging lane: the residual races only surface
under live migration on a quiet host. The parked partial-fix ideas (ingest-before-
local-push, folded into `send_with_token`) are recorded here, not in code -- the
full single-delivery-point rework supersedes them.

**INSTRUMENTED FINDINGS (2026-07-01) -- message LOSS is ruled out; it is a REORDER
or a MIGRATION-STATE bug, NOT delivery loss.** Four experiments, all reverted (the
branch stays at the clean B.2 state):

1. **Message dual-path ingest-before-push** at `deliver_to_local_pid_routed`, then
   folded inside `send_with_token` itself (with a `deliver_or_intercept` extraction
   to break the ingest recursion). Neither moved the wedge (still 27-40/40).
2. **Signal ingest-before-push** at the exit / monitor-DOWN local-delivery sites
   (`exit_process`, the cascades a completing transaction worker triggers). No
   effect (26-35/40).
3. **DBG_WAKE probe** (non-resident Wake on the drain arm): fired 0-2x/run,
   UNCORRELATED with the 8-14 wedged transactions; one run wedged 0/40 with ZERO
   non-resident Wakes.
4. **DBG_MSGCOUNT** -- global cross-scheduler `staged` vs `ingested` message
   counters. DEFINITIVE: `staged == ingested` in EVERY run (517=517, 571=571,
   675=675). **Every cross-scheduler message that is staged IS ingested -- there
   is no message loss / stranding.**

So the delivery MECHANISM is sound (no loss, no stuck producers). The wedge is
therefore one of: (a) a message REORDER that the ingest-before-push did not catch
(a path not covered, or an ordering mnesia relies on that is NOT plain per-sender
FIFO); (b) a SIGNAL reorder in a path other than exit/DOWN (Link/Unlink/Monitor);
or MOST LIKELY (c) a **migration STATE-corruption bug** -- something in the M1-M5
pack/install handoff (Task registers / call stack / IP / fcalls / Process flags)
that corrupts a transaction mid-flight, exposed only now that steal-on actually
migrates. (c) is newly plausible because delivery loss -- the thing ADR 0022's
2026-06-29 root-cause named -- is now RULED OUT, yet the wedge persists.

5. **Crash-vs-hang discriminator** (steal on, `RUST_LOG=error`): ZERO stderr, no
   crash/panic/exception -- the wedged workers HANG SILENTLY. That RULES OUT
   migration STATE-corruption (hypothesis (c) -- it would crash a process), and
   with loss already out (DBG_MSGCOUNT + DBG_DROP=0), the wedge is a **REORDER**: a
   delivered message lands out of order so a transaction's selective receive never
   matches and it parks forever.

**CONCLUSION -- it is a REORDER, and the FULL single-delivery-point is the
by-construction fix.** No loss, no crash, silent hang = protocol confusion from a
reorder. My partial fixes did not close it because they covered only SOME paths
(messages via `send_with_token`, exit/DOWN signals) -- the reorder lives in a path
still on the direct-push (most likely the Link/Unlink/Monitor local signal
deliveries in the bif surface, which mnesia's gen_server:call + monitor path
exercises). This CONFIRMS the ADR-0022 point-4 direction: route EVERY delivery
(every message AND every signal, same-scheduler included) through the ONE producer
queue, and reorder is impossible by construction. Partial coverage is NOT enough --
a single un-migrated direct-push path reintroduces the race.

**Update: even Link/Unlink/Exit local signal-ingest does NOT fix it.** A 6th
experiment added ingest-before-push at the bif Link/Unlink/Exit local signal sites
(the untested gen_server-adjacent paths) -- still 29-37/40. So ingest-before-push
at EVERY message path (send_with_token, deliver_to_local_pid_routed) AND the
exit/DOWN + Link/Unlink/Exit signal paths fails to close the wedge. That
CONTRADICTS the simple "local push jumps a producer entry" model -- if that were
the whole story, folding the producer before every local push would fix it. So the
mechanism is subtler. Two live possibilities the next session MUST instrument to
tell apart (do NOT patch blind further):
  - **A reorder in a path still not covered** -- the Monitor local establishment
    (does it push `Signal::Monitor` to the callee's inbox, or insert `monitors_in`
    directly? if the latter it is off the ordered queue entirely), or the
    cross-scheduler producer's OWN ordering under concurrent stagers, or a
    message-vs-signal fold order at `ingest`.
  - **An ingested-but-not-re-woken message** -- `staged == ingested` proves a
    message LEAVES the producer, but NOT that the parked receiver is scheduled to
    scan it. An `ingest` on a path that does not pair a `pending_wakeups` push (or
    a `Waiting` process not flipped `Runnable`) would leave the message sitting in
    the deque unread -> silent hang, indistinguishable from a reorder at the
    workers_done level. `DBG_WAKE` (non-resident) was 0-2/run, but that only counts
    ONE wakeup-loss mode.
  The definitive instrument: a PER-SENDER SEQNO on the reproducer's messages (or an
  in-VM per-pair assert) settles reorder directly; a "parked process with a
  non-empty deque" probe at wedge time settles the wakeup mode. Build ONE of those
  FIRST -- six blind ingest-patches have now failed, so stop guessing.

**Prior next-session plan (still the likely fix once the mechanism is confirmed):**
implement B.3 as the COMPLETE single-path, not per-site patches: at N>1 (directory
installed) `send_with_token`
AND every local `push_signal` site (link/unlink/monitor/exit BIFs + the
`exit_process` cascades) stage-then-synchronously-ingest through the producer (the
resident owning scheduler ingests in-line; the io_reply intercept already lives at
`ProcessTable::ingest`). The local signal sites hold a `&mut Process` borrow, so
each restructures to `table.ingest(target)` before the `get_mut`. Validate: the
mnesia contended-txn reproducer 40/40 at S=2 AND S=4 (on a quiet host, reap
`dreamvm`/`epmd` first, flip `steal_enabled: true` in the two ctors) + the full
acceptance suite + criterion (N=1 no-regress). A per-sender-seqno assert can pin
the exact leaking path first if a fast confirmation is wanted, but the complete
single-path is the fix regardless of which path leaks.

## Attribution target

App-latency rig at +S{1,4,32}, throughput-scaling curve. **Primary signal: a
COMPUTE-bound parallel workload (independent process trees, no sockets)** --
flat-to-now becomes core-scaling. Correctness: mnesia contended-txn reproducer
un-ignored, green at S=2 AND S=4. Guards: N=1 delivery throughput (the new
`ingest()` of an empty Vec is the only N=1 cost -- must not regress),
cross-scheduler ping-pong latency (expect neutral-to-faster, one fewer hop).

## Risks

- **Riskiest unknown (plan Q6)**: `ingest()` preserving the in-place
  signal->message arrival fold + `save_ptr` selective-receive invariants under
  concurrent enqueue -- the reason harness #1 must model it first. If it slips,
  the lane slips to early-v0.7; the bridge holds correctness either way.
- Hot send-path per-message cost (criterion A/B; same CAS class, one fewer hop).
- The Demonitor / Monitor-dead-target conversions touch DOWN ordering (small).

## Dependencies / sequencing

**The enabler -- goes first.** Re-enables stealing (compute scaling) and removes
the FIFO race that also blocks spawn-placement. [[scheduler-socket-pin]] builds
directly on it (once migration is FIFO-safe, the only remaining barrier to
redistributing connection handlers is the socket pin).

## Safe/unsafe

No new `unsafe`. The first-cut outer producer is `Arc<Mutex<Vec>>` (same class
as the existing `Channel`/`MigrationOverride`). A later lock-free MPSC swap
behind the same boundary is loom-gated but still needs no DREAM-side `unsafe`
(crossbeam-grade deps own it). **No ADR 0009 trigger.**
