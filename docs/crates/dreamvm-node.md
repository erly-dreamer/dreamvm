# dreamvm-node

Selected sends bound at original admission to a connected controller never
request a replacement connection. The same ID is checked at each retained
encoding step, including the final synchronous frame-install step. A lost or
replaced connection retires the original wire sources without publication;
ordinary sends retain successful accepted-drop semantics, while off-VM calls
retain their existing server-down completion. This follows OTP `dist.c`, which
captures the connection ID during dsig preparation and checks it again after
encoding before queue admission. Originally cold sends still request a dial,
then bind once to the actual controller admitted with their encoding budget
before encoding can yield. The original controller ID is never reselected.

The selected ordinary native-fiber send head retains the original send Ref and
resident generation until frame admission and acknowledgment publication. Busy
notifications enter the same scheduler inbox before that acknowledgment. Its
first publication attempt occurs in the actual frame-admission turn, without
requiring a later transport flush or coordinator drive. Queue
refusal retains the installed head without replaying frame admission. Failure
retains a source-free completion phase after retiring wire sources. An enqueue
accepted before transport failure acknowledges admission; a preenqueue rejection
reports the original unroutable result. Cancelled or replaced callers cannot
consume an old operation receipt. The same terminal receipt remains retained
until queue admission succeeds.

Final observable halt keeps the existing scheduler control and fence consumers
running while withholding process dispatch. Distribution teardown consumes the
original worker FIFO and selected heads without dialing, encoding, or new term
admission. An installed send retains its admitted receipt; an unpublished source
retires before its source-free receipt. Original receipt admission refusal keeps
the same head and untouched suffix until the existing control consumer makes
progress. Final worker acknowledgements precede this drain, and peer identity
and EPMD retire only after it completes.

