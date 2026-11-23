# dreamvm-resources

Debugger inspections carry only validated register, frame, slot and flat-copy
limit scalars through the existing introspection request. They retain no
process word, register bank or target heap. The original target and requester
routes keep their existing once-only admission and reply retirement.

The closed introspection result distinguishes an unauthored debugger context
from a retired target's default reply. Its source-free refusal reaches only
the original debugger requester and retains the same reply retirement path.

Selected receive-timeout controls carry only the original PID and canonical
Ref. Recovering single-value admission uses the existing prepared queue
segment and returns unchanged custody on allocation or receiver refusal.
The scheduler retains failed admission in the original FIFO head.


Prepared passive socket notices retain their original same-VM queue credit and
Port identity. The original callback may bind only that passive event's scalar
recipient to its current controlling owner before option effects. Captured-caller
inet replies and other notice purposes cannot be rebound.

The distribution inbox also carries the original native-fiber send receipt.
Its canonical VM Ref qualifies the exact pending operation without importing a
process-layer generation type. Fallible single-event admission returns the same
event; producer retry cannot replay the already admitted frame.
Its hidden optional-event commit hook reserves capacity for zero or one event,
runs source bookkeeping while the queue is locked, and publishes a present
event only after that commit. Refusal preserves the option and skips the
callback; an empty option still runs the bookkeeping callback.

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-resources` is the sans-I/O home for native resource lifecycles and
small pieces of VM-owned coordination state that several higher layers share.
It contains no scheduler, socket implementation, process heap, or direct I/O.
Source-free native message recipes share one tuple construction policy for
direct destination builds and the existing deferred receiver's single-message
result tuple. Socket registry notices retain that original recipe after
canonical Arrival admission; caller-free cleanup retains the native inbox.
Canonical message, reason, inet-control, and process-group carriers are
ordinary source paths. There is no term-storage composition selector.
Native trap admission captures the current allocation accounting context. Each
original asynchronous future poll and blocking worker closure enters that same
context, restoring its predecessor before Pending or unwind. Off-slot drivers
carry the same captured context; no complete memory capability is certified.

Its runtime-neutral trap coordination may use an entered Tokio handle to launch
work, but higher layers still supply every future, blocking closure, and
BEAM-visible result shape. Source-bearing blocking work uses the same
operation result slot to retain its input before submission. Saturation
returns that exact input without host effects; permanent worker closure
completes the original failure recipe with its conserved source. The worker
temporarily borrows it and restores input and result before waking its
original trap. Polling
never holds the slot mutex while executing host I/O.

The crate has two related jobs:

- expose opaque, typed Rust values safely to BEAM terms (including compile-time
  `NifResource::LAYOUT_HASH` + `dylib_gen` layout verification on
  `ColdResourceTable`, returning `ResourceError::StaleDevResource` rather than
  casting mismatched generations under ADR 0066); and
- provide low-level queues, registries, counters, and policy stores whose
  producers and consumers live in different higher-level crates (including
  `DevResourceLayoutInfo`, `DevServiceLayoutInfo`, `ResourceReloadAction`,
  `ServiceReloadAction`, and `LoadedDevCrateInfo` read by `dreamvm:code_info/0,1`).

`sendfile_source` defines `SendfileSource` (`OsFd(OwnedFd)` or
`ImmutableBytes(Arc<[u8]>)`), `SendfileSourceLookup`, and the `12`-byte
immutable handle token used by `dreamvm-bif-file`, `dreamvm-bif-inet`, and
`dreamvm-port` so `file:sendfile/2,5` and `socket:sendfile/5` transfer both host
descriptors and immutable bundled archive assets without introducing a
file/socket dependency cycle. The enum contains no socket, resource registry, or
direct I/O implementation, and dropping a retained source releases its
duplicated descriptor or shared byte slice cleanly.

`net_ticktime` is one such shared queue. It carries no socket or scheduler:
the BIF and native-host surfaces publish requests, while the node coordinator
owns OTP rounding, transition timing, and live transport mutation. Its snapshot
lets either query surface report the stable value or the current transition
target without reaching upward into the coordinator.
The mutation queue is capped at 1024 pending requests per VM. Saturation is
reported loudly as `system_limit` rather than allowing control traffic to grow
memory without bound while the runtime owner is delayed.

The group-leader admission receipt is a unique scalar producer/wait pair.
It carries no process word, heap, or scheduler lease. The current native trap
owns the wait, and the distribution FIFO owns the producer until frame
installation or best-effort retirement. Receiver cancellation is visible before
enqueue, so a retired issuing call cannot publish a new control operation.

Socket delivery retains one typed `SocketIdentity` in its existing registration,
passive notice, pending delivery and destination builder. Classic inet plans
supply the exact canonical Port before host effects; modern and native resource
APIs retain their original resource allocation. Port registration and owner
transfer require the registry's exact VM identity domain. HTTP builders use the
same custody and destination construction path. Under test observability, a
read-only owner-qualified count observes queued inet replies in the original
notice FIFO without consuming, duplicating or publishing a delivery. A
feature-only exact-owner selection hold keeps the actual inet reply in that
same queue while a lifecycle consumer establishes its terminal cut. Releasing
the hold lets ordinary delivery consume the original notice; production builds
contain neither the hold field nor its selection branch.

The concrete `port_profile` journal and activity token also live here so
canonical classic readers can retain the same source admission without an
upward dependency. PortTable remains the sole drain and binds timestamps,
cancellation and notification. Each classic backing retains its original
Port, journal and actual worker counter; idle readers do not activate tokens.
The pending birth reserves its original callback token before host effects,
and only that issuing operation activates it. Activation reports whether a
timestamped edge was captured; disabled profiling does not refuse admitted
work. An atomic hint tracks actual queued profile edges under the journal
mutex, excluding reserved credits. Empty front checks avoid that mutex; a
nonempty hint still rechecks the queue. Publication sets the hint before
notify_one, whose stored permit covers a later owner wait after a racing
empty observation. Pop and cancellation update it before callbacks. The existing global
profile sequence gate remains responsible for delivery order.

## Shared byte buffers

`prim_buffer` owns the canonical resource and byte state used by the selected
`prim_buffer` providers. Segments, the small-write accumulator, and mutation
generation live once in this sans-I/O owner. Its fallible contiguous guard
provides a file-reader loan; preparation preserves all source segments on
refusal. The guard retains the resource borrow and publishes its
final byte count and mutation generation when the loan ends.

Append preparation consumes no source or queue bytes before terminal admission.
The caller retains its owned chunks and frozen backings across refusal. An
unpublished preparation receipt is discarded; the next attempt requalifies the
current geometry before committing.
A collected binary of at least 2048 bytes already guarantees direct append, so
its spare capacity is shed immediately. Smaller collected buffers remain owned
until the original flush/direct geometry chooses freezing or accumulator copying.
A previously frozen chunk keeps the same shared backing across retries, including
when concurrent reads or writes change the next preparation's geometry.

## Cross-scheduler coordination

Normal-scheduler online completion may carry an opaque observation of its
original operation identity. Equality uses the original std or loom Arc
allocation. The observation owns no count, result, requester, or execution
capability; the scheduler transition and stopped call retain those authorities.
No Tokio channel enters this transport layer. The existing PID control FIFO
carries a completion observation to the current owner; the result is published
in the original scheduler-local channel before that control becomes visible.

The VM Environment owns one `trace_lifecycle` coordination handle for exact
bulk trace exclusion. Its lexical permits carry no process or port identity.
The original issuer retains a parsed immutable process-domain operation,
including its session and detached tracer state, while the coordinator carries
only a weak reference to that source. Per-home visits upgrade it outside owner
loans and revalidate the same generation and physical seat at publication.
The issuer releases or revokes its reservation before retiring that source.
An absent source during a current Exclusive visit is an ownership invariant
failure, never a successful partial count.
A reversible request rejects new lifecycle admission, drains existing permits,
and accepts only topology-minted owner grants before exclusion. Each move-only
grant belongs to its actual scheduler, with no numeric ACK API. Ordinary
admission is restored by the same unique request; terminal takeover permanently
revokes it. Scalar release marks wake debt only; an out-of-guard completion
flushes it before parking. The process-domain consumer shares these owners;
legacy all-domain and Port enable remain separate activation boundaries.

An ordered trace-info snapshot transports custom numeric weak indices separately
from the legacy `default` marker. Its optional index represents the latter as
`None`, so the first custom weak index `Some(0)` remains numeric through reply
publication. This carrier owns no session registry or session lifetime.

`cross_sched` owns the runtime-neutral transport and activity primitives shared
by the process and scheduler layers. `Channel<T>` carries scheduler-owned
control records through a minimal MPSC queue. `CrossSchedulerActivity` tracks
routes with one sequentially consistent generation per source scheduler. Each
generation occupies its own 128-byte-aligned slot, so unrelated scheduler
threads do not exchange ownership of one route-hot cache line. Quiescence code
captures the complete generation vector; any changed source makes the fence run
another settling round.

`PreparedOwnedBatch<T>` and `OwnedBatchQueue<T>` provide the purpose-neutral
allocation boundary for work that may remain deferred before publication. A
prepared batch owns its entries and one fallibly allocated seal node without
registering destination state. Committing it under a caller-owned queue lock
moves only vectors and links, while an oldest-first owned drain preserves the
queue mutation order across ordinary entries and multiple prepared commits.
Rejection and cancellation therefore drop private storage without acquiring
the eventual destination lock. Queue wrappers remain responsible for admission,
locking, wakeups, and dropping rejected payloads after releasing their locks.
An owned drain can restore one claimed front entry and its untouched suffix
into the same exclusively held, still-empty queue without allocation. A
refilled destination rejects restoration and returns the drain unchanged.

`cross_sched::Channel` uses this segmented queue behind its poison-recovering
mutex. Ordinary sends, allocation-complete batch commits, and amortized O(1)
front withdrawals share one FIFO; batch commit returns the untouched batch when
the single receiver has closed.
Restoring a refused head publishes its pending count under that same mutex,
so a concurrent append cannot have its count increment overwritten.
Paired publishers can hold a prepared-send admission across another durable
publication, commit the channel batch before releasing that admission, and
therefore prevent receiver close from consuming the wake before its work is
visible.
Receiver close drains under the lock and destroys the owned drain after
releasing it, so payload destructors cannot reenter a held channel mutex.

Synchronous selected timer access uses a rootless by-home control and a
once-only scalar result cell. The process BIF parks its caller before the
control is published, the arming scheduler completes the cell after reading or
cancelling its wheel, and dropping an undelivered control completes the wait
with `false`. The requester's PID does not redirect the by-home control.
Async timer access uses the same by-home wheel control with an immediate `ok`
caller terminal. An ordinary reference result travels back as typed scalar
metadata, and the requester's home builds its info message under the exact
mailbox owner. Capacity failure restores that scalar result at the FIFO head.
Payload-bearing no-timer references stay in their calling process instead of
entering this cross-scheduler control.

An inbound distribution message crosses this layer as an immutable compiled
ETF recipe. Its sequence-trace token keeps the compiled label and typed
flags, serials, and sender identity beside the payload. The destination owner
therefore remains the only authority that can materialize either graph, while
the distribution coordinator can retain or restore the exact FIFO head without
inventing a temporary heap owner.
The selected envelope also retains OTP's `ERL_MESSAGE_FROM` as a canonical
process PID, port identity, or atom. Producers must supply that identity
explicitly; a destination cannot reconstruct it from the message payload.

Inbound exits use the same ownership law. `normal` and `kill` remain rootless
sentinels, while every other exit or monitor-down reason is an immutable
compiled ETF recipe. A token-carrying exit retains the typed sequence metadata
and compiled label beside that reason. The distribution FIFO can therefore
retry the exact event without owning a process term or reconstructing token
semantics.

The source index is a scheduler-set construction invariant. A tracker has one
cell per scheduler, and a resident owner records only into the cell matching
its installed home. The multi-scheduler runtime creates the shared tracker. A
single-scheduler runtime does not install cross-scheduler routing or pay the
recording cost.

The exact consumers and deletion owners for these transport, activity,
directory, reply, and owner-grant primitives are frozen in the
[process ingress and control frontier inventory](../design/process/process-ingress-control-frontier-inventory.md).

`MigrationOverride` is the shared compatibility authority for a static
non-base `pid -> home` placement. `prepare_fresh_set` retains one exact shard
and reserves a fresh map slot before returning a move-only
`PreparedMigrationOverride`.
Dropping the token writes nothing; consuming it publishes without a fallible
branch. Ordinary direct scheduler admission uses this token when the child is
resident away from its pure PID home. This is a current-map precursor, not the
generation-stamped route authority selected by C3. With
`test-observability`, it counts exact directory lookups and their hit, miss,
and empty fast-path outcomes, valid fresh publications, and valid removal
attempts and successful scrubs. The observer uses atomics because the
directory itself is shared. A runtime owner
reads or takes it once only after every sibling scheduler stops; per-scheduler
copies must not be merged. The directory stores no route epoch, so the snapshot
does not name or infer one. `CrossSchedulerActivity` generations remain
source-owned quiescence counters, not route versions.
Under the same feature, `CrossSchedulerActivity` maintains a parallel padded
diagnostic cell per source and exposes exact advances across both process and
host routing. Taking the diagnostic snapshot resets only those observer cells;
the sequentially consistent generations used by quiescence remain monotone.

## Owner-grant authority

`owner_grant_runtime` is the trusted production authority boundary around the
private packed owner-grant cell. Construction yields one move-only VM
authority plus topology-aligned move-only home and destination-lifecycle
authorities. Demand, offer, acceptance, flight, source recovery, and terminal
cleanup are opaque capabilities. They expose no numeric source, destination,
generation, or raw transition API. Safe code must present the exact table and
role authority at each transition. The separate lifecycle handle lets VM close
race a source or destination home transition without making either handle
`Sync`.

Every represented destination preallocates one recovery slot. Its exact state
cost is one 128-byte packed demand cell plus one
`Mutex<Option<RecoveryRecord<T>>>`; the private record stores `T`, source, and
ticket inline. A boxed resident therefore keeps only its box owner in the slot
rather than reserving another resident extent. Bootstrap also allocates one
boxed home-handle array and one boxed destination-lifecycle-handle array. Each
entry retains the shared table plus its private role index. Those arrays are
table overhead and must remain in the later resident-density packet. A
one-scheduler VM receives no owner-grant set and allocates none of this state.

`Accepted` never contains or guards `T`. One consuming source call takes the
accepted capability and source-local candidate, then wins exact
`Accepted -> InFlight` before constructing a `FlightOwner`. If close wins, the
call returns the accepted capability and `T` unchanged, touches no recovery
lock, and leaves the slot empty. Once transfer wins, `InFlight` is the capacity
proof: the destination cannot admit another grant while the physical owner may
need recovery. Successful transfer and completion do not inspect recovery
state. Exceptional `Drop` moves the flight into the exact destination slot
without allocation or a fallible send. A later take moves it out only after
releasing the slot lock, and dropping the returned token moves it back.
Poisoning is recovered because the slot critical section only moves plain
container state and never calls user code.

A recovery drain racing exceptional deposit may observe an empty slot. The VM
owner must poll that exact destination again later; this substrate promises no
wake or notification for recovery-slot deposit.

The slot mutex is the exceptional payload publication edge. The packed cell
uses relaxed atomics because it never publishes `T`. A future migration queue
or channel must supply its own send-to-receive happens-before edge for an
ordinary `FlightOwner`; a notification remains only a poll hint. Lifecycle
close races only on the packed exact transition. `NoFlightOutstanding` is
grant-flight quiescence, not resident or process quiescence: stale demand or
accepted tokens may remain, a source may retain its candidate, or a destination
may already hold a `CompletedOwner`. If lifecycle close wins after a slot take
classified the token for source recovery, the failed restore re-deposits the
owner and later VM drain classifies it for terminal cleanup.

This is a trusted-internal RAII contract. `mem::forget`, process abort, and host
termination can leak a capability and stall its generation; destructors cannot
recover those events. Generic `T` proves that this layer does not clone the
value it receives, but cannot prove that callers did not manufacture two
logical owners. The resident layer must provide a sealed exclusive payload.
This substrate does not select peers, scan work, route residents, install
scheduler policy, or replace the current local-only residency policy.

## Typed resources

`Resource<T>` wraps a `T: Send + Sync + 'static` in a reference-counted system
allocation. `ColdRef` (`HDR_COLD_HANDLE`), defined by `dreamvm-core-heap` and
bridged here via `core_resource`, is
the type-erased handle stored in a BEAM term. Built-in OTP resource emulations
(`prim_buffer`, `prim_file`, `prim_socket`, `prim_tty`, `zlib`, `crypto`) wrap
`ResourceRef` in a `MagicPayload`-backed reference term (`is_reference/1 == true`,
formatting as `#Ref<0.x.y.z>`), matching OTP's magic reference semantics and
enabling same-VM ETF serialization and recovery while retaining the typed resource handle.
These built-in resource producers do not yet carry authenticated OTP backing
sizes; each needs its own concrete userdata contract. Rustler-compatible native
allocations use the separate typed producer contract below. Physical allocation
diagnostics remain separate.

