# Resident process context

Status: proposed performance architecture. No production process checkout is
implemented yet.

This document describes the next coherent change to DREAM's process and
message hot path. It is deliberately a structural design, not a list of small
optimizations. The current measurements do not identify one local scheduler or
mailbox function large enough to explain the ring and `gen_server` gap. They
show repeated process-table lookups, scheduler re-entry, term copying, and
interpreter dispatch spread across each message round trip.

The design goal is to make the process that owns the current scheduler slot
directly available to process opcodes for the duration of that slot. This is
the safe-Rust counterpart of C BEAM's current-process pointer. It removes
repeated lookup work and gives a future process-op JIT one context that can
span send, receive, and park operations.

The current measurements and rejected local experiments are kept under
[`docs/perf/runs/`](../perf/runs/). In particular:

- [`current-process-slot-2026-07-09.md`](../perf/runs/current-process-slot-2026-07-09.md)
  records the existing identity-only slot;
- [`process-row-negative-probes-2026-07-08.md`](../perf/runs/process-row-negative-probes-2026-07-08.md)
  records the local changes that did not help; and
- [`jit-process-receive-loop-gated-2026-07-08.md`](../perf/runs/jit-process-receive-loop-gated-2026-07-08.md)
  explains why a process-op JIT that crosses a C-ABI shim for every opcode is
  not useful.

## Current shape

One running BEAM process is split across two records:

- `ProcessImpl` owns execution state: registers, stack, instruction pointer,
  reductions, call frames, and the process heap. The scheduler task already
  keeps this record resident while the interpreter runs.
- `dreamvm_process::Process` owns runtime state: the inbox, links and monitors,
  aliases, flags, receive timer, and sequence-trace token. It remains stored by
  value in `ProcessTable`'s local-pid hash map.

`CurrentProcessSlot` currently contains a borrowed pid and packed local table
key. Each receive, wait, timer, link, monitor, and signal-drain operation uses
that key to borrow the runtime record again. This is safe because a table
rehash may move a by-value `Process`, but it repeats work throughout one slot.

The inbox itself is already the right general shape. A single
`VecDeque<InboxEntry>` preserves message and signal arrival order, cross-worker
staging, priority messages, the selective-receive save pointer, and off-heap
message residency. `InboxProducer` lets another scheduler stage arrivals even
while the owning scheduler is running the process.

Receive-marker bytecode is recognized today, but the interpreter deliberately
returns the inert `undefined` marker and treats bind, use, and clear as no-ops.
Every fresh receive therefore starts from the ordinary save pointer.

## Why the change must be coherent

Several small changes have already been measured and rejected: retaining one
receive candidate, borrowing a local send target, adding another alias fast
check, and lowering process opcodes through one shim per opcode. Each removed
one visible operation while leaving the surrounding lookup and ownership work
in place. Some also added branches or state transitions to the common path.

A resident context changes the ownership boundary once. Send, receive,
`LoopRec`, `RemoveMessage`, `Wait`, `WaitTimeout`, timer work, and signal drain
then share the same runtime record. The process-op JIT can consume that same
context instead of reconstructing process state at every opcode boundary.

This work will not close the full `gen_server` gap by itself. Current profiles
also assign substantial work to term copy/drop and interpreter dispatch. The
resident context is the process-machinery part of that larger program and the
prerequisite for removing scheduler re-entry from a native receive loop.

## Proposed ownership transfer

The default design uses safe checkout and check-in:

1. Store local process-table values behind `Box<Process>` so the table can move
   a small owner rather than the runtime record itself.
2. At scheduler-slot entry, remove the running process's box from the table and
   place it in the slot context.
3. Run the process opcodes and signal drain against that owned `Process`.
4. Reinsert it at every boundary where the slot ends or another subsystem must
   observe table-owned state.

Boxing is a candidate prerequisite, not a standalone assumed win. It adds one
allocation per process and one pointer indirection to normal table access. A
prototype must measure spawn cost, resident memory, ring, and `gen_server`
before the representation is accepted. The checkout increment must likewise
show that one remove/insert pair per slot costs less than the table probes it
replaces.

