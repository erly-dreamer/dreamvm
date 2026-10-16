# 0045: Rust and BEAM execution share one process

Status: Accepted (cutover governed by ADR 0048; planning clarified by ADR 0058)
Date: 2026-08-09

Amends: ADR 0029 (the ordinary Rust import endpoint).

Clarifies: ADR 0043 (resident execution kinds and native attachments).

Relates to: ADR 0033 (fiber suspension), ADR 0041 (execution words and
storage ownership), ADR 0042 (native generation bindings), and the
[Rust and BEAM process convergence design](../design/process/rust-beam-process-convergence.md).

Production replacement follows ADR 0048. Process-owned apply may use inactive
precursors, but opening one same-pid home deletes the corresponding helper and
second-mailbox authority. The old split runtime is not retained as a selector,
shadow, or A/B backend.

Planning amendment: [ADR 0058](0058-deliver-interop-and-performance-together.md)
puts this interop endpoint alongside performance in one delivery sequence.
The semantic handoff remains selected; physical mode encoding and receive
transport are chosen through the first complete interpreted consumer.

## Context

ADR 0029 selected a fresh crash-isolated helper process as the default for
Rust imports. That is the current production behavior for `Node::eval`, plain
typed imports, fiber eval, and native callback apply. DREAM also presents each
native process home as a real BEAM process with its own pid, mailbox, links,
monitors, name, timers, and lifecycle.

Those two contracts do not form a coherent endpoint. If native process `P`
uses an ordinary import and the function executes in helper `H`, then
`self()`, receive, the process dictionary, links, tracing, and failure all
belong to `H`. The operation is a spawn and join, not a function invocation by
`P`. Pooling or retaining `H` can amortize creation while preserving the same
identity error.

Pinned OTP 29 provides the semantic control. Applying an MFA or fun executes
in the applying process. A fun sent from one process to another observes the
receiver as `self()` when the receiver applies it. A local fun retains the
identity of the code generation that created it, while an external
`fun M:F/A` resolves the latest exported code at invocation. Fun creator-pid
metadata has no caller-identity role.

The selected runtime convergence now has the authorities needed to express the
right endpoint: one generation-stamped pid, one resident, one ordered mailbox,
one exclusive `RunLease`, canonical detached `Fragment` ownership, exact
statepoints, process-owned continuations, callable-generation execution
leases, and exact native code-generation bindings. This decision closes how
ordinary Rust-to-BEAM invocation consumes those authorities. It does not claim
that production has adopted them or change the current public API or behavior.

## Decision

### Ordinary invocation is process-owned apply

Ordinary MFA or fun invocation from live native process `P` is a
single-execution-owner, process-owned apply:

```text
P runs Rust -> P runs BEAM target -> P resumes Rust
```

The target executes with the same pid, mailbox, process-local state, lifecycle,
failure domain, resident, and scheduling authority as the Rust continuation.
No companion pid may masquerade as same-process execution. A helper pool,
persistent evaluator, or cached hidden process is not an implementation of
this contract.

Only one execution owner may mutate `P` at a time. Before BEAM dispatch, the
Rust parent publishes every retained value and continuation required for
resume, parks its native attachment, and transfers active execution under the
same process authority. The BEAM child may allocate, collect, yield, trap,
receive, migrate, raise, observe signals, activate tracing, or cross code
generations through ordinary scheduler protocols. The parent resumes only
after the child reaches one exact return, exception, cancellation, or process
terminal.

MFA apply and fun apply use the same re-entry protocol. Generated imports and
source-oriented wrappers select this protocol when they execute from a live
process context. Public API spellings and the default caught-exception surface
remain activation-gate choices, not implied names in this ADR.

### Process call and isolated eval remain distinct

Three operations retain different semantics:

```text
process-owned apply: P executes a BEAM target and resumes P
process call:        P sends a request to Q and awaits Q's reply
isolated eval:       caller creates H, H executes, and H terminates
```

