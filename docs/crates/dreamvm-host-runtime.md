# dreamvm-host-runtime

`dreamvm:blocking_pool_info/0` (`src/blocking_pool_info.rs`) reports the VM's
`ThreadTierPool` permits in use and its ceiling. Every thread-home process holds
one permit while its OS thread lives, so the pool is the producer and no
separate in-flight counter exists. The BIF finds the VM's `Node` through the
same per-VM native-child host registry that `dreamvm:spawn_native/2,3` uses.
`crates/dreamvm-host-runtime/tests/dreamvm_info.rs` covers it with a held and a
released thread home.

Compiled typed-service registrations use the existing immutable native-child
inventory. The public facade macro supplies a constructor borrowing decoded
initialization arguments and returning `ServiceSpec`; the private adapter
uses canonical `OwnedDecodeSession` projection, preserving the original graph
on type or storage refusal. The requested registered name overrides the
specification's name. Child planning, PID admission, initialization readiness
and OTP supervisor linkage remain in their existing owners. Constructor and
independent argument retirement follow the existing panic containment policy.

Typed service routers retain the original admitted resource capability.
Asynchronous initialization owns that same router until it transfers into
service state; initializer and callback contexts borrow its capability.
Legacy direct typed startup binds its captured capability through the existing
drive owner before any callback. No second resource registry or owner seat is
introduced. Nested linked Rust/BEAM execution retains this service identity
through normal completion and propagated error; ordinary supervisor restart
creates the replacement and runs its initializer before readiness.
A real OTP application can own that supervisor and compiled Rust child
through the existing application controller. Its uncaught nested BEAM exception
retains the original structured logger identity and stack, and application
stop retires service state before VM shutdown. Reporting remains owned by the
scheduler's existing uncaught completion, not a service-side logging task.
Abnormal BEAM exit exceptions preserve that report, while proc_lib's normal
and shutdown exclusions remain quiet. An uncaught child-apply throw retains
its raw report class and reason while the outward terminal becomes
`{{nocatch, Reason}, Stacktrace}`. Its actual application consumer uses a
stock proc_lib worker with the same supervisor and gen-call protocol, because
OTP gen_server catches lexical callback throws as returned callback values.
The native uncaught Apply action instead propagates the child exception to
the process root; no generic throw or callback-return rule is changed.
An externally delivered kill while a linked Rust continuation is parked under
a BEAM receive preserves the original `killed` monitor and call reasons,
suppresses that continuation, and retires its capture before VM shutdown.
The actual application restarts its service and fences the logger proxy to
prove that no proc_lib crash event names the killed process.
Plain and hibernating service drives join the original inbound lifecycle
publication after effect closure when their exact directory generation is
withdrawn. A disconnected lane with a still-live generation retains its
ordinary shutdown fallback. Sticky cancellation retires state without a
terminate callback; an orderly terminal uses its exact queued reason.

Serialized typed and raw service actions can retain an owned local fun in
state, invoke it after a distinct module reload and suspend beneath a linked
Rust callback and another BEAM child. The active old caller prevents soft
purge until it returns; the service retains its original PID, dictionary,
captured graph and unread mailbox order. Successful target collection while
both callers are parked preserves those roots and defining-code observation.
Caller timeout removes the reply alias without canceling that service action. Monitored kill and VM close
retire the one-shot service and linked callback captures without resuming
them. This does not assign an OS-thread affinity to serialized service state.

Async and admitted thread homes share one receive intent/completion endpoint.
Taking a completion withdraws its receive intent under the endpoint lock, so
the owner cannot consume a successor for that completed generation before its
guard retires. Displaced wakers and request storage retire outside the lock.
Unread mail stays under the resident inbox authority. Receive, cancellation and
deadline changes prompt the exact resident's existing service membership. One
unacknowledged prompt is retained until actual owner entry, so canceled intent
does not require idle polling or duplicate wake packets. Thread receive registers
the original thread waker and parks; deadlines prompt the owner without
selecting timeout or draining a value channel. Loaded interpreted apply parks
the same thread while the original resident executes BEAM, then returns there.
The thread ceiling permit, allocation account and original finalizer remain
owned until the body ends. `probe` explicitly names its blocking owner roundtrip.

Supervised host futures retain their allocation context across Tokio polling
and cancellation retirement. BEAM-admitted gen_server wiring supplies the
original resident runtime's System context explicitly, including off-slot
startup. Deferred blocking callback work captures that same owner before
submission. Host-only tasks without an admitted context retain host allocation
behavior; this boundary does not certify complete native runtime coverage.

After original resident activation, asynchronous native process factories and
body drives enter that resident's Processes allocation context for each poll
and cancellation destruction. Thread process bodies and their original
terminal finalization enter the same account synchronously. The existing
TaskBridge, admission limits and lifecycle receipts are unchanged.

Embedded scheduler construction preserves a rejected host clock qualification
as the original typed runtime-service source. Module activation failures also
retain their exact typed source; unexpected failures cross as owned error text
without interpreter control roots. Construction does not publish a partially
built scheduler.

The VM-local file host reads embedded and archive files through the canonical
code-path reader at open admission. Its original file device owns the returned
immutable bytes, serving ordinary read, position and get_until requests until
close or owner death. Write and append opens on this backing return `eacces`.
No extracted file, separate parser or device registry is introduced.

Layer: 8 (`crates/xtask/src/main.rs::layer_map`)

`Node::with_process` lends the actual Async home context to an external
caller-owned future. The body and its call inputs may borrow non-Send local
values. Ordinary child admission, startup readiness and drive completion own
its one PID and terminal; the existing mailbox closed state wakes the external
body without a second receive queue. Normal return waits for the original mailbox closure receipt. Panic, future drop and VM stop retire the borrowed body on its
external executor and revoke the same resource owner.

Async typed calls seal their original destination and request on the caller's
executor, independently retiring source and partial roles outside any resident
loan. The existing move-only inert recipe transfer crosses ingress and rejoins
the original proper-list argument installer, process heap limits and complete
roots. Encoding or retirement panic closes the original process with the
existing system-limit terminal; typed capacity refusal leaves it usable.

## Purpose

`dreamvm-host-runtime` connects DREAM's scheduler-owned process state to Rust
application code and native host services. It composes lower-level process,
messaging, codec, and erly behavior crates into:

- local VM ownership through `Vm`, `VmConfig`, and `Node`;
- typed and raw gen_servers, Rust supervision trees, and three process homes;
- VM-scoped calls, sends, spawning, introspection, and shutdown; and
- BEAM-only adapters for runtime bundles, native child registration, and OTP
  host services.

Direct scheduler gen_server startup binds its effect lane to the admitted
PID's exact directory generation, including callback replies and terminal
completion, just as resident runtime startup does.

Native fiber completion prepares its exit source for the exact activated VM.
Its resume destination accepts direct plans and ordered owned roles through the
existing complete native root inventory. Both commit one selected exit reason;
failed owned preparation and installation retire every retained source under
containment. Shared compound inputs and local identities use the same qualified
import coordinator as other owned native effects.

Generated `#[import(process)]` wrappers use exclusive Async, Thread and
borrowed service-initialization adapters. Argument owners encode and retire
before the wrapper returns its future. The existing Prepared recipe transfers
through the original endpoint; Async and Thread retain their caller-acceptance
fence, while initialization deliberately stays pre-ready. Caught exceptions
reuse the NIF import classifier and preserve the original context. Fiber needs
an adapter to its cooperative recipe handoff, and serialized callbacks need an
owned action continuation; neither can retain a borrowed service context
across an await.

A native callback's first resident effect can arrive before its queued drive
release request. The scheduler advances only that attachment's stored released
gate after checking the current directory generation and exact resident lease,
attachment key, and gate identity. The existing activation transition then
runs before effect validation. Pending or unreleased attachments remain closed;
other child requests keep their order.

The crate owns integration rather than protocol semantics. Process state stays
in `dreamvm-sched`; codecs and message types stay in `dreamvm-nif` and
`dreamvm-messaging`; gen_server, supervisor, file, I/O, global, pg, and erpc
behavior stays in the corresponding erly core crates.

Rust child startup preserves the public terminal boundary. A constructor panic
before it returns the body is `FactoryPanicked`. Once a body is seated, a panic
before ready is `InitFailed` carrying the exact `rust_panic` reason. Both wait
for the scheduler owner to complete PID, registration, resource, and `+P`
cleanup before the result becomes observable. A post-ready panic follows the
ordinary resident exit path. Async and Thread apply wrappers wait for the
existing caller-consumed ready claim before dispatch, so an immediate BEAM
exception cannot overtake process acceptance. Service factory initialization
uses the lower endpoint before ready and retains its factory-owned terminal.

Application authors should depend on [`dreamvm-native`](dreamvm-native.md).
That facade curates this crate's author-facing API and hides most runtime
plumbing. Direct dependencies on `dreamvm-host-runtime` are for VM assembly,
host adapters, and focused integration tests.

### Process-group host identity

The optional `PgHostHandle` is bound to one exact active distribution
incarnation. Runtime assembly first activates the `VmIdentityDomain`, then
calls `PgHostHandle::spawn_in_domain` with that same domain and the scheduler
lanes (`PgSchedulerWiring`) the host gives each scope a resident process from.
The host's pids, monitors, and registered scope state therefore carry the real
node name and creation rather than a guessed creation or a second identity
authority.

Each scope is a real resident in that scheduler's `ResidentStore`, and each
owns its own `DreamSubstrateTx` bound to that pid. Both halves are correctness
requirements rather than conveniences: a monitor, a name registration, or an
outbound send from an identity the resident owner does not know is dropped or
refused, and a substrate shared across scopes would stamp the first scope's pid
on every scope's protocol traffic, collapsing two scopes into one peer identity
on the far side.

A dormant or terminal domain is rejected with a typed error. Every later host
command atomically verifies that the domain is still in the captured
incarnation. Distribution restart does not rebind an existing host: teardown
shuts it down, and assembly creates a fresh host after the new incarnation is
active. This explicit recreation rule prevents stale local identities from
being accepted after a node restart.

The managed scope also serves the local `'$gen_call'` subscription and
unsubscription forms (`{subscribe, scope}`, `{subscribe, {group, Group}}`, and
`{unsubscribe, Ref}`) used by `Fiber::pg_monitor` and OTP `pg`. It admits only a
live resident subscriber in this VM, monitors the subscriber process directly in
the scope registry, replies with the subscription `Ref` and membership snapshot,
and removes the subscription automatically on subscriber DOWN. Outbound host
membership notifications maintain a shared atomic count probe (`PgHostEventsProbe`)
conserved across enqueue and drain so idle scheduler polls avoid locking the
notification queue. Foreign, dead, or
malformed subscription requests are refused with `{error, {pg_error, host}}` when
the original gen-call route can still deliver it; this managed-host error is not
OTP's lexical `pg:monitor/2` error.

## Compile-time capabilities

The crate has two additive feature levels:

| Feature | Runtime surface |
| --- | --- |
| `native-processes` | Local `Vm` and `Node`, process handles, typed and raw gen_servers, supervision, introspection, shutdown, and async, thread, and fiber process homes |
| Default `beam` | Everything above, plus eval, code paths, runtime and application bundles, BEAM environment configuration, ETS, distribution-facing hosts, native import validation, and BEAM-triggered native child registration |