Layer: 9 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-node` coordinates Erlang distribution for one DREAM VM. It owns the
distributed node identity, listener, peer connections, and the routing lifecycle
between `dreamvm-distribution` and DREAM's process model.

This is runtime infrastructure, not the Rust application API named `Node`.
Application authors normally depend on `dreamvm-native`, start a `Vm`, and
use the `Node` returned by `Vm::node()`. Direct consumers of `DreamNode` must
also own a scheduler drive loop, process state, resident store, distribution
inbox, and Tokio runtime.

## Responsibilities

`DreamNode` owns:

- the local node name, cookie, visibility, and creation;
- EPMD registration or the configured EPMD replacement;
- the inbound distribution listener;
- one peer pool containing accepted and dialed connections;
- simultaneous-connect arbitration;
- distribution tick and receive polling across peers;
- outbound distribution signals and messages;
- node-up and node-down event production;
- remote link and monitor cleanup when a process or peer exits;
- reconnect state and per-peer backoff;
- distribution queue accounting and backpressure events; and
- the optional cross-node `pg` host integration.

The crate does not own a Tokio runtime, scheduler, `ProcessState`,
`ResidentStore`, standalone process table, application supervisor, or cluster
topology policy. It provides the coordinator that a runtime composition drives.

The optional pg host shares the coordinator's exact VM identity domain.
`attach_pg_host` validates both VM ownership and the current node/creation,
rejects a second attachment, and announces peers that connected before the
host was attached. A listener cannot be replaced in place while a pg host is
attached because the host owns incarnation-specific pids, mailboxes, and
monitor state. Final distribution teardown shuts down and detaches the host;
a later distribution incarnation must create and attach a fresh one.

## Public surface

The root module is the supported import path:

- `DreamNode`: coordinator and peer pool;
- `DistributionRuntime`: ownership of one node, its inbound listener task, and
  its optional EPMD lease, with two-phase network teardown around the scheduler
  drain;
- `NamedNodeConfig` and `VmConfigNodeExt`: public composition of that runtime
  service into owned or borrowed `Vm` boot;
- `NamedNodeBootError`: typed configuration, EPMD, listener, and host-install
  failures preserved through `BootError::Beam` at
  `BeamBootStage::RuntimeService`;
- `LocalClusterConfig`, `LocalCluster`, and `LocalClusterStartError`: an
  in-process full-mesh composition with shared EPMD and runtime ownership,
  typed partial-start rollback, member lookup, and deterministic shutdown;
- `EpmdLease`, `EpmdStrategy`, and `EpmdOwnership`: explicit ownership of an
  embedded or external EPMD service;
- `InboundListenerTask`: lifecycle owner for the off-scheduler inbound
  handshake task, including bounded shutdown;
- `InboundListenerEvent`: accepted peers and recoverable listener outcomes;
- `InboundAcceptor`: an owned listener that can complete one handshake on a
  caller-managed task when a lower-level integration needs it;
- `PeerDirection`: whether DREAM accepted or dialed a peer;
- `SeedDialOutcome`: newly connected and failed peers from a dial sweep; and
- `NodeCoordError`: configuration, lifecycle, callback, and transport errors.

`DreamNode::drive_scheduler_once` is the reusable scheduler-facing drive step.
It drains outbound work in production order, polls peers into the distribution
inbox, applies requested disconnects and node flags, reconciles backpressure,
and publishes events from the current peer pool. Immediately before polling, a
runnable process, pollable trap, or retained outbound head gives the peer read
a short drain window. An idle scheduler keeps the full 50 ms window, capped by
its nearest timer so
earlier drive work cannot make a BEAM timeout late. Tick and dead-peer handling
precede the bounded read in every case.

Node dependencies use the canonical owned-term boundary directly, including
the host runtime and its embedded VM facade. There is no alternate owning-term
callback or distribution envelope selected by a Cargo feature.

Both directions of the listen flag are applied. Clearing it drops the listener;
setting it again re-binds the address the node was last told to serve. That
re-bind takes a fresh identity incarnation, so it only proceeds while no peer
holds an identity from the outgoing one: the same constraint OTP imposes by
having no runtime `dist_listen` switch at all, only a `net_kernel` restart that
disconnects every peer first. A re-bind that cannot proceed is logged with its
reason rather than dropped silently.

`drive_scheduler_boot_once` performs the same complete cycle with a
zero-duration quiet-peer read. It is for boot executors that call it once per
bounded scheduler slot; the ordinary runtime chooses between its busy, timer,
and fully idle windows.

Peer teardown prepares a complete ordered inbox cohort before withdrawing the
controller or its relationship tables. An admission refusal quarantines that
exact peer and retains the cause for the next poll. Disconnect control reports
the typed refusal, while requested BEAM disconnects retain their intent on the
peer after their request queue drains. A reconnect cannot replace a peer while
that teardown is pending.

The source modules are private. Consumers should not depend on their layout.
The application-facing subset, including the concrete ownership and startup
error types exposed by named nodes and local clusters, is available from
`dreamvm_native::embed`. Application code does not need a direct dependency on
this coordinator crate to inspect those results.

### Construction and configuration

Application embedders use `VmConfig::named_node` after importing
`VmConfigNodeExt`. `NamedNodeConfig::new` takes a validated `NodeName` and a
cookie. Constructing the identity is the only fallible name boundary. An
explicit empty string is the empty cookie atom, with ordinary authenticated
handshakes. Its defaults are
visible distribution, an ephemeral listener, a 60-second tick time, and
`EpmdStrategy::Auto` at `127.0.0.1:4369`.

The construction cookie is the node's default. `DreamNode` resolves each
incoming or outgoing handshake through an optional asynchronous
`DistCookieResolver`. With VM auth queries installed, `VmCookieResolver`
queries the actual registered OTP auth process, including its initialization
mailbox barrier. The runtime drives the same VM while that query waits.
Only an atom cookie crosses the callback boundary; a non-atom or failed query
fails closed. An absent managed auth process selects literal `nocookie`.
An unmanaged native runtime reads its original default and peer capability,
with absence deferring to the construction cookie and an empty atom preserved.
Configure the resolver before listening or connecting.

Each handshake selects once after the final peer name is known and before its
challenge, then retains that value for reply and ack. Selection consumes the
original handshake deadline. Dropping its waiter prevents later handshake
resumption; an already accepted auth request may still complete under the
existing VM callback contract.
Builders select a different EPMD strategy/address, listener address,
visibility, long-name mode, or tick time. The tick time controls both inbound
and outbound distribution deadlines and the value reported by
`net_kernel:get_net_ticktime/0`. The original supervised kernel's selected
intensity also controls the wire divisor. Its configured-node claim applies
both values to the same node, dialer, and existing pool before readiness.
The configured startup consumer qualifies each original request's generation,
lifecycle, name domain and registrar before scripted listener publication,
then requalifies that same retained request before its startup reply. A
cancelled or stale queued claim cannot activate an otherwise dormant identity.
Every completed handshake receives that current configuration before pool
publication, including a detached preboot listener's result. Runtime changes
preserve the selected divisor for rounding, report an in-progress target,
lengthen live plaintext and TLS peers immediately, defer shortening until the
transition ends, and send auxiliary ticks to idle visible peers and every
hidden peer at the faster old/new cadence
during that transition. Auxiliary ticks join each peer's normal output queue
and are flushed non-blockingly, so a backpressured connection cannot freeze
the node coordinator.

The next tick query borrows each transport's actual last-write phase and
traffic eligibility, then joins the retained fleet transition's auxiliary and
completion deadlines. It stores no timer or copied phase. Static serving and
on-demand scheduler parks bound their existing idle waits by that absolute
deadline. The peer gather also caps its quiet read window by the same deadline,
including a shortening transition that retains the old peer interval. The
ordinary peer poll remains the periodic tick producer.

Named distribution supports multi-worker `SchedulerTopology` values. The
primary scheduler owns the peer pool; sibling schedulers publish ordered sends,
relationship operations, distributed-spawn work, and auto-connect requests to
that coordinator. Process-targeted completions re-resolve the resident's fixed
owner through the current PID-directory route. Node lifecycle events visit
subscribers on every scheduler while `net_kernel` and off-VM completion remain
primary-owned. The distribution foundation service starts before application
services and finishes after them, so worker operations queued during graceful
shutdown still reach the peer.

A send is one of the things that establishes a connection. Before the drive
cycle dials, it reads the sends parked for this cycle and requests an outbound
connection for every originally cold target absent from the peer pool, so a message
addressed to a node that has never been contacted rides the link it just
brought up rather than being dropped for want of a peer. Requests are deduped
by the queue's weak work index, so a burst to one cold node produces one dial. This
runs at the driver rather than at each send site because every producer of a
remote send parks on the same queue: the `!` operator, `erlang:send/2,3`, a
native host send, and an alias reply. In the selected composition,
`erlang:send/3` with `[noconnect]` resolves before tracing, sequential-token
advance, or distribution publication when no connection exists, so it parks
nothing. A dial that fails leaves the peer out of the pool and the message is dropped,
which is BEAM's fire-and-forget behaviour for a send to an unreachable node.

Selected sequential-token sends retain their exact VM reset stamp through
encoding and backpressure. The final frame commit checks that stamp before
publication. A stale frame returns to the same FIFO head with its retained
message owner and rebuilds without the token; its label is retired without
changing the OTP wire tuple. Selected owned exit publication checks the stamp
at synchronous connection admission, including each reverse-exit fanout peer.

Before each unpublished distributed-spawn stage, the original FIFO head asks
the requester owner to bind or revalidate its exact request reference and
connection epoch through scheduler query ingress. A pending or dropped receipt
retains the same stage and source. An owner-confirmed retired reference stops
the head; a changed connection fails through the existing reply path. A bound
receipt is checked against the current connection again before advancement.
Restartable distribution stop rejects unpublished spawn heads and suffixes
through their existing exact-reference `noconnection` reply path before their
sources retire. Installed frames remain owned by ordinary node-down handling.

The primary drive cycle also drains the VM-shared distributed-spawn cleanup
quarantine. An over-budget peer is removed before more outbound work or inbound
polling, and its ordinary node-down event retires retained cleanup and resolves
connection-owned relationships. Demand connects and periodic reconnect sweeps
exclude that peer until every scheduler home applies its node-down shard. The
same level-triggered fence removes an inbound replacement before it can carry
work. This is a correctness backstop, not topology policy.

`NamedNodeConfig` is deliberately an infallible value builder. Validation and
resource acquisition happen together at `Vm::start`, so embedders have one
typed boot-error path rather than a mix of constructor and startup errors.
Unsupported tick times are rejected before the service opens a listener or
installs `net_kernel`. Invalid text cannot enter the config until
the caller successfully constructs a `NodeName`.

The service factory constructs the coordinator directly in the scheduler's VM
identity domain, validates configuration, acquires EPMD, and listens. Listener
finalization atomically publishes the registered node/creation before the
listener can accept or the factory installs `net_kernel`; the remaining
VM-local registries are seeded before its queued registration can run. This
matches static OTP distribution startup: application callbacks and host
handles retained before service activation observe the same complete final
node identity. If
application boot subsequently fails, host-runtime invokes the service abort
path and waits for listener and owned-EPMD release before returning the boot
error.

One VM may own only one named-distribution service. Attaching
`VmConfig::named_node` twice is accepted by the infallible builder, then fails
startup with the typed `NamedNodeBootError::NetKernelAlreadyRegistered`
conflict. The first service is aborted and releases its listener and EPMD
lease before the error returns. That collision probe reads the VM's rooted
`ProcessServices` name registry. Registry occupancy is the authority for this
decision; the node service does not borrow resident storage or infer liveness.

The implementation attaches this service through host-runtime's doc-hidden
assembly seam. That seam is not re-exported by `dreamvm-native`; application
code sees only `VmConfigNodeExt::named_node` and its typed configuration.

### Dormant worker bridge

`DistributionWorkerBridge` and `DistributionWorkerEndpoint` are doc-hidden
assembly seams for a runtime which may activate distribution after a wired
scheduler set has already started. They are deliberately not a second node
runtime: `DistributionRuntime` remains the only owner of `DreamNode`, peers,
the listener, and EPMD. The bridge carries only a primary-side operation-queue
lease, weak worker send capabilities, the coordinator wake, and node name. The
primary scheduler remains the distribution coordinator; each non-primary
scheduler owns one endpoint. Workers never receive `DreamNode` or peer access.

The bridge is opt-in and is not connected to named-node boot or the generic
scheduler constructor. The unnamed `dreamvm erl` composition installs it when
assembling a multi-scheduler VM so a later `net_kernel:start/1,2` can activate
the already-running workers. Its constructor accepts the actual assembly-time
`SchedulerSet`, not a caller-built scheduler slice. Each endpoint records that
set's shared VM scope and assigned scheduler ID and rejects a drive from a
foreign VM or the wrong worker before consuming a command. The CLI does not
touch a dormant endpoint: the distribution-owner gate reads only its shared
phase before ordinary scheduler work continues. After activation begins, the
CLI drives the endpoint at scheduler boundaries.

Construction reads that VM scope through a purpose-specific non-latching
accessor. It does not create a general host-operation capability or activate
the bounded external-ingress lane. Activation validates the supplied primary
against the recorded scope and scheduler ID before acquiring the bounded sender
used only for the later VM-wide quiescence fence. The bridge retains that fence
capability for the active generation and releases it after terminal
quiescence.

Activation is generation-tagged. A transition reserves both its operation and
rollback generations before sending either, so exhaustion cannot leave a
partially applied generation. Before an endpoint acknowledges activation, it
observes the complete node/creation snapshot already published through the
scheduler set's shared identity domain, installs that generation's
worker-operation capability, and publishes any already-pending worker
operations. An older activation or quiescence command is an acknowledged no-op
rather than a state reversal.

Before activation, the owning composition opts the runtime into dynamic
workers with `DistributionRuntime::bind_dynamic_workers` and the scheduler-set
primary. That bind checks the node and scheduler share one atom table, records
the set's reply scope and primary scheduler ID, and creates a separate dynamic
worker FIFO. Activation rejects an unbound runtime or a runtime bound to another
set before reserving a generation, creating a capability, or publishing a
command. The dynamic FIFO holds at most 64 operation batches. Publication uses
a nonblocking lock attempt and an atomic queued count; a full or momentarily
contended FIFO leaves exactly one unsent batch with that endpoint. The endpoint
does not run ordinary scheduler work until the retained batch is admitted, so
later scheduler-owned operation families cannot overtake it or be discarded.
`DistributionRuntime::drive_dynamic_worker_ops` drains at most 64 operations
per primary drive so workers cannot monopolize a scheduler boundary. The final
unbounded `drain_quiesced_worker_ops` repeats the scope and primary-ID check and
is available only after every endpoint has quiesced.

The established statically named-node path keeps its original direct
`mpsc::Sender`/`Receiver` pair. It does not acquire the dynamic queue's mutex or
upgrade a weak capability during scheduler drives. Only an explicitly bound
runtime owns the separate dynamic receiver lease. An active bridge clones that
lease for the complete generation and its final quiescence publication; worker
endpoints hold only weak send capabilities. Dropping the borrowed
`DistributionRuntime` after activation starts therefore cannot strand a sender.
Once both primary owners are gone, a worker publication fails before it takes
any scheduler-owned pending queues and the endpoint cannot acknowledge the
command as applied.

Quiescence places the existing `HostOp::QuiescenceFence` on the primary
scheduler's bounded external-ingress FIFO, the same lane used by
host-runtime's public `Node` boundary. The scheduler set fans that fence out
and acknowledges it only after causally admitted scheduler work has reached
applied quiescence. After the fence, each endpoint publishes its final
operations before removing its capability and acknowledging. If that final
publication meets a full FIFO, the endpoint retains the batch and withholds its
acknowledgement until the primary drains capacity. The primary owner must then
call `DistributionRuntime::drain_quiesced_worker_ops` before it releases peers
or the registered identity.

Fence admission never waits indefinitely for a full bounded ingress: a full
lane fails the transition while leaving the bridge active. Once admitted, the
condition-variable wait uses the transition bound and distinguishes a stopped
participant from `FenceTimeout`. A failed or timed-out quiescence retains the
active capability and receiver lease so its owner cannot mistake an incomplete
barrier for safe teardown.

The owning composition must stop or separately fence producers using other
ingress sources before requesting worker quiescence; FIFO ordering cannot be
claimed across independent channels. A closed, timed-out, partial, or invalid
endpoint transition fails. If another endpoint may already have applied the
command, the bridge applies a compensating command under a newer generation on
every remaining live endpoint before reporting the failure. Transitions run on
an owned coordinator thread, so dropping the caller's wait handle does not
cancel activation, quiescence, or rollback.

This seam does not stop `net_kernel`, close peers, or reset visible node
identity. Those remain lifecycle decisions for the composition which owns
`DistributionRuntime`. After successful quiescence, the bridge does provide
one generation-ordered incarnation-reset command. Each endpoint drains the old
node-down and cross-scheduler effects and clears pending per-incarnation
distribution work without running an ordinary BEAM slot. The CLI owner uses
that command only after it has fenced ingress, drained final worker operations,
and fanned out every peer's node-down. It then consumes the lifecycle authority
to reset the shared identity domain and returns the bridge to its inactive
state for a later activation.

After quiescence, the stop owner also fails the original unpublished spawn
cohort before incarnation reset. The node head and suffix, primary outbox, and
bounded worker coordinator publish their exact-reference `noconnection`
events through the original scheduler ingress. Coordinator extraction releases
its mutex before publication or owned graph retirement and leaves nonspawn
operations in their original relative order. No requester query or wire frame
advances during this finalization. Installed spawn frames remain owned by the
existing connection node-down path. Incarnation reset services the original
ingress without clearing resident spawn reply state. Remaining failure events
reach their original homes through ordinary scheduler progress after reset.

A compensating activation rollback still cannot retract a live-node identity
already published by an endpoint. An activation failure after publication, or
a stop failure after listener admission closes, is therefore VM-fatal. A
composition which does not install the bridge pays none of this endpoint work.

`LocalClusterConfig::new(cookie).node(node_name, vm_config)` declares a full
mesh using validated `NodeName` identities. The cluster root acquires one EPMD lease, lends its actual address and one
Tokio runtime to every member, boots members in declaration order, and dials
each pair once in deterministic order. Startup returns only after each
coordinator and the BEAM-visible node registry observe every other member.
Default EPMD ownership is a private embedded daemon on an OS-assigned loopback
port. `tokio_handle` borrows a host runtime instead of creating one; `epmd`
selects embedded, auto, or external ownership.

Each member's `VmConfig` still controls its code, applications, environment,
process limits, shutdown deadline, and any previously attached VM-local
services. The cluster supplies the runtime handle and appends its named-node
service without replacing those services.

`DreamNode::start` takes a validated `NodeName` and constructs an idle
coordinator. It performs no network I/O. `with_epmd` selects a non-default EPMD
address, primarily for a private EPMD instance or test environment.

`DreamNode::start_dynamic` constructs a hidden, outbound-only node whose first
peer assigns its name and creation through OTP's NameMe handshake. Dynamic
nodes cannot listen or register with EPMD. The mode is primarily the building
block for an unnamed `erl -remsh` client. The handshake result is irreversible:
the initiator reserves that exact returned name and creation before its
challenge reply, and the coordinator commits the retained reservation to the
VM domain before inserting the connection into its pool or making it routable.
A live-pair collision closes the handshake because NameMe has no creation-retry
exchange.

Static listening selects its final creation after bind and before listener
installation. Values below `4` become `4`; a retained matching pair advances
the creation until it is free. The selected value is stamped into the
plaintext or TLS listener, the outbound dialer, the cached local identity, and
the VM domain before the listener can accept a peer. The active domain retains
that exact pair through listener detach and while peers remain.

Configure the node before listening or connecting:

- `with_visibility` selects visible or hidden distribution;
- `with_tls` selects TLS distribution for both inbound and outbound peers;
- `with_net_ticktime` sets the maximum silence interval for both directions;
- `with_tick_intensity` selects its validated keepalive divisor;
- `with_dist_buf_busy_limit` sets the distribution queue watermark;
- `with_io_accounting` installs the VM-owned wire accounting handle;
- `with_erl_dist_port` selects DREAM's fixed-port EPMD bypass;
- `with_epmd_module` selects an OTP-compatible custom `epmd_module`; and
- `with_native_callback_handle` allows that custom module's BEAM callbacks to
  execute on the VM.

Named runtime composition also retains the scheduler VM's original System
allocation context before distribution listening or dialing. Coordinator
drive and peer receive/decode enter it only while polling their original
futures; a pending poll restores the previous thread context. The detached
inbound handshake retains that same owner through task polling, cancellation,
and future drop. Standalone coordinators have no inferred VM allocation
owner. `IoAccounting` remains the separate wire-byte counter for
`statistics(io)`; this join does not classify every erly wire buffer as a
Binary allocation or enable `erlang:memory`.

The fixed-port mode takes precedence over a custom `epmd_module`. The default
`erl_epmd` path and fixed-port path use Rust I/O. A custom module calls into
BEAM and therefore needs both a native callback handle and a scheduler that is
being driven while the callback is outstanding.

A custom module sees OTP's argument shapes. `Name` is an atom on the listen
path (`listen_port_please/2` as well as `register_node/3`) because
`net_kernel` converts it once before `Mod:listen(Name, Host)`; it is a list on
the setup path, where `inet_tcp_dist:splitnode/3` produces it. A
`listen_port_please/2` answer of `{ok, 0}` means the module has no opinion, so
the node keeps the listen port it was configured with rather than forcing an
OS-ephemeral one.

The fixed-port mode resolves `name@host` itself. A host that resolves to
nothing fails the connect, naming the host, rather than falling back to
loopback and reporting a local service's handshake as the named peer's.

### EPMD ownership

`EpmdLease::start` applies the process-level EPMD policy without depending on
CLI arguments or process-global state. `Auto` borrows a reachable daemon and
otherwise starts an in-process host. It decides by speaking the protocol, not
by opening a socket: an unrelated service holding the port answers a connect
just as readily as a daemon would, and adopting it would send every later
registration and lookup somewhere that cannot answer. A port held by
something that is not EPMD therefore reads as unavailable, and the embedded
bind that follows fails on the busy port with a typed error naming it. `Embedded` always hosts one, while
`External` leaves the service to the application or operator. The returned
address includes an OS-assigned port when the configured port is zero.

Keep the lease alive while nodes register through it. `shutdown` waits for an
embedded task to release its listener; dropping the lease only signals that
task. Several local nodes may share one lease, or separate VM compositions may
own separate leases. `LocalCluster` is the application-facing shared owner:
member services borrow external views of its lease, and the cluster releases
EPMD only after every VM stops. This is discovery-service ownership, not
process or memory isolation.

### Listening and accepting

`listen` binds the configured transport and establishes the node's registered
identity. The default path registers the port with EPMD. Fixed-port mode skips
EPMD. A custom `epmd_module` supplies registration and port-selection
callbacks. Static activation commits the exact registered identity to the
shared VM domain before the finalized listener can be detached or accept its
first peer. Re-listening first tears down the old listener and resets that
incarnation only when no peers remain; with a live peer it returns
`ListenerRebindWithActivePeers`.

Each coordinator retains a non-cloneable incarnation token from reservation
through complete stop. A fresh coordinator sharing an already-distributed VM
domain cannot reset or claim the incumbent even when it presents the same
wire identity. A detached accept task also owns admission for the incumbent;
re-listening returns `ListenerRebindWithDetachedAdmission` until that task is
cancelled or settled. The detached acceptor and its task carry an opaque
pointer identity for the exact coordinator which detached them. Restoring or
settling against another `DreamNode` returns a typed
`ForeignInboundAcceptor` rejection without changing the destination or
releasing the source fence; low-level callers recover the still-live acceptor
from `InboundAcceptorReattachError` and return it to its source. Peer-free
re-listen first closes and fences admission, consumes the old token, and only
then reserves and binds the next incarnation. A failed pre-publication bind
drops its reservation, allowing a clean retry.

Inbound connections can be handled in four ways:

- `InboundListenerTask` is the normal runtime driver: it starts one handshake,
  returns completed listeners to the node, and cancels pending accepts during
  shutdown;
- `accept_one` completes one handshake inline;
- `accept_loop` accepts a bounded or idle-timeout-bounded batch; or
- `detach_acceptor`, `InboundAcceptor::accept`, `reattach_acceptor`, and
  `register_inbound_peer` move a handshake onto its own task.

`InboundListenerTask` uses the detached form internally. The registered
identity remains cached while the listener is detached, so outbound terms
retain the correct node name and creation. Its `shutdown` operation aborts and
joins an idle accept before returning, then leaves existing peers and the
cached identity available for a graceful scheduler drain.

`close_dist_listener` stops new inbound connections while retaining the
registered identity for existing peers during drain. `stop_listening` also
clears the coordinator's listener-local identity cache, but it does not reset
the VM domain. Only complete runtime shutdown resets the domain, after peers
and their old-incarnation work are down.

### Runtime composition and teardown

`DistributionRuntime` keeps one `DreamNode`, its `InboundListenerTask`, and an
optional `EpmdLease` under one owner. `service_listener` settles completed
handshakes and keeps one accept task in flight. Fixed-port EPMD bypass uses no
lease; ordinary nodes retain the embedded or external lease selected by their
composition root.

It implements `dreamvm_host_runtime::SchedulerRuntimeService`. The scheduler
runtime can therefore construct and drive distribution on its owning thread
without host-runtime depending upward on this crate. Service shutdown maps
directly onto the two phases below, including the immediate-abort path used
when an embedded runtime is dropped rather than stopped.

Shutdown is split at the scheduler boundary. `begin_shutdown` cancels and
joins the listener task while preserving existing peers and the registered
identity. The surrounding runtime then drains applications and scheduler work.
`finish_shutdown` clears the identity, disconnects peers, and shuts down EPMD
last. It consumes the coordinator's incarnation token only after detached
admission has been joined and the peer pool is empty. Abrupt coordinator drop
does not use token destruction as an implicit reset; it leaves the identity
fail-closed for the VM owner to terminalize. Separate compositions do not share
task, peer, listener, or EPMD
ownership unless the caller deliberately supplies a shared external service.

### Peers and reconnects

`connect` establishes one outbound connection. Accepted and dialed connections
enter the same pool, keyed by node name. When both nodes connect at once,
`DreamNode` applies OTP's deterministic node-name arbitration so both ends keep
the same physical connection.

A demand-connect whose target is the live node's own name succeeds as a local
no-op. The shared coordinator resolves it before peer setup, so neither the
BEAM BIF path nor the native net-kernel host can dial the incumbent listener,
install a self peer, or disturb listener and teardown state.

`dial_seeds` converges a static seed list without replacing healthy
connections. Passive peer loss records reconnect state. `reconnect_dropped`
redials due peers with exponential backoff. Scheduler-owned runtime plumbing
uses the hidden `reconnect_dropped_excluding` seam with the VM's current
distributed-spawn cleanup quarantine, rather than exposing that internal fence
to ordinary topology callers. An explicit
`disconnect_and_fanout` does not schedule an automatic reconnect; operator
intent wins. The lower-level `disconnect` is for shutdown and transient runtime
tools that have no local link or monitor state to release.

The named-node embedding primitive does not install a seed list or call
`reconnect_dropped` on a timer. OTP reconnect is demand-driven; a periodic
topology convergence policy belongs to a cluster composition that explicitly
owns its seed set and cadence.

`LocalCluster` establishes its declared full mesh once during startup. Passive
connection loss is still recorded by each coordinator, but the cluster does
not run `reconnect_dropped` or a periodic seed sweep. Production discovery and
healing cadence require an explicit higher-level policy.

`LocalCluster` also exposes a per-member failover primitive. `kill`
(`kill_blocking`) gracefully stops one member's VM while retaining its declared
`VmConfig`: its peers observe an ordinary `nodedown` and its node name is
released from the shared EPMD, so the member's identity is free for a
same-identity restart. `restart` (`restart_blocking`) boots a fresh incarnation
from that retained config against the surviving cluster's shared Tokio runtime
and EPMD lease, re-registers under the same node name (local takeover), dials
every currently-running member, and returns only after the full mesh is visible
to every member again. `node` returns `None` for a downed member and
`is_member_running` distinguishes down members from unknown names.
`LocalClusterMemberError` reports an unknown member, an already-down kill, an
already-running restart, a restart boot/connect/convergence failure, a link
operation on a down member or a failed control lane, a heal failure, or a
cancelled or panicked blocking task.

`LocalCluster` also exposes link-level partition/heal. `sever` disconnects one
member from another (one side fanouts `nodedown`; the peer observes the closed
link on its next drive) without stopping either VM, so a third member bridging
the two stays connected to both. `partition` severs every link crossing between
two groups. `heal` reconnects every severed link (both ends observe `nodeup`)
and re-verifies the full mesh; `severed_links` reports the current set. The
cluster runs no reconnect timer, so a severed link stays down until `heal`.

`LocalCluster` also exposes frame-level inbound message faults:
`drop_messages(from, to, count)`, `reorder_messages(from, to, window)` (release
each window reversed), `duplicate_messages(from, to, count)`, and
`clear_link_fault(from, to)`. These install a `DreamNode`-side
`LinkFaultController` (via the distribution-control lane) consulted in `poll_all`
between the concurrent socket gather and the per-peer route. Only application
sends are faulted; control frames pass through in order, so the connection's
bookkeeping is never corrupted. The controller is empty in production and carries
no cost there.

Connection-level partition/heal is built on `DreamNode::disconnect_and_fanout`
and `connect`; frame faults are a receiver-side simulation. Byte-level
corruption, a time-based `delay`, and a TCP-free in-memory transport are not
here: they need the pluggable-transport trait (testing-experience.md pillar 2,
the cross-cutting increment).

### Drive loop and routing

`drive_scheduler_once` is the normal runtime drive step. Call it between bounded
scheduler batches. It flushes scheduler-owned outbound queues before polling
all peers concurrently, then pushes typed distribution events into the
scheduler's inbox. The scheduler remains the single owner that mutates process
state and drains that inbox on its next slot. At the final boundary before the
peer poll, the driver uses a short window while work is runnable or a trap
needs polling, or an original outbound head needs its next bounded turn. A
parked caller does not make that head idle. With none, it uses the smaller of
the normal 50 ms idle
window and the time until the nearest timer. Only a scheduler with no runnable
work, pollable trap, retained outbound head, or nearer timer takes the full
idle window.

The driver reaches the scheduler's parked outbound work through
`Scheduler::dist_outbox`, claiming the whole outbox at once. It names no
process storage: the outbox is resident-independent scheduler state.
The driver asks one question that concerns residents, and it is a separate
scheduler method: the `{nodedown, Node}` fan-out a failed dial owes. It does
not ask whether the process that parked a link or monitor is still alive: such
a setup is sent even if its process died in the same slice, because the exit
queues the matching link-death EXIT or DEMONITOR behind it in production order.

`drive_scheduler_boot_once` preserves that ordering but does not wait for a
quiet socket. It still services transport ticks and dead-peer checks. This
prevents a per-slot boot hook from multiplying the normal read window into
startup latency while retaining the production drive step's adaptive cadence.

`poll_all` remains available for transport-focused integrations and tests that
own a distribution inbox directly. Such callers must drain the inbox
themselves. Keeping only the socket poll alive produces a connected peer that
does not deliver process messages.

The scheduler's parked outbound queues are where every remote-target signal
lands: a BEAM `!` to a remote pid, and equally a Rust host's `HostOp::Send`
with a remote `SendDest`, plus links, exits, monitors, group-leader controls,
and spawn traffic. A pg scope's `discover` / `local_data` / `update` protocol
traffic reaches distribution this way and no other. Each committed signal takes
the next stamp from a per-scheduler counter, and one claim merges the queues
back into stamp order. A drive cycle installs that claim as one durable ingress
on the node. Claiming never transmits by itself: only the cycle's drive step
advances the ingress onto the wire, so a caller must use a whole
`drive_scheduler_once` / `drive_scheduler_boot_once` cycle.

The ingress replays one scheduler's signals in the order its processes produced
them, as OTP's single per-connection queue does, so `exit(R, kill), R ! go`
reaches `R` as the kill followed by the message, and `unlink(R), link(R)`
reaches it as UNLINK_ID followed by LINK. Controls (links, unlinks, monitors,
demonitors, exits, reverse link exits, noproc replies, and the off-VM channel
steps) complete inline. A send, group-leader control, spawn request, or spawn
reply becomes the sole outbound head, and the signals behind it wait. The head
remains the cross-operation cutoff through bounded ETF conversion, frame
publication, and the adapter's residual segmented write, while ordinary bytes
already in the transport buffer retain their wire order. A new claim is taken
only when the previous ingress and head have drained, and a worker scheduler
publishes its own claim to the coordinator as one operation. Stamps order
signals within one claim only: signals from different senders or to different
receivers carry no ordering obligation, and a process evacuated between
workers can still publish across two claims (see the backlog).

Registered process names live in `dreamvm-process::ProcessState`, alongside
the `register/2`, `whereis/1`, `unregister/1`, and `registered/0` behavior. The
distribution router resolves REG_SEND through that same state authority.
`DreamNode` does not maintain a second name registry.

Outbound methods cover ordinary sends, registered-name sends, aliases, remote
spawn, links, monitors, demonitor, unlink, exit signals, and spawn replies.
These are runtime primitives. BEAM-facing adapters preserve OTP behavior such
as the fire-and-forget result of `!` when a remote node is unavailable.

### Peer and process exit

When a peer disappears, node-down handling queues:

- `noconnection` or `net_tick_timeout` exits for local processes linked to
  remote pids;
- matching `DOWN` signals for local-origin monitors;
- exact server-down completions for off-VM monitored calls;
- removal of inbound monitor relationships owned by the dead connection; and
- node-down messages for `monitor_nodes` subscribers.

Connection-owned process relationships are routed by pid and re-check the
current scheduler owner before delivery. A separate shard event retires each
scheduler's unpublished state and visits its local node observers. Off-VM
channel completions remain primary-owned and run once.

Inbound registered-name monitors are resolved once by the scheduler against
the VM-wide name registry. Their ref-to-selected-pid binding is shared across
scheduler owners while the connection remains coordinator-owned. A later
demonitor therefore follows the selected process rather than re-resolving the
name, and node-down cleanup also reaches a worker target when the peer vanishes
before the connection-table bind is published.

That connection-side binding remains the sole registered-name owner for a
distributed-origin monitor. Its process signal deliberately carries no local
name claim; disconnect and remote exit recover `{Name, Peer}` from the
connection table and deliver `noconnection` or the peer's exit reason.

When a local process exits, the scheduler performs process cleanup and revokes
resource-owner leases before publishing reverse exit and monitor signals.
The ordered ingress carries the reverse link exits into `flush_local_link_exit`, after any unlink the same process already issued.
The coordinator does not perform scheduler resident removal. The active
sequential-trace token accompanies reverse link-death frames only; monitor-death
frames stay tokenless because OTP defines no token-carrying monitor-exit opcode.

The selected narrower form consumes one `OwnedTerm` reason and one optional
`OwnedSeqTraceToken`. The latter keeps its arbitrary label owned beside scalar
trace metadata until this destination constructs the canonical five-tuple.
Reason and token conversion both finish before the first peer dispatch. The
coordinator then borrows the completed ETF trees across the peer fanout, so a
codec rejection emits no partial peer set and each matching connection sees
identical values. Direct pid and alias exits similarly resolve the live peer
before moving the reason into its connection; an absent peer retires the owner
without unnecessary conversion.

The scheduler can also report inbound links and monitors that were queued but
not established before exit. The drive step resolves those exact relationships
with `noproc` first, then runs the ordinary exit fanout for the connection
records that remain. Worker schedulers publish the same typed failure record to
the coordinator rather than trying to write a reply through their local table.

Peer creations are tracked across reconnects, but cleanup follows physical
connection ownership rather than creation alone. Replacing a pooled connection
retires its links and monitors even when the new handshake reports the same
creation; otherwise an off-VM call could remain attached to a socket that no
longer exists. A changed creation additionally identifies a new node
incarnation. Replacement cleanup is explicitly non-observable to node
subscribers because the peer never left the pool; ordinary disconnect events
still notify `monitor_nodes` and the `net_kernel` host.

## Identity and wire compatibility

Before listening or connecting, locally minted pids, ports, and references use
`nonode@nohost` with creation `0`. After registration, every current static,
on-demand, and dynamically named activation path publishes the registered node
and final collision-free creation as one atomic VM-domain snapshot. EPMD, a
custom registrar, or a NameMe peer supplies the requested starting value;
static activation clamps values below `4` and advances past an exact pair
already live in this process before publication. A static node that only
dials activates the same way on its first `connect`, as OTP's
`-dist_listen false` does, because a peer must be able to route replies to its
pids. Send paths still
resolve the current transparent-wrapper terms against the cached local node
name and final creation before encoding them. This matches the observable
role of OTP's `erts_this_node` without forking canonical identity types; the
explicit term-wrapper provenance migration remains a later ADR 0040 slice.
The node coordinator finalizes the inbound listener, outbound dialer, and
detachable cached identity from one creation before it stores or exposes the
listener to an accept loop.

The identity lifecycle retains local node membership in the same per-VM
directory as external carriers and connections. Naming releases the bootstrap
entry into idle retirement; stopping releases the former local entry while
restoring bootstrap membership. The original incarnation token reserves that
restoration before activation, so completed distribution stop needs no new
node-entry admission. Abort retains the existing bootstrap membership. The
immediate `nodes(known)` sets match OTP across naming and stop; the directory's
existing collection policy does not promise identical OTP collection timing.

Visible peers are those that negotiated `DFLAG_PUBLISHED`. `nodes()` returns
visible peers and `nodes_connected()` returns visible and hidden peers. Every pooled connection retains a controller lease in the VM's canonical
node-entry directory. Connection IDs advance per node entry through OTP's
24-bit mask when setup enters pending, including replacement of a physical
connection; zero is valid. Outbound setup retains a pending lease across address
resolution, handshake, and cancellation. Peer removal drops only its own
controller, so a displaced connection cannot clear a replacement. Existing
poll cycles retire a bounded batch of idle entries; retained external
identities and in-flight setup keep their names known after disconnect.

OTP compatibility is covered by live private-EPMD and pinned-OTP round trips.
There is no static oracle for nonces, sockets, and assigned ports.

## Zero-AST core coordinator (`core_node`)

Alongside `DreamNode`, `core_node` (`CoreDreamNode` and
`CoreDistributionRuntime`, `#![forbid(unsafe_code)]`) provides the Next-Gen
zero-AST distribution coordinator layered over `dreamvm-core-word`,
`dreamvm-core-heap`, `dreamvm-core-actor`, and
`dreamvm_distribution::core_dist::CoreDistPeer`.