A real call to another process remains a mailbox protocol. It preserves two
pids, independent state, supervision, failure, backpressure, and reply
routing. Same-process apply does not optimize that boundary away.

Explicit isolated evaluation remains a real-process operation. It keeps the
current disposable mailbox, process dictionary, failure identity, and
kill-on-timeout advantages. Its API must disclose isolation. It is not the
ordinary import endpoint for a live native process.

A `Node` is VM and routing authority, not caller identity. Off-VM Rust code
cannot acquire same-process semantics merely by cloning a `Node`. It first
enters an explicitly owned process scope or spawns a process. The resulting
process context is exclusive. OS thread-local discovery is rejected because
tasks and fibers can move, several VMs can coexist, and unrelated work can
share a worker thread.

### One resident has an active mode and optional parked attachment

ADR 0043's exhaustive resident kinds describe durable resident payload and
attachment requirements. They do not require a `RustHost` or `Fiber` process
to stop being that logical process when BEAM becomes its active execution
mode.

One resident may therefore contain:

- exactly one pending or active execution mode, such as Rust, interpreter, or
  generated BEAM execution; and
- at most the process-owned parked native-parent attachment required to resume
  that same process.

The parked attachment is not another resident kind, process, lifecycle,
mailbox, runnable token, or run lease. The selected logical matrix and physical
BEAM indirection are:

```text
ResidentExecution = PendingSpawn(PendingPlan)
                  | Active(ActiveExecution)

ActiveExecution = Taskless
                | Beam {
                      execution: Box<BeamExecution>,
                      parked_parent: Option<ParkedAttachment>,
                  }
                | RustHost(HostAttachmentKey)
                | Fiber(FiberAttachmentKey)

ParkedAttachment = RustHost(HostAttachmentKey)
                 | Fiber(FiberAttachmentKey)
```

`PendingPlan` is post-seat, typed construction authority for one of those same
concrete owners. The BEAM case owns the moved `SpawnIntent`. The Rust-host and
fiber cases own the exact attachment key plus the still-closed activation,
generation, and cleanup baton. The pre-publication `ChildPlan` is consumed
before this state exists. A pending plan is neither an active continuation nor
a generic execution payload.

The keys retain the exact VM, PID, directory, and attachment generation needed
to resolve an opaque scheduler-local payload. `BeamExecution` owns the real
task, interpreter state, async and bounded yielding continuations,
native-recursion state, and later admitted generated or JIT statepoints,
registers, spills, and code binding. It is allocated out of line only when
BEAM execution is attached. Taskless, Rust-host, and fiber residents therefore
pay no fixed maximum BEAM-task payload. Cold physical storage may be shed only
through a transition which preserves the complete semantic execution state.

The union keeps the cases exhaustive and makes concurrent active Rust and BEAM
ownership unrepresentable. `PendingPlan` names one intended legal execution
case without seating partial active authority. An ordinary BEAM resident has
no parked parent. A Rust host or fiber running BEAM carries exactly its own
parked attachment. No other active-mode and attachment combination is legal.

No current runtime owner implements a separate standalone
`NativeContinuation`. Interpreter continuations, bounded yielding BIFs, and
generated or JIT resume state are owned by the real BEAM task. Synchronous and
supervised Rust callbacks are Rust-host attachments, while `NativeFiber` is the
fiber attachment. `Taskless` covers the lifecycle-only case. The exhaustive
matrix therefore has no generic `Native` arm and no uninhabited or placeholder
standalone variant.

Adding a standalone owner later requires another amendment after a real
consumer exists. That packet must select one concrete owned representation and
prove its roots, yield and resume, drop and unwind, terminal action, exact
attachment and resident generations, and Rust-only density. A dead enum arm,
generic parameter, or `dyn` surrogate is not an inactive precursor.

An async future, OS-thread body, stackful fiber, typed service callback, and a
Rust callback entered from BEAM have different parking mechanics. They consume
the same resident and re-entry laws. A pinned thread or fiber attachment may
prevent resident migration while BEAM execution remains schedulable according
to the selected pinned-attachment protocol.