`beam` implies `native-processes`. Selecting neither feature is a compile
error. BEAM-capable embedded startup constructs the scheduler on a dedicated
canonical-stack startup thread before its existing worker handoff. The caller's
Tokio handle is entered there when present; only the completed public VM handle
returns, and construction panics and thread creation failures remain typed.
Native-only `Vm::start` constructs `ProcessKernel` directly and does
not expose BEAM operations that fail later at runtime. The dependency contract
and shared ownership boundary are documented in the
[native process capability boundary](../design/native/native-process-capability-boundary.md).
Selected compiler and eval helpers, including typed import adapters, compile
only with `beam`. Selected reply, call, send, spawn, and process-home helpers
remain available to a native-only VM.

The optional `dreamvm` dependency has implicit defaults disabled. The ordinary
host-runtime build fixes the canonical term authority in every direct dependency, including the embedded `dreamvm`
facade, so one host runtime cannot link a different provider dispatch beside
selected provider bodies.
The [heap scope](dreamvm-core-heap.md) owns the selected representation contract.

## Runtime model

### Off-VM access

`Node` is a cloneable handle for Rust tasks and OS threads. It encodes Rust
values, retains the VM scope of process handles, owns reply aliases and caller
timeouts, and submits work without sharing mutable scheduler state.

```text
Rust task or thread
    -> Node
    -> HostOp ingress, query channel, or child-spawn channel
    -> ProcessKernel
       -> native-only drive loop
       or BEAM Scheduler adapter
    -> ProcessState, ResidentStore, or native host
    -> detached reply
```

Calls and sends to an existing process follow this path in both feature modes.
They do not require an interpreter. A call installs its server monitor before
delivering the request. This applies to local pids and names and, on a named VM,
remote pids and `{Name, Node}` destinations. An absent process returns
`CallError::ServerDown(noproc)` promptly; if the server exits during the call,
the error retains its exact BEAM reason as an `OwnedTerm`; connection loss
returns `ServerDown(noconnection)`. Reply, exit, timeout, and cancellation
consume the same alias registration, so only one terminal outcome wins and a
late reply is dropped. Remote reply or cancellation also retires the
connection-owned monitor. With `beam` enabled, `Node::eval` and
`Node::eval_terms` add a different final leg: the BEAM scheduler creates a
transient process and runs the requested MFA through the interpreter. The
owned-term form accepts heterogeneous arguments and leaves the reply detached
instead of decoding it. `Node::eval_selected_sources_blocking` accepts a
heterogeneous batch of selected encode sources and returns the exact owned
result. In the selected composition, typed arguments cross the
off-thread boundary as exact `Send` Rust sources, and owned arguments remain
canonical owners. Return, raise, and resource-limit completions arrive through
the typed eval channel without parsing an intermediate reply tuple. Global and
`via` destination resolution also uses BEAM eval; those destinations are
absent from the native-only API. Dynamic module and function strings are
validated as BEAM atoms before dispatch. Invalid names return a typed
`EvalError` with the canonical atom error as its source.
Callers that already hold the canonical `erly_symbols::Mfa` use the matching
`*_mfa` methods. Those methods reuse the target atoms and reject an argument
count that does not match its arity before dispatch.

Hosted gen_servers retain canonical `OwnedTerm` messages through their
pending-message trackers and consume `OpenGenServerDelivery` directly in the
raw and typed drivers. Callback effects retain semantic send sources for
construction by the owning scheduler. Async and thread task bridges retain
the same canonical mailbox payload. Their typed receive adapters return
`Delivery::DecodeRejected` with that complete payload when projection, output
storage, or cursor growth is refused. The rejection completes the receive and
leaves the context usable; it is not converted back into `Foreign` or retried
in a host loop. This content boundary does not change which task or thread
executes a native process body.

Before a raw or typed callback channel is selected, envelope storage refusal
stops the service with `system_limit`. Failure to publish a required
magic-reference recovery edge stops it with `badarg`. Both terminal paths
retire the exact envelope before the service stops; other envelope rejection
causes remain invariant failures.

Typed gen-server payload decoding keeps the same distinction after open
envelope parsing. Only `OwnedDecodeRejection::Typed` tries another declared
call or reaches a foreign callback. Other codec refusals reach
the channel-specific typed decode-rejection callback with the exact input and
cause. Its default terminal reason is `system_limit` for storage refusal and
`badarg` for other codec refusals. A call keeps its original reply capability
through the ordinary `TypedCallReply` action.

`Node::send_owned` and `ProcessHandle::send_owned`, plus their blocking twins,
consume an existing `OwnedTerm` directly into this ingress. Both paths resolve
the same destinations and call the substrate's one iterative destination
transfer. The owned path moves its original immutable source through admission
without preparing another encoding recipe or temporary build. Compound source
VM qualification still precedes resolution and enqueue; receiving import keeps
its ordinary provenance checks. A successful send confirms ingress acceptance; destination construction
and delivery occur in the owning scheduler. A terminal VM reports `VmStopped`,
and a process handle from another VM reports `SendError::Destination`.

Malformed call and eval envelopes remain inspectable:
`CallError::InvalidReply` and `EvalError::InvalidReply` carry the complete
detached reply. Likewise, `ResolveError::NotPid` retains a registry's canonical
module `Atom` and its non-pid `whereis_name/1` result; `ResolveError::Eval`
keeps the same module identity beside the eval failure. Display implementations
summarize these values, but application code can use the atom or decode the
original `OwnedTerm` without parsing text.

Typed result conversion also retains that exact detached source. `CallError`'s
and `EvalError`'s `Decode` variants carry it beside the shape error, while
`DecodeRejected` carries it beside projection or storage refusal. Retained
`OwnedTerm` fields share the source backing when they retain a compound
child; even a small compound child can keep large sibling payloads and
resources alive until its last owner is dropped. Inline integers and atoms
remain portable and do not keep the shared backing alive.

Selected resolution distinguishes a semantic non-pid reply from local result
projection or capacity failure. `ResolveError::ResultUnavailable` returns the
exact unconsumed result for the latter. A successfully decoded pid is not
routed until its source owner has been retired under containment;
`ResultRetirementIncident` reports the otherwise impossible destructor
incident without publishing a destination.

`Node::multi_call` and `multi_call_blocking` encode the request once and return
one `MultiCallOutcome` per input destination, in input order. Each outcome keeps
either the decoded reply or the complete `CallError`; partial success never
reduces resolution, destination, timeout, shutdown, invalid-reply, or decoding
failures to an unexplained destination. One deadline covers the complete
fan-out. The blocking form runs `global` and `via` lookup through its blocking
BEAM runner under that same deadline, so both forms accept the same destination
set and retain lookup failures as `CallError::Resolve`. In the selected
composition, its indexed one-shot routes move exact owned replies and exit
reasons into the gather channel. Arrival order never changes input order, and
neither terminal is cloned or reconstructed through the legacy term family.

`NodeDest::global` and `NodeDest::via` accept a
completed `SemanticTermDocument`; an `Atom` converts directly for the
common registry-name case. An open-ended selected `OwnedTerm` must first pass
through `SemanticTermDocumentSession`, whose bounded projection keeps
the exact owner on pending, capacity, and failure outcomes. This deliberate
pre-1.0 contract avoids a second raw or resident term
authority.

`NodeDest` keeps its representation private and exposes typed `as_*` accessors
for process, local-name, named-node, global, and via forms. Destinations compare
and hash by their complete address and exact BEAM name value, so a multi-call
result can be matched or indexed by its original input. Selected map names are
insertion-order independent. Process destinations retain the handle's VM
scope; equal raw pids from independent VMs are different keys. `CallError`,
`SendError`, `ResolveError`, and `EvalError` remain definition-available in
both feature modes; a native-only runtime does not produce their
resolution/evaluation arms and still avoids the BEAM dependency graph.

`ProcessHandle` retains the exact DREAM pid and the `Node` that created it,
with `pid()` borrowing that exact identity and `erly_pid()` explicitly
projecting a canonical value for protocols and diagnostics. This
prevents equal pid values from independent local VMs being routed through the
wrong resident authority. A handle returned by a successful DREAM spawn also
keeps private, non-owning proof of that live generation for spawn-time linking.
`Node::try_assume_pid_scope` explicitly imports a raw pid through this node's
identity domain; it does not check liveness or reachability and creates an
address-only handle that cannot authorize a lifecycle link. Equality, hashing,
routing, summaries, and waits use the retained
identity rather than comparing node-name text. Clones are the same key while
colliding pids from separate VMs remain distinct. A VM can acquire its public
distribution name after local handles were minted under `nonode@nohost`; those
handles remain local and their canonical projection follows the live public
identity. Calls, casts, bare sends, and lifecycle waits are available through
the handle.
`ProcessHandle::wait` returns the exact BEAM monitor reason;
ordinary host threads can wait indefinitely or apply one deadline to monitor
registration and exit observation. The handle is an address rather than an
owning join handle: dropping it does not stop the process, and waiting after the
process has gone returns `noproc`. Local and remote waits use the same monitor
contract. In the selected term-kernel composition, the monitored completion
route moves its exact `OwnedTerm` reason, or an unexpected ordinary completion,
directly into the public wait result. It does not rebuild either terminal
through a legacy term. Casts and sends share destination resolution and bounded
ingress; only the cast's standard `'$gen_cast'` envelope differs. Generic
`Node` and `ProcessHandle` send and cast payloads in that selected composition
must implement `Encode + Send + 'static`. A process handle moves the payload
once to its node, which remains the only authority that constructs the semantic
source or gen-cast envelope.

Encoding a `ProcessHandle` or `SupervisorHandle` passes its
provenance-preserving `dreamvm_term::Pid` to the term provider. BEAM code sees
the canonical pid value, while the selected provider retains the provenance
inside that pid for identity admission. The separate `Node` and VM routing
scope, generation and link witness, and supervisor control channel remain
host-side authorities and never enter the encoded message.

`Node` itself has the same value-like identity contract for its VM scope.
Clones compare and hash equally; handles into independent VMs remain distinct,
including when both VMs use the same BEAM node name. `Node::name` returns the
VM's live canonical `NodeName`: `nonode@nohost` for an ordinary local runtime,
or the name established by its distribution service before embedded startup returns.
Its debug output shows that same name without exposing the private ingress
identity.

That scope is backed by the scheduler-supplied `VmIdentityDomain`, the same
opaque identity used by resident storage, standalone process tables, port
tables, reply capabilities, and live-node views. It no longer derives identity
from the address of the eval pending registry.

Dynamic atom names use the same ownership boundary. `Node::intern_atom`
admits a runtime-selected name through that VM's atom table and returns the
canonical `erly_symbols::Atom`. Fixed protocol names continue to use
`Atom::known`. `AtomInternError::VmStopped` rejects handles retained after the
VM closes its ingress. Its `Rejected` variant retains `AtomTableError` for the
255-character limit, the VM's configured quota, and aggregate process-wide
immediate-atom exhaustion. A call already racing shutdown may complete when it
observes an open ingress, matching the other `Node` operations.