`CoreDreamNode` owns the local `NodeName`, incarnation `creation` (defaulting
to `4` for static fixed-port mode and adopting EPMD's assigned creation when
registered), default and per-peer cookie table, shared `AtomTable`,
`NodeIdentityTable`, `PidSlotDirectory`, plaintext TCP or rustls TLS
(`CoreTlsConfig`) listener, EPMD registration (`EpmdLease` and
`erly-epmd-tokio`), and active peer pool (`nodes` and category-ordered
`nodes_list`). Each peer task drives the 5-step OTP distribution handshake via
`erly-erldist` (`Framing::Packet2` on TCP, `Framing::Packet4` on TLS), applies
OTP `net_kernel` simultaneous-connect arbitration (`nok`, `ok_simultaneous`,
and `alive` / `wait_pending`), joins in-flight inbound handshakes on shutdown,
enforces `net_ticktime` keepalive ticks, silence timeouts, and write-stall
disconnects, bridges `'p'` pass-through and `DIST_HEADER` (`68`) /
`DIST_FRAG_HEADER` (`69`) / `DIST_FRAG_CONT` (`70`) frames directly into
`CoreDistPeer` with zero `erly_etf::Term` AST allocation, routes inbound
`SignalEnvelope`s straight into `PidSlotDirectory`, enforces synchronous
per-peer `max_tx_queue_bytes` backpressure at enqueue time, and delivers
multi-subscription `net_kernel:monitor_nodes/1,2` and `erlang:monitor_node/2,3`
notifications via `DetachedTerm` (`InlineWords` or `ProcessSlab`).

