# One process across Rust and BEAM

Status: Current process contract.
Same-pid owned MFA and fun application is public behavior for native process
homes and serialized services. Shared shipping evidence remains in the
[runtime delivery plan](../../plans/runtime-architecture-ceiling-removal.md).

## Outcome and current boundary

One DREAM process alternates between Rust and BEAM without changing pid,
mailbox, lifecycle, failure domain, or scheduler semantics. Rust and BEAM can
call each other while exact roots, effects, exceptions, and code lifetime remain
visible to the runtime. The [runtime delivery plan](../../plans/runtime-architecture-ceiling-removal.md)
gives this work and performance equal shipping priority.

Async, Thread, and Fiber homes run owned MFA and fun applications as their
original process. Typed and raw services serialize the same operations with
service state and reply ownership retained. Process-context imports use that
application boundary; Node-level isolated eval remains a separate caller.
`Node::with_process` supplies one real caller for borrowed external Rust work.
Unread values stay in the original resident mailbox across Rust and BEAM
execution. See the current [process-home reference](../../reference/rust-sdk/process-homes.md)
and [ProcessHome mailbox design](process-home-mailbox.md) for the supported
public operations and receive contract.

## Semantic operations

| Operation | Caller identity | Communication and lifetime |
| --- | --- | --- |
| Process-owned apply | P runs Rust, BEAM, then Rust | One process, direct argument/result or exception boundary |
| Process call | P sends to Q | Two independent processes, ordinary request/reply protocol |
| Isolated eval | An explicit helper H | Separate mailbox, dictionary, exit, and cancellation |

A live native process uses process-owned apply for ordinary MFA and fun
invocation. A gen_server call is still a call to another process. Explicit
isolated eval stays useful for disposable state and kill-on-timeout behavior.
A wrapper never silently switches these semantics based on cache, input size,
timeout, or native home.

Node is VM access and routing authority, not caller identity. Off-VM Rust first
enters an explicit process scope or spawns a process before same-pid apply.
Generated imports consume the resulting exclusive context. They do not discover
a permanent caller through a global or OS thread-local variable.

## Identity and exclusive execution

A process has one VM domain, pid, and directory generation. Home, route,
attachment, storage, and code epochs qualify authority but are not new pids.
Links, monitors, aliases, names, timers, group leader, dictionary, tracing, and
exit belong to that identity throughout nested mixed-language execution.

One resident owns the process and one active execution mode may progress.
Control work may fold signals, inspect, or close the resident while external
Rust runs; it cannot run a second user continuation for that pid. A parked
native parent is not another process, mailbox, run token, or execution owner.

The physical mode representation remains small and lazy. BEAM execution is
attached only when needed. A Rust process which never invokes BEAM owns no
placeholder interpreter state or maximum native frame. Existing RunLease and
attachment owners are the starting implementation; private layout may change
when a complete consumer establishes a better choice.

## Process-owned apply transition

```text
Rust active
  -> publish owned parent and arguments
  -> Rust parent parked, BEAM child active
  -> child return, exception, cancellation, or process terminal
  -> consume one outcome and resume a legal Rust parent
```

Publication is all or nothing. No child runs with partially installed arguments
or a parent whose terminal and cleanup are unowned. The exclusive process
context is unavailable to the parent while the child runs.

The child uses ordinary process dispatch. It may receive, allocate, collect,
yield, trap, observe signals, activate tracing, or call Rust again. Movement,
when supported, transfers the whole legal resident and honors attachment
pinning. Interpreted child execution does not require a native artifact.

Return and caught exception are materialized before parent resume. Resume
revalidates process lifecycle, attachment, storage, tracing, interrupt, and any
required code generation. A dead or closed parent cannot resume. A tail
optimization cannot silently consume the parent or change exception policy.

Nested calls use the same process-owned continuation and terminal contract.
Do not add a separate native parent stack or a generic standalone continuation
owner without a real consumer and complete root/lifecycle evidence.

## One ordered mailbox

One logical mailbox owns ordinary messages, priority messages, signal ordering,
receive markers and positions, deadlines, pending limits, trace metadata, and
close disposition. Rust receive and BEAM receive are consumers of it under the
exclusive active mode. They cannot consume concurrently.

