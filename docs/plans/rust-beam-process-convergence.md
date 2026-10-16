# Rust and BEAM process convergence

This plan delivers the same-pid interop consumer in the
[runtime delivery sequence](runtime-architecture-ceiling-removal.md).
Interop and performance have equal shipping priority. The
[normative process design](../design/process/rust-beam-process-convergence.md)
owns semantics; the [ProcessHome receive design](../design/process/process-home-mailbox.md)
owns mailbox transactions. These pages replace the external numbered
ProcessHome draft as implementation input.

## Product boundary

A live Rust process runs an MFA or fun and resumes as the same process. Pid,
mailbox, process-local state, links, monitors, group leader, tracing, and exit
belong to that process throughout. Process call to another pid and explicit
isolated eval remain different operations.

One exclusive process context governs receive and apply. Only one Rust or BEAM
continuation is active. Borrowed heap views cannot survive a mode transition.
Native-only processes allocate no placeholder BEAM task or full register bank.

## Starting point and reusable work

Async, Thread and Fiber homes use one resident mailbox and interpreter-based
same-pid apply for MFAs and owned local or external funs. Initial targets use
ordinary loading and error-handler rules; embedded runtimes require explicit
code admission. Parents retain dictionary and roots through restoration;
cancellation and close select the original process terminal. Thread retains
its OS thread, pool permit and finalizer. Fiber retains its actual boot task
and coroutine under complete roots and resumes on the original scheduler
thread. Its retained boot-task cost remains open: the register bank starts
small, while inline interpreter operation holders and preadmitted cleanup and
materialization storage remain. There is no copied original bank to delete.
The [Fiber scope](../crates/dreamvm-fiber.md#process-owned-application-producer)
records the current allocation and ownership boundary.

Typed and raw service callbacks use the same resident mailbox and an owned
action loop. State and the original reply capability survive suspension, and
no second stateful callback runs while the child is active. Async factories
borrow an exclusive initialization context before returning state. Async,
Thread, service actions and initialization support typed caller-owned service
calls and registry lookup through ordinary `gen_server` code, including aliases,
reply timeout, late-reply refusal and cancellation.

Linked application-authored Rust functions and normal/dirty Rustler callbacks
execute through selected provider and module-load owners. Existing consumers
cover wrapper activation, exceptions, resource identity, generation changes,
VM isolation, GC and original-home terminals. Process-aware callbacks now
select an owned same-pid MFA child or an owned local or external fun child,
then resume a one-shot Rust continuation after restoring the caller. Parked
frames retain complete roots and executing code generations; close retires
captures without invoking the continuation.
`Node::with_process` lends one real Async caller context to a borrowed external
Rust body, preserving its pid, dictionary, unread mail and resource owner.
Borrowed non-Send source encoding and body/result retirement stay on the
caller's executor; only the existing inert recipe crosses ingress. Ordinary
admission, startup and terminal receipts own return, panic, cancellation and
VM close. Reuse those roots, resident leases, detached values and ordinary
dispatch for broader nested contracts and remaining release evidence. Do not
restart these boundaries as inactive packages.

A receive endpoint owns requests and independent results, not mutable process
state or code generation. A parked apply parent owns continuation and roots.
Keep their roles clear while letting one process context serialize both.

## Integrated consumer

Keep the existing mixed-language consumer as the integration spine: a native
process enters interpreted BEAM with queued mail, preserves pid and dictionary,
receives, allocates, collects, yields and calls a linked Rust helper, then
resumes with a result or caught exception. The concurrently runnable sibling
remains its fairness control. Extend this consumer through remaining nested,
resource and lifecycle boundaries with the same terminal and roots.

The interpreter remains an independent control when generated execution grows.
A helper process belongs only to explicitly isolated eval. The selected parent
and mailbox owners are the starting implementation, not a reason to recreate a
receive framework before each new home.

## Work packages

### Shared mailbox receive

Rebase onto ArrivalIngress and the current process-layer receive primitives.
Unread messages remain under one mailbox authority. Requests and notifications
are transport, and owned committed results are independently retired.

Evaluate a reusable scheduler endpoint, the actual request/reply cost, and
canonical immutable message backing. Reuse bounded detach and candidate root
progress. Keep untraced scalar receives inexpensive. Resolve pending-receive
cancellation and exact empty/timeout semantics before changing public methods.
Do not make a blocking thread operation look nonblocking merely by naming it
try_recv.

The source commit must preserve priority, arrival order, signals, sequence
state, receive tracing, memory and pending limits. Close must wake clients
without making resident cleanup depend on arbitrary user work being polled.
No ordinary message is moved to a hidden external unread queue.

### Process-owned interpreted apply

Consume the exclusive context, retain owned arguments and parent state, park
the native attachment, and attach lazy BEAM execution to the same resident.
Use the ordinary interpreter and loader. Resolve MFA and fun under the exact
code-server generation rules; native text is not an admission prerequisite.

After child return, exception, cancellation, or process exit, consume one
terminal. Resume only a still-live legal parent. Publish all roots before child
collection or yield. Refresh or delete process-local native caches after BEAM
mutation. Keep Node access distinct from caller identity.

### Application Rust functions and compatible NIFs

Reuse the linked application's `#[bif]` registration, wrapper activation,
and callback dispatch under current C1 values and C3 execution ownership. Use the existing lexical NativeCall/BifArgs boundary and destination-owned output,
contained panic, exact declaring crate/module/VM/generation, and normal or dirty
scheduling. Link-time declarations are not loaded-module dispatch authority.

Include a real registered Rust helper in the interpreted same-pid operation.
A normal return and exception need no broad machine-code compiler. Suspension
retains owned arguments/results and one terminal; general Rust callback reentry
uses the same parent publication rather than recursive interpreter calls under
a borrowed heap. Dirty Rustler bodies retain their admitted run-to-completion
contract and exact worker/resource lifetime.

Restore the [Rustler profile](rustler-compatibility.md) through unchanged-source
stock oracles and the selected runtime. Native factories, codecs, compiled Rust
callbacks, and generated BEAM-native execution are separate capabilities.
Activate each supported surface with its real consumer and public docs rather
than waiting for every generated opcode or labelling an old certification live.

### Process-aware callbacks and external scopes

Extend the established parent protocol to process-aware native callbacks and
external scopes. Preserve the existing homes' distinct wait and finalization
rules: Thread retains its OS thread, Fiber retains its coroutine, and services
serialize stateful callbacks. Ordinary deferred replies remain a separate
service operation. New consumers must retire their superseded route directly,
without retaining a helper or second receive queue as a selector.

The reusable external Rust process scope is `Node::with_process`. It creates
one real pid and lends one exclusive context through the existing Async home.
Normal return closes that caller before exposing its result; uncaught BEAM
failure and VM stop return `Closed`, while caught errors remain body values.
Future drop requests kill without replacing an already selected terminal.
Known inputs, the original body and unpublished results retire under
containment, including unpolled and refused admission. Sending addresses may
be cloned; execution contexts may not. Off-VM Node routing cannot silently
stand in for that caller.

Process-owned send, call, and global/via registry callbacks must be available
through each activated home. Retain reply aliases, monitors, sequence tracing,
and failures under the actual calling pid. Native children inherit the actual
parent's group leader. Services and supervisors also install proc_lib-style
dictionary ancestry before initialization; plain process homes stay empty.
The typed initializer owns the original readiness acknowledgement and moves
its admitted resource capability into service state. The joined supervised
service consumer preserves this metadata through nested linked Rust/BEAM
execution, propagates the original exception and retires captures before a
fresh replacement serves calls. A real OTP application also owns this
supervisor and its Rust service through start, nested failure, replacement and
application stop. The original uncaught report owner publishes the native
proc_lib diagnostic core with actual startup metadata and original BEAM stack;
the existing logger handler and supervisor report remain independently
observable. The same actual application now distinguishes abnormal BEAM
exit reporting from proc_lib's normal and shutdown exclusions, with original
monitor reasons and pre-VM retirement. An uncaught child-apply throw preserves
its raw report class and normalized `nocatch` terminal through the same
application owner and restart. A forced kill while a native callback is
parked preserves the original `killed` terminal and suppresses proc_lib crash
reporting and callback resumption, with pre-VM capture retirement and an
actual supervisor replacement. Native reports collect bounded local and
cross-home neighbour snapshots through original target introspection while the
dying caller remains addressable. Foreign-neighbour RPC collection and broader
application lifecycle controls remain open.

### Caller-owned calls and registry resolution

Async, Thread, typed/raw service actions and borrowed initialization contexts
run typed requests through ordinary `gen_server:call/3` under the original pid
and dictionary. One encoded argument-list source enters the existing original-
heap apply import; existing owned MFA and fun arguments retain their path.
Ordinary BEAM code owns registry dispatch, monitor and reply alias, timeout and
late-reply behavior. Homes retain exclusive waiting, service state and reply
capability. The scheduler owns bounded preparation, complete roots and refusal.

Preserve these controls as remaining nested and lifecycle consumers activate:
original registry caller and dictionary, moving GC, unread mail, serialized
callbacks, exact `DOWN` and timeout behavior, late replies, source retirement,
native-only refusal, cancellation and ordinary initial-target loading.
Fiber call resolution now uses the original-process application consumer
before its selected monitored request. Borrowed non-Send input, infinity,
original dictionary/mail, moving GC and original-thread destruction have real
consumers. Direct calls retain their native-only route. Registry-based Fiber
sends share that original-process resolver before message publication. External
scope controls exercise borrowed MFA/fun/registry calls and exact original
resource, source-fault, cancellation and VM-close terminals.

### Funs, nesting, and generation lifetime

Extend existing local/external fun semantics to native apply. Exercise captured
roots, identical-byte reload, current versus old generation, purge, and nested
Rust-to-BEAM-to-Rust-to-BEAM execution. A dormant fun does not manufacture a
binding lease. An active generated parent owns the exact lease it needs.

Reuse the cross-VM and distributed-fun fixtures as native routes activate,
including badfun, badarity, undef, missing code, and receiver-side resolution.
Direct known-source ownership and wire-decoded values cannot silently acquire
each other's provenance.

Exception class, reason, and stack are reconstructed accurately. A committed
host effect is not replayed when an inner call deopts or raises. Registry
callbacks use the same process-owned apply rather than another hidden caller.

### Public activation

Explicit `#[import(process)]` wrappers consume exclusive Async, Thread, Fiber and
borrowed service-init contexts. They seal argument recipes before suspension
and use the existing caught apply endpoint. Off-VM callers enter an
explicit process scope or use labeled isolated eval.

Fiber carries the same Prepared argument recipe through the existing cooperative
Apply desire and result. The data-only argument vocabulary lives in messaging
with an unchanged substrate reexport; completion transport remains upper-layer.
Serialized typed and raw callbacks prepare an owned generated ProcessImport,
end their borrowed callback, and consume the same recipe in existing Apply
actions. Decoding resumes through the original state-aware continuation and
reply capability with a fresh context. The generated preparation function has
no execution scope and cannot retain the borrowed ServiceContext.

API names remain activation choices; no existing public signature is advertised
as same-pid until its complete consumer is implemented.

Update examples, guides, references, generated wrappers, and rustdoc together.
Preserve native-only builds, external consumers, and scoped ownership. Remove
stale pending-message counts and mode-specific cache truth at each cutover.

Preserve the public caught/uncaught, cancellation, serialized-action and
Rust-active introspection contracts as new consumers activate. No home is
complete because it shares an enum with another home. Scheduler-native
specialists, process-aware callbacks and external scopes each need an actual
consumer, complete roots and original-home terminal proof.

## What to measure while choosing the design

Use the same consumer for correctness and attribution:

- first call versus warm calls, argument/result shape, and exception cost;
- receive under an existing backlog, idle wake, cancellation, and mixed load;
- request/reply, heap-copy, detach, decode, root-publication, and helper work;
- same-home and cross-home throughput, latency tails, and fairness;
- idle Rust process, first BEAM activation, parked parent, and queued-message
  memory, including final-owner release; and
- a pure-BEAM control, explicit helper eval, and direct Rust computation,
  labeled by their different semantics.

Do not compare helper and same-pid paths as if their observable behavior were
identical. Keep pure-BEAM recovery rows as controls. Small gains count, but
another cache or protocol needs enough complete-operation value to pay for it.

At integrated acceptance, use representative 10K and 100K Rust-only and mixed
populations to measure density slopes and post-peak shrink. Cover idle,
receiving, queued, linked, monitored, and supervised states where their ownership
differs, without a full Cartesian benchmark matrix. Exercise threads at their
safe admitted pool bound rather than spawning an unrealistic 100K threads.
Separate resident, directory/arrival,
queue, heap, Fragment, attachment, parent, spill, binding, allocator, and OS
costs; report shared text proportionally. These population runs are not the
iteration requirement for each small prototype.

## Evidence and completion

Reuse real fixtures such as convergence_apply_mailbox and existing native
lifecycle, receive, fun, and root tests. Add only missing boundary coverage.
At integration, exercise moving GC, priority, signals, trace takeover, code
reload, exceptions, cancellation, close, thread-affine destruction, and nested
apply through the same runtime consumer. A Rust stack is never a root oracle.

Interop completes when application Rust functions and the supported Rustler
profile have real activated consumers, every supported home exposes the selected endpoint,
standard introspection observes all unread mail, one active mode and terminal
are conserved, superseded helpers and value channels are deleted, and public
workflows match implementation. It ships only with the runtime performance and
resource requirements in the joint delivery plan.
