# process_flag/2 runtime effects: `priority` and `message_queue_data => off_heap`

Scope/design pass on the last big v0.6 structural item flagged in the
backlog as "Process flags stored-but-not-HONORED". The headline finding
is that the backlog framing is **stale**: both flags are substantially
honored already. This doc maps the current state against OTP, judges
each leg as v0.6 fidelity vs v0.7 perf, and recommends sequencing.

## TL;DR

- **`priority` -- DONE (v0.6 fidelity, already shipped).** DREAM has a
  full four-level BEAM-faithful priority run queue with the exact 1:8
  Normal/Low fairness ratio. `process_flag(priority, P)` and
  `spawn_opt`'s `priority` both drive lane placement; a `high` process
  is observably picked before a `normal` one under contention. The only
  residual is stale doc-comments (this chunk grooms them) and an
  optional real-`.beam` differential fixture. The backlog
  "priority stored-but-not-honored" entry is **STALE-FIXED**; delete it.

- **`message_queue_data => off_heap` -- ALL legs DONE (fragment storage
  landed once C4 shipped default-ON).** The two OTP-observable v0.6 effects
  (`process_info(message_queue_data)` returns the mode; an off_heap mailbox is
  NOT counted toward `max_heap_size` so a flood does not kill the process) are
  implemented and differentially verified vs OTP 29.0.1. The
  fragment-storage leg -- storing messages in heap fragments not scanned by
  the receiver GC, to cut GC pause -- is now BUILT: since the C4 copying
  collector went **default-ON** (`c4-copying-collector.md`, C15; `dreamvm` /
  `dreamvm-cli` carry `default = ["unsafe-arena"]`), the `copy_message_home`
  off-heap routing is live in the shipped VM, AND the rootset-exclusion that
  actually delivers the "reduced GC pressure" benefit landed: each
  `InboxEntry::Message` now records an `off_heap` residency marker (set at the
  single `Process::push_msg_token` -> `copy_message_home` choke point from the
  flag), and `Inbox::roots_mut` skips off-heap fragments so the receiver's
  copying collector never scans them. The marker is per-message (not
  per-process), so a runtime `on_heap -> off_heap` switch cannot orphan an
  already-delivered on-heap message into the bulk-reclaimed from-space (the
  moving-collector-frees-cells hazard). Validated under `--features
  unsafe-arena` + ASan (`detect_leaks=0`, the project setting): no
  use-after-free across the receiver GC, freed on consume by RAII. See
  `crates/dreamvm-process/tests/offheap_msg_fragment.rs`. Previously this was
  framed as an unbuildable v0.7 residual "dead until the C4 flip lands"; the
  flip landed (C15), so it is now built -- section 3.

## 1. Current state (cited)

### 1.1 Where the flags are stored

- `ProcessFlags { priority: ProcessPriority, message_queue_data_off_heap:
  bool, ... }` -- `dreamvm-process/src/process.rs` (struct ~l.563;
  `priority` field l.587; `message_queue_data_off_heap` l.775; defaults
  l.1120 / l.1137).
- `process_flag(priority, P)` -> `SignalDispatch::process_flag_priority`
  (`dreamvm-process/src/signals.rs:612`), called from the BIF arm at
  `dreamvm-bif-erlang/src/process.rs:4265`. Sets `proc.flags.priority`,
  returns the prior value.
- `process_flag(message_queue_data, Mode)` -> BIF arm at
  `dreamvm-bif-erlang/src/process.rs:4517`; sets
  `proc.flags.message_queue_data_off_heap`, returns prior atom.
- `spawn_opt` parses both: `priority` (`process.rs:8242`/`SpawnOpts`
  l.1215) and `message_queue_data` (`process.rs:8187`).

### 1.2 The run queue is NOT FIFO -- it is a faithful priority queue

`dreamvm-sched/src/queue.rs` is a four-level run queue, not the FIFO the
backlog assumes:

- `Priority::{Max, High, Normal, Low}`; `Max` and `High` are strict
  separate FIFO lanes dequeued before anything lower
  (`PriorityQueue::dequeue`, queue.rs:242). Mirrors
  `erl_process.c::pick_next_process` dequeuing `MAX_BIT`/`HIGH_BIT`
  without a fairness check.
