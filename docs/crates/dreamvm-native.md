# dreamvm-native

Layer: 10 (see `crates/xtask/src/main.rs::layer_map`)

The process facade exposes `Node::with_process` and `ProcessScopeError` for
borrowed external asynchronous bodies. It lends the existing exclusive
`AsyncCtx`; cloneable process handles remain sending addresses. The public
process-home reference owns normal, panic, cancellation and VM-stop behavior.

`register_service!("type_name", constructor)` publishes a typed service factory
in the existing compiled native-child inventory. The constructor borrows a
`Decode` initialization value and returns the ordinary `ServiceSpec`. BEAM
`dreamvm:spawn_native/3` matches the exact type atom, chooses the registered
name, and returns only after existing initialization readiness. No public
runtime handle, child plan or scheduler refusal type enters author code.

## Purpose

`dreamvm-native` is the public Rust SDK for native services and embedded DREAM
applications. It owns the facade, feature boundary, prelude, and public macro
paths. Runtime behavior remains in the lower-level crates that define each
subsystem.

Application code should normally depend on this crate alone. Add `dreamvm-test`
as a development dependency when a test needs a VM facade, inline source
compilation, committed `.beam` fixtures, or a differential oracle.

The smallest embedded application is deliberately small:

```rust
use dreamvm_native::prelude::*;

let vm = Vm::start_blocking(VmConfig::new())?;
let node = vm.node().clone();
// Give `node` to the host threads or tasks that need the VM.
assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`dreamvm_native::Vm` is the persistent application owner. The lower-level
`dreamvm::Vm` is a synchronous bytecode runner, while `dreamvm_test::Vm` adds
test fixtures and source compilation. Their crate-qualified paths keep those
jobs distinct; a test that imports both application and test preludes should
alias the latter as `TestVm`.

## Feature boundary

The crate exposes two additive capability levels:

| Feature selection | Available API |
| --- | --- |
| Default `beam` feature | Complete native process API plus BEAM execution on the canonical heap and term authority, checked scheduler topology, code loading, BIF authoring, typed imports, application configuration, named-node and local-cluster distribution, NIF interception, and runtime bundles |
| `default-features = false, features = ["native-processes"]` | Local pids, mailboxes, links, monitors, supervision, embedding, introspection, and async, thread, and fiber process homes |

`beam` implies `native-processes`, so Cargo feature unification can add the
BEAM surface but cannot remove the native process API. Runtime payload choices
such as minimal, OTP, and Elixir remain assembly configuration rather than
Cargo features.

The feature set decides what the binary *can* run; `VmConfig` decides what a
particular VM loads. `VmConfig::new()` starts with an empty application
bundle and no filesystem code path. Add a `RuntimeBundle`, library directories,
or both when that VM should load BEAM modules.

Embedded startup errors remain matchable through the facade. `BootError` has
the same exhaustive-match contract in native-only and feature-unified builds.
Its common lifecycle and runtime variants stay flat; `BootError::Beam` carries
an opaque `BeamBootError`, and `BeamBootError::stage` provides a small stable
classification. With `beam` enabled, typed source accessors recover
`BootExecError`, `AppKeysLoadError`, invalid application names and atoms,
missing imports, child-command failures, and runtime-service failures. When
BEAM code raises during startup, `BootExecError` retains an `OwnedTerm` reason
that application code can decode without parsing text. The same values remain
available through `Error::source`.

The same rule covers embedded distribution. The `embed` module names
`EpmdOwnership`, `EpmdStartError`, `NodeCoordError`, and `SpawnLimitError`
alongside the named-node and local-cluster APIs that expose them. Applications
can inspect cluster EPMD ownership and match concrete startup sources without
adding `dreamvm-node` or `dreamvm-process` as dependencies. These detailed
types stay out of the common prelude.

Two process-home capabilities stay nameable in a native-only build while
reporting that their runtime service is absent. `Fiber::eval*` receives
`FiberEvalError::Unavailable` when its VM has no BEAM engine. `trap_signal` on
an async, thread, or fiber context returns
`ProcessEffectError::SignalUnsupported` when there is no OS-signal delivery
service. Keeping these typed results lets one reusable process body select a
fallback across native-only and BEAM-backed runtime profiles. APIs whose
implementation would pull the BEAM dependency graph into the native-only
build, including `Node::eval*`, remain feature-gated.

The native-only normal dependency graph must not contain the VM, interpreter,
IR, loader, code server, ETS, distribution, ports, or BIF implementation
crates. `cargo xtask check-sdk-consumer` enforces that boundary and also builds
a consumer where another dependency enables `beam`.

## Public API layout

Modules that define typed protocols, services, or receive-loop processes can
begin with the small application prelude:

```rust
use dreamvm_native::prelude::*;
```

The prelude intentionally contains only the common vocabulary for those paths.
Named modules expose the complete API by purpose:

- protocol derives with nested `Resource<T>` and `OwnedTerm` fields, plus the
  `Bytes` binary and dynamic-value escape hatches;
- typed service callbacks and receive-loop process bodies;
- canonical process identity and the `Node` / `ProcessHandle` host handles; and
- embedded VM startup and shutdown.

Bundle assembly, BIF authoring, typed imports, resources, distribution,
supervision policy, raw ETF callbacks, and detailed error matching use their
named module. This boundary follows the maintained examples and external SDK
consumer; it is not a requirement that every public item be glob-importable.

Typed decode errors from calls, evals, imports, and Fibers carry the exact
failed source for inspection or another decode. A small retained compound
field can keep its whole immutable backing, including large sibling payloads,
alive until that owner is dropped; the codec does not copy every field
automatically. Inline integers and atoms do not retain sibling backing.

- `codec` converts Rust values to and from BEAM terms. It owns the `Encode`
  and `Decode` facade paths and derive macros, which require no direct
  `dreamvm-nif` dependency. `Vec<u8>` follows the list contract; binary fields
  use `Bytes`. `OwnedTerm` retains arbitrary values across threads and
  suspension, and decoding consumes the exact canonical owned result.
- `messaging` defines typed requests, deliveries, destinations, and reply
  capabilities. Arbitrary foreign values, exit reasons, pg groups, registry
  names, and unknown node-down reasons use the same `OwnedTerm` exposed by
  `codec`.
- `process` provides `Node`, VM-scoped `ProcessHandle` values, typed services,
  Rust supervisors, and the async, thread, and fiber process homes. Retained
  `OwnedTerm` values can be consumed through the handles' direct owned-send
  methods, while `Node::make_ref` supplies an explicitly VM-owned correlation
  tag.
- `embed` owns `Vm`, `VmConfig`, runtime ownership, named-node and
  in-process full-mesh configuration, checked BEAM scheduler topology,
  VM-local child commands, and shutdown.
- `resources` exposes shared Rust state through resource terms. Registered
  live-allocation counts are host-process-wide; owner-down capabilities remain
  bound to one VM and process.
- `introspection` provides async typed process and memory summaries, with
  explicit `_blocking` twins for synchronous hosts.
- `bif` and `imports` are available with `beam`. BIF callbacks project
  call-scoped lexical arguments through `BifArgs` and publish through
  `NativeCall`; imports use the actual isolated process entry.

The public callback has no owning `Term`, legacy environment, or borrowed
codec adapter. A retained result uses the canonical `OwnedTerm` boundary.

Module docs label each group as `candidate` or `experimental`. Both may change
before 1.0; candidate APIs have a more settled shape.

## Typed service path

`TypedGenServer` is the default callback-shaped service API. A service declares
its request types with `calls![Get, Put]`, implements one `HandleCall<R>` per
request, and returns `TypedCallReply` or `TypedAction` values. `NoMessage` marks
an unsupported cast or info channel.

`TypedCallReply::defer(future)` keeps the service responsive while an
asynchronous reply is prepared. DREAM encodes the future's result and routes it
through the original gen_call alias; callers that already timed out do not
receive stale mailbox messages. The future remains owned by the service: a
panic becomes its ordinary `{rust_panic, Message}` exit, and stopping the
service or VM cancels unfinished deferred replies. Application code that
intentionally wants detached failure semantics can keep a call capability and
reply through a cloned `Node` instead.

`TypedCallReply::stop(reply, reason)` follows OTP's stop-with-reply guarantee:
the service's `terminate` callback runs first, the typed reply is still routed
if that callback panics, and the panic remains the service's contained exit.

Both `Node::call` and `ProcessHandle::call` require a `Duration`. Their blocking
twins require the same explicit deadline for ordinary OS-thread callers. A call
timeout releases its reply alias without stopping the target service.

`ProcessHandle::wait` is the lifecycle counterpart: it returns the process's
exact BEAM monitor reason as an `OwnedTerm`. Async callers use `wait_timeout`
when they need a deadline. Host threads choose between `wait_blocking` and
`wait_timeout_blocking`. Both bounded forms apply one deadline to monitor
registration and the exit wait. Dropping a pending async wait or reaching a
deadline unregisters the monitor; neither terminates the target.

`Node::multi_call` and `multi_call_blocking` apply one deadline to the whole
fan-out and return an ordered `Vec<MultiCallOutcome<_>>`. Each outcome retains
its `NodeDest` and either the decoded reply or its `CallError`, so callers can
handle partial success without losing why an individual destination failed.
Use `NodeDest::as_process` and `as_local_name` to inspect the common forms;
BEAM-capable builds add `as_name_on_node`, `as_global`, and `as_via`. The
destination's private representation can grow with an additive feature without
changing native source. `CallError` and `SendError` likewise keep one variant
set in both capability modes; native-only runtimes simply never produce the
`Resolve` arm.

BEAM builds accept `global` and `via` names as a source-free semantic
document, with direct `Atom` conversion for ordinary names. Open-ended
names are prepared through the lower `dreamvm-nif` bounded document session;
the SDK does not forward a second facade constructor or raw term carrier.
The blocking form resolves `global` and `via` destinations through the same
registry callback as the async form. Lookup failures retain their
`CallError::Resolve` context instead of becoming generic non-repliers.

`Fiber::multi_call` is the scheduler-owned counterpart for pid destinations.
It returns an ordered `Vec<FiberMultiCallOutcome<_>>`, including one slot for
each repeated pid, and keeps the same exact `FiberCallError` information as an
individual fiber call.

`AsyncCtx`, `ThreadCtx`, and `Fiber` share `exit(pid, reason)`. It accepts any
encodable reason, silently succeeds for an absent local pid, and uses
distribution for remote pids in a named BEAM runtime. Native-only builds return
`ProcessEffectError::RemoteUnsupported` for a remote target. Fatal self-exit is
terminal for the process body and preserves the BEAM reason; a trapping
self-exit other than `kill` returns and arrives as `Delivery::Exit`.
Async, thread, and fiber process bodies return `SelectedNativeExitSource`
on failure. Typed payloads retained by that
source require `Encode + Send + 'static`; the scheduler constructs the reason
only under the exact process destination. Send and reply methods acknowledge
enqueue only. Their scheduler owns the accepted
source and FIFO cutoff, and a later fatal construction or publication failure
terminates the source process. Exit remains acknowledged through
destination publication and can return
`ProcessEffectError::EncodingUnavailable` at that later boundary.