## Current limitations

- Named `Vm` configuration composes one node service. It does not expose
  seed topology, periodic convergence, TLS, fixed-port bypass, or custom
  `epmd_module` through the application facade; those remain lower-level
  `DreamNode` capabilities until a coherent public configuration needs them.
- `LocalCluster` is deliberately a full mesh. Sparse or dynamic topology,
  adding or removing declared members after startup, and automatic reconnect
  policy are not part of this facade. Taking a declared member down and
  restarting it under the same identity is supported (`kill` / `restart`); a
  restart re-forms the full mesh among the members that are running.
- This is not a hostile-tenant boundary. Erlang distribution assumes a trusted
  cluster, and a cookie or distribution TLS certificate is not per-service
  authorization.
- Custom cluster transports and logical workload migration require a separate
  driver abstraction. `DreamNode` currently implements OTP distribution.

## Verification

The `dist_listen` and `hidden` start options have validation and source
coverage. Their option-specific peer-visible effects still need dedicated
`nodes()` and `nodes(hidden)` controls. This qualification is separate from
the real static and dynamic tick-configuration wire controls.

Unit tests cover construction, pool enumeration, signal routing, node-event
subscriptions, reconnect backoff, and error behavior without live sockets.
Integration tests cover:

- EPMD registration and discovery;
- two local nodes sharing one runtime-owned private EPMD service;
- fixed-port EPMD bypass;
- custom `epmd_module` callbacks;
- listener-task acceptance and bounded listener shutdown;
- two-phase peer/listener/EPMD teardown and independent runtime isolation;
- two same-named embedded scheduler runtimes with independent EPMD, listeners,
  peers, and shutdown;