- `Normal` and `Low` share one physical lane carrying `(pid,
  schedule_count)`; the `RESCHEDULE_LOW = 8` constant and the rotate-on-
  count-nonzero logic reproduce C BEAM's `check_requeue_process`
  (`erl_process.c:4039-4054`) 1:8 ratio, including the `p == rpq->last`
  lone-process short-circuit so a solo low process never starves.
- Backed by `crossbeam_deque::Worker` (Chase-Lev), one per lane, with
  the steal ends (`StealHandles`) held for R6 steal-on-idle (dormant at
  N=1). `Pool::run_queue` IS this `PriorityQueue` (pool.rs:37).
- Unit coverage in queue.rs: strict max>high>normal>low ordering, the
  1:8 fairness ratio, lone-low immediate run, FIFO-within-priority.

### 1.3 Flag -> scheduling wiring (the live path)

C BEAM keeps priority in the process state word and reads it at
scheduling time. DREAM mirrors priority into the scheduler-side
`Task.priority` and re-reads it from `flags.priority` at every
re-enqueue:

- `Scheduler::sync_task_priority` (lib.rs:2035) copies
  `flags.priority -> Task.priority`. Called on the reduction-exhaustion
  yield (run_loop/mod.rs:2514), wakeups (mod.rs:1417/1450), unpark-on-
  pending-signal (drain.rs:205) and the other drain re-enqueue paths.
- `Scheduler::set_process_priority` (lib.rs:2049) is the explicit setter
  (updates `flags.priority` + syncs the task). OTP analogue
  `erts_set_process_priority` (`erl_process.c:9456-9470`).
- spawn places the child at its chosen lane directly:
  `Priority::from_process_priority(opts.priority ...)` ->
  `pool.enqueue(pid, task, priority)` (run_loop/mod.rs:153-249).
- Semantics match OTP: a priority change takes effect at the process's
  next scheduling decision, not by preempting a currently-running
  process (BEAM does not preempt mid-reduction either).
- Coverage: `priority_change_reflected_on_next_reenqueue` (lib.rs:3350)
  drives two Normal spinners round-robin, raises one to High, and
  asserts it then monopolizes the scheduler over the Normal sibling.

So the priority leg is end-to-end live and tested. The
"stored-but-not-honored" claim predates the priority queue landing.

### 1.4 off_heap: the two observables are wired

- `process_info(P, message_queue_data)` returns `on_heap`/`off_heap`
  from the flag (`dreamvm-bif-erlang/src/process.rs:5361`).
- `max_heap_size` accounting branches on the flag (the "M1 fold",
  `dreamvm-sched/src/run_loop/mod.rs:2168`): on-heap mailbox messages
  contribute their structural word-size (`heap_word_size`) to the
  limit check; off_heap contributes ZERO -- so an off_heap mailbox has
  no `max_heap_size` backstop, exactly as OTP (`erl_message.c:667-686`).
  Differentially verified vs OTP 29.0.1: the on-heap victim is killed,
  the off_heap sibling survives (`dreamvm-sched/tests/
  process_model_flags.rs` `max_heap_size_on_heap_mailbox_flood_is_killed`
  / `max_heap_size_off_heap_mailbox_flood_survives`; fixtures
  `max_heap_size_mailbox_flood` / `max_heap_size_offheap_mailbox`).

### 1.5 off_heap: the fragment-storage residual is flip-gated

`Process::copy_message_home` (`dreamvm-process/src/process.rs:2358`) is
the delivery copy. Under the C4 flip it already routes by mode:

- off_heap -> `Arena::off_heap()` (table-independent `Box`-RAII cells,
  NOT the receiver's collectable young `Region`; the seq_trace token's
  heap-term label is copied into the same dest so it cannot dangle).
- on_heap -> `Arena::for_region(young_region_ptr)` (a GC root that
  counts toward the heap).