`Node::make_ref` is the corresponding VM-sensitive retained constructor. It
draws from the same process-wide reference counter as monitors, timers, and
BEAM `make_ref/0`, mints through this node's exact identity domain, and returns
a provenance-bearing `dreamvm_term::Ref`. The reference is cloneable across
tasks and implements the typed codec without first becoming an `OwnedTerm`.
It rejects a closed ingress or terminal identity domain with
`ReferenceMintError::VmStopped`. No public environment, saved-term generation,
or parallel VM-ownership token is introduced.

### State scope

Mutable runtime behavior belongs to one `Vm`. Process state, resident stores,
code and ETS registries, application environment, native-import diagnostics,
queue limits, host adapters, reply scopes, and process-home pools are created
with that VM and released with it. Equal pid values from independent VMs are
safe because application-facing handles retain the private VM ingress that
owns them.

The process-wide state used by this layer has narrower jobs:

- link-time inventories describe executable capabilities: native child types,
  typed imports, application-environment accessors, and NIF interceptions;
- canonical identity registries and monotonic IDs prevent atom, code-server,
  and connection identities from colliding; and
- the hard-exit cleanup registry holds weak references so an explicit process
  exit can release still-owned OS resources without retaining or sharing them.

None of those stores per-VM policy or live process state. Scheduler
thread-locals are dispatch context, not ownership: the run-loop guard installs
handles from the current VM and clears them on every exit path. Work leaving a
scheduler slot captures an explicit handle instead of inheriting ambient
state. The concurrent and recreated-VM cases are pinned by
`process_handle_isolation`, `native_import_isolation`,
`vm_environment_isolation`, `embed_queue_limits`, and
`net_kernel_roundtrip`. A new mutable process static that changes VM behavior
would violate this boundary unless it is deliberately designed as a shared
host-level envelope.

### Hosted Rust services

```text
scheduler-owned mailbox
    -> RustProcess bridge
    -> Tokio task or bounded thread home
    -> HostOp effect or explicit process query
    -> scheduler applies the result
```

Hosted service drivers share the native resident receive endpoint. They
withdraw one owner only for an active driver receive, including the exact
zero-time hibernation probe. There is no eager forwarding or second unread
value queue. One separate terminal control slot retains an orderly exit reason
until the driver invokes termination; untrappable kill instead cancels the
drive without invoking termination. Service timeout and system-message
classification stay in the existing serialized driver.

Hosted typed and raw services process OTP suspend, resume and status requests
at the serialized callback boundary. The driver retains suspension state and
selects only supported system envelopes and its exact parent's trapped exit
while paused. The running receive likewise routes its exact parent's trapped
exit to the existing orderly terminal path before ordinary info dispatch.
Ordinary mail remains in the original inbox; pending callback
work and relative receive timeouts do not execute during suspension. Returning
to the running receive loop starts the original relative timeout again,
matching OTP's plain gen_server timeout contract. Independent explicit timer
messages remain ordinary queued mail.

Status uses the standard sys tuple with the real process dictionary, original
parent and running or suspended state. The diagnostic module descriptor is
`dreamvm_native_service`, not an executable Erlang callback module. Typed
state uses `inspect_state` or `$opaque`; the raw default is `$opaque`.
Explicit raw system replies and their returned state are preserved. Raw system
hooks can run while suspended, but ordinary callbacks cannot; suspension and
resumption remain driver-owned transitions. Status metadata moves through the
same endpoint generation and process-owned cohort detach, so native-only
services need no BEAM helper. Parent exit, kill and VM shutdown retain the
existing first-terminal and state-retirement authority.

The bridge owns the BEAM-visible pid and mailbox. Off-scheduler host state asks
the scheduler to send, reply, register, exit, or manage timers through queued
effects. An explicit query channel covers the small set of authoritative reads
that cannot be answered from host-owned state. An idle scheduler is notified
when new effects arrive. Accepted child admission, activation, readiness and
cleanup requests notify that same ingress wake after publication. Their
existing lifecycle lane and shutdown gate retain ownership while the driver
is parked. Child senders wake the owner without activating host ingress.
The kernel's multithread Tokio park and the daemon idle wait listen on the
existing ingress wake even when no host-effect sender exists.

Typed and raw call handlers can suspend through one owned apply action. The
existing shared native endpoint submits the same target/arguments/caught
packet, and the driver retains original state and reply capability while the
resident executes BEAM. After parent restoration, a one-shot continuation
runs with a fresh callback-scoped context. Typed reply state is explicit in
`TypedCallReply<Reply, State>`; existing CallSet dispatch erases only the reply
type. Both drivers settle action chains iteratively, suppress continuation
entry after endpoint closure, and dispatch no second stateful callback during
the child operation. Typed started, cast, info and foreign callbacks use
`TypedAction<Service>`. Raw cast, info and continue callbacks share one owned
`Action<State>` loop, preserving before-next-message continue ordering across
apply. The superseded erly callback mapping/dispatch route is deleted; its
adapter supplies boot/hibernate metadata only. System replies retain their
original reply capability. Synchronous factories have no process context;
async factories borrow the original `ServiceInitContext` until state returns.
Native-only apply settles `Unavailable`
without seating BEAM. Ordinary deferred replies retain their existing
independent callback-loop behavior.

Generated process imports share the same original-process apply boundary.
Their preparation-only trait seals borrowed arguments and releases source
owners before an execution future or service action can retain the recipe.
A generated `_prepare` returns `ProcessImport<T>` for typed and raw CallReply
and Action consumers. It retains no callback borrow or second endpoint;
contexts borrow the original router's optional mailbox. Effect-only contexts
without that apply endpoint retain their existing effects and report Closed
from preparation. The existing state-aware continuation decodes the caught
result after original-home restoration. Unused descriptors independently
release their argument owners without scheduling BEAM. A preparation incident
closes effects and selects the original orderly terminal. Driver settlement
retains the state while independently retiring unpublished replies, actions,
results and continuations. A closed inbound endpoint waits for the original
reason slot through the existing lifecycle watch; orderly delivery wakes that
watch without clearing an earlier untrappable cancellation. Before readiness,
a closed initialization endpoint joins that same hook before any later factory
result can select a different failure or publish Ready. Cancellation contains
completed factory-state and panic-payload retirement independently of the
original selected cause.

Process-owned typed `call` prepares one ordinary `'$gen_call'` envelope and
publishes it through the resident monitor-alias request owner. Async, Thread,
Fiber, initialization, and serialized typed/raw service actions share that
protocol while retaining their own execution homes. The request selects only
its exact alias reply or matching monitor `DOWN`; timeout cleanup retires
already-published replies through the resident receive path before the context
accepts another mailbox operation. Dropping an admitted AsyncCtx or
initialization request future performs the same caller-preserving cleanup.
Thread and Fiber calls are synchronous. Service actions retain state and the
inbound reply capability until their request continuation returns or the
service terminates.
Successful caller preparation reserves one cold request holder before encoding
or publication. Service actions retain that same holder; preparation errors
remain inline and retire the original sources outside execution loans. Complex
resolver names use a separately preadmitted scalar holder that moves intact
through original-process apply without another allocation or encoding pass.
Transient cancellation guards retain their existing inline source custody.

Direct pid and local registered-name requests work in native-only runtimes.
`global` and `via` resolve under the original pid, mailbox, and dictionary
through the existing process-apply consumer; the request deadline starts after
that resolver completes. Dropping an active async resolver retains the existing
process-terminal apply policy. Ordinary `gen_server:call/3` remains an explicit
apply operation with its own exception behavior. External `Node::call` remains
a separate host-side API and keeps its overall deadline.

Real public controls retain the original caller PID, dictionary across moving
GC, via resolver mailbox effects, original Thread execution, expired alias
late-reply refusal, typed self-call refusal, caller abandonment, and typed/raw/init
state and reply custody. A formed request source destructor panic exercises
the original orderly terminal fence before seating: dropping its completion
sender early changes `system_limit` to fallback `shutdown`. The corrected
route preserves exact termination, suppresses the call continuation and target
callback, and independently retires source and service state. Native-only
direct calls use the same resident request path; only BEAM name resolution
returns `Unavailable` when no interpreter is installed.

Raw and typed gen-server callbacks receive a borrowed effect context after the
service pid is live, including during orderly termination. It exposes that pid,
sends, process monitoring, and explicit one-shot timers without lending the
callback a scheduler, substrate handle, or runtime handle.
Each operation queues directly on the service's ordered `HostOp` lane and never
waits for scheduler acknowledgement. The context is neither cloneable nor
`Send`/`Sync`, so service state and detached work cannot retain it. Raw `init`
and typed constructors remain state-only; raw `handle_continue` and typed
`started` provide the first context-aware callback before mailbox delivery.
Callback-requested raw exits and failed hibernation resumes wait for the same
selected hosted-exit source receipt before publishing completion. Readiness
means the exact deferred close is parked, rather than merely that preparation
has entered a retry. Source preparation retains its arguments through retries; only successful callback
termination publishes completion, while a panic watcher owns reason replacement.
Typed orderly termination captures the service's admitted directory generation.
Cleanup sends and timer cancellation use dedicated callback effects whose
consumers validate that generation and host attachment against the retained
deferred close. Callback-requested closes retain the terminal host payload,
while VM-requested deferred exits retain its tombstone. Both exact attachment
phases admit terminal effects only alongside the original generation-qualified
close claim. Cleanup sends retain the ordinary semantic send holder through
preflight, source construction, detach, and publication. Their collecting scope
borrows the same parked close and complete process inventory, restoring the
close on retry or unwinding. Native-only publication retains the same purpose
and generation at its existing HostOp cutoff. Normal resident effects still
require a live directory route. The callback capability does not make a
closing process available to regular senders.

ETF values entering through raw callback sends, replies, timers, and request
tags are classified against that service's VM throughout the complete nested
term. Exact-current identities recover local provenance, while stale and
foreign identities remain external; malformed exact-current identities fail
before an effect is queued.

Callback monitoring follows the BEAM's asynchronous contract: the context
mints a VM-owned monitor handle immediately, queues installation, and reports a
missing process through the later `DOWN` message. `demonitor` is the
idempotent, enqueue-only `demonitor/1` form; it neither reports active state nor
flushes an existing `DOWN`. The service's monitor set decides ownership; a
handle minted by another process or VM is not in that set and is a no-op. An unnamed
native-only VM rejects remote targets before queueing because it has no
distribution carrier. Link is deliberately absent: OTP's otherwise
asynchronous `link/1` retains a synchronous local `noproc` exception, which an
off-scheduler synchronous callback cannot reproduce honestly without
blocking. Self-termination stays in callback stop actions. Applied timer
state, demonitor status, and the acknowledged lifecycle verbs remain on
`AsyncCtx`, `ThreadCtx`, and `Fiber`, where awaiting, blocking, or cooperative
parking is explicit in the process-home API.

The native `memsup` service requests the node-wide largest process through its
ordered effect lane. The scheduler snapshots the shared live-pid set and sends
one asynchronous memory lookup to each pid's fixed owner. A process that exits
after the snapshot contributes no value. The final lookup reduces the result
and returns it as an ordinary service message. Neither the hosted callback nor
a scheduler waits on another scheduler or borrows a sibling's resident store.

The native `cpu_sup` service monitors each process that requests utilization
data. Its per-caller baseline is removed on the ordinary `DOWN` message, so
short-lived callers do not leave service state behind. Monitor establishment
uses the same routed host-effect path as other process monitors and therefore
preserves cross-scheduler and distribution ownership.