An unsafe cached pointer is not the default design. A boxed value could make
such a pointer stable across table rehashes, but its lifetime still depends on
process removal and scheduler ownership. It is only admissible behind the
per-crate feature gate required by ADR 0009, with the resident-context plus JIT
combination clearing that ADR's benchmark threshold. The table-mediated safe
path remains the baseline.

### State carried by the context

The resident context needs:

- the full pid and packed local key;
- the owned runtime `Process`;
- direct access to the inbox and its save pointer;
- link, monitor, and alias state;
- the receive timer;
- pending wake classification; and
- a bridge to the execution record's reduction counter.

The execution record continues to own registers, frames, heap, and reductions.
The runtime record continues to own mailbox and relationship state. Residency
joins their access for a slot; it does not merge the two structs or duplicate
their fields.

### Self-directed work

Removing the running process from the table changes lookups that target that
same process. These paths must consult the resident context before the table:

- a process sending to itself;
- an exit signal that returns to the running process through a link;
- a `DOWN` signal produced when the running process kills or observes a peer;
- self-introspection and live-frame inspection; and
- any scheduler-owned operation that resolves the current pid through the
  table today.

Self-send should append directly to the resident inbox. Exit and monitor
signals should either enter that inbox directly or enter one small ordered
resident buffer that is folded before the next receive scan. A table miss must
not silently turn one of these cases into `noproc`.

Cross-scheduler delivery does not need a special table entry. Producers retain
the published `InboxProducer` and stage into it. The owner ingests that staging
queue at the same receive and reduction boundaries used today.

### Check-in boundaries

The runtime record must be in one well-defined owner at every boundary:

| Boundary | Required action |
| --- | --- |
| `Wait` or `WaitTimeout` park | Reinsert with inbox cursor, timer, and marker state intact. |
| Migration | Transfer ownership to the destination table, then re-arm scheduler-local timer state. |
| Async trap park | Reinsert before the scheduler publishes the trap wait. |
| Trace or introspection suspension | Reinsert before an external reader observes the process. |
| Normal or signal exit | Do not reinsert; run the ordinary exit and root cleanup once. |
| GC during the slot | Operate on the resident record; do not create a second table copy. |
| Forced slot yield | Reinsert; the next slot checks the process out again. |

Cancellation and panic paths need the same treatment. A guard should own the
checked-out box until it is either explicitly checked in or consumed by process
exit, so an early return cannot lose the process.

## Receive markers

C BEAM's `gen:call` creates an alias monitor, sends the request, and receives a
reply tagged by that alias. The compiler places a receive marker before the
send so the reply scan begins after messages that were already in the caller's
mailbox. This prevents a busy caller from rescanning an old backlog on every
call.

DREAM currently accepts the marker opcodes but does not retain a marker. The
eventual implementation should keep a marker in the resident runtime context:

```text
RecvMarker {
    reference,
    floor,
}
```

`reserve` records the inbox tail, `bind` associates that floor with the monitor
reference, `use` moves the selective-receive cursor to the floor, and `clear`
retires it. Priority insertion or signal-to-message conversion before the floor
must move the floor backward just as those operations already correct the save
pointer.

The marker follows the resident context rather than adding another table probe.
Implement it only after checkout exists and with a real busy-mailbox
differential. It is expected to be neutral on the ordinary clean
`gen_server` benchmark, whose caller mailbox is empty.

## Mailbox decision

Keep `VecDeque<InboxEntry>`. C BEAM uses an intrusive message list and can
unlink a middle match in constant time. DREAM's `VecDeque::remove(i)` can move
entries, but the measured ring and `gen_server` workloads usually match near an
end of a one- or two-message queue. Replacing the contiguous queue with a slab
or linked structure would add pointer chasing and free-list work to those
common cases.

The existing save pointer already avoids rescanning failed prefixes. Revisit
the container only when a maintained workload repeatedly matches in the middle
of a large mailbox and shows the removal cost. That workload must preserve
arrival order, priority insertion, signal conversion, cross-worker ingest, and
GC root behavior in its comparison.

## Monitor and alias decision