All typed and erased clones share one lifecycle:

- `with_value` and `with_value_mut` borrow the live value under its mutex;
- `close` borrows the handle, removes and drops the value immediately, and is
  idempotent;
- surviving handles observe the closed tombstone;
- when the last handle disappears, the allocation and any still-live value are
  dropped; and
- typed reconstruction checks the concrete allocation and returns
  `ResourceError::TypeMismatch` rather than fabricating a cast.

A `WeakResource<T>` is a non-owning locator for that same allocation.
Upgrading it neither creates a new lifecycle nor reopens a closed value.
VM-owned locators must separately qualify their canonical route identity.

The system allocation is not traced as part of a process heap. The term GC only
owns a `ResourceRef`; dropping the last reference releases the Rust allocation.
This makes resource ownership independent of moving process arenas while still
letting BEAM garbage collection determine the natural lifetime of a handle.
`alloc_in_shared_cold_table` returns the slot's `ColdRef` custody: the slot lives
while a process heap, message slab, ETS row, `persistent_term` value, or
`ColdResourceArc<T>` names it, and the last release retires it and queues the
finalizer (see `dreamvm-core-heap`, cold-handle custody).

`ResourceError::Poisoned` is a defined dead-resource state. If a callback
panics while holding the value lock, later access is refused and `is_closed`
reports true. Destructors run inside `catch_unwind` on explicit close and
natural drop so a panicking `Drop` implementation cannot unwind into the GC or
`Arc` machinery.