Unread mail remains observable through standard process-info and Rust summary
regardless of mode. Messages accepted during either mode enter the same arrival
order. A mode change does not skip unconsumed prefixes or reconstruct order
from a pending-message counter.

The current resident Inbox is the implementation control. A different backing
or bounded delivery capability may be selected with complete ownership and
ordering evidence. One logical mailbox does not require a second value channel
or a scheduler request/reply per scalar receive.

A readiness notification contains no unread values and owns no receive result.
After a committed take, an independent delivery may cross to Rust; it is no
longer unread mail. Cancellation and abandonment follow the chosen explicit
receive contract. There is no hidden prefetched batch waiting for later Rust
receives.

## Terms, roots, and statepoints

Use the existing inert ExecutionWord, explicit process heap, canonical
Fragment, and exact external owners. Public Rust retains owned application
values, resources, or OwnedTerm boundary values. Borrowed TermRef and mutable
heap views are lexical.

Before a child can move or suspend, every retained process word belongs to the
complete typed root inventory. No arbitrary future, coroutine, fiber, or OS
stack is inferred as a root set. No RunLease, raw register address, machine
frame, thread-local scratch, or heap borrow crosses the handoff.

Current heap-copy ingress remains a valid control. Canonical immutable backing
and integration can change without inventing owning terms in execution slots.
Changing storage requires preserving provenance, roots, aliasing, external
leases, failure, memory accounting, and retirement. It does not change the
same-pid semantics.

A parent record retains the owned arguments, continuation, result conversion,
exception policy, exact roots, reductions, interrupt and trace state, committed
effect phase, attachment identity, and one terminal. A generated parent also
retains the exact binding lease required by its descriptor. An interpreted or
Rust parent does not manufacture native text authority.

The [native statepoint design](../native/native-statepoint-kernel.md) supplies
the logical reconstruction contract. Physical publication can be optimized at
bounded leaves. General reentry publishes the parent and unwinds before child
dispatch; a cheap leaf does not make arbitrary bytecode non-suspending.

## Process-local state

One resident authority owns dictionary, current function and frames, group
leader, priority, trap_exit, heap flags, links, monitors, aliases, names,
timers, receive state, tracing, sequence tracing, and kernel subscriptions.
Mode-specific caches must refresh after a relevant mutation or disappear.
Do not synchronize two permanent sources of truth at every operation.

Introspection uses exact resident authority or a declared immutable snapshot.
An opaque Rust stack cannot fabricate BEAM frames. Nested parents retain enough
logical state to reconstruct the observable stack and exception correctly.

## MFA and fun lifetime

MFA and external fun apply resolve current code through ordinary dispatch.
Local fun apply uses the existing logical fun identity and exact callable
record rules, including captured roots, identical-byte reload, old code, and
purge. Creator-pid metadata is not caller identity.

Invocation validates provenance and arity, resolves current first (including
identical-byte reload), and considers old only when distinct current code does
not own the logical entry. The structural execution owner acquires the exact
callable-generation lease and keeps it through yield, exception, and parent
resume. A native miss uses the interpreter under that lease without publishing
a partial native binding. Missing/stale targets, badfun, badarity, and undef
retain pinned-OTP behavior.

A dormant fun is not an activation or native binding lease. Actual invocation
acquires the required callable authority. A generated activation or parked
parent owns its CodeBindingLease; native text is VM-local service-owned and
code-server generation lifecycle remains separate. Shared bytes do not merge
VMs or current/old generations.

Same-VM transfer executes as the applying pid. Known-source cross-VM use and
distribution-decoded funs need their distinct provenance and receiver-side
dispatch controls; neither gains authority from a creator pid or shared bytes.

## Native homes

