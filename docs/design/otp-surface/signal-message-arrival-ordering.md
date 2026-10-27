# Signal and message arrival ordering

Status: Current for resident ordering and ArrivalIngress.

DREAM keeps ordinary messages and process signals in one arrival-ordered
inbox. A signal that becomes a visible `EXIT` or `DOWN` message is converted at
its original queue position, so receiving the signal cannot reorder it behind a
later message.

This document explains why that representation is necessary and records the
invariants that must survive changes to message delivery, selective receive,
garbage collection, and scheduler migration.

## Observable contract

For ordinary-priority traffic, a process observes arrivals in causal queue
order. If a link exit reaches a process before a plain message, and the process
traps exits, the converted `{'EXIT', From, Reason}` entry remains ahead of that
plain message. Draining a control signal does not move it to the tail.

Selective receive can skip an earlier message that does not match, as on OTP,
but queue maintenance must not create a new ordering that did not exist at
arrival time.

Two priority mechanisms deliberately refine ordinary arrival order:

- a pending direct untrappable `kill` vetoes bytecode and trap resumption,
  while earlier signal effects settle in their arrival order; and
- EEP-76 priority messages occupy a separate FIFO lane scanned before ordinary
  messages.

These are explicit BEAM semantics. Other control signals do not gain priority
merely because they are signals.

## OTP model

OTP represents messages and non-message signals in a shared linked arrival
stream. Its outer and middle queues can contain both kinds of entry, while a
secondary non-message-signal chain lets the receiver locate control work
without walking every message. `convert_to_msg` replaces a signal in place
rather than appending the resulting message.

The exact three-queue and `mlenoffs` representation is an ERTS concurrency
optimization, not a public format DREAM needs to reproduce. The observable
requirements are:

- messages and ordinary signals enter a common order;
- converting a signal preserves its position in that order;
- non-converting signals leave no placeholder after their effect is applied;
  and
- priority behavior is limited to the cases OTP marks as priority.

The primary source is `erts/emulator/beam/erl_proc_sig_queue.c`, especially the
enqueue, incoming-signal handling, `convert_to_msg`, and priority-message paths.
`erts/emulator/beam/erl_message.h` describes the queue segments.

## DREAM representation

`dreamvm-process::Inbox` owns:

- a `VecDeque<InboxEntry>` containing messages and ordinary signals in arrival
  order;
- a separate `VecDeque<InboxEntry>` for EEP-76 priority messages;
- selective-receive save pointers for both message lanes;
- cached message and signal counts;
- a signal scan floor for avoiding repeated scans of a long message prefix;
  and
- ArrivalIngress for admitted cross-owner work, with exact route generations.

`InboxEntry::Message` carries an `ExecutionWord`, its resident sequence-trace
token, and its publication epoch. `InboxEntry::Signal` boxes the rarer, larger
variant so the message-dominated element remains compact. Keeping the token beside its
message avoids a parallel positional queue that could drift during insertion or
removal.

The owner takes signals from their original positions in the shared deque.
A pending direct kill prevents execution while earlier signal effects settle.
A trapping exit or subscribed monitor-down becomes a message through `convert_signal_in_place`; link,
monitor, demonitor, group-leader, and similar effects discard the occupied slot
after applying their state change.

## Selective receive

The inbox save pointer is a physical index into the mixed deque. Message scans
skip signal entries defensively, although the interpreter normally drains
signals before each BEAM receive scan.

Every removal before the save pointer shifts the pointer back. An in-place
conversion does not change the slot count. This preserves the meaning of the
already-scanned prefix when a signal is drained between receive attempts.

The EEP-76 priority lane has its own save pointer. A newly published priority
message resets that lane's scan so the active receive cannot miss it. Priority
messages are scanned before the ordinary lane.

Native fixed-shape selective receive uses a separate watermark plus a monotone
removal counter. If an earlier removal may have shifted the watermark, the next
scan conservatively restarts. This avoids sharing mutable cursor state between a
parked Rust await and a BEAM receive.

