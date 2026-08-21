# Process-row end state

Status: maintained performance design. Per-slot by-value process checkout was
measured and rejected. Production now implements ADR 0043's joined boxed
resident and exact run lease. ADR 0045's same-process Rust-to-BEAM invocation
on that resident remains future work. Historical measurements below explain
the selected shape rather than current split storage.

This document records the coherent change to DREAM's process and message hot
path and the remaining follow-up policy. It is deliberately structural, not a
list of small optimizations. The measurements did not identify one local
scheduler or mailbox function large enough to explain the ring and
`gen_server` gap. They showed repeated resident lookup, scheduler re-entry,
term copying, and interpreter dispatch spread across each message round trip.

The design goal is to reduce scheduler and resident-owner work without
weakening the single-owner lifecycle model. The joined Store avoids copying the
process record at every slot boundary and keeps self-directed work, exit, and
cross-scheduler routing exact. Future movement must preserve the same cohort.

The current measurements and rejected local experiments are kept under
[`docs/perf/runs/`](../../perf/runs). In particular:

- [`current-process-slot-2026-07-09.md`](../../perf/runs/current-process-slot-2026-07-09.md)
  records the existing identity-only slot;
- [`process-row-pending-work-cache-2026-07-16.md`](../../perf/runs/process-row-pending-work-cache-2026-07-16.md)
  records the accepted scheduler-local cache for live pending-work defaults;
- [`scheduler-slot-local-key-retention-2026-07-16.md`](../../perf/runs/scheduler-slot-local-key-retention-2026-07-16.md)
  records reuse of one packed local key across the scheduler's current-process
  slot work;
- [`process-row-negative-probes-2026-07-08.md`](../../perf/runs/process-row-negative-probes-2026-07-08.md)
  records the local changes that did not help; and
- [`jit-process-receive-loop-gated-2026-07-08.md`](../../perf/runs/jit-process-receive-loop-gated-2026-07-08.md)
  explains why a process-op JIT that crosses a C-ABI shim for every opcode is
  not useful.

## Current shape

One running BEAM process is one boxed `ResidentBody` in its scheduler-local
`ResidentStore`. The body owns the lifecycle `Process`, the BEAM `Task` and its
interpreter state, and detached resident roots. The Store owns the body's stable
slot and sole lane membership. The Task owns its process-local native-recursion
parent continuation; no separate resident attachment represents that state.

Dequeue withdraws that membership and mints one non-cloneable `RunLease`.
Interpreter dispatch receives disjoint task, process, peer-operation, and root
capabilities scoped to that lease. Yield, park, or close consumes it exactly
once. No raw process-table accessor, task map, or independent priority queue
remains in production.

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

A useful change must remove a coherent unit of work without adding another
common-path branch or ownership transition. Send, receive, `LoopRec`,
`RemoveMessage`, `Wait`, `WaitTimeout`, timers, and signal drain all touch the
same lifecycle record, but the rejected checkout shows that joining access is
not enough when the join itself copies that record twice per slot.

No resident-storage change closes the full `gen_server` gap by itself. The
profiles also assign substantial work to term copy/drop and interpreter
dispatch. Re-profile the complete message round trip after each structural
change rather than treating one local cost as the end state.

## Rejected ownership transfers

Two measured prototypes establish useful boundaries:

- Boxing every `Process` reduced large-batch hash-table movement but made
  one-process admission 2.6 times slower and did not improve ring or
  `gen_server`.
- Safe resident checkout moved the by-value `Process` from the table into one
  table-owned current slot during dispatch. Every table operation still saw one
  logical map, including self-send, links, monitors, iteration, exit, and
  migration refusal. The complete process and scheduler suites passed.

The checkout design nevertheless raised boot-subtracted ring work from 9.360
to 10.847 billion instructions, a 15.9% regression. `gen_server` rose from
36.614 to 36.786 billion instructions, while `fib` was neutral. Copying the
roughly 856-byte lifecycle record out of and back into the map on every short
slot costs more than the keyed lookups it removes. The measurements and exact
prototype shape are recorded in
[`process-table-boxing.md`](../../perf/experiments/process-table-boxing.md).

DREAM therefore rejected by-value checkout and adopted a dense indexed Store
with stable boxed bodies and task/lifecycle co-location. The Store's lease is
the lifetime proof; it does not expose a cached resident pointer. Any future
unsafe pointer fast path still requires ADR 0009's feature gate, benchmark
threshold, and a proof covering Store growth, removal, movement, and exit.

The near-term path is smaller and safer:

- profile the complete Store-owned slot before adding another fast path;
- keep resident operations inside the exact lease scope;
- cache rarely changed VM policy values only behind an explicit generation;
- avoid mirroring authoritative lifecycle or membership state;
- retain ordinary Store selection until an exact expected-resident selector
  can prove fairness; and