- owned and borrowed `Vm` named-node boot, application-start ordering,
  typed boot errors, and rollback after application failure;
- owned and borrowed two- and three-VM `LocalCluster` startup, BEAM-visible
  full-mesh convergence, independent VM state, deterministic shutdown, and
  partial-boot rollback;
- scheduler-facing connect request draining;
- simultaneous inbound and outbound peers;
- concurrent polling with quiet peers;
- node-down link and monitor cleanup;
- local pid wire identity and creation;
- remote spawn reply monitor wiring;
- worker-owned distributed-spawn success, failure, link/monitor teardown,
  abandonment, and disconnect cleanup;
- worker-owned node-down link exits, monitor downs, node-observer messages,
  and immediate monitor `noproc` replies;
- repeated node-up and node-down fanout, fixed-owner routing, queued shutdown
  work, and public named-node boot on a real two-worker scheduler topology;
- distribution queue backpressure;
- `pg` cross-node convergence; and
- listener drain behavior.

Internal scheduler-set worker-bridge tests additionally cover activation,
bounded FIFO publication with exact order, no loss or duplication, one retained
batch, capacity-delayed quiescence acknowledgement, the real primary drain API
after final-operation quiescence ordering, generation-ordered incarnation reset,
shared-identity observation and reactivation, stale-generation no-ops, an actual
never-active drive, a dropped endpoint, live-endpoint rollback after partial
activation, receiver lease lifetime and dead-receiver preservation,
foreign-scheduler rejection, pre-application generation exhaustion, and
caller-handle cancellation safety.

