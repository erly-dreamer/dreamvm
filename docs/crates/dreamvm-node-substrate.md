# dreamvm-node-substrate

A busy bang result retains a drain-only wait for the original Port, distinct
from an accepted command completion. Trap-seat refusal returns that same wait;
accepted resumption nominates the original sender's retained request. Home
request identity continues to qualify scalar packet-failure callbacks.

Trusted VM host-effect lanes retain the original System allocation context
supplied by their process kernel. Resident effects expose that same context
for asynchronous host work without consulting another VM's ambient scope.
Standalone lanes retain no account; cloning a lane does not allocate or
reattribute existing backing. A resident effect lane can read whether its
exact admitted directory generation remains live. Hosted close consumers use
that same admission predicate to distinguish selected close from a disconnected
scheduler lane without another lifecycle state.

The original Home command request retains flat callback bytes, its arbitrary
owned iodata source and the actual admitted driver through RECEIVE refusal.
The OS source seat owns the original dormant worker and single busy snapshot;
RAM/IP tags qualify actual installed callbacks without decoding their input
before RECEIVE. Cancellation independently retires those original sources.
No replacement command or separate result owner is reconstructed on replay.


Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-node-substrate` connects native host code to the VM-owned process
runtime. It implements erly's synchronous `NodeSubstrate` trait without giving
an off-VM task direct access to the scheduler, `ProcessState`, or
`ResidentStore`.

The crate also owns the typed messages and handles that cross this boundary.
The scheduler consumes those messages; `dreamvm-host-runtime`, the public SDK,
and native BIF implementations produce them.

The host and callback boundaries are unconditional canonical consumers. No
migration selector or alternate owning-term effect lane remains.

The scheduler forwards its `beam` feature to this crate. Only that feature
links the classic Port transport and its port and inet dependencies; native
host operations remain available without those BEAM providers.

Classic socket host completion uses the same exact-generation resident HostOp
lane. The worker owns only the future and its completed host source; the original
task retains call coordinates, canonical seat and lifecycle admission. Acceptance
also qualifies that task's request IP and full Port. Stale or rejected completions
retire outside resident and heap loans, never authorizing table rollback from a
worker or resume recipe.

## Responsibilities

- Implement `erly_node_substrate::NodeSubstrate` as `DreamSubstrateTx`.
- Define `HostOp`, the ordered effects that native hosts and public process
  handles ask the scheduler to apply.
- Define `SubstrateQuery` and `QueryHandle` for authoritative reads that must
  run on the scheduler thread.
- Define `EvalHandle`, including bounded request ingress, channel-alias reply
  routes, and cancel-on-drop cleanup.
- Define `NativeCallbackHandle`, which lets native Rust work apply a BEAM MFA
  or fun and await its result away from the scheduler thread.
- Share the node-up and node-down forwarding tags between their scheduler
  producer and native `net_kernel` consumer.
- Carry acknowledgement and quiescence primitives used by public process
  handles and VM shutdown.

This crate does not own process state. It describes requests and translates
erly's substrate operations into those requests.

The messaging layer owns the data-only process apply arguments; this crate
reexports that exact type beside its completion transport. Arguments can retain either independent owned terms or one
Send-safe selected encoding source for a complete proper argument list. A
caller-sealed prepared argument packet moves the existing inert recipe transfer
with its exact owned roles; no borrowed Rust value enters scheduler ingress.
Both encoded forms restore the same original-heap installer. The declared arity is admission metadata, not permission to skip list validation.
Sealing invokes Rust encoding code outside resident loans; installation and
projection use the original process heap and its complete root inventory.
The source packet is available in native-only compositions, which report
unavailable interpreted execution without allocating a BEAM task.

Resident native service prompts retain their original PID and directory
generation through the existing HostOp lane. The scheduler joins them to the
resident's existing General Service membership; the prompt owns no work queue
or process state. Demand-driven receive endpoints coalesce prompts with one
existing effect receipt until actual owner entry.

Selected host send and reply sources require a registered native host subject.
Their enqueue receipt does not acknowledge destination delivery. Runtime-authored
ETS ownership notifications instead use recipient-qualified system publication
through the existing off-VM FIFO. The canonical PID directory rejects absent
recipients before enqueue; immutable PID identities and destination route
validation handle recipient exit afterward. System publication retains the
original source through refusal and emits no native sender trace.

Allocator observations use the normal scheduler query ingress. A request binds
an exact VM domain and normal home to an allocation-complete canonical message
delivery, then acknowledges only that home's publication attempt. A foreign
VM, wrong home, stopped scheduler, or retired caller cannot produce a synthetic
successful response. The caller must admit every payload, source role, route,
and reply seat before sending the batch. The source-bearing deliveries reuse
the selected arrival owner; this protocol owns no allocator accounting store.
The selected three-element allocator queries admit their complete batch before
publication and await each home's receipt through the ordinary trap boundary.

No-force process-info carries atom-only item metadata through the fixed-home
query lane. Its generation-bound completion returns through the original
caller's resident control ingress, not its mailbox. The target owner returns a
frozen detached result or asks the original invocation to use ordered signal
transport. A moved or unavailable fixed home cannot report false absence or
leave an admitted caller waiting on a dropped query. Completion consumption
rechecks the caller's current home and forwards through the existing HostOp
router. Moving and refused forwarding retain the exact reply in the trusted
HostOp FIFO, including an already frozen result. This internal protocol
adds no application query API or process owner.

Distributed-spawn connection binding uses the existing process-target query
lane. The exact requester owner validates the original request reference and
connection epoch; a primary distribution driver never reads a sibling's
resident state. The original outbound head retains its sources while awaiting
the scalar receipt. Dropped queries are retryable, not evidence of retirement.

## Ownership and data flow

`ProcessState` and `ResidentStore` belong to the scheduler. A Tokio task driving
a native host cannot borrow them, and moving either behind a shared lock would
weaken the runtime's ownership model. The boundary therefore has two
directions:

```text
native host or SDK handle
    HostOp -> scheduler drain -> ProcessState, ResidentStore, or distribution
    reply <- SubstrateQuery <- scheduler-owned authoritative read