This branch is `#[cfg(feature = "unsafe-arena")]`. **As of C15
(`c4-copying-collector.md`) the C4 Cheney copying collector is default-ON**:
`dreamvm` / `dreamvm-cli` carry `default = ["unsafe-arena"]`, so this off-heap
routing is LIVE in the shipped VM (the per-crate `dreamvm-gc` /
`dreamvm-term` Cargo.toml comments that still read "ISOLATED and NOT yet wired"
are stale prose predating the top-level flip; the wiring is at the binary
tier). Under the `--no-default-features` reference build `copy_message_home`
uses `Arena::current()` and `copy_into` == `clone`; cons cells come from the
`cons_pool` slab/free-list and are freed by RAII, with no generational copying
collector scanning the process heap -- so the residency marker is forced
`false` there and the rootset stays byte-identical.

**The rootset-exclusion leg (what makes off_heap actually cheaper).** The
routing alone is not enough: `Inbox::roots_mut` used to yield off-heap message
terms to the collector, which left them in place (safe -- not from-space) but
still scanned their interiors once for young pointers. That is exactly the
per-message GC-scan cost `off_heap` is meant to eliminate. So each
`InboxEntry::Message` now carries an `off_heap: bool` set at delivery
(`Process::push_msg_token` / `push_priority_msg_token` /
`convert_signal_in_place_with_token`, all funnelling through
`copy_message_home` -- the one place the flag is read), and `roots_mut` skips
the marked entries. An off-heap fragment is owned by the `InboxEntry` (freed on
consume by RAII) and holds no young pointer, so excluding it is both UAF-safe
and value-preserving; the exclusion is per-message so a flag switch never
de-roots an already-delivered on-heap message.

## 2. Priority -- design judgment

**Verdict: v0.6 fidelity, ALREADY SATISFIED.** No reshape needed.

The brief's risk surfaces are already resolved or correctly deferred:

- *Starvation / 1:8 ratio*: implemented and unit-tested (queue.rs).
- *Hot enqueue/pick path*: O(1) per-lane push/pop on Chase-Lev Workers;
  the O(n) owner-drain helpers (`enqueue_front`, `remove_by_pid`) are
  off the hot path (spawn-intent drain, exit scrub) by design.