The hidden typed retirement take shares the original explicit-close transition:
remove the owner registration, take the value even on poison, then end both
guards before returning it to its original retirement owner. It provides no
normal access to poisoned state. Canonical TCP Closing teardown uses this
boundary to revoke work retaining inner capabilities, then independently retire
the value. Ordinary `close` still contains the destructor after the same take;
external aliases remain closed tombstones without waiting for final Arc drop.

That typed refusal is the second half of this crate's answer to mutex
poisoning; `resilience.md` ("Mutex poisoning") states the rule. `Resource<T>`
runs caller-supplied code inside its critical section, so a poisoned value lock
may be torn and the operation reports `Poisoned`. Every other shared lock here
guards a critical section that only performs plain container operations, so a
poisoned guard is recovered with `PoisonError::into_inner` and the operation
proceeds. Neither half panics: a later acquisition that resolved poison with
`unwrap` would re-raise a contained BIF or native-process panic on whatever
scheduler or reactor thread arrived next, turning one process-level
`rust_panic` into a permanent VM-wide failure.

Callbacks passed to `with_value` hold the resource mutex. They must not reenter
the same resource, perform long blocking work, or acquire locks in an order
that can cycle with another holder.

## NIF resource lifecycle

`NifResource` supplies a registered type name and live-allocation counter.
`#[resource]` implements that mechanical contract, and `Resource::new` creates
the ordinary registered handle. The macro also submits
`ResourceTypeInfo` through link-time inventory. `dreamvm:resource_info` reads
the inventory, including registered types with zero live instances.

Registration and live counts are host-process-wide. `Resource::new` does not
select a VM: Rust can create a resource before a VM starts, retain it after a
VM stops, or share the same handle with more than one VM. Every VM in the host
process therefore sees the same `dreamvm:resource_info` snapshot. A future
per-VM metric would need a separate VM-bound allocation contract; it cannot be
inferred from these counters.

The registered name is an observability label, not the resource's runtime type
identity. If independently linked Rust types use the same label,
`resource_info/0,1` add their live counts instead of dropping one registration.
Typed decoding still requires the exact Rust type.

### Linked native registration transactions

`native_registration` is a dependency-free coordination substrate for native
compatibility layers such as the Rustler shim. Link-time declarations identify
an exact native implementation, BEAM module, Rust `TypeId`, and registered
name. A load attempt filters that inventory to its exact module and native
owner, stages registrations locally, and publishes an immutable
`NativeResourceSet` only when its caller commits the surrounding generation.
There is deliberately no process-global `TypeId` registry. The per-VM runtime
state (magic-reference table, finalizer queue, monitors, scheduler leases) lives
in the sibling `native_domain` module and is re-exported from
`native_registration`.

Repeating the same Rust type and name in one attempt is idempotent, matching
Rustler's generated auto-registration followed by an explicit registration in
the load callback. A different type claiming the same registered name is a
typed conflict. Each generation is bounded to 1,024 distinct types; reaching
that correctness cap aborts the attempt rather than publishing a partial set.
The set also records the last successful registration name for each `TypeId`.
Registering one Rust type under several names therefore selects its allocation
type in registration order without leaking that selection across a generation
or VM. Repeating an earlier exact registration selects that name again while
remaining idempotent in the name table.

Staged sets have no runtime owner and cannot mint resource-type leases. On a
successful load, the code server binds the set to one opaque
`NativeResourceDomain` shared by that VM's generations and publishes one
canonical `Arc<NativeResourceSet>`. A `NativeResourceTypeLease` retains that
exact set plus its selected type registration. Exact type identity compares
the generation set, registered name, and Rust type; VM ownership compares the
domain independently of generation. Two VMs linking the same module and Rust
type therefore remain distinct, while a lease can outlive delete and purge of
its code-server binding. This is the ownership substrate for `ResourceArc`
allocation and codecs.

`native_resource` builds the allocation half on top of that lease. One
non-generic `NativeResourceAllocation` record owns the boxed arbitrary Rust
value, its exact `TypeId`, committed `NativeResourceTypeLease`, canonical
`dreamvm_term::Ref`, and finalizer permit. It is the sole production
implementation of term's closed `NativeResourceAllocationManifest`.
`NativeResourceArc<T>` and `ErasedNativeResource` carry the named
`NativeResourceAllocationLease`, so typed Rust ownership, magic-reference term
ownership, monitor jobs, and resource-binary ownership retain that one
allocation rather than copying `T` or adding an independent owner authority.
Typed access is a stable borrowed `&T` through `Deref`; erased access can either
reconstruct an owned typed handle or lend a `&T` whose lifetime is bounded by
the erased lease. Mutation is expressed by `T`'s own interior-mutability types.
The allocation retains its exact committed type lease after the code server
purges the generation binding. Both erased access paths check the concrete
Rust type and reject a mismatch rather than casting by registration name or by
a process-global `TypeId` table. A structural workspace guard admits one
production manifest implementation and one production path each for allocation
publication and binary-lease construction.