| Home | Active Rust ownership | Apply and terminal rule |
| --- | --- | --- |
| Async task | One future and exclusive process context | Stop polling the body while its child runs; dropping a call cannot orphan the child |
| Admitted thread | One thread-affine body | Park for the child; no heap borrow survives; final destruction stays on the admitted thread |
| Fiber | One cooperative stack | Publish owned values before park; do not scan the stack for roots |
| Typed or raw hosted service | One serialized callback | Preserve state, reply continuation, and unmatched-mail behavior; no second stateful callback while its child is active |
| Scheduler-native specialist | Continuation inside the real task | Publish the same parent before general reentry; do not create another caller |
| Process-aware BIF | The calling BEAM task | General reentry publishes and unwinds; a bounded leaf needs separately established effect and lifetime facts |

Arbitrary Rust and FFI work is not made preemptible. Process exit may become
visible before a blocked body returns; that body has no right to resume a
child or issue new process effects afterward. Resident cleanup and shared
terminal lifetime do not rely on the body polling an acknowledgement.
Thread permits and thread-affine resource teardown still follow actual body
lifetime; they cannot be returned early to hide a live thread.

Native-only builds have no BEAM executor and return an explicit unavailable
outcome for apply. They retain the same process and mailbox semantics without
paying fixed BEAM execution storage.

## External process scope

An external Rust caller can create a reusable process scope instead of creating
an isolated helper for each call. The scope owns one VM-bound pid and mailbox
for its entire lifetime and lends one exclusive execution context to its body.
Lazy BEAM state attaches to that pid on first use. Normal return, panic,
cancellation, owner drop, and VM stop terminalize that same process once.

Generated imports derive context from the explicit scope. A convenience binding
may be exactly nested inside it, but cannot escape or become permanent ambient
caller discovery. Cloneable addresses permit sending, not concurrent execution.
Context and owned fun provenance reject accidental cross-VM use. API names and
caught/uncaught defaults are selected with public activation.

## Failure, exception, and cancellation

An apply has exactly one terminal: return, raise to parent, parent unwind, or
process terminal. Cancellation cannot resume the parent while the child remains
active. The implementation may perform a verified cooperative unwind, wait for
the child terminal, or close the process according to the published API.
Isolated eval remains available when cancellation must affect only a callee.

Caught exceptions retain class, reason, and stack. Uncaught exceptions use
ordinary process propagation. Rust panic is contained by the supported native
boundary and exits the same process with the existing rust_panic contract.
No effect is replayed after an exception or deoptimization.

Close races with publication and completion under the same lifecycle owner.
Unread mail, prepared roots, owned outcomes, resource callbacks, and parents
retire once. External completion cells may safely outlive the resident; they
cannot keep it alive solely to wait for user acknowledgement.

## Fairness, calls, and observability

BEAM children charge reductions, poll interrupts, yield, receive, and trap
normally. An uninterrupted native region has a verified bound between required
observations. Host effects preserve sender-target order, explicit admission,
completion, and cancellation. Rust body code and user Decode run outside
mutable resident/term borrows.

Calls and registry callbacks originate as the actual process. Global/via
resolution uses process-owned apply followed by the ordinary process protocol.
Supervision ancestry, process-info, pending limits, trace events, and monitor
outcomes remain coherent across modes.

In particular, reply aliases, monitors, sequence tracing, and resolution failure
belong to the caller pid. Native homes cannot fall back to Node's off-VM caller
for these operations. Hosted-service activation also closes inherited group
leader, promised proc_lib ancestry, init acknowledgement, failed-start cleanup,
crash reports, and restart with fresh identity and attachment.

During a child call, process-info observes the active BEAM function and logical
stack while the Rust parent is parked. Rust-active status and current_function
need a documented additive presentation; do not invent a BEAM frame. Dictionary,
memory, trace, and exit remain coherent in either mode. The implementation can
use exact immutable snapshots without duplicating permanent process state.

## Current implementation and physical follow-ups

Supported process homes and serialized services use the selected exclusive
context, receive cancellation, wait transport and parked-parent owners. Their
current contracts remain the control for changes to parent encoding or bounded
storage growth. Such changes must not create a helper pid, second unread queue,
hidden borrowed root, fixed full frame, abandoned child, or ambient caller
discovery.

Later mailbox backing, payload retention, movement, and generated execution
reuse the same semantic contract. Their physical choice is made when a real
operation and measurements establish its value.
