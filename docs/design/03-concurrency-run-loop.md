# Concurrency: the unified single-scheduler run loop (K1)

How DREAM runs real workloads -- HTTP/WS connections, cross-node
distribution, the pg host, and timers -- on a single scheduler thread
without wedging. This is the K1 design unit: the BIF trap-and-resume
convention, the combined node drive loop, and the reduction-accounting
model that paces them. It is the architectural keystone for the v0.5
Phoenix-LiveView-clustered acceptance: without it the VM wedges on the
first Thousand-Island acceptor.

The model follows OTP's: a budget of reductions per scheduler slice, a
trap/yield convention for work that cannot complete in one slice, and a
scheduler that reschedules a process when its dependency is ready. DREAM
does not replicate C BEAM's exact continuation machinery or reduction
counts -- the *model* is what holds.

## The problem K1 solves

At v0.4 a blocking I/O BIF (`gen_tcp:accept/recv/send`, `ssl:*`) ran
`tokio::runtime::Handle::block_on(...)` on the single scheduler thread.
With one scheduler that freezes the **whole VM** for the duration of the
I/O: every other process -- other connections, dist traffic, timers --
stalls. Thousand-Island (Phoenix's acceptor pool) spawns ~100 acceptor
processes each looping `gen_tcp:accept` at `infinity`; the first one
scheduled would `block_on` forever and the node would never serve a
second connection. And the v0.4 daemon loop polled distribution on a
50ms tick and **never called `scheduler.run_one()`**, so BEAM execution
and I/O were never interleaved.

## BIF trap-and-resume convention

A blocking I/O BIF does not block the scheduler thread. It **traps**:
parks its caller and registers the async operation, then the scheduler
drives the operation and resumes the caller with the result. The pieces:

1. **The trap registry** (`dreamvm_resources::async_bif`, layer 5). A
   process-global registry of in-flight traps keyed by pid, plus two
   thread-locals: a trap-intent flag and the current-process pid. It is
   the sibling of `socket_delivery` (A7) and lives at layer 5 for the
   identical reason -- the producer (a BIF crate, layer 6/7) and the
   consumer (the scheduler, layer 7) both reach down to it, neither up to
   the other. It stays sans-IO: it holds a `std::sync::mpsc::Receiver`
   and the thread-locals; the tokio task that drives the future lives in
   the BIF crate.

2. **The BIF side** (`dreamvm_bif_inet::trap_io`, shared with
   `dreamvm-bif-ssl`). Instead of `block_on`, the BIF:
   - recovers its caller pid from `async_bif::current_pid` (the scheduler
     publishes it around each slot);
   - spawns a tokio task that drives the I/O future to a result `Term`
     (`{ok, _}` / `{error, _}`) and pushes it on a channel;
   - arms the trap (`async_bif::arm`) under the caller pid;
   - raises the trap-intent flag (`async_bif::set_pending_trap`);
   - returns a placeholder term.

   The pure BIF dispatch surface is `fn(&[Term]) -> Result<Term,
   Exception>`; it has no third "I trapped" channel, so the flag is the
   carrier rather than churning every BIF signature. A BIF that must
   *raise* does so synchronously (returns `Err`, never traps); a trapped
   BIF always resolves to a `Term`, so resume is a single `X[0]` write
   with no exception-injection path.

3. **The interpreter side** (`dreamvm-interp`). After every synchronous
   `BifTable::dispatch`, the dispatch loop checks
   `async_bif::take_pending_trap()`. If set, it discards the placeholder
   and returns `Err(InterpError::Trapped { resume_ip })`, where
   `resume_ip` is the instruction *after* the call -- the same offset a
   synchronous BIF would advance to. Wired at the `CallExt`,
   `CallExtOnly`, `Apply`, and `ApplyLast` BIF-dispatch sites. (A trap
   from a top-level bare tail call -- a process whose entire body is
   `gen_tcp:accept(L)` with no caller frame -- is not on any real path
   and fails fast rather than fabricating a continuation.)

4. **The scheduler side** (`dreamvm-sched`). `run_one`'s match on the
   dispatch outcome gains a `Trapped` arm: park the process in a
   **distinct `ProcessStatus::TrapWaiting` state** (NOT `Waiting`) with
   its IP set to `resume_ip`. The distinct state is load-bearing:
   trap-park and receive-park have OPPOSITE wakeup semantics. A
   receive-parked (`Waiting`) process re-checks its mailbox at `LoopRec`
   on resume, so it correctly wakes on ANY message/signal/monitor-DOWN. A
   trap-parked process must NOT: its IP is already advanced past the BIF
   call and `X[0]` holds a placeholder, so waking it on a message would
   resume it with the placeholder `trap` atom instead of the real
   `{ok, _}` -- a silent corruption (an ordinary Phoenix.PubSub broadcast
   or `gen_server` cast arriving for a connection handler blocked in
   `gen_tcp:recv` would make recv "return" the wrong value with no crash
   to flag it). Every Waiting -> Runnable wake path gates on
   `== Waiting`, so `TrapWaiting` is skipped structurally; the arriving
   message/signal/DOWN is still **delivered to the mailbox** (the process
   sees it at its next `receive` after resume), only the premature wake
   is suppressed. The SOLE exit from trap-park is `resume_completed_traps`,
   which (each slot, before dequeueing) first **reaps** traps whose owner
   is no longer `TrapWaiting` (it exited via any path -- signal kill,
   table exit, node sweep -- so a driver task that never completes does
   not leave a phantom pending trap), then drains `async_bif::drain()`:
   for every trap whose driver task finished AND whose owner is still
   `TrapWaiting`, it writes the result into `X[0]` and transitions it
   Runnable (the A4 contract). An abnormal kill still terminates a
   trap-parked process (the kill path sets `Exiting` unconditionally; the
   dispatch's reduction-boundary signal drain fires the kill at resume
   before the placeholder `X[0]` matters), and exit cleanup cancels the
   trap.

This is DREAM's analogue of OTP's `ERTS_BIF_YIELD` / trap convention
(`erts/emulator/beam/bif.h`): a BIF that cannot finish in one slice sets
up a continuation and yields; the scheduler reschedules it when the work
is ready, with the result in its argument registers.

### Resource-table consequence

The blocking BIFs' resource tables (`gen_tcp` listener/socket,
`ssl` listener/socket) moved from thread-local to process-global
(`OnceLock<Mutex<HashMap>>`). The trap driver task runs on a tokio
*worker* thread, not the scheduler thread, and must register the
freshly-accepted socket + build the `{ok, Socket}` result term itself
(the scheduler resumes with a ready `Term` and has no inet-specific
knowledge). The crate scope docs anticipated this exact migration ("if
v0.5 introduces multi-threaded scheduling, this table must become an
`Arc<Mutex<...>>`"); a single scheduler thread plus tokio workers is that
condition.

## The combined node drive loop

The daemon (`dreamvm-cli::daemon_cmd::run_until_signal`) is now the
event-driven node loop, not a polled tick. Each iteration:

1. **Reductions.** Drive `scheduler.run_one()` for a bounded batch of
   slots (BEAM processes make progress). `run_one` drains completed
   traps (K1), socket deliveries (A7), and fires timers (A4) at the top
   of every slot, so async-IO completions are picked up here. The batch
   is bounded so the I/O leg and shutdown check stay responsive under a
   busy BEAM workload. A `NodeTerminated` outcome (a permanent/transient
   app master died, B1b) breaks the loop -> orderly node shutdown.
2. **Distribution I/O.** Accept pending inbound peers + poll every peer
   once, routing dist traffic into the `ProcessTable`. Transport errors
   are logged, not fatal.
3. **Wait without busy-spin.** When BEAM still has runnable work (the
   batch did not drain) **or** a trap is in flight
   (`scheduler.has_pending_traps()`), the loop yields ~1ms so trap and
   socket-reader completions interleave with reductions at low latency.
   When the node is genuinely idle -- all processes parked, no traps
   pending -- it blocks on the dist-poll tick (or the shutdown signal),
   which is a real wait on the next event, not a spin.

The socket reader tasks (A7) and trap driver tasks (K1) run on the tokio
reactor; the ~1ms active yield and the idle tick both give the reactor
time to drive them, and the next `run_one` batch drains their results.

This loop is deliberately localized to the daemon. C8/C9/#53 are queued
daemon-loop siblings; this is the deep version they build on. The
`dreamvm-node` accept/poll surface is consumed unchanged (no edits to
`node.rs`), so the ERLY-4 pg-re-emit work touching `dreamvm-node` does
not collide here.

## Reduction-accounting model (K3)

The pacing that makes preemption fair:

- **Per-instruction cost.** Each IR instruction decrements `fcalls` by
  `P::CostModel::cost(op)` (uniform 1 under `LatencyPolicy`). When
  `fcalls` reaches zero at the reduction boundary the process yields
  (`InterpError::Yielded`) and the scheduler re-enqueues it `Runnable` at
  its priority tail, so a tight loop cannot starve other runnable
  processes. `fcalls` is reset to `SLOT_BUDGET` at the top of each slot
  (carry-forward across a yield is via the fresh budget, matching the
  reschedule semantics).
- **Per-BIF cost.** A `BifTable::dispatch` BIF now charges its declared
  reduction cost (the `cost` field of its registry entry), scaled by the
  policy's `COST_MULTIPLIER_NUMERATOR / DENOMINATOR` -- the same formula
  the `#[bif]` macro applies. Before K3 a direct-dispatch BIF cost only
  the single reduction of its `CallExt` opcode regardless of declared
  cost, so a heavy BIF never paced the scheduler. OTP's `BUMP_REDS`
  charges a BIF's reductions whether it succeeds or raises; DREAM charges
  before the result match for the same reason.
- **ETS scan cost (B5).** The `ets:select`/`match` scan family does O(n)
  work over the table, ignoring `Limit` as a work bound (DREAM does the
  full match in one slice). The dispatch loop charges reductions
  proportional to the table's object count (`EtsRegistry::item_count_of`)
  for those functions, so a `select` over a large Presence/Tracker table
  paces the scheduler instead of monopolising a slot silently. OTP's
  `db_select` bumps reductions per matched row and traps on a budget
  (`erl_db.c`); DREAM approximates with an up-front size-proportional
  charge.
- **A trapped BIF** charges its trap-setup reductions (the BIF's declared
  cost), not the I/O wait -- the wait is parked time, not reductions,
  matching OTP (a trapped BIF's wait is not charged to the process).

### Deferred within K3 (engineering reasons)

- **JIT `fcalls` decrement.** `dreamvm-jit-cranelift` reserves a
  `JitFrame::fcalls` field but deliberately does not decrement it in
  every shim call -- the crate documents this as a per-shim overhead
  decision. The JIT is Tier-1-only at v0.5 and off the functional
  acceptance path (perf is Z4's gate, not the tag gate). Wiring the
  decrement is a Z4/perf concern, not a correctness one, and is left to
  that pass.

## What the tests prove

Real-fixture, no-mock proofs (`dreamvm-sched/tests/async_bif_trap.rs`,
live localhost sockets, multi-thread tokio runtime):

- **A blocking `gen_tcp:accept` parks** -- a concurrent worker process
  runs to completion while the acceptor waits, and the acceptor resumes
  with `{ok, Socket}` only once a client connects. The no-wedge proof.
- **A blocking `gen_tcp:recv` parks** until the peer sends data, then
  resumes with `{ok, Data}` -- the HTTP-request-leg trap path.
- **100 parked acceptors do not wedge the VM** -- the G1b-relevant proof
  in miniature: 100 acceptor processes all parked on `accept`, yet the
  scheduler reaches `Drained` (all parked) and a concurrent worker still
  completes. A wedge would hang the first accept slot forever.

Reduction model (`dreamvm-interp` unit tests + existing sched
reduction-budget tests): a declared BIF cost is charged to `fcalls`; the
ETS scan family is classified for size-proportional charging; a process
that exhausts its budget yields and others get scheduled.