The same allocation can safely own a selected binary window. The internal
constructor accepts a higher-ranked selector
`for<'a> FnOnce(&'a T) -> &'a [u8]`; this admits fields, interior slices,
zero-length slices, and static bytes while rejecting bytes borrowed from an
unrelated captured local. A term-layer `NativeResourceBinaryLease` yokes the
selected window to the closed allocation manifest. The selector is consumed
and no byte-provider, callback, finalizer, registry lookup, or raw-pointer
reconstruction crosses into `dreamvm-core-heap`. The initial binary keeps the exact
allocation and generation lease alive even for zero-length and short windows.
Every selector mints a distinct BinRef-equivalent lease, so two selectors over
one allocation remain separately accountable. Aligned derived windows and
unaligned repacks share that binary lease, whose inner retains exactly one
allocation-manifest edge; values through the 512-bit copy threshold release it.
Selector panics are contained before any term is exposed and release the
temporary lease. The allocation stores the original semantic size computed
from `size_of::<T>() + align_of::<T>()` before erasure and the committed
registration's DOWN presence. On the normal 64-bit OTP profile it adds 40
bytes, plus aligned monitor storage when DOWN is present. Monitor geometry
uses target ABI layouts; unavailable geometry rejects only DOWN allocations.
Magic reference recovery and all binary selectors reuse that immutable size.
The selected window remains the physical storage accounting input.

This follows pinned OTP 29.0.5's lifecycle shape rather than its C layout.
`erts/emulator/beam/erl_nif.c::enif_make_resource_binary` increments the exact
resource magic binary and wraps the selected byte window as a refcounted
bitstring. `enif_get_resource` recovers the resource through either a magic
reference or that bitstring's `BinRef`, and `run_resource_dtor` delays the final
destructor until retained monitors and owners release. DREAM preserves those
observable zero-copy and final-lifetime semantics through its named Rust
leases; it does not reproduce ERTS allocation headers.

This lifecycle is deliberately distinct from `Resource<T>`. It has no mutex,
force-close operation, or tombstone. Dropping any typed or erased handle only
releases that owner's `Arc`. The final owner transfers custom-destructor or
ordinary-Rust-`Drop` work to the VM-local bounded finalizer queue; trivial
callback-free payloads deallocate directly. An allocation reserves its queue
permit before becoming observable, so final release cannot fail or allocate
queue capacity. A scheduler drains bounded batches, and pending state remains
visible to scheduler resume, park, idle, drained, and shutdown decisions.
A panicking callback or `Drop` is contained inside the quiet native panic
boundary so it cannot unwind through term GC or `Arc` machinery.
This is the GC last-term semantic split: a Rustler magic-reference term owns an
erased handle and releases it normally, while existing `ResourceRef` terms keep
their explicit-close contract.

`NativeResourceRegistration` carries an optional type-erased destructor,
Rust's `needs_drop::<T>()` answer, and an optional type-erased process-down
callback. The Rustler shim invokes custom callbacks with a fresh
process-independent environment. Callback-time allocation uses only the job's
retained exact generation and is rejected after purge or while stopping. The selected `NifResourceCallbackEnv` exposes exact-VM identity, UTF-8 and
Latin-1 atom admission, source-free ETF decoding, local liveness and name
lookup, and no-sender delivery of an immutable `DetachedTerm` payload. Atom
admission failure is a typed `system_limit`. It exposes no raw owning term,
ProcessState, resident Store, general `EnvOps`, caller pid, or timeslice.

`NativeResourceDomain` also owns per-allocation process monitors. One active
monitor reserves one slot in the same bounded scheduler auxiliary queue as
finalizers. It carries an opaque operational token, a weak allocation handle,
the exact VM-bound target pid and identity domain, and its retained callback
registration. The process
crate's shared live-pid set is the one liveness/exit seam: successful
registration observes that set while holding the resource-domain state, and
successful target removal enters the same domain. A dead-before-registration
target rolls back and returns failure. Target exit upgrades the weak allocation
before releasing the monitor; that strong queued job keeps borrowed `down`
access alive until the callback returns. If final allocation drop wins first,
weak upgrade fails and the monitor is silently removed. Demonitoring and
resource destruction remove active entries without calling `down`.
When no Rustler resource monitor exists, the process-exit hook stops at one
atomic presence check and never locks the resource registry.

This is independent monitoring, not `ResourceOwner` ownership. A resource may
monitor multiple targets, multiple tokens may name one target, and target death
does not close or destroy the resource. VM stopping cancels unclaimed active
monitors while already-queued callback jobs retain their exact generation and
drain through the ordinary scheduler lane.

This layer registers types and owns the immutable erased allocation substrate.
The Rustler shim exposes `ResourceArc` and normal/dirty resource codecs over
that substrate: a magic-reference term owns an erased allocation clone and
reuses the allocation's stable reference identity. Owned decode reconstructs a
typed Arc; borrowed decode lends from the call-rooted erased owner. Exact
generation/type leases govern decode, while same-domain later generations may
re-encode an old allocation. Resource-backed binary ownership uses this same
allocation identity and exact lease; it does not add close semantics. The
resource-layer owner retains the allocation while the Rustler shim constructs
the selected term document and exact-generation reference.
Selected binary decoding recovers the concrete allocation manifest from its
byte lease before checking the registered type and module generation; a
borrowed decoder retains the call-rooted binary lease as its lifetime owner.
Each native resource domain also owns an independent weak magic-reference
table. Actual direct ETF exposure inserts the allocation's exact VM-local
reference identity without increasing its strong count. Direct VM-bound decode
may upgrade that entry; final allocation drop removes only its own entry, and
an expired lookup falls back to an ordinary reference. Textual
`ref_to_list` exposure and same-VM `list_to_ref` recovery use the same table
and fallback rule. Generic distribution conversion also uses it: a foreign VM
sees an ordinary reference, while the source VM may recover a returned
identity if the allocation is still owned elsewhere. A VM identity retains
only weak recovery-service handles, so encoded bytes, generic ETF trees,
textual identities, and identity plumbing cannot extend the domain or
allocation lifetime.
Resource allocation during NIF initialization is not future work: ERTS has an internal
checked-build assertion that it is not allowed in load/upgrade contexts and
defines no supported result. DREAM's Rustler load callback records a sticky
initialization violation and rejects the attempt without publishing the
candidate registration set, even if callback code catches the constructor
panic.

`loaded_resource_call` is the internal call bridge into that substrate. The
interpreter resolves one immutable capability containing the exact
generation's module, `Arc<NativeResourceSet>`, and that VM's exact
`VmIdentityDomain`. The capability exposes a narrow magic-reference mint rather
than a local-node atom: a wire projection cannot reconstruct same-VM ownership,
especially across distribution identity transitions. A normal process-BIF
installs it around its body; a marked dirty
companion moves it into the admitted worker and installs it through
decode/body/encode/detach. One nested
thread-local stack holds `Option<capability>` frames: a matching call pushes
`Some`, while an intervening synchronous native boundary pushes `None` when it
must mask an active outer generation. Lookups inspect only the top frame, so an
`A-old -> B -> A` re-entry resolves A's current generation rather than reaching
through B to the stale A frame. Guards cannot move between threads and restore
the prior frame on ordinary return or unwind; accessors return owned clones,
never a borrow into thread-local storage. With no active outer capability the
`None` path avoids a TLS write. The outermost frame's retirement also releases
the TLS stack backing, so a thread that outlives the VM retains neither its
capability nor its original allocation charge. The shim consumes this scope for
normal- and dirty-call `ResourceArc` allocation and codecs. DREAM's initialization
callback deliberately receives a
masking `None` frame: ERTS defines no supported `enif_alloc_resource` behavior
in its load/upgrade contexts, so even re-entrant initialization cannot inherit
an outer normal call's generation capability.

Synchronous native re-entry through a fully qualified MFA or named external
fun never uses the innermost frame as dispatch authority. Those forms resolve
the target code server's committed current generation even when an old
same-module frame initiated the call. This also makes nested entry into a
second DREAM VM unambiguous: the inner VM selects its own current generation
or rejects before the body. The thread-local stack remains call-scoped resource
authority, not a process-global, cross-VM, or code-selection cache.