Do not pool alias monitors between caller and callee. OTP creates a fresh
monitor reference for each `gen:call`; the reference is simultaneously the
monitor identity, reply alias, and receive-marker identity. Reuse would make
late replies or `DOWN` messages ambiguous.

The resident context may reduce the table work needed to install and remove a
monitor because the caller is already owned by the slot and only the target
needs a table borrow. Minting a fresh reference and maintaining both sides of
the relationship remain required behavior.

Alias resolution must stay centralized. Its target can be either a BEAM pid or
a Rust completion channel. The latter is how a host-side call receives an
`OwnedTerm` without exposing a mailbox. A late reply to a closed completion
channel is discarded at the same single resolution point; it must not add a
second routing pass.

## Rust-interop constraints

The resident design serves both interpreted and native processes:

- A process-owned native receive must use the same inbox, save-pointer, wake,
  and timeout machinery as an interpreted receive.
- `AliasTarget::Channel` remains a first-class reply destination alongside a
  process pid.
- `Node::eval` and fiber evaluation spawn ordinary per-call BEAM processes;
  their startup and receive floor should improve through the shared process
  path, not through a second evaluator-specific scheduler path.
- In-VM message copying and detaching an `OwnedTerm` for Rust are distinct
  boundaries. Performance accounting must not claim that removing one removes
  the other.

The current native mailbox wait seam is not permission to invent different
ordering or timeout rules. Pure BEAM execution and Rust process homes must
observe the same underlying mailbox transitions.

## Implementation sequence

### Boxed table prototype

- Change the local table to own `Box<Process>`.
- Keep all public table behavior unchanged.
- Measure process creation, table lookup, spawn churn, RSS per process, ring,
  and `gen_server` against the current by-value map.
- Reject or revise the representation if the allocation or indirection cost is
  larger than its table-movement benefit.

### Safe resident checkout

- Add a checked-out process owner to the slot.
- Route receive, wait, timers, relationships, and signal drain through it.
- Cover every check-in boundary and self-directed path.
- Keep the interpreter and scheduler behavior equivalent before adding JIT
  execution.

### Receive-marker behavior

- Implement reserve, bind, use, and clear against the resident inbox.
- Add the busy-caller differential and reduction/instruction evidence.
- Preserve marker correction across priority and converted-signal insertion.

### Process-op JIT

- Admit the process operations only when they consume the same resident
  context without a per-op C-ABI transition.
- Treat the resident context and native receive loop as one benchmarked unsafe
  feature when a stable pointer is used.
- Keep the continuation stack; this design does not require stack maps.

## Verification

Every increment needs the ordinary repository gate plus focused process
coverage. The checkout and JIT changes also need real `.beam` differentials
against the pinned OTP version for:

- ring FIFO and wake behavior;
- `gen_server:call` reply and `demonitor(..., [flush])` cleanup;
- reply-before-server-exit alias ordering;
- `after 0`, finite, and `infinity` receive timeouts;
- signal conversion before and after a selective-receive cursor;
- priority-message insertion while a receive is parked;
- sequence-trace propagation;
- self-send while the process is checked out;
- exit and `DOWN` signals targeting the resident process; and
- a busy caller whose receive marker skips pre-existing mailbox entries.

The cross-worker loom model must stage messages and signals through an
`InboxProducer` while the owner has the process checked out, then prove that
ingest loses and reorders nothing. Migration tests must prove that the record,
timer, and pending relationships arrive at exactly one destination table.

Performance acceptance uses hardware instruction counts alongside cycles and
wall time. Lower instruction count with worse cycles is not a win. The boxed
prototype and safe checkout must be neutral or better before a JIT depends on
them; any unsafe fast path must satisfy ADR 0009 as an aggregate on a realistic
process workload.

## Decisions that remain in force

- Keep the unified `VecDeque` inbox until a measured deep-middle selective
  receive justifies another container.
- Keep fresh per-call alias monitors.
- Keep alias resolution in one place for pid and Rust-channel targets.
- Prefer safe checkout/check-in. A raw pointer needs the feature gate and
  aggregate evidence required by ADR 0009.
- Do not land another isolated hot-path branch without measuring the complete
  message round trip it changes.
