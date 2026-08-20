# dreamvm-sched

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-sched` is the runtime composition point between DREAM's
process model and its optional BEAM engine. It owns runnable work, drives
processes for bounded slots, folds asynchronous effects back into the owning
process table, and coordinates sibling scheduler threads.

The crate has two build shapes:

- The default `beam` feature provides the full BEAM scheduler, interpreter
  integration, code loading, ports, distribution, observability, and OTP
  runtime services.
- The additive `native-processes` feature provides `ProcessKernel`, a smaller
  native process runtime without the interpreter, loader, code server, ETS,
  ports, distribution, or BIF crates.

The nondefault `pid-layout-tournament` and `run-transfer-tournament` features
add maintainer-only shadow kernels over synthetic resident ownership. They are
not additional runtime shapes and change no production scheduling, directory,
PID, inbox, or movement behavior. The completed owner-granted balancing packet
is retained as a historical performance report rather than compiled dead code.

Scheduler dev-dependencies consume `dreamvm-test` and
`dreamvm-test-harness` with their defaults disabled. Their standalone defaults
still select the production arena, but the term-heap matrix can compile the
focused scheduler unit tests under the mutually exclusive
`term-heap-kernel-migration` feature. The matrix asserts both sides of that
feature graph before running the tests, so a future dev-dependency cannot
silently restore `unsafe-arena` or `legacy-owning-term-abi`.

The BEAM `Scheduler` contains `ProcessKernel` as the common owner of process
tables, the first narrow `ProcessServices` handle, host ingress, native hosts,
the nonresident file-device service, timers, resource-owner capabilities, and
VM-scoped reply identity. It adds the interpreter pool and BEAM runtime
services around that kernel.

Application authors should normally enter through `dreamvm-native::Vm`. The types
in this crate are useful to runtime maintainers, tests, and custom low-level
hosts that accept the ownership obligations described here.

Accepted decisions that define this contract include:

- [ADR 0002](../decisions/0002-sans-io-where-applicable.md): async runtimes
  belong at runtime and adapter layers, not in foundation crates.
- [ADR 0014](../decisions/0014-multi-scheduler-runtime.md): one owned scheduler
  per thread, shared VM environment, and queued cross-scheduler effects.
- [ADR 0015](../decisions/0015-node-substrate-over-process-table.md): host work
  is applied by the owning scheduler rather than by sharing a process table.
- [ADR 0016](../decisions/0016-beam-observability-surface.md): observable BEAM
  message shapes are compatibility surface.
- [ADR 0029](../decisions/0029-rust-interop-architecture.md): the Rust and BEAM
  interop ownership model.
- [ADR 0031](../decisions/0031-native-selective-receive.md): native selective
  receive is process state, not a future borrowing a mailbox.
- [ADR 0033](../decisions/0033-fiber-tier-unsafe-send-and-park-arms.md): fiber
  polling and destruction stay on the fiber's home thread.
- [ADR 0034](../decisions/0034-scheduler-owned-code-load-transactions.md):
  scheduler-triggered module misses use token-bound, VM-wide load flights.
- [ADR 0041](../decisions/0041-separate-execution-words-from-term-ownership.md):
  one process-owned `RegionSetOwner` and one VM term-publication domain own term
  storage lifetime.
- [ADR 0042](../decisions/0042-native-execution-products-and-generation-bindings.md):
  the complete load transaction seals one VM generation before any later
  one-shot native binding open.
- [ADR 0043](../decisions/0043-join-pid-admission-resident-and-transfer-authority.md):
  C3 joins PID admission, stable arrival, one boxed resident, `RunLease`,
  sender-target ordering, wake, close, and consuming owner-granted transfer.

## Ownership boundaries

One `Scheduler` owns mutable state that may only be touched by its scheduler
thread:

- `Pool<LatencyPolicy>`, including the run queue and each process's `Task`.
- `ProcessTable`, the canonical lifecycle records for processes resident on
  this scheduler.
- `SchedulerIo`, including the port table and the receiving halves of
  distribution, host-operation, substrate-query, child-spawn, and
  cross-scheduler channels, plus the module-preparation completion channel.
- One optional nonresident file-device service. Its concrete context can
  publish an already reserved device mailbox, classify mailbox liveness, and
  consume one native message. It receives no PID, resident attachment, raw
  process-table handle, or exit callback. `ProcessTable` remains the sole
  mailbox and lifecycle owner.
- Per-scheduler caches, scratch buffers, slot counters, profiling state, and
  async-BIF caller attribution.

The boundary adds one nullable service pointer per BEAM scheduler and one
pointer check to the existing native-driver quiet guard. The box exists only on
the scheduler that installs `file_server_2`; no resident, process, mailbox, or
ordinary queue entry gains a field or per-slot operation.

`Task` contains interpreter execution state, its loaded code-generation anchor,
priority, and scheduler bookkeeping. It deliberately does not contain a second
`Process`. Mailbox, heap, links, monitors, signals, flags, and lifecycle status
live once, in `ProcessTable`.

ADR 0043 selects the replacement ownership contract. The complete boxed
resident now exists in `resident_store.rs`, but no production path reaches it:
the scheduler still owns residents through `ProcessTable`. The typed
pending-BEAM-spawn admission slice is in production: the process table publishes a `Created` process with its
detached intent already installed, and the scheduler consumes that intent to
install a task before making the child runnable. Ordinary parentless direct
admission also has a bounded production precursor. Checked arity and exact
module-entry resolution happen before admission; a private
`ReservedBeamProcess` then joins move-only pool capacity, `ReservedProcess`,
the built task, and any exact placement-override shard until one no-error tail.
The existing panicking `spawn` wrappers are temporary owned adapters over the
typed `try_spawn` methods, not the final C3 API. One scheduler-local
`ResidentStore` eventually owns one exact stable slot and boxed-body cohort
containing one `Process`, one queue-membership state, and one exhaustive
post-seat `PendingSpawn` plan, `Taskless`, lazy out-of-line `Beam` task, active
`RustHost`, or active `Fiber` state. The BEAM pending plan owns the moved
`SpawnIntent`; host and fiber plans own the exact attachment plus their closed
activation, generation, and cleanup baton. A BEAM-active resident may retain
at most its exact parked Rust-host or fiber parent attachment. Exact-generation
attachment stores may retain opaque host or thread-affine fiber payloads and
pin movement without owning another process lifecycle. Generated and JIT
continuations remain inside the real BEAM task. No generic `Native` or
standalone continuation kind exists until a real owner justifies a fresh
representation, root, lifecycle, generation, and density packet. A
non-cloneable, thread-bound `RunLease` is the only mutable resident authority.

The [physical shape](../perf/runs/resident-store-run-lease-choice-2026-08-11.md)
is selected, and `resident_store.rs` implements it ahead of the switch that
opens it to production. This layer owns one
`HashMap<ResidentKey, SlotId>` plus a stable slot-id arena whose slots contain
one `Option<Box<ResidentBody>>`, slot generation, intrusive queue links, and
the exhaustive parked, queued, leased, closing, vacant, or `RecoveryPending`
membership. `ResidentKey(u64)` is this layer's private packed `(id, serial)`
coordinate.
The store derives it only after its one `VmIdentityDomain` accepts the pid; it
is neither the public cached `dreamvm-process::LocalPidKey` nor resident,
lifecycle, flight, or numeric export authority. Directory, route, resident,
slot, lease, and attachment generations remain independent typed checks.
Dequeue and relink use slot ids; PID-targeted work uses the single identity
index. The arena, resident body, membership, execution union, `RunLease`, and
`ResidentQuiescence` all belong here at layer 7 because only this crate may
compose layer-6 `Process` with tasks, run lanes, hosts, and fibers.

`RunLease<'store>` owns the extracted box and exclusively borrows the whole
resident store rather than one arena or map entry. Normal dispositions
prevalidate while the body remains armed and end in an infallible consuming
tail. Armed `Drop` restores the exact slot as `RecoveryPending` without queue
publication. The owner must restore or close that state before another lease.
One resident close is a two-phase `CloseTransaction`: the lease claims
`Closing`, the body's fields are destroyed under per-field containment, the
directory publishes `Dead`, and the `+P` seat is released exactly once. Peer
withdrawal is same-owner *mutable* body access under the current lease with
exact queue restore. Reading a peer needs no withdrawal at all: the lease holds
only its own body out of the arena, so every other resident is reachable
through the shared store borrow, and a read therefore cannot disturb queue
membership. Neither surface is movement; residency is fixed.

The private composite terminal preparation validates one exact join across the
resident, startup cleanup, and host or fiber attachment before a close can
begin. Its separate host selector marks the process `Exiting` before the one
exit callback, retains an immediate payload or callback panic, and turns a
deferred result into a nondrivable exact tombstone without repeating the
callback at completion. The finalizer does not mint directory authority. It
consumes only the `ResidentRetirement` returned by the common owner walk, then
establishes `Exited` before detaching an external payload. External payload,
selected startup runtime, and resident-body destruction are each contained;
`Dead`, `+P` release, and startup-ticket completion still happen before the
chronologically first panic is returned for late resume. This machinery has no
production caller until the field cut replaces the table-backed terminal path.

The scheduler's resident callback context is the store-backed half of
`dreamvm-process`'s `ResidentOwner` seam, so the exit and halt walks run under
it as the same body `ProcessTable` runs. Writing one resident derives its
run-lane membership from the status the write leaves behind, because under the
store the run lanes *are* the scheduling state and the walks flip a peer to
runnable inside an opaque visitor: not-runnable to runnable takes queued
membership, runnable to not-runnable leaves every lane, and an unchanged
status republishes exactly the prior membership. The leased resident holds no
lane membership while it is out of the arena, so its flip becomes the lease
disposition its own slice applies.

The common walk does not retire storage through that borrowed context. It
returns a move-only `ResidentRetirement` containing the exact PID and directory
claim. A run-slice caller then recovers its actual `RunLease` from the context
by value and consumes `begin_close_with_claim(self, claim).finish()`. A
boundary removal recovers the unleased store and leases the named resident for
the same consuming close. The consuming close transitions the resident process
to `Exited` before destroying any `ResidentBody` field, matching the table
cleanup order. Every close consumes the lease value. Most removals reach the
store with no resident of their own (a cascade, a kill, or a shutdown sweep),
so the boundary shape remains the common one.