## Cross-scheduler delivery

Only the owning scheduler mutates a process's resident inbox. Cross-owner
producers resolve the exact pid generation through PidDirectory and publish
independently owned message or signal work to ArrivalIngress. Late and stale
routes cannot mutate a reused pid. InboxDirectory is a read-only route facade.

An ingress owner claim joins accepted work, fold, wake, close, and the exact
resident service. At receive or exact inspection, reconcile the causally prior
accepted prefix before selecting a message or reporting empty. Preserve FIFO
for a sender-target pair; unrelated senders have no global wall-clock order.
Local owner delivery does not need remote staging allocation at one scheduler.

Priority intent stays explicit through publication and installation. Ordinary
messages and signals preserve their common order; priority messages use their
separate FIFO lane. Source preparation and capacity refusal preserve the queued
owner until installation can commit.

Residency is currently fixed. A future transfer fences source work, retains the
same ingress, and restamps the route before the new owner runs. A second staging
queue cannot reconstruct that ordering after the move.

## Term ownership and garbage collection

Every accepted message payload, live sequence-trace label, and term-bearing
signal slot is a word in the receiver's `ProcessHeap` and participates in its
complete root inventory. The `message_queue_data` flag remains observable
process state; it does not select a second resident storage authority.

Cross-owner staging retains move-only detached owners or destination-build
recipes until the owning scheduler prepares and publishes the resident entry.
A new signal payload must join both its staged publication contract and its
resident root enumeration. A bare `ExecutionWord` has no ownership and cannot
carry a value across heaps.

`Inbox::visit_roots_mut` visits the resident words in both message lanes and in
signals. Queue refactors must preserve this complete enumeration as well as
exact retirement of unconsumed staged owners.

Mailbox mode changes and selected arrivals share the destination's publication
cell. A detached send keeps its accepted placement through receiver import;
the actual attached Fragment travels with the original message or alias
signal. Changing to off-heap publishes an ordered conversion control, so older
signals keep their positions and later arrivals use the accepted mode. The
requested value can change again while the conversion is pending. Terminal
cleanup retires the original control and any installed continuation.

## Performance constraints

Message send and receive are VM hot paths. The current representation keeps the
ordinary append to one deque operation and caches counts needed by scheduler
polling. The signal scan floor makes steady-state signal draining start after
the already-known message-only prefix rather than rescanning from index zero.

ArrivalIngress uses its current owned batching, mutex, and generation-bound
wake/owner-claim protocol. Evaluate synchronization against actual payload and
backlog distributions, including the owner-local control. A readiness flag or
cached count alone does not prove exact empty. A replacement preserves accepted
work, close, signal fencing, and once-only installation.

## Verification

The focused ordering regression is
`dreamvm-sched/tests/signal_message_arrival_order.rs`. It keeps a trapping target
runnable, delivers a link exit followed by a plain message, and proves the
target receives the converted exit first through the real interpreter path.

Supporting coverage includes:

- `dreamvm-process` inbox tests for mixed arrival order, in-place conversion,
  save-pointer adjustment, priority insertion, staged ingest, and cached-count
  reconciliation;
- `dreamvm-sched/tests/signal_drain.rs` for visible signal effects and wakeups;
- `dreamvm-sched/tests/inbox_signal_gc_rootset.rs` for signal and message roots
  across collection; and
- cross-owner arrival and close tests, with transfer coverage when movement lands.

Run the affected tests in the ordinary runtime composition when changing entry
layout or term ownership:

```bash
cargo nextest run -p dreamvm-process
cargo nextest run -p dreamvm-sched -E 'binary(signal_message_arrival_order) | binary(inbox_signal_gc_rootset)'
```

The permanent rule is small: ordinary messages and signals share one arrival
order, and a converted signal stays where it arrived. Any proposed optimization
must make that rule obvious in the representation or prove it at the boundary.