Run the focused checks with:

```console
RUSTDOCFLAGS="-D warnings" cargo doc -p dreamvm-node --no-deps
cargo test -p dreamvm-node --doc
cargo test -p dreamvm-node
```

The crate is layer 9 in the workspace dependency map. Its principal runtime
dependencies are `dreamvm-distribution`, `dreamvm-process`,
`dreamvm-host-runtime`, `dreamvm-sched`, `dreamvm-node-substrate`,
`dreamvm-bif-erlang`,
`dreamvm-resources`, `dreamvm-term`, `dreamvm-atom-table`, and the Tokio erly
distribution crates. The selected distribution publisher also depends
directly on sans-io `erly-erldist` for prepared frame and spawn protocol
types; Tokio remains confined to the transport adapter. The direct
`dreamvm-node-substrate` edge supplies the
applied `HostOp::QuiescenceFence`; it is a downward layer 9 to layer 7 edge and
the substrate has no production dependency back to this crate. Layering is
enforced by `cargo xtask check-layers` and `just gate`.

The selected outbound ETF producer retains fully aligned immutable binary byte
ranges through the prepared frame's existing segment cursor. Its work budget
charges semantic traversal rather than constructing a separate copied segment
for every scalar binary chunk. The original message, token, and deferred
publications remain with their existing send head until frame admission and
retirement. Unaligned and partial-byte binaries keep bounded scalar encoding.