Scheduler code reaches a resident through a scoped visit rather than a
returned `&mut Process`, because that is the shape both owners can serve: a
store-backed owner leases the resident out of its arena for the visit and no
borrowed resident state may outlive the call. A semantic operation reaches the
same residents through the owner's one `ResidentOps` binding, which is why a
scheduler-boundary caller binds rather than naming storage. A SHARED read is
the exception: it needs no lease, and the binding takes a mutable borrow, so a
question asked from a `&self` context (the drive loops' trap-readiness check,
the link path's observed-liveness check) is an owner read instead. Forcing a
mutable binding for a read would make callers take a borrow they do not need,
and the store's unleased arm reaches every resident through a shared borrow
anyway. A write that changes scheduling
state names a separate entry, so the store can derive the resident's new
run-lane membership from the status transition instead of republishing stale
membership around a flip. That entry is what a pending-spawn activation uses:
its seat both writes the child's status and publishes its queue membership, so
the two belong to one visit. The only shape left that cannot become a scoped
visit is the semantic operations that reach the resident half through
`ResidentOps`.

A task seat looked like a second such shape and is not. The seat token borrows
the process only to write its status, snapshot the status to restore, assert it
at publication, and restore it if the tail unwinds; it does not outlive the
publication tail, which is a handful of statements. What the tail also needs is
disjoint from the resident owner: the task admission borrows the pool, and both
the directory-activation and placement capabilities borrow handles returned BY
VALUE rather than borrowing the owner. So the whole tail moves inside the visit
and the seat's borrow is the visit's own.

The two nonresident boundaries, the file-device bridge and the NIF resource
callback environment, name an owner rather than a table. Each genuinely needs
both halves (spawn defaults, VM identity, the atom table, registered names and
the export lookup are resident-independent state, while seating a mailbox,
observing liveness and delivering a message are resident work), so each carries
the pair as one value: its owner's `ResidentOps` binding, made once by the
driving kernel with no current resident, because neither boundary drives a
slice. Seating a runtime mailbox is the owner's own transaction rather than the
caller's, since the process record is built from state the caller cannot reach:
the table installs a reserved process directly, and the store joins the armed
private reservation to a runtime candidate and publishes the pid only once the
slot is installed. A resource destructor's send is likewise the owner's, and it
is deliberately distinct from a process-bound NIF send: OTP runs destructors in
a no-process environment, so there is no caller-liveness question and no sender
trace, while target admission is unchanged.

Reading resident-independent state names the state half rather than the
resident owner it is reached through, because `ProcessTable` and `ProcessState`
share about a hundred method names and inherent resolution silently picks the
table's. Most of those pairs are the same body reaching the same field, since
the table shares no field name with the state and every `self.<field>` in its
copies is already an autoderef. Three are not, and the differing arity is the
tell in each: child name registration asks its residents whether the child is
alive before writing the registry, because OTP answers `notalive` for a process
the live set still lists; and both private reservers grow the resident map and
the pending-work-limited set before `+P` admission, derive the physical resident
home from the owner's own routing, and bind the reservation to that owner's
unforgeable seat authority. A store-backed owner owes all four of those, and
none of them is a rename.

Those three have kernel-level forms, so no production call site chooses between
the halves and the cut has one body per operation to redirect. Child name
registration is already owner-agnostic: it asks its residents for the
observed-alive answer and hands it to the state half. The two reservers still
forward, and a store-backed owner discharges their three obligations
differently: its slot and limited-set capacity is retained by the seat
preparation after admission rather than before, which is equivalent only
because the admission lives in a move-only reservation whose drop releases it;
its home is the store's own; and refusing a reservation that still carries a
table seat is the store's counterpart of the seat authority.

The scheduler-owned operations that are neither a resident visit nor a state
read fall into four groups. Each has an owner entry whose documentation names
what the store owes it, so the cut redirects one body per operation rather than
deciding per call site. Publication of pending work (traps, spawn intents,
parked introspection) is already the store's `PendingResidentKind`, and both
owners now answer it through the same seam: publishing, parking a resident on a
trap, and draining each candidate class are resident-owner operations, so the
two implementations are compared rather than merely written. The publication key
changes from an exact pid to a generation-checked resident address, so a retired
slot can no longer be handed back at all while a resident that left the work
between publication and drain still can: the drains keep their own validation
either way. Publication order is preserved on both owners, which is what makes
the drained candidate lists comparable at all. The two publishers that also
mutate are a scheduling write plus a publication rather than one call, and the
introspection refusal has to stay inside the visit, because refusing an
`Exiting` target is the acceptance guarantee that closes the exit-after-drain
race. Reserving a publication for the resident whose slice is running has to use
the LEASE's own authority rather than the store's seated-slot revalidation: the
leased body is withdrawn from the arena, so re-deriving its address from the
slot reports it absent, and a publication that silently answers "no such
resident" leaves a trap-parked resident that is never polled again. The whole timer group is now written once on the owner seam and both owners run
it, which needed only a narrow addition to the state half: one payload-free
resident deadline. Three of the four fired kinds deliver no message at all and
act on the resident directly, which is exactly why they are owner work rather
than a state call, and each carries a stale-ref guard because the wheel keeps
lazy tombstones. The arming order is load-bearing and preserved: the wheel is
armed before the minted ref is retained, so a resident that vanished in between
leaves a tombstone rather than a retained ref for a timer that was never armed.
The one restructuring the visitor forced is the fiber-wake republication, which
now leaves the visit rather than sitting inside it; it touches only the
publication index and never the resident, so hoisting it changes the borrow and
nothing else. Clearing a fiber wake, taking a fired receive timer's resume IP,
and taking a spawn intent turn out not to be scheduler-owned at all: all three
are plain resident writes and are already expressed as visits.
Pending-work limits are mostly present as `limited_residents`, and the store now
carries the membership-emptiness predicate they needed, kept separate from the
pid listing because the scheduler asks it once per drive pass and the obvious
substitute would allocate a vector on a path both owners keep allocation-free.
Resolving one effective limit still has to read the cached defaults and answer
from them before reaching any resident. Resident enumeration splits deliberately
in two, an owned pid vector for a caller that keeps identities past the walk and
an allocation-free scan for a per-iteration question. Wake nomination and the
fiber-apply cancel queue are complete: the store now also returns a drained wake
buffer, which previously existed only inside its own drain and not as an
operation the run loop could call. That run-loop drain stays where it is,
because the store's same-named drain queues any parked nominee without the
eligibility translation the pool applies.

Delivery and distribution are a fifth group, and none of them splits into
halves. Each needs the state half's directory, routing, alias or name registry
AND the target resident's mailbox in one operation, so none becomes a
`ProcessState` call after the cut and none becomes a pure resident visit; they
stay owner methods whose bodies reach residents through a visit instead of a
local pid map. Two of them are deliberately not folded into the semantic
surface's similarly named operation: a protocol DOWN for a monitor that
resolved while it was being established nominates a wake and consumes no custom
tag, where `ResidentOps::deliver_immediate_process_down` does the opposite.

Within that group two shapes are distinguished, and the distinction is what
bounds how much can go wrong. An operation whose whole body is expressible on
the seam is written ONCE and both owners run it, so they cannot answer
differently: the immediate protocol DOWN, both halves of the busy distribution
port back-pressure, and both inbound distributed-spawn appliers are in that
class, and the standalone table's inherent methods now forward to the shared
body rather than keeping a copy. The port back-pressure needed only a narrow
addition to the state half, the reverse park index, because the sender's own
hold set and its suspended status are resident state that the owner writes
through a visit. An operation that bottoms out in each owner's own delivery
machinery keeps two implementations compared by the backend differential: the
off-VM send, the staged token send, both inbound-distribution deliveries, and
the registered-name monitor.

The inbound spawn request needed the one store primitive this group did not
already have. Its requester is on a PEER node, so the child has no local parent
and no slice to be admitted in, and the parent-slice admission requires the
parent's own lease and is right to refuse without it: a local spawn genuinely
does run in the spawning process's slice. So boundary admission is a separate
operation with its own name rather than a parentless arm of that one, and the
check the parent-slice admission makes stays real for the case it was written
for. The child is seated pending its spawn intent and PARKED, which is the only
membership a pending-spawn seat accepts at all, and the caller owes it the wake
nomination the standalone table's own boundary spawn makes. Retaining a custom
DOWN tag likewise needed an observer-naming form, for the same reason taking one
did: tags live in the observing resident's body and a boundary drain installing
one holds no lease.

What still names the storage outside the kernel is the run slice's own current
resident. Under the store the current resident is the LEASE rather than a
lookup: its body is withdrawn from the arena for the duration of the slice, so
a keyed store visit would not find it. It converts with the run-slice lease,
not with a mechanical pass.

The composition tests name the owner too, for the same reason and with more
consequence than it first appears. A test that reaches storage directly is
pinned to the storage, so it neither follows the owner when the backend changes
nor proves anything about the owner the production path uses. Reading and
writing residents through the same entries production uses makes the test tier
carry over with the owner instead of being rewritten beside it. Three entries
exist only for that tier (bare resident admission with and without the `+P`
limit, and the resident count), because production admission always reserves,
places and seats in one transaction and has no use for a resident on its own.
Two more observe what the scheduler's own readers consume: a wake nomination
and the self-directed system-task one-shot both have to be readable without
being taken, or the assertion changes what the drain under test then sees.

A pending-spawn seat's publication does change once the run lanes are the
membership: today it enqueues through the pool, and under the store the lane
insert is the visit's disposition instead, named once rather than performed
beside the visit. That orders the lane insert strictly after the directory
activation the seat already waits for, where today the two are only ordered by
adjacent statements.

The slice's own binding needs a shape the boundary binding does not. A boundary
consumer takes its `ResidentOps` for the duration of one scoped call and lets it
go; a slice cannot, because the interpreter's per-slot context holds its
`ResidentOps` BY VALUE in a struct literal alongside dozens of other fields. So
the callback backend has to live on the slot's own stack and outlive the facade
built from it, which is a value-shaped binding rather than a scoped one. The
alternative, making that field a borrow, ripples through every BIF. The
value-shaped binding exists and the differential's leased arm uses it, so the
shape is proven before anything depends on it.

The production switch still must prove VM, PID, directory, route, lifecycle,
resident, slot, and lease generations, attachment recovery, and final-thread
terminalization. The arena grows by checked geometric growth and recycles
vacant slots through a free list, bounded by the `+P` limit the PID directory
already enforces. Reservation and shrink policy remain an integrated density
gate because measured growth left spare geometric capacity.

The [ArrivalIngress physical choice](../perf/runs/arrival-ingress-choice-2026-08-11.md)
also selects a route mutex plus one lazy ingress-state mutex. The latter owns
admission, staged work, accepted and observed frontiers, wake state, admitted
NIF reservations, and begun owner batches. Move-only wake claims and notices
are coalescible prompts, and a queued-count atomic is only an optimistic hint.
The packed-atomic challenger is rejected below the two-percent threshold with
no requested-byte density benefit. No scheduler consumes this design yet.
Production still must join it to the resident store, real mailbox folding and
OTP signal effects, owner-batch panic recovery, the directory's weak-tombstone
lifecycle, movement, park, close, transfer, and nonwrapping generations. The
ordinary N=1 owner-local path retains zero shared ingress work; once external
ingress installs the cohort, this layer must reconcile it before park or owner
change.

Each future queued notice owns an exact old-cell pin plus its route and wake
stamp. Movement holds the episode. Finish installs the destination route and
rearms the same wake generation under the route and ingress locks. The armed
claim then captures and posts one current-route replacement before eventual
resident and runnable publication. Stale stamps cannot target a fresh cell.

The VM first terminalizes every cell. While it retains the sole strong
transport root, it calls `NoticeTransport::shutdown()`. That call returns typed
batches for scheduler classification outside lane locks. Only then does the VM
drop the root. Terminal old-cell notices are inert and release only their own
pins; no live `Posted` notice may disappear during transport cleanup. These
laws remain production integration work.

Before that storage flip, composition extracts `ProcessServices` from the
current table, kernel, and scheduler aggregates. The first production packet is
integrated. `ProcessKernel::from_table` captures the table's canonical VM
identity and node-global name registry once and roots the resulting handle
beside the table. Each production `ProcessBifCtx` borrows that handle, while
scheduler, interpreter, native-host, and port paths use it for reference
minting, node identity, local-PID canonicalization, and registered-name reads or
removals. Named-node boot and the CLI's native-host collision checks borrow the
same rooted handle instead of resident storage. Boot-driver setup also
validates its new PID through the service-backed VM identity and resolves its
optional group leader through the shared name registry, taking `user` when it is
registered and `init` otherwise. The scheduler's
VM-identity projection is backed by the handle as well. The handle cannot
perform resident lookup, liveness, arrival admission, routing, wake, queue
membership, close, or transfer.

Interactive `.erlang` ordering is also scheduler-owned. The CLI can arm and
complete that semantic transition but cannot retain the VM's
`InitStartedGate`, inspect residents, or deliver the wake itself. Completion
marks the shared gate started before it drains subscribers, then uses one
call-scoped `ResidentOps` bind to validate each exact local resident and send
`{init, started}` with wake enabled. Dead subscribers are inert, sibling
schedulers share the transition, and a late subscriber observes `started`
without a lost-wakeup window. The table remains the sole resident backend until
the selected store cut changes this method's implementation.

Each interpreter slot also binds one non-cloneable, thread-bound `ResidentOps`
to the scheduler's current table and exact current pid/key. Process-aware BIFs
receive that semantic capability instead of `&mut ProcessTable`; they can
request effects and owned observations but cannot recover raw storage or let a
resident borrow escape. The table is still the sole storage implementation in
this packet, so the later boxed-resident switch changes the owner behind the
same operation surface rather than selecting between backends.

Runtime assembly installs `dreamvm-ets`'s trace-match-spec validator on the
primary process table and copies the same function capability into every
sibling table. This is composition across the existing layer boundary, not a
second compiler. A process-aware trace BIF can therefore validate before
publication without exposing scheduler or ETS ownership through `ResidentOps`.
The BIF derives Call, Send, or Receive from the raw trace subject in OTP order
and carries that target unchanged, then uses a typed MFA, event, or on-load
subject for publication. The compiler therefore applies OTP's target-specific
form permissions without an internal string sentinel becoming publication
authority.

Assembly also installs the trace code barrier on the primary table and copies
it to siblings: the VM's code-load epoch bump, which a successful
`trace_pattern` publication invokes. OTP schedules a code barrier for every
breakpoint mutation; DREAM's equivalent is failing the JIT's per-site epoch
guards so native code compiled before the mutation deopts and the interpreter
honors the updated registry.

At that switch, `dreamvm-process` retains concrete `ResidentOps<'scope>` and
its private operation table. This crate calls its safe, doc-hidden
higher-ranked callback constructor with stack-borrowed semantic callbacks
projected from the current `&mut RunLease`. The constructor passes
`&mut ResidentOps` only into a fresh-scope continuation, so no facade, callback,
or lease-derived reference escapes. It requires no public backend trait,
selector, unsafe erased pointer, or per-call allocation. The table-backed
population path and every production bind to it are deleted in the same direct
cut.

That context exists. Every semantic callback is derived against a
`&mut ProcessState` beside the resident half, which are disjoint fields, so
shared callbacks reach the read surface through `&Self` and mutating ones reach
the withdrawal surface through `&mut Self`. There is no interior mutability and
so no dynamic-borrow failure mode. Nothing in production constructs it yet; the
switch does.

The lease now supplies the compile-critical execution projection for that
switch. `RunLease::with_active_beam` destructures an active BEAM body into its
boxed task and a resident-semantic half for one higher-ranked scope. Consuming
`into_parts` lends those halves together, so the interpreter task stays live
while callback-backed `ResidentOps` reaches the current process, resident-local
state, and guarded peer store. A non-BEAM execution kind is a typed,
mutation-free refusal. The task is never replaced with a placeholder, and no
lease-derived borrow can escape the callback. The store-backed current
`ResidentOps` differential uses this projection directly; production still
uses the table-backed run slice until the complete field cut.

Consumers do not bind that context themselves. Each owner exposes one scoped
`with_resident_ops`, and every boundary consumer (drain, cross-scheduler
routing, introspection replies, break and crashdump rendering, shutdown
liveness, native receive semantics, the trace and profile emit points) enters
through it. The storage is therefore named once per owner rather than at each
of the forty-odd consumers, which is what makes the resident-store cutover one
body per owner instead of a rewrite of every consumer. No count guard freezes
the internal distribution of those semantic calls. The external production
boundary is closed today. At the field cut, rename both raw `Scheduler`
process-table accessors and use the resulting compiler failures as the complete
caller census rather than preserving a handwritten Rust source parser. The one
binding with a current resident is the run slice's own, which belongs to the
run loop because the run loop owns the lease; the boundary bindings live in
`ProcessKernel` and change with the field.

The kernel's own bodies enter through the same two seams. A signal, host-op, or
fiber-effect body that monitors, links, sends, demonitors, or traces now calls
`with_resident_ops`; one that publishes a delivery, a timer, or a distribution
variant calls `with_resident_owner`; and a question a `&self` body asks answers
through an owner read (`resident_pid`, `resident_is_alive`,
`resident_is_alive_observed`, `contains_resident`, `home_is_local`,
`pending_work_limited_pids`, `resident_pids`, `resident_memory_stats`) rather
than through a binding, because `with_resident_ops` takes `&mut` and a shared
question cannot bind. Four helpers took `&mut ProcessTable` because they were
written before the seam existed: the GC system-monitor emit, its monitor
delivery, the net_kernel node-event forward, and the fiber call-target park.
Each takes `&mut ProcessKernel` instead. What still names the storage inside the kernel is
the reserve pair and its publication, the resident visitors, the two host-drive
compositions, `spawn`, and the scheduler-owned accessor bodies; those are the
points the storage switch redirects, so they are deliberately not converted.

The resident half is an enum, because a scheduler reaches its residents in two
structurally different situations and both have to answer the same callbacks.
Inside a run slice one resident is leased out of the arena, so it is reached
through the lease and every other resident by withdrawal beneath it. At a slot
boundary (drain, routing, introspection, shutdown) no resident is leased,
so each is reached directly through the store; that is the shape roughly forty
production bind sites need, and it is why one enum is preferable to deriving
the callbacks a second time. Peer visitors therefore hand the current resident
to their closure as an `Option`, and a branch that reads it is one the caller
already established is current. Self-directed state (custom monitor tags and
the three one-shot self requests) lives in the current resident's body and is
produced only by a BIF running in that resident, so an unleased context
reaching one panics rather than inventing an owner.

The two owners encode a wake differently, and the difference is a design
choice rather than an artefact. The table records a wake CANDIDATE and leaves
the resident's own status alone until the pool's drain resolves eligibility;
the store decides at the delivery that owes the wake, flipping the resident
and naming queued membership in the same visit, because under the store the
run lanes are the membership. Neither the raw wake lists nor the raw status of
a resident whose wake is in flight can therefore be compared directly. What
holds on both sides is that each owner's answer is complete on its own terms,
and the differential asserts that in four directions: the store never
schedules a resident the reference did not nominate; a resident the reference
nominated is never left `Waiting` by the store, since under the store waiting
means nothing woke it; rows are otherwise identical, with the eager flip
allowed only for a resident both owners agree was woken; and a resident the
store leaves runnable is never left off every run lane with no nomination,
which is the one failure a status comparison cannot see because it makes both
owners agree.

`assert_backends_agree` runs every script through both bindings against the
same table reference, which is what makes the boundary path as covered as the
run-slice path. It also seeds a custom monitor DOWN tag on a named resident,
because the two owners store tags in different places: the table keeps one
global map keyed by ref, while the store keeps them in the observing
resident's body. An immediate DOWN for a peer observer is the case that
separates them.

The scheduler-facing `DriveRustProcess::drive` signature receives concrete
`&mut ResidentOps`. Resident authority for a host drive belongs to the kernel:
it completes drive gating, the deferred-builder barrier, and PID attribution,
then binds once and hands the scope to the attachment store for one host. The
store owns opaque payloads, their exact keys, and the insertion-order drive
policy, and names no resident storage at all. At the store switch the kernel's
closure binds from a lease instead of the table, and the host contract does not
move.

Opaque Rust hosts now have one concrete scheduler-local
`HostAttachmentStore`. The store retains the VM domain and full PID, derives a
private packed resident coordinate only after VM validation, and joins that
coordinate to independent directory and attachment generations. It owns the
closed child gate through PendingSpawn, activation, release or retry, drive,
exit, deferred completion, and teardown. Its private `Vec` preserves the
established insertion-order drive policy. The former bare `rust_hosts` vector
and Rust-host entries in the generic child-gate map are deleted; the remaining
map is fiber-only. The attachment store does not grant resident mutation, add
a selector, or make hosts movable. The resident switch places the same exact
key in `ResidentBody` and supplies `ResidentOps` from `RunLease`.

Root Rust hosts enter that store through one typed scheduler admission.
Process reservation, off-heap mailbox policy, pending-message tracking,
native initial-call identity, exit policy, and attachment capacity all complete
while the candidate is private. The scheduler then publishes the resident and
seats its prepared Active attachment before returning control. An optional root
gen_server name is registered immediately afterward. Collision captures the
exact active owner and synchronously tears down the candidate before user init,
task start, or PID escape. Failed starts use the same exact-host extraction and
full scheduler teardown, with user state dropped only after resident,
directory, limit, tracker, and attachment authority are gone. The former
separate `install_rust_host` production path is deleted; the doc-hidden
bare-table spawn adapter remains only for low-level composition and tests.

Boot-time native registration validation also obtains its one owned protected
ETS caller through a scheduler semantic operation. Host runtime no longer
binds resident storage for that cold snapshot. The current implementation
preserves table iteration order; the resident-store switch replaces only the
method body before atom and ETS observation begins.

File-device delivery and both native-only and BEAM fiber receive-any use the
same doc-hidden native-message semantic operation. Each production caller
binds the current table-backed `ResidentOps` for exactly one owned message and
token transition, then ends that borrow before deadline inspection or wake and
park mutation. No scheduler production path calls the retained bare-table
adapter; that adapter remains low-level composition until the resident-store
switch deletes the table backend.

Runtime assembly also installs the erased native-child spawner through one
doc-hidden `Scheduler` method. The common process kernel delegates that
capability into the current table's sole slot; host runtime cannot acquire the
table merely to configure it. Reinstalling replaces the prior value exactly as
before, and no per-slot lookup, allocation, or resident state is added. The
boxed-resident switch moves the backing slot without changing this layer-7
installation boundary.

The unsafe-JIT fast-resume cut still moves membership and
attachment-quiet facts into lease-owned `ProcessBifCtx` state, deletes raw
`Pool::in_queue` and native-host registry reads, and narrows any retained probe
to disjoint I/O and immutable environment facts.

The cooperative live crashdump path uses the same transition shape at a cold
scheduler-owner boundary. It binds `ResidentOps` once, takes only owned PID and
process snapshots, drops resident authority, and then resolves current
interpreter functions from the scheduler-local task pool. The explicitly named
`fill_quiescent_crashdump` convenience remains a stopped-scheduler snapshot,
not a live request path. Neither path adds resident state or steady-state work;
the later inspection cut replaces the live call-scoped implementation with
`RunLease` without letting diagnostic rendering recover raw resident storage.

The terminal boot-wedge diagnostic now follows that owned boundary too. Every
current caller holds `&mut Scheduler` after a scheduler step has returned. The
renderer binds `ResidentOps` once, captures owned PID, registered-name, status,
queue, and message facts, ends resident authority, and only then reads the task
pool for current functions and callers. Its broad `ResidentInfoSnapshot` clone
is accepted as bounded terminal-diagnostic work; it adds no cache, process
field, or steady-state probe. The later inspection lease replaces the
call-scoped implementation without changing the output format or recovering
raw storage.

That diagnostic reports the execution OWNER rather than only whether the task
pool holds a task. A Rust host and a native fiber never own an interpreter task,
so answering the task-pool question alone described every such process as a BEAM
process whose module had gone missing, which is a defect report for the
normal shape.
`kind` is one of `task`, `native`, `fiber`, or `placeholder`, and a process
without a task falls back to its initial call, which for a native host names the
host type. It also reports the two pending-work classes the folded mailbox count
cannot see: queued signals and messages still in the cross-scheduler staging
buffer. Both are omitted when zero, so a bare `mbox=0` states that nothing is
pending rather than that nothing was measured.

The drive loop's drain-point wedge names the waiter it gave up on. Its `Drained`
arm is a chain of "could something still wake this node?" tests, and reporting
only the process snapshot left the reader to re-derive which of those tests
expired.

A pending timer deadline is a scheduled wake, not a stall, and is not charged
against the drained-queue liveness budget; a `receive ... after infinity` leaves
no deadline and still reaches the quiescent wedge.

Two of those tests are capability latches rather than evidence of in-flight
work: host ingress (`external_ingress_active` is set once and never cleared
while a native driver stays installed) and the cross-scheduler outbox (a static
multi-scheduler capability). Both answer yes permanently on a booted node, and
both are still tested ahead of the trap, port, and timer branches, so a wedge
there is attributed to a latch that knows nothing about the real waiter and a
`receive ... after T` on a booted node is polled at the latch's interval instead
of slept to its deadline. Reordering the arm so concrete waiters come first is
the fix; a first attempt measured a large regression and new hangs in the
`dreamvm-cli` socket differentials, so the ordering is unchanged here and the
reordering is queued with that measurement.

The live break-menu process-list contribution also requires exclusive
`&mut Scheduler` ownership. It binds `ResidentOps` once, preserves the existing
two-pass PID and `ProcessSnapshot` capture, ends resident authority, and then
uses only owned facts plus the task pool to render current functions. Proc-info,
process-killer, and multipart fanout keep their field formatting and ordering.
This cold diagnostic capture adds no state or scheduler-loop work and is not a
stopped snapshot or a completed inspection `RunLease`.

The off-VM `ProcessSummary` query follows the same cold boundary in both the
BEAM scheduler and the native-only process kernel. Static home routing selects
the owner first. That owner binds `ResidentOps` once and returns
only the owned typed summary, so neither query consumer can call the raw table
summary operation. The later exact-generation inspection request can replace
this call-scoped implementation without changing the public query or adding
resident state.

The paired off-VM `IsProcessAlive` terminals now use the existing semantic
liveness operation after the same static home routing. A local
query constructs one call-scoped `ResidentOps` and performs the same single
resident-map probe as the former raw call. The BEAM path still treats a
nonlocal PID as conservatively alive, while the native-only path still rejects
it; neither branch enters resident storage. This is a table-backed owner-local
precursor, not the selected exact directory lifecycle request. Query
generation, reply ownership, and the final `ArrivalCell` observation remain
open, and no `RunLease` is minted by this read.

The bounded graceful-shutdown poll also requires exclusive `&mut Scheduler`
ownership. It preserves application-controller precedence and completes the
OTP `ac_tab` master snapshot before binding `ResidentOps` once. The bind yields
only an owned `ResidentExitWatch`, so the poll ends resident authority before
checking node-live-set membership. Local pending, active, and exiting
publications and sibling residents keep the drain open until exact removal;
stale, absent, and foreign PIDs do not. The shared-handle clone and membership
probes occur only while a runtime is shutting down and add no retained state or
steady scheduler work.

The broader service boundary still has to absorb narrow timer, resource,
distribution, host, code, and topology operations before the resident storage
flip. Whole-table access remains current only for operations that still require
resident or lifecycle authority and cannot survive as an alternate lease mint.

The host child boundary also no longer grants whole-scheduler authority. A
queued request is accepted exactly once and validates any requester PID and
directory generation before PID reservation or builder execution. The builder
receives one `ChildAdmission` and an inert body-side runtime receiver, never
`ProcessServices`, a process table, a scheduler, a raw sender, or a usable
runtime capability. Seating installs the exact execution owner as
`PendingSpawn`, commits any declared registered name, then installs the owner
behind a closed drive gate and returns only an inert seat token. Atom or name
admission failure, later builder failure, runtime installation loss, and
cancellation all remove the exact name and return the same process slot.

After a successful builder return, one sealed runtime slot owns the sole close
baton. Runtime wiring installs while the generation remains `PendingSpawn`.
Owner activation publishes `Active` and returns an armed claim; consuming that
claim opens the exact gate and supplies one lossless wake. A dropped receipt,
installer, receiver, activation claim, ready claim, or native trap converges on
the same close terminal. Initialization failure retains its exact reason, and
ready success can win only the same central first-terminal state.

Receiver loss is sticky even when it precedes cleanup binding. The slot records
that loss, refuses later runtime installation or activation, and consumes the
cleanup baton as soon as the accepting owner binds it. This cancellation
terminal queues prompt exact cleanup; the following owner drain completes
resident, name, and `+P` retirement. After ready disarms startup cleanup, loss
of an untaken body receiver instead clears the sealed runtime and submits the
ordinary generation-bound body-loss terminal. It never rearms startup cleanup
or retains a runtime-to-slot cycle.

Short-lived scheduler-owned fibers use one additional cold startup park after
their body selects an initialization terminal. This is a distinct,
payload-free fiber desire, not a zero-duration timer or a steady-state poll.
Ready enqueues one exact PID-generation wake; a duplicate or stale wake is
inert. Closing drops the suspended coroutine, whose single terminal resume
returns without issuing another fiber verb. Ordinary mailbox, timer, and
effect parks retain their existing resolution paths.

A requested parent link carries issuance-time exact authority. With multiple
schedulers it retains one generation-pinned route; with one scheduler it uses
an exact local PID key and generation because routes are disabled. Admission
revalidates before reservation and the ready terminal revalidates again while
staging the link. Link commit precedes an observable successful result. A
buffered ready claim remains armed until its receiver consumes it.

Child runtime effects retain the subject PID and directory generation through
the owner queue and are rejected before lowering if that generation is stale.
The typed transaction is the sole host child path for native services, process
homes, fibers, and Rust supervisors. The boxed resident, joined queue
membership, and `RunLease` cutovers remain later C3 work.

Aggregate counters for pending admission, activation, claim delivery and
consumption, pending duration, gated drive skips, and exact close are not yet
implemented. They belong with the boxed-resident and `RunLease` cutover so the
cold transaction can be measured without adding a steady-state resident probe.

The substrate-query boundary is exhaustive. `RustlerNifSend` and
`KillProcess` are exact ordered effects; `IsProcessAlive` and
`CanonicalLocalPid` are lifecycle or identity reads; `Whereis`, `Registered`,
and `Nodes` are VM-service reads; `ProcessSummary` and
`LargestProcessMemoryPart` require exact-generation resident inspection; and
`BreakInfo`, `ProcessKillerList`, `ProcessListPart`, `SystemInfoPart`,
`BreakInfoPart`, `Memory`, and `MemoryPart` are declared fanout snapshots. Each
accepted query has one generation-bound reply terminal across target death,
cancellation, scheduler close, teardown, and any later resident movement. Raw
`SubstrateQuery::process_target`, home routing, and duplicate BEAM and native
table-apply authority do not survive C3.

A task may be installed already parked when its initial MFA is a native BIF
that returns an async trap. Trap futures, yielding native continuations, and
native mailbox awaits remain process-owned and resume through the same slot
boundaries as those outcomes reached from bytecode.
Mailbox-await state stays scheduler-local through its runnable initial scan
because its optional deadline is owned by the current scheduler's timer wheel.

Sibling schedulers share one `Arc<Environment>`. The environment contains
per-VM state such as atoms, immutable BIF dispatch tables, module and code
state, ETS, persistent terms, native imports, resource and socket registries,
runtime metrics, init settings, scheduler counts, the halt latch, and the
migration override directory. Mutable members provide their own
synchronization.

Exact generated composition may also install one move-only opaque
`NativeCodeServiceOwner` in that environment. It is the sole native-text
lifetime field and retains the finalized `VmNativeTextPlan`; the environment
does not keep a parallel plan or backend handle. Scheduler siblings therefore
share one service owner, while equal plans in separate VMs construct separate
owners. The environment exposes only cloned immutable plan facts for internal
diagnostics. No scheduler dispatch, compilation, loading, lookup, or native
entry can reach the concrete store. Generic or inexact composition installs no
owner and remains interpreter-only at this boundary.

When that owner is present, `Environment` consumes its one-shot construction
grant before storing the owner and gives the resulting opaque witness to its
sole `CodeServer`. No-store construction still creates an interpreter-only
code server. The grant is move-only and creates no second service handle,
semantic VM identity, lookup path, or equality surface.

The current C1 proof precursor adds one `TermDomainState` to this same
`Environment`. It owns open, closing, and terminal state, nonwrapping
generation coordination, and terminal-state coordination. Every scheduler
holds one non-cloneable term-domain lease. The selected 5b contract retains
the state and leases without a publication guard or guard accounting; the
historical Slice-4 guard is deleted.
`TermDomainState` never owns, discovers, or projects process RegionSets. Each
`RegionSetOwner` remains inside the scheduler-owned resident's `ProcessHeap`.

Under `term-heap-kernel-migration`, this scheduler join is current. Primary
construction first creates one identity runtime owner, consumes its one-shot
term-domain claim, moves the unique owner into `Environment`, and keeps the
atomically returned lease. Each successfully constructed sibling asks that
owner for one fresh non-cloneable lease. `Scheduler::begin_vm_shutdown` is the
single environment-backed admission seal used by VM-global halt, node
termination, host-runtime shutdown, and CLI signal shutdown. It first takes
and consumes the opaque native-code owner through an `Open`, `Closing`, and
`Closed` coordinator. The owner seals admission, terminalizes pending
outcomes, disconnects and joins its bounded worker, and drops owned text.
Concurrent shutdown callers wait on a condition variable until that close
completes; none can begin term-domain close merely because the owner has moved
out. Backend unwind publishes close completion and wakes waiters before it
resumes, while the destructor contains that unwind and still preserves close
order. Poisoned coordinator guards recover the state instead of skipping it.
Repeated shutdown calls observe the completed state, and owner drop is a
fail-safe for construction or teardown paths that never reach explicit
shutdown. A worker-local
`begin_shutdown_drain` only drains that scheduler and cannot seal the shared
domain. The term lease is the scheduler's penultimate field, immediately
before identity runtime ownership, so scheduler-local state retires first and
the final lease terminalizes the term domain before final identity ownership
retires. A retained `Arc<Environment>` owns no scheduler lease.

At multi-scheduler wiring, the scheduler set constructs `InboxDirectory` from
the primary process table's already-shared `LiveSet` handle. Both facades then
use one sixteen-shard publication backing. Existing helper processes receive
routes before the completed scheduler set is exposed to traffic; later fresh
spawns publish liveness and route together. A one-scheduler set does not
construct the directory facade, so route maps remain disabled only in this
joined backing. The set also wires a typed exact-route wake lane beside the raw
scheduler-control lane. The separate sixteen-shard migration override
directory remains a temporary static-placement compatibility bridge. Scheduler
assembly and fresh admission write only non-base physical homes, and exit
removes the matching entry.

Primary and sibling construction injects one term-owned `VmIdentityDomain`
into every process table, port table, reply scope, live-node view, eval handle,
and host-facing VM scope. This lets a retained Rustler `LocalPid` address any
scheduler shard in the same VM while independent VMs remain distinct even when
their visible pid bits collide. Siblings receive the domain before spawning
their helper process; no table allocates a private token and replaces it after
construction. Distribution activation publishes one complete node/creation
snapshot through that shared domain, so handles retained from every scheduler
observe the same incarnation without per-scheduler mutation. The handle
retains identity state, not a scheduler or registry. A separate shared
runtime-owner token follows scheduler-set lifetime: dropping one sibling does
not freeze either domain. That runtime-owner group claims its single term
domain once. VM close nonblockingly transitions the term domain to closing and
seals new owner, scope, and descriptor-slot admission. Each scheduler drains
and drops its scheduler-owned `ProcessHeap` values, their `RegionSetOwner`
values, and every other scheduler-local term store before releasing the lease.
If 5c selects a publication guard, it borrows the same lease and must drain
before release. Releasing the final term lease closes and terminalizes
`TermDomainState` exactly once. Only afterward does the runtime owner
terminalize the identity domain. Retained projections can still read that
final complete identity, but no later term publication or distribution
transition can mutate either terminal domain.

Environment construction takes the immutable cost overlay retained by the
stateless BIF table and uses that same value to build the process and
environment poles. Each table stores resolved executable models before the
shared environment is published; scheduler slots never consult overlay rows.

The global lock order is:

```text
ets_registry -> code_server -> code_path -> modules
```

The opaque native-code close coordinator is not part of scheduler dispatch and
is never nested with that order. It releases its mutex while the consuming
owner close and worker join run; concurrent shutdown callers wait on its
condition variable without holding another environment lock.

Do not hold one of these locks while calling back into code that may acquire an
earlier lock. In particular, slot code takes short-lived snapshots of module
and init state rather than retaining guards through interpretation.

None of these locks, nor the autoload registry, code-operation queue, init
arguments, or the scheduler's own pending-apply map, panics on poison. Their
critical sections are plain container work, so a poisoned guard is recovered
with `PoisonError::into_inner` per the "Mutex poisoning" section of
`resilience.md`. Every one of them is acquired by every scheduler, so
resolving one with `unwrap` would re-raise a contained BIF or native-process
panic on whichever scheduler thread arrived next, outside any `catch_unwind`,
and turn one process-level `rust_panic` into a permanent VM-wide failure.

Module-miss loading has a separate VM-wide flight mutex. It is never nested
with the locks above and is released before code-path I/O, parsing, lowering,
hook execution, waiting, or publication. A missing module has one active flight
across all scheduler siblings. File/archive I/O, parsing, and lowering run on a
blocking worker and return through a typed slot-boundary completion. Callers
park while that preparation and any ordinary scheduled `on_load` process run.
Exact `ok` commits; every other terminal result aborts. Publication retains the
code-server lock through dispatch registration under `code_server -> modules`.
Preparation drops the full decoded module after lowering and carries only the
lowered executable plus `LoadedModuleInfo` into publication.
See ADR 0034 for the loader entry points that still use the transitional
immediate path and its explicit pending-authority conflict.

The selected native lifetime handoff begins at the implemented code-server
seal transaction. Every autoload, ensure-many, atomic, and finish-loading path
prevalidates and reserves the complete generation batch before the first
interpreter commit. It retains one non-cloneable receipt through NIF
bookkeeping, dispatch registration, module-generation increment, and
code-cache epoch bump, then consumes it while still holding the code-server
lock. Successful completion stores one unissued seal in each exact
code-server generation. Failed `on_load`, abort, direct registration, raw
lookup, stale completion, abandonment, and batch failure create no seal.

The scheduler receives no generation capability back and cannot query or take
one by module name. A later native publisher must request a non-cloneable,
one-shot binding open for one sealed callable current or old generation;
final consumption must revalidate generation and lifecycle. Raw source or
artifact digests never substitute for that authority. This service directory,
binding open, and generated consumer remain unimplemented and blocked on C5
product and literal/material-owner schemas.

Explicit filesystem-backed `code:*` calls use a second VM-wide coordination
lane with the same ownership rule. The interpreter submits a normalized
request and traps the caller. A blocking worker performs reads, directory
scans, parsing, and lowering; the owning scheduler applies staging, batch
publication, sequential `on_load`, and cancellation. Only one explicit
operation finalizes at a time across siblings. The queued request stays with
its submitting scheduler, and an internal `on_load` runner stays on that owner
while its transaction state is scheduler-local. Worker replies use detached
terms, and their measured record/file work is charged to the caller when its
trap resumes. Candidate-generation exhaustion returns BEAM `system_limit`;
atomic load and `finish_loading` abort every staged prefix before answering.

Release-registry checks share this lane because parsing `releases/RELEASES` is
also blocking filesystem work. The worker returns a tagged decision plus the
normalized original version argument; the interpreter retries the call and
either rejects a cross-ERTS target or continues into OTP release handling.

Off-scheduler tasks never borrow a `ProcessTable`. They send typed effects or
queries to its owner. The scheduler applies those effects under its own
`&mut`, which keeps lifecycle state single-owned and makes cross-thread ordering
explicit.

Admitted dirty Rustler workers follow that rule for process reads and the
single supported process effect. Their
call-scoped capability carries the caller pid and opaque VM domain directly,
then submits VM-domain pid, liveness, and registered-name queries through the
primary scheduler's authoritative query lane. Pid-scoped liveness follows the
residency router to a sibling owner; name and canonical-local reads remain
node-scoped. Every successful submission wakes the primary, forwarding wakes a
resident sibling, and closing either the scheduler route or one-shot reply
releases the waiting worker during shutdown. A structurally separate effect
capability detaches one encoded message and submits a typed NIF-send request
routed by caller home. The owning scheduler applies the same
prepare/trace/commit executor as a normal Rustler call, including caller and
target exit admission, sibling reservation, trace-before-payload ordering,
undefined message token, and target wakeup. A closed enqueue or reply releases
the waiting worker loudly; no general process effect or table access crosses
to the worker.

Process removal follows the same boundary. Runtime adapters call the hidden
`Scheduler::terminate_process` seam; they do not remove entries through
`process_table_mut`. The BEAM scheduler closes owned ports, ETS tables, native
routes, and resources, applies application policy and tracing, revokes resource
owners, and only then removes the process. The native-only kernel performs the
matching subset it owns. Native host panics arrive as `DriveOutcome` values so
the host cannot bypass that policy by removing itself while being driven.
An orderly hosted-service exit is two-phase: the scheduler marks the process
`Exiting`, the off-thread driver runs `terminate`, and a completion operation on
the same FIFO lane as callback effects performs removal and publishes links and
monitors. Kill and contained-panic paths remain immediate.

## Composition

The BEAM runtime is composed from three ownership layers:

- `Environment` is shared by all schedulers in one VM.
- Each `Scheduler` owns one process table, run queue, I/O surface, and scheduler
  identity.
- Each live BEAM process has one lifecycle `Process` in the table and one
  execution `Task` in the pool.

`SchedulerSet` builds `N` sibling schedulers over the same environment, with
an optional initial online count `M` for `+S N:M`, and
wires their inbox senders, wake notifies, opaque run-queue observers, and home
resolver. `SchedulerId` is one-based, matching OTP's scheduler numbering.
`erlang:system_info(schedulers)` and `schedulers_online` read the real per-VM
counts. Production residency is local-only until the joined owner-granted
transfer exists. An offline sibling therefore retains and services its local
residents, ingress, timers, finalizers, and control work rather than evacuating
split records.

The same shared environment owns dirty-CPU scheduler compatibility counts.
DREAM initializes their total/online pair from the configured normal
scheduler pair, isolates them between VMs, and shares mutations across sibling
schedulers. These cells provide OTP `system_info` / `system_flag` behavior;
they do not represent or control a separate dirty worker pool.

Sibling process tables also share one process-admission counter and limit.
Spawning on any worker consumes the VM's `+P` budget. Later resident movement
must retain that exact admission rather than release or duplicate a slot.
`erlang:system_info(process_limit)` therefore reports the same configured
ceiling from every worker.

Sibling schedulers also share one atom table and its checked `AtomLimit`.
Loading or interning on any worker consumes the same VM allowance, and
`erlang:system_info(atom_limit)` reports that ceiling from every worker.
Separate scheduler sets receive separate tables; their packed atom identities
still use the process-wide canonical registry described by ADR 0004.

Sibling schedulers attach to one `NativeResourceDomain` owned by the shared
code server. The domain queues Rustler custom destructors and non-trivial
ordinary `Drop` work; each scheduler drains a bounded auxiliary batch. Pending
finalizers block inline fast resume and drained/park decisions, and enqueue
wakes one attached scheduler.

Sibling process tables share the configured distributed-spawn cleanup
registry too. A requester may exit before its peer replies. The primary
distribution driver drains its quarantine notifications and tears down the
responsible connection before continuing the peer cycle. The shared fence
tracks node-down acknowledgement by scheduler home; the first shard cannot
admit a new peer incarnation while siblings still own old request state. A
requester's pending reply ownership remains on its admission scheduler until
the reply or exact exit cleanup terminalizes it.

The native-only `ProcessKernel` owns a single `ProcessTable`, native hosts,
fibers, timers, resource-owner cleanup, and host/query ingress. `run_one`
performs a bounded pass and returns `Progress` or `Drained`. It does not pretend
to provide BEAM code, distribution, ports, or OTP services.

Its construction boundary accepts the checked process ceiling and compact
pending-work defaults together with the atom table. The current table backend
is born with both policies before the kernel can enter `SchedulerRuntime` or
publish a `Node`; host runtime neither borrows raw storage nor performs a later
setter call. `ProcessKernel` exposes no shared or mutable process-table borrow;
native composition uses its typed scheduler operations and application-facing
`Node` surface. Default construction uses OTP's process ceiling and unbounded
pending work through the same path. The boundary adds no field or scheduler
loop work and survives when `ResidentStore` replaces the table backend.

The BEAM scheduler receives the same process and pending-work policies plus the
checked distributed-spawn cleanup budget as one construction value. It creates
the initial PID directory, shared pending defaults, and empty cleanup registry
before publishing its runtime helper. The host runtime cannot reach the table
to configure these owners after construction. Default low-level constructors
use the existing process, unbounded-work, and cleanup defaults through the same
path, with no retained configuration copy or scheduler-loop branch.

The process kernel, its off-VM eval handles, and every sibling scheduler share
one `VmIdentityDomain`. It starts non-distributed. The distribution owner
atomically publishes the complete node-and-creation snapshot, so existing and
future internal identities observe the same VM lifecycle without being
rewritten. Runtime routing uses provenance-bearing wrappers and domain-local
keys; canonical Erlang identities are projected only at wire, public-data,
display, and observability boundaries.

## Scheduler slots and run queues

`LatencyPolicy::SLOT_BUDGET` is 4,000 reductions, matching OTP's
`CONTEXT_REDS` in `erts/emulator/beam/erl_vm.h`. A normal BEAM slot follows this
shape:

- Observe the per-VM halt latch and expire due timers.
- Drain staged wakeups created by prior exits and timer delivery.
- Fold socket and port delivery, completed traps, distribution events, host
  effects, substrate queries, child-spawn requests, Rust hosts, the
  file-device service, and cross-scheduler signals into scheduler-owned state.
- Drain wakeups again. This second drain is load-bearing: an inbound event may
  make a process runnable after the first drain, and returning `Drained` before
  enqueueing it would strand the process.
- Observe local queue state and check the runnable-to-queue invariant in debug
  builds.
- Dequeue one process, mark it `Running`, reset its interpreter budget, and
  dispatch synchronously.
- Account reductions, apply the process result, run boundary GC when needed,
  drain slot-produced wakeups and spawn intents, enforce configured resource
  caps, and perform exit cleanup.

After dequeue, the scheduler derives the resident process's packed local key
once. Scheduler entry, arena setup, reduction accounting, common result paths,
and the interpreter's `CurrentProcessSlot` reuse that identity for short table
borrows. No `Process` borrow crosses dispatch, so table growth and slot-boundary
bookkeeping remain safe.

The production loop may continue directly into another slot when the local
worker has no competing runnable work, due timer, inbound event, or
observability obligation. This is only a shortcut across a boundary that has
already proved quiet; it does not weaken the checks above.

The run queue has the four BEAM priorities. `max` and `high` are strict FIFO
lanes. `normal` and `low` share one FIFO; low-priority entries use an eight-pass
reschedule count so normal work gets roughly eight turns per low turn while a
lone low process still runs. This follows `RESCHEDULE_LOW` and
`check_requeue_process` in `erts/emulator/beam/erl_process.{h,c}`.

The lanes use `crossbeam_deque::Worker::new_fifo`. The owning scheduler alone
can remove entries. Siblings receive only an opaque combined-depth observer for
VM statistics. `Pool` maintains a separate queue-membership set so two wakes
cannot enqueue the same pid twice. A queue token without a corresponding task
is skipped defensively, but creating one is an invariant failure.

Direct admission retains exact task-map and membership-set capacity before
`+P` or PID allocation. Its private candidate seats task storage, publishes any
non-base-home override, publishes the process plus joined live/route state, and
pushes the owner-only queue token last. No `Result` branch exists after this
tail starts. Crossbeam's `Worker::push` exposes no reserve operation, so the last
push is not claimed allocation-free; it is operationally infallible under the
current allocator-abort policy. A queue layout and resident transaction with a
formally allocation-free final flip remain later C3 work.

Reduction accounting includes the boundary operation that crosses zero. The
calculation is `SLOT_BUDGET - fcalls`, without clamping a negative `fcalls`,
matching OTP's schedule-out treatment in `erl_process.c`. BIFs and ETS scans
charge explicit costs. Native host work is not reported as BEAM reductions
because arbitrary Rust work has no reduction safepoints and claiming a precise
equivalence would be false.

Rustler-compatible calls preserve that same rule. Their descriptor owns a
fixed one-reduction baseline, and a normal `consume_timeslice` call owns the
additional live-process charge; custom decode, body, and encode work is not
assigned a guessed cost. Normal Rustler work stays on the caller's scheduler.
Dirty Rustler work owns bounded worker admission through upstream-compatible
run-to-completion, even after caller exit, while its narrow process queries and
effects wait on scheduler-owned channels from the worker side. Pure BEAM and
ordinary DREAM-native dispatch do not enter these adapter paths. The full
ownership audit lives in
[`rustler-performance-isolation.md`](../perf/experiments/rustler-performance-isolation.md).

## Process states and wake invariants

The process layer defines these internal states:

- `Created`
- `Runnable`
- `Running`
- `Waiting`
- `TrapWaiting`
- `Hibernated`
- `Suspended`
- `Exiting`
- `Exited`

Every `Runnable` BEAM process must have exactly one run-queue entry and a
matching `Task`. Every running or parked BEAM process retains its task in the
pool. Exit removes both records and all stale queue membership.

The one allowed pre-task BEAM ownership state is `PendingSpawn`. The process
table already owns its detached spawn intent, but the pool has no task. Its run
status begins `Created` and remains observable before seating: a suspend can
change it to `Suspended`, and a matching pre-seat resume can change it to
`Runnable`. Wakeup classification recognizes pending execution before the
taskless-process branch, so accepted introspection and signals wait for the
spawn-intent drain. The exact predicate is a present spawn intent with status
`Created`, `Runnable`, or `Suspended`; terminal and lifecycle-only residents do
not enter it. This classification applies at table signal drains, ordinary
slot-local message wakes, slot-local signal wakes, `wake_for_signal`, and the
defensive dequeue edge. A pending `current_function` request therefore waits
for a real task and never receives the taskless `undefined` fallback.

The spawn-intent drain preserves the status it finds. `Created` and `Runnable`
install the task, publish `Runnable`, and publish the front run-queue seat in
that order. `Suspended` installs the task but publishes no run-queue seat; the
resume transition pre-flips the status to `Runnable`, and its wake obligation
finds that task and publishes the missing queue seat only after the hold
clears. Both the table-level and slot-local signal drains serve that
pre-flipped obligation. An abandoned private seat restores its exact prior
status. The direct
`ResidentStore` switch must carry the same choice through the
`ResidentExecution::PendingSpawn` activation so execution and queue membership
remain one authority instead of being re-derived in a separate pool seam.
Unresolved MFA intents and terminal badarity or badfun intents close through
the canonical exit path.

The private `Created` value inside direct `ReservedProcess` is not another
allowed public pre-task state. It has no `SpawnIntent`, cannot be looked up, and
is dropped with its exact `+P` and publication reservations if task or placement
preparation stops. Direct undefined entry is a typed pre-admission error;
BEAM-visible asynchronous `undef` remains on the SpawnIntent path.

The embedded boot driver follows that same direct-admission transaction. The
scheduler snapshots its fixed `erlang:apply/2` initial-call observation and
optional registered group leader immediately before admission, then installs
both on the private process token. That group leader is `user` when it is
registered and `init` otherwise, which is the state OTP boots into: `init`
registers itself before it reads the boot script, so everything the script
starts inherits it. The inheritance is observable, because
`application_master:init/3` records the atom `init` only when
`group_leader() == whereis(init)` holds at its start, and only that atom makes
it re-read `whereis(user)` for each io_request it relays. Without the fallback
every application master instead recorded the transient driver's pid and relayed
into a dead process once boot finished. Only afterward does the existing
no-error tail publish joined liveness and the owner-only run-queue token.
`BootExecutor` cannot borrow the process table or construct `ResidentOps` for
this setup, and ordinary direct spawn carries no
boot selector.

Ordinary arrival wakeups must use `Process::wake_eligible()`. It returns true
only for:

- `Waiting`, which is parked at a BEAM receive boundary.
- `TrapWaiting` with `trap_wants_mailbox`, used by native mailbox awaits and
  fibers that explicitly park for mailbox input.

A plain asynchronous-I/O `TrapWaiting` process is not woken by an unrelated
message or monitor signal. The arrival is still delivered, but only trap
completion may supply the BIF result and resume the instruction stream.
Observable exit signals are the exception: they interrupt or terminate parked
work through the exit path rather than leaving it stuck behind an I/O future.

An already-seated BEAM process in plain receive `Waiting` is also covered by
an explicit suspend. The first total hold projects it to `Suspended`; mailbox
traffic remains ordered and delivered, but publishes no run-queue token. A
nested resume leaves it parked until the final hold clears, when one wake
returns it to `Runnable`. `TrapWaiting` and `Hibernated` remain separate
because their continuation protocols cannot use this ordinary resume edge.

The direct `ResidentStore` switch must preserve that rule in
`LeaseResidentBackend::suspend_target`. Its first-hold match includes
`Waiting` beside `Created`, `Runnable`, and `Running`, changes the status to
`Suspended`, and returns `PeerDisposition::Parked`. Message admission under
the hold retains the payload but cannot restore queue membership. The last
resume publishes exactly one wake through the lease-owned queue authority.
This requirement adds no movement, home, migration, or steal decision.

Timed receive suspension is not covered yet. OTP pauses the process receive
timer and restores its remaining duration after the last suspend monitor is
released. DREAM's current absolute deadline continues while the process is
held, so the scheduler must not treat plain parked-receive coverage as proof
of receive-timer suspension parity.

Suspension parks execution, not signal handling. The owning scheduler's wake
drains route a signal wake for a `Suspended` task-backed resident into the
parked signal service (`service_suspended_process_signals`), whose contract
is:

- The service folds the resident's typed signals through the interpreter's
  ordinary signal fold (`service_parked_process_signals`) without entering the
  dispatch loop. Trappable exits and monitor DOWNs convert into mailbox
  messages at their arrival slots; relationship signals (link, unlink,
  monitor, demonitor, group leader) apply as usual. The same fold serves a
  trap-parked resident interrupted by a fatal exit, so what a signal means
  never depends on which kind of park its owner is in.
- An untrappable exit terminates the resident immediately through the same
  auxiliary teardown path other off-slot deaths use. No bytecode runs between
  the signal and the death.
- An accepted system task is served owner-locally: a requested GC collects
  against the saved task's complete root inventory. Full X and Y extents are
  deliberate: no bytecode resume point is consulted while parked, and
  over-retention is safe where a guessed live bound is not.
  `check_process_code` scans the saved frames. Completion replies are
  delivered to the requester and the work's reduction cost is charged to the
  parked process. Like the existing taskless off-slot collection, a parked
  serve records GC accounting but emits no `gc_minor_start`/`gc_major_start`
  trace pair; only the in-slot boundary collection emits those events.
- `accept_system_task` arms the table-global self-system-task one-shot so an
  in-slot target yields to its serve boundary. The parked serve consumes that
  one-shot itself; leaking it would force a spurious yield on the next
  resident to run.
- The service never dispatches the saved BEAM task, never scans ordinary
  mailbox messages, and publishes no run-queue token. The resident stays
  `Suspended` unless a fatal signal removed it. Secondary wakes the fold
  produces for other processes (an unlink acknowledgement) are published
  through the ordinary wake queue after the fold releases resident authority.
- A `Suspended` resident with no interpreter task keeps the pre-existing
  taskless owner-thread drain.

OTP authority: `erl_process.c` `schedule()` treats `ERTS_PSFLG_ACTIVE_SYS`
as overriding `ERTS_PSFLG_SUSPENDED`, so a suspended process is still picked
for `RUNNING_SYS`, runs `erts_proc_sig_handle_incoming` and
`execute_sys_tasks`, and schedules back out without executing Erlang code.
The resident-store reconstruction must preserve this service law unchanged:
whichever backend owns parked residents, a suspended task-backed resident's
signal stream is folded owner-locally with these exact conversion, death,
system-task, one-shot, and no-publication semantics.

Signals can arrive after a running process checks its queue but before it parks.
Every receive, hibernate, and mailbox-park schedule-out path must therefore
recheck pending signals and re-enqueue the process when needed. Removing this
tail check recreates the lost-signal wedge.

`ProcessTable::pending_wakeups` stages lifecycle changes that also require a
run-queue operation. A producer may append to that list, or it may perform a
classified local wake and hand the scheduler the process priority. It must not
change a process to `Runnable` without arranging one of those enqueue paths.

`Scheduler::run_one` exposes process-local outcomes as `Yielded`, `Exited`,
`Exception`, or `Waiting`, and VM-level outcomes as `Drained`,
`NodeTerminated`, or `HaltRequested`. `Exited` also carries the top-level return
term for Rust callers. Process-local outcomes carry the VM-domain pid rather
than a projected wire identity, so a retained result remains valid across
distribution activation. That return value is an additive host surface; pure
BEAM code does not observe it.

An MFA spawn whose target is native still enters through the interpreter. The
scheduler gives the child a one-frame `CallExt` + `Return` trampoline instead
of invoking the BIF while draining spawn intents. This keeps native precedence
over loaded `nif_error` stubs and lets traps, CPU continuations, mailbox waits,
higher-order callbacks, exceptions, reduction charging, and final return use
the same path as an ordinary BEAM call. The native-target inventory is shared
with export validation so a new dispatch table cannot silently become callable
from one entry path but not the other.

The same rule applies when a higher-order BIF invokes a potentially suspending
native external fun. Its pending apply-fun entry records a registry handle
rather than a bytecode IP, and slot entry sends that handle through the
ordinary MFA dispatcher exactly once. Dirty scheduling metadata selects this
worker handoff automatically. Every resolved static native callback is staged,
including one that returns synchronously, so future suspension-capable outcomes
cannot fall into an incompatible synchronous fallback. Normal Rustler callbacks
are process-aware and enter through their loaded BEAM wrapper's bytecode
apply-fun path.

## Multiple schedulers and fixed residency

A pid's initial placement is resolved from `pid.id() % scheduler_count`. A
per-VM static override records a resident whose actual admission home differs
from that base resolver. Delivery does not treat either projection as resident
authority. It first checks the local physical resident map. On a miss it
resolves one exact PID route, stages the payload or signal through that route's
stable producer, and posts a typed wake carrying the same directory generation,
route epoch, producer, and state observation. The raw `CrossSchedSignal` lane
remains for scheduler and PID controls which have not yet joined exact ingress.

The receiving scheduler re-resolves an exact wake before acting. A current
observation applies only to a physical resident. A superseded observation is
restamped and reposted before resident mutation. Terminal or corrupt relations
fail closed. There is no migration request, split-record payload, transit
buffer, or interval where a route names a destination whose resident has not
arrived.

Every resident remains on its admission scheduler until process close or VM
teardown. A fresh child stays with its spawning scheduler. Siblings can observe
run-queue depth for VM statistics but cannot remove another owner's token.
Reducing `schedulers_online` does not suspend an existing owner: that worker
continues to service local runnable work, ingress, timers, finalizers, and
control traffic, and a resident which runs there can still spawn a local child.
The reported online topology is therefore only partially enforced until
owner-granted transfer and its placement policy can move complete residents.

Node-wide reads still collect one contribution from each scheduler-owned table
and restore OTP's global ordering after collection. System-info and ETS views
snapshot their shared environment once; ETS waits for an acknowledgement from
every scheduler so an offline sibling cannot yield a plausible partial VM
report. Sibling port tables share one atomic port-ID sequence, keeping port
identities node-unique without sharing mutable tables.

This local-only policy is the correct core fallback selected by the C3 plan. It
deletes the old handoff that moved `Process` and `Task` through parallel
authorities rather than adapting it to `ProcessState`. Later movement must
consume one complete boxed resident through `RunLease`, exact quiescence, an
owner grant, a transfer fence, and bounded recovery. It cannot restore thief
selection or split record transport. Do not describe `+S N` as universal
linear scaling; fixed placement, workload shape, and scheduler-local resources
still matter.

### Owner-grant decision packet

The completed historical packet compares no movement, the deleted victim-token
protocol, direct owner grants, and reserved owner grants across a fixed scenario
matrix. It reports exact declared demand, owner-poll, lock, atomic, queue,
handoff, record-movement, notification, stale-grant, eligibility, and
useful-versus-harmful counters.

The selected shadow protocol uses one 128-byte aligned VM-local demand cell per
scheduler plus a local `Arc` slice handle and poll cursor. It adds no demand
state to a process. Its packed 64-bit candidate reserves four phase bits, ten
source-scheduler bits, and 50 generation bits. The source width follows the
existing 1,024-scheduler configuration maximum. The final generation enters
terminal `Exhausted` instead of wrapping.

The packet is deterministic and load-tolerant, but it is not a production
hardware-counter measurement. It counts the explicit shadow primitives and
does not guess at opaque deque internals. The complete method, recorded result,
policy selection, and production prerequisites are retained in the
[owner-granted balancing tournament](../perf/experiments/owner-granted-balancing-tournament.md).

### PID-directory and resident-layout shadow packet

The `pid-layout-tournament` feature compares the current independent maps with
three generation-stamped resident layouts over fixed same-owner send, remote
send, receive/run, migration, close, PID reuse, stale-route, and sparse
high-ID work. It reports exact declared directory, shard, resident,
generation, atomic, lock, cache-line, pointer, movement, stable-owner, queue,
wake, allocation, reclamation, and post-migration warmup operations.

The proof leader uses a VM-local lazily segmented stable ingress directory and
one scheduler-local `Box<ResidentBody { Process, Task }>`. Same-owner send and
run paths use the local entry without touching the stable directory or wake
line. Migration transfers the owning box pointer and exact route ticket rather
than carrying the 1,352-byte resident extent by value. It still charges the
first destination body, queue, and heap touches because pointer stability does
not imply warm caches or NUMA placement.

The stable leased-cell control has the lowest declared candidate payload, but
it adds shared lease and stable-owner accesses to local send and run. The
selection is therefore based on common-path and migration authority work, not
on byte minimum alone. Current-map bytes remain a strict lower bound because
map buckets are opaque. Candidate byte-budget populations exclude allocator,
`Arc`, and local-map control bytes and are not safe-capacity claims.

The shadow state covers `Vacant`, `Active`, `Moving`, `Closing`, and `Dead`,
with terminal generation exhaustion. Reuse waits for pinned lookup handles and
admission reservations carried with queued arrivals. The resources-side Loom
model proves close and reuse lifetime, stale-route rejection, moving-close
authority, and refusal to wrap directory, route, or PID serial generations.
Production still uses its current maps and wrapping PID serial generator. The
complete packet, layout arithmetic, result, and adoption prerequisites are in
the
[PID-directory and resident-layout tournament](../perf/experiments/pid-directory-resident-layout-tournament.md).
Run it with:

```console
cargo test -p dreamvm-sched --features pid-layout-tournament \
  pid_layout_tournament
cargo run -q -p dreamvm-sched --features pid-layout-tournament \
  --example pid_layout_tournament_packet
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
  --test loom_pid_directory_reclamation
```

### Owner/run-transfer lease shadow packet

The `run-transfer-tournament` feature joins the selected RA-3 reserved owner
grant to the selected RA-4 scheduler-local boxed resident. Grant-cell phase,
resident execution state, and exact box location remain independent. A plain
local owner lends a non-cloneable, scheduler-thread-bound `RunLease<'a>`; the
borrow prevents extraction or a second local lease. Minting it consumes or
withdraws the resident's one queue-membership token. Release parks, closes,
transfers, or republishes exactly one token. Same-owner delivery to an already
runnable target must perform that withdrawal before mutation or stage locally
until ordinary dequeue. Shared work begins only at the grant and channel
frontier.

An exact accepted capability binds VM domain, PID, directory, route, demand,
and grant generations. A source-owned guard extracts the one resident box,
then publishes `Accepted -> InFlight` and the advanced route while cleanup is
still armed. The move-only envelope may enter the real cross-scheduler channel
or a bounded failure-side recovery owner. Destination installation and every
rollback reconcile stable ingress and the exact route before publishing one
runnable token. Notification remains only a poll hint.

Scheduler endpoint close reroutes an open movable process: source loss still
permits a valid destination install, destination loss rolls back to a live
source, and simultaneous loss rehomes to a VM recovery scheduler. A resident
with a thread-affine host or fiber attachment never enters flight. Its final
thread must close admission, terminalize the resident, and poll or destroy the
attachment before exiting; generic recovery may receive only movable cleanup
after that terminal and cannot resurrect the attachment. Only process close and
VM teardown dispose the resident. Grant `Failed` and `Exhausted` disable
transfer but leave local execution available. The Loom proof covers close races,
accepted cancellation, post-flight unwind, channel-vector teardown, install
failure, VM-domain rejection, and generation exhaustion without resurrection
or double drop.

The packet is a shadow ownership proof, not a production movement change. ADR
0043 selects its logical consuming lease and transfer contract, but the real
resident is not automatically `Send`, the current general `CrossSchedSignal`
surface cannot remain the exact authority for a combined resident, and the
single ingress frontier is only a bounded control. The full
counter packet, phase-to-location matrix, RA-2 and RA-6 mapping, unsafe review,
and deletion prerequisites are in the
[owner/run-transfer lease tournament](../perf/experiments/run-transfer-lease-tournament.md).
The production entry points which must consume that authority are frozen in the
[process ingress and control frontier inventory](../design/process/process-ingress-control-frontier-inventory.md).

The first production consumer remains post-term work. It begins only after
ADR 0041's term and storage authorities exist in production. That slice
promotes one scheduler-thread-bound `RunLease`, lends one scheduler-local
execution-word X bank and one exact activation spill, and routes one collecting
helper through a borrowed execution capability. Its dynamic native segment
enters ADR 0041's root authority under that same lease. A forced moving
collection must rewrite and reload every published root. External words and
later typed exits retain their exact selected storage owners rather than
forming a parallel native owner or root authority. The
representation-global and per-definition native gates stay closed, and the
fixture harness does not enter generated text. Typed exits, suspension,
re-entry, and migration of descriptor-bound native state remain later slices.
The
[native statepoint kernel](../design/native/native-statepoint-kernel.md) owns
the cross-crate ordering and statepoint bridge ledger. The
[native execution contract](../design/native/native-execution-contract.md)
owns exact product selection and generation binding.

Run it with:

```console
cargo test -p dreamvm-sched --features run-transfer-tournament \
  run_transfer_tournament --lib
cargo run -q -p dreamvm-sched --features run-transfer-tournament \
  --example run_transfer_tournament_packet
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
  --test loom_run_transfer_lease
```

## Traps, fibers, timers, and I/O

An asynchronous BIF returns a trap future instead of calling
`Handle::block_on` in the BIF body. The scheduler parks the process in
`TrapWaiting`, polls published completions at boundaries, writes the result or
exception into the saved interpreter state, and re-enqueues the process. Exit
cleanup cancels and reaps a pending trap. Trap candidates are indexed; do not
replace that with a full process-table scan.

A queued exit that the parked process would observe interrupts its trap. Fatal
exits and direct `exit/2` requests interrupt; a trapped linked exit stays
ordered behind the in-flight operation. A fatal interrupt folds the process's
queued signals through the same parked signal service a suspended resident uses
rather than consuming them in search of an exit. The arrival-ordered prefix
ahead of the fatal signal applies normally, so a link or monitor request that
reached the process becomes a real relationship whose peer is told the
process's own exit reason; whatever remains behind the fatal signal is answered
by the table's exit cleanup with `noproc` and the correlated unlink
acknowledgement. A port exit takes the same receiver-owned `trap_exit` decision
as a process exit, so an abnormal one is fatal to a parked non-trapping owner
and never leaves it alive with its operation quietly abandoned. Nothing queued
is discarded, and no bytecode runs between the fatal signal and the death.

OTP authority: `erl_proc_sig_queue.c` `erts_proc_sig_handle_incoming` folds
every signal it reaches and stops at the one that starts the exit;
`erts_proc_sig_handle_exit` then drains the remainder, answering a queued
monitor or link with `noproc` and acknowledging a queued unlink.

Ready results carry an explicit ownership disposition. The default path deep
copies the complete value into the resuming process, which remains mandatory
for cross-process replies such as `process_info` and `io:get_line`. A native
completion builder that runs under the scheduler-installed resuming arena may
certify the complete result as already young-resident; only that certified path
installs the value directly in X0. Normal completion and the exit-interrupt poll
carry the same disposition. In both cases X0 becomes a GC root before the
process can run or collect, and the physical young occupancy remains subject to
the ordinary collection and `max_heap_size` checks.

Trap futures are manually polled with a noop waker. Constructors must observe
completion through repeated direct polls without relying on a runtime wake or
Tokio cooperative-budget replenishment. Prefer a spawned producer plus a
scheduler-polled completion slot. If the leaf itself is a Tokio receiver or
join handle, wrap that leaf in `tokio::task::unconstrained`; awaiting it
directly can strand a ready trap after Tokio's per-task budget is exhausted.

Native selective receive is process state. `MailboxAwait` records watched refs,
scan progress, and an optional deadline on the process. Slot-entry resolution
drains signals, looks for a matching message, handles timeout or an observable
exit, and either resumes or re-parks. Matching remains ref-based at the tuple
positions defined by ADR 0031; arbitrary user predicates do not run in the
scheduler's mailbox path.

A fiber is a BEAM-visible process whose Rust body runs on a VM-owned stack. It
uses the ordinary trap slot and parks through explicit desires such as sleep,
receive-any, and receive-by-ref. Fiber traps are event-driven rather than
polled every slot. Mailbox arrival or timer expiry republishes the candidate.

`FiberFuture` has one audited `unsafe impl Send`, justified by the invariant
that every poll and drop occurs on its final scheduler thread. A host that
drives a scheduler before moving it to another OS thread must call
`set_defer_fiber_polls(true)` before the first slot and
`claim_fiber_home_thread()` on the final thread. An unstarted fiber may move;
an already-polled fiber may not. Before the final thread exits, an unwind,
join, or finalizer guard closes admission for each pinned resident,
terminalizes it, and drops its fiber there. Loss of a route or movable control
endpoint is recoverable while that thread remains alive. Abrupt disappearance
of the final OS thread cannot be repaired by polling or dropping the fiber on a
generic scheduler; the VM or host process is terminal in that case.

The process timer wheel handles receive timeouts, `send_after`, `start_timer`,
native mailbox-await deadlines, and fiber sleeps. The nearest deadline is part
of the idle wait. Successful receive cancels its logical timer; stale wheel
entries are harmless because delivery checks the current ref and state.
`Scheduler::time_until_next_timer` exposes that same VM-clock-relative bound to
runtime owners whose wait lives outside the scheduler, including the
distribution coordinator's peer read.

Socket, port, trap, host-ingress, and cross-scheduler producers each have a
notify path. When no runnable process exists, the scheduler waits on relevant
notifies plus a bounded fallback and the nearest timer deadline. This prevents
busy polling while retaining a correctness backstop for a missed notification.

Port ownership is per scheduler and pins its owner. Per-VM socket and resource
registries route delivery by actual residency, while a process with an
in-flight trap is pinned by its `TrapWaiting` state. Process exit closes owned
ports and sockets, releases native resources, and removes owned ETS tables.

The embedded noninteractive `user_io` server preserves OTP's formatter/device
boundary for function-form `put_chars` requests. It applies `io_lib`, validates
the complete returned Unicode chardata, and only then writes to the host sink;
invalid scalar values reply with `{error, format}` or `{error, fwrite}` without
emitting a valid prefix. Valid output is subsequently encoded using the
device's configured unicode or latin1 behavior.

The same embedded boot driver owns `erl -eval` execution. Its exported helper
uses OTP's direct scan, optional dot insertion, parse, and `erl_eval:exprs`
pipeline, reports failures, and re-raises them into the boot executor. This is
deliberately distinct from `erl_eval:eval_str/1`, whose `{error, String}` return
would otherwise be discarded as an ordinary successful boot-script apply and
leave a failed no-shell command serving forever.
`BootExecutor::start_concurrent` exposes the same prepared driver as a tracked
pid for outer loops that must service distribution while the script runs; the
caller remains responsible for observing its terminal `RunResult`.

## Distribution and host effects

Distribution adapters, Rust hosts, and the file-device service are producers;
the scheduler remains the only consumer allowed to change resident process
state.

`DistInbox` carries node events and BEAM distribution operations into the
scheduler. The boundary drain handles local delivery, links, monitors, exits,
registered sends, remote spawn requests, and node-up/down fanout. Replies that
must return to the wire are staged for the outer distribution owner rather
than written from the scheduler.

A completed dynamic-distribution incarnation has one narrower system drain.
After the owner has fenced ingress and emitted peer node-down events, each
scheduler applies final host, distribution, and cross-scheduler effects, folds
the resulting wakeups, and discards any now-undeliverable outbound
distribution work and wire replies without dispatching an ordinary BEAM
process. Only after old-incarnation relationship cleanup is complete does the
owner reset the shared identity domain. Run-queue and wake routing carry
Internal pids or validated local keys, so no projected wire identity can be
stranded in a later slot.

Outbound distribution runs the other way. A BEAM process cannot reach a peer
connection from inside a BIF, so a remote send, link, unlink, monitor,
demonitor, exit, or distributed spawn parks a typed record on one of this
scheduler's outbound queues, and the node driver claims it at its next turn.
`Scheduler::dist_outbox` is that claim surface: one seam holding the fifteen
categories a driver routes. It is deliberately per-category rather than one
whole-outbox batch. The two consumers claim different subsets in different
orders (the single-scheduler driver claims all fifteen, the multi-worker
publisher twelve of them). The publisher abandons the rest of its turn when its
bounded coordinator channel fills, which requires the categories it did not
reach to stay parked. And the claim is not cancellation-safe, so a dropped
drive future loses whatever it had already claimed; claiming everything up
front would widen that loss from one category to fifteen.

Every operation on the seam is resident-independent state, so the seam is
unaffected by which storage holds residents. The two distribution operations
that do read residents, `Scheduler::is_alive` and
`Scheduler::fire_node_monitors`, are scheduler methods for that reason.

`HostOp` applies the same rule to trusted in-process hosts. The first-party
lane is unbounded because those compiled-in hosts have bounded behavior. The
external `Node` lane is bounded; producers await capacity and each scheduler
pass drains at most one bounded burst. This supplies backpressure without
blocking a scheduler thread or dropping an effect.

Async monitor and link effects validate before publication and commit on the
same ordered lane as the returning process-home call. Link commit is
infallible after validation: local or sibling target loss becomes a linked
`noproc` exit, while remote commit enters the ordinary distribution queue and
uses its `noconnection` handling. There is no acknowledgement after commit for
a cancelled future to abandon.

The older synchronous substrate monitor is deliberately push-only: its
reference has already been returned when the scheduler applies `HostOp`.
If an external pid cannot be routed because the VM has no distribution
identity, the drain delivers an immediate `DOWN(noconnection)` for that
reference. Acknowledged and deferred process-home APIs retain the typed
`RemoteUnsupported` error and do not receive a synthetic mailbox message.

An external-ingress quiescence marker is applied rather than merely consumed.
At one scheduler it completes after admitted process effects have run. At more
than one, the marker fans out across the scheduler set; every worker settles,
and a vector of source-owned cross-scheduler activity generations starts
another round when that settling work routed a delivery after an earlier worker
had already arrived. The final worker captures that vector while
holding the fence acknowledgement mutex. It cannot take a stale snapshot,
pause, and then complete after another worker routes work and arrives. A
stopped worker drops its marker and fails the waiter instead of leaving it
blocked. An offline worker services this fence control work and any pinned
local residue. Node-wide reads independently wait for every scheduler's contribution,
so a delayed sibling cannot turn a complete post-fence read into a plausible
partial result.

Host calls into BEAM are submitted as typed operations with one-shot replies.
For a local direct call, the scheduler resolves the destination once, installs
an off-VM monitor before request delivery, and arbitrates reply against process
exit in the VM-wide alias registry. The caller therefore receives `noproc` or
the server's exact exit reason without waiting out its deadline. Reply,
cancellation, and exit each consume the same route, so a reply/exit race cannot
complete twice. The scheduler performs the application under the target
process's ownership; the caller waits off-thread. Authoritative process queries
use the same request/reply shape and retain the VM-domain pid through routing.
The owner validates that identity against its domain before projecting the
table key used for the lookup. Node names use the shared registry, and memory
queries gather one contribution from every scheduler. Break-menu process info
and the process-killer list use the same fan-out and merge records in OTP
process-table order. System info gathers only the process-owned totals while
snapshotting shared atom, code, module, and ETS state once. ETS and port break
views still need an ownership-aware node-wide strategy. A host must not take a
lock around the process table or invent a second name, pid, or mailbox registry.

Crashdump capture follows the same ownership rule through a dedicated
diagnostic lane. A thread-safe handle asks each scheduler to snapshot its own
process table, run queue, and ports at a slot boundary, then merges the replies
that arrive before the dump deadline. Shared modules and ETS are sampled once
with non-blocking lock attempts. A faulted or stalled scheduler is absent from
the result rather than represented by guessed data, and an uncapped dump still
limits the scheduler-response wait so diagnostics cannot deadlock the VM.

Remote direct calls retain the same monitored-call contract. The scheduler
queues one detached record containing the exact pid or registered-name target,
the request, and the shared monitor/alias reference. The node driver then
establishes `DOP_MONITOR_P` before sending the request. Remote `DOWN`, node
loss, reply, and cancellation converge on the one-shot alias, including the
window before the driver has established the monitor. Channel-wide node-down
completions stay on scheduler shard 0; process-owned cleanup still fans out to
every resident scheduler. The event contract distinguishes physical-connection
replacement cleanup from an observable node departure, so replacement retires
old links and monitors without publishing a spurious `nodedown`.

Terms queued beyond a process slot must not retain pointers into that
process's movable heap. Distribution payloads and other cross-boundary terms
must be detached or included in the producer's GC root set until ownership is
transferred. The `dist_send_gc_rootset` and `inbox_signal_gc_rootset` tests
exist because violating this rule is a use-after-free, not merely bad output.

## Garbage collection and limits

GC runs at a scheduler boundary through one `RootInventory` schema with the
interpreter registers, stack, dictionary, caught stacktrace, inbox, and
outstanding boundary terms rooted. Running, `hibernate/0`, `hibernate/3`, and
taskless paths select typed lifecycle scopes rather than assembling parallel
root lists. The process, interpreter, scheduler task and resident pool,
process table, inbox, and timer wheel mint sealed authorities only after an
exhaustive owner-shape classification, so a new field cannot bypass the
inventory through a bare nested borrow.

The table-side bundle retains distinct detached proofs for `ProcessTable` and
its nested resident-independent `ProcessState`. The state bundle also carries
the outbound-distribution and timer authorities. `RootInventory` retains the
process, table, and state proofs together, then emits the single
`DetachedProcessBoundary` typed-zero category exactly once; the split adds no
second schema category or resident-store proof.

The outer `ProcessKernel` also proves execution-owner exclusivity for every
scope. A running or hibernating scope combines its resident task authority
with a kernel-minted proof that neither the native-fiber registry nor the
opaque Rust-host registry owns the pid. The schema can therefore classify
both native-owner categories as absent explicitly; their absence is not
inferred merely because the task came from the scheduler pool. That proof
retains shared borrows of both registries until the typed scope consumes it,
while the process table is returned as a disjoint mutable borrow. A native
owner therefore cannot appear between the absence check and root traversal.

The arena collector decides from physical young occupancy before splitting
those owners or enumerating roots. A non-collecting slot therefore performs no
root scan or native-owner registry proof. After the physical gate, an immutable
`RootCountPlan` counts every exact typed segment, including dynamic provider
declarations, before one mutable enumeration. The safe compatibility collector
uses the same nonmutating plan to predict its snapshot occupancy. A GC trace
event can deliver a message between prediction and collection, so the safe path
refreshes the plan after trace delivery. Collection verifies category counts
against that plan in every build and fails closed before moving if a provider's
declared count disagrees. Immediate X and Y words are excluded by the shared
admission rule in the arena build, while their full examined extents remain
diagnostic metadata.

Slice 5a routes that one mutable enumeration through a generic category seal.
It reserves one flat allocation, places mutable roots into category-major
ranges, and exposes the allocation only after exact counts, complete filling,
and every typed zero disposition agree with the plan. Interleaved process
dictionary key and value providers are normalized without a second traversal.

The second packet adds a migration-only owner-bound instantiation. Only the
scheduler's exclusive process, task, and heap split can enter the HRTB scan
mint. The resulting invariant `CompatibilityRootScanGrant` is move-only,
`!Send`, and `!Sync`. `RegionRootAdmission` simultaneously holds the exclusive
borrow of the exact RegionSet owner and shallow-validates every
`ExecutionWord` against its term domain, owner generation, unchanged lexical
scope epoch, and exact starting locus. The one-shot
`VerifiedRootInventoryV1` retains both authorities and the typed zero bundle
through its final slot visit. It cannot escape, trace interiors, or grant
quiescence.

Native statepoints reserve three explicit internal subkinds:
`ActiveStatepoint`, `SuspendedActivation`, and
`ParkedParentContinuation`. The first two consume the current owner-minted
zero proof. The parked-parent arm consumes a separate interpreter-minted proof
that the current `NativeRecursionContinuation` contains no process-heap term
words even though it retains module and site `Arc`s and a `Vec<usize>`
continuation stack. The separate transient `UnwoundFrame` path owns rooted
`Vec<Term>` Y frames and is not covered by that zero proof. The dynamic arm is
unconstructible in production and is rejected explicitly. A future dynamic
parked parent may expose only an exact compact process-owned `ExecutionWord`
spill, never a Rust stack, future, TLS, raw native frame, or opaque scanner.

The current `Term`-specific `LegacyRootsetAdapter` still consumes the verified
seal and keeps production holder behavior unchanged. The retained zero bundle
stays beside the mutable slots through collection; native-owner absence is
therefore a live borrow, not an earlier Boolean observation. Slice 5b owns the
atomic holder and heap replacement.

The inbox maintains an exact O(1) count of on-heap message and sequence-token
slots in the same packed word as its message count. Arena collections reserve
that mailbox portion once, so a large default on-heap mailbox does not
repeatedly grow the root vector and no extra word taxes every process. Off-heap
messages do not inflate the reservation because their fragment terms are not
process-heap roots. The seal fills messages from the front of that aggregate
range and labels from the back, then reverses only the label subrange. This
preserves each category's provider order without a second inbox scan or
separate message and label pre-counts.

With `test-observability`, stopped-scheduler root snapshots also expose seal
enumerations, placed slots, retained zero categories, and inbox front and back
placements. These counters are structural evidence: one ordinary running
collection contributes one seal enumeration, its placed-slot total equals its
presented root total, and its zero-proof total reflects the closed category
matrix. They do not claim graph-trace, quiescence, or retirement completion.

Under `unsafe-arena`, context-in is one audited unsafe call that returns a
restoration guard. The scheduler holds the guard through dispatch and
slot-boundary collection, then drops it before exit or a later owner-transfer
arm can reclaim the heap. Guard drop also restores the prior context during
unwinding;
arena and allocation-pressure state are restored together, and collection
never installs thread-local arena state independently. The heap's liveness
token clears a leaked current pointer before region teardown and prevents a
nested context from restoring a dead heap, but scheduler call sites still
observe the guard's unsafe lifetime and strict nesting contract.

Hibernate collection accepts the interpreter's typed continuation as the sole
resume authority. A preserved `hibernate/0` caller implies one live X register
and keeps its Y stack and pending higher-order-BIF continuation rooted. A
replacement `hibernate/3` target derives its live X prefix from the MFA arity;
the interpreter has already discarded the old stack and higher-order
continuation. The scheduler validates those lifecycle invariants before the
full sweep and roots mutable process slots directly so a moving collector
rewrites the state that will actually resume.

A lifecycle-only process has no interpreter root set. Its owner scheduler
serves system GC from the ordinary native signal drain using the taskless
variant of the same schema. Before that variant can claim native execution
roots absent, the outer `ProcessKernel` exhaustively classifies its fields and
checks that neither the Rust-host registry nor the native-fiber registry owns
the pid. A resident opaque owner cannot expose arbitrary user state or a
suspended coroutine stack, so system GC replies `false` instead of inventing a
zero-root proof. A plain runtime helper has an owner-minted absence proof and
collects its inbox, process continuations, and process-owned options normally.
VM accounting is updated before a successful result is delivered. Processing
the same unified signal stream means an older fatal exit wins and the
unfinished task replies `false`; a taskless code check returns `false` because
there are no BEAM frames to inspect.

Taskless service is symmetric across the table-level signal wake drain and the
in-slot `ProcessBifCtx` signal wake drain. Both consume queued system work on
the fixed owner without moving the resident or synthesizing an interpreter
task. Both classify `Created/PendingSpawn` first and leave its work parked for
the spawn-intent drain.

That drain is the whole signal path for a Rust host or a fiber, so it applies
the same conversion rules the interpreter's own drain does. A link-propagated
exit is acted on only while the link is still active: a link that is gone, or
one this process has already unlinked and is awaiting the ack for, makes the
signal a no-op, which is what keeps a `kill` from walking back over a severed
link. A trapped exit or monitor down whose relationship was established with
EEP-76 `[priority]`, or an exit that arrived through an active priority alias,
is inserted into the priority prefix rather than at the mailbox tail. A trapped
exit also carries its sequence-trace token onto the converted message.

A local registered-name monitor retains the name through sibling establishment
and through the target's exit-effects snapshot. The scheduler routes its DOWN
with the creation-time `{Name, Node}` object, never a resident address, store
slot, or directory generation. Reassigning the name therefore cannot redirect
the monitor to the replacement process, including after a store slot is reused.

The scheduler and native process owners enforce these optional resilience
bounds:

- `max_heap_size` follows the process heap policy and exits the process when the
  configured action requires it. Matching OTP's check (young usage plus the
  prospective new heap block), an on-heap mailbox is charged twice: once as
  live heap words and once by a structural inbox walk that stands in for the
  prospective-block term, which pins the kill threshold to C BEAM's in the
  mailbox-dominant regime. Off-heap message fragments contribute zero.