Scheduler entry captures the installed VM handles and exact process
attribution before replacing them. Normal return and unwind restore the
outer context, including async state, resource owner, blocking accounting,
socket registries, and clock. A nonvirtual inner VM masks the outer virtual
clock for its entry. Snapshots retain existing handles and canonical PIDs;
they carry no resident word, root loan, or execution lease.

Each VM domain owns a searchable resource-type table keyed by BEAM module and
registered name. Successful CREATE publishes a complete generation set
atomically; an existing searchable key rejects the whole set without a partial
prefix. Entries are weak, so the table cannot retain an abandoned generation.
Staging and failed registration publish nothing, while abort and failed
outer-load rollback explicitly unlink a set that had finalized tentatively.
The same name in another BEAM module or VM remains independent. Duplicate names
inside one transaction retain the earlier exact typed rules.

Purge unlinks the old generation even when an allocation retains its exact
lease. The detached old type remains valid for those old values, but a later
CREATE may publish a distinct same-key type immediately; old and new leases do
not decode as the same type. This follows pinned OTP's
`erl_nif.c::find_resource_type`, `prepare_opened_rt`, `erts_unload_nif`, and
`run_resource_dtor`: purge removes the owner from `resource_type_list`, while
allocation refcounts can keep the unlinked type alive privately. Rustler 0.37.4
requests `ERL_NIF_RT_CREATE` only. DREAM rejects TAKEOVER loudly because it has
not implemented OTP's callback and existing-instance inheritance protocol.

`OnOwnerDown` is separate and opt-in. It is behavior, not registration
boilerplate. `ResourceOwner` captures a pid together with a weak reference to
its VM's `ResourceOwnerRegistry`. Pass that capability to
`Resource::new_owned` or `track_owner`; raw pids never select a registry.
During process cleanup the scheduler removes that owner's entry and fires every
still-live hook before process-heap teardown.

The owner registry stores only `Weak` handles. Tracking must not keep a
resource alive after its last BEAM or Rust handle disappears, and a resource's
registration token holds the registry weakly so it cannot retain its VM.
Explicit close and final handle drop remove the registry entry directly; a
long-lived owner therefore does not accumulate dead hooks or `Arc` control
blocks. A resource has one tracked owner: registering the same owner twice is
idempotent, tracking a new owner replaces the old registration, and tracking
through a different VM registry first removes the old VM's entry. Tracking an
already-closed resource is a no-op. Hook dispatch catches panics. `Drop` may run
on any thread; owner-visible scheduler work belongs in `OnOwnerDown`, and both
paths must tolerate being followed by the other.

`OnOwnerDown` receives the VM-bound `dreamvm_term::Pid` used by DREAM's native
SDK. Keeping that wrapper intact preserves which VM granted the authority;
code that only needs a wire/storage value can project the canonical pid
explicitly with `Pid::to_erly`.

`ResourceOwner::current` succeeds only while a BEAM process is running with its
VM context installed. Missing process context, a process that exits after
capture, and a VM that stops after capture are typed errors. The exit sweep
revokes the process lease under the same lock used by registration, so async
work cannot register a hook behind an already-completed sweep. A captured owner
may move into an async task or another thread without losing its VM scope.
Synchronous BIFs and intercepted native calls capture through that ambient
slot. Native async, thread, and fiber process homes instead borrow their
already-captured capability from `ctx.resource_owner()` or
`fiber.resource_owner()`. The scheduler mints it after the pid becomes live and
before author code starts, then holds it with the process context. Native-only
VMs use the same VM-scoped registry and drain it before process teardown.

## VM-owned state

The following modules are typed stores shared by sibling schedulers of one VM.
Independent or recreated VMs receive independent instances:

- `env_store`: the environment used by `os:*` BIFs and spawned children;
- `vm_settings`: filename, standard-I/O, printable-range, warning, and
  error-logger policies;
- `os_monitor`: CPU baseline generations, service start flags, and
  memsup/disksup configuration;
- `io_accounting`: monotone host-I/O byte counts;
- `runtime_metrics`: reductions, VM epoch, attributed user CPU, opened process
  slots, and independent destructive statistics baselines. Reductions, context
  switches, and opened-slot counters use 128-byte-aligned thread-striped slots
  summed on observation so multi-scheduler updates do not bounce a single shared
  cache line. Scheduler steps
  and blocking callbacks share one thread-bound CPU scope. Nested entry pauses
  the outer interval and resumes it after inner return or unwind. The same VM
  metrics owner counts declared dirty CPU and IO native calls separately.
  Stable logical CPU and IO execution seats govern actual callback concurrency
  on the existing blocking backend. Admission reserves its existing bounded
  blocking credit before asynchronously waiting for an online seat; submission
  transfers that exact credit under accounting-Arc qualification without a
  second reservation. The existing Rustler holder retains detached arguments
  during the wait. Cancellation drops the queued admission and credit without
  occupying a worker. Worker entry rechecks the online limit under the seat
  owner lock. An offline reservation returns a typed deferred invocation with
  the same bounded credit for asynchronous reacquisition, without invoking the
  callback or charging active time. Actual callback entry starts the seat clock;
  completion
  or unwind releases the seat exactly once. Idle seats retain their stable
  identity and elapsed wall epoch. Generic blocking-pool work is not classified
  as dirty native work;
- `blocking_pool`: configured DREAM blocking-pool ceiling, active offload
  count, bounded per-VM Tokio admission, and the bounded standard-worker
  fallback for drives without Tokio. Both worker paths charge completed user
  CPU to the exact submitting VM metrics owner using the scheduler-installed
  safe sampler. The scoped guard folds normal and panic completion, retains
  attribution across caller death, and skips cancellation before execution;
- `native_trap`: workspace-internal result-slot, completion-wake,
  cancellation, resume-time construction, and explicit result-residency
  disposition for async and blocking native traps. It is public so sibling BIF
  crates can share it, but it is not a supported Rust SDK contract. While a
  selected yielding BIF transfers host data into a trap, the scheduler installs
  the exact running pid in the async-BIF and resource registries only for that
  resume call. The scoped attribution is cleared before settlement or unwind,
  and the worker inherits no process or heap authority;
- `vm_services`: the single type-erased logging bridge attached by the
  scheduler layer; and
- `build_info`: immutable assembled-executable provenance, including each
  native manifest entry's source spelling and explicit `rustler_shim` choice.

The shared outbound-connect queue stores validated `NodeName` values. BEAM
atoms and configuration text are parsed by their producers before entering the
queue, so the daemon consumer never has to rediscover whether a queued peer is
a valid node identity.

Queued connect work is scoped to one distribution incarnation. Dynamic stop
drains every request, answers reply-bearing requests with `false`, and clears
the weak work-deduplication index before identity reset. The overload counter
remains monotonic across later restarts.

Each queued or drained request retains an exact pending lease from the VM's
canonical node-entry directory. Dropping an in-flight dial releases that lease;
completion releases it before delivering replies or failure notifications.
The queue's weak index deduplicates work without owning node membership, and an
old completion cannot remove a replacement's index entry. Selected preparation
reserves queue, index, and directory storage without publishing a node. Commit
rechecks live work, publishes a pending lease only for a new dial, and uses the
reserved storage even if a previous dial completed in between.

The connect queue and its weak work index recover their plain container
state after mutex poisoning, as every non-`Resource` lock in this crate does.
Their critical sections never invoke reply callbacks or expose a guard, so an
unrelated contained panic cannot silently disable future dialing; replies still
run only after the queue lock is released. Where a critical section must
consult a caller predicate, as the native-message and socket-delivery drains
do, it decides against the intact queue before taking the queue apart, so a
panicking predicate leaves every queued item for the next drain. Native-message
selective drains skip partitioning when no recipient matches,
shrinking excess capacity to the existing scan target. Matched and mixed
scans retain their original stable partition and returned-vector custody.

Production code reaches these stores through an explicitly installed current-VM
context or a captured `Arc`. Some stores retain thread-local fallbacks for
focused BIF tests that do not construct a scheduler; they are not a
process-wide production owner. Resource owner tracking deliberately has no
fallback because a fallback cannot prove which VM owns a pid.