The resident-store topology prototype does not model attachment extraction.
Production must prove exact-generation extraction, joined resident and
attachment unwind recovery, one terminal classification, and finalization of a
thread-affine attachment on its permitted thread. Those obligations remain
part of the C3 switch rather than evidence supplied by the selected arena.

### One ordered mailbox is the only receive authority

The process owns one mailbox, one arrival order, one selective-receive cursor,
one priority-message policy, and one pending-work account across Rust and BEAM
execution. Messages accepted before a mode handoff cannot remain hidden in a
Rust-only channel when BEAM receive begins. Messages cannot be reordered,
duplicated, or re-encoded merely because the active language changes.

The current `TaskBridge` channel is a production bridge, not an endpoint. No
second mailbox or pending-message authority survives convergence.
`process_info`, tracing, limits, close, memory accounting, Rust receive, and
BEAM receive must observe the same logical queue and cursor.

C1 and C2's canonical `Fragment` is the universal representation fallback for
mailbox values. A later measured native-payload optimization is permitted only
as a representation inside the same ordered mailbox entry. It must retain an
exact, infallible canonical projection and every ordinary arrival, trace,
inspection, forwarding, distribution, cleanup, and memory-accounting law. It
cannot become a private lane or a prerequisite for process convergence.

### Handoffs publish exact roots and process state

No process-heap borrow, `TermRef`, raw execution word, arbitrary Rust stack
root, interpreter borrow, machine-stack root, or thread-local scratch reference
crosses a mode handoff. Values retained by parked Rust are owned boundary
values, canonical fragments, resources, or explicit process-owned
continuation roots visible to the unified root inventory.

The handoff publishes the exact continuation, reductions, effect phase,
interrupt state, exception edge, and code binding needed to stop or resume.
Collection and migration see complete roots. A convenient Rust future or
coroutine stack is never treated as an enumerable GC root set.

Process-local state has one resident authority. This includes the dictionary,
current function and stack state, group leader, priority, `trap_exit`, trace
and sequence-trace state, receive markers, kernel-event subscriptions, links,
monitors, aliases, timers, names, and lifecycle status. A native home may cache
a value only behind an exact invalidation or synchronization protocol. BEAM
mutation cannot leave a stale Rust cache when the parent resumes.

### Failure and cancellation preserve one lifecycle

A Rust panic, BEAM exception, process exit, supervisor restart, VM shutdown,
and cancellation operate on one pid and terminalize its authorities exactly
once. A caught apply may materialize a typed Rust error and an uncaught apply
may terminate the process, but the public boundary must select and name that
choice before activation. It cannot rely on a disposable hidden process to
make exceptions safe.

Cancellation never abandons an active same-process child and resumes its
parent. It must do one of the following through a verified transition:

- unwind the child to a declared catch boundary;
- terminalize the whole process;
- wait until the child reaches a terminal while the parent stays unusable; or
- use explicit isolated eval when kill-the-callee semantics are required.

Dropping a reply receiver is not a cancellation protocol. Physical cleanup of
an uninterruptible OS thread or FFI call may finish after the BEAM-visible
process terminal, but it cannot reopen the pid or create another execution
owner.

### Fun invocation follows OTP generation semantics

A received fun is data until process `P` invokes it. Invocation runs as `P`,
not as its sender, creator, or a helper process. Captured values remain
ordinary closure data.

A dormant local fun retains exact generation identity and stale-fun
information, but it pins neither a callable-generation execution lease nor a
native code-binding or artifact lease. Invocation validates the identity and
acquires an exact callable-generation execution lease which proves that the
generation remains callable through child execution, suspension, and parent
resume. Interpreter and feature-off execution use that lease directly.