Distribution controller identities consume unique numeric IDs from the same
PortIdGenerator as the scheduler Port tables. Runtime assemblies bind that
generator before connection admission; standalone nodes own one generator.
Each connection retains its admitted ID through dynamic identity activation,
and reconnects consume fresh IDs. Peer creation never supplies a local ID.
This closes busy-controller identity aliasing. The transport remains outside
the physical PortTable: controller ports()/port_info and +Q participation
require an actual driver lifecycle join, not a fabricated classic-driver row.
OTP dist.c accepts Port or PID controllers; Port-backed controllers are real
driver Ports. This numeric identity cut does not claim that resource parity.

Successful spawn replies retain their original ingress until frame admission
has installed the connection monitor/link. The default driver leaves later
explicit Exit2 and natural reverse monitor/link terminal sources in the
original scheduler outbox while that reply is pending, including backpressure
and allocation retry. Busy notifications, transport flushing, inbound polling
and peer teardown continue. Worker collection publishes replies before explicit
exits; the existing worker FIFO stops at staged replies and preserves later
terminal sources until the same admission settles or the peer is lost.

Selected distributed spawn requests retain the caller's detached trace label
beside their original arguments and wire options. The caller prepares the
header and argument send hops before committing either its clock or FIFO
source. The existing selected encoder retains the token's scalar wrappers and
label chunks, deducts them from the combined frame allowance, and publishes
its deferred references through the original frame admission. Cancellation
and refusal retire the same source owners.

