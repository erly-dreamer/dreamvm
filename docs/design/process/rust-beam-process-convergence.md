# Rust and BEAM process convergence

Status: normative target selected by
[ADR 0045](../../decisions/0045-rust-and-beam-execution-share-one-process.md).
Production has not adopted this behavior.

## Purpose

This design defines how one DREAM process alternates between Rust and BEAM
execution without changing pid, mailbox, lifecycle, failure domain, or
scheduler semantics. It is the semantic contract consumed by the
[implementation plan](../../plans/rust-beam-process-convergence.md), C1 through
C5 of the
[runtime architecture plan](../../plans/runtime-architecture-ceiling-removal.md),
and later public API activation.

The contract applies to trusted code inside DREAM's current in-process trust
model. It does not create a hostile-tenant sandbox, make arbitrary Rust
preemptible, or make a VM handle into process identity.

Normative statements use "must" and "cannot". Names for future Rust types and
methods remain deliberately open unless an accepted ADR already owns them.

## Semantic operations

Three operations remain distinct:

| Operation | Identity | Communication | Lifetime |
| --- | --- | --- | --- |
| Process-owned apply | `P` runs Rust, then the BEAM target, then Rust | Direct argument, result, or exception boundary | One process `P` |
| Process call | `P` sends to `Q`, then receives a reply or failure | Ordinary mailbox protocol | Two independent processes |
| Isolated eval | An off-VM caller or `P` creates helper `H` | Explicit completion route | Disposable process `H` |

Ordinary MFA and fun invocation from a live native process uses process-owned
apply. Calls to `gen_server`, registries, or another pid remain real process
calls. Explicit isolated eval retains a helper process and its independent
mailbox and failure domain.

The distinction is semantic, not a performance hint. A function wrapper cannot
silently change among these operations based on timeout, target size, cache
state, or which process home called it.

## Verified current mismatch

The selected endpoint differs from production today:

- `HostOp::Eval`, `HostOp::ApplyMfaNative`, and
  `HostOp::ApplyFunNative` reach
  `Scheduler::spawn_apply_trampoline` in
  `crates/dreamvm-sched/src/run_loop/drain.rs`. That function creates a real
  transient process and routes its terminal result out of band.
- `dreamvm-fiber::Fiber` records `Desire::Eval`, parks, and later receives a
  transient apply result. The target does not execute as the fiber pid.
- async and thread homes install `TaskBridge`. It removes a term from the
  process inbox, detaches it, and forwards it to a Rust channel. A
  `PendingMessageTracker` counts forwarded but unconsumed work separately.
- BEAM `process_info(P, message_queue_len)` reads only
  `Process::inbox.message_len()`. Rust-facing `ProcessSummary` separately
  exposes total pending work, so standard mailbox introspection can miss a
  message already forwarded to a native channel.
- async and thread sends are exact-pid effects, but `global` and `via`
  resolution are rejected because those callbacks need BEAM execution. Fiber
  resolution currently uses transient apply.
- `NativeCallbackHandle::apply` and `apply_fun` document that dropping the
  future leaves the transient apply running and discards its result. That is
  safe only because the helper owns a separate lifecycle.
- `Process` owns much of the pid state, including links, monitors, group
  leader, flags, tracing, and the inbox. Interpreter execution owns the active
  dictionary, current function, frames, and other execution state. Native
  contexts also cache values such as `trap_exit` and kernel-event masks.

These facts remain current until a production activation series deletes the
named bridges. This design does not relabel them as same-process behavior.

## One process authority

### Identity

A live process has one exact identity tuple:

```text
VM domain + pid + directory generation
```

Route epoch, scheduler home, and active execution mode are authority or
placement fields. A future 5c attachment generation would also be such a
field. None is observable process identity. Every process-owned apply validates
the exact identity before publishing its parent and again before resuming it.

For native process `P`:

- Rust `self_pid()` and BEAM `self()` identify `P`;
- links, monitors, aliases, timers, names, group leader, tracing, and exit
  consequences remain attached to `P`;
- a nested BEAM to Rust to BEAM path never invents another pid; and
- process close consumes Rust and BEAM execution authority once.

