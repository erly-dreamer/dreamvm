# Process placement and owner transfer

Status: Current.

Ordinary execution retains its scheduler-local resident and run lanes.
Explicit scheduler binding and online-set reduction can transfer a complete
BEAM owner between homes. This is owner-granted movement, not general work
stealing. The source never sends a live RunLease or separate Process and Task.

The cross-subsystem contract lives in
[runtime ownership](../runtime-authority-protocols.md#movement-and-supported-scheduler-changes).
This page describes its scheduler consumer. The
[multi-scheduler runtime](multi-scheduler-runtime.md) owns topology and delivery;
the [actor scope](../../crates/dreamvm-core-actor.md) owns the crate boundary.

## Placement and binding

Each scheduler keeps a birth cursor. An ordinary fresh BEAM child selects the
next currently online home; the retained spawn completion freezes that choice
before lifecycle or allocation retries. `{scheduler, N}` selects the explicit
home and stores its binding in the original Process. Zero means unbound.
The accepted range uses the configured total scheduler count, not the online
count. A positive offline target is valid but cannot execute bytecode until
that home is online.

Cross-home birth seats the child at its final target owner. Parent link,
monitor, alias, trace and reply work completes through the original startup
gate before the child's first opcode or pre-entry terminal fanout. A failed
preparation cannot publish an orphan child; cancellation and accepted late
close use that same gate and cleanup ticket. Moving a fresh child's admission
is distinct from moving an already resident process.

`process_flag(scheduler, N)` updates the original Process binding and nominates
its exact PID for owner service when the selected home differs. Nomination is
transport, not ownership. The source rechecks binding, generations, membership
and execution eligibility before withdrawal. Invalid values leave the binding
unchanged. A move to an offline home can park the original caller before the
flag call returns; the continuation resumes only when its target is online.

## Changing the online set

`+S N:M` creates N physical workers with M initially online. Dynamic
`schedulers_online` requests are serialized through one VM owner. Request
activation publishes the target count, then each physical home finishes its
open slot and acknowledges the actual transition. The BIF result waits for
all required acknowledgements, not merely a shared atomic update.

Offline workers continue arrival, timer, finalizer, I/O and control work.
They withhold ordinary bytecode execution. Unbound ordinary BEAM residents,
including pending spawn intents, evacuate to an online home. Explicitly bound
residents keep their original seats and resume when that home returns online.
Native hosts, fibers and unsupported attachments retain their legal home.
An already running slot finishes its original budget and receipts before its
home acknowledges suspension. Retained trace work must settle before an
eligible transfer or acknowledgement can complete.

An offline home cannot acknowledge while its original transfer custody or an
eligible unbound resident remains. Source code for this boundary is
`offline_evacuation.rs` and
`process_kernel/kernel/owner_transfer.rs` in `dreamvm-sched`.

## Eligibility and quiescence

The production transfer consumer admits ordinary BEAM tasks without a parked
process-apply parent, and pending BEAM spawn plans. A taskless body, RustHost,
Fiber or callback-parent chain is not made movable merely because it has a PID.
Explicit rebinding requires the exact destination; ordinary evacuation selects
unbound residents only.

The source must own a parked or queued seat with no active lease or unresolved
recovery. Receive-trace publication can delay withdrawal. Complete Process,
Task, heap, terminal and startup state undergo their original typed storage
preparation and root admission. Scheduler-local timers and committed outbound
work join the transfer boundary. Eligibility is therefore stronger than a
status check or a Send marker.

Final-thread attachments retain their legal destruction thread. General
attachment mobility, NUMA policy and idle-demand load balancing are separate
open choices, not implied by support for scheduler changes.

## Transfer transaction

The source prepares transport, reply, heap/semantic forwarding and inverse
rollback capacity before relinquishing execution. It reconciles the current
arrival owner and prepares the ingress transfer fence. Committed distribution
output leaves through its original owner before handoff.

Withdrawal retains the original stable source slot as nonrunnable Migrating
membership. The complete body enters one move-only flight; the source retains
an allocation-free inverse and continues servicing other residents. Pending
locators remain indexed but cannot operate on the absent body. No second
withdrawal can take that seat.

Destination preparation validates the exact VM, resident, route, binding and
transfer identity. It seats the complete owner, installs transferred roots,
timers and pending work, publishes the new route and restamps the original
arrival claim before execution becomes eligible. Only the exact accepted
acknowledgement releases the source placeholder. Route epoch changes cannot
be substituted by a numeric home override.

Refusal keeps the original flight or exact destination-installed custody.
Source rollback restores its original body, arrival route, pending locators
and queue seat using the preadmitted inverse. Channel delivery, acknowledgement
and source restoration are distinct transitions; a notification alone proves
none of them. Halt cancels unstarted nominations and arbitrates prepared
publication through its shared authority. Retirement and callbacks do not run
under that halt guard.

The ordinary run path still uses a thread-bound borrowing RunLease with no
shared ownership handoff. Movement occurs outside every execution loan.
Generation exhaustion selects the existing system-limit terminal before wrap;
it cannot silently reuse a route generation.

## Arrival and ordering

BEAM requires one sender's signals to one target to preserve send order;
unrelated senders have no global wall-clock order. Transfer consumes the
original ingress fence and preserves accepted arrival ownership before a new
home executes or opens a changed direct-delivery path. It does not require
unrelated sender lanes to become globally empty.

Stale notices re-resolve their exact route rather than apply to a guessed home.
Replies and pending operations keep their original generation and ingress
identity. Timers and other old-home work retain their forwarding or cancellation
receipt until the new owner is established. Accepted input cannot disappear
because a source slot is temporarily empty.

Applied VM quiescence is a separate fence. Each source scheduler advances its
cross-home activity generation; the final participant snapshots the complete
vector while holding the acknowledgement mutex. Work routed during settling
forces another round. A marker consumed before its resident effects settle is
not a completed fence, and neither this fence nor an empty run queue replaces
the resident's transfer receipt.

## Verification and limits

Source ownership and rollback laws live with `ResidentStore` and the kernel's
owner-transfer tests. `schedulers_online_park` covers online readback,
physical offline service, evacuation, explicit binding with original roots
and continuation, invalid binding, offline-bound suspension, parked Fiber
ancestry refusal and halt during nomination. Cross-scheduler signal/timer and
pinned-residency suites cover actual delivery and owner observations.

Use pinned-OTP real BEAM probes for scheduler ID, bound/unbound and online-set
behavior. Test rollback and allocation refusal independently of successful
placement. A fresh-child test cannot prove complete resident transfer.
Bounded Loom models prove only their modeled routing, wake and generation
races; historical shadow layouts do not qualify the current transfer consumer.

The runtime does not automatically rebalance ordinary residents by queue depth
or steal sibling tokens. Optional balancing, wider attachment transfer and
physical locality remain subject to real consumers and the
[continuation plan](../../plans/runtime-architecture-continuation.md).