Prepared spawn request and reply frames retain their optional token through
bounded label encoding and the original connection admission. A VM reset
removes the token only from the same unwritten prepared frame. Encoded options,
arguments and ordinary-send payloads keep their original segments and residual
reference-save iterators, so an already-published hook is never regenerated.
The original request or reply still commits without obsolete trace metadata.
The constructed middle-hook law exercises the actual encoder, reset generation
and retained-source discard helper; it does not drive a connected head's reset
branch. Live-peer controls compare complete accepted and refused streams in
both directions, including heap labels and a delayed parent reply.

Selected distributed spawn requests bind once to the exact VM connection epoch
before encoding. Preparation and final frame admission recheck that original
controller; a replacement cannot adopt its pending work. Every physical peer
replacement publishes the displaced epoch for pending-request cleanup, even
without established links or monitors. A winning opposite-direction connection
with the same peer creation is silent to node observers only while the
original nodeup remains pending in the coordinator. That original notification
resolves the surviving controller when polled. Same-direction reconnects,
changed creations and already-announced handovers retain their down/up fanout.
This follows `net_kernel.erl`'s pending versus up_pending distinction; old
controller cleanup remains qualified independently of observer notification.

Inbound monitor teardown emits one cleanup for each original connection record.
A registered-name record keeps its original name before and after binding,
including unresolved records; PID records preserve their qualified bound target.
Cleanup records and scheduler acknowledgments qualify the original connection
epoch. The cleanup-budget resource fence still rejects reconnects, including
inbound replacements, until every original scheduler shard acknowledges
teardown. A fenced replacement retires through its own connection event rather
than being attributed to the old cleanup cohort.

Successful spawn replies retain the admitted connection epoch through queued
link and monitor reconciliation. Replacement or loss produces the original
local noconnection terminal rather than installing a relationship on another
controller. A late remote-child exit reason retires without sending through a
replacement connection.

Ordinary monitor flush checks its admitted connection epoch before wire
publication. Cold monitors select the first connected controller; a replaced
or missing original controller produces the existing noconnection DOWN instead
of installing a monitor on its replacement.