Finite fiber waits and sleeps use `std::time::Duration`. Timeout-bearing
methods accept it directly; `FiberTimeout::infinity()` is the explicit unbounded
form. Scheduler-owned timer delays in every process home use the same
millisecond rule: zero is immediate, and a nonzero fractional millisecond
rounds up so the timer cannot fire earlier than requested.

When a service may be started again, describe it with `ServiceSpec` and start
it through `Node::spawn_service` or `Child::service`. `typed` accepts a factory
that returns either the service or `Result<T, E>` with an encodable error. Raw
callbacks use `gen_server`; the hibernating constructors add the corresponding
idle policy. Registration and pending-work limits live on the specification,
and every supervised replacement receives fresh state. The supervisor child id
is always explicit and independent of registration.

Use `typed_async` when that fresh state needs async setup. Its factory borrows
an exclusive `ServiceInitContext` and returns a boxed borrowed future. The
context uses the reserved service pid, resident mailbox and same-pid apply
endpoint; it cannot escape into the returned static state. Returning state
is the only readiness acknowledgement. Its future runs on the VM-owned Tokio
runtime, so the scheduler remains available and early messages wait in order.
`hibernating_typed_async` combines that setup with a hibernation policy.
Both wait without a deadline by default. Use `typed_async_with_init_timeout`
or `hibernating_typed_async_with_init_timeout` when startup needs a finite
deadline. Synchronous factories and raw `GenServer::init` callbacks remain
short scheduler-thread work and do not expose that option.