- `max_message_queue_len` terminates the owner with
  `{message_queue_overflow, N}` at its next owner boundary.
- `max_signal_queue_len` terminates the owner with
  `{signal_queue_overflow, N}` at slot entry.

A zero queue cap disables the DREAM-specific bound. Sibling schedulers share
the VM defaults, and process-local constraints compose by taking the tighter
finite value. Caps apply to bytecode processes and every native home, including
native-only VMs; complete pending counts remain process-owned across host
bridge channels. Enforcement
never silently drops or reorders messages or signals. Termination follows the
normal exit cascade so links, monitors, resource ownership, and reporting
remain consistent.

## Shutdown

Any scheduler may request a VM halt. `Environment::halt_cell` is a
first-writer-wins latch observed by every sibling, so `init:stop`, reboot, and
`erlang:halt` stop the VM rather than one worker. The latch carries a
`HaltKind` alongside the exit code, and the two shutdown entry points get
opposite answers from it.

`init:stop/{0,1}` and `init:reboot/0` are `HaltKind::Drain`. The scheduler
drains already runnable shutdown work before returning `HaltRequested`,
subject to a bounded slot backstop. OTP's `init:stop` is asynchronous and its
shutdown walk is ordinary Erlang, so those processes must keep getting slots.

`erlang:halt/0,1,2` is `HaltKind::Immediate`. No further process slots run on
any scheduler. OTP's `erts_halt` flags every run queue `ERTS_RUNQ_FLG_HALTING`
and schedules only ports from that point, and the `{flush, true}` contract
covers output, ports, async threads, NIF on-halt callbacks, and atexit
handlers rather than continued Erlang execution. Output written before the
halt still survives it: `io:format` is synchronous, so the data is handed over
before `halt` runs.