Only generated execution additionally enters P4. It consumes a `BindingOpen`
when the exact native binding still needs publication and, whether the binding
was new or already published, holds a `CodeBindingLease` joining that
generation to its `TextArtifact` through every active or suspended use.
Artifact or store miss, native refusal, or abandoned binding publication falls
back to the interpreter under the callable-generation lease without leaving a
partial native binding. Invocation after purge follows pinned OTP's stale-fun
exception behavior. An external fun has no captured environment and resolves
the latest export at invocation.

Fun values retain exact VM provenance and arity. A value from another VM cannot
be invoked accidentally through a local process context. Exact `badfun`,
`badarity`, `undef`, stacktrace, reload, purge, and distribution behavior is
settled by pinned OTP differentials.

### Scheduling and density remain product gates

Process-owned apply does not create an unbounded inline escape from the
scheduler. Reductions, signals, timers, tracing, purge, GC, yield, receive,
interrupts, and fairness remain observable and schedulable. Host effects have
explicit admission and completion accounting; arbitrary Rust work is not
retroactively described as reduction-preemptible.

Rust-only processes pay no fixed BEAM heap, register bank, spill, continuation,
or code-binding payload. Mixed processes attach BEAM state lazily and may shed
cold physical storage without losing semantic process state. Production
activation requires matched 10K and 100K Rust-only and mixed-process density
evidence in addition to latency and throughput.

### Restricted realms are separate future authority

A future restricted execution realm may expose a private non-routable
process-shaped owner, limited modules and BIFs, fuel, memory, and declared
effects. It is not the normal process-owned apply API and is not a security
sandbox without the separate-process and OS boundary required by DREAM's trust
model. The ordinary contract does not depend on distribution, a globally named
node, or ambient host authority, leaving that future design open.

## Production activation

This ADR selects the endpoint and constrains C1 through C5. Current production
continues to use fresh helpers and `TaskBridge` where the public documentation
says it does. Public guides, references, generated APIs, and compatibility
surfaces change only in the functional activation series that passes the
[process contract](../design/process/rust-beam-process-convergence.md).

The activation series must close, rather than guess, the remaining public
choices: exclusive context shape, caught versus uncaught import names, process
scope ownership, supported first home, service callback action, and explicit
isolated-eval naming. Those choices cannot weaken the semantic contract above.

## Consequences

- ADR 0029's isolated default remains a truthful current-behavior statement,
  but it is no longer the ordinary live-process import endpoint.
- ADR 0043's one-resident model admits active BEAM execution with a parked
  native parent without creating two resident kinds or two lifecycles.
- C3 must reconcile or delete `TaskBridge` as a mailbox authority before a
  same-pid child can execute `receive`.
- C5's process-owned re-entry is the implementation kernel for MFA and fun
  calls from every eligible native home, not only generated code calling a
  Rust helper.
- Explicit isolated eval and pure-BEAM calls remain controls. The old split
  runtime is not retrofitted solely to create an A/B benchmark with misleading
  semantics.
- A later native-payload tournament may improve local Rust messaging, but C1
  Fragment remains the canonical fallback and one mailbox remains mandatory.
- Public Rust interop behavior does not change until the activation gate and
  public documentation land together.

## Alternatives rejected

- **Retain fresh helpers as the ordinary endpoint.** This preserves the wrong
  pid, mailbox, process-local state, and failure domain.
- **Cache a companion evaluator.** This amortizes lifecycle work but still
  exposes a different process.
- **Add a Rust-only mailbox lane.** This splits ordering, receive,
  introspection, close, and mode-handoff authority.
- **Discover the caller through thread-local state.** This is unsound for
  movable tasks, fibers, nested calls, and multiple VMs.
- **Retrofit same-pid execution onto the split runtime only for comparison.**
  A temporary authority bridge would constrain the converged design and would
  not provide a semantically matched counterfactual.
- **Make pid-less direct evaluation the default.** Ordinary BEAM code depends
  on process identity, roots, reductions, signals, exceptions, and code
  generations. Restricted execution remains a separately named future realm.