Every adapter-side termination, including setup rollback and supervisor stop,
uses the scheduler's owner-aware termination seam. Adapters may inspect or
mutate a child only through the typed admission operation; they never borrow
resident storage or remove entries directly. The scheduler owns native-route
closure, resource revocation, and the additional BEAM cleanup when that feature
is present.

`AsyncCtx`, `ThreadCtx`, and `Fiber` expose `reply` alongside `send`. Replies
use the process pid as their sender and pass through ordinary scheduler send
routing, including tracing, sequential-trace propagation, and delivery to a
process owned by another scheduler. `Node::reply(reply_to, value).await` is the
escape hatch when a process deliberately hands the reply capability to
detached work. It waits for bounded ingress capacity and rejects a capability
bound to another VM. In the selected composition, the capability's exact tag
and a `Send + 'static` typed value remain one semantic source until the
scheduler prepares the destination-owned reply. No host task constructs a
DREAM term or destination recipe. Synchronous hosts use
`Node::reply_blocking` with the same ownership contract.

Fibers are the exception to off-scheduler execution. Their coroutine stacks
run on the scheduler thread and cooperate through receive, send, call, and
sleep operations.

## Application-facing composition

### Embedding and runtime ownership

`Vm::start` creates one local runtime and returns access to its `Node`.
`VmConfig` can either lend an existing Tokio handle or let DREAM own a Tokio
runtime. Both feature modes configure the thread-home ceiling and shutdown
deadline. Queue backstops are off by default, preserving OTP's unbounded
behavior. When enabled, their process-owned counts follow deliveries through
the resident async inbox until owner commit, and thread or hosted-service
channels until the body receives them.
They are resilience bounds, not hostile-tenant isolation.

Native-only startup passes `VmConfig`'s checked process ceiling and compact
pending-work defaults into one `ProcessKernel` constructor. BEAM startup passes
those policies plus the distributed-spawn cleanup budget through
`SchedulerSeed` into scheduler construction. Both paths install their checked
values before the runtime thread starts and before `Node` publication. Host
runtime does not acquire `ProcessState` or `ResidentStore` or call a
post-construction policy setter on either path.

Boot-time native registration validation checks imports only. Application
environment accessor validation remains absent with the selected public
accessor surface until a bounded resident ETS lookup and typed decode
continuation exists.

BEAM-enabled startup assembles its scheduler from `dreamvm::SchedulerSeed`, a
runtime-free code, registry, and checked-policy image. The scheduler then runs
with either the host's lent Tokio handle or the runtime this crate creates for
the VM. Startup does not construct a temporary low-level `dreamvm::Vm`, create
a disposable current-thread runtime, or require a helper thread merely to drop
one.

`VmConfig::process_limit` sets one checked live-process ceiling for the VM.
BEAM processes, async/thread/fiber process homes, and scheduler-owned helpers
all consume that shared budget; sibling scheduler tables do not receive
separate allowances. BEAM spawns raise `error:system_limit` at the ceiling and
Rust starts return `SpawnError::ProcessLimitReached`. Separate `Vm` values keep
independent counters.

`VmConfig::atom_limit` selects a checked `AtomLimit` before any VM table is
constructed. Loaded BEAM names, dynamic BEAM atom creation, and
`Node::intern_atom` share that allowance across scheduler workers. Separate
`Vm` values have independent admission counts. Their packed atom identities
still share one process-wide registry, so this limit is a resilience policy,
not a hostile-tenant security boundary.

`VmConfig::distributed_spawn_cleanup_limit` sets the checked non-zero budget
for relationship cleanup retained after a linked or monitored remote-spawn
requester goes away. The default is 4,096 entries. Exhaustion closes the peer
which owns the new relationship; DREAM never evicts older cleanup or lets the
registry grow past the configured bound.

BEAM-capable embedders select scheduler workers with one checked
`SchedulerTopology` value. `SchedulerTopology::new(total)` starts every worker
with the full reported online count; `with_online(total, online)` keeps the
physical total fixed while selecting the initial reported online count. Both
counts are validated before startup, and the default is one physical worker
reported online. Under pinned residency every physical worker drives its full
event loop, admits local descendants, and participates in fixed-owner routing,
quiescence, and shutdown. The online count is observable configuration state,
not a drive or placement gate. Native async, thread, and fiber process homes
keep their existing execution contracts.

The `beam` configuration additionally owns:

- optional OTP-style library directories whose `<app>/ebin` children feed the
  filesystem code path;
- one immutable runtime and application bundle;
- ordered application startup requests;
- a VM-local BEAM environment;
- an optional child-command policy for bundled language tools; and
- native import validation policy.

Boot-time native import failures expose their missing targets as sorted typed
module/function/arity values rather than one comma-separated diagnostic.
Registration validation reports only imports and performs no ETS lookup.
Application startup follows the same rule. `BootError` has one matchable shape
in native-only and feature-unified builds: common lifecycle and runtime failures
stay flat, while `BootError::Beam` carries an opaque `BeamBootError`.
`BeamBootError::stage` classifies missing or invalid `kernel.app` metadata,
invalid application atoms, missing imports, child-command setup, runtime
services, and live executor failures. With `beam` enabled, typed source
accessors recover the concrete error without exposing implementation crates.
`as_application_boot_source` returns `BootExecError`; BEAM failures inside
the loader-config bootstrap remain available through that source. A nonempty
application boot calls the scheduler's shared `erl_prim_loader` config ensure
immediately after deciding it has work, before kernel application metadata or
instruction preparation can fail. A runtime service therefore observes the
seed from its abort callback on those failures. Empty Minimal startup remains
unseeded. `BootExecutor` repeats the same idempotent ensure before its driver,
without publishing a duplicate value.
`primLoad`, `kernelProcess`, `apply`, and node termination retain their detached
`OwnedTerm` reason. The standard `Error::source` chain retains the same values.

These settings belong to one `Vm`; they are not process-global. Filesystem
code paths are load-only unless `VmConfig::start_application` names an
application. An OTP runtime bundle starts `kernel` and `stdlib`; an Elixir
runtime bundle starts those applications and `elixir`. Additional bundled
applications start only when named explicitly. Configured application starts use
the boot driver's explicit success helper: a returned application error
becomes the existing typed application-boot failure before returning a
usable VM. Already installed runtime services follow the existing boot-abort
cleanup. Ordinary OTP boot-script `apply` directives
continue to discard returned values.

Rust embedders add filesystem roots with `VmConfig::library_dir` or
`library_dirs`, keeping paths as `PathBuf`s. `VmConfig::erl_libs` remains as
compatibility sugar for a platform-separated `ERL_LIBS` value.

During `Vm::boot`, after assembling the code path from `config.library_dirs` and
installing the runtime bundle, startup latches the VM's initial installation root
into `scheduler.init_args()` (resolving via `resolve_dream_root`, or falling back to
materializing an embedded OTP archive when present). This guarantees that
`code:root_dir/0`, `code:lib_dir/0`, and `resolve_dream_root()` keep their initial
installation identity consistently across subsequent code-path changes.

`VmConfig::child_commands` is the embedding counterpart to the CLI's
self-tool path. It gives one VM a private directory whose selected command
names point to the embedding executable, prepends that directory to the
VM-owned `PATH`, and supplies a private writable `HOME` when the environment
does not already have one. The guard lives with `Vm`, so independent VMs do
not share directories. Dropping the VM removes its directory. DREAM's own
hard-exit paths also release every still-live directory before terminating,
without making the directories process-global. The embedding application
remains responsible for dispatching those argv-zero names; host-runtime does
not depend on CLI policy or place command parsing in the VM core.
Entries use the platform executable suffix. Unix uses symbolic links. Other
platforms stage one local executable and prefer hard links for the command
names, falling back to copies when the executable and temporary directory are
on different filesystems or hard links are unavailable.

`SchedulerRuntime` is the lower-level bridge used by `Vm` and
`dreamvm-test`. It drives the configured scheduler workers on dedicated OS
threads, keeps the owned or borrowed Tokio runtime available to native hosts,
constructs the `Node` ingress handles, and joins every worker during teardown.
Its constructors return `SchedulerRuntimeError` for Tokio runtime and
scheduler-thread failures; service constructors retain the factory error in
`SchedulerRuntimeStartError`. It is runtime plumbing rather than the
application facade, whose `BootError::Runtime` preserves the same source.

`SchedulerRuntimeService` is the cycle-breaking extension seam for a higher
runtime layer that needs the live scheduler and its Tokio runtime. Its factory
runs on the scheduler thread after that runtime is entered and before OTP
applications start, so identity and other VM-local boot invariants are visible
to application callbacks. The service is driven after scheduler slots, begins
shutdown before the application drain, continues driving during the drain, and
finishes afterward. Dropping the runtime invokes its immediate abort path.
Application boot failure after construction also invokes abort before the
scheduler is joined. The service is owned by one `SchedulerRuntime`; two
embedded VMs never share one accidentally.

OTP-profile startup installs the canonical kernel I/O servers and the real
init relay before application boot. The existing idempotent kernel I/O
bootstrap registers `standard_error` and `user_drv` only when absent, leaving
`user` startup to the kernel's `user_sup`. This fulfills the selected
`standard_error:start_link/0` replacement's preboot premise without competing
for the kernel child's name. Application output and compiler warnings use those ordinary
I/O request/reply processes. Minimal startup without applications retains its
existing no-OTP-boot behavior.

The init relay gives OTP's asynchronous stop wrappers the registered runtime
owner.
Selected init-stop notices retain the same accepted action while runtime
workers perform cooperative shutdown. The primary settles applications and
advances the exact boot-heart notification before waiting for sibling drain
acknowledgements. Siblings continue ordinary service driving until that same
stop completes. A real immediate halt supersedes the pending stop. The existing
host shutdown deadline remains authoritative; expiry reports timeout and does
not claim a heart acknowledgement or consume the retained action as success.
Term and code publication remain admitted for callbacks until completion or
forced final teardown, when the runtime seals those owners.

The BEAM `VmConfig` carries type-erased service factories through both owned
and borrowed Tokio runtime boot. Factories start and drive in attachment order;
shutdown and abort release them in reverse order. If a later factory fails,
DREAM aborts the services already constructed before joining the scheduler and
returning the typed boot error. The doc-hidden `runtime_assembly` module lets a
higher workspace layer attach these services without placing
type-erased methods on `VmConfig` or `Node`. `dreamvm-node` supplies the public
named-node configuration built on this lower-layer seam.

### Services and supervision