When the Rust value already exists or cannot be reconstructed, use
`ServiceStart::typed(value)` and `Node::spawn_service_once`. `ServiceStart` is
move-only and cannot be supervised. `Node::spawn_typed_gen_server` is the
shortest anonymous form for an already-built value that needs no additional
policy.

Rust supervision uses `SupervisorSpec::intensity(max_restarts, period)` for
restart limits. The period is a `Duration`, making the unit explicit. OTP
allows `max_restarts` to be zero and accepts only positive, whole-second
periods; `SupervisorSpec::validate` reports an invalid period before startup.
`Child::shutdown(Shutdown::Timeout(duration))` likewise uses `Duration` for a
finite grace period. Zero is valid. Durations with sub-millisecond precision or
more than `u64` milliseconds fail recursive specification validation instead
of being rounded or truncated for DREAM's internal supervisor core.

BEAM callers can start runtime-installed compiled Rust process factories
through `dreamvm:spawn_native/2,3`. This process birth surface does not enable
BEAM-callable Rust function, BIF, Rustler, or generated-execution registration.
Rust starts services through the factory or existing-value paths above.

Services that can discard reconstructible state implement `TypedHibernate`.
`ServiceSpec::hibernating_typed` covers reusable factory state;
`ServiceStart::hibernating_typed` covers one already-constructed value. They
can hibernate after an idle deadline or directly from a callback with
`TypedCallReply::ReplyHibernate` or `TypedAction::Hibernate`; the next message
resumes the working state before dispatch. Raw `Hibernate` services use
`ServiceSpec::hibernating_gen_server`.

