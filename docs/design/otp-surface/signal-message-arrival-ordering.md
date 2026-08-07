# Signal and message arrival ordering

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

- a direct untrappable `kill` uses a separate high-priority signal lane and can
  preempt queued traffic; and
- EEP-76 priority messages occupy a FIFO prefix ahead of ordinary messages.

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
- a small queue for high-priority direct-kill signals;
- a positional prefix count for EEP-76 priority messages;
- the selective-receive save pointer;
- cached message and signal counts;
- a signal scan floor for avoiding repeated scans of a long message prefix;
  and
- an optional stable `InboxProducer` for cross-scheduler delivery.

`InboxEntry::Message` carries the term, its sequence-trace token, and its
message-queue residency. `InboxEntry::Signal` boxes the rarer, larger variant so
the message-dominated element remains compact. Keeping the token beside its
message avoids a parallel positional queue that could drift during insertion or
removal.

The interpreter drains high-priority signals first. It then takes ordinary
signals from their positions in the shared deque. A trapping exit or subscribed
monitor-down becomes a message through `convert_signal_in_place`; link,
monitor, demonitor, group-leader, and similar effects discard the occupied slot
after applying their state change.

## Selective receive

The inbox save pointer is a physical index into the mixed deque. Message scans
skip signal entries defensively, although the interpreter normally drains
signals before each BEAM receive scan.

Every removal before the save pointer shifts the pointer back. An in-place
conversion does not change the slot count. This preserves the meaning of the
already-scanned prefix when a signal is drained between receive attempts.

A newly inserted EEP-76 priority message can land before the saved position.
The inbox resets the save pointer to that insertion point so the active receive
cannot miss it. Rechecking previously rejected ordinary messages is safe because
the match result for those terms has not changed.

Native fixed-shape selective receive uses a separate watermark plus a monotone
removal counter. If an earlier removal may have shifted the watermark, the next
scan conservatively restarts. This avoids sharing mutable cursor state between a
parked Rust await and a BEAM receive.

## Cross-scheduler delivery

Only the scheduler that owns a process mutates its inner inbox. Other scheduler
threads send through the stable `Arc<InboxProducer>` published in the VM-wide
inbox directory. Staged terms and signal payloads are detached from the
sender's movable heap before crossing the thread boundary.

The producer serializes concurrent arrivals. The owner takes the staged batch
and folds it into the inner inbox in that recorded order before draining or
scanning. The producer handle stays with the process across migration, so a
sender does not switch to a second queue when the process changes scheduler
homes.

Same-scheduler delivery ingests older staged entries before appending a direct
entry. Otherwise an earlier cross-scheduler send could be overtaken by a later
resident send immediately after migration.

Priority intent is carried explicitly while an entry is staged. At ingest,
ordinary messages and signals append to the shared order, priority messages
enter the priority prefix, and direct kill enters the high-priority signal
queue.

## Term ownership and garbage collection

An on-heap message in the inbox is part of the receiver's GC root set. A message
delivered while `message_queue_data` is `off_heap` owns heap-independent
storage and is excluded from that root set. Residency is recorded per message,
so switching the process flag cannot orphan messages delivered under the old
mode.

Signal payloads that cross a scheduler boundary use detached staged forms. The
owning scheduler materializes process-local values only after taking the staged
entry. Adding a new signal payload therefore requires updating both the staged
representation and its detach/materialize conversion; copying the raw `Term`
across threads is not safe under the moving collector.

`Inbox::visit_roots_mut` is part of the collector contract. Queue refactors must
prove that every on-heap message remains reachable and every off-heap entry
remains independent.

## Performance constraints

Message send and receive are VM hot paths. The current representation keeps the
ordinary append to one deque operation and caches counts needed by scheduler
polling. The signal scan floor makes steady-state signal draining start after
the already-known message-only prefix rather than rescanning from index zero.

The staged producer has a lock-free empty check; it acquires its mutex only when
work is present. A future producer implementation may replace the mutex behind
the same boundary, but it must retain FIFO reasoning, detached ownership, and
migration stability. Performance changes remain subject to the ordinary
benchmark and no-`unsafe` disciplines.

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
- migration and cross-scheduler stress tests for stable staged delivery.

Run the process tests in both collector modes when changing the entry layout or
term ownership:

```bash
cargo test -p dreamvm-process
cargo test -p dreamvm-process --features unsafe-arena
cargo test -p dreamvm-sched --test signal_message_arrival_order
cargo test -p dreamvm-sched --test inbox_signal_gc_rootset
```

The permanent rule is small: ordinary messages and signals share one arrival
order, and a converted signal stays where it arrived. Any proposed optimization
must make that rule obvious in the representation or prove it at the boundary.