The raw `ServiceSpec::gen_server` path (`raw_gen_server.rs`) exposes the
ETF-level `raw_gen_server::GenServer` callbacks with `erly-genserver-core`'s
`Timeout`, `SystemMessage`, and `SysReply` vocabulary, driven by a Rust service
home that follows `gen_server.erl`. `init/1` runs after name registration and
before the spawn returns; `init_continue` runs before the first message.
Replies and actions carry OTP's timeout, hibernate, and continue shapes; a
receive timeout delivers `timeout` unless another message arrives first, and a
system message restarts it. `sys:suspend/1` defers ordinary messages until
`sys:resume/1`, which handles them in arrival order. `sys:get_status/1`
answers `{status, Pid, {module, gen_server}, Items}`; the Rust state has no
term form, so the status omits OTP's `{"State", State}` item unless the
service's `handle_sys` answers. `sys:terminate/2` runs `terminate` and exits.
With `trap_exit`, `{'EXIT', Parent, Reason}` from the starting process stops
the service. `{stop, Reason, Reply, State}` runs `terminate` before sending
the reply, matching OTP's `try ... after` ordering, and every stop exits with
its full reason term. A panicking callback exits with `{rust_panic,
Message}`. `Context` sends, sets and cancels timers, monitors, and makes
same-pid `.beam` imports whose resume callbacks may stop or import again.
`ServiceSpec::hibernating_gen_server` adds `Hibernate`: a hibernate action or
an idle `HibernateAfter::After` deadline swaps in the dormant state, and the
next message resumes it.
`ServiceSpec::typed` describes codec-driven request, cast, and info protocols
without changing that lifecycle. Both paths share the receive, timeout,
hibernation, system-message, and shutdown drivers.
If the scheduler closes the host-effect lane while either driver is arming a
callback-requested receive timeout, the driver treats that race as VM shutdown:
it runs the service's ordinary shutdown callback and exits without a native
panic. An unavailable timer engine or an invalid local timer identity remains
a framework invariant and fails loudly instead of silently dropping the
requested timeout.
The raw path converts at its declared ETF callback boundary; the typed path
decodes and replies directly from DREAM terms, preserving alias tags and
shared binary backing. Typed timeout fields and `HibernateAfter::After` accept
`Duration`; typed stop, terminate, and resume-failure reasons use `OwnedTerm`.
After dequeue, selected typed decoding completes synchronously on the host task
through fixed positive work slices. Pending retains the same decode session
only while budgeted source work remains. Cursor capacity is admitted before
the session resumes; refusal returns `Delivery::DecodeRejected` with the
complete original envelope and the `Storage` cause. Header, metadata, role,
and output storage refusal is terminal for that delivery and is never retried
as foreign input. Decoder scratch therefore never crosses an asynchronous
suspension and does not need to implement `Send`, while the completed decoded
value retains the callback protocol's existing `Send` bound.
In the selected composition, the mailbox classifier has already validated a
system envelope before the raw adapter classifies its exact request payload.
A raw `ReplyTo` moved into deferred work preserves the complete reply tag,
including the nested `gen_server:multi_call/4` tag, beside its ETF response.
The substrate prepares their semantic reply source before publication, routes
it through the service's ordered lane, and retires that source if the lane has
closed. Conversion and closed-VM failures remain `ReplyError` values.

`SchedulerRuntime` treats a published trap continuation as runnable boundary
work even when the bytecode run queue is empty. It parks only after
`Scheduler::has_pollable_traps` is false. This is load-bearing for fibers:
reply, send, and other scheduler-side effects publish the fiber only after
their selected result is installed. An accepted call or timer arm waits for
its own terminal before the body resumes.

An unknown typed call stops with `{bad_call, Request}` by default, which gives
a monitored caller a prompt terminal result. The selected runtime installs
that exact reason before invoking `terminate`. If bounded construction or
resident admission fails first, it attempts to submit `system_limit` through
the same generation-bound terminal lane before retiring service state, and
does not invoke `terminate` without the exact reason. A stale or closed lane
returns the fallback source for contained retirement. Unknown casts and info
messages are dropped. Channel-specific foreign callbacks let an intentionally
open service choose a different reply, stop, or continuation policy.
Typed stop-with-reply actions run `terminate` first and guarantee the reply in
the same way as OTP's `after` clause. A panicking terminate callback therefore
does not replace the declared reply with a call failure; the panic still
becomes the process exit through the ordinary containment boundary.

`TypedCallReply::defer*` moves asynchronous reply work off the callback loop
without detaching it from the service lifecycle. Deferred tasks inherit the
service's pid as their failure owner: a panic becomes a structured
`{rust_panic, Message}` exit observed by call monitors and supervisors. Service
termination and VM shutdown cancel unfinished replies even on a host-borrowed
Tokio runtime. Caller timeout or cancellation retires the call alias but does
not cancel the server's work; a later result is safely discarded. Applications
that need truly detached work use a cloned `Node` and its reply capability
directly.

The selected watcher constructs one bounded `RustPanicMessage` from the caught
payload and shares that immutable DTO between structured reporting and the
ordered resident host effect. It does not build or detach a BEAM term. The
destination scheduler owns the later byte snapshot and exact
`{rust_panic, Message}` construction, while cancellation remains a separate
rootless outcome.

Hibernating services can replace working state with a smaller dormant
representation while retaining their pid and mailbox. They may do so after an
idle `HibernateAfter` deadline or immediately after a callback returns a
hibernate action. Typed services opt in with `TypedHibernate` and start through
`ServiceSpec::hibernating_typed` or `ServiceStart::hibernating_typed`.

`ServiceSpec` is the reusable application-facing start description for raw and
typed services. Its constructors select typed or raw callbacks and optional
hibernation; `.registered(name)` and `.pending_work_limits(limits)` carry the
remaining process policy. The same value starts directly through
`Node::spawn_service` or under `Child::service(id, spec)`, so a supervisor child
id stays independent of process registration. A typed factory may return the
service directly or `Result<T, E>` where `E: Encode`. The selected term-owner
composition also requires `E: Send + 'static`: it moves that semantic encoder
unchanged to the activated resident, constructs the reason under the exact VM
domain, and then selects the generation-bound startup-close terminal. A raw
ETF reason returned by the initialization callback follows the same
resident-only boundary through a bounded recipe. The separate pre-seat
`trap_exit` panic path materializes its fallback before any seat or name.
Admission refusal retires the exact source, while cancellation after a failed
async factory retires it under destructor-panic containment. The factory runs
inside the caught initialization step after name registration; a collision
does not invoke it. Successful bounded construction preserves the typed or raw
reason exactly in `SpawnError::InitFailed`. If either selected construction or
resident publication fails, `complete_selected_host_publication_failure`
instead attempts the portable `system_limit` terminal through the same
generation-bound authority.
`ServiceSpec::typed_async` and `hibernating_typed_async` lend an exclusive
`ServiceInitContext` through a boxed borrowed factory future and reserve the
pid, name, and pending-accounted mailbox first, then run their future on the VM-owned
Tokio runtime. They wait without a deadline by default; the matching
`*_with_init_timeout` constructors set a finite deadline. Calls that arrive
during initialization remain queued in mailbox order. Direct and supervised
starts return only after initialization is ready; cancellation, timeout,
supervisor stop, and VM shutdown drop the future and reap the provisional
process. Every supervised replacement invokes the factory again. Synchronous
factories and raw `GenServer::init` callbacks still run on a scheduler thread
and must remain short and nonblocking.

`ServiceStart` is the move-only counterpart for an already-constructed typed
value. It carries optional registration, hibernation, and pending-work policy
through `Node::spawn_service_once`, but is deliberately not accepted by
`Child::service`: a supervisor needs a reusable factory for replacement state.
The anonymous `Node::spawn_typed_gen_server` pair remains as compact one-shot
sugar when no extra policy is needed.

`SupervisorSpec` and `Child` provide Rust authoring over
`erly-supervisor-host-core`. They apply OTP defaults, validate the tree, and
support named-child `one_for_one`, `one_for_all`, and `rest_for_one` trees
containing native services, process-home factories, and nested Rust
supervisors. `Child::service` accepts a `ServiceSpec`; `Child::process` accepts
a factory for fresh `ProcessSpec` values. DREAM invokes those factories for the
initial start and every restart, so typed services, raw services, and process
homes receive fresh state while retaining their configured policy.
`SupervisorSpec::intensity(max_restarts, period)` takes a `Duration`. OTP
allows zero restarts but requires the period to be a positive whole number of
seconds; validation reports `SpecError::InvalidRestartPeriod` before DREAM
lowers that duration to OTP's integer-seconds representation.
`SupervisorSpec::pending_work_limits` applies only to the supervisor process.
Each child keeps the policy from its own `ServiceSpec` or `ProcessSpec` across
initial start, dynamic start, nested lowering, and restart.
Application code starts these trees through `Node::spawn_supervisor`; scheduler
borrows and erased child factories remain private lowering details. The public
child constructors cover raw and typed gen_servers, process homes, and nested
supervisors without exposing scheduler-owned state.

Group restarts stop affected siblings in reverse specification order, wait for
each monitor DOWN, and restart non-temporary children in forward order. A
finite `Shutdown::Timeout(Duration)` escalates to `kill`; zero is valid, while
sub-millisecond precision and values larger than `u64` milliseconds produce
`SpecError::InvalidShutdownTimeout` with the child id and supplied duration.
DREAM lowers the duration only after recursive tree validation. Unrelated
child exits received during that selective wait are replayed after the current
group settles. A nested Rust supervisor participates as one child and finishes
stopping its own tree before its parent continues. Its configured policy is
preserved: `BrutalKill` recursively kills the subtree, while a finite timeout
begins with `shutdown` and escalates the remaining subtree only when the
deadline expires. The nested supervisor publishes `killed` after escalation,
as OTP does for `exit(Pid, kill)`.

`Node::spawn_supervisor` starts initial children in specification order and
returns only after the complete tree acknowledges initialization. If an
initial child fails, later children are not started, already-started children
are stopped in reverse order, and the supervisor is removed before the error
returns. `SpecError::StartFailed` retains the child id and typed spawn, init,
timeout, or nested-supervisor cause.

The returned `SupervisorHandle` dereferences to its ordinary `ProcessHandle`
and serializes runtime child operations through the supervisor drive task.
`start_child`, `terminate_child`, `restart_child`, and `delete_child` follow the
OTP named-child lifecycle: termination retains a non-temporary specification,
restart starts that retained specification, and deletion requires a stopped
child. `children` and `child_counts` return consistent snapshots. Running pids
in those snapshots are bound back to the same `Node` rather than exposing raw
cross-VM addresses. Blocking twins are available for OS-thread applications.

Rust-authored trees accept Rust children only. BEAM `{M, F, A}` child starts
belong in an Erlang or Elixir supervisor, which owns the OTP `start_link`
handshake. A BEAM supervisor can still own a registered Rust service through
`dreamvm:spawn_native/3`.

### Process homes

`ProcessSpec` selects an execution home at construction:

| Constructor | Execution home | Use it for |
| --- | --- | --- |
| `ProcessSpec::async_task` | Tokio task | Async libraries and I/O |
| `ProcessSpec::thread` | Admission-controlled OS thread | Blocking libraries, FFI, and thread-affine work |
| `ProcessSpec::fiber` | VM-owned coroutine stack | Short, latency-coupled receive loops with straight-line control flow |

Construction and ordinary spawn calls infer the home. `ProcessHome` is the
sealed public bound for library helpers that accept any home; the same bound
works with direct `Node::spawn_process` calls and restart-safe
`Child::process` factories.