Use `ProcessSpec` instead when the process is better expressed as an async,
blocking-thread, or scheduler-fiber receive loop. Implement
`process::raw::GenServer` when a service needs raw ETF terms or system
messages; start it with `ServiceSpec::gen_server`. Raw calls carry a consuming,
VM-bound `ReplyTo`, so delayed replies can move to another task without
exposing OTP's reply-tag representation. Immediate and delayed replies both
preserve the complete tag used by `gen_server:multi_call/4`.
For a stop-with-reply result, `terminate` runs before the reply is queued. The
reply is still attempted if `terminate` panics, and the panic remains the
service's observable exit reason.
Registration is an explicit `.registered(name)` builder on `ProcessSpec`,
`ServiceSpec`, or `ServiceStart`.
When a helper or supervisor factory needs to name its return type, use
`process::AsyncProcessSpec`, `ThreadProcessSpec`, or `FiberProcessSpec`. The
concrete home marker remains an implementation detail; these aliases are
intentionally kept in the named `process` module rather than the common
prelude.
When a library helper accepts any of the three spec types, use the sealed
`process::ProcessHome` bound. The same bound composes with direct
`Node::spawn_process` calls and restart-safe `Child::process` factories;
applications select a home through a constructor and cannot implement new
homes. Keeping the inferred generic preserves fiber-only options such as
`stack_size` without making ordinary call sites name a marker type.

Async and thread process homes expose `recv_timeout` with the shared
`RecvTimeout` result. A timeout leaves the mailbox ready for a later receive;
`Closed` means the VM removed the process and the body should return promptly.

Each `ProcessSpec` home exposes `resource_owner()` on its context. The
capability binds the live process to its VM and passes directly to
`Resource::new_owned` or `track_owner`. A clone retained by detached work is
revoked when the process exits rather than reviving ownership behind cleanup.

