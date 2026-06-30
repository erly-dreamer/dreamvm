# Decoupled delivery -- the steal re-enabler (R6 part 1)

- **Lever**: decouple message *delivery* from scheduler *placement* (ADR 0022),
  so cross-table process migration is per-sender-FIFO-safe by construction and
  steal-on-idle can be turned back ON.
- **Branch**: `perf/decoupled-delivery` (open; ADR 0022 ACCEPTED 2026-06-30)
- **Status**: BUILD STARTED. Sub-chunk 1 (the `Inbox` outer/inner split, the
  FIFO-sensitive core / plan Q1) is implemented + proven in ISOLATION on the
  branch -- NOT yet wired into the send path. ADR 0022 *Accepted*; full plan in
  `docs/design/decoupled-delivery-plan.md` (~3-6 days, ~800-1200 lines net,
  ~70% confidence). The placement-only bridge (`steal_enabled` default OFF)
  already landed and holds correctness in the interim.

## Current state -- why stealing is OFF (the flat-+S serialization root)

R1-R6 + the migration series M1-M5 all LANDED (`dreamvm-sched.md:275-575`): the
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
   - **Part B (the FIFO-critical reroute) NEXT.** Reroute the cross-scheduler send
     arm (`table.rs:2119`, `drain.rs:944-1112`): resolve the receiver's producer
     via the directory + stage DIRECTLY into it + poke via the existing
     `wake_home`; delete the FIFO-sensitive Send/signal arms from the
     per-scheduler-inbox drain. This changes LIVE N>1 delivery; its correctness is
     a multi-daemon TIMING property (per-sender FIFO across migration), so it is
     gated on the mnesia contended-txn reproducer (S=2,4) + the acceptance suite +
     criterion -- a unit test cannot catch a cross-scheduler FIFO race.
4. **(M, mostly deletion)** strip the second delivery path (forward-on-miss
   `drain.rs:819-849`, `pending_migration_arrivals`, override-publish-for-delivery).
5. **(S)** two semantic touches: `Demonitor` -> queued `Signal::Demonitor`;
   `Monitor`-on-dead-target -> directory-absence liveness oracle.
6. **(M)** loom DoD: extend harness #1 to model outer->inner `ingest` vs
   concurrent enqueue + the save_ptr/signal-fold invariant; harness #6 simplifies.
7. **(S)** flip + measure: re-enable `steal_enabled` on the daemon compute path;
   criterion A/B.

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
