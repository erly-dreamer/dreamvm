# Resident execution and message-operation costs

Status: Historical pre-Wave-6 `ResidentStore` and `RunLease` study (superseded by
`dreamvm-core-actor` and `dreamvm-core-exec`). Optimization priorities follow the
[performance plan](../../plans/otp-performance-gap-closure.md).

## Current shape

One scheduler-local ResidentStore owns stable boxed resident bodies and their
run membership. A body joins lifecycle, task execution, and resident roots.
Dequeue withdraws membership and mints one exclusive RunLease. Dispatch borrows
disjoint process, task, peer-operation, and root views inside that lease;
yield, park, and close consume it into one legal disposition.

No raw resident-store reference or parallel runnable authority escapes. The
[current actor scope](../../crates/dreamvm-core-actor.md) owns concrete private
schemas and recovery. Current residency is fixed; a future transfer consumes
owner-granted quiescence for the complete resident.

The process Inbox owns ordinary message/signal order, a priority lane, receive
positions, tokens, counts, and rooted ExecutionWord payloads. Cross-owner
ArrivalIngress stages independent owners for receiver installation. A
single-scheduler composition does not allocate a remote ingress route.

## Operation cost

The joined owner avoids by-value lifecycle copies at every slot, but does not
by itself remove lookup, lease, snapshot, alias, graph-copy, fold, wake, or
interpreter work. Measure a complete message operation before choosing another
cached view or capability. Keep related work inside an existing valid scope.

The [operation-cost design](../runtime-operation-costs.md) and
[C1/C3 lessons](../../perf/c1-c3-recovery-lessons.md) explain the current questions.
Historical [by-value checkout evidence](../../perf/experiments/process-table-boxing.md)
rejects that particular transfer, not today's boxed Store or every future
resident layout. A physical alternative compares with current code.

## Receive markers

The interpreter currently returns undefined from marker reserve and treats
bind, use, and clear as inert. Ordinary receive remains correct but cannot use
those markers to skip a busy caller's pre-existing backlog.

Retain marker optimization as unfinished work. Implement reserve/bind/use/clear
from pinned OTP's message-instruction and queue rules, with marker/reference
lifetime, priority insertion, signal conversion, and exact receive positions.
A real busy-caller gen:call differential and scan-cost comparison should drive
it. The ordinary clean-mailbox gen_server benchmark is not evidence of its
benefit. The marker belongs to the mailbox contract, independent of Store
checkout and same-pid apply.

## Mailbox decision

VecDeque remains the current container. Short FIFO queues and deep-middle
selective receives have different costs. Compare another container or index
only through a workload that exercises the proposed benefit and retains
arrival order, save positions, priority, signals, GC roots, and short-queue cost.
One logical mailbox does not freeze one physical queue layout.

## Monitor and alias decision

Keep fresh per-call monitor/alias identities. Reusing one would make late replies
and DOWN messages ambiguous. Combine related owner work within a valid lease
where useful while retaining exact lifecycle and ordering.

Alias resolution has one authority. A target may be a pid or an independent
Rust reply channel. A committed reply result is different from unread process
mail; such result channels do not justify TaskBridge's second unread queue.
Late replies retire through the same resolution path.

## Rust-interop constraints

Async, thread, fiber, and hosted services converge on the
[ProcessHome mailbox contract](../process/process-home-mailbox.md). Native and
BEAM receive share the logical queue; their legal independent cursors need not
be the same physical save pointer. Neither skips an unconsumed prefix on a
mode switch.

Process-owned apply publishes parent and roots, parks Rust, and dispatches BEAM
under the same resident and pid. Explicit isolated Node eval remains separate.
Current forwarding and helper routes are deleted per activated consumer. Graph
copy into a heap and detachment of an owned Rust result remain separately
measured operations.

## Process-op JIT

Broader native execution uses the same root, continuation, effect, and lease
contracts. Measure saved dispatch against helper and publication traffic.
Native code cannot retain a Store-derived pointer across yield, mutation, or
movement. A machine stack is not a parked continuation. See
[`dreamvm-core-jit`](../../crates/dreamvm-core-jit.md) for current native frame
reconstruction.

## Verification

Start a cost probe with an affected real workload, output agreement, and a
small comparison. Choose relevant existing tests for uncertain semantics:
FIFO, lost wake, alias reply/exit ordering, demonitor flush, timeouts, signal
conversion, priority, sequence tracing, self-send, roots, and close.

Add missing coverage when the approach is retained. A marker change needs its
busy-mailbox fixture; an ingress change needs cross-owner arrival and close
controls; a handoff needs the same-pid consumer. Integrated cutover and release
validation follows the [working loop](../../process/loop.md), not a full gate
for every reversible increment.