Every Rust-started service and process home uses the same `SpawnError`.
Applications can match a registered-name collision and inspect its existing
pid or port, decode an exact `OwnedTerm` initialization reason, read the
configured timeout or thread ceiling, and retain the `io::Error` behind thread
or fiber allocation failures. `ProcessLimitReached` is returned when the
VM-wide budget configured with `VmConfig::process_limit` is full.
`ProcessLimit::new` rejects unsupported values, and the budget includes runtime
helpers and processes resident on every scheduler worker.
`VmConfig::atom_limit` takes a checked `AtomLimit` before boot. Loaded and
dynamically interned names consume one VM allowance shared by its scheduler
workers; separate VMs keep independent admission counts. The process-wide
packed atom registry remains an aggregate representation limit, not a tenant
isolation boundary.
BEAM-capable configs also accept a checked
`DistributedSpawnCleanupLimit`. It bounds the rare cleanup retained after a
linked or monitored remote spawn outlives its requester; exhaustion tears down
the responsible peer rather than dropping relationship state.
`ForeignProcessHandle { pid }` identifies a `ProcessSpec::link_to_parent`
handle from another VM before any child is created. `VmStopped` means the spawn
request could not finish;
`InitInterrupted` means an accepted startup ended before reporting
readiness or a typed initialization failure, usually because the process, its
supervisor, or its VM stopped. A supervised child wraps those same values
instead of translating them into a second set of startup variants.

## Facade invariants

- Public macros generate dependency paths through the facade's hidden
  `__private` module. A consumer does not need direct dependencies on the
  implementation crates, even when it renames `dreamvm-native`.
- Public destination and call/send error shapes remain valid when Cargo
  unifies `beam` into a crate that requested only `native-processes`.
- The prelude is a curated subset of the public facade. Every prelude item has
  one named-module home; the surface inventory rejects unowned entries and
  lists both the curated prelude and complete module surface.
- Re-exported `VmConfig` and `Node` types do not carry type-erased runtime
  service hooks or raw runtime-parts constructors. Higher runtime crates use a
  lower-layer assembly module that this facade does not re-export.
- A `ProcessHandle` retains the provenance-preserving pid minted by its VM.
  Another VM's `Node` rejects the handle before delivery. Equality and hashing
  include that private VM scope, so canonical pid projections that happen to
  be equal across independent VMs remain distinct map and set keys. Encoding
  projects an ordinary BEAM pid at that explicit protocol boundary.
  `NodeDest` preserves the exact identity when the handle is stored in a
  multi-call destination or used as a map key.
- A `Node` compares and hashes by that same private VM scope. Cloned handles are
  equal, while handles for independent VMs remain distinct even when their
  BEAM node names match. `Node::name` returns the live canonical name as an
  owned `NodeName`; it is available in native-only builds and reports
  `nonode@nohost` until a BEAM-capable VM starts named distribution.
- Fixed atom names use the prelude's `atom("name")`, which accepts only static
  names and returns the canonical `erly-symbols` identity. Names selected at
  runtime use `Node::intern_atom`, so construction participates in the owning
  VM's lifecycle and atom quota. `AtomInternError` distinguishes a stopped VM
  from atom-policy rejection and retains `AtomTableError` as the rejection's
  typed source.
- `OwnedTerm` is the only arbitrary retained-term owner. `send_owned` consumes
  it through the ordinary destination and ingress path without another
  encode/detach traversal. `Node::make_ref` instead returns the canonical
  provenance-bearing `Ref` identity through the exact node handle. The facade
  exposes no ambient environment or saved handle generation.
- `Vm::start` can create several independent VMs in one process. With the
  default `beam` feature, `SchedulerTopology` selects the total and initially
  online BEAM reduction workers for each local VM. Native process homes retain
  their own async, thread, or fiber contract; the native-only feature does not
  expose a scheduler-count setting that its single `ProcessKernel` cannot
  honor. `VmConfig::named_node` gives each VM its own named
  distribution service without connecting peers implicitly. `LocalCluster`
  explicitly composes several member configs into a full mesh with shared EPMD
  and Tokio ownership. Co-resident VMs remain independent VM states, not
  security or crash-isolation boundaries.