Withholding process slots is narrower than refusing the slot. A runtime owner
keeps driving `run_one` after the halt to finish port and distribution
teardown, which is OTP's ports-only phase, so an immediate halt suppresses
only the process dispatch: the slot still runs its timer, signal, dist-inbox
and fence drains, the run queue reads as empty, and the halt surfaces at the
quiescence gate. A scheduler that refused the whole slot outright would starve
that teardown, and the on-demand distribution owner fails closed when its
quiescence cannot progress.

At an empty-queue boundary each scheduler settles or advances
its pending applied-quiescence fence participation before surfacing
`HaltRequested`, so a runtime owner which keeps workers driving during teardown
cannot strand an admitted fence.

OTP's interpreted application controller remains authoritative for
application lifecycle. The runtime owner initiates application and kernel
shutdown through the controller's real terminate path. That path runs the
kernel `shutdown_func` once, then stops application masters sequentially in
controller order. The runtime keeps schedulers, timers, and I/O driving while
stop signals and replies flow, and joins scheduler threads only after the
managed application tree exits or the bounded drain reaches its deadline. The
scheduler reports `NodeTerminated` when application-controller policy takes the
node down. A direct hook and master-signal path remains only for deliberately
minimal runtimes without an application controller. The primary shutdown
driver checks application-master liveness through the VM-wide live-pid set, so
a master resident on a sibling cannot make an idle primary look finished. The
fallback sends its exit through the ordinary owner-routed signal path; it does
not assume that a managed master belongs to the driving scheduler.