- *N=CPU cross-scheduler interaction*: each scheduler owns a
  `PriorityQueue`; priority is honored within a scheduler. This matches
  OTP, where run queues are per-scheduler and cross-scheduler priority
  balancing is the *migration* logic -- a perf refinement (v0.7), not a
  fidelity gap. The v0.6 bar ("`process_flag(priority, high)` is
  observable: a high process runs before a normal one under
  contention") is met on each scheduler.
- *Work-stealing across priorities*: the per-lane `StealHandles` already
  make the R6 "steal low before high" policy expressible; the policy
  itself is dormant until N>1 stealing lands (v0.7).

**Residual chunk (surgical, included in this slot):** groom the stale
doc-comments that still say "no scheduling effect at v0.2 / FIFO":
`process.rs` (ProcessFlags doc, `priority` field, `SpawnOpts` doc +
field), `signals.rs::process_flag_priority`, and the
`dreamvm-bif-erlang/src/process.rs` module-header RUNTIME EFFECTS note.
Optional follow-on: a real-`.beam` differential fixture (two spinners,
one raised to `high`, assert it monopolizes) to back the existing
Rust-level scheduler test with a committed fixture per test-discipline.
Then DELETE the backlog "priority stored-but-not-honored" entry.

## 3. off_heap -- design judgment

**Verdict (UPDATED): DONE end-to-end.** The v0.6-observable legs shipped and
were differentially verified; the fragment-storage + rootset-exclusion leg is
now BUILT because the C4 collector went default-ON (C15). The original verdict
below ("do NOT build standalone off_heap fragment storage -- it would be dead
code until the collector is live") was correct FOR ITS TIME (flip default-OFF);
the flip has since landed, so the leg is live and was built + tested +
ASan-validated. The historical rationale is retained for the record:

- The only OTP-observable effects of off_heap are (a) `process_info`
  reporting the mode and (b) off_heap mailboxes escaping `max_heap_size`.
  Both are done and differentially verified (1.4). off_heap is otherwise
  a pure memory-residency / GC-timing knob with no value-level
  observable.
- The fragment-storage benefit (skip scanning a big mailbox during the
  receiver's GC, cutting pause time) only exists once there is a
  generational copying collector scanning the process heap. In the
  default build there is not one -- cells are slab/RAII freed. So
  building fragment storage now optimizes a pause that does not exist.
- The correct design IS already present behind the flip
  (`copy_message_home`, 1.5), and the GC-rootset concern is already
  handled: off_heap messages live in the `Box`-RAII off_heap arena owned
  by the `InboxEntry`, so the Cheney collector neither moves nor scans
  them, and they stay reachable until consumed because Rust owns them via
  the inbox. The unified `Inbox` change is compatible: message terms ride
  `InboxEntry::Message { term, token }` regardless of arena, and
  `copy_message_home` already feeds it.

**The C4 copying collector is now wired live (default-ON, C15).** The off_heap
fragment leg was built on top of it: routing (`copy_message_home`) + the
per-message rootset exclusion (`Inbox::roots_mut`), covered by
`crates/dreamvm-process/tests/offheap_msg_fragment.rs` (residency, rootset
exclusion, GC survival, free-on-consume, runtime-switch UAF-safety; ASan-clean
under `--features unsafe-arena`, `detect_leaks=0`).

**One remaining follow-on (NOT in `dreamvm-gc` / `dreamvm-process` scope):**
un-ignore the `dreamvm-sched` test `max_heap_size_off_heap_mailbox_flood_survives`
(`process_model_flags.rs`, `#[cfg_attr(feature = "unsafe-arena", ignore)]`). It
is a test-harness scheduling artifact -- `run_one` single-steps the parent to
completion before the victim sets its flag via `process_flag`, so all sends
land while the mailbox is still on-heap. The fix is to set
`{message_queue_data, off_heap}` at SPAWN time in the fixture (so the flag is
live before the first send) or to use a preemptive test scheduler; it is not a
GC bug.

**Backlog:** the "off_heap stored-but-not-honored" entry can be deleted -- all
legs (v0.6 observables + fragment storage + rootset exclusion) are done and
tested.

## 4. Recommended sequencing

1. **Now (this slot, surgical):** groom the stale priority doc-comments
   so the code stops claiming an effect that is in fact wired. Zero
   functional change.
2. **Backlog grooming (lead, not this slot per brief):** delete the
   "priority stored-but-not-honored" entry; rewrite the "off_heap
   stored-but-not-honored" entry per section 3.
3. **Optional v0.6 follow-on:** real-`.beam` priority differential
   fixture (belt-and-suspenders over the existing scheduler unit test).
4. **v0.7 (perf-substrate) -- LANDED for off_heap:** the off_heap
   fragment-storage + rootset-exclusion leg is built on the now-default-ON C4
   collector (`Inbox::roots_mut` exclusion + the `InboxEntry` residency marker;
   `offheap_msg_fragment.rs`). Remaining: un-ignore
   `max_heap_size_off_heap_mailbox_flood_survives` in `dreamvm-sched` via a
   spawn-time `message_queue_data` opt in its fixture; the R6 priority-aware
   work-stealing policy.

## 5. Test shapes (for the record)

- *Priority (already covered, fixture optional):*
  `priority_change_reflected_on_next_reenqueue` (Rust scheduler test).
  A `.beam` differential would spawn a `high` and a `normal` busy loop
  that each append their pid to a shared list a bounded number of times
  and assert the `high` process's entries dominate / lead -- compared to
  OTP 29.0.1.
- *off_heap (already covered):* the on-heap-killed vs off_heap-survives
  `max_heap_size` flood pair, plus `process_info(P, message_queue_data)`
  reflecting the set mode. The fragment-residency / GC-pause check is a
  v0.7 item that only has signal once the copying collector is live.
- *Env-fragility:* scheduler-ordering tests need a clean env (same
  caution as the signal-ordering work); the `run_one` single-step
  harness changes observable interleaving vs the production N=CPU loop.