A `Node` owns VM access, routing, code loading, off-VM calls, and lifecycle
control. It does not identify a caller. A process operation invoked through a
`Node` is either explicitly off-VM, explicitly isolated, or rejected until the
caller supplies an exact process context.

### Resident, active mode, and native attachment

ADR 0043 selects one scheduler-local resident and one `RunLease`. Process
convergence adds two orthogonal facts inside that one resident:

```text
ResidentBody {
    one process lifecycle and mailbox
    one pending plan or active execution mode
}
```

The resident `PendingPlan` is post-seat construction authority. A BEAM plan
owns its moved `SpawnIntent`. A Rust-host or fiber plan owns the exact
attachment key plus its still-closed activation, generation, and cleanup
baton. The pre-publication `ChildPlan` is consumed before seating and never
becomes resident state.

The active mode is the semantic continuation currently allowed to make
progress. It is one Rust-host attachment, one fiber attachment, or one real
BEAM task carrying interpreted or generated execution. A taskless resident has
no active continuation. `RustHost` and `Fiber` in ADR 0043 classify durable
resident payload and pinning requirements. Production has no parked-parent
attachment alongside an active BEAM task. A same-pid apply design must put its
parent continuation in process-owned execution state or introduce a fresh
concrete owner with complete root and terminal evidence.

ADR 0043 selects a stable indexed resident slot plus one lazy out-of-line body.
The production execution and attachment unions must make these invalid states
unrepresentable or fail closed:

- Rust and BEAM user continuations active concurrently;
- a child with more than one parent continuation;
- an active child with no unique completion terminal;
- a parent continuation outside the Task and resident lifecycle ledger; or
- a queue-membership token coexisting with an active `RunLease`.

There is no current standalone native-continuation owner. Interpreter,
generated, JIT, async, native-recursion, and bounded yielding-BIF continuations
remain in the BEAM task; supervised callbacks are Rust-host attachments;
stackful execution is the fiber attachment. Adding another active mode
requires a fresh concrete owner, not a generic or dead enum arm, and its own
roots, yield, unwind, terminal, generation, and density evidence.

Resident control work may continue while a Rust continuation is active. Signal
folding, close, inspection, and scheduler-owned effects still require exact
owner authority. They cannot poll or resume the Rust body concurrently after
that body has published a BEAM child.

### Process-owned apply transition

The abstract transition is:

```text
RustActive
  -> ParentPublishing
  -> BeamActive(parent parked)
  -> ParentReady(result | exception)
  -> RustActive

RustActive | ParentPublishing | BeamActive | ParentReady
  -> ProcessClosing
  -> ProcessDead
```

`ParentPublishing` consumes the exclusive process context for the call. It
materializes owned arguments, the parent continuation, roots, effect phase,
exception policy, and exact completion terminal before child dispatch. No BEAM
code runs if publication fails.

`BeamActive` uses ordinary process dispatch. Yield and receive may release the
current scheduler lease and publish the complete resident. Migration moves the
resident only when its attachment policy permits it. A thread-affine parent
may pin the resident without allowing the parked thread to execute the child.

`ParentReady` exists only after child return or caught exception is fully
materialized in process-owned storage. Resume revalidates process, resident,
attachment, code, interrupt, tracing, and lifecycle generations. If resume is
no longer legal, the interpreter or close protocol consumes the outcome.

A tail call from Rust into BEAM is still represented as a process-owned child
unless a later API explicitly consumes the Rust parent. A machine-stack tail
optimization cannot change lifecycle or exception semantics.

## One ordered mailbox

### Mailbox authority

One resident owns:

- the arrival-ordered message and signal queue;
- the priority-message prefix and signal priority rules;
- the selective-receive save position and receive markers;
- receive timeout and wake state;
- pending-work limits and counts;
- tracing and sequence-trace metadata associated with arrivals; and
- close-time disposition and memory accounting.

Rust receive and BEAM receive are two consumers of this queue. They cannot
consume concurrently because there is one active execution mode. A mode switch
does not reset the save position, hide already accepted messages, or give a
different meaning to priority entries.

Before BEAM starts, every earlier message which Rust has not consumed must
remain visible in its original queue position. Before Rust resumes, every
message the BEAM child did not consume remains visible in the same order.
Messages accepted during either mode join the same arrival authority.