Process exit cleanup is not optional, including during shutdown. It propagates
links and monitors, unregisters names, clears static placement state, cancels traps and
timers, and closes owned ports, sockets, ETS tables, and native resources.
Fiber destruction must occur on its pinned thread; a runtime owner must not
drop a live scheduler with polled fibers from an arbitrary shutdown thread.
Rustler finalizer admission enters its stopping state with shutdown, rejects
new allocations, and drains already-reserved payloads before idle. That state
belongs to the native resource domain in `dreamvm-resources`, which owns the
lifecycle; this crate only drives the transition. If abnormal
teardown leaves no scheduler, the final attachment performs ordinary Rust
`Drop` under containment without invoking a custom callback off-scheduler.

## Observability

Scheduler events, trace messages, monitor messages, `process_info`,
`system_info`, and `statistics` are BEAM compatibility surfaces when their
shape is visible to BEAM code. Changes require the real-OTP differential
oracles described by ADR 0016.

The nondefault `dreamvm-sched/test-observability` feature adds
scheduler-local counter sets and forwards the process, collection, and socket
builder observers needed by the stopped runtime packet. Fast-resume counters
record each inline
same-process or switch-to-receiver gate, followed by one acceptance or its exact
first decline reason. Reasons distinguish an idle registered socket from
native-message, port-message, and other I/O work.