Every home has a pid, mailbox, links, monitors, exit reason, optional
registration through `.registered(name)`, and the shared `link_to_parent`,
`trap_exit`, `init_timeout`, and `pending_work_limits` options. Async and
thread bodies acknowledge initialization with `ready()` or their first
receive; fibers use the corresponding receive handshake. A failed or timed-out
initialization fails the spawn rather than leaving an unowned process behind.
`link_to_parent` accepts a successful DREAM-created `ProcessHandle` whose
private generation witness is still current. Direct and supervised starts
reject a handle from another VM with `ForeignProcessHandle` and reject a raw
PID-imported, address-only handle with `UnverifiedProcessHandle`, both before
reserving the child. The owner validates the generation again when committing
the link after initialization and before exposing a successful spawn result.
Restart and dynamic-child factories repeat that check for every fresh
`ProcessSpec`.
VM defaults and process-local pending-work limits compose by taking the lower
finite threshold for messages and signals. A supervised replacement reapplies
the local value with fresh generation-local accounting.
Async contexts expose `probe().await` for exact inspection at an owner turn;
thread contexts retain immediate `try_recv`. Both distinguish empty from closed.
Fibers provide `try_recv` without a closed state because their mailbox is
owned directly by the VM process.

Async unread mail remains in the resident inbox. One endpoint intent admits
bounded `ResidentNativeMailboxDetachSession` progress. Cancellation and take
arbitrate under its mutex; no decoder or user body runs there. Cancel before
commit preserves the source and prompts owner cleanup without needing the user
future to be polled again. Cancel after commit discards the independently owned
completion. Receive-trace settlement still precedes delivery, and an abandoned
traced result cannot satisfy a newer request generation. Close wakes waits and
retains independently owned committed results until their consumer retires them.

Async and Thread homes classify their
owned result synchronously in bounded positive work slices after all resident
borrows end. Pending means budgeted work remains in the same classifier
session. A cursor capacity request is admitted before resuming; storage refusal
returns one terminal `Delivery::DecodeRejected` carrying the complete source
and canonical cause. Non-storage role or schema failures remain loud contained
invariant failures.

Async and Thread `apply` and `apply_caught` lend the same exclusive context to an
interpreted child through ordinary callable and loading authority. The
original resident retains pid,
mailbox, dictionary, flags and group leader. The scheduler withdraws the
quiescent host attachment, lazily seats ordinary interpreter execution and
restores the exact original host before waking its Rust continuation.
`apply` keeps uncaught exceptions process-terminal; `apply_caught` returns owned
class, reason and stacktrace to the parent. Abandoning a dispatched apply closes
the context immediately and queues ordinary resident termination. Native-only
Async and Thread contexts expose no raw apply verb. `apply_fun` and
`apply_fun_caught` use the same
request, acknowledgement and cancellation owners with an owned fun target;
ordinary interpreter apply/2 supplies callable and exception semantics. Fiber
uses that same target and root authority while retaining its original coroutine
and boot-task restoration. Its cached-fun consumer suspends beneath both linked
Rust callbacks across distinct and identical-byte reloads. Old-code and purge
checks, forced collection, captured roots, unread mail and original-thread
callback and non-Send home-capture retirement remain under the same original
PID. Normal return resumes the original coroutine; monitored external kill and
VM close retire both callback captures and that coroutine without resuming it.
A real code-purger request also discovers the active old defining generation
through this parked ancestry, kills the original Fiber, and waits for its
terminal before completing purge. Resource owner-down and final-reference
destruction remain separate observations.
Isolated evaluation remains a separate operation.

Every home also exposes a VM-scoped resource-owner capability through
`resource_owner()`. Pass it to `Resource::new_owned` or `track_owner` when a
native resource must run `OnOwnerDown` cleanup. The scheduler captures the
capability after the pid becomes live and before the body starts. It is held by
the context, can be cloned into detached work, and is revoked before owner-down
hooks drain during exit. Application code never chooses a registry from a raw
pid.

Process-home construction is transactional after the pid is minted. If an
async body constructor panics or the OS rejects a thread launch, the scheduler
revokes the new owner capability, closes its bridge, removes the pid and any
registered name, then returns the spawn error.

`AsyncCtx`, `ThreadCtx`, and `Fiber` expose the same typed `send` operation for
pids and registered names, plus the same pid lifecycle operations: `exit`,
`link`, `unlink`, `monitor`, and `demonitor`. Sends are fire-and-forget. Async
lifecycle operations are awaited; thread and fiber operations follow their
homes' blocking-looking style. A link to a missing local pid returns
`ProcessEffectError::NoProcess`.
Async, thread, and fiber send, reply, and exit payloads must implement
`Encode + Send + 'static`. The runtime moves
that one semantic source to the scheduler without a resident word, heap borrow,
or prepared build plan. Borrowed payloads, `Rc` values, and thread-local
encoders are therefore not accepted. Send and reply report enqueue errors only.
Once accepted, the source owns its FIFO position; a later construction or
publication failure exits the source process rather than retroactively changing
the return value. Exit keeps an acknowledgement and can report a scheduler-side
construction or publication failure.
An async link validates without publishing state, then queues its commit in the
same poll that returns success. Dropping the pending future therefore creates
no link. If the target exits between validation and commit, the source observes
the ordinary linked `noproc` exit; a link that already existed remains intact.
`unlink` succeeds when the link or peer is already gone, as BEAM's `unlink/1`
does. Monitoring a missing pid succeeds and queues the usual `Delivery::Down`
with reason `noproc`. `demonitor` returns whether the monitor was still active.
An async monitor queues its commit immediately before its future returns the
`ProcessMonitor`; the scheduler may apply that commit just after the return.
Dropping a pending future leaves no monitor and no immediate `DOWN`; a later
`demonitor` is ordered after the commit on the same process-effect lane.
Remote pids use Erlang distribution when the VM runs as a named node, including
an embedded VM whose processes were created before its wire name was installed.
An unreachable peer produces the ordinary `noconnection` exit or `DOWN`. A
runtime without distribution returns `ProcessEffectError::RemoteUnsupported`.

`exit(pid, reason)` preserves the direct BEAM signal rules. An absent local pid
is a successful no-op, remote delivery queues `DOP_EXIT2`, `normal` is inert
against a different non-trapping process, and `kill` is untrappable. A fatal
self-exit is a terminal body boundary. Async and thread homes use a private
contained unwind recognized by their finalizer as `TaskFault::Exit`, retaining
the exact reason without producing `{rust_panic, _}`; a fiber terminates at its
scheduler suspension. A trapping self-exit with any reason other than `kill`
returns and later classifies as `Delivery::Exit`. Once an async exit future has
queued its effect, dropping it abandons only the acknowledgement.

All three contexts also expose scheduler-owned one-shot timers.
`start_timer` delivers `{timeout, Ref, Message}`; `send_after` delivers the bare
message. Both accept a local pid or registered name and return a
`dreamvm_term::Ref` that retains the minting VM. Keep this handle for later
reads and cancellation: it remains authoritative if the VM's public
distribution name changes, while its BEAM representation follows the live
wire identity.
`read_timer` and `cancel_timer` return the remaining `Duration`, or `None` once
the timer is inactive. The scheduler clock has millisecond precision: zero is
immediate, and a nonzero fractional millisecond rounds up so a timer cannot
fire earlier than requested. Async operations are awaited, thread operations
block their admitted thread, and fiber operations park cooperatively.

Each context can call `monitor_nodes` to subscribe to typed
`Delivery::NodeUp` and `Delivery::NodeDown` events. The operation returns the
connected-node snapshot after arming the subscription, so callers can seed
their current view without a gap. A concurrent connection may also arrive as a
node-up event; consumers should treat that duplicate as idempotent. For
`AsyncCtx`, queueing the subscription commits it. Dropping the pending future
abandons only the snapshot; the context keeps decoding later node events as
typed deliveries.

Each context also exposes `trap_signal`. On a BEAM-capable runtime it records a
process-owned subscription and classifies later `{notify, Signal}` events as
`Delivery::Signal`. Repeated subscriptions are idempotent and process exit
removes the subscriber. The native-only runtime has no OS-signal watcher and
returns `ProcessEffectError::SignalUnsupported`; it never reports success for a
source that cannot deliver.

Async, thread, and fiber bodies return
`Result<(), SelectedNativeExitSource>`; their
typed `stop` and `shutdown` payloads require `Encode + Send + 'static`. Panics
are caught at native process boundaries and become abnormal exits. Every
service and process home uses `SpawnError`: name collisions retain the existing
pid or port,
initialization failures retain an `OwnedTerm`, and thread or fiber allocation
failures retain their `io::Error` source. Thread homes report
`ThreadPoolSaturated { ceiling }` when full rather than queueing an unbounded
number of OS threads. `ProcessLimitReached` reports that the VM's shared
PID directory has no free admission slot; rejected starts do not leave a pid,
registration, resource owner, or thread permit behind. Supervisors wrap this
same error for child startup and reapply the limit to replacements.
`VmStopped` means the scheduler did not complete the spawn request;
`InitInterrupted` means an accepted startup ended before reporting
readiness or a typed initialization failure, usually because the process, its
supervisor, or its VM stopped.
`ForeignProcessHandle { pid }` reports the canonical projection of a link
parent owned by another VM. The rejected handle retains exact provenance, so
it cannot accidentally address an equal local pid.
`UnverifiedProcessHandle { pid }` reports an address-only handle imported from
a raw PID. It remains valid for observation and messaging but carries no live
generation proof for a spawn-time link.
`LinkParentGone` reports that an exact verified parent stopped after child
admission but before the ready link could commit; the unclaimed child is
reaped before the error returns.

### BEAM runtime plumbing

The `beam` feature adds adapters for runtime-owned OTP services:

| Adapter | Responsibility |
| --- | --- |
| `install_file_server_2` | File server and per-open file device processes |
| `install_code_host` | Snapshot object-code queries and live canonical loaded-module queries |
| `install_io_host` | Group-leader I/O protocol device |
| `install_global_host` | Local global-name registration and lookup |
| `install_net_kernel_host` | Node state, connect requests, tick synchronization, and node event forwarding |
| `install_erpc_host` | Supervised host endpoint for erpc spawn requests |
| `PgHostHandle` | Optional pg compatibility host and peer-event bridge |

The two `net_kernel` installers take the tick time in different units, and the
split is deliberate. `install_net_kernel_host` takes whole seconds, the unit
`-kernel net_ticktime` and `sys.config` use, and serves boot paths that have no
option map. `install_net_kernel_host_with_lifecycle` takes milliseconds,
because a tick time that came through `net_kernel:start/1,2` has already been
rounded up to a whole multiple of the tick intensity and need not be a whole
number of seconds. Seconds would silently truncate it.

The root adapters use one typed scheduler admission instead of publishing a
bare process and installing its host later. The file, code, I/O, global,
net-kernel, and erpc adapters admit an unnamed resident and prepared Active
attachment before guarded task start. Root gen_server admission also applies
its trap-exit policy and optional name before user init. Name collision remains
an immediate operation against the live candidate, followed by exact
synchronous rollback on failure; it does not claim simultaneous PID and name
visibility. Start and init unwinds remove the exact unstarted attachment
without invoking the user exit callback, run the scheduler's full process
teardown, then drop user state. Public capacity failures keep their established
system-limit error shape whether process reservation or attachment capacity
rejected admission.

Native child assembly builds one erased `SchedulerNativeSpawner` from the
scheduler's exact child-request sender and runtime handle, then installs it
through a scheduler-owned capability method. Host runtime does not reach
through `Scheduler` to mutate `ProcessState` or `ResidentStore`. The installed
capability remains the sole native-spawn entry; absence, replacement, and a
stopped request lane retain their existing `NotSupported`, replacement, and
`SchedulerGone` behavior.