### TaskBridge deletion condition

The current async and thread channel can remain only as temporary transport
while production behavior is unchanged. It cannot remain a message owner after
same-pid apply activates.

The converged implementation may:

- let Rust receive pop directly from the resident under an exact receive
  operation;
- keep a reversible process-owned delivery cursor whose unconsumed entry never
  leaves mailbox authority; or
- send only a readiness notification to a native attachment.

It cannot remove an entry into an opaque Rust channel and later reconstruct
ordering from counters. `PendingMessageTracker` is observation, not a queue or
reconciliation proof.

Standard `process_info(P, messages)` and `message_queue_len`, Rust process
summary, pending limits, trace receive events, and close must all observe the
same logical entries. A representation may avoid materializing message values
for an insensitive length query, but it cannot omit entries based on active
execution mode.

### Canonical Fragment and later native payloads

C1 and C2's move-only `Fragment` is the universal transferable graph. It is the
canonical fallback for every sender, receiver home, BEAM mode, trace,
inspection, forwarding path, and distribution path.

A later native-payload tournament may place an erased Rust value or cached
decode beside the Fragment projection in one mailbox entry. That candidate
must prove:

- one arrival and selective-receive position;
- an exact canonical projection before successful admission, or a structural
  proof that later projection cannot fail or panic;
- correct behavior when the receiver changes to BEAM mode;
- ordinary trace, `process_info`, forwarding, remote-send, mismatch, and drop
  behavior; and
- no second queue, wake, pending limit, or memory ledger.

The tournament cannot delay canonical Fragment convergence or make typed
native delivery a condition for the first process-owned apply vertical.

## Terms, roots, and statepoints

### Boundary values

Under the required heap-only 5b contract, arguments are copied into values
owned by the process heap before parent publication. Results and caught
exceptions are likewise copied into that heap before parent resume. A
canonical `Fragment` may own a graph at the detached boundary, but 5b consumes
it through heap copy rather than retaining it as an attached resident owner.
The accepted resident carriers are:

- process heap roots owned by the resident;
- public owned boundary values converted deliberately at the handoff;
- resources and external payloads with exact VM and lifetime leases; and
- compact process-owned continuation roots named by `RootInventory`.

An attached `Fragment` carrier may be added only if a separate future 5c
decision selects and proves its schema, clocks, quiescence, retirement, reuse,
layout, and density. It is not a required 5b convergence mechanism.

The following cannot cross the handoff:

- `TermRef` or another borrowed public view;
- a pointer or borrow into a mutable process heap;
- a live `ExecutionState` or `RunLease` borrow;
- a raw X, Y, stack, spill, or machine-frame address;
- an arbitrary Rust future, coroutine, fiber, or OS stack treated as a GC root
  set; or
- thread-local scratch or implicit VM context.

Rust may retain ordinary Rust values that contain no hidden BEAM borrow. A
future process-context type must make the distinction explicit and remain
exclusive across an apply.

### Parent publication

The 5b parent publication record includes:

- exact process, resident, activation, and selected term-storage generations;
- the requested MFA or fun and validated arity;
- owned argument roots and the declared result conversion;
- caught or uncaught exception policy and exceptional continuation;
- reduction and interrupt ledgers;
- committed-effect phase;
- tracing and observability epochs;
- exact active code binding when the parent is generated; and
- one completion terminal.

A future 5c parent schema may add an exact attachment generation only after
that independent decision exists.

Publication is all or nothing. Child dispatch cannot observe partially moved
arguments or a parent whose cleanup owner is still outside the resident.

The C5 statepoint verifier proves every parent root and resume value. Forced
moving GC, child yield, migration, exception, tracing takeover, and interpreter
fallback must all reconstruct the parent without relying on a machine frame.

## Process-local state

One resident authority owns every observable process-local field. Physical hot
and cold splits remain allowed, but a field cannot have independent Rust and
BEAM truth.