The same feature creates one VM-local explicit code-service aggregate and
shares it with every scheduler service end. Its closed rows distinguish the
operation, concurrent query or serialized path, requested and prepared module
batch, worker start and completion, preparation failure or contained panic,
code-server mutex acquisition, synchronous compatibility fallback, and final
reply, dropped reply, cancellation, or query-worker start failure. Worker
reservations begin before executor submission, so the stopped owner also
waits for queued worker bodies before consuming and resetting the single
snapshot. An accepted executor closure dropped before it starts selects one
`cancelled_active` terminal through its reservation guard. An explicit thread
spawn rejection keeps the query-worker failure or serialized error-reply path
distinct, without a second terminal from the dropped closure. Queue wait,
preparation, apply, whole-operation, and mutex-wait
durations are monotonic elapsed wall time. Concurrent sums can overlap and are
not CPU time, retired instructions, or task-clock shares. Every type, field,
timer, and recording branch is absent from ordinary builds.

Running-process GC-root counters classify the exact mutable heap-bearing slots
assembled by the ordinary slot-boundary collection path. They accumulate
X-register slots, Y-stack slots, and every other root slot, plus collection
count and the maximum X and Y storage extent examined by one collection.
Immediate X and Y words do not enter the collector root vector, but their
storage remains part of the conservative examined extent. Other roots retain
their existing conservative slot accounting. `running_process_root_slots` is
derived from the mutually exclusive presented categories, so it always
reconciles as
`x_register_root_slots + y_stack_root_slots + other_root_slots`, including
after stopped-scheduler merges. The `other` category includes the process
dictionary, caught stacktrace, mailbox, active sequence-trace labels,
exception and continuation state, and deferred process state that is present
for a given collection. Process-table outbound distribution owns detached
copies and contributes zero process-heap roots. The category is a measured
remainder of the completed rootset rather than a separately inferred
inventory.