```

`DreamSubstrateTx` performs work that is safe off-thread, such as allocating a
pid or reference and converting ETF values. State-changing operations become
`HostOp` values. The scheduler drains them at the start of a run-loop turn and
applies ordinary resident-owner, signal, send, timer, and distribution rules.
Local deliveries use the same Store mailbox and wake paths as BEAM sends,
including cross-scheduler delivery.

Scheduler-installed hosts bind their existing provenance-bearing DREAM pid
directly. They do not erase it to an Erlang value and reclassify it when an
async drive task starts, because final VM teardown may terminalize the identity
domain before that task is first polled. A host spawn that loses this race
returns the ordinary closed-effect-lane error and ends without minting an
identity or panicking.

ETF is a source-erased protocol boundary. Conversion classifies pid, port, and
reference values against the transmitter's VM throughout the complete nested
term: an exact-current identity recovers local provenance, while stale and
foreign incarnations remain external. Invalid exact-current identity fields
fail conversion before any `HostOp` becomes visible.

The `NodeSubstrate::Mailbox` associated type is `HostMailbox`, an opaque marker.
Actual mailboxes and process slots live in `ResidentStore`; resident-independent
registries and timers live in `ProcessState`. The host runtime installs native
process drivers and forwards their messages. Hosts that create additional
native processes, such as file devices, pair the substrate's pid allocation
with the corresponding host-runtime lifecycle wiring.

## Host effects

`HostOpSender` is the trusted, ordered lane for compiled-in host work. Its
unbounded `std::sync::mpsc` channel is paired with the VM's idle notification,
so an effect queued after the scheduler parks wakes it promptly. The
`without_wake` constructor is for synchronous drivers and tests that never
park; background schedulers must use the wake-aware constructor.

`EvalHandle`, `HostOpSender`, and their live-node/reply views retain the one
`VmIdentityDomain` supplied by runtime construction. The live-node view reads
the domain's atomic node/creation snapshot, while the reply view uses its
opaque same-VM identity. These are two views of one capability rather than
parallel registries or allocation tokens. Distribution owners can publish only
a complete `VmWireIdentity`; the substrate exposes no name-only domain
mutation that could retain a creation from another incarnation. Its typed
transition rejects rebinding while an old incarnation remains active, and only
the complete distribution-stop owner may return it to the non-distributed
snapshot.

The typed PID send and gen-call source helpers enqueue through the same
selected host-send lane. They retain the caller-owned reply DTO until selected
preparation admits its exact graph roles; they do not construct ETF copies or
introduce another delivery authority. The code query host uses these helpers
for live loaded-module filenames and the original inbound reply tag.

The `HostOp` surface covers:

- local, registered-name, alias, remote-pid, and remote-name sends;
- `gen_call` replies and distributed spawn replies;
- registration, process teardown, monitors, links, exits, node monitors, and
  native OS-signal subscriptions;
- native timers;
- BEAM applies requested by a native device or callback;
- off-VM eval and direct `gen_call` requests; and
- applied-quiescence fences used by runtime synchronization.

Effects carry provenance-preserving DREAM pid, ref, and port identities plus
detached DREAM terms. Canonical `erly-symbols` values appear only where the
substrate is explicitly adapting an erly protocol or wire boundary. Send,
reply, and exit effects retain the native process's exact pid as their origin.
Alias sends and alias-tagged `gen_call` replies classify the reference against
the VM incarnation: exact-current aliases use the local process/channel alias
registry, while stale and foreign aliases remain distribution targets. They do
not shortcut to a local mailbox; this preserves OTP's late-reply cleanup.
Reply construction also preserves the complete received tag rather than
rebuilding it from the routing alias. This retains
`gen_server:multi_call/4`'s outer monitor reference so OTP can correlate the
reply.

Async monitor and link creation use deferred host effects. The first operation
validates without publishing lifecycle state; the process home queues the
matching commit immediately before returning its handle or success. A dropped
acknowledgement future therefore has nothing to roll back. Link commit maps a
target lost after validation to the normal linked `noproc` exit path.

The synchronous `NodeSubstrate::monitor` implementation instead returns its
minted reference immediately and queues an ackless `HostOp::Monitor`. When an
external pid cannot be routed because distribution is unavailable, the
scheduler completes that already-returned reference with an immediate
`DOWN(noconnection)`. The acknowledged async APIs continue to report
`RemoteUnsupported` as a typed error without synthesizing a mailbox event.

`HostOp::TerminateLocal` reclaims a process slot and publishes its exit to links
and monitors. It is different from `HostOp::Exit`, which sends an exit signal
that a trapping process may handle. Public process homes attach an optional
acknowledgement to `Exit`; the scheduler reports acceptance after routing a
resident or sibling-owned local pid, silently accepts an absent local pid, and
queues a remote pid as `DOP_EXIT2` only when distribution is available. This
keeps native-only remote failure typed without changing internal hosts' ordered
fire-and-forget use. Composite native processes can register a
`HostExitControl` route so they dispose of owned children before their own
`DOWN` becomes visible.

In the ordinary runtime, supervised watcher panics cross the
same ordered host-effect lane as a `RustPanicMessage`. This sealed bounded DTO
is rootless and allocation-free to clone; it cannot carry `Term`,
`OffHeapTerm`, or `OwnedTerm`. The destination scheduler snapshots its bytes
fallibly and constructs `{rust_panic, Message}` under the exact resident owner.
Post-activation raw service initialization reasons use the same bounded ETF
recipe through `SelectedNativeExitSource::from_etf`. Typed initialization
errors stay as move-only semantic encoders. Neither form constructs a term
until the child has activated and its exact resident terminal accepts the
source.
Selected async, thread, and fiber process bodies use this same
`SelectedNativeExitSource`. Fiber body completion constructs its local
`TrapCompletion` recipe before waiting on the startup-ready terminal, but the
coroutine publishes and returns that recipe only after `Ready` wins. A
pre-ready initialization failure transfers the exact source into the startup
close. If cancellation wins while the recipe is still local, scheduler-owned
pending-future retirement drops it and the source under unwind containment.

Selected hosted-service exits publish a generation-bound
`BeginHostedExitSource`, then keep its prepared owner-exit transaction with the
resident while the callback runs. `CompleteHostedExitOwned` is an ordered,
rootless completion fence. Resident completion and supervised task outcomes
retain the generation captured at admission. Their purpose-specific enqueue
may cross Closing, but scheduler consumption requires the same retained close
(or the same live generation for a task failure). Ordinary resident effects
still require a live directory entry. An admitted `net_kernel` connection
query can retain its original `GenCallEnvelope` through that callback path,
including the original alias routing. It uses the same close-generation check
as a hosted terminate reply; it does not authorize ordinary sends after close.

## Authoritative reads

Some erly host operations are synchronous even though their answer lives in a
scheduler. `DreamSubstrateTx::with_query` uses `SubstrateQuery` to send a
request and wait on a one-shot reply from a later drain pass. Process-scoped
queries (`IsProcessAlive`, `ProcessSummary`, and `KillProcess`) follow the pid's
fixed admission owner. The destination scheduler is woken after a forwarded
query. A worker above the reported `schedulers_online` count continues its
complete local event loop, so a queued query or delivery is drained and applied
without moving the target or publishing a transient owner.

The other variants ask about node state. `Whereis` and `Registered` read the
shared node name registry, and `Nodes` reads shared connection state, so any
scheduler can answer them. A memory query fans out to every scheduler, and the
last resident-store contribution completes the node-wide result. If any sibling
has stopped, the aggregate fails instead of returning a plausible partial
total. Break-menu process, process-killer, system-info, ETS, and port views use
the same fail-closed rule. Process and port records come from their owning
scheduler and are ordered globally. System info and ETS snapshot the shared
environment once; the ETS fan-out is an availability barrier rather than N
copies of the same registry. `QueryHandle` exposes the fallible process-summary
and node-wide memory subset to off-VM SDK consumers, with async methods and
explicit `_blocking` twins.

An async wait suspends its caller. The waiting side of a blocking query must
not be the scheduler thread; production callers use a separate host or
application thread, leaving the scheduler free to answer.
Most host-facing trait reads degrade conservatively during shutdown: liveness
assumes alive, an unresolved name becomes `None`, and collection reads become
empty. `QueryHandle` instead returns `QueryError::SchedulerStopped`. Forwarding
preserves that one-shot failure behavior: if the resident scheduler has
stopped, the request is dropped rather than answered by the wrong owner.
Break-menu queries use a finite wait so a stuck scheduler cannot strand the
terminal.

The same rule applies to the synchronous erly timer methods. Arming and
cancellation carry a one-shot acknowledgement through the ordered host-effect
lane. The owning scheduler mints the timer reference, so the reference names
the correct wheel in a multi-scheduler VM, and cancellation returns the
remaining milliseconds from that wheel. The caller waits on its host thread;
the scheduler only applies the operation and completes the acknowledgement.
On a multithreaded Tokio runtime the wait uses `block_in_place`, allowing Tokio
to keep polling other host work. A borrowed current-thread runtime pauses while
the synchronous trait call waits, but cannot deadlock the timer operation: the
scheduler runs on its own OS thread and completes the standard-library channel
without requiring that Tokio worker. Calling either method on the scheduler
thread itself remains invalid because that would prevent the drain that answers
it.

`DreamSubstrateTx::new` has no authoritative query channel. It can resolve
names registered through that same transmitter, while arbitrary liveness is a
conservative `true`. Use this push-only form only for hosts whose behavior does
not depend on wider resident or process-state reads.

## Eval, calls, and native callbacks

Synchronous bounded ingress tries capacity immediately. On a full lane it
checks shutdown admission, yields once and retries capacity once; a second full
result waits on the existing Tokio reservation with a thread waker and a
gate-close notification. One reservation retains its FIFO position across
spurious wakes. Closing admission wakes every blocked reservation even while
the physical receiver remains alive; final publication still rechecks the
original shutdown fence and refusal returns the exact operation. Async and
`try_*` behavior retain their original contracts. No executor, runtime or
second HostOp queue is introduced.

The selected waiting strategy avoids keeping blocked host threads runnable
through sustained backpressure. Its measured owning-component tradeoff includes
higher CPU under short four-producer contention and longer completion after
capacity/close release; it is not a uniform throughput improvement. The gate
notification adds backing storage and the waiting adapter allocates a thread
waker only after both immediate capacity attempts fail.

External eval and direct-call requests use a bounded Tokio channel. Awaiting
methods apply backpressure; `try_*` methods report `EvalDispatchError::Full`.
In the ordinary runtime, `HostOp::Eval` carries one
`EncodeSource` per argument. Each source is `Send` and owns its exact
Rust value; the scheduler creates a destination recipe only after the FIFO
admits the request.
The selected `HostOp::OffVmSendSource` carries one
`SelectedHostSendSource`, which can retain an existing immutable owner, an
ordinary typed message, the complete scoped tag and value of a detached reply,
or an original caller-sealed recipe. Owned preparation moves that exact value
into the existing destination-admission state without encoding or forming a
build plan; import retains receiving-VM qualification. A sealed recipe uses one cold singleton holder admitted before request
publication. Moving that holder into the send source and restoring its original
roles and build plan allocate nothing and never repeat caller encoding.
These sources remain semantic while bounded ingress owns the FIFO head,
including across scheduler-local capacity retry, and every rejection retires
the exact source once.
The recipient-qualified runtime system lane uses that same source for
accepted shutdown work after cooperative external admission closes. It
checks the canonical recipient route, returns the original source on route
or channel refusal, and emits no native sender trace. Transferring an already
prepared ETF recipe allocates nothing; channel enqueue retains the existing
channel allocation contract. Physical receiver teardown still disconnects
this lane. Original `SelectedPortHome` requests also remain admissible while
cooperative shutdown drains: the scheduler qualifies the full Port and call
before enqueue, and the request retains its generation-bound resident
completion or original owner-exit receipt. This permits Heart's original Port
shutdown command after application shutdown closes external admission. It does
not admit new off-VM requests or bypass final scheduler execution suppression.
An awaiting dispatch takes its capacity wait before it deposits anything, so a
caller that gives up mid-wait (a timeout, a cancelled task) leaves no
completion sender in the eval registry. The reservation it acquires completes
synchronously, so the deposit and the queue happen with no suspension point
between them and the drain still always finds the sender.

Each request has a fresh local channel alias that is both its reply route and
its cancellation key. For a local direct call, that same registration monitors
the resolved server before the request is delivered. Reply, server exit, and
cancellation all consume it through the VM-wide alias registry, preventing
double completion and making `noproc` or the server's exact exit reason
available to the off-VM caller. Selected eval completes that route with a
typed return owner, raised class plus reason and stacktrace owners, or a
resource-limit result.
A value shaped like `{'EXIT', Reason}` therefore remains an ordinary return in the runtime.

Same-process requests cross the ordered ingress in a fallibly pre-reserved
single request slot. The resident adapter carries that slot unchanged, and
scheduler admission keeps it intact while capacity or route preparation asks
the original FIFO head to retry. Accepted admission takes the request into
the existing resident owner; terminal refusal retires its original source and
reply route through the same slot.

Cancellation uses the trusted `HostOp` lane rather than the bounded request
lane. `EvalCancellationGuard` can therefore queue alias cleanup from `Drop`
without blocking or losing cleanup merely because request ingress is full.
The scheduler unregisters the alias and its local call monitor and, for eval,
terminates the transient runner. A late reply to a spent alias is dropped by
normal alias semantics.

Selected admission is source-conserving. The completion sender and all
argument sources move into the pending holder atomically; if alias reservation
or holder admission rejects them, the scheduler restores the exact owners and
stops that drain pass. Autoload parks the already-built owned arguments beside
the same alias, and retry resumes that one request. Predrain cancellation,
autoload cancellation, runner exit, and shutdown each retire the remaining
source or owned result exactly once.

`NativeCallbackHandle` deposits a one-shot sender in a shared token registry,
then queues an MFA or fun apply. The scheduler runs the callback as a real BEAM
process and returns its ETF-encoded `catch` result. Request methods return the
feature-independent `NativeCallbackReceiver`, which supports await,
nonblocking, and blocking consumption while keeping selected result projection
off the scheduler. Selected MFA and fun requests compile rootless semantic
recipes before ingress; the host operation carries no raw DREAM term or
destination heap authority. A slot-scoped thread-local makes the correct VM's
handle available to native BIF code and is cleared at the end of the slot.

`EvalHandle` clones retain the VM's shared `VmIdentityDomain`. An embedded
runtime creates its host handle while the VM is non-distributed; named
distribution atomically publishes the complete node-and-creation snapshot
before startup returns. Provenance-bearing internal pids, references, and
ports follow that lifecycle without recursive rewriting. Host-operation and
query routing use the wrappers' domain-local keys. Raw canonical identities
are projected only for Erlang-facing traits, ETF and wire data, diagnostics,
and observability. Retained handles remain projectable after final teardown,
but alias minting then returns `EvalDispatchError::SchedulerGone`; public eval,
call, and wait APIs translate that terminal state into their typed
`VmStopped` errors.

## Failure and ordering contracts

- A closed trusted-effect channel is reported as `SubstrateError::ChannelClosed`
  or `HostOpSendError`; infallible trait teardown becomes a no-op during VM
  shutdown.
- A distributed spawn reply consumes the admitted request's retained carrying
  peer exactly once. Unknown, duplicate, and connection-pruned request
  references are infallible no-ops because no transport authority remains.
- Native host admission reports `SubstrateError::ProcessLimitReached`. This is
  distinct from a callback returning an ordinary `system_limit` term.
- ETF conversion fails before an effect is queued, so the scheduler never sees
  a partially converted request.
- A reply sender is deposited before its eval or callback op becomes visible.
  Failed dispatch reclaims the sender.
- Host effects retain their source-channel order. Effects and queries still use
  separate channels, so a query by itself does not order an earlier effect.
  `QuiescenceFence` supplies the explicit bridge: every scheduler reaches an
  applied-quiescent point, and the set repeats the round if applying work sent
  more cross-scheduler work. A later query therefore sees effects ordered ahead
  of the marker, including sibling delivery and transitive exit propagation.
  `QuiescenceAck::wait_timeout` gives lifecycle coordinators a condition-variable
  wait which distinguishes an applied fence, a dropped participant, and an
  expired bound without polling or cancelling the marker.
  The fence does not order a different producer racing through another sender,
  and future timers or independent host tasks do not hold it open.
- Every production effect sender wakes an idle scheduler after successful
  enqueue.
- The initial standard-library query sender has no wake handle. An idle
  scheduler discovers a new local query through the run loop's bounded poll;
  forwarding then wakes the resident sibling immediately.
- The scheduler's dirty-Rustler adapter wraps that same query sender with its
  primary wake handle because a dirty worker waits synchronously for the
  one-shot answer. Exact-pid, liveness, and registered-name submissions all
  use the common wake-and-wait path. A separate effect capability uses that
  typed request/reply lane only for dirty Rustler NIF send, routed by caller
  home and carrying a canonical detached owner; it does not expose the ordinary host
  effect sender. A stopped route rejects the enqueue, and a queued operation
  dropped during shutdown closes its reply, so neither case strands the worker.
- No callback or query may block a scheduler thread. Genuine asynchronous work
  returns to a native task or a scheduled BEAM process.
- Pids, references, and ports retain DREAM's exact local-or-external
  provenance. Atoms and node names use canonical `erly-symbols` identities;
  wire adapters project the other identities there explicitly.

## Layering and boundaries

This is a layer-7 crate. Its production dependencies stop below the scheduler
layer. `dreamvm-sched` depends on this crate to consume `HostOp` and
`SubstrateQuery`; this crate never depends on `dreamvm-sched` in production.
Scheduler integration appears only in dev-dependencies for end-to-end tests.

The following concerns live elsewhere:

- erly defines `NodeSubstrate` and the host behavior built on it;
- `dreamvm-process` owns lifecycle, signal, alias, and timer semantics;
- `dreamvm-sched` owns drain ordering, cross-scheduler routing, and BEAM apply
  execution;
- `dreamvm-host-runtime` owns native task supervision, mailbox forwarding, and
  process-driver lifecycle; and
- `dreamvm-node` owns distribution coordination and transport.

Pure Erlang `supervisor` and `gen_server` modules run as BEAM code. Rust-native
supervisors and services may use this boundary, but their behavior and
lifecycle policy do not belong in the substrate adapter.

## Validation

- `src/tests.rs` checks term construction, identity, routing, sender identity,
  registration, teardown, and closed-channel behavior.
- `tests/conformance.rs` runs erly's shared substrate conformance suite through
  a real scheduler drain and checks mailbox wake behavior.
- `tests/substrate_query.rs` proves that query-backed reads see authoritative
  state that a transmitter-local snapshot cannot see, including node-wide
  aggregation and stopped-sibling failure for every distributed query shape.
- `tests/native_timer_contract.rs` drives two real schedulers to prove
  owner-routed arming, sibling-destination delivery, and active, fired, and
  unknown cancellation results. It enters through a non-owner scheduler while
  retaining the fixed timer owner and covers a borrowed current-thread Tokio
  runtime.
- `src/eval.rs`, `src/host_op.rs`, and `src/native_callback.rs` contain focused
  ownership, cancellation, acknowledgement, and token-isolation tests.
- `dreamvm-sched` tests the drain's mapping onto real process, signal, timer,
  apply, alias, and distribution paths. Its deterministic quiescence cases
  cover local and sibling effects, transitive exit propagation, fixed owners
  above the reported online count, stopped participants, and a node-wide
  aggregate held open by a delayed sibling. Its online-scheduler cases prove
  that every physical owner continues timer, ingress, child-admission, and
  runnable progress.
- `dreamvm-host-runtime` integration tests exercise the boundary with the file,
  code, I/O, global, network-kernel, erpc, and Rust supervisor hosts.

Run the focused crate suite with:

```bash
cargo test -p dreamvm-node-substrate
```

Repository-wide layer and documentation checks run as part of `just gate`.

Scheduler binding controls carry exact VM and home identities, a scalar
current policy generation, and the requested CPU or mask restoration. They
use normal scheduler query ingress and produce typed application receipts;
this protocol owns no independent binding state and does not wait for homes
in the originating BIF. The service preserves realized state on OS refusal.

The original Port-home operation carrier reuses dreamvm-port's typed call and
settlement sources through an acyclic same-layer dependency. It retains the
full Port, original call IP, existing exact-generation resident completion
capability and cooperative cancellation token. No table, process word or
separate result cell crosses the lane. Input qualification returns the complete
source on refusal; withdrawn calls and stale results retire after owner loans.
The same home-request source retains an owned connect token and its original
target grant/wait through acknowledgement at the existing HostOp FIFO head.
Target resident signals still progress while later HostOps are withheld. No
self-completion is queued behind that blocked head.
The carrier is dormant until both target effects and original task completion
are joined. It does not authorize caller-local table settlement for sibling Ports.

Original Port-home completion wraps only an executed terminal. Deferred Effect
plans return unchanged to the owner rather than entering caller completion.
Accepted Write outcomes retain their original writer admission, suspension and
return role, so caller capacity refusal cannot issue the write again. The
original head may retain its connect token and target Wait while resident signal
service continues; it never queues the acknowledgement behind its own cutoff.

The original Port-home command source also retains classic caller-tag ETF decode
progress. This is the same source preparation used by selected UDP commands,
without a scheduler or table loan. A retry preserves its original iodata owner,
decode session and return role at the existing Home FIFO head. The scheduler
resolves decoder publication effects and opens the original callback only after
reply notice, payload and activity admission.

Sibling-home built-in Port tracer delivery retains the exact encoded frame,
original source roles and deferred same-VM reference saves in the existing
HostOp FIFO. Its captured sender names the canonical tracer home. Ingress
acceptance transfers custody but does not publish deferred saves; the target
uses the ordinary prepared trace write authority, and reservation refusal
retains that same frame at the existing FIFO head. Independent source
retirement happens after the Port table loan. No process identity substitutes
for the Port subject, and trace writes do not generate command SEND events.
The frame retains the fixed message, owned-target and optional match-result encoding roles together, including
each role's deferred identity saves until the original driver disposition.

Direct Port trace mutation travels as the original boxed trace-change request
on the existing HostOp lane. Its original acknowledgement is the only result
source. The exact caller PID remains scalar actor metadata, distinct from the
Port subject. Accepted work does not recheck caller liveness. Probe, enabled
callback and publication remain ordered behind the original Port Home head,
including an outstanding owner grant.

Port name transactions carry only the original canonical operation, Port and
call IP through that same Home ingress. Their existing resident envelope
qualifies the caller generation. A changed unregister target returns the
original uneffected operation for re-adjudication; accepted name events retain
that sole completion independently of caller cancellation.

The allocation-area query transports only an exact VM/Home-qualified checked
process-heap requested-backing subtotal through the original query ingress.
It exports no term words, allocator text, used-byte estimate or VM total.

The original selected Port trace frame may carry a one-shot driver-disposition
receipt for its source event holder. Its existing owning Port-home consumer
resolves that receipt only after actual driver disposition and contained source
retirement. Recoverable storage refusal retains the same frame and receipt;
queue acceptance grants no delivery acknowledgement. Frames without a waiting
source retain the original receipt-free transport.

Original resident effect capabilities expose their captured directory generation
for distribution transport admission. The transport request retains that
scalar and its canonical PID. CLI admission compares it to the existing
current directory capability without retaining a guard, and also checks the
original producer cancellation lifecycle. Generation presence alone does not
establish startup readiness.