Each per-open file device carries its move-only fresh-PID reservation directly
to the scheduler-owned `FileDeviceServiceDriver`. This driver is a nonresident
service, separate from the scheduler's `HostAttachmentStore`. It has no PID or
process-exit callback and receives only a concrete context for reserved mailbox
publication, liveness classification, and native message consumption.
The host's synchronous `spawn_local` does not return until a bounded
acknowledgement confirms that the exact directory generation, mailbox
resident, and driver tracking are published. Since the erly file host
constructs `{ok, DevicePid}` only after that return, a reply routed to a sibling
scheduler cannot let the caller's first I/O request race a Reserved or absent
PID. No PID-keyed reservation side map participates in this handshake.

The I/O host keeps OTP's formatter/device separation. In particular,
`io_lib` may return a raw integer from unicode `~tc`; the group-leader device
validates the resulting chardata before dispatching it to the sink. A negative
integer, surrogate, or value above U+10FFFF produces `{error, format}` without
partial sink output, which `io:format/2` exposes as a device-cause `badarg`.

`PgHostHandle` query methods synchronously admit commands to the host's ordered
lane and return futures for their replies. The BIF adapter converts those
futures to native traps, parking only the calling process. Dropping a reply
future does not cancel an admitted operation. Subscription references and
their `(owner, scope)` provenance live in the host task so a later ordered
owner-exit command can clean up a monitor even when its reply was abandoned.
The cleanup mechanism is complete, but the current scheduler assembly does not
yet invoke the pg-specific process-exit hook automatically.

The global host monitors every pid it registers a name for, and its drive loop
routes the resulting `{'DOWN', ...}` back into the registry so a holder that
dies without unregistering releases its name. Lookup was already correct
without that route (`whereis_name` gates on authoritative liveness and
reports a dead holder's name as free), but the registry itself would
otherwise retain the entry for the node's lifetime. The host binds its
registry identity to the supervisor process's pid, so those monitors deliver
into a mailbox the drive loop reads.

The `Supervised*Host`, `*Inbound`, `SubstrateWiring`, and raw installer types
are assembly seams. Normal services should use the facade's `Node`, service,
and supervision APIs.

The CLI's restartable on-demand distribution owner retains one hidden
`net_kernel` lifecycle fence. It closes task admission, cancels queued drive
messages, resolves pending connect replies as `false`, resolves pending
ticktime replies without leaking reply authority, and waits through the
supervised task watchers before the old distribution identity can be reset.
An admitted child's connect reply first keeps its ordinary live reply route.
A prepublication refusal can instead use that child's retained close
callback source, with the original envelope and captured generation. The
auxiliary task credit remains held through enqueue, so the producer fence
cannot precede that reply. Static hosts retain only their ordinary route.
Configured transport binds before boot and is claimed by its actual supervised
child. Bare static hosts retain their existing process-owned lifetime.

The distribution child uses that same compiled-child admission.
The original `erl_distribution` and supervisor bytecode owns live kernel
application environment validation, the `net_sup` process and startup errors.
Only the concrete `gen_server:start_link({local, net_kernel}, net_kernel,
InitOpts, [])` child binding enters the native transport host. Its original
child receipt owns registration, parent linkage and initialization readiness;
transport acquisition must not create another root process or supervisor.
Direct replies, auxiliary replies and parent-exit preparation use the admitted
child's original generation-bound resident effects. A configured child claims
the already-bound runtime; runtime startup acquires it through the same request
owner. Queue publication wakes the original transport scheduler before the
child waits for its startup or stop reply.

The compiled factory retains only the existing distribution queues, connection
state, tick-time state and effect sender. It retains no whole-VM Arc and does
not depend on thread-current VM lookup from its Tokio factory task. Transport startup and
stop remain on the existing distribution request queues. A stopped child
first quiesces its original host producers, then joins transport retirement
before its generation-bound terminal completion releases the supervisor.
The factory retains the immutable command-line or runtime startup origin for
`get_state().started`, separately from node-name type. Startup uses
the child's original mailbox apply to synchronize auth before its ready reply.

The actual `net_sup` auth child runs loaded OTP `auth` callbacks under the
original `gen_server` and `proc_lib` owners. Cookie-file startup uses the
original `auth:init/1`. Explicit configuration supplies immutable atom-cookie
initialization data through the private boot helper, which creates the real
protected cookie table under that child before acknowledging startup and
entering the loaded callback loop. Restart repeats the selected initialization.
The table and state are the sole managed cookie authority; no native auth
factory or managed cookie mirror remains.

Public cookie BIFs call that same process through the original caller's apply
engine, including while initialization is pending. Accepted requests survive
waiting-caller death. Raw term graphs, arbitrary peer keys, external GC and
legacy callbacks use the actual BEAM state, table and exception spine.
Distribution queries classify the selected value in BEAM before exporting an
atom cookie through the existing callback path. Non-atoms fail the handshake
with a typed error. An absent managed process selects `nocookie`; unmanaged
native hosts retain their separate original cookie capability.

Custom registrar callbacks preserve OTP process identity: `start_link/0` runs
supervised under `net_sup`, while `register_node/3` executes in the native `net_kernel`
child via caller apply.

This crate owns `dreamvm:spawn_native/2,3` (`native_children.rs`). The
functions are Erlang code in the `dreamvm` support module
(`sources/dreamvm.erl`, embedded as `DREAMVM_MODULE_BEAM`), which every VM that
runs BEAM code loads. Each such VM also registers one native child host, keyed
by its atom table, so the internal `'__dreamvm_host':start_native_child/4` BIF
reaches the `Node` of the VM that is executing it. A BEAM-mode `Vm` registers
its own `Node`. A VM whose schedulers another runtime owns gets one through
`NativeChildAttachment::attach`, which builds an attached `CoreVm` over that
VM's directory, atoms, node table and resources and adds the runtime's own
`VmNativeChildren`; `dreamvm-cli` loads the module into its `dreamvm::Vm` and
attaches it with the native `os_mon` workers. Stopping an attached host stops
only its timers, thread homes and resource owners.

The BIF answers at once when no Rust code has to run. It checks `Name` first
and returns `{error, {already_started, Pid}}` when it is registered, starts a
VM-provided type's service home directly, and reports an unknown type, which
the Erlang caller raises as `error:{unknown_native_type, Type, KnownTypes}`
with `dreamvm:spawn_native(...)` as the top stack frame. Otherwise the type
selects a link-time `CompiledNativeChildRegistration`. The BIF copies the
argument term, returns `pending`, and a host thread runs the registration's
`prepare`, which decodes the argument into a `ServiceSpec`, then starts that
service under `Name` and sends `{Ref, Result}` to the caller. The caller waits
in `receive`; no scheduler blocks on Rust decoding or initialization. The child
links to the caller, and a caller that exited meanwhile leaves the child with
`noproc`. A rejected argument returns `{error, badarg}`, a panicking
registration or initializer `{error, {rust_panic, Message}}`, an initialization
failure `{error, Reason}` with the initializer's exact reason term (see
`IntoServiceInit`), and a VM without a host `{error, notsup}`. Two
registrations, or a registration and a VM-provided type, that claim one type
name panic when the index is first built. This is Rust host interoperability;
it does not enable generated AOT or JIT execution. Rust-authored services and
process homes also start through their `Node` and supervision APIs.

## Ownership and lifecycle invariants

- The scheduler or process kernel is the sole mutable owner of its
  `ProcessState` and `ResidentStore`. Host tasks receive channels and handles,
  never raw state or Store borrows.
- BIF bodies and ordinary scheduler slots do not wait for Tokio work,
  filesystem work, host callbacks, or application-facing blocking calls. A
  runtime service may synchronously complete one bounded VM-owned cycle between
  slots; work which depends on a VM callback must pump the scheduler while it
  waits.
- A `SchedulerRuntimeService` callback stays bounded and never retains a
  scheduler borrow. A primary service may create one worker service for each
  sibling scheduler when it needs to drain scheduler-owned work across the
  topology. Each instance runs only on its scheduler's owning thread. On
  graceful shutdown the primary closes admission first, worker services drain
  and finish, and the primary releases shared resources last.
- Foundation ownership services are prepended to ordinary application
  services. They build and drive first, then finish or abort last, so dependent
  services can publish their final work during shutdown.
- Terms crossing a task, thread, or channel boundary are detached or converted
  to an owned representation. Heap words do not outlive their process heap.
- Public destination and call/send error contracts do not change when Cargo
  unifies the additive `beam` feature into a native-only requester.
- Atoms and node names use the canonical erly identity types. Runtime pids,
  refs, and ports retain DREAM's local-or-external provenance wrappers and
  project canonical values only at protocol and diagnostic boundaries.
- Registered names are bound to the mailbox-backed pid before a public spawn
  reports success. A collision fails the spawn and releases the new process.
- Dropping a `RustProcess` bridge closes its host input. Host panics are logged
  and become abnormal process exits when a pid is available.
- Native callback execution requires `panic = "unwind"`. Embedded boot rejects
  `panic = "abort"` because abort cannot be contained at a process boundary.
- Gen_call replies use alias routing. Cancelling a call unregisters its alias,
  so late replies are dropped instead of becoming mailbox messages.
- Process waits register a channel alias and monitor atomically. Exit,
  cancellation, and remote connection loss consume that one route.

## Cancellation, quiescence, and shutdown

Async calls and evals apply one deadline to bounded ingress, execution, and the
reply. A global or via call includes name resolution in that same deadline. A
call timeout or future drop unregisters its reply alias and server monitor; an
established remote call sends the matching distribution demonitor. Eval
cancellation also kills the transient BEAM runner when it has started and
reclaims a request that is still waiting for ingress. Source
compilation applies one deadline to its complete pipeline. A cancelled final
load can still have installed the module before its reply was dropped. Sends
complete once the scheduler accepts the message; they do not wait for the
receiver to consume it.

In the selected composition, source compilation uses the same typed eval
terminal for `erl_scan`, `erl_parse`, `compile`, and `code:load_binary`. Each
stage projects its tagged tuple, token list, forms, module atom, and binary as
same-backing `OwnedTerm` roles. No stage converts the result through an owning
raw term or ETF bridge. Cancellation consumes the active alias and runner; a
completed final load follows the ordinary module-install race described above.

`ProcessHandle::wait` has no built-in timeout. `wait_timeout` gives async callers
one deadline across monitor registration and the exit wait; dropping either
future unregisters its local monitor or sends a distribution demonitor after
remote establishment. A registered waiter receives the later exact reason. If
exit wins the registration race, the result is `noproc`.
`wait_timeout_blocking` provides the same bounded contract for host threads.
Timeout performs monitor cleanup and leaves the target running. This is monitor
behavior, not a retained process tombstone.

The blocking call, eval, source-compilation, introspection, lifecycle, and spawn
variants park their calling thread. They run directly on ordinary OS threads
and in `tokio::task::spawn_blocking`. A direct call from a multi-thread Tokio
task uses `block_in_place` so another worker can drive the executor; the async
sibling is still preferable because the rest of that task pauses. A direct
call on a current-thread runtime panics, as does a call from a DREAM scheduler
slot or fiber. Blocking calls, evals, and source compilation require an
explicit deadline. Calls unregister their reply alias on timeout; eval and
compilation also kill the active transient runner. Async start, stop, and spawn
operations await the scheduler directly. A spawn request retains cleanup
ownership until initialization succeeds and the caller claims the child, so
cancelling the future cannot leave an unowned process behind.
Process and memory introspection use async names by default and reserve
explicit `_blocking` twins for synchronous hosts.