This observation domain intentionally reports only ordinary running-process
collections. Taskless system-task collection and hibernate compaction select
different typed lifecycle variants of the same root schema, but do not feed
this running-only counter. The forwarded `dreamvm-gc` collection observer
continues to count all collector entries and therefore remains the aggregate
domain when a diagnostic needs those collections too.

Scheduler-work counters give a productive-slot denominator for queue and
cross-home diagnostics:

- Normal and inline process slots count only work that reaches the dispatcher.
- Successful run-queue dequeues and empty polls expose nonproductive queue
  traffic relative to those useful slots. Park attempts count entry to either
  idle wait, not which notification or timeout ended the wait.
- Cross-home process signals count process-targeted envelopes drained by their
  scheduler owner. Timer-access controls remain separate.
- Queue observation counts only owner dequeues and empty polls. There is no
  sibling candidate pop, decline repair, source route, or destination install
  counter under the local-only policy.

`SchedulerAuthoritySnapshot` records physical operations needed for the
runtime-authority evidence lane:

- stale-home signal forwards are counted where the raw control drain rejects an
  incorrect static residence projection;
- every exact wake is counted at coherent re-resolution as current,
  superseded, not live, stale generation, stale producer, future epoch,
  corrupt transition, or unexpected moving state;
- current and superseded observations conserve into applied, reposted,
  buffered, or fail-closed actions, while `Pool` separately reports membership
  probes that enqueue, coalesce, or find no resident `Task`;