`EnvStore` samples or accepts owned `OsString` values and never mutates the C
process environment. This preserves non-UTF-8 entries on Unix and avoids the
edition-2024 unsafety of concurrent process-environment mutation. Native code
that calls `std::env` directly therefore does not see later BEAM `os:putenv`
changes.

The reductions and wall-clock observations commit their independent baselines
only after the synchronous destination installation succeeds. Preparation runs
without a metrics lock, so heap replacement can retire resources safely. A
concurrent baseline change repeats preparation with its current delta. Only
final publication holds the lock; it must not reenter the owner, yield, or
invoke callbacks. A rejected build or terminal preserves the baseline.
CPU runtime requires its
own actual accounting source; elapsed time is not a CPU-time substitute.

## Delivery and routing primitives

Several modules sit here because a producer and consumer both need a common
lower layer:

- `dist_inbox` carries distribution events and routes them toward the scheduler
  owning the target process;
- `connect_queue` owns bounded outbound-connect requests and in-flight peer
  deduplication;
- `cross_sched` carries detached messages, signals, introspection requests, and
  reply cells between scheduler owners;
- `socket_delivery`, `native_message_inbox`, and `http_delivery` carry native
  messages into scheduler-owned delivery. Classic inet data can retain its
  ordinary tagged TCP/UDP shape or use OTP's `{Socket,{data,Payload}}` port
  protocol; the latter carries the live list/binary/header split and UDP's raw
  encoded peer prefix without building heap-owned list cells off-slot.
  `native_message_inbox` supports
  direct pid delivery, scheduler-resolved local registered names, and
  selective removal for protocols that must cancel a notification before the
  scheduler drains it;
- `os_signal_inbox` owns one VM's subscriptions and pending OS-signal events;
  and
- `fault_inject` provides explicitly gated race-window hooks for narrow
  concurrency investigations.

Primitive Port connect returns the actual new-link verdict captured under the
original graph lock. Reconnecting an existing endpoint and bang-connected
ownership do not invent a new link. The terminal retains observer incidents
separately from accepted publication and profiling.

Selected classic-inet ownership transfer uses a move-only source progression
in this crate. The live source can become quiesced only after its reader stops
publishing old-owner deliveries, and becomes paused only after a fresh
post-quiescence delivery-registry drain. The paused source is then consumed by
exactly one retarget, passive finish, or rollback terminal. Its paired
acknowledgement and wait cell preserve one final result across scheduler retry,
target exit, cancellation, and provider drop without carrying a process term.
The source's TCP and UDP tags select the called wrapper's mailbox grammar, not
the concrete resource kind: either wrapper can resolve any live classic TCP,
listener, or UDP handle, as OTP permits. UDP grammar also recognizes queued
SCTP tuples, but this does not create a direct selected `gen_sctp` transfer
route.

`DistInbox`, `SocketDeliveryRegistry`, and `OsSignalInbox` are constructed with
the same `VmIdentityDomain` as their VM's `ProcessState` and resident Stores.
Distribution events, socket controlling-process updates, and native signal
subscriptions retain or validate that exact provenance before touching
VM-owned state. A pid imported as external, or minted by another VM, cannot
gain authority merely because its current BEAM projection looks equal. Retained
local wrappers and stable numeric keys continue to identify the same process
when distribution activation changes the VM's wire node and creation.

Distribution monitor completions carry a `DistMonitorRecipient` selected by
the owning connection. `Process(Pid)` follows the ordinary `DOWN` path;
`ChannelAlias` completes an off-VM operation keyed by the same monitor
reference. Both direct monitor-exit events and node-down batches retain this
classification. The inbox never treats a channel's synthetic wire pid as a
local process. Node-down batches also state whether node observers should be
notified, allowing a replaced physical connection to release its owned state
without pretending the peer left the node pool.

These modules own queues and state machines, not I/O. Tokio tasks, distribution
drivers, socket readers, and scheduler wake policy live above this crate.

Cross-thread payloads are heap-independent. `Exit` and `MonitorDown` carry
immutable `OwnedTerm` reasons. Message transport uses `OwnedMessageEnvelope`: one `OwnedTerm` payload or one closed
native build recipe, a typed preserve/reset/install sequence-token action, and
the scalar EEP-76 priority intent. Native recipes cover socket-registry
lifecycle, socket select or abort, classic inet async accept, and `prim_tty`
readiness messages. They retain only `Ref`, `ResourceRef`, atom, and scalar
DTOs. Preparing a recipe reuses its constant protocol names from private
per-thread canonical erly Atom owners. These contain no VM-local atom index,
identity domain, or resource; destination atom admission still happens during
materialization. Only used names initialize, and their owners retire with the
thread. A preparation during later thread-local destruction constructs its
source name directly if that cache has already retired.
Recipe clones share one publication identity so cancellation removes
exactly the queued notification, not a value-equal sibling. An install token
retains its label as a separate `OwnedTerm` plus only scalar metadata and typed
sender identity. `CrossSchedSignal::Send`, inbound distribution `Send`, `RegSend`, and `AliasSend`, and native pid or registered
messages retain that envelope through their lower queues.

The selected envelopes survive source heap retirement, queue cloning, FIFO
delivery, cancellation, selective native draining, and drop without a legacy
term conversion or a process root. They never contain an execution word,
fragment coordinate, or process-heap pointer. Recipient import is deliberately
absent from this crate: the scheduler consumes an owner or materializes a
recipe through one prepared destination transaction, then uses the process
inbox's already-reserved, allocation-free publication terminal. In the
selected runtime, complete message, signal, system-task, liveness, and
introspection carriers enter one process-owned `ArrivalIngress` or its N=1
owner-local equivalent. The cross-scheduler channel transports only a typed
arrival notice for a nonquiet accepted frontier; scheduler controls remain a
separate lane. `Receiver::close_and_drain_owned` returns every accepted notice
so the VM can classify and purpose-retire it outside the channel lock.

The selected process-liveness channel separates request ownership from reply
completion. `ProcessLivenessAck` can only become a default-false
`ProcessLivenessReplyFence`; the target may mark that fence alive, but only the
caller-ingress fold consumes it. Dropping either unique carrier settles false,
which keeps target retirement and caller teardown from stranding a waiter.
The reply fence can qualify its exact retained wait by shared completion
identity; matching creates no new producer or result authority.

Selected process introspection has the corresponding typed result channel.
`ResidentIntrospectReplyAck` becomes an arrival-ingress
`ResidentIntrospectReplyFence` whose default is `undefined`; target service may
replace it with one `DetachedTerm`, but only caller ingress completes
`ResidentIntrospectReplyWait`. `IntrospectItems` carries arbitrary dictionary
keys and key lists as `OwnedTerm`, never `Term` or `OffHeapTerm`. Dropping an
unpublished request, a dead target, requester death, or owner exit therefore
settles the same typed fallback without retaining a process heap.

Monitor transport carries semantic identity separately from residency. A
registered-name setup carries its optional name to the target owner, and a
monitor DOWN carries either `Pid` or `Name { name, node }`. Neither record can
name a scheduler slot or resident generation.

`native_trap` publishes plain `Send + 'static` worker data to one
mutex-protected slot before firing the scheduler wake. The ready slot becomes
`TrapCompletion::Resume`; a producer that dies without publishing selects the
caller's dead-worker recipe. `trap_future_resume_host` returns a plain host
value off slot and a destination-scoped trap when attributed to a process.
`trap_blocking_resume_future_with` retains cooperative cancellation and
publishes only a destination-scoped recipe. No process-local word or owning
`Term` crosses the worker boundary; the destination `ResumeContext` and
`TermBuilder` install the eventual result or exception.

The scheduler polls a trap future by hand, and nothing refills the Tokio task
budget while it does, so a ready oneshot receiver or join handle awaited inside
a trap body would report `Pending` once that budget is spent and strand the
parked caller. `unconstrained_trap_future` wraps such a body in
`tokio::task::unconstrained`; a producer whose trap awaits a Tokio leaf (the pg
provider does) boxes its future through it.