`SchedulerRuntime::quiesce` fences work already accepted on the same HostOp
lane and drives finite runnable work until the scheduler reports drained. In a
wired scheduler set, a stable activity generation proves that no scheduler sent
new sibling work while the set was settling; a changed generation starts
another round. This includes transitive work such as an exit that kills a
linked process on another scheduler and then propagates again. Parked
processes, future timers, and idle long-lived services do not hold the fence
open, and unrelated producers are not pulled into the source lane's ordering.

`Vm::stop` first settles work that was already runnable across the scheduler
set, then asks OTP's
application controller to stop applications in controller order. The bounded
drain keeps timers and I/O moving while a managed stop callback is in progress;
an empty run queue by itself does not end that drain. Teardown is fanned out to
every worker before their threads are joined. The call reports `Drained` or
`TimedOut`.
Async shutdown wraps that outcome in `Result` and returns `ShutdownError` when
Tokio cancels or panics the blocking task which performs the join.
Async startup makes the same host-task distinction in `BootError`; runtime
construction panics caught inside DREAM remain the separate `BootPanicked`
variant. Both host-task variants preserve Tokio's `JoinError` as their source.
When a controller is running, it owns the kernel `shutdown_func`: the hook runs
once before the first application stop callback. A `VmConfig` shutdown
deadline bounds cooperative controller work and the surrounding runtime drain;
expiry is reported as `TimedOut`.
Detached and unsupervised processes do not hold application graceful shutdown
open. Remaining hosted services receive cancellation, without orderly terminate
callbacks. Their original supervised task joins initialization and the ready
driver, then emits the existing generation-bound exit completion only after
state and captures retire. Closing the mailbox or consuming its terminal reason
does not substitute for that receipt. The same shutdown deadline bounds this
retirement phase on owned and borrowed Tokio runtimes; unfinished retirement
reports `TimedOut`, never `Drained`.
Dropping without an explicit stop still stops and joins the scheduler, but
callers that care about graceful drain should inspect `Vm::stop`'s outcome.
An owned Tokio runtime is released only after the scheduler has joined; a lent
runtime remains the embedder's responsibility.

## Current limitations

- Shutdown deadlines do not preempt Rust code running on the scheduler thread.
  A blocking fiber, BIF, or runtime-service callback can delay both deadline
  observation and the final thread join. A hard wall-clock shutdown bound
  requires a separate process boundary; the in-process runtime cannot safely
  kill an arbitrary Rust stack.
- Pending-work limits have VM defaults and per-process overrides. Rust-owned
  memory and off-scheduler work remain outside BEAM heap and reduction
  accounting and need separate attribution and preemption designs.
- Host-runtime does not own distribution policy. `dreamvm-node` adds public
  named-node configuration above this crate and owns EPMD, listeners, peers,
  and distributed shutdown. Host-runtime does not configure peer seed lists,
  periodic reconnect sweeps, local clusters, or arbitrary release boot scripts.
  Runtime-profile and explicitly requested applications use the real OTP
  application controller. Multiple `Vm` instances remain independent VMs;
  naming them does not implicitly connect them.
- Coexisting VMs share one OS process, allocator, native code, tracing
  subscriber, CPU topology, and other process-wide facilities. This is not a
  hostile-tenant or crash-isolation boundary.
- `compile_and_load` and `compile_and_load_blocking` have no filesystem or epp
  context. They do not resolve includes or preserve source-file chunks like
  `erlc`.
- Rust-authored supervisors do not expose OTP's retired `simple_one_for_one`
  strategy or BEAM `{M, F, A}` child starts. Use named dynamic children in
  Rust, or put BEAM children under an Erlang or Elixir supervisor.
- The global host is local-node only. The net-kernel host implements a bounded
  subset and returns `{error, not_supported}` for mutation and control calls it
  cannot honor.
- The daemon does not boot an erpc host: inbound erpc continues through the
  BEAM distribution path, and `install_erpc_host` stays available until a
  scheduler-side forward exists. The pg host is an
  optional compatibility path rather than the interpreter's live `pg:*`
  implementation.

Durable product work belongs in the [backlog](../process/backlog.md) or the
[Rust interop issue register](../process/rust-interop-known-issues.md), not in a
chronological scope narrative.

## Where code lives

`src/process_tier.rs` holds the init handshake, the body aliases, the receive
timeout and error types, and the module declarations. Its concerns live in
children of `process_tier`:

- `process_tier/call_arguments.rs`: process-call and import argument custody
  for native process homes.
- `process_tier/mailbox.rs`: the native receive endpoint and the `TaskBridge`
  resident owner.
- `process_tier/home_effects.rs`: timers, send, reply and external process
  scopes shared by both contexts.
- `process_tier/async_ctx.rs`: the Tokio-task process context.
- `process_tier/thread_ctx.rs`: the OS-thread and fiber process context.
- `process_tier/spawn.rs`: terminal recipes, `ProcessSpec`, the spawn
  factories and the thread-tier pool.
- `process_tier/async_effect_cancellation_tests.rs`: scheduler-backed
  cancellation tests for the async context.

## Dependency boundaries

This layer composes `dreamvm-sched`, `dreamvm-node-substrate`,
`dreamvm-rust-process`, the process, term, atom, ETF, codec, messaging,
fiber, and resource crates, and the substrate-generic erly behavior
cores. Its optional `beam` edges add the VM, code server, ETS, distribution,
and BEAM-facing host adapters.

`dreamvm-cli` and `dreamvm-node` sit above this crate. `dreamvm-node` owns EPMD,
scheduler-facing distribution routing, inbound listener tasks, public embedded
node configuration, and network teardown. Its `DistributionRuntime` implements
`SchedulerRuntimeService`, so it can be driven by an embedded VM without
reversing that dependency. The CLI retains its process-level configuration,
topology/reconnect cadence, command-level OS-signal policy, and process
shutdown policy.
`dreamvm-native` sits above it as the public SDK facade. Keep protocol behavior
in its lower-level owner; this crate should add only the composition required
to run that behavior inside DREAM.

## Verification

Run focused tests for both feature modes:

```console
cargo test -p dreamvm-host-runtime
cargo test -p dreamvm-host-runtime --no-default-features --features native-processes
cargo test --manifest-path examples/native-supervision/Cargo.toml
cargo test --manifest-path examples/process-homes/Cargo.toml
```

The integration tests are grouped by responsibility:

- embedding and `Node`: `embed_gateway.rs`, `embed_runtime_service.rs`,
  `embed_runtime_compile.rs`, `embedded_application_boot.rs`,
  `environment_config.rs`, `node_eval.rs`, `node_call.rs`, `node_imports.rs`,
  `node_introspection.rs`, and `process_handle_isolation.rs`;
- services and supervision: `gen_server_roundtrip.rs`,
  `typed_gen_server_roundtrip.rs`, `gen_server_hibernate.rs`,
  `gen_supervisor_restart.rs`, `supervisor_spec.rs`, and
  `supervisor_spec_ui.rs`;
- process homes: `process_tier_sync.rs`, `process_tier_async.rs`,
  `process_tier_thread.rs`, `process_spec_ui.rs`, and
  `native_receive_trace.rs`;
- BEAM registration and host adapters: `native_spawn_seam.rs`,
  `file_server_2_*`, `file_open_device_read_line.rs`,
  `code_server_roundtrip.rs`, `io_*`, `global_name_server_roundtrip.rs`,
  `net_kernel_roundtrip.rs`, and `erpc_*`.

The Node call, eval, import, typed gen_server, and code-server query tests load
their BEAM probes through `dreamvm-test-fixtures`. Those tests do not compile
temporary Erlang source or skip coverage when `erlc` is unavailable.

Use the focused tests above while iterating. Cross-crate or runtime-boundary
changes join their owning integrated candidate under the
[working loop](../process/loop.md), which defines broader validation cadence.

Raw service terminate callbacks select the existing hosted callback send and
timer-cancellation lane instead of ordinary live effects. The original
resident generation and retained close remain the scheduler's permission:
selecting the callback purpose cannot authorize an unfenced or stale owner.
Queued alarm clears precede the same hosted-exit completion, preserving the
original source and cleanup ordering without replaying callbacks.

### Registered OS monitoring workers

The compiled native factories for `cpu_sup`, `memsup`, and `disksup` seat
ordinary `ServiceSpec` raw gen servers. Canonical initialization arguments stay
owned until the offloan factory consumer releases them. These workers ignore
initialization arguments, so registration imposes no extra graph whitelist.
Their internal raw service initialization uses Nil. No legacy native spawning
callback or alternate term carrier participates.

Alarm handling follows OTP's ordinary `gen_event` protocol: setting an alarm
can retain duplicate IDs, and clearing removes one occurrence. An untrappable
kill skips the worker's terminate callback; a restarted worker does not inherit
its predecessor's private alarm flags. Shutdown clears the current worker's
tracked alarms, not unowned alarms left by a killed predecessor. The real
restart fixture normalizes predecessor alarms before kill and preserves the
subsequent worker's alarm and terminate checks. OTP's `alarm_handler.erl` and
`disksup.erl` define these ownership and cleanup semantics.

Callback contexts borrow the VM's original monitoring configuration, bounded
blocking pool, runtime, and the hosted process's existing cancellation receiver.
Disk jobs retain original reply capabilities or send selected semantic sources
back to the same service. Cancellation is checked again before publication and
releases the job's existing token once. Encoder storage refusal exits through
the original exact-generation native exit lane; it cannot silently strand a
live service waiting for its worker.
Memory collection queries every original scheduler home and reduces only
identity and byte scalars. An unavailable home fails the query; it cannot become
a plausible local-only sample.

Dedicated scheduler threads retain the scheduler's existing drive context
through their synchronous loop, service callbacks and cooperative shutdown.
Ordinary BEAM turns reuse that exact VM installation; native-only runtime
composition keeps its native process-kernel drive path. The context is created
on the physical driver thread and restores previous thread-local state when
that driver returns or unwinds.

A dedicated driver's empty compute lane does not settle a retained off-VM call,
send or callback. It observes the scheduler's existing runnable-work predicate
and uses a bounded retry before the ordinary idle backstop. The original
semantic source, build and publication holders remain the only authority;
no independent wake flag or request copy participates.

Native-only dedicated drivers use the same bounded retry wait for original
HostOp and Rust-host receive custody. A drained compute pass does not make an
unfinished native mailbox detach idle; the existing holder observation keeps
its next pass eligible without turning a reservation refusal into busy work.

Sibling scheduler homes drive ordinary residents as soon as their original
worker readiness is established. Application boot may spawn children onto
those homes, so physical drive cannot wait for primary boot completion.
The existing one-shot service channel installs each worker service after
successful primary boot; until then the sibling drives without a service.
Startup refusal closes that channel and retains the shared stop, shutdown,
and thread-join cleanup. The multi-scheduler memsup callback law exercises
this production startup boundary through genuine OTP application boot.