- re-profile after JIT or interpreter changes alter the cost balance.

## Receive markers

C BEAM's `gen:call` creates an alias monitor, sends the request, and receives a
reply tagged by that alias. The compiler places a receive marker before the
send so the reply scan begins after messages that were already in the caller's
mailbox. This prevents a busy caller from rescanning an old backlog on every
call.

DREAM currently accepts the marker opcodes but does not retain a marker. The
eventual implementation should keep marker state with the process inbox:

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

The marker does not depend on process checkout. Implement it with a real
busy-mailbox differential and keep its table access inside the existing
process-op borrow. It is expected to be neutral on the ordinary clean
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

Combine caller and target updates under one lease-scoped resident operation
where possible. Minting a fresh reference and maintaining both sides of the
relationship remain required behavior.

Alias resolution must stay centralized. Its target can be either a BEAM pid or
a Rust completion channel. The latter is how a host-side call receives an
`OwnedTerm` without exposing a mailbox. A late reply to a closed completion
channel is discarded at the same single resolution point; it must not add a
second routing pass.

## Rust-interop constraints

The process-row design serves both interpreted and native processes:

- A process-owned native receive must use the same inbox, save-pointer, wake,
  and timeout machinery as an interpreted receive.
- `AliasTarget::Channel` remains a first-class reply destination alongside a
  process pid.
- `Node::eval` currently spawns an ordinary per-call BEAM process and remains
  the explicit isolated operation selected by ADR 0045. Fiber evaluation also
  currently spawns a per-call process, but ordinary invocation from a live
  fiber must eventually park the fiber attachment and run BEAM as that same
  resident and pid.
- Async and thread `TaskBridge` channels are current delivery bridges. They
  cannot remain a second mailbox authority when BEAM runs as the native pid.
  Unconsumed entries, selective-receive state, pending limits, tracing, and
  `process_info` must stay in one resident receive view.
- Process-owned apply publishes the native parent and exact roots before the
  BEAM child runs under the resident's exclusive execution authority. It does
  not add an evaluator-specific scheduler or lifecycle path.
- In-VM message copying and detaching an `OwnedTerm` for Rust are distinct
  boundaries. Performance accounting must not claim that removing one removes
  the other.

The current native mailbox wait seam is not permission to invent different
ordering or timeout rules. Pure BEAM execution and Rust process homes must
observe the same underlying mailbox transitions.

## Implementation sequence

### Post-cut slot work

- Profile the current slot before choosing another capability or Store visit.
- Keep identity and snapshots owned without moving or duplicating the resident.
- Combine related reads or writes within one exact lease operation.
- Measure ring, `gen_server`, and a compute row after each coherent increment.

### Receive-marker behavior

- Implement reserve, bind, use, and clear against the process inbox.
- Add the busy-caller differential and reduction/instruction evidence.
- Preserve marker correction across priority and converted-signal insertion.

### Process-op JIT

- Admit process operations only when they avoid a per-op C-ABI transition.
- Do not let a native receive loop retain a pointer or lease-derived reference
  across yield or Store mutation. Any future pointer path is one benchmarked
  unsafe feature.
- Keep the continuation stack; this design does not require stack maps.

## Verification

Every increment needs the ordinary repository gate plus focused process
coverage. Structural ownership and JIT changes also need real `.beam`
differentials against the pinned OTP version for:

- ring FIFO and wake behavior;
- `gen_server:call` reply and `demonitor(..., [flush])` cleanup;
- reply-before-server-exit alias ordering;
- `after 0`, finite, and `infinity` receive timeouts;
- signal conversion before and after a selective-receive cursor;
- priority-message insertion while a receive is parked;
- sequence-trace propagation;
- self-send;
- exit and `DOWN` signals targeting the running process; and
- a busy caller whose receive marker skips pre-existing mailbox entries.

The cross-worker loom model must stage messages and signals through an
`InboxProducer` while the owner is running, then prove that ingest loses and
reorders nothing. Future movement tests must prove that the complete resident,
timer, and pending relationships arrive at exactly one destination Store.

Performance acceptance uses hardware instruction counts alongside cycles and
wall time. Lower instruction count with worse cycles is not a win. Any unsafe
fast path must satisfy ADR 0009 as an aggregate on a realistic process
workload.

## Decisions that remain in force

- Keep the unified `VecDeque` inbox until a measured deep-middle selective
  receive justifies another container.
- Keep fresh per-call alias monitors.
- Keep alias resolution in one place for pid and Rust-channel targets.
- Do not copy the resident body at every slot boundary or expose a stable raw
  pointer. A pointer path needs the feature gate and aggregate evidence required
  by ADR 0009.
- Do not land another isolated hot-path branch without measuring the complete
  message round trip it changes.