| State | Endpoint authority and handoff law |
| --- | --- |
| PID, lifecycle, status | Directory and resident generations name one process; mode is subordinate to lifecycle |
| Mailbox and receive state | One ordered resident queue and cursor across both modes |
| Dictionary | Lazy process-owned state survives Rust and BEAM alternation and disappears only at process exit |
| Current function, frames, stacktrace | Active mode publishes a coherent process view; process-owned parent continuations remain reconstructible |
| `trap_exit`, priority, sensitive, heap flags | One resident value; native caches refresh by generation or are removed |
| Group leader and IO | One inherited resident identity used by both modes |
| Links, monitors, aliases, names, timers | Existing process relationships and terminals continue across apply |
| Trace and sequence trace | One resident state; child execution emits as `P` and observes takeover boundaries |
| Receive markers and kernel subscriptions | One mode-safe state; a cached native mask cannot hide a BEAM mutation |
| Reductions and interrupts | Child charges ordinary reductions; parent resume retains the combined ledger |
| Memory and roots | One complete resident, attachment, Fragment, and native-state accounting packet |

Some native-only values have no OTP equivalent. Their Rust API may remain an
additive extension, but `process_info`, crash reports, traces, and lifecycle
state must be internally coherent. Exact presentation of a Rust-active
`current_function` is an activation gate. Returning a plausible BEAM frame
which is not active is not acceptable.

## MFA and fun invocation

### MFA

An ordinary process-owned MFA apply resolves its target at child-dispatch
linearization under the VM's current code state. Static generated wrappers and
dynamic MFA values share the same process transition. Missing modules,
exports, native targets, arity errors, autoload, and `undef` follow the pinned
OTP and boot-mode rules already owned by code loading.

Resolution does not mint a process. A target which suspends remains the same
process. A callback into a real service is different: the current process sends
the service a message and waits through the process-call protocol.

### Local fun

A local fun owns captured values, callable arity, VM provenance, module
identity, and logical ErlFunEntry identity. It does not own an exact CodeServer
generation. Holding it does not execute code and pins neither a
callable-generation execution lease nor a native code-binding or artifact
lease. The fun term never retains an `Arc<TextArtifact>` or another
physical-text owner. Cloning or dropping a dormant fun therefore changes no
lease count. Calling it performs these steps:

1. validate VM provenance and arity;
2. resolve current first, including identical-byte reload, and consult old only
   when a distinct current does not own the logical identity;
3. acquire an exact callable-generation execution lease from the selected
   CodeServer record;
4. run interpreter or feature-off execution directly under that lease, or
   enter P4 only for generated execution;
5. for generated execution, consume a `BindingOpen` when publication is still
   needed and acquire a `CodeBindingLease` joining the same generation to its
   `TextArtifact`;
6. publish the parent and run the child as the applying pid; and
7. retain the callable-generation lease, plus the native binding lease when
   generated, across yield, migration, exception, and parent resume.

If no current or old record owns the logical identity, invocation raises the
pinned OTP stale-fun exception. Identical-byte current code is intentionally a
match, not a distinct callable record for this logical entry.
Artifact or store miss, native refusal, or abandoned P4 publication falls back
to the interpreter under the callable-generation lease without a partial
native binding.

### External fun

An external `fun M:F/A` has no captured environment or local-generation
binding. Invocation resolves the latest exported code. Missing or unexported
targets follow OTP `undef` behavior. Reload between fun creation and invocation
therefore intentionally changes the target.

### Higher-order provenance

A fun sent from `Q` to `P` executes as `P` when `P` invokes it. Its captured
creator pid, if any, remains ordinary data. OTP 29's local-fun `pid` metadata is
normalized to the local init process and grants no execution identity.

The differential matrix must cover `badfun`, `badarity`, `undef`, captured
values, nested calls, stacktraces, reload, soft purge, hard purge,
distribution, missing code, and cross-VM rejection.

## Native process homes

The semantic target is common, while suspension and finalization differ.

### Async task

The future owns the exclusive process context while Rust is active. Starting an
apply consumes that context into a call future and stops polling the process
body until the child terminal is available. Tokio may run unrelated tasks but
cannot poll a second continuation for this pid. The mailbox remains resident;
the task receives readiness, not ownership of removed entries.

Dropping the call future cannot discard an active child. Owner-scope drop uses
the selected cancellation or process-terminal protocol.

### OS thread