The process mailbox-await state owns its move-only recipe while parked. The
recipe may retain typed data and exact detached resources while contributing
zero mutable process-word roots. Match, timeout, or interruption consumes it;
cancellation or process exit drops it without invocation; await-install and
builder failure leave no partial owner and release or roll back every resource
once. Yielding continuations and deferred-message builders remain non-`Send`
resident state with exact execution-word root counts and scans; they do not use
this detached trap substrate.

The HTTP charlist builder is a selected `DeferredMessageBuilder`. It retains
parsed host data and exact execution-word roots while the destination owner
constructs and publishes each bounded slice.

Empty-path costs matter because the scheduler polls several of these queues.
Channels keep a pending count or equivalent fast check so an empty slot does
not acquire a mutex. Multi-scheduler runtimes register indexed home wakers and
a non-pinning PID-home resolver on `SocketDeliveryRegistry`, so active socket
readers, owner-addressed notices, select readiness, and attributed native traps
wake only the owning scheduler home while preserving broadcast fallback when
home resolution is absent or a process is moving. Wake decisions remain outside
the queue: delivery and scheduling are different responsibilities.

## Async ownership attribution

`async_bif` provides per-VM, slot-scoped attribution of resource creation to
the process currently executing a BIF. Socket constructors capture that pid so
scheduler cleanup can find handles owned by a dying process. Generic native
resources pair the slot pid with the current owner registry in a
`ResourceOwner`, avoiding independent ambient lookups. Both thread-local slot
cells retain one cached `Pid` while a scheduler context is installed and rebind
same-domain `(id, serial)` coordinates in place across slots; uninstalling or
restoring the outer VM context drops the cached identity.

The actual async BIF future lives on the process and is driven by the scheduler.
There is no global trap registry in this crate. Off-slot unit tests use a
per-thread fallback state; two production VMs install distinct owners.

`CancelToken` and `CancelOnDrop` provide cooperative cancellation for blocking
closures. Dropping the parked future flips the token, but a closure that never
checks it cannot be interrupted. Current `native_trap` launches an admitted
closure on Tokio's blocking workers when a runtime is entered, or on the VM's
bounded standard-worker fallback otherwise. Both paths publish owned Rust data
before waking the scheduler. Higher layers own operation-specific errors and
result construction. The blocking trap publishes only a recipe and defers BEAM
term construction to `ResumeContext`. Runtime hosts that already own a reply
or mailbox protocol use the same plain-data producer and retain the
cancellation guard for the service's lifetime. Tokio's own blocking queue
is unbounded, so DREAM admits at most the
configured worker allowance plus a short per-VM queue; host-lent runtimes with
an unknown ceiling receive only that queue allowance. The fallback lets
sibling schedulers in one VM reuse four workers rather than creating one
thread per operation. Both admission paths fail explicitly at capacity. This
crate never performs filesystem, network, or cryptographic work itself.

The native-trap seam is internal infrastructure rather than an SDK extension
point. Its synchronous future path is only for calls with no BEAM process to
park. It drives the future on a short-lived external thread, avoiding nested
`Handle::block_on` when the caller is already inside Tokio, then constructs the
term back on the caller. Calls from a scheduler slot without pid attribution
fail an invariant check instead of blocking that scheduler.

## Panic and termination boundaries

`native_panic` contains the shared low-layer pieces of the native panic
contract:

- `RustPanicMessage` carries bounded panic text to the destination term owner;
- `MAX_PANIC_MSG_BYTES` caps that message at 256 bytes; and
- `CaughtDispatch` marks a panic that a synchronous native boundary will
  isolate, allowing the process-level panic hook to remain quiet.

`RustPanicMessage` is the sealed cross-layer form of watcher panic text. Its
private `Arc<str>` is truncated at construction through the same UTF-8-safe
bound, so clones and equality allocate nothing and no producer can publish an
oversized instance. The destination scheduler can borrow the exact bytes or
request one fallible byte snapshot before constructing its resident exit
reason. The DTO carries no term, heap owner, or destination capability.

`process_exit` holds weak cleanup callbacks for explicit termination paths that
skip normal destructors. It never replaces VM ownership or retains a VM merely
to run cleanup. Allocation-failure abort paths do not call it because locking
and allocation are unsafe in that state.

## Layer boundaries

This crate depends on `dreamvm-core-word` and `dreamvm-core-heap` for cold
resource custody, `erly-symbols` for identity types, `num-bigint`, and
`inventory` for NIF resource type registration. This crate must stay free
of higher DREAM runtime crates and direct I/O implementations.

Concrete sockets, files, TLS sessions, HTTP clients, distribution connections,
and logging backends live in their owning crates. Process-heap allocation and
collection live in the term/GC layers. The scheduler owns when to install a VM
context, drain a queue, fire owner-down hooks, or wake a process.

Do not turn `VmServices` into a generic service locator. It exists for the one
logging attachment that cannot be named at layer 5; new typed VM state should
receive a purpose-named store.

## Feature flags

- `fault-inject` enables test-only race-window hooks and is off by default.
- `test-observability` enables stopped-VM migration-override and source-activity
  operation counters and is off by default.

These features must compile away from production hot paths when disabled. They
are investigation tools, not behavior switches.

## Verification

Rustler magic-resource certification is split according to which runtime can
provide the authority under test:

| Contract | Stock/shim same-source evidence | DREAM-focused evidence |
| --- | --- | --- |
| Reference identity | One unchanged ported NIF checks clone, ordinary ETF, `LOCAL_EXT`, and textual views for exact equality, `phash2`, and map-key lookup | Term and shim tests pin ordinary/magic equality, ordering, hashing, stable allocation identity, and reference classification |
| Recovery and lifetime | Safe and trusted `Env::binary_to_term`, `erlang:binary_to_term`, and `list_to_ref` recover one live allocation; old encodings are rejected by a replacement generation | Direct ETF and generic-distribution tests cover live, expired, foreign, context-free, stale-incarnation, terminal-VM, and returned-reference cases without making bytes, text, or generic terms owners |
| Call and message boundaries | The unchanged NIF returns and accepts resources in normal and dirty calls, then resolves a registered recipient with `Env::whereis_pid` and sends the resource with `Env::send` | BIF argument/return classification, detached local delivery, process-arena transfer, and exact generation/VM capability tests—including equal reference coordinates in two VMs—cover the internal boundaries |
| Callback and code lifecycle | The unchanged source recovers resources in normal, dirty CPU/I/O, destructor, and `down` environments and compares delete/purge/reload behavior | Finalizer, monitor, exit/final-release race, purge, shutdown, and retained-generation tests cover terminal paths that cannot be orchestrated equivalently in stock ERTS |

Remote distribution intentionally has no resource payload representation: the
remote VM receives an ordinary reference, and only the originating live VM can
recover a returned identity. The current scheduler keeps a resource-bearing
resident on its admission home. A later owner-granted transfer must move the
process arena and erased `Arc` owner together rather than serializing the
resource. The matrix therefore certifies those paths at their actual ownership
boundaries instead of inventing portable resource bytes or a hostile-tenant
sandbox.

Ordinary tests cover resource close/drop/downcast/poison behavior, per-VM state
isolation, host-process-wide resource counts, queue routing, active socket modes,
owner-down hooks, metrics, and environment handling. Each module with a shared
lock carries a test that poisons it from a panicking thread and then drives the
structure from the survivor, so a reintroduced `unwrap` on a lock result fails
the suite rather than waiting for a scheduler to hit it in production.
`tests/nif_resource_lifecycle.rs` exercises counted and owner-tracked resource
lifecycles, including immediate deregistration,
concurrent owner changes, exit-versus-registration races, capability
revocation, and transfers between VM registries.

The `cfg(loom)` test binaries model the shared concurrency seams:

- `loom_socket_delivery`
- `loom_cross_sched_inbox`
- `loom_owner_grant`
- `loom_demand_cell`
- `loom_pid_directory_reclamation`
- `loom_run_transfer_lease`
- `loom_introspect_reply`

