# dreamvm-resources

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The resource-handle subsystem for DREAM. Owns `Resource<T>`, the
typed wrapper that allows Rust values to be handed into the BEAM
term universe as opaque handles, and the explicit-close BIF pattern
that lets Erlang code release a resource before GC collects it.
Provides the Drop coordination hook (`ResourceRef`, now in `dreamvm-term`)
that `dreamvm-gc` calls when a resource-bearing term is collected.

## Design background

BEAM supports "resources" (OTP's `enif_make_resource`) as opaque
handles that NIF / BIF code can allocate, pass as terms, and release.
DREAM's v0.2 `Resource<T>` provides the same contract: a Rust value
wrapped in a reference-counted handle, representable as a `ResourceRef`
(type-erased for term storage), with an explicit-close path that drops
the value immediately and a Drop path that runs when the last Arc
reference is collected by the GC. The explicit-close pattern prevents
resource leaks in long-lived processes that hold open handles (sockets,
file descriptors, DB connections) without waiting for GC. v0.2 ships
the core `Resource<T>` + `ResourceRef` shape and the Drop hook
interface; per-resource-type BIFs (socket, file, etc.) land at v0.3+
with the modules that use them.

## Allocator choice

**Option B (system allocator).** `Resource<T>` wraps
`Arc<ResourceInner<T>>` where `ResourceInner<T>` lives on the system
heap (not the process heap arena). GC does not trace into it; Drop
runs when the Arc refcount reaches zero. This is the recommended
default from the gc-strategy design. Option C (hybrid: small/owned
state in process heap, large/Drop-having state in Arc'd resources) is
the v0.4+ upgrade path if the per-process memory observability gap
becomes a priority.

## Scope

- `Resource<T>`: reference-counted typed wrapper over an arbitrary
  Rust `T: ResourceState` (`Send + Sync + 'static` marker trait).
- `ResourceState`: marker trait (blanket impl for all `Send + Sync +
  'static`). May gain associated types at v0.4+ for the `#[resource]`
  macro surface.
- `ResourceRef`: type-erased handle stored in `Repr::Resource(ResourceRef)` (the
  Repr variant was added to `dreamvm-term` at v0.4 P1; `ResourceRef` itself now
  lives in `dreamvm-term::resource` and is re-exported from `dreamvm-resources`).
  Backed by `Arc<dyn ErasedResource>` where `ErasedResource` also lives in
  `dreamvm-term` and is implemented by `ResourceInner<T>` here.
- Explicit-close operation: `Resource::close(self)` and
  `ResourceRef::close(&self)` drop the wrapped value immediately
  (idempotent; `Option`-take pattern so `T::Drop` runs at most once).
  All surviving clones observe `is_closed() == true`.
- `with_value<F, R>(&self, f: F) -> Result<R, ResourceError>` and
  `with_value_mut<F, R>(&self, f: F) -> Result<R, ResourceError>`: borrow
  the inner `T` (`&T` / `&mut T`) through the `Mutex` guard; return
  `Err(ResourceError::AlreadyClosed)` after close. `with_value_mut` is the
  path `dreamvm-rust-process::RustProcessHost::drive` uses to call
  `RustProcess::handle_message(&mut self, ...)`.
- `ResourceError`: `AlreadyClosed` and `TypeMismatch { expected, actual }`.
- `strong_count()` on both `Resource<T>` and `ResourceRef` for
  debugging / tracing.
- `socket_delivery` module (A7, v0.5): a per-VM registry that pumps
  active-mode socket messages from the socket BIF crates' reader tasks to the
  scheduler. See below.
- `async_bif` module (K1, v0.5): per-VM current-pid attribution for async-BIF
  resource ownership. The trap-and-resume registry it once held was deleted in
  task #4 chunk 6; the surviving substrate is the per-process `pending_trap`
  future. See below.
- `dist_inbox` module (v0.5): the distribution-event inbox plus the
  `DistInboxRouter` that fans node-up / node-down / message events out to the
  schedulers. See below.
- `connect_queue` module: the owned per-VM `ConnectState` used by BIF and native
  `net_kernel` producers and by the distribution driver. See below.
- `vm_settings` module: VM-owned scalar policies shared by synchronous BIF
  crates. See below.
- `cacerts_cache` module: VM-owned raw DER snapshots for
  `public_key:cacerts_*`. See below.
- `cross_sched` module (multi-scheduler R1, v0.6): the cross-scheduler signal
  payload `CrossSchedSignal` (the transport envelope for a send/signal to a
  process owned by another scheduler: `Send`, `Link`, `Unlink`, `Monitor`,
  `Demonitor`, `MonitorDown`, `Exit`, `GroupLeader`) plus the generic
  `Channel<T>` MPSC transport (`Sender` / `Receiver`) the per-scheduler inbox
  (R2) is built on. `Channel<T>` carries a pending count next to its `Mutex<Vec>`
  so empty scheduler slots skip the inbox lock. Same layer-5 sans-io placement
  as `dist_inbox`: the producers (BIFs at L6, the scheduler at L7, tokio I/O
  tasks) and the single consumer (the owning scheduler) all reach down here, and
  the tokio-free home keeps the inbox loom harness buildable (`dreamvm-sched`
  cannot compile under `--cfg loom` because `tokio::net` is
  `#![cfg(not(loom))]`). The
  `dreamvm-sched` re-exports these types and installs the residency-aware
  routing policy when it builds a scheduler set. See ADR 0014 and
  `docs/design/multi-scheduler-runtime.md`. Observability O4a (ADR 0016)
  added the first *request/reply* variant `IntrospectRequest { target,
  requester, req_ref, items }` (a cross-process `process_info` snapshot
  request) plus its companions: `IntrospectItems` (the snapshot-key set --
  `CurrentStacktrace` at O4a; O4b added `Dictionary`,
  `DictionaryKey(Term)` [the `{dictionary, Key}` form, carrying the lookup
  key as a layer-4 `Term` in the envelope], `StackSize`, `CatchLevel`,
  `Label`, `Backtrace`; O4c added `CurrentFunction`, `CurrentLocation`,
  `GcInfo` [`garbage_collection_info`]; O4d added `CheckProcessCode(Term)`
  -- a BOOLEAN frame-scan op, not a key-term build, carrying the module
  name for the `soft_purge` / `check_process_code` live-frame scan;
  DT-CT-3 added `KeyList(Vec<KeyListItem>)` -- the `process_info(Pid,
  [Key, ...])` LIST form, each item either a layer-7 `Snapshot` key
  (served at the target) or a layer-6 entry the requester pre-`Resolved`
  while the target was parked; grows additively) and the companion
  fire-and-forget
  `CrossSchedSignal::CheckProcessCode { target, requester, req_ref,
  module }` (the N>1 envelope for the O4d fan-out, dormant at N=1) and
  `IntrospectReply` (the on-scheduler-thread reply cell, an
  `Arc<Mutex<Option<OffHeapTerm>>>` the trapped requester's future polls and the
  target's serve point fills -- a hand-rolled cell, not tokio oneshot, to stay
  loom-buildable). Loom-checked by `tests/loom_introspect_reply.rs` (no-loss +
  exactly-once on the reply cell). See
  `docs/design/observability-o4-introspection.md`.
- `inet_async_inbox` module (v0.5; lifted per-VM in v0.6): a per-VM MPSC buffer
  for `prim_inet:async_accept/2` completions (`{inet_async, ...}` terms), drained
  by the scheduler at slot entry. Held on `Environment` and installed into a
  slot-scoped thread-local (`CURRENT_INBOX`) exactly like `socket_delivery`; the
  async-accept / `prim_tty` producers capture the per-VM `Arc` on-slot and push
  to it from their tokio task. The earlier process-global `static` let two
  in-process Schedulers with colliding pid namespaces drain each other's
  completions (the eldap / ftp `{error,closed}`); the lift closes that. See below.
- `os_signal_inbox` module: per-VM subscriptions and delivery queues. See below.
- `io_accounting` module: typed per-VM host-I/O byte totals used by
  `statistics(io)`. See below.
- `env_store` module: the VM-owned environment-variable table backing
  `os:getenv/{0,1,2}`, `os:putenv/2`, `os:unsetenv/1`, and the child-spawn base
  environment. See below.
- `build_info` module: immutable, process-wide provenance for an assembled
  executable. The generated composition root records the runtime profile, Rust
  target, manifest and lock hashes, exact OTP and Elixir archive digests,
  application archives, and native crates; `dreamvm:build_info/0`, `doctor`,
  and crashdump capture read the same value.
- `nif_resource` module (v0.7 NIF-3): the NIF resource lifecycle traits
  (`NifResource` counting marker + `OnOwnerDown` opt-in hook) and the
  `dreamvm:resource_info` type registry (`ResourceTypeInfo` + `inventory`,
  `resource_info_all`/`resource_info_one`). See below.
- `resource_registry` module (v0.7 NIF-3): the per-VM owner-down registry
  (`ResourceOwnerRegistry`, `OwnerDownHook`) that fires a dying process's
  resource hooks during the scheduler exit sweep -- the generic analog of
  `close_owned_sockets_for_owner`. Installed per-slot like `async_bif`. See below.
- `native_panic` module (v0.7): the low-tier home for the native panic
  contract's P4/P6 primitives (`docs/stewardship/resilience.md`).
  `rust_panic_reason` builds the P4 `{rust_panic, Msg}` exit reason with `Msg`
  hard-capped at `MAX_PANIC_MSG_BYTES` (256); `truncate_panic_message` is the
  shared bound. `CaughtDispatch` / `in_caught_dispatch` is the P6 thread-local
  guard the synchronous catch sites hold across `catch_unwind` so the daemon
  panic hook stays quiet for an isolated panic. Lives here (layer 5) so the BIF
  surface (6), the native-process tier, and the CLI hook all reach it without an
  upward edge -- the same rationale as `connect_queue`. See below.
- `process_exit` module: weakly registered, process-wide cleanup callbacks for
  the narrow explicit exit and abort paths that skip Rust destructors. VM
  resources remain independently owned and normally clean up through `Drop`;
  the registry neither retains nor shares them. The termination boundary
  upgrades only still-live owners and asks each to release process-local
  filesystem state before terminating. Allocation-failure aborts deliberately
  bypass this registry because locking and allocation are unsafe there.

## `env_store` -- per-VM environment table

`EnvStore` is a typed environment table owned by `VmRegistries`. A normal VM
samples `std::env::vars_os()` once during construction; embedding and CLI
composition can instead supply an empty or curated table. The `os:*` environment BIFs
read and mutate the installed VM's handle. `os:cmd` and spawned ports inherit a
snapshot of that same handle. Sibling schedulers share it; independent and
recreated VMs do not.

API: `EnvStore::from_host`, `EnvStore::from_pairs`, `get`, `snapshot`
(key-sorted), `put`, and `unset`. Argument validation
(rejecting a key with `=`, rejecting atom values, etc.) lives in the BIF
bodies next to their OTP citations, not here. The store accepts owned native
`OsString` values. On Unix this preserves non-UTF-8 host entries for
`os:env/0` and child processes, matching OTP's byte-owning `erts_osenv_t`.

Why it lives here (layer placement): two crates need the table and they do
not depend on each other -- `dreamvm-bif-erlang` (L6) owns the `os:*` BIFs
that read and write it, and `dreamvm-port` (L7) reads it to build a child's
base environment. `dreamvm-resources` (L5) is the lowest crate both reach
downward, the same reasoning that placed `socket_delivery` here rather than
beside `PortTable`.

Why a VM table, not the C environ: OTP keeps its environment in a VM-owned
`erts_osenv_t` (`erl_osenv.c`); DREAM mirrors that, and additionally cannot
soundly mutate the C `environ` because `std::env::set_var` / `remove_var` are
`unsafe fn` in edition 2024 (concurrent `setenv`/`getenv` across the multi-
scheduler threads is UB). The table is plain safe Rust, keeping
`dreamvm-bif-erlang`'s `#![forbid(unsafe_code)]`.

The host process environment is an input boundary, not mutable VM state. DREAM
never writes the C `environ`; Rust or NIF code that calls `std::env::var`
directly therefore does not see later `os:putenv` changes.
`DreamConfig::beam_environment` and the stock CLI's `--beam-env` /
`--beam-env-set` options select the initial table without touching the host.

## `async_bif` -- async-BIF ownership attribution (K1 remnant)

Originally the blocking-I/O BIF trap-and-resume registry. The trap substrate
(`TrapResult`, `PendingTrap`, `CompletedTrap`, the global
`Mutex<HashMap<Pid, PendingTrap>>` registry, and the `arm` / `drain` /
`has_pending` / `cancel` / `retain` / `set_pending_trap` / `take_pending_trap`
functions) was deleted in task #4 chunk 6 when trapping migrated to a
per-process `Process::pending_trap` future driven by
`Scheduler::resume_completed_traps`. The module now holds only the per-VM
current-pid attribution slot.

When a blocking BIF constructs a socket/TLS resource it stamps the resource
with the pid of the process currently being driven, read via
`owning_pid_attribution()`, so that `close_owned_sockets_for_owner` can clean
up handles on process exit. The scheduler installs a per-scheduler
`AsyncBifVmState` plus the current pid with `set_current_slot`; the state
tracks the executing bit used by scheduler statistics, while the pid payload
lives in a slot-local thread cell so the compute hot path does not take an
`RwLock` every slot. Off-slot callers (unit tests without a Scheduler) fall
back to a per-OS-thread default. Two Schedulers each carry a distinct `Arc`, so
an attribution read inside a slot returns only the pid that slot's owning
Scheduler stamped.

Public surface: `AsyncBifVmState` (`new`, `set_current_pid`,
`clear_current_pid`, `current_pid`, `is_executing`), the scheduler install pair
`set_current_slot` / `clear_current_slot`, the compatibility install pair
`set_current_vm_state` / `clear_current_vm_state`, the readers
`current_vm_state` / `fallback_vm_state` / `current_or_fallback`, the free
helpers `set_current_pid` / `clear_current_pid` / `current_pid`, and the
intent-named `owning_pid_attribution`. Sans-IO: only `Arc`, `RwLock`, atomics,
and thread-local storage. This module depends on `erly-symbols` for `Pid`; it
does not depend on `dreamvm-error`.

## `blocking_pool` -- per-VM offload accounting

`BlockingPoolAccounting` owns one VM's configured blocking-pool ceiling and
active DREAM offload count. Sibling schedulers share the same `Arc`; independent
and recreated VMs start with independent zeroed counters. Offload sites capture
that handle before constructing an async future or `spawn_blocking` closure, so
work remains charged to the submitting VM after scheduler thread-local context
has been cleared.

The ceiling is `Some(n)` only when the runtime composition supplied the exact
`max_blocking_threads` value. DREAM-owned daemon and embedded runtimes do this.
A host-lent or shared Tokio runtime reports `None` unless its host provides a
trustworthy cap; Tokio's live blocking-thread population is not a ceiling and is
never presented as one. The active count covers DREAM-submitted closures only,
not unrelated work submitted by an embedding host to the same runtime.

## `cancel` -- cooperative cancellation for dirty closures (NIF-4)

`CancelToken` (an `Arc<AtomicBool>`) + `CancelOnDrop` (an RAII guard whose
`Drop` flips the token). A blocking/dirty closure offloaded to the tokio
blocking pool polls `CancelToken::is_cancelled()` at checkpoints; the trap
future that parks the calling process owns a `CancelOnDrop`, so the scheduler's
existing `pending_trap = None` teardown on kill drops the guard and flips the
token, and a checkpointing closure bails instead of squatting a pool thread to
natural completion. Cancellation is necessarily cooperative -- a closure that
never polls cannot be interrupted; the token narrows the squat window to one
checkpoint interval.

Sans-IO by construction: an `Arc<AtomicBool>` and a `Drop` impl, no tokio, no
async. The tokio glue that spawns the closure and builds the guarded trap
future lives at the BIF tier (`dreamvm-bif-file::trap::trap_io_cancellable`),
where tokio is permitted; ADR 0002 keeps this L5 crate free of runtime
dependencies. Public surface: `CancelToken` (`new`, `never`, `is_cancelled`)
and `CancelOnDrop` (`new`).

## `dist_inbox` -- distribution-event inbox and router

The cross-node event path. The distribution layer pushes `DistEvent`s
(node-up, node-down with a `DistInboxNodeDownCause`, and delivered messages)
onto a `DistInbox` (`DistInboxSender` / `DistInboxReceiver` channel ends); the
`DistInboxRouter` drains them and routes each event to the scheduler that owns
the target process. v0.5 routes everything to the single scheduler; the router
carries the pid-affinity routing shape that multi-scheduler v0.6 needs.
Same layer-placement reasoning as `socket_delivery`: the producer (the
distribution crate) and the consumer (the scheduler) both reach down to this
L5 inbox, neither up to the other. Sans-IO.

## `connect_queue` -- per-VM outbound connect state

`ConnectState` owns the bounded outbound-connect request queue, the set of
peers with an auto-connect in flight, and the dropped-request counter. Each VM
holds one `Arc<ConnectState>` through `VmRegistries`. Lifecycle BIFs use the
current VM's handle, the native `net_kernel` host captures an explicit clone,
and the daemon drains the handle cloned from its target scheduler. Draining or
resolving one VM therefore cannot consume another VM's request, even when both
are connecting to the same peer name.

The module remains sans-IO. `ConnectReq` carries an optional type-erased reply
callback; the layer that owns the caller supplies either its Tokio oneshot or
its substrate reply path. The distribution driver invokes that callback after
the dial completes.

## `vm_settings` -- BEAM-visible scalar policies

`VmSettings` owns filename encoding and warning behavior, standard-I/O
encoding, printable range, legacy warning mapping, and error-logger format
depth. `VmRegistries` owns one `Arc<VmSettings>` and synchronizes the settings
thread-local whenever it installs or clears the current VM. BIF readers use a
borrowed closure accessor, avoiding an atomic `Arc` refcount operation on the
formatting hot path. The process-wide fallback is only for standalone tests
that call BIFs without a scheduler.

The CLI seeds an explicit scheduler handle. Host standard file descriptors and
the tracing subscriber do not live here; they remain process-wide brokers.

## `cacerts_cache` -- per-VM CA certificate bytes

`CaCertsCache` stores one VM's loaded operating-system CA certificates as raw
DER bytes. `VmRegistries` owns the handle and installs it with the rest of the
current-VM context before synchronous BIF dispatch. `public_key:cacerts_load/*`
and `cacerts_clear/0` therefore affect only the VM that made the call, matching
OTP's node-local `persistent_term` ownership when several DREAM VMs share a
Rust process.

The cache uses `Arc<[Vec<u8>]>` snapshots. A reader clones the `Arc` under the
lock, releases the lock, and then decodes certificates and builds fresh BEAM
terms for the calling process. No process-heap term can outlive its heap through
this cache. Direct synchronous-BIF tests that do not construct a scheduler use
a per-thread standalone cache; production runtimes always use the installed
VM-owned handle.

## `os_monitor` -- typed per-VM monitoring state

`OsMonitorState` owns the CPU-sampler generation, the fallback CPU-counter
snapshot used by direct BIF-table dispatch, and mutable memsup/disksup
configuration. The interpreter keeps the normal `cpu_sup:util/0,1` baseline on
the calling process, matching OTP's per-pid ownership; the generation resets
those baselines when the service stops and starts again. `CpuCounters` and
`OsMonitorConfig` are the sans-I/O data models shared with the OS-monitor BIF
crate. Host reads, parsing, validation, and OTP percentage policy stay above
this foundation layer. `VmRegistries` owns an `Arc` to the state and carries it
through the existing typed current-VM context. Direct no-scheduler tests use a
thread-local standalone state; production BIFs resolve the `Arc` installed for
the active VM.

## `io_accounting` -- per-VM wire-byte totals

`IoAccounting` owns monotonic input/output counters for spawned-program and fd
ports plus native TCP, UDP, TLS, and distribution traffic. `VmRegistries` owns
one `Arc`; synchronous socket and port construction captures it from the
owning VM and every async object retains an explicit clone. Sibling schedulers
within one VM share the handle; independently-created VMs and recreated VMs do
not. Direct no-scheduler socket tests use a thread-local handle, while standalone
`PortTable` and `Port` constructors create a fresh typed handle rather than
consulting ambient VM context.

## `vm_services` -- higher-layer per-VM service attachment

`VmServices` provides the single-assignment logging-service slot carried beside
`VmSettings` by `VmRegistries`. The slot is type-erased because the layer-5
registry owner cannot name the layer-7 logging backend. Scheduler construction
attaches one backend, and the existing current-VM installation exposes both
settings and services together. This avoids a second logging-specific TLS and
keeps unscoped host threads detached from every VM.

## `inet_async_inbox` / `os_signal_inbox` -- VM-owned event inboxes

Two narrow MPSC buffers feeding the scheduler at slot entry.
`inet_async_inbox` carries `prim_inet:async_accept/2` completions as
`InetAsyncCompletion { to, msg }` (the `{inet_async, ListenSocket, Ref,
Result}` term shape `inet_drv.c` posts); `os_signal_inbox` carries
`OsSignalEvent`s for the OS-signal handler process. Both have a `push` producer
side and a `drain` consumer side, sans-IO.

`inet_async_inbox` is **per-VM** (v0.6): an `InetAsyncInbox` (`Mutex<Vec<_>>`)
held on `Environment` and installed into a slot-scoped thread-local
(`CURRENT_INBOX`) every dispatch step, exactly like `socket_delivery`. Because
the producer is a tokio task on a worker thread (not the scheduler thread that
carries the slot thread-local), the async-accept BIF (`dreamvm-bif-inet`) and
`prim_tty` capture the per-VM `Arc` on-slot via `current_or_fallback()` and move
it into the task, pushing to that captured handle -- the same producer-captures-
the-handle discipline `spawn_socket_reader` uses for its `SocketDeliveryWaker`.
The scheduler drains its own `Arc` (`Environment::inet_async_inbox`) with
`drain_where(ProcessTable::contains)`, taking only its own completions. This
closes the multi-VM-in-one-process mis-route (two Schedulers with colliding pid
namespaces draining each other's completions -- the eldap / ftp `{error,closed}`);
within one VM at `+S>1` the N siblings share one `Arc<PidGenerator>`, so every
pid is globally unique and the `contains` filter routes each completion to its
sole owner.

`os_signal_inbox` owns one queue and native-subscriber registry per VM. The OS
signal itself is process-level. Each VM owns a Tokio signal stream and watcher
task that captures its typed inbox. Tokio's process signal registry broadcasts
each occurrence to every registered stream, so every subscribed VM receives
one copy without a process-global VM registry.
The scheduler drains only its VM's queue, delivers `{notify, Signal}` to that
VM's `erl_signal_server` and native subscribers, and routes subscriber delivery
to the owning scheduler shard. Dropping a VM removes its weak destination;
recreating a VM starts with an empty queue and subscription set.

`os:set_signal(Signal, ignore | default)` disables `erl_signal_server`
delivery and aborts that VM's watcher when it has no native subscriber for the
signal. Another VM's mode and watcher are unchanged. DREAM does not attempt to
install conflicting process dispositions for independent VMs.

A watcher armed only by `Env::trap_signal` stays alive after its final native
subscriber exits and is aborted when the VM drops. The set is bounded by the
fixed supported signal inventory; removing the last-subscriber watcher eagerly
would require a scheduler-to-watcher lifecycle callback and has no delivery
correctness effect.

## `socket_delivery` -- active-mode socket message registry (A7)

The `socket_delivery` module is the shared home for active-mode socket
delivery. Each `Scheduler` owns one `SocketDeliveryRegistry` in an `Arc` and
installs it into a slot-scoped thread-local (mirroring `async_bif` and the
`vm_registries` discipline), so two VMs in the same process never
cross-deliver; off-slot callers fall back to a process-wide instance. It sits
between the producer (the tokio reader tasks spawned by
`dreamvm-bif-inet` at L6 / `dreamvm-bif-ssl` at L7) and the consumer (the
scheduler's `run_one` at L7). It lives here, not in `dreamvm-port` (L7) beside
`PortTable`, because `dreamvm-bif-inet` (L6) cannot depend upward on L7: ports
are opened by the runtime, but sockets are opened inside the BIF crates, so the
shared table must sit *below* both producers. `dreamvm-resources` (L5) is the
lowest crate the inet (6), ssl (7), and sched (7) crates all already depend on
-- and a socket is exactly the kind of long-lived `Resource<T>` whose async
lifecycle this crate exists to coordinate. The module is sans-IO: it holds a
`std::sync::mpsc::Receiver` and an active-mode state machine
(`ActiveMode::{Passive, Once, Multi(n), True}`, mirroring `inet_drv.c`'s
`INET_CHECK_ACTIVE_TO_PASSIVE`), with no tokio and no `.await`; the tokio reader
task feeding the channel lives in the BIF crates. Public surface: `register`,
`arm`, `set_owner`, `active_mode`, `deregister`, `drain`, and the
`message_term` / `passive_term` term builders (which intern atoms via a caller
closure, keeping this module free of an atom-table dependency).

## NIF resources round two (v0.7 NIF-3)

NIF-3 layers the typed + lifecycle + observability surface on top of the generic
`Resource<T>` substrate. Design decisions:

- **Typed downcast (`enif_get_resource` analog).**
  `Resource::<T>::from_resource_ref(&ResourceRef) -> Result<Resource<T>,
  ResourceError>` recovers a typed owning handle from a term-carried resource.
  Mechanism: `ResourceRef::clone_any_arc()` upcasts the erased
  `Arc<dyn ErasedResource>` to `Arc<dyn Any + Send + Sync>` (stable trait
  upcasting -- `ErasedResource: Any` is a free supertrait, auto-satisfied by
  every `'static` implementor), then `Arc::downcast::<ResourceInner<T>>`. No
  `unsafe`. Only resources created through `Resource::<T>::new*` are
  `ResourceInner`-wrapped; custom `ErasedResource` implementors (counters,
  crypto streaming) store their concrete type directly and use
  `ResourceRef::as_erased_any().downcast_ref` instead -- `from_resource_ref`
  returns `TypeMismatch` for them. The `FromTerm`/`IntoTerm` impls for
  `Resource<T>` live in `dreamvm-nif` (the public author prelude).

- **Two lifecycle traits (the serde split).** `NifResource` (marker:
  `RESOURCE_NAME` + `live_count()`) is the mechanical, macro-generated impl that
  makes a type *counted* by `dreamvm:resource_info`. `OnOwnerDown: NifResource` is
  the *opt-in, hand-written* behavioural trait carrying `on_owner_down(&self,
  owner: &Pid)`. A single trait impl cannot be part macro-generated (the count
  boilerplate) and part hand-written (the hook body), so they are split: the
  common "just count it" case is a one-line `#[resource]`, and the owner-down
  hook is an explicit, reviewable choice. `#[resource]` (in
  `dreamvm-nif-derive`) generates the `NifResource` impl + a `ResourceTypeInfo`
  inventory submission; it does not touch the type or generate behaviour.

- **Counting.** `ResourceInner<T>` carries an optional `&'static AtomicUsize`.
  `Resource::new_nif`/`new_owned` bump it at construction; `ResourceInner`'s
  `Drop` decrements it exactly once when the last handle drops -- so the count
  reads as *live allocations of the type* (OTP's "collected when the last handle
  drops"), not open-ness. Plain `Resource::new` sets it `None` (uncounted).
  `dreamvm:resource_info/0` returns `#{Name => Count}` over every registered type
  (types with zero live instances still appear -- link-time registration -- so
  the key set is stable for a before/after leak watch); `/1` returns one type's
  count by atom name, or `undefined`.

- **Owner-down (`ResourceOwnerRegistry`).** Per-VM, keyed by owning `Pid`,
  holding `Weak<dyn OwnerDownHook>` (never strong -- a strong clone would pin the
  resource against GC, the leak the socket table must actively sweep). A resource
  created via `Resource::new_owned` (or `track_owner`) registers under the
  ambient owner (`owning_pid_attribution`, the socket attribution stamp). The
  scheduler installs the registry per-slot (like `async_bif`) so creation
  registers, and fires a dying process's hooks from `Scheduler::
  cleanup_owned_resources` during the exit sweep -- BEFORE `exit_process` drops
  the heap (so the hook runs before the GC force-close the heap-drop triggers on
  the `ResourceRef`s). Draining the owner's entry makes the fire idempotent per
  pid; dead weaks (already-collected resources) are skipped.

- **P3 poisoned = dead.** A `Mutex` poisoned by a panicking holder is refused:
  `with_value`/`with_value_mut` return `ResourceError::Poisoned` (a defined
  error, never possibly-torn state), and `is_closed()` reports it closed. This
  replaces the prior silent poison-recovery (`into_inner`).

- **P7 drop-catch.** `T::drop` runs inside `catch_unwind` on BOTH the
  explicit-close path (`force_close`) and the natural last-`Arc`-drop path
  (`ResourceInner::drop`), so a panicking destructor can never unwind into the
  GC collector / `Arc` machinery. The owner-down hook fire is likewise caught.

- **P4 bounded `{rust_panic, Msg}`** (`native_panic` module). `rust_panic_reason`
  builds the native-process-tier abnormal-exit reason as `{rust_panic, <<Msg>>}`,
  the message truncated (on a UTF-8 char boundary) to `MAX_PANIC_MSG_BYTES`
  (256) so a runaway payload cannot bloat the exit signal. Consumed by
  `RustProcessHost::drive`; `dreamvm-host-runtime::supervise` applies the same
  `truncate_panic_message` cap to its host-task panic log line.

- **P6 caught-dispatch guard** (`native_panic` module). `CaughtDispatch` is a
  thread-local RAII depth-counter the synchronous native catch sites hold across
  their `catch_unwind`. The daemon panic hook runs on the panicking thread
  *before* the stack unwinds, so `in_caught_dispatch()` reads `true` at panic
  time and the hook skips the crash-dump / stderr path meant for a genuine
  crash. Wired at `RustProcessHost::drive`; the `#[bif]` dispatch macro and the
  CLI daemon hook are one-line adopters (`let _g = CaughtDispatch::new();` and
  `if in_caught_dispatch() { return; }` + `capture_crash_backtrace` for P5). P5
  itself (`dreamvm-logging::capture_crash_backtrace`) captures a backtrace only
  when NOT in caught dispatch.

Threading contract: `T::drop` may run on any thread (a message send moves the
last handle across processes), so a `Drop` impl must not touch `Env`/scheduler
state; owner-visible teardown goes in `on_owner_down` (scheduler thread, table
access). Both must be idempotent (owner-down then GC-close must not double-fire).

B6 contention (`benches/b6_resource_contention.rs`, diagnostic -> guidance): the
single-`Mutex<HashMap>` owner registry is adequate -- registration is a
create-path op amortising ~406 ns/reg even at 8 contending threads; counting
adds ~8 ns/create and downcast ~9 ns. Sharding by owner-pid hash is the
documented escape hatch if a real resource-creation storm ever shows it.

## Public API

```rust
// Marker trait -- blanket impl for T: Send + Sync + 'static.
pub trait ResourceState: Send + Sync + 'static {}

// Typed, ref-counted resource handle.
pub struct Resource<T: ResourceState> { /* priv */ }

impl<T: ResourceState> Resource<T> {
    pub fn new(value: T) -> Self;
    pub fn strong_count(&self) -> usize;
    pub fn is_closed(&self) -> bool;
    pub fn close(self);   // idempotent; runs T::drop immediately
    pub fn with_value<F, R>(&self, f: F) -> Result<R, ResourceError>
    where F: FnOnce(&T) -> R;
    pub fn with_value_mut<F, R>(&self, f: F) -> Result<R, ResourceError>
    where F: FnOnce(&mut T) -> R;
    pub fn as_resource_ref(&self) -> ResourceRef;
    pub fn type_name(&self) -> &'static str;
}

impl<T: ResourceState> Clone for Resource<T> { /* manual; no T: Clone bound */ }
impl<T: ResourceState> Debug for Resource<T> { /* shows type/closed/count */ }

// Type-erased handle for Term storage. Defined in dreamvm-term; re-exported here.
pub struct ResourceRef { /* priv; defined in dreamvm_term::resource */ }

impl ResourceRef {
    pub fn is_closed(&self) -> bool;
    pub fn close(&self);  // idempotent
    pub fn strong_count(&self) -> usize;
    pub fn type_name(&self) -> &'static str;
    pub fn ptr_eq(&self, other: &Self) -> bool;  // Arc identity check
    // Note: type_mismatch_error removed at v0.4 P1 (ResourceError is in
    // dreamvm-resources; ResourceRef is now in dreamvm-term which cannot
    // depend on ResourceError). Construct ResourceError::TypeMismatch directly
    // at BIF call sites; a convenience helper will land in a BIF-facing crate
    // at B2.
}

impl Clone for ResourceRef { /* via Arc clone */ }
impl Debug for ResourceRef { /* shows type/closed/count */ }

// Error type.
pub enum ResourceError {
    AlreadyClosed,
    TypeMismatch { expected: &'static str, actual: &'static str },
    Poisoned, // NIF-3 P3: a holder panicked; access refused (also is_closed()==true)
}

impl Display + Error for ResourceError {}
```

## Dependencies

At v0.4 P1: `dreamvm-term` (path dep). `ErasedResource` and `ResourceRef`
moved to `dreamvm-term` at P1 so that `Repr::Resource(ResourceRef)` can
live at layer 4 without inverting the dependency graph. `dreamvm-resources`
implements `ErasedResource` on its `ResourceInner<T>` and re-exports both
types for backwards-compat. `erly-symbols` supplies the canonical `Pid` the
`async_bif`, `dist_inbox`, and inbox modules use (identity types live once in
`erly-symbols`, ADR 0004). At v0.7 NIF-3, `inventory` was added: the
`#[resource]` macro and hand-written NIF resource impls submit
`ResourceTypeInfo` registrations collected at startup for `dreamvm:resource_info`
(the same link-time mechanism the BIF registries use). `criterion` is a
dev-dependency for the B6 contention rig. `loom` is a `cfg(loom)`-only dev
dependency for the model-checking harness. No other DREAM-crate dependencies
(in particular NOT `dreamvm-nif`: the `FromTerm for Resource<T>` edge points
the other way -- `dreamvm-nif` depends on this crate).

## Out of scope

### Out of domain

- **GC heap layout.** Where `ResourceRef` lives on the process heap
  is `dreamvm-gc`'s concern. `dreamvm-resources` owns the ref-count
  and drop logic; GC owns the allocation and collection mechanics.
- **Socket / file / DB handle implementations.** Per-resource-type
  BIFs land in their respective BIF crates (v0.3+). `dreamvm-
  resources` provides the generic `Resource<T>` substrate only.
- **NIF ABI.** NIFs as an external C interface are a v0.4+ concern
  per `docs/design/02-roadmap.md`. `dreamvm-resources` serves
  internal Rust BIFs only at v0.2.
- `runtime_metrics` module: a typed per-VM owner for the reductions total, VM
  monotonic epoch, and destructive last-call baselines used by
  `statistics(wall_clock | runtime | reductions | exact_reductions)`. Sibling
  schedulers share its `Arc`; independent or recreated VMs receive a fresh
  owner. It deliberately contains no type erasure and no ambient global.

### Deferred (with engineering reason)

- **Weak references / observer pattern.** v0.3+. Engineering reason:
  the only v0.2 consumers hold strong refs; weak-ref semantics require
  a use-case (e.g., process monitors over resource handles) that does
  not exist until v0.3 distribution work.
- **Differential oracle.** v0.2 C3 chunk. Engineering reason: oracle
  entries for resource lifecycle require atom/tuple term notation
  (C2 chunk) to express the resource-closed error in oracle form.

## Definition of done

- [x] `Resource<T>` defined with `new`, `clone`, `close`, `is_closed`,
  `with_value`, `with_value_mut`, `as_resource_ref`, `strong_count`,
  `type_name`.
- [x] `ResourceRef` defined with `is_closed`, `close`, `strong_count`,
  `type_name`, `ptr_eq`. (`type_mismatch_error` removed at v0.4 P1;
  see Public API section note.)
- [x] `ResourceState` marker trait with blanket impl.
- [x] `ResourceError::AlreadyClosed` and `ResourceError::TypeMismatch`.
- [x] Explicit-close idempotent (Option-take; T::drop runs at most once).
- [x] Tombstone observable via `is_closed()` on all clones.
- [x] Drop coordination hook: `ResourceRef` backed by
  `Arc<dyn ErasedResource>` with `is_closed` / `force_close`; GC
  can wire it in at A6 without further changes to this crate.
- [x] 40 constructed-input unit tests: `Resource<T>` / `ResourceRef`
  lifecycle (create / clone / drop / close / use-after-close / error
  display) plus the `async_bif`, `dist_inbox`, and `socket_delivery`
  module invariants.
- [x] Loom concurrency harness (`tests/loom_socket_delivery.rs`): 2
  model-checked tests over `SocketDeliveryRegistry` concurrent
  register + drain and concurrent id monotonicity.
- [x] Loom concurrency harness (`tests/loom_cross_sched_inbox.rs`,
  multi-scheduler R1): 1 model-checked test over
  `Channel<CrossSchedSignal>` -- two producers + a concurrent consumer
  drain asserting no-loss / no-dup + per-sender FIFO (the cross-scheduler
  inbox seam, design loom DoD harness #1).
- [x] Loom concurrency harness (`tests/loom_introspect_reply.rs`,
  observability O4a): 1 model-checked test over `IntrospectReply` --
  a target serve `deliver` racing a requester trap `take`, asserting
  no-loss + exactly-once (the cross-process introspection reply seam).
- [x] ADR 0005 7-item release-readiness checklist (Z3 walk: clean).

## Performance budget

- `Resource<T>` creation: one Arc allocation; acceptable for BIF
  call frequency.
- Ref-count increment/decrement (clone, close, drop): atomic ops;
  under 10ns on the hot path.
- `with_value`: one Mutex lock/unlock; under 50ns uncontended.
- Benchmarks: no criterion harness in this crate yet. Resource-lifecycle
  baselines are deferred to the C4 chunk (no `benches/` target or
  criterion dependency is wired today).

## Test strategy

- **Constructed-input tests (40)**: `Resource<T>` / `ResourceRef`
  lifecycle -- create / access / close sequence; close is idempotent
  (T::drop runs exactly once); use-after-close returns `AlreadyClosed`;
  `ResourceRef::close` runs drop immediately; `strong_count` reflects
  all clone contributions; error Display. Plus the per-VM `async_bif`
  attribution isolation, `dist_inbox` routing, and `socket_delivery`
  active-mode state-machine invariants.
- **Loom model-checking** (`tests/loom_socket_delivery.rs`,
  `cfg(loom)`): 2 tests exercising `SocketDeliveryRegistry` under
  concurrent register + drain (exactly-once delivery) and concurrent
  id allocation (distinct ids). Run with
  `RUSTFLAGS="--cfg loom" cargo test --test loom_socket_delivery`; not
  compiled into normal builds. See `docs/stewardship/resilience.md` for
  the model-checking discipline.
- **Real fixtures**: deferred to C3. Resource lifecycle is
  transitively exercised by the B3 process BIF rewrite's end-to-end
  tests.
- **Differential tests against C BEAM**: C3 chunk; resource BIF
  error semantics verified against OTP's `enif_*` equivalents.

## Runtime stance

Sans-io. `Resource<T>` uses `Arc` and `Mutex` from `std`. No async,
no I/O. Per ADR 0002, layer-5 crates are foundation tier. The
`socket_delivery` registry (A7) preserves this: it holds a
`std::sync::mpsc::Receiver` and a state machine but performs no I/O and no
`.await`; the tokio reader task that feeds its channel lives in the socket BIF
crates, not here.

## Open questions

- **`strong_count` includes all Arc clones.** *(resolved in A5 fix
  pass: doc note added to `Resource<T>::strong_count`.)*
- **Re-entrant deadlock in `with_value`.** `with_value` acquires the
  `Mutex` guard. If a caller calls `with_value` from within the closure
  passed to `with_value` (re-entrant call on the same `Resource<T>`),
  the Mutex deadlocks. BIF bodies are short and do not re-enter the
  resource they are borrowing, so this cannot occur today. The re-entrant
  case is a programming error detectable by a `try_lock` + explicit error,
  but the API change is non-trivial. v0.6-IN hardening.

- **Mutex poisoning.** *(resolved at v0.7 NIF-3, P3.)* A poisoned
  `ResourceInner` lock is now a *defined* error, not silent recovery:
  `with_value`/`with_value_mut` return `ResourceError::Poisoned` and
  `is_closed()` reports it closed. A poisoned resource behaves as a dead
  resource -- never handing back possibly-torn state (P3). See the NIF-3
  section.