- Every `*_blocking` facade operation runs directly on ordinary OS threads and
  in `tokio::task::spawn_blocking`. A direct multi-thread Tokio call hands its
  worker off with `block_in_place`, though the async sibling remains preferable
  because the rest of that task pauses. A direct current-thread-runtime call
  panics. DREAM scheduler slots and fibers reject blocking facade calls and use
  their scheduler-aware operations instead.
- `ChildCommandPolicy` changes only one VM's environment. The application owns
  argv-zero dispatch for every command it exposes.
- `panic = "unwind"` is required for native panic containment. Embedded boot
  rejects an aborting panic strategy.

### Synchronous-host and Tokio boundary

The facade keeps async methods and their explicit `*_blocking` twins instead
of issuing a `BlockingNode` or synchronous-host token. Whether blocking is safe
belongs to the execution context at the call site, not to a `Node`, process
handle, or VM configuration: the same clone can move between an ordinary OS
thread, Tokio's blocking pool, a Tokio task, and a DREAM scheduler slot or
fiber. A `Send` token could move across those boundaries too, while a
non-`Send` token could still be retained as one OS thread enters a
current-thread runtime. Such a type would therefore duplicate, not replace,
the runtime guard. Every blocking entry point checks that guard before it
parks; the method suffix keeps the scheduling choice visible at the call site.

`VmConfig::tokio_handle` deliberately accepts Tokio's own `runtime::Handle`
without a facade alias or wrapper. Lending that runtime is an explicit
ecosystem dependency and lifetime responsibility, so an application which
selects it declares Tokio directly and keeps the runtime alive until every
borrowing VM stops. A facade re-export would provide a second path to the same
type, and a wrapper could hide the coupling, but neither could enforce the
runtime lifetime. The one-dependency facade invariant covers DREAM's
implementation crates and generated macro paths; it does not disguise an
application's chosen host runtime dependency.

## Layering

This is a top-level assembly crate. Its dependencies point down to the owner
crates for codecs, messaging, process state, resources, scheduler integration,
and BEAM support. It should not gain runtime behavior of its own. Adding or
removing a facade export must preserve the one-dependency macro path and the
two feature configurations.

## Known limitation

The facade deliberately rejects a build with both capability features
disabled. Cargo currently reports that mistake from the first lower runtime
crate it compiles rather than from `dreamvm-native` itself. Improving that
diagnostic requires making the runtime dependency optional and gating the
facade modules as one change; do that when the feature layout is next revised
rather than adding parallel placeholder types.

## Verification

Use the normal pre-commit gate after changing the facade:

```console
just gate
```

The relevant checks include:

- `cargo xtask surface-inventory`, which verifies module stability tags,
  complete named-module coverage, and prelude ownership;
- `cargo xtask check-sdk-consumer`, which builds external-shaped default,
  native-only, renamed-dependency, and feature-unified consumers;
- the `dreamvm-native` tests and benchmark smoke; and
- SDK lints over the maintained examples and external consumer.

Run the maintained boundary benchmark when a change may affect codec or
native-process costs. Its typed binary row uses `Bytes` and reports copying;
the separate retained-send row keeps a shared `OwnedTerm` template published
by the target VM through its existing selected evaluation API. Isolated codec
fixtures use a direct development dependency on the canonical GC recipe
builder, without adding an SDK forwarding API.

Run it with:

```console
just native-boundary-bench
```

The workload and excluded costs are documented in the
[boundary performance guide](../reference/rust-sdk/performance.md). User-facing
examples and feature choices start at the
[Rust interop guide](../reference/rust-sdk/README.md); current constraints live in
[Known limitations](../reference/known-limitations.md).

The `live_resource_shutdown` consumer starts an embedded VM from a synchronous
host without an entered Tokio runtime. Its original Thread process receives
the setup message in committed BEAM code and opens live classic TCP, UDP and
an OS port. BEAM port metadata verifies the original connected owner. The
consumer checks live descriptors before VM stop or normal/abnormal owner
exit, then requires TCP EOF, socket rebind, OS-child command EOF and
original-thread capture retirement while retaining the Node and process
handles. Owner-exit controls retain the VM until every resource observation
completes and check the exact original monitor reason. Process DOWN and
physical descriptor release are separate observations: linked Port exit may
be queued, so rebind and OS-port EOF use bounded state observations. Directly
driven scheduler teardown has its own original-resource controls.

