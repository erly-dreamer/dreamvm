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

Async, Thread, and Fiber homes use one resident mailbox and interpreter-based
same-pid apply for exported MFAs and owned local or external funs.
Initial targets use ordinary loading and error-handler rules; embedded
runtimes require explicit code admission. The parent retains its dictionary
and resumes only after
lawful restoration; cancellation and close select the original process
terminal. Thread receive and probe use the resident owner endpoint and
park the original OS thread; apply retains its original pool permit and
finalizer. Fiber retains the actual boot task and coroutine, includes the
parked bank in root admission, and restores both before resuming on the
original scheduler thread. Its retained boot-bank cost remains open. Hosted
service homes still use value channels, and their same-pid operations remain
unfinished. Broader fun generation, purge, service replay,
cancellation and close qualification continues. Linked application-
authored Rust functions and normal/dirty Rustler callbacks already execute
through the selected provider and module-load owners. Their external
consumer covers wrapper activation, exceptions, resource identity, reload
rejection, and independent VM activation. Current C1/C3 owners already
provide ingress, exact roots, resident leases, canonical detached values,
and bounded mailbox-detach progress. Selected interpreter fun routes
already have callable-generation rules. Reuse these consumers and their
fixtures instead of restarting their proof as inactive packages.

A receive endpoint owns requests and independent results, not mutable process
state or code generation. A parked apply parent owns continuation and roots.
Keep their roles clear while letting one process context serialize both.

## First complete consumer

Prefer async as the first external home. Build one small Rust process which:

1. has unread ordinary and priority mail visible to standard process-info;
2. invokes a BEAM function as its own pid with preserved dictionary and group
   leader;
3. lets the child receive, allocate, collect, yield, and call a Rust helper;
4. receives the result or caught exception in the original Rust continuation;
5. retains unconsumed messages in order across the switch; and
6. handles cancel, process exit, and VM shutdown with one terminal.

Include a concurrently runnable sibling as the fairness control. Start with
an interpreted child, with generated execution unavailable as an attribution
control. A helper process may remain only for explicitly isolated eval.

This consumer selects the physical context and parent storage. Do not finish
a large receive-only framework before checking that it admits the mode switch.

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

### Remaining homes and callbacks

Reuse that protocol for admitted threads, fibers, typed/raw services, and
process-aware native callbacks. Preserve their distinct wait and finalization
rules. A thread parks while the child runs; a fiber publishes owned values
before park; a service does not invoke a second stateful callback while its
child is active. Ordinary deferred reply work remains an explicitly separate
service operation.

Each home switches and deletes its superseded route once the complete consumer
works. Do not retain a selector for the old helper or second queue. The shared
implementation need not be activated in every home in one giant commit.

Include reusable external Rust process scopes. A scope creates one real pid,
lends one exclusive context, and owns normal return, panic, cancellation,
owner-drop, and VM-stop terminals. Sending addresses may be cloned; execution
contexts may not. Off-VM Node routing cannot silently stand in for that caller.

Process-owned send, call, and global/via registry callbacks must be available
through each activated home. Retain reply aliases, monitors, sequence tracing,
and failures under the actual calling pid. Close group-leader inheritance,
supervision ancestry, init acknowledgement, crash reports, and restart through
real hosted-service and application consumers.

### Caller-owned calls and registry resolution

The next useful consumer is a typed service call from an active native home,
including a `via` destination whose `whereis_name/1` observes the caller's pid
and dictionary. Start with a serialized service callback and the same async or
thread operation. Keep the public Node API's isolated evaluation distinct.

Seat typed request and registry-name recipes through the existing apply import
under the original process scope. Reuse the ordinary loaded `gen` call path and
registry MFA dispatch rather than a Rust resolver or helper pid. Existing
owned-term MFA and fun arguments retain their current path. The scheduler owns
bounded recipe preparation, root admission and refusal; homes own exclusive
waiting and the service's one-shot state and reply continuation.

The decisive consumer laws are:

- registry callbacks report the original caller pid and retain its dictionary;
- the original call uses its ordinary reply alias and monitor, with exact
  `DOWN`, timeout and late-reply behavior;
- queued service callbacks remain serialized while call or resolution waits;
- moving GC preserves typed request values and complex registry names;
- missing code, missing names and admission refusal preserve the live caller
  when ordinary semantics allow it, while cancellation closes that caller;
- native-only execution refuses the operation without inventing BEAM backing.

Qualify one actual hosted call and resolver together before extending every
home. Preserve ordinary initial-target loading and error-handler precedence.
Reusable external process scopes remain a separate consumer cut.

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

Generated typed imports from a live process consume its exclusive context.
Off-VM callers enter an explicit process scope or use labeled isolated eval.
API names remain activation choices; no existing public signature is advertised
as same-pid until it is implemented.

Update examples, guides, references, generated wrappers, and rustdoc together.
Preserve native-only builds, external consumers, and scoped ownership. Remove
stale pending-message counts and mode-specific cache truth at each cutover.

Select and document caught versus uncaught apply names and defaults, cancellation
policy, the service action for a suspended callback, and Rust-active status and
current-function presentation. No home is complete because it shares an enum
with another home. Typed and raw services, scheduler-native specialists, BIF
callbacks, and external scopes each need their actual consumer activated.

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