The admitted thread parks while the BEAM child runs. The parked attachment may
pin resident movement and must retain its final-thread destruction law. The
thread does not execute the child or retain process-heap borrows while blocked.
Process exit can become BEAM-visible before an uninterruptible host call or FFI
returns, but no parent resumes afterward.

### Stackful fiber

The fiber already has an explicit park boundary. Its current `Desire::Eval`
creates a transient helper; convergence changes that desire into exact-pid
parent publication. The fiber stack remains opaque and cannot be scanned for
BEAM roots. All retained BEAM values are owned before park. Poll and final drop
stay on the permitted thread.

### Erly-hosted typed or raw service

One callback is the process's active Rust mode. A suspending apply parks that
callback and preserves service serialization. The host loop cannot accept a
second callback which mutates the same process state while the BEAM child is
active. A generic detached `defer` operation is not automatically a
same-process continuation.

Calls made by the service to another service remain mailbox protocols. Replies,
monitor failures, timeout, and cancellation use the service pid as caller.

### BEAM-task native specialist and BIF callback

A normal BIF already runs in its BEAM caller and has no second pid. A
non-suspending leaf apply may use a separately proven optimization, but general
re-entry publishes the parent and unwinds before child dispatch. The
in-scheduler specialist remains continuation state inside the real BEAM task
and follows the same rule when arbitrary BEAM code can yield, collect, or
raise.

### Rust-only process

A native-only build has no BEAM engine and returns a typed unavailable result
for BEAM execution. The resident does not allocate placeholder interpreter
state. Enabling BEAM capability later in another build does not add a fixed
BEAM payload to a Rust-only process which never invokes it.

## External process scopes

Off-VM Rust code needs an explicit ownership boundary that creates one real
process before same-process apply. The final API name is unresolved, but the
scope contract is fixed:

- one VM-bound pid and mailbox exist for the scope's complete lifetime;
- the body receives one exclusive process context;
- lazy BEAM state attaches to that pid on first use;
- panic, normal return, cancellation, VM stop, and owner drop have one exact
  process terminal;
- context and owned fun values cannot migrate to another VM accidentally; and
- nested generated imports derive the exact context without hidden permanent
  callers.

Task-local convenience may be generated inside the explicit scope if it is
exactly nested and cannot escape. OS thread-local or process-global discovery
is forbidden. Cloned addresses remain fine for sending; cloned execution
contexts are not.

## Failure, exception, and cancellation

### Rust panic and normal return

Supported native process boundaries continue to catch Rust unwind and
terminalize the process with the documented `{rust_panic, Message}` reason.
Links, monitors, supervisors, resources, mailbox state, parked BEAM state, and
the native attachment observe one exit. Normal Rust-body return exits the same
pid `normal`.

This contract does not contain abort, memory corruption, fatal signals, or
unsafe FFI faults in-process.

### BEAM exception

The handoff declares one of two explicit edges:

- a caught edge materializes class, reason, and stacktrace for Rust; or
- an uncaught edge continues ordinary process exception propagation.

The activation package selects generated API defaults and names. Both edges
use the same pid and exact stack reconstruction. A caught edge is a boundary
operation, not a helper-process exit disguised as a return value.

### Cancellation and exit races

Each begun apply reaches exactly one terminal:

```text
returned | raised-to-parent | parent-unwound | process-terminal
```

Cancellation may request a verified unwind, terminalize the process, or wait
for the child terminal. The parent cannot resume while the child remains
active. A signal or supervisor exit racing child completion is ordered by the
resident effect and lifecycle protocol; neither result nor terminal can be
consumed twice.

Explicit isolated eval remains the control when dropping or timing out must
kill only the callee.

## Calls, registries, supervision, and observability

### Caller identity and registry callbacks

Every native home needs process-owned send and call operations. A process call
originating in `P` uses `P` for reply alias, monitoring, sequence tracing, and
failure. It cannot fall back to `Node`'s synthetic off-VM caller.

`global` and `via` resolution execute their BEAM callbacks through
process-owned apply when initiated by a live process. The resulting send or
call remains an ordinary mailbox protocol to the resolved target. Resolution
failure and cancellation retain `P`'s lifecycle.

### Supervision ancestry

Native processes already have pid, links, monitors, names, init
acknowledgement, and restart behavior. The complete real-process claim also
requires one coherent group-leader and ancestry story:

- parent and group-leader inheritance at spawn;
- `proc_lib` ancestor metadata where the selected home promises that shape;
- initial call and current function reporting;
- init acknowledgement and failed-start cleanup;
- crash report identity and dictionary visibility; and
- restart with fresh pid generation, mailbox, attachment, and lazy BEAM state.

The first apply vertical does not need to expose every ancestry API. Its
resident layout cannot make later parity impossible or fabricate ancestry
which was never established.

### Observability

Tracing, sequence tracing, process inspection, crash dumps, profiling, and
debugger takeover observe one process. Required facts include:

- the complete logical mailbox, including entries a Rust receiver can consume;
- active BEAM current function and stack while the Rust parent is parked;
- a coherent Rust-active status and documented additive current-function
  representation;
- the process dictionary independent of active mode;
- one memory total with resident, heap, Fragment, attachment, and native
  continuation components; and
- one terminal trace and cleanup sequence.

Introspection takes an exact resident lease or declared immutable snapshot. A
numeric scheduler home and a pending-message counter are not inspection
authority.

### Fairness and host effects

BEAM child execution charges reductions, polls interrupts, yields, receives,
and traps normally. Same-process apply cannot run arbitrary bytecode in an
unbounded host callback.

Arbitrary Rust work remains cooperatively bounded according to its process-home
contract. Host effects require explicit admission, sender-target ordering,
completion, and cancellation terminals. The performance plan reports host
effect queue pressure separately from BEAM reductions. Removing helper
lifecycle work does not prove native admission or fairness.

## Explicit isolation and future realms

Explicit isolated eval creates a real helper pid with separate dictionary,
mailbox, links, tracing, reductions, and exit. It remains appropriate for
throwaway heap work, disposable process-local effects, crash isolation inside
the trusted VM, and kill-on-timeout behavior.

A future restricted realm is a different authority. It may provide a private
non-routable process-shaped owner, a restricted BIF and module set, fuel,
memory, and declared effects. A received fun is executable authority and cannot
become safe merely because Rust stores it opaquely. No in-process realm is
called a security sandbox without the separately designed OS boundary.

Ordinary process-owned apply requires local VM, code, heap, scheduler, and
identity authority. It does not require distribution, a global node name, or
ambient host capabilities. That separation keeps a future realm possible.

## Package gates which remain open

The semantic endpoint is selected. These implementation and API choices remain
explicit gates:

1. the physical resident encoding of active mode plus parked attachment;
2. the first production native home and its exact root-publication proof;
3. the exclusive public process-context shape and scoped off-VM entry API;
4. caught and uncaught apply names and defaults;
5. typed-service callback action for a suspending child;
6. cooperative unwind versus whole-process cancellation policies;
7. Rust-active `current_function` and stack observability;
8. the point at which registry and process-call parity activates for each
   home; and
9. a later canonical-Fragment versus native-payload tournament.

No gate may select a companion pid, second mailbox, heap borrow across a
handoff, abandoned child, implicit thread-local process, or fixed BEAM payload
for every Rust process.

## OTP and repository basis

The contract is grounded in:

- OTP 29 `erts/preloaded/src/erlang.erl`, whose `fun_info` documentation
  distinguishes local exact-version funs from external latest-code funs and
  makes local creator-pid metadata the local init pid;
- OTP 29 `system/doc/reference_manual/code_loading.md`, which defines current
  and old generations and fully qualified current-code calls;
- OTP 29 `erts/doc/guides/erl_ext_dist.md`, which defines local closure
  environment and external-fun wire forms;
- OTP 29 `check_process_code` behavior, which ignores dormant indirect fun
  references for purge and raises when such a fun is invoked after purge;
- a direct pinned-OTP process-to-process probe in which a received fun observes
  the applying process and its dictionary while retaining an explicitly
  captured creator pid;
- ADRs 0041 through 0045 and the runtime authority, native statepoint, process
  ingress, and scheduler migration designs; and
- the current production paths named in "Verified current mismatch" above.

Pinned OTP differentials, not this prose, settle exact exception terms,
stacktraces, code-purge races, signal order, and pure-BEAM behavior.