The `live_tls_shutdown` consumer starts the pinned OTP SSL application from a
synchronous host and runs its original Thread through a committed TLS client
fixture. A synchronous rustls loopback peer authenticates the close_notify
alert separately from physical TCP EOF. Explicit SSL close and ordinary owner
exit require both before VM stop; VM stop requires transport EOF without
promising the graceful alert. Node and process handles remain live through
those observations, and the original body retires on its Thread. Stock OTP
controls establish the same explicit-close, owner-down and halt distinction.
No new runtime, TLS owner or close implementation is introduced.

## Same-pid apply measurement boundary

The existing `native_boundary` benchmark covers loaded MFA apply from the
async, thread and fiber homes using committed pinned-OTP identity and mailbox
fixtures. First-in-process and warm operations time the public apply through
owned-result decoding and exact pid checks. A bounded queued operation also
times self-send and the real BEAM receive. Host sample commands carry no
logical mailbox messages. Fixture staging/loading, VM boot, process spawn,
empty-mailbox checks and final process shutdown stay outside timing.

First-operation readiness and command waiting stay outside timing; the host
starts each first sample only after spawn returns. Fiber checks its original
scheduler thread after every apply. Typed and raw service rows
include the incoming host call, callback apply and reply. Their caller-owned
call row admits the required committed OTP modules explicitly and checks the
actual service pid observed by the target. Each sample probes the service
queue outside timing; stop-with-reply and exit waiting prevent accumulated
services across samples. Ordinary codec and native message rows retain their
empty-code VM configuration.

The companion mixed group uses complete incoming calls through Async,
Thread, Fiber and typed service homes. Four callers each keep one operation
outstanding while the original process applies bounded BEAM work beside a
separate runnable sibling. A consumed self-message remains live across full
collection; exact work, checksum, sequence, identity and empty-mailbox checks
qualify the operation. The sibling is monitored through normal exit and the
original home is awaited before VM shutdown. Existing fixture bytes remain
unchanged.

Scheduler counts one and four are configuration, not placement proof. Warm
operations expose actual caller and sibling scheduler IDs outside timing.
Full host call, apply, checks, reply, and caller task creation/join are timed;
boot, admission, warm probes, mailbox cutoffs and teardown are not. These rows
support complete-operation mean and throughput observations at bounded load.
Linked-Rust work, latency tails, saturation and broader scaling remain open.
The [public performance reference](../reference/rust-sdk/performance.md)
explains what each row includes; measured runs belong under `docs/perf/runs/`.

Process-aware `bif` declarations use the facade's `bif::ProcessBifContext` and
can select an owned same-pid application. `bif::ProcessApplyResult`,
`bif::ResumeRecipe`, and `bif::resume` name the caught result and existing
completion vocabulary without requiring application dependencies on lower
runtime crates. The facade adds no execution authority.

## Idle population diagnostic

The private `native_population` example uses the existing SDK process,
introspection and same-pid apply boundaries. It reports a baseline VM, a
Rust-only or half-activated mixed receiving population, and the reclaimed
population in the same live VM. The receive future's Pending result proves
the receiving cutoff independently of kernel lifecycle status. Original pid
and empty-mail observations,
Rust capture release and drained shutdown are checked. Host readiness and
handle allocations are released before their relevant cutoffs.

The integrator owns representative population runs and externally sampled
RSS/PSS. Public process memory statistics exclude Rust allocations and do not
prove physical directory or allocator shrink. The example installs no CLI
allocation provider, changes no policy, and adds no runtime observer.

The native-processes-only example check proves the facade's conditional
surface and Rust-only lifecycle. Workspace development dependencies can still
unify lower BEAM features. External SDK consumer checks own qualification of
the fully erased embedding dependency graph.