Run them separately because loom substitutes synchronization primitives:

```bash
cargo test -p dreamvm-resources
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_socket_delivery
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_cross_sched_inbox
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_owner_grant
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_owner_grant_runtime
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_demand_cell
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_pid_directory_reclamation
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_run_transfer_lease
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_introspect_reply
```

The process-ingress arrival model lives in `dreamvm-process` as
`loom_current_routing_wake`, exercising production `ArrivalIngress` staged
message commit, drain, and wake claims directly.

`loom_owner_grant` is the bounded resources-side model for the selected
shadow-only balancing reservation protocol. It uses the real Loom-backed
cross-scheduler channel and treats notifications only as poll prompts. It
covers producer publication and drain-before-park, competing source owners,
destination cancellation after an offer, source eligibility loss after
acceptance, source and destination close, stale grant notification, and
terminal generation exhaustion. The model's record-location mutex serializes
entry into and drain from the channel-owned grant; production remains
local-only until a concrete run-lease or transfer-lease mapping can adopt the
protocol. The named Loom model is the bounded proof; it does not establish production
movement or measured performance.

`loom_demand_cell` model-checks the shared, packed 64-bit `DemandCell` proof
surface for the next owner-grant integration slice. It imports the real
transition code, not a reduced mirror. The raw state machine is compiled only
for standard unit tests and `cfg(loom)`. Ordinary builds cannot name it until
the later move-only source, grant, and cleanup authorities control its
transitions. The cell has four phase bits, ten source-home bits, and 50
non-wrapping generation bits. A one-scheduler VM installs neither the table nor
its advisory hint. `target_has_atomic = "64"` establishes target support for
the operations, not that they are lock-free; production adoption must prove
that property on each supported target. The word itself publishes no pointer
or payload, so all of its operations are relaxed. Queue, channel, and lifecycle
owners retain their own happens-before edges. The 128-byte-aligned cell
contains a coalescing hint that only prompts bounded source polling and never
authorizes a grant.

`loom_pid_directory_reclamation` is the bounded resources-side model for the
selected shadow-only PID-directory and resident-layout lifetime protocol. It
uses the real Loom-backed cross-scheduler channel and moves an admission
reservation into the queued arrival with its payload. It proves that close and
reuse wait for lookup pins and admitted arrivals, stale routes cannot reserve
after migration, an admitted arrival stays reserved during movement, a move
racing close cannot resurrect active authority, and directory, route, and PID
serial generations refuse to wrap. It does not claim that production storage
or PID generation has changed. The model is lifetime evidence for those transitions, not a physical-layout
benchmark or a production movement claim.

`loom_run_transfer_lease` closes the bounded ownership gap left between the
selected owner grant and boxed resident. It keeps grant phase, resident state,
and exact box location separate and moves a non-cloneable owner through the
real Loom-backed cross-scheduler channel. The model covers run and activation
exclusion, accepted-before-extraction cancellation, `InFlight` visibility
before queue publication, endpoint rerouting, panic and channel teardown,
install failure, process close, VM teardown, stamped capability rejection, and
terminal generation behavior. Scheduler endpoint close never disposes an open
process; only process or VM lifecycle authority drops the box. The recovery
queue is bounded shadow proof machinery, not a production promise that `Drop`
may allocate or perform an arbitrary fallible send. The named model exercises that bounded protocol. Production remains pinned
to admission homes as specified by the [actor scope](dreamvm-core-actor.md).

`b6_resource_contention` is a diagnostic Criterion benchmark for live-count,
downcast, and owner-registry contention. Use measurements to justify structural
changes; numeric results from one machine do not belong as permanent claims in
this scope document.

Changes to cross-thread ownership or queue coordination should run the relevant
real scheduler integration test when they join an integrated candidate. Follow
the [working loop](../process/loop.md) for branch-checkpoint and broader
validation cadence.

`IntrospectItems::ProcessDisplay` is a rootless purpose on the existing ordered
introspection request and reply lane. It adds no message queue, callback, or
resident word owner; the target scheduler owns its execution snapshot.

The canonical port activity source also retains driver byte counters initialized
before host effects. All source clones observe the same counters, independently
of network wire statistics. Output counts accepted command envelopes once;
input counts byte-output callbacks, not Erlang term-output callbacks. These
scalar observations do not establish port membership or replace the table's
original publication and close authority.

Socket ownership transfer may borrow the original delivery registry's VM
domain and the immutable activity source's Port. These scalar identity
projections do not add membership or owner state. The provider retains the
original domain through pause and mailbox classification, qualifying a Port
carrier before comparing its wire identity.

Classic output-empty and raw-command reply notices share the existing socket
delivery notice FIFO. A move-only credit reserves capacity before its host
effect and retains the original caller, canonical Port and optional Ref.
Drains preserve that queue allocation; passive producers leave accepted
credits intact. Queue publication only consumes preadmitted capacity, and the
destination builds the exact typed tuple under its ordinary complete roots.
Cancelled credits release their reservation without publishing.

Selected classic controlling-process grants retain an optional purpose-specific
owner-link credit from the original PortTable graph. The credit holds no socket
or process word. Its commit loans that same graph while the paused provider
updates its current owner, then adds the new endpoint and removes only the
previous owner endpoint. Failed admission or provider mutation leaves the graph
unchanged. Native resource grants retain their existing path without a port
credit.

The original native-trap producer owns its Tokio task until completion or
trap retirement. Dropping that producer aborts pending asynchronous work
rather than detaching it, so operation-owned accept membership and other
host sources retire on the runtime. Started blocking operations retain their
existing cooperative cancellation token and result-slot protocol. No
process-local term or scheduler loan enters the worker.

Node-down events and their scheduler-shard projections retain the displaced
connection epoch and the original physical-replacement fact. Delayed cleanup
retains that fact even after the replacement also closes. The token qualifies cleanup without retaining a controller
or granting transport authority; synthetic events may carry no epoch.

The trace lifecycle coordinator stores its sole phase in a private atomic.
All phase transitions, admission, generation, topology, owner acknowledgements,
and publication claims remain serialized by its original state mutex. The
ordinary owner-boundary request query can observe Open or Terminal without
locking; an active observation locks and rechecks the exact phase and generation.
A concurrent Open observation grants no acknowledgement, so the new request
cannot become exclusive until that owner observes and acknowledges its actual
generation at another boundary. Scheduler observations remain fresh at each
existing boundary. The separate wake flag is only notification debt and cannot
stand in for an active request. Notification still follows restoration of owner
loans. This removes the cold query lock without changing trace admission,
interruption, cancellation, or shutdown semantics.

The original native net-kernel lifecycle holds source-neutral cancellation,
auxiliary-task admission and completion notification. The existing host and
transport owners share its Arc. It contains no socket, scheduler, process
word or heap reference. The supervised child itself is outside the auxiliary
count: it first joins those producers, then awaits transport stop, and only
then releases its existing generation-bound terminal completion.

Recipient timer-arm acknowledgements carry only a canonical reference or a
resource refusal. The original caller retains its no-timer default reference;
request retirement completes that default rather than stranding its trap.
Dropping the caller wait cannot retract an arm already accepted by the
recipient owner. The channel retains no resident word, heap or task.

Recipient timer pause controls carry one exact old-wheel request and a
move-only pause answer. The resources-to-timer edge is a same-layer DAG:
the timer crate owns the detached receipt and does not depend on resources.
The scheduler applies the request only on its stamped wheel home; the
recipient fold retains the answer until original suspension completion.
A closed answer channel is not proof that the original wheel has retired.

`core_resource` bridges typed `CoreResource<T>`, `NifResource` registry
queries, owner-down callbacks, and `CaughtDispatch` panic containment directly
onto `dreamvm-core-heap`'s generational `ColdResourceTable` and two-word
`HDR_COLD_HANDLE` boxed slots. Active Rust
`KeepGuard` leases defer finalizer execution past GC retirement until the last
Rust handle drops, and queued destructors and owner-down callbacks drain
outside table locks under `catch_unwind`.