- every dispatcher return records the resident X-register storage extent and
  logically live Y-register extent exposed at that schedule boundary.

Routed-wake saturation is sticky within the observation interval and across
stopped-scheduler merges. Classification and action conservation use checked
sums and return no result after either recorded or merge-time precision loss.

These names are deliberately narrower than the candidate architecture nouns.
The current runtime has a per-PID route epoch and an exact observation on
staged-delivery wakes, but no production monotonic arrival-to-drain wake
sequence. The selected future sequence is not yet installed.
It also has no scheduler-local dirty register bank copied into a process-owned
bank at a statepoint. `Task::interp` owns the register file continuously; a
schedule boundary exposes that resident state. The counters make those current
facts measurable without inventing the remaining protocol state.

A runtime owner stops or joins every scheduler, takes each
`Scheduler::take_fast_resume_observation` and
`Scheduler::take_scheduler_work_observation` snapshot, takes the
`Scheduler::take_running_process_gc_root_observation`,
`Scheduler::take_process_authority_observation`, and
`Scheduler::take_scheduler_authority_observation` snapshots, and merges sibling
snapshots with the corresponding `merge_from` method. The shared
`Scheduler::take_cross_scheduler_activity_observation` and
`Scheduler::take_migration_override_observation` snapshots are taken once after
all siblings stop and are not merged per scheduler. Reading live siblings is
intentionally unsupported because most counters are plain scheduler-owned
integers. Caller-thread collection and socket-builder snapshots must likewise
be taken inside each scheduler thread before it exits; joining the thread first
cannot recover thread-local state.

Trap-result ownership counters report certified local adoptions, generic home
copy operations, and the young-region words allocated by those copies. They
make a removed ownership pass visible without inferring it from later GC
movement.

This contract covers the inline same-process and switch-to-receiver gates. It
does not observe the type-erased `unsafe-jit` in-region probe. That raw-pointer
reader needs a separate ownership design before it can expose counters without
adding shared atomic work to the native hot path.

The feature perturbs the observed path with integer increments and finer-grained
guard branches. Use it to attribute a matched diagnostic run, not in the
headline throughput leg. Without the feature, all counter fields, recording
statements, and snapshot APIs are removed by conditional compilation. No no-op
recorder, atomic operation, or observation branch remains in an ordinary build.
Focused contract checks are:

```bash
cargo test -p dreamvm-sched --features test-observability \
  idle_registered_socket_has_its_own_first_decline_reason
cargo test -p dreamvm-sched --features test-observability \
  work_observation_
cargo test -p dreamvm-sched --features test-observability \
  authority_observation
cargo test -p dreamvm-sched --features test-observability \
  wake_observation_reports_membership
cargo test -p dreamvm-sched --features test-observability \
  --test gc_root_observation
cargo test -p dreamvm-sched --test pinned_residency_source_guard
```

Per-scheduler microstate accounting records `aux`, `emulator`, `gc`, `sleep`,
and the unclassified `other` remainder. Scheduler and runnable-process profile
events are edge-triggered; a process that merely exhausts its reductions stays
runnable and must not emit a false inactive/active pair.

A custom `erl_tracer` module runs `enabled/3` and `trace/5` in separate
transient processes. The scheduler detaches the pending `trace/5` arguments
once into heap-independent DREAM terms while `enabled/3` runs. That cross-slot
owner preserves exact local identity provenance and opaque in-VM resources; it
does not serialize a same-VM callback payload through ETF.

Current accounting limitations must stay visible:

- A reduction snapshot can include the caller's in-flight slot but does not
  stop sibling schedulers for one simultaneous VM-wide instant.
- Runtime statistics are elapsed-time based rather than per-process CPU time.
- Reclaimed-GC word accounting does not yet include every boxed payload.
- Some system-monitor payload fields are approximations even where the event
  and tuple shape match OTP.
- Busy-port and busy-distribution monitoring can only fire where the
  corresponding backpressure event is implemented.

Approximate values are preferable to fabricated precision, but the
approximation must be documented and tested. Do not alter an oracle to bless an
unexplained difference from the pinned OTP.

## Failure behavior

Malformed bytecode, external terms, distribution input, host requests, and
runtime configuration should return typed errors or terminate the affected
process through BEAM semantics. A user-controlled input must not panic the VM.

The boot executor preserves the same distinction. A recognized `primLoad`,
`kernelProcess`, or `apply` failure carries its detached BEAM reason in
`BootExecError`; node termination retains the controller's term as well.
Missing driver wiring, interpreter crashes, drained-run-queue wedges, slot
budgets, and spawn-loop watchdogs use separate diagnostic variants. Callers
must not infer a failure class by parsing `Display` output.

Boot integrations may install a progress hook for out-of-band work that must
advance while the run queue remains busy. It is opt-in and runs exactly once
before each bounded scheduler slot; ordinary boots install no hook. The CLI's
static `erl -master` path uses it for one nonblocking distribution drive cycle.

Internal ownership failures are different. Missing task records, duplicate run
queue membership, cross-thread fiber polling, and lock-order inversions are
runtime invariant violations. Fail loudly in
debug checks or at the narrow assertion that proves the invariant; do not
continue with corrupted lifecycle state.

Known design constraints that should guide changes:

- Host operations share ingress and process ownership, but their application is
  engine-aware. Native-only mode must reject BEAM and remote capabilities with
  typed errors; the BEAM adapter may use sibling schedulers, distribution, or
  interpreter runners.
- Later resident movement cannot be approximated by fresh-child placement
  because an inherited resource can already be attached before first execution.
- A scheduler may only move OS threads before any fiber is polled, using the
  explicit deferral protocol.
- Per-scheduler tables stay unshared. New off-thread features must enter through
  effects, queries, or another explicitly owned boundary.

## Verification

Use real `.beam` fixtures generated by the `mise.toml`-pinned OTP whenever the
behavior is visible to BEAM code. Constructed tests are appropriate for queue,
ownership, fixed-residency, and later transfer invariants that a fixture cannot
isolate.

The crate's integration suites cover, among other things:

- Priority fairness, reduction charging, run-queue membership, and wakeup
  wedges.
- Multi-scheduler routing, fixed residency, online-scheduler changes, and
  serving-thread stress.
- Async traps, socket and port delivery, native callbacks, fibers, mailbox
  awaits, timers, and exit interruption.
- Distribution signals, links, monitors, registered names, aliases, and
  cross-scheduler process queries. Inbound registered-name monitor coverage
  includes ref-keyed cancellation after name reassignment and connection loss
  before the coordinator publishes its bind.
- GC root safety, heap and queue caps, shutdown drains, application-controller
  exits, and per-VM isolation.
- Trace, profiling, statistics, system-monitor, process-info, and GC
  differential oracles.
- Recovery of the shared environment locks after a panicking thread poisons
  them, and priority and unlink handling in the task-less signal drain.

Useful local commands:

```bash
cargo nextest run -p dreamvm-sched
cargo test -p dreamvm-sched --doc
cargo xtask check-layers
just gate
```

Before committing scheduler changes, run `just gate`. Run `just preflight`
before integration or whenever a change crosses crate, feature, CLI, or
toolchain boundaries.
