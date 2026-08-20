# dreamvm-process

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

ADR 0049 amends the future C1 resident-message contract in this scope. Slice
5b stores only `Heap(ExecutionWord)` and has no dormant attachment arm. Slice
5c may later select and introduce the heap-or-attached schema after its
independent tracing, quiescence, cleanup, retirement, reuse, and density gates.
A valid BEAM graph cannot be rejected at a migrated or durable process
boundary. Slice 5b also replaces every reachable process-side `OffHeapTerm`
and owning-`Term` carrier; C2 may optimize Fragment policy but cannot retain an
unconverted correctness boundary. Any conflicting 5b enum-arm,
later-holder-conversion, or rejection description below is superseded.

## Purpose

`dreamvm-process` owns DREAM's process lifecycle state and the operations that
make processes interact: spawning, message delivery, links, monitors, exits,
registered names, aliases, timers, suspension, and hibernation. The scheduler
currently keeps each resident on its admission home.

The crate does not execute BEAM instructions and does not own run queues.
`dreamvm-interp` owns registers, instruction pointers, call stacks, and CPU
continuations. `dreamvm-sched` composes that execution state with the lifecycle
record from this crate and decides when a process runs.

This separation keeps process semantics usable by both the BEAM scheduler and
the native-process runtime without pulling an interpreter or async runtime into
the process layer.

## Ownership model

Each scheduler owns one `ProcessTable`. A table stores the `Process` records
currently resident on that scheduler, by value, and mutates them through its
own `&mut` access. It is a scheduler shard, not a node-wide concurrent process
map.

### Resident-independent state is a separate owner

`ProcessTable` is two owners in one aggregate, and the boundary between them is
a contract rather than a convention.

`ProcessState` owns everything a scheduler needs that does not depend on which
processes are resident: the shared `PidDirectory`, VM identity domain, atom
table, spawn and pending-work defaults, OS-signal ingress, distribution-port
suspends, every outbound `pending_dist_*` queue, distributed-spawn cleanup, the
alias and registered-name registries, the timer wheel, the export lookup, the
trace match-spec validator and code barrier, the native spawner, this
scheduler's fixed `resident_home`, the cross-scheduler outbox, the routed
inbox directory, and the receive-trace hook. Its fields are private and no
method on it can visit, seat, close, or publish a resident. It can therefore be
owned beside a concrete resident store instead of beside a `LocalPidMap`.

`ProcessTable` owns the resident half: the `LocalPidMap` of `Process` records,
the pending-work-limited index, the scheduler-local seat authority, the
pending-wakeup and fiber-apply-cancel buffers, the pending-work index, the
monitor DOWN-tag map, and the three one-shot self-service flags. It holds one
`ProcessState` and `Deref`s to it, so every existing state-only call site keeps
working unchanged.

Where a method reads only state fields, it is declared on `ProcessState`, not
on `ProcessTable` with a `DerefMut` hop into the same fields. The distinction
is invisible to callers today and load-bearing at the storage cut: a body
declared on the state half needs no store-backed re-implementation, while one
declared on `ProcessTable` does.

The split is structural only. `ProcessTable` remains the production owner and
the semantic backend behind `ResidentOps`; nothing chooses between two
authorities, and no behavior depends on which half a field now lives in.

### One body, either owner: the `ResidentOwner` seam

`ResidentOwner` is how a body that needs both halves at once runs under either
physical owner. It exposes the `ProcessState` half directly and reaches every
resident through a scoped visitor, never a returned `&mut Process`. A
store-backed owner leases the current resident out of its arena for the
duration of a slice and reaches a peer by withdrawing it, so no borrowed
resident may outlive the call. Operations that need both halves at once
(delivery, ingest, cross-scheduler routing, and tracing) are owner methods, so
each owner reaches them the way it already does: the table through its
inherent methods, a store-backed owner through `ResidentOps`. Terminal storage
cleanup is deliberately not an owner method. The common exit and halt walks
return a move-only `ResidentRetirement`, and the physical owner consumes that
result through its concrete table row or `RunLease`. Neither surface absorbs
the other: distribution queues, the name registry, and the alias table stay on
`ProcessState` rather than joining the curated BIF boundary.

The two removal walks are the first bodies on the seam: `exit_process`, which
propagates exit signals and DOWNs before retiring the process, and
`remove_process_halted`, which retires the same relationships during VM halt
without delivering anything. Both are free functions over
`&mut impl ResidentOwner` and stop after claiming the exact directory close.
They return that claim with the resident PID as one move-only terminal result.
`ProcessTable` keeps a thin inherent wrapper which consumes the result through
its existing removal and destructor-containment path, so production callers
are untouched. A store-backed run slice recovers its actual lease by value and
consumes it into close; a boundary removal leases the named resident only for
that close. Where both owners run the same walk, they cannot answer
differently, and neither can leave a hollow lease behind.

Both walks are exported for a store-backed owner, which lives in
`dreamvm-sched` and cannot reach a `pub(crate)` item. Calling either one
directly bypasses the resource-owner revocation the scheduler performs before a
process is removed, so `check-process-exit-callers` rejects the free-function
spelling and its import everywhere except the kernel that owns the seam.

The seam also carries the scheduler's own pending-work publication, its
delivery and distribution variants, and distribution back-pressure. None of
these is what a BIF sees, so none belongs on the semantic surface, and each
needs both halves at once. Putting them on the seam is what lets the backend
comparison reach them at all, because a semantic script cannot name an
operation the semantic surface does not have.

Where a body is expressible entirely on the seam it is a default method and
both owners run it, which is stronger than comparing two implementations: the
immediate protocol DOWN, the busy-distribution-port park and resume, the whole
timer wheel's resident half, and both inbound distributed-spawn appliers are
written once, and the standalone table's inherent methods forward to them rather
than keeping a second copy. Each needed a narrow addition to the state half and
no more: a port-keyed reverse park index, one payload-free resident deadline,
and moving the spawn-option grammar to the half whose fields it already read.
In every case the reason is the same, that the sender's hold set, the retained
timer ref and the child's relationships are resident state written through a
visit while the index, the wheel and the option defaults are not.

The facade binds two ways, and the difference is not stylistic. A boundary
consumer takes it for the duration of one scoped call, which is exactly right
when nothing outlives the operation. A scheduler slice cannot: the interpreter's
per-slot context holds its `ResidentOps` by value, so the callback backend has
to live on the slot's own stack and outlive the facade built from it. The
value-shaped binding exists for that, and it keeps every guarantee the scoped
one has: the backend stays opaque, exposes no resident storage, and cannot
outlive the context it borrows.

One seam operation carries an owner the reference implementation does not
need. A custom monitor DOWN tag belongs to the resident that established the
monitor. The standalone table keeps one scheduler-global map and finds a tag
from its ref alone; a store-backed owner keeps tags in the observing
resident's own body, and half of the removal walks' tag lookups are for an
observer that is not the process being removed. `take_monitor_tag` therefore
names the observer, and the table ignores it.

### Move-only tokens for the resident boundary

The types that carry a process across the process/scheduler layer boundary are
move-only and prevalidated, so the fallible half always finishes before the
visible half starts:

- `RuntimeResidentCandidate` holds one still-private `Process` plus its exact
  directory stamps. `into_process` releases the record only when paired with
  the matching `RuntimePidPublication`, and answers `RuntimeAdmissionMismatch`
  otherwise. `prepare_beam_child` preflights the parent mutation for a linked
  child while both halves are still private.
- `RuntimePidPublication` performs the final directory publication. It stays
  armed when `try_publish` fails, so the caller can roll back concrete seats
  before the token drops the private cell and restores `+P`.
- `PreparedRuntimeInitialRoute` splits initial-route publication into
  prevalidation and an infallible tail, so a resident can adopt its route epoch
  before the directory route becomes visible. An interrupted publication that
  already installed its producer retries only with that exact producer;
  a different one answers `StaleProducer`.
- `ResidentCloseClaim` is the exact PID-directory terminal authority for one
  pid and generation. `ProcessState::claim_resident_close` acquires it under
  the alias lock, then performs the infallible alias and registered-name
  cleanup, and returns `ResidentStateClose` carrying the claim plus the
  detached off-VM callers to notify after resident effects are folded.
- `ResidentRetirement` joins the exact PID selected by a common exit or halt
  walk to its `ResidentCloseClaim`. It grants no resident lookup or removal.
  The physical owner must consume it through the table row or exact
  `RunLease`; terminal storage authority never passes through
  `&mut ResidentOwner`.
- `PreparedSpawnParent` and `AppliedSpawnParent` hold the parent's sequence-
  trace advance and optional link reversibly: the applied form rolls back on
  drop until `commit` runs, which is only after the child pid is live.
- `Inbox::prepare_exit_and_close` reserves every exit-signal buffer and closes
  ingress under one producer lock acquisition, returning the staged batch that
  won admission plus an allocation-complete `PreparedExitSignals`. Filling it
  afterwards cannot allocate, so exit cannot fail after ingress is sealed.

A `Process` owns:

- its canonical pid and lifecycle status;
- its current process heap, including young and old `Vec<Term>` storage, the
  current cons regions and binary-vheap policy, and its unified inbox;
- process flags, priority, group leader, and reduction total;
- native mailbox-await, trap, fiber, and deferred mailbox construction state;
- receive-timer metadata;
- lazily allocated state for links, monitors, suspension, tracing, process
  dictionary operations, and other uncommon features.

The interpreter's `ProcessImpl` owns execution registers, control flow,
higher-order-call continuations, and bounded CPU BIF continuations that resume
while the process stays runnable.
There must never be a second lifecycle record hidden in interpreter or
scheduler state.

[ADR 0043](../decisions/0043-join-pid-admission-resident-and-transfer-authority.md)
selects the C3 replacement for this current split. One scheduler-local
`ResidentStore` owns the process as an exact stable slot and boxed-body cohort
with exactly one post-seat `PendingSpawn` plan, `Taskless`, lazy out-of-line
`Beam` task, active `RustHost`, or active `Fiber` state and one
queue-membership state. The BEAM pending plan owns the moved
`SpawnIntent`; host and fiber plans own an exact attachment plus their closed
activation, generation, and cleanup baton. A BEAM-active resident may retain
at most its exact parked Rust-host or fiber parent attachment. Opaque host and
thread-affine fiber payloads may remain in exact-generation attachment stores
and pin movement, but cannot own a parallel lifecycle. Generated and JIT
continuations remain in the BEAM task; there is no generic `Native` or
standalone-continuation resident kind without a future concrete consumer and
fresh representation, lifecycle, root, generation, and density evidence. A
non-cloneable `RunLease` becomes the sole mutable resident authority. Minting
it consumes or withdraws the resident's one queue-membership token; release
parks, closes, transfers, or republishes one token. A thread-affine attachment
never enters movable flight and is terminalized and destroyed by its
final-thread owner before that thread exits.

The complete stable-slot and boxed-body contract is not current production
state. The process-layer PID-directory lifecycle is integrated. One VM-shared
`PidDirectory` owns nonwrapping fresh-PID allocation, `+P` admission, and a
private generation-stamped `ArrivalCell` before returning a move-only
reservation. Local BEAM spawn, direct scheduler admission, runtime helpers,
and scheduler-wired Rust-host children all carry that same reservation into
`ProcessTable` installation. Dropping it removes the exact private generation,
restores its `+P` slot, and burns the PID identity. Publication changes the cell
from `Reserved` to `PendingSpawn` or `Active` only after local process state is
ready. The live-set and read-only inbox-directory facades project liveness and
the optional producer route from that one physical cell.

Typed BEAM spawn still constructs a detached `SpawnIntent` before publishing
the child. The child is observable as `Created` until the scheduler consumes
that intent. Activation retains task-map and queue-membership capacity, pins
the exact pending directory generation, seats the task and `Runnable` status
privately, flips that cell to `Active`, and publishes `in_queue` plus the
owner-local queue token last. Dropping private seating before that no-error tail
restores `Created` and removes the task exactly. A sibling can observe queue
depth but cannot remove runnable work while its joined cell is `PendingSpawn`.
Ordinary parentless direct admission instead retains resident-map and
conditional pending-limit capacity plus a private `Created` process while the
scheduler prepares execution ownership. The embedded boot driver uses the
same move-only reservation and installs its fixed initial-call observation and
optional group leader while the process is still private.
Those fields introduce no public spawn option or postpublication table
mutation. `reserve_existing` remains a bounded bridge for already-minted local
runtime-helper identities, and the substrate's `local_pid` plus unbound test
adapters remain identity-only seams. The current process-layer cells own
nonwrapping route epochs, one coherent exact route resolution including the
stable producer, and exact destination activation or source restoration from
`Moving`. A route resolution retains the cell as its single lookup pin and
exposes the producer by reference, so it adds no second hot-path reference
count. Production cross-owner delivery consumes that resolution: a resident
miss resolves once, stages through the selected producer, and posts one exact
route wake carrying the same observation. Receiver schedulers re-resolve
before acting. Production has no scheduler handoff and does not publish
`Moving`.

Exit enters `Closing` before resident removal, closes producer admission,
clears routing and visibility, and grants one exact cleanup owner. The removed
resident is destroyed while the generation remains `Closing` and `+P` remains
charged. Cleanup publishes `Dead` only after every process-owned destructor
finishes, replaces the directory's strong cell with a weak tombstone, releases
the `+P` slot exactly once, and then permits final reclamation. Exit, halt, and
table teardown contain a destructor panic long enough to settle that lifecycle
obligation, then resume the panic. Table teardown retains the first panic while
settling every remaining resident.
The directory publishes and claims `Closing` under the PID shard and cell
locks, snapshots the stable producer, releases both locks, seals and drains
producer reservations, then reacquires the locks to revalidate the exact
generation, source phase, and claim. An admitted NIF send can therefore route
its trace through the same PID shard before releasing its reservation without
forming a close-time lock cycle. Route-exhaustion writers use the same
two-phase seal and exact revalidation.
Existing pins keep that generation and its once-installed producer stable
without consuming process admission. The last pin removes only its exact weak
tombstone; same-key reuse waits for that removal and receives a newer
nonwrapping directory generation. Route-epoch exhaustion enters the same
fail-closed close path rather than wrapping. The final arrival queue and wake
frontier, boxed resident, queue-membership authority, scheduler movement
cutover, and `RunLease` remain later C3 work.

Scheduler-wired file-device births carry the same fresh reservation in their
move-only lifecycle event. The host-side synchronous spawn result waits on a
bounded scheduler acknowledgement sent only after the exact directory record,
resident mailbox, and device-driver tracking are published. Consequently an
`{ok, DevicePid}` reply routed to another scheduler cannot expose a Reserved or
absent PID to the caller's first I/O request.

The typed C3 host-child transaction builds directly on that directory slice.
Owner acceptance validates the exact requester generation before reserving a
PID. Seating installs one execution owner as `PendingSpawn` behind a closed
drive gate. Complete sealed runtime installation happens while the generation
is still pending; a second owner transaction publishes `Active`, and consuming
its activation claim opens the body gate. No user builder receives process
services, table access, scheduler access, raw senders, or a usable runtime.

One central slot-owned cleanup baton spans pending admission, activation,
initialization, exact ready linking, and buffered result delivery. Builder
failure or panic, cancellation, timeout, receiver loss, initialization
failure, and dropped claims select the ordinary generation-qualified close
ledger once. Ready success consumes the same first-terminal state before it
can return the PID. Runtime effects retain and revalidate the directory
generation at scheduler-owner apply, so queued work from an old resident
cannot mutate a wire-equal replacement. Resident summaries and memory
contributions still require the later inspection and `RunLease` authority.

A pending higher-order call stores its callback execution mode alongside the
typed iteration continuation. Bytecode mode carries an entry IP; potentially
suspending native mode carries a BIF-table handle and transitions to an
in-flight marker before the body runs. The marker is durable interpreter
execution state carried with the task, rather than a transient dispatch-local
retry flag, so trap and migration boundaries cannot invoke the native body
twice.

Sibling tables in one VM share the state that must have node-wide meaning:

- the joined `PidDirectory` for PID allocation, `+P`, generations, liveness,
  and routes, plus the atom table;
- the term-owned VM identity domain shared with retained Rustler handles and
  sibling runtime components;
- registered-name and alias registries;
- process spawn defaults and pending-work limits;
- OS-signal ingress and scheduler routing hooks.

Those values are supplied when the scheduler set is assembled. Separate VMs
receive separate instances, so a pid, name, or alias from one VM does not become
local state in another merely because both VMs live in the same host process.
The first production `ProcessServices` extraction captures the canonical
`VmIdentityDomain` and node-global registered-name registry once from each
assembled table. `ProcessKernel` roots that handle beside its table, and
interpreter slots borrow it without cloning either shared owner. Reference
minting, node identity, local-PID canonicalization, and registered-name reads
and removals can therefore proceed without receiving resident lookup,
liveness, route, wake, queue, close, or movement authority. Existing
`ProcessTable` methods delegate the same operations to the shared implementation
while callers migrate. Timer, resource, distribution, host, code, and topology
services remain later extraction work; this packet does not complete C3 or
create an alternate lifecycle owner.
`ProcessTable` exposes both a borrowed atom table and a cloned `Arc` for work
that can outlive one scheduler slot. Async completion paths must retain that VM
handle rather than capturing a slot-local reference or consulting global state.

Runtime assembly obtains the identity capability through the canonical hidden
`identity_domain` accessor. The older `local_pid_domain` name remains only as
Rustler compatibility vocabulary and returns the exact same handle. A newly
constructed table's domain begins non-distributed even when its shared pid
generator was configured with a prospective node name. The distribution
owner, rather than process-table construction, commits the exact registered
name and creation later.

PID, reference, port, and atom identity comes from `erly-symbols`.
`dreamvm-term` supplies the in-VM packed representation; this crate does not
define competing identity types. See ADR 0004.

Local pid ownership follows OTP's internal-pid identity. A resident pid retains
the table's `VmIdentityDomain`; lookup, lifecycle bookkeeping, scheduler-home
resolution, and the inbox directory validate that provenance before deriving
the compact `(id, serial)` key. Source-erased wire input becomes local only
when VM-bound decode classifies an exact current node and creation. Stale,
foreign, and mismatched-domain values remain outside local routing.

`LocalPidKey` is a cached lookup capability, not a public numeric identity. It
retains the VM domain that authorized the compact key, and every read, mutable
lookup, receive ingest, and timer-cancellation fast path rechecks that domain.
Two VMs can allocate the same visible id and serial without either VM's cached
key addressing the other's process. Runtime queues retain DREAM pid/reference
wrappers for the same reason; conversion to `erly-symbols` belongs only at an
explicit wire or observability adapter.

The shared domain owns one complete distribution incarnation. Dynamic stop
keeps it active while peers and node-down cleanup remain live, then resets it
only after each scheduler owner has discarded residual outbound sends,
relationships, distributed-spawn state, late-reply cleanup/quarantine,
name-monitor bindings, and off-VM channel-monitor artifacts. A later
activation changes the domain's wire projection without rewriting resident
pids.

## Process table responsibilities

`ProcessTable` is the lifecycle coordinator for its resident processes. Its
public surface covers:

- spawn and spawn-link, including configured process limits, defaults, and
  checked per-process pending-work constraints;
- local and routed sends;
- exact normal and dirty Rustler NIF local-pid delivery, including
  target/sender exit admission and trace-before-payload reservation/commit;
- link, unlink, monitor, demonitor, and exit propagation;
- local registered names and aliases;
- suspension, resume, hibernation, flags, and process introspection;
- receive timers and timer delivery;
- transport-neutral pending operations for distributed targets.

The selected C3 replacement and exact current entry points are tracked in the
[process ingress and control frontier inventory](../design/process/process-ingress-control-frontier-inventory.md).
ADR 0043 is the authority for joining PID allocation, pending-spawn admission,
table installation, directory and inbox publication, signal drain, timers,
native completion, inspection, migration, close, and teardown to one
generation-stamped PID and boxed resident lifecycle. The inventory maps that
contract to current entries and deletion owners. This scope continues to
describe current production behavior until those rows are integrated and their
bridges are deleted.

The table also owns a `TimerWheel` for its resident processes. Under the
current local-only residency policy, the process and its receive timer remain
on the same scheduler until close.

Process admission is VM-wide and inseparable from the PID-directory root shared
by sibling tables. A fresh reservation acquires one atomic `+P` slot, mints one
nonwrapping PID, and installs one private directory generation before it returns.
A genuine exit closes the published generation, removes the resident, publishes
`Dead`, and returns its slot. An older route pin may retain a weak tombstone but
cannot retain `+P`. The process-layer movement precursor retains that exact
generation but has no production scheduler consumer. Any later resident flight
must own the same cleanup transaction rather than leaving it to an independently
dropped PID token. Its successful destination installation must perform every
fallible preparation before an allocation-free resident-and-reservation
transfer disarms cleanup. `ProcessLimit` is the
checked nonzero value used by the embedding facade, while low-level `+P` and
daemon configuration update the same directory-owned ceiling through
`ProcessTable`. Independently constructed standalone tables receive separate
directory roots.

Native-only construction supplies the checked `ProcessLimit` and exact initial
`PendingWorkLimits` snapshot before the table is returned to its scheduler.
The fresh PID directory starts with the selected admission word, and the
defaults store starts at generation zero with the selected snapshot. No
post-construction setter or host-owned table borrow is needed. Live daemon and
VM-default updates remain the existing semantic operations after publication.

For an ordinary direct scheduler child, `reserve_direct_process` retains table
capacity before asking the directory for its joined reservation, then builds the
process privately. The move-only result keeps its exact table, private
generation cell, and `+P` slot until the scheduler has prepared the task and any
placement override.
This is narrower than `spawn_impl` and deliberately cannot represent a parent,
link, or pending BEAM spawn. Typed BEAM spawn remains the sole legitimate path
that publishes a `Created` child before its task exists, because its process
record already owns the complete detached `SpawnIntent`.

Off-VM calls to remote BEAM servers use one reference as both the reply alias
and the distribution monitor reference. The table keeps the request as one
pending record until the node driver establishes the monitor and sends the
request in that order. Reply or cancellation before establishment simply
removes the pending record. After establishment it queues connection-owned
demonitor cleanup. A terminal monitor exit or node-down consumes the reply
alias without sending a redundant demonitor.

Exit cleanup is two-sided. Removing a process must also release its registered
name and aliases, remove its joined directory generation (which clears both
liveness and route), unlink its peers, notify its monitors, and cancel or
invalidate pending timer state.
Keeping a pid in one of those shared registries after its lifecycle record is
gone is a correctness bug, not harmless stale metadata.

Remote monitor cleanup also distinguishes queued from published setup. If the
watcher exits while its monitor is still in the scheduler-local setup queue,
the table cancels that setup. Once a worker has handed setup to the node
coordinator, exit queues a demonitor behind it; the coordinator then establishes
and removes the connection half in FIFO order rather than leaving a phantom
remote watcher. The same lifecycle applies to `{Name, Node}` monitors. Their
pending entries retain the watched name for the distribution wire, while the
single typed `monitors_out` entry retains either the watched pid or the original
`{Name, Node}` object. Local registered-name entries also retain the pid resolved
at setup so cleanup can remove the target half without splitting routing and
semantic identity across parallel maps.

The target half publishes `monitors_in` and its optional registered-name claim
in one owner operation. Demonitor removes both in the matching operation. On
exit, pid and registered-name monitors both become ordinary `Signal::Down`
records, so name identity cannot bypass signal ordering, custom tags, priority,
alias deactivation, or the observer's final subscription check.

Inbound distributed monitor routing reports success only after the target
producer accepts the relationship signal. Directory absence or producer
closure returns routing control to the connection owner, which emits the typed
PID or registered-name `noproc` reply without publishing a false name binding.
An in-VM watcher instead receives its ordinary immediate `DOWN` through its
own exact delivery route.

Introspection requests follow the same lifecycle rule. Once the table accepts
a request, either the target serves it or exit cleanup supplies the dead-target
answer (`undefined`, or `false` for an old-code frame scan). A record in
`Exiting` remains present while cleanup unwinds but rejects new requests; it can
no longer run the interpreter slot that would serve them.

Every transition into `Exiting` or `Exited` first closes the process inbox's
cross-scheduler admission. An already-admitted NIF send owns a short-lived
reservation: exit waits for its payload commit (or reservation drop), while a
later send fails even if it retained a stale producer or directory entry. The
reservation releases the producer mutex while ordinary tracing runs, allowing
the target to be its own tracer while preserving trace-before-payload order.

`ProcessTable::exit_process` is the table-local cascade, not the complete VM
termination API. Public low-level consumers can use it when they own only a
table, but scheduler composition must terminate through `dreamvm-sched` so run
queue tasks, native routes, ports, ETS tables, resources, application policy,
and tracing are cleaned as well. The mutable table escape hatch means this is a
documented ownership rule rather than a type-system guarantee for custom
low-level runtimes.

## Inbox and signal ordering

`Inbox` is one arrival-ordered stream of messages and ordinary process signals.
Signals such as link, unlink, monitor, monitor-down, and exit remain typed until
the receiver drains them. A signal that becomes a visible BEAM message is
converted in its original queue slot, preserving its order relative to messages
that arrived before and after it.

An owner-resident deferred message uses the same rule. The inbox holds a small
placeholder while the process record owns the non-`Send` builder. Each
scheduler turn advances a bounded slice; completion replaces that exact slot,
including adjacent data and passive notifications. On-heap partial terms are GC
roots, while off-heap fragments remain outside the process root set. Exit drops
the builder with the process, and migration is refused while one is live.

Direct untrappable `kill` uses a small high-priority lane because it may preempt
the ordinary arrival stream. Other signals do not bypass older messages simply
because they are control operations.

Priority messages are the one deliberate exception, and they are additive: an
entry delivered under EEP-76 priority is inserted at the tail of the priority
prefix, ahead of ordinary traffic, while ordinary FIFO order is untouched. A
trapped exit or a monitor down qualifies when the receiver's own link or
monitor half was established with `[priority]`, or when the exit arrived through
an active priority alias. The two sources sit in different places, so exit
delivery takes the flag from its caller: the alias flag rides on the signal,
while the link flag is read out of the receiver's `priority_links` alongside
the link it belongs to. Every path that folds a signal into the mailbox reads
both.

Port-originated exits use the typed `Signal::PortExit` form. The receiver reads
its current `trap_exit` flag while draining that signal: trapping converts it in
place to `{'EXIT', Port, Reason}` with a reset sequence token, while a fatal
result returns to the scheduler for full teardown. A self-owner drain is armed
in the sending instruction, so no following bytecode can become observable
after a fatal `badsig`.

The inbox also owns selective-receive cursor bookkeeping, removal accounting,
and message roots needed by garbage collection. Sequence-trace intent travels
with each message entry; there is no parallel token queue whose indices can
drift from the messages it describes.

`Inbox::visit_roots_mut` is the only mutable GC-root seam for inbox storage. It
exhaustively destructures the inbox and every entry, visits the message and
token-label slots of on-heap entries, and returns a sealed fragment authority.
Off-heap entries and signals are classified in that same traversal. Its exact
message and root counts share the former message-count word, so O(1) capacity
planning adds no universal process-record word. The outer
`Process::split_gc_roots` similarly exhausts `Process`, `ProcessFlags`, the
active sequential-trace token, and `ProcessRareState` before exposing the heap,
inbox, and rare root-bearing fields to the scheduler. These are compile-time
owner-shape tripwires rather than runtime queue scans.

The scheduler consumes that one aggregate root count directly. During the
single mutable traversal, message slots fill the aggregate reservation from the
front and sequence-label slots fill it from the back; only the completed label
subrange is reversed to recover provider order. This keeps the inbox at one
O(1) count rather than adding separate message and label scans or hot fields.
The returned fragment authority is retained in the typed zero-root bundle for
the full collector borrow instead of being acknowledged and discarded during
enumeration.

`ProcessState` mints its detached-state, outbound-distribution, and timer
authorities only after exhaustively destructuring its own fields. The timer
wheel alone mints the timer authority. `ProcessTable` separately exhausts its
resident map, pending indexes, monitor tags, and slot-local flags, then
composes that table-detached proof with the already-complete state bundle.
Neither owner repeats the other's field pattern. These are compile-time
owner-shape tripwires rather than runtime queue scans.

Terms crossing a process-ownership or scheduler boundary must be detached from
the sender's movable heap. `OffHeapTerm`, `StagedEntry`, and the staged
sequence-token forms carry that ownership transition. Do not place a term that
still borrows the sender's heap into another process's inbox.

Spawn intents are another ownership boundary: the parent constructs their
arguments or error payload, but the child consumes them after the parent may
have collected. Every term-shaped spawn-intent payload is therefore an
`OffHeapTerm`, and callers must use the typed constructors rather than retain a
raw parent-owned `Term`.

### Selected term-boundary migration

The paragraphs above describe current production ownership. C1 slice 5b
replaces the signal carriers and resident mailbox schema atomically. Every
term-bearing field in `Signal`,
`StagedSignal`, `StagedEntry`, `StagedToken`, `CrossSchedSignal`, and their
reply cells uses move-only `DetachedTerm`, which is either a portable small
integer, atom, or nil, or a unique sealed Fragment root. This includes message
and alias payloads, exit, port-exit, and down reasons, system-task ids,
sequence-trace labels, introspection results, dictionary keys and values, and
request values. Identity-only pid, port, reference, and atom fields stay typed
as identities. `Signal::detach_payloads` and every signal-side `OffHeapTerm`
field are deleted in the same series.

The same V1a boundary covers the current fiber-side `OffHeapTerm` fields.
`FiberPark::MultiCall` owns accumulated replies and server-down reasons as
move-only `DetachedTerm` while parked. Re-parking moves the complete gather;
normal or timeout completion consumes its carriers through the resume builder,
and interruption, cancellation, process exit, replacement, or drop retires
every unconsumed carrier exactly once. `FiberDeliver::EvalReturn` owns an
`OwnedTerm`; `FiberDeliver::EvalRaised` owns its reason and stacktrace as
`OwnedTerm` beside the typed class. The next poll consumes the completion, and
cancellation, process exit, replacement, failed resume installation, or drop
releases its owned roots exactly once.

For cross-owner staging, the stable `InboxProducer` retains the queued V1a
carrier until drain or retirement. Slice 5b drain uses the receiver's
`TermBuilder` to produce exactly `Heap(ExecutionWord)`, an exact mutable
`RootInventory` slot. There is no dormant attached arm, ownership Boolean, or
parallel Fragment queue. Slice 5c may later select a heap-or-attached schema
only after complete major or explicit full trace, typed quiescence,
receiver-exit cleanup, retirement, reuse, current-main layout, and density
evidence. Slice 5b completes durable-holder correctness; sharing, integration,
adoption, attachment, and placement remain later policy only.
ADR 0043 does not require unrelated owner-local arrivals to enter or drain one
global staged stream; it requires per-sender-target FIFO and a causal transfer
fence when a path changes.

Slice 5a now proves the root side without changing this storage. Its
migration-only HRTB grant starts at the scheduler's existing exclusive
process, task, and heap split, then retains that split through one verified
execution-word visit. The paired RegionSet admission checks exact owner
identity and starting loci without embedding the owner in `ProcessHeap` or
converting a process holder. Those physical changes remain atomic in 5b; no
same-pid process convergence or mailbox schema change is pulled into 5a.

The historical Slice-4 attachment proof was never a 5b prerequisite and is
deleted; repository history retains it. No inbox, public constructor,
retirement, or reuse path exists for attachment. The
[resident-mailbox layout packet](../perf/experiments/term-resident-mailbox-layout.md)
is historical 5c evidence for a direct 16-byte candidate with 8-byte
alignment. Its proof-only attached locator is one external `ExecutionWord`
plus one nonzero proof slot generation; the complete historical common
entry measured 32 bytes with 8-byte alignment. ADR 0049 carries none of those
figures or the two-arm shape forward as a selection. Production mailboxes
remain unchanged, and Slice 5c must remeasure current main before choosing a
schema. A selected attachment must extend the neutral
`DescriptorSlotGeneration` law rather than carrying this proof generation
forward as a second clock.

Before any selected integration, the same packet measures the empty owner, one
attached root, tiny cons and tuple backings, first attachment-page allocation,
backing retained bytes, and pointer indirections. A favorable large-fragment
result cannot hide a per-message tiny-backing density cliff.

`RegionSetOwner` lives only inside `ProcessHeap`. It atomically replaces the
safe young and old vectors and old `HeapRegions` in C1 slice 5b. It is never an
additive field in `Process`, a `ProcessRareState` member, a scheduler side table,
or a PID-indexed table. `ProcessRareState` continues to hold the term-bearing
cold process fields enumerated by `RootInventory`, but never heap ownership.
During VM teardown, the owning scheduler drops each process and its
`ProcessHeap` while that scheduler's term-domain lease remains live.
`TermDomainState` coordinates closure but never owns, discovers, or projects
this process RegionSet. Its current proof-only guard accounting is historical
5c candidate evidence; production 5b carries no publication guard or guard
accounting. Under the temporary `term-heap-kernel-migration` selection, that
lease is now a real move-only scheduler field. The VM-wide environment seal
stops new admission, while a sibling's local drain and drop release only that
sibling's lease and cannot close a still-live scheduler set.

The process stores a `TrapFuture` only under the selected owned-completion
contract. The `Send` future returns a complete `OwnedTerm` or `OwnedException`,
or a `Send` resume recipe containing typed plain data and exact detached
resources. Scheduler re-entry gives the recipe a `ResumeContext` and
`TermBuilder`; no future may capture or return an execution word or borrowed
term handle.

The process's `MailboxAwaitState` owns one move-only `MailboxResumeRecipe` while
parked, beside identities, deadline, cleanup authority, and scan state. The
recipe contains no raw execution word or borrowed term handle, but may own typed
plain data and exact detached resources. Its root class has zero mutable
process-word roots; that does not make the state scalar-only or ownership-free.
Wake takes the complete state before match, timeout, or interruption consumes
the recipe. Cancellation and process exit take and drop it without invocation.
Await-install failure consumes and retires the candidate recipe exactly once,
returns a typed failure without the recipe, and leaves no parked owner. Builder
or destination-install failure rolls back unpublished allocations and releases
every acquired or untransferred resource exactly once. No terminal may both
invoke the recipe and drop it as unconsumed ownership.

Yielding BIF and deferred-message continuations remain process-owned and
non-`Send`. Their term-bearing state becomes exact resident execution-word
slots with an immutable declared count and one complete mutable enumeration.
They are not fragmented, hidden behind an opaque proof, or rejected. Slice 5b
also converts spawn, distribution, timers, sockets, native inboxes, ETS,
persistent terms, resource-retained state, VM settings, and every other
durable inventory owner to canonical Fragment or an exact named owner. C2
reuses those already-correct carriers only to optimize sharing, integration,
adoption, chunking, and placement; it converts no remaining holder.

### Cross-scheduler delivery

Every inbox can expose a stable `InboxProducer` for staged delivery. The shared
PID-directory backing stores one generation-stamped `ArrivalCell` for a local
pid in one of sixteen exact-key shards. The cell owns its lifecycle phase and,
in a multi-scheduler VM, the current scheduler home plus a producer installed
once and retained until final cell reclamation. `LiveSet` and the read-only
`InboxDirectory` are projections of that one record. Node and creation are
excluded because the root is already VM-local, which lets a wire-round-tripped
pid address the same cell after provenance classification.

Fresh reservation locks the pid's shard, rejects an occupied key, reserves map
capacity, assigns a nonwrapping directory generation, and inserts a private
`Reserved` cell before returning. The caller configures its eventual
`PendingSpawn` or `Active` phase and optional route while the cell remains
undiscoverable. After the local process record, pending-work index, inheritance,
and relationship state are ready, the infallible tail flips that exact cell to
its visible phase and commits `+P`. Dropping the reservation removes only its
private generation. A lookup therefore observes either no live record or the
complete published cell. Separate lookups remain observations rather than
lifecycle leases and must tolerate a racing exit.

The production directory lifecycle moves from `Reserved` through
`PendingSpawn`, `Active`, optional `Moving`, `Closing`, and `Dead`, followed by
exact reclamation and possible same-key reuse under a later generation.
`Closing` immediately removes live visibility and routing, retains the stable
producer, and permits one cleanup claim. A dropped claim leaves the cell
fail-closed and makes cleanup claimable again.
Producer sealing never waits under the shard or cell lock. The writer records
`Closing`, its exact source phase, and the claim under those locks, snapshots
the producer, releases the directory locks, drains admitted reservations, then
revalidates the exact pinned generation and claim before returning cleanup
authority. Exhaustion performs the same two-phase operation and accepts only
the exact `Closing` claim state or a concurrently completed exact `Dead` state.
Only resident cleanup publishes `Dead`. That transition replaces the map's
strong cell with a generation-matched weak tombstone while retaining a local
strong cleanup pin until after the shard lock is released.

Publishing `Dead` releases the VM's `+P` slot exactly once after resident
cleanup, independently of storage reclamation. Earlier route observations may
keep the dead generation and producer allocated, but do not consume process
admission. The old local key remains unavailable while its weak tombstone is in
the map. Dropping the last strong cell reference erases only the matching dead
generation; a later reservation can then reuse the key with a new nonwrapping
directory generation. Dropping the VM owner first is also safe because the
cell's directory back-reference is weak.

The same cell owns a nonwrapping `RouteEpoch` and exhaustive routed
`PendingSpawn`, `Active`, and `Moving` states. One coherent cell read returns an
immutable `ResolvedPidRoute`: its `ExactRouteKey` contains PID, directory
generation, and route epoch, while the resolution also carries the complete
state and pins the stable cell. That cell is the one hot-path `Arc` clone and
exposes its installed `InboxProducer` by reference. The visible fields remain
optimistic and grant no admission, resident, or movement authority.

The routing foundation re-resolves an observation and classifies its relation
to a fresh coherent read. An exact match is `Current`. A valid same-generation
and same-cell advance is `Superseded` and carries only the new optimistic
resolution needed for a bounded retry. This includes
`PendingSpawn -> Active` at the same epoch and a later `Active` route epoch.
Dead, replacement-generation, forged changed-producer, future-epoch,
invalid-phase, and unexpected-`Moving` observations remain distinct fail-closed
outcomes. An older epoch is rejected before retry; stale or corrupted identity
cannot be re-targeted.

`RoutedPidSignal` binds a PID-targeted scheduler record to that observation.
Its constructor rejects scheduler controls and target mismatches, but grants
no arrival, resident, wake, or movement authority. Production delivery uses a
separate typed lane carrying only exact-route wakes. Send, exit, link, unlink,
unlink acknowledgement, monitor, demonitor, monitor down, group-leader,
system-task, alias, and Rustler NIF delivery all check physical residency
first. A resident hit uses no shared route lookup. A resident miss performs
one coherent resolution, stages through that resolution's producer, and posts
one wake with the same observation only after admission succeeds.

The receiver re-resolves every exact wake. `Current` may apply only to the
physical resident owner. `Superseded` is restamped and reposted before any
resident action. Terminal classifications fail closed. Under local-only
residency, `MigrationOverride` describes static non-base initial placement and
there is no arrival-before-resident interval. The raw cross-scheduler lane still
carries scheduler and PID controls, timer access, inspection, and
external-completion wakes. Splitting or deleting those controls is later C3
work.

The crate-private `begin_migration` precursor consumes that complete resolution
rather than accepting a separately supplied PID or producer. It is not exported
through `PidDirectory` and carries no resident owner or transfer grant. It
revalidates the exact VM, PID, directory generation, epoch, source phase,
source, destination, and producer before changing either `PendingSpawn(e)` or
`Active(e)` to `Moving(e + 1)`. Destination activation and explicit source
restoration preserve the exact source phase at the selected home. Dropping the
precursor also restores that source phase and retains `+P`; it cannot declare a
resident or compatibility flight dead. Reaching the terminal route epoch
instead closes producer admission, changes the matching cell to an unclaimed
`Closing` that retains its honest source phase, clears its route, and returns
typed exhaustion. Resident cleanup must claim and finish that close before
`+P` is released. Neither route epochs nor directory generations wrap, so an
earlier observation can never become current again.

Every packed-state read uses one total decoder. It rejects zero epochs,
unassigned phase tags, reserved high bits, and inconsistent route presence,
producer, home, or moving-destination fields. Read-only facades fail closed on
an invalid cell, while authority-bearing route and activation methods return a
typed corrupt-state decline. No packed input reaches a partial phase decode or
panic path.

With `test-observability`, VM-shared lifecycle counters cover reservation,
publication, rollback, close begin and claim, dead publication, reclamation,
lookup-pin acquire and release, and generation and route exhaustion. A
stopped-worker snapshot scans the physical lifecycle buckets, admitted process
count, dead cell pins, and current cell and map-value layout. Conservation joins
the counters to those buckets: every reservation is published, rolled back, or
still reserved; every publication is live or closing; every close is dead or
still closing; every dead publication is reclaimed or still tombstoned; and
`+P` equals the admitted non-dead buckets. Lookup acquisitions cannot trail
releases.

The existing movement counters distinguish explicit destination activation,
explicit source restoration, and dropped-precursor abandonment. After movement
workers stop, exact accounting requires `begins = destination activations +
source restorations + abandonments`. Every abandonment contributes exactly one
source-restored, already-settled, or inconclusive observation. An old precursor
cannot release any generation's `+P` reservation. Counter overflow never wraps
or silently clamps. Saturation or corrupt-state abandonment sets sticky
inconclusive evidence, and conservation queries then return no result.

The bounded process-layer route-epoch race model is reproduced with:

```console
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-process \
  --test loom_pid_route_epoch
```

This model uses an `Arc` live entry, identity-only weak tombstone, lookup and
movement-flight pins, and an exact close claim. It covers competing close
claims, one-shot admission release, pin-gated reuse, phase-preserving pending
movement at destination, restoration and abandonment, terminal route
exhaustion, a movement flight retained across close with reuse racing its final
pin drop, zero-pin reclamation after shard unlock, and concurrent last-pin and
VM-owner drop. It does not claim that the scheduler handoff consumes the
precursor.

Deterministic tests exercise the production lifecycle directly. They cover a
zero-preexisting-pin close, cross-thread last-pin reclamation, dropped cleanup
ownership, same-key reuse, process-limit release while a dead cell remains
pinned, directory and route exhaustion for both visible source phases,
terminal home-update exhaustion, and a pin that outlives its VM owner.
Process-table coverage proves that a live resident or compatibility flight
survives precursor abandonment, sibling pins reject late delivery during table
teardown, compatibility-flight abandonment and route-exhausted installation
keep `Closing` plus `+P` until panicking process-owned cleanup finishes, and a
prepared NIF send can re-enter the same PID shard for tracing while ordinary
close or route exhaustion drains its reservation. Exit, halt, and teardown
retain the same destructor-order guarantee.

The scheduler has no `begin_migration` call site and has not adopted that
process-private precursor. The former split-record handoff and
`MigratingProcess` transaction are deleted. Exact delivery wakes remain safe
because they retain their observation and are reclassified at each receiver.
The precursor continues to model pending-spawn route phase preservation, but no
production resident movement consumes it. It does not replace the static
placement directory, join resident or run-lease ownership, assign the final
wake frontier, or consume owner-granted movement authority.

The inbox creates its producer lazily when a route is required, and the handle
then remains stable while the process remains on its admission table. The
`PidDirectory`
enables routes only for a scheduler set that needs cross-scheduler addressing
and returns an `InboxDirectory` with no mutation surface. A one-scheduler VM
still publishes the same liveness cell, but its route field remains empty and no
producer is created. An allocated but empty producer avoids its staging lock.
The separate sixteen-shard `MigrationOverride` remains a temporary static
placement bridge. Scheduler assembly writes it only when a resident's actual
initial home differs from the base resolver, and exit removes that entry.
Delivery consults it only after a physical resident miss; raw control routing
still uses its combined home resolver.

The current 64-bit Linux `ArrivalCell` value is 72 bytes with 8-byte alignment,
and the live-or-dead `PublicationEntry` map value is 16 bytes with 8-byte
alignment. The cell includes its directory generation, exact local key, weak
directory back-reference, once-installed producer slot, and locked lifecycle
state. A private safe packed word holds the `u32` route epoch, checked `u16`
home, lifecycle tag, and route-presence bit; separate compact fields hold the
destination during `Moving` and the exact visible source phase retained by
`Moving`, `Closing`, and `Dead`. Scheduler indices through 65,535 are accepted.
Fresh publication, route seeding, and `begin_migration` decline larger topology
inputs before route mutation; the temporary scheduler adapter asserts that its
already-assembled topology satisfies the same bound.

Those measurements exclude the cell's `Arc` control block and allocation and
the hash-map key, bucket, and control bytes, so they are not a process-density
result. The existing layout tournament measures the complete selected shadow
cell at 128 bytes with 64-byte alignment and records 10K and 100K population
shapes. The production hash-map precursor versus segmented target, allocator
overhead, and RSS slopes remain an explicit open density packet. The added
generation-safe reclamation fields are therefore recorded, not treated as free.

The [ArrivalIngress physical choice](../perf/runs/arrival-ingress-choice-2026-08-11.md)
selects a route mutex plus one lazy ingress-state mutex. The latter owns
admission, staged work, accepted and observed frontiers, wake state, admitted
NIF reservations, and begun owner batches. A move-only wake claim and queued
notice are prompts, and a queued-count atomic is only an optimistic hint.
Candidate B's packed wake word is rejected below the two-percent threshold and
does not reduce requested representation bytes. This is an external physical
decision, not production code. The current 72-byte `ArrivalCell` and lazy
`InboxProducer` remain authoritative until the direct cut also proves real
mailbox folding and OTP signal behavior, owner-batch panic recovery, the weak-
tombstone lifecycle, nonwrapping generations, and the `ResidentStore` join.
The N=1 owner-local path retains zero shared ingress work while an externally
installed ingress allocation must be reconciled by park, movement, close, and
transfer.

Directory lookup synchronizes through the same pid shard as liveness. Its
aggregate route count is a diagnostic sum across shard snapshots rather than a
publication barrier. Scheduler-set assembly fills a route for a process created
before wiring only through the joined directory's exact PID-and-generation,
one-shot transition. The process must already be live and route-less; foreign,
stale, or duplicate writes are rejected and cannot create liveness.

Every route that leaves a table also advances that table's source-owned
activity generation. The generation cells are cache-line-separated in the
shared `CrossSchedulerActivity` tracker, so active schedulers do not contend on
one VM-wide atomic. This accounting remains sequentially consistent because
the scheduler's applied-quiescence fence compares the complete source vector
before it can report a stable round.

`Inbox::pending_message_len` and `pending_signal_len` include entries still in
that outer staging buffer. A native process may also attach a generation-local
bridge tracker to its rare state. `Process::pending_*_len` combines these stores
for scheduler limits and typed introspection, while `Inbox::message_len`
remains the BEAM-visible inner mailbox depth.

### Pending-work limits

`PendingWorkLimit` is the checked finite domain for pending-message and
pending-signal caps: `1..=i64::MAX`. Unbounded policy is represented by
`None`, not by a sentinel inside the process layer. `PendingWorkLimits` is the
two-field value used both for VM defaults and process-local constraints (`None`
means unbounded in that layer).

Every scheduler table in a VM shares one `PendingWorkDefaultsStore`; separate VMs
receive separate stores. A process stores only finite local constraints in its
lazy rare state, so the ordinary unconstrained process pays no allocation.
Limits are numerically checked when constructed. Spawn admission remains
independent of the current VM defaults.

Each table caches the store's copied two-limit snapshot and compares a shared
generation at every effective-policy read. Configuration writes publish a new
snapshot and advance that generation, so the next read in every table refreshes
its cache. The ordinary scheduler path therefore avoids an `ArcSwap` guard
without weakening live configuration semantics.

VM defaults remain live, preserving the existing runtime configuration
semantics. Effective policy is the tighter of the current VM default and the
stored process constraints. A later VM-wide tightening therefore applies to
existing processes, while a later relaxation cannot erase a process's own
tighter choice. `ProcessSummary` reports both current pending counts and these
effective limits. Bytecode processes, fibers, Rust process hosts, and the
native-only kernel all enforce the same lookup. When both VM defaults are
unbounded and no resident process has local constraints, the scheduler skips
the process lookup. When defaults are unbounded but local constraints exist,
enforcement visits only those processes.

Same-scheduler delivery must reconcile older entries from the same
sender-target lane before appending a path-changing direct entry. It need not
drain remote staging from unrelated senders. A consuming transfer fence keeps
two sends from one sender ordered when the first crossed a scheduler boundary
and the second no longer does. Scheduler wake hints are separate from delivery:
an entry may be staged from any thread, but only the owning scheduler changes
lifecycle state and publishes runnable work. See ADRs 0022 and 0043.

An operation that promises to scrub a process signal must likewise fold the
outer producer before scanning the scheduler-owned inbox.
`demonitor(Ref, [flush])` relies on this rule so a monitor message already
staged by a sibling cannot evade the flush and reappear on the observer's next
receive. The mailbox match is OTP's `{_, Ref, _, _, _}`, not an atom-tag check,
because `monitor/3` may replace `'DOWN'` with a custom `{tag, Tag}` value. This
mirrors OTP's zero-time flush receive fetching its public signal queue before
it decides that no matching message exists.

Cross-scheduler relationship admission is serialized with target exit through
the inbox producer. An operation admitted first is handled by exit cleanup in
arrival order; if exit closes admission first, link reports `noproc` and
monitor produces a `noproc` DOWN. A cloned producer therefore cannot publish a
relationship after its process has become unreachable. Exit cleanup mirrors
OTP's handling of queued link, unlink, unlink-ack, monitor, and demonitor
operations: queued link and monitor setup report `noproc`, unlink receives its
correlated ack, and teardown records are released. This keeps a fatal signal
ahead of those operations from losing their terminal result or reordering an
unlink handshake.

Immediate pid-monitor completion uses one mailbox/wakeup/trace path with an
explicit reason. An absent local pid resolves as `noproc`. A source-erased pid
whose node atom equals the current wire node, but whose creation differs, is a
stale local incarnation and also resolves as `noproc`. A genuinely remote pid
which a push-only host monitor cannot route because distribution is unavailable
resolves as `noconnection`. Neither terminal arm publishes monitor bookkeeping,
and both use the same owner-routed delivery path for fixed-resident processes.

A table-local link is different: while both process records are resident under
one mutable owner, the table installs both halves atomically and does not also
queue a duplicate receiver-side link operation. Routed links use the ordered
signal path because the target record belongs to another scheduler.

## Lifecycle and wakeups

`ProcessStatus` describes whether a process is new, runnable, running, waiting,
trap-waiting, hibernated, suspended, exiting, or exited. Status alone is not a
run queue.

A BEAM child admitted through the typed spawn path is temporarily
`Created/PendingSpawn`: its process record owns exactly one detached
`SpawnIntent`, but no scheduler task exists yet. Wake and introspection work
remain pending in this state. The spawn-intent drain consumes the intent,
installs the task parked, only then changes the process to `Runnable`, and
publishes its run-queue seat last. Failed MFA, badarity, and badfun intents
instead consume the ordinary close path once.

An ordinary direct scheduler child is different. Its temporary `Created` state
is private inside `ReservedProcess`, carries no `SpawnIntent`, and is never a
public pre-task lifecycle state. The scheduler resolves the entry and prepares
all typed capacity before this reservation can publish `Runnable`.

Whenever an operation changes a process to `Runnable`, it must also make that
transition visible to the scheduler. Table methods either return a classified
send result or append to the pending-wakeup queue; the scheduler consumes that
result and enqueues exactly one runnable entry.

Ordinary arrivals use `Process::wake_eligible()`:

- a BEAM process waiting in `receive` may wake for an arrival;
- a native mailbox await or fiber park may opt into mailbox wakeups;
- a process parked on unrelated asynchronous I/O must not wake merely because
  a message arrived;
- suspended, exiting, and exited processes are not made runnable by ordinary
  mailbox traffic.

An arrival that does not wake a process is still delivered when its semantics
require delivery. Wake eligibility controls scheduling, not whether the inbox
keeps the entry.

An explicit suspend covers a process already parked in a plain BEAM receive.
On the first total hold, `ProcessTable::suspend_target` and the call-scoped
`ResidentOps` semantic callback project `Waiting` to `Suspended`. Messages
continue to enter the inbox in arrival order, but cannot publish a wake while
the hold remains. Nested holds from the same or different suspenders keep that
status; the last matching resume changes it to `Runnable` and publishes one
pending wake. `TrapWaiting` and `Hibernated` remain outside this projection
because each owns a distinct continuation protocol.

The future direct-store implementation has the same exact obligation.
`LeaseResidentBackend::suspend_target` must include `Waiting` beside
`Created`, `Runnable`, and `Running` on the first total hold, set `Suspended`,
and return the parked peer disposition. It must retain ordered mailbox
delivery without queue membership until the last resume, then publish exactly
one runnable wake. This is a resident-state and queue-membership rule only; it
grants no movement, home selection, migration, or steal authority.

Receive timers remain an ADDRESS gap. OTP pauses the process timer and BIF
timers for each active suspend monitor, then restores their saved remaining
duration when that monitor is released. The current table keeps the receive
timer's absolute deadline running under `Suspended`, so this scope claims
plain parked-receive parity only.

Suspension holds execution, not signal admission or signal law. The table
keeps accepting the full signal stream for a `Suspended` resident: exits,
DOWNs, relationship changes, and system tasks all enter the unified inbox in
arrival order. `accept_system_task` records the pending GC or code-check
request on the process and arms the table-global self-system-task one-shot
exactly as it does for a running target; the owning scheduler's parked
signal service consumes that one-shot when it serves the request off-slot,
so the flag never leaks to another resident. The scheduler-side contract
(arrival-order conversion for trappable signals, immediate death on an
untrappable exit, owner-local system-task service against the saved task's
complete roots, and no wake publication while held) is stated in
`docs/crates/dreamvm-sched.md` and binds any future resident backend.

## Selective receive from Rust

Native selective receive is represented by `MailboxAwaitState` on the owning
`Process`, following ADR 0031. Rust code describes the references it is waiting
for and an optional deadline; it does not install an arbitrary Rust predicate
inside the scheduler's inbox path.

The state keeps a scan watermark and a removal counter. Appending messages can
continue from the watermark. A removal conservatively restarts the scan because
physical inbox indices may have shifted. Resolution removes the matching entry,
cancels or invalidates the timer, clears the await state, and returns the term
through the normal native continuation path.

This shape preserves scheduler ownership and makes cancellation, migration,
timeouts, and garbage-collection roots explicit.

## Registries and liveness

Registered names, aliases, and liveness are shared across scheduler tables in
one VM.

`NameRegistry` maintains both name-to-target and target-to-name mappings so the
one-name-per-live-target rule is checked and exit cleanup can remove the reverse
entry. A registered target may be a process or a port. Process registration
uses the same observable-liveness boundary as process introspection: absent,
`Exiting`, `Exited`, and queued-fatal-exit targets are rejected before the
shared registry is changed.

`AliasRegistry` distinguishes process aliases from native completion aliases.
The latter carry a type-erased, non-blocking completion sender so a native
operation can resolve through the same alias-shaped protocol without adding an
async-runtime dependency to this crate.

Alias keys use a validated local-reference key derived from an Internal
reference in the VM's domain. An exact-current source-erased wire reference is
classified into that domain before it reaches the registry; stale, foreign,
and mismatched-domain references cannot resolve local alias rights. The
reference exposed to BEAM code and distribution projects its current public
node identity only at that outward boundary.

`LiveSet` is the read-heavy liveness facade used when a caller needs to
distinguish a live local pid from a stale or remote one without borrowing every
sibling table. It is not a second owner of a process. Its snapshot operation
supports VM-wide fan-out such as code purge, and it is the source every
enumeration BIF answers from: a question phrased about the node
(`erlang:processes/0`, the `processes_iterator/0` batch,
`erlang:system_info(process_count)`) must not be answered from one scheduler's
resident records, which would return a plausible list that silently omits
every process homed on a sibling. The shared publication shards are
read sequentially: a process alive for the whole walk is included, while
lifecycle races are resolved again when the owning scheduler admits the per-
process request. Hard purge also uses per-pid membership as its terminal
barrier: a victim leaves the set only when exit cleanup has reaped its
lifecycle record. This lets the purger wait without sharing process records or
blocking a scheduler thread.

Every shared lock in this crate guards a critical section that only performs
plain container operations: the name and alias registries, the joined process-
publication shards, the cross-scheduler staging mutex, and the spawn-defaults
writer. A poisoned guard is therefore recovered with
`PoisonError::into_inner` and the operation proceeds, per the "Mutex poisoning"
section of `resilience.md`. None of them panics on poison: these locks are
acquired by every scheduler, so resolving one with `unwrap` would re-raise a
contained BIF or native-process panic on whichever scheduler or reactor thread
arrived next, turning one process-level `rust_panic` into a permanent VM-wide
failure. The spawn-defaults writer qualifies for the same treatment despite
taking a caller closure, because the closure mutates a local clone and
publication is a single store after it returns; the guarded value cannot be
left torn.

## Distribution boundary

This crate models local effects and the process-facing half of distributed
operations. `PendingDistSend`, `PendingDistLink`, `PendingDistMonitor`, and the
other pending distribution values describe work that a higher layer must put on
a connection or route to another node.

Wire framing, connection ownership, cookies, transport I/O, and node admission
belong above this layer. A `ProcessTable` may decide that a target is remote and
emit a typed pending operation; it must not open a socket or block on transport
work.

A dying process's active sequential-trace token is captured on the exit path,
with the serial bump OTP applies when it generates an exit signal, and parked
on the pending link-exit value alongside the reason. The connection layer puts
it on the reverse link-death frames; nothing else on the exit path carries it.
Both the reason and the token are detached off-heap, because the driver encodes
them after the dying process's arena is gone.

The same rule applies to an outbound `PendingDistSend`. Its constructor accepts
an already detached message and detaches the sequential-trace label before the
operation enters the table-global queue. The node driver can therefore claim a
pending send after the sender collects without retaining a word into the
sender's movable heap.

A delayed distributed-spawn link outcome follows the same ownership rule. Its
exit reason is an `OffHeapTerm`, because an abandoned request or a requester
exit can leave the action queued after the producing process heap collects or
disappears. The node driver consumes that existing detached owner directly; it
does not defer the detach until the queue is drained.

Sequential-trace serial state follows OTP's split representation. The
process-local clock and last-count live in the lazy cold-state cluster and stay
with the process on its admission scheduler; `SeqTraceToken` carries only the
latest event/wire snapshot. A send increments the clock without moving the
last-count, a receive installs the arriving snapshot unchanged while updating
the counters beneath it, and spawn inheritance seeds both child counters from
the inherited Serial. Clearing one process's token preserves its counters;
VM-wide reset clears the counters and queued message tokens as a single table
operation.

Inbound distribution links and monitors remain queued signals until the local
target handles them. If target exit wins first, the table emits an exact
pending `noproc` outcome for that pair or reference. The node driver retires
those connection records before it fans the target's actual exit reason out to
relationships that were already established.

A linked or monitored distributed spawn can still reply after its requester
exits or abandons the request. Sibling tables share one bounded cleanup
registry for that interval. Existing entries are never evicted or expired. If
the VM-wide `DistributedSpawnCleanupLimit` is full, the registry quarantines
the peer which owns the new relationship; the connection driver tears it down,
and ordinary node-down processing resolves the remote link or monitor. The
default budget is 4,096 entries and runtime assembly may select a smaller
checked non-zero value before work begins. In a scheduler set, the reconnect
fence remains armed until every scheduler home has applied its node-down shard.
Applying node-down always retires pending reply ownership, even when atom
admission prevents DREAM from constructing the local `noconnection` message.
Pending reply ownership stays with its requester on the admission scheduler.
The reconnect fence remains armed until every scheduler home has observed
node-down, closing the ordering window between distribution ingress and the
owner-local process state.

An inbound distributed spawn request is validated against a closed set of
options before any child exists. Accepting an option means honouring it, so an
option list carrying anything outside that set (including an improper list, and
including the initiator-local reply options that only mean something at the
requester) is refused as `badopt` and creates nothing. A refusal is an answer,
not a fault: the connection is unaffected, and the caller sends the peer a spawn
reply naming the refusal. `{scheduler, N}` is range-checked against the number
of scheduler siblings wired into the table and then dropped, because scheduler
placement is decided above this layer; every other accepted option reaches the
child's spawn options.

An initiator-side spawn reply reaches process ownership as one typed result:
accepted replies carry the remote child pid, while refused replies carry only
their error reason. Relationship confirmation bits can therefore install a
link or monitor only when a child exists; a refusal has no placeholder pid or
parallel success flag that can contradict its payload.

Locally minted identities retain their VM domain across copies, detached
storage, later resident movement, and wire projection. Source-erased inbound
values classify as local only on an exact current node-and-creation match;
known-source cross-VM movement remains External even if visible fields happen
to match.

## Rust extension points

The scheduler installs the dependencies that require higher layers:

- export lookup for spawn and apply decisions;
- target-aware trace-dialect validation before trace-pattern publication;
- native spawning support;
- receive tracing;
- sibling-scheduler delivery and wake routing;
- shared registries and the inbox directory.

Native spawning support currently occupies one erased slot in `ProcessTable`,
but only the layer-7 scheduler installs or replaces it. Higher runtime layers
construct the concrete adapter and hand it to that scheduler boundary; they do
not receive the table setter. `ResidentOps` remains the semantic lookup and
request surface used by BIF dispatch. The resident-store switch relocates the
sole backing slot rather than adding a second installation path.

Trace-pattern validation uses a separate synchronous function capability in
the same table and `ResidentOps` boundary. Runtime assembly installs the sole
`dreamvm-ets` compiler wrapper on the primary scheduler and copies that
capability to siblings. Standalone tables have no compiler authority and
therefore cannot publish nonempty trace match-spec source. The capability
carries Call, Send, or Receive so the compiler, rather than the process layer,
owns OTP's target-specific form permissions.

The trace code barrier is the post-publication companion capability: runtime
assembly installs the VM's code-generation bump, and a successful
`trace_pattern` publication invokes it so native code compiled before the
mutation re-validates instead of running blind to the new pattern. Standalone
tables carry no barrier, matching their lack of generated code.

`ProcessBifRegistration` is the process-aware BIF inventory used by
`#[bif(..., wants_process)]`. It gives a BIF the caller pid and one exclusive,
call-scoped `ResidentOps` capability. That capability exposes semantic effects
and owned observations, not `Process`, `ProcessTable`, resident collections,
timers, pending maps, queue membership, home or route handles, or a dereference
back to storage. It is neither `Send` nor `Sync`, and no borrowed resident can
escape the call. The current table remains its sole implementation; this is an
authority cut, not a second resident backend. When the scheduler supplies a
current resident, both the table bind and scoped callback constructor validate
that its pid and key resolve to the same exact VM-local backend row before the
capability can use the self fast path. A source-erased or external pid with
wire-equal visible fields never gains current-resident authority. Its
`BifCostModel` travels into the compact runtime slot and is evaluated against
the live arguments. Its cold `BifCostMetadata` travels with the registration
for audit and calibration, but is intentionally discarded when the runtime
builds that slot. The registration also keeps the declaring Cargo package and
Rust module path as cold executable-census evidence.

The selected C3 storage switch keeps concrete `ResidentOps<'scope>` at layer 6.
This crate now owns its exhaustive private semantic backend and the safe,
doc-hidden higher-ranked callback constructor that is the only cross-crate
construction surface. Every `ResidentOps` method uses that one shape. The sole
production population remains `ProcessTable`, which implements the private
backend directly so the returning table bind stays source-compatible during
the direct storage cut. The inactive callback path borrows a typed function table and a
caller context on the stack, then runs a continuation with `&mut ResidentOps`
for one fresh scope. Scheduler composition will populate those callbacks from a
scoped `&mut RunLease`; the higher-ranked scope already prevents the facade,
callbacks, or lease-derived references from escaping. The mechanism has one
intentional private vtable dispatch. Its shared pre-scope validation rejects a
foreign VM, absent key, or mismatched pid and key before any continuation runs.
It has no public backend trait, selector, unsafe erased pointer, per-call
allocation, or retained backend state.

The current table-backed population path is only the production cutover
adapter. It and all production `ResidentOps::bind(ProcessTable, ...)` sites
must disappear in the same direct switch. Concrete `ResidentStore`,
`ResidentBody`, queue membership, `RunLease`, and quiescence types belong
exclusively to `dreamvm-sched` at layer 7.

The scheduler-facing native-host drive boundary also stops accepting
`&mut ProcessTable`. It receives concrete `&mut ResidentOps` only for the
host's current lease scope. This crate retains the lower semantic operations
needed by that facade, not a raw lifecycle or storage escape.

The same boundary covers the two nonresident scheduler surfaces, the NIF
resource callback environment and the file-device bridge, neither of which
holds a kernel or drives a slice. A resource destructor's send is a distinct
owner operation from a process-bound NIF send: OTP runs destructors in a
no-process environment, so target admission is identical while there is no
caller-liveness question and no sender trace. Seating an already reserved
runtime mailbox is likewise an owner operation, because the process record is
built from spawn defaults and an identity domain the caller cannot reach. The
table installs the reserved process directly; a store-backed owner joins the
armed private reservation to a runtime candidate and publishes the pid only
after its slot is installed, so a failed seat leaves no discoverable pid.

The current table-backed operation atomically takes one native mailbox message
and its inline three-state sequential-trace token under one resident borrow.
The native host semantic adapter applies preserve, reset, or install semantics
and any BEAM receive event through that same capability. Scheduler host
driving, file-device delivery, and native-only and BEAM fiber receive-any each
bind once with no current-resident cache or allocation. The latter callers end
the bind before deadline inspection or wake and park mutation. Exact lease
provenance remains part of the boxed-resident switch.

Its owned `ProcessSummary` operation is the only cross-crate live per-process
summary surface. Both off-VM query consumers bind that operation after routing
to the resident owner; the underlying table projection remains crate-private.
Both off-VM `IsProcessAlive` consumers likewise enter the existing semantic
operation only for a PID classified as local. The BEAM owner retains its
conservative `true` answer for a nonlocal PID, while the native-only owner
retains `false`; neither constructs `ResidentOps` for that branch. A local
answer still performs one resident-map probe through the current table-backed
implementation. The exact directory lifecycle observation, query generation,
and reply terminal remain part of the later `ArrivalCell` cutover; this packet
does not mint an inspection or run lease.
Boot-time native registration validation also consumes the scheduler's
existing owned resident-PID snapshot to select a protected ETS caller. The
scheduler ends its lexical `ResidentOps` bind before host runtime reads atom or
ETS state. That one pre-readiness operation transiently clones one PID per
local resident and retains none. `ResidentOps` adds no storage, cache, or
shared lookup state.
Live break-menu process listings use the same cold semantic capture. Each
scheduler contribution binds `ResidentOps` once under exclusive scheduler
ownership, captures the existing owned PID and `ProcessSnapshot` collections,
ends resident authority, and only then resolves current functions from the
task pool. Proc-info, process-killer, and multipart fanout retain their prior
two-pass observation and output behavior. `resident_pids` adds one transient
`Vec<Pid>` bounded by the local resident count before the existing `HashMap`;
the cold request retains neither collection and adds no scheduler-loop work or
resident state. This is not a stopped snapshot or completion of the later
inspection lease.

Keep new extension points typed and non-blocking. A callback that performs I/O,
blocks a scheduler thread, or retains a mutable process reference after the
call returns belongs in a runtime adapter or a queued effect, not in this
layer.

## Performance-sensitive shapes

The common process and message paths deliberately avoid paying for uncommon
features:

- `ProcessRareState` groups cold collections behind one lazy allocation.
- Rare signal payloads and sequence tokens are boxed so the ordinary inbox
  entry remains small.
- `InboxProducer` is created on first route publication; an empty producer
  avoids its staging lock. A single-scheduler runtime uses the same stable
  liveness cells with empty route fields and does not construct the read-only
  inbox facade. Exact route lookup clones the cell once and borrows its producer,
  avoiding a second reference-count operation. The separate sixteen-shard
  `MigrationOverride` remains a static non-base-placement compatibility bridge
  and is not touched by same-owner delivery.
- Resident lookup packs a local pid's id and serial into the private
  `PackedLocalPidKey` u64 and uses an identity hasher; the node component has
  already been checked before that hot lookup. The public cached
  `LocalPidKey` additionally retains the validating `VmIdentityDomain` and is
  not this map coordinate. The future scheduler-owned resident store uses its
  own private packed `ResidentKey` only after validating the complete pid
  against the store's domain.
- `LiveSet` and `InboxDirectory` project one stable cell per reserved or
  published generation. `Dead` retains only a weak map value while exact pins
  exist. This removes duplicate liveness and route maps and their half-state
  window from fresh spawn and exit.
- `SpawnDefaultsStore` publishes immutable snapshots and caches them per thread
  by store identity and generation.

These are current representation constraints, not promises that callers may
depend on exact byte sizes. Changes should be measured with the
`spawn_footprint`, `send_envelope`, `inbox_recv`, and `live_set_contains`
benchmarks. Unsafe alternatives remain subject to ADR 0009.

The nondefault `test-observability` feature adds plain counters to each
`ProcessTable` and VM-shared lifecycle and movement counters to `PidDirectory`.
A runtime owner snapshots or takes table counters on the caller thread only
after its drive loop stops, then merges stopped sibling snapshots. Directory
snapshots likewise scan physical buckets only after lifecycle workers stop;
their counters remain load-tolerant while workers run.
`ProcessAuthoritySnapshot` complements the message counters at two physical
boundaries. `LocalPidMap` counts every immutable and mutable resident-map
probe, including both keys in a disjoint mutable lookup, and classifies map
hits rather than inferring them from a later delivery result.
`CrossSchedOutbox` counts accepted staged-delivery commits, initial exact wake
posts, and receiver-classified reposts. A stopped source conserves one initial
exact wake for every accepted staged delivery. Reposts are separate because
they represent receiver classification, not a second delivery. Counter
saturation is sticky within the observation interval and through stopped
snapshot merges. Precision loss makes the conservation query return no result
instead of accepting clamped equality. The shared
`CrossSchedulerActivity` counts generation advances at its own `record`
authority because both process and host routes use it. The typed record carries
a route epoch, but the runtime still has no production monotonic arrival-to-
drain wake sequence. The selected future sequence lives in one mutex cohort;
Tokio notification permits and pool queue membership still provide current
idempotence above this layer.

The local-delivery attempt contract covers `ProcessTable::send`, a terminal
resident fast-user-send decision, and a resolved local target entering the
shared routed-send seam. Every such attempt has exactly one outcome:

- `resident_admissions` means the resident table accepted the message or its
  I/O reply slot;
- `transfer_handoffs` means a channel or stable route producer accepted
  the transfer; and
- `dead_target_drops` means the concrete local target was absent.

`transfer_handoffs` does not claim that another scheduler completed delivery.
The process layer cannot truthfully expose an end-to-end completion counter:
a producer handoff, scheduler-channel handoff, and queued distributed send all
return before their distinct owners finish. Actual resident mailbox enqueues
and I/O reply interceptions are separate counters. Mailbox enqueues carry the
target's exact lifecycle-state bucket, with mailbox-eligible and ordinary I/O
trap waits separated. Payload `copy_into`, live sequence-token label
`copy_into`, and `OffHeapTerm::detach` calls are counted only at the observed
send-path call sites that actually invoke them. The counters do not inspect
term contents or infer scheduler placement.

Alias replies have a separate two-stage contract because sender resolution is
not mailbox admission. After a live alias resolves, the sender classifies one
staging attempt as resident admission, producer transfer, or dead-owner drop.
The receiver later revalidates the alias in arrival order and classifies that
attempt as conversion or inactive-alias drop. These invariants therefore hold
for every stopped aggregate:

- alias staging attempts equal resident stages plus transfer stages plus
  dead-owner drops;
- receiver revalidations equal conversions plus conversion drops; and
- conversion copies equal conversions because each accepted signal performs
  one receiver-home payload copy before mailbox admission.

The alias copy counters also record structural heap words. Signal-detach calls
exist only with `unsafe-arena`, matching the physical detach boundary. Receiver
conversion always calls `Term::copy_into`; the snapshot collector implements
that ownership transfer as a clone. Monitor setup and accepted demonitor
operations, successful alias registration and removal, and receive-after timer
arm and cancellation counts expose the surrounding `gen:call` lifecycle.

Selective-receive scan, hit, and removal counters cover both typed bytecode and
process-aware JIT helpers. Hidden macros inherit the process crate's feature
decision, so an ordinary interpreter build expands those observation points to
nothing. Together these domains support matched `gen_server` ladders without
requiring a quiet host: infinite-timeout `call`, alias-based request waiting,
and finite-timeout call differ by exact monitor, alias, and timer work rather
than wall-clock inference.

## Feature flags

- `fault-inject` enables test hooks used to force narrow race windows. It is not
  a production behavior switch.
- `test-observability` enables the stopped-table process/message and physical
  authority counters used by matched diagnostic runs. It also forwards the
  shared migration-override observer from `dreamvm-resources`. It is off by
  default and erases the counter fields and record operations from ordinary
  builds.
- `unsafe-arena` forwards the opt-in arena features used by the GC, mailbox,
  and error layers and permits the corresponding local copy boundary. It is off
  by default and must not change public semantics.

Without `unsafe-arena`, the crate forbids unsafe Rust.

## Known limitations

- System-task request priority is validated, but DREAM does not yet maintain
  OTP's separate per-priority system-task queues. Requests retain arrival order
  in the target's signal stream. Garbage-collection replies are emitted only
  after the scheduler completes and accounts for the collection;
  `check_process_code` reuses the target-owned old-generation frame scanner.
  Lifecycle-only processes use the scheduler's native signal drain. A plain
  runtime helper is collected before `true`. A Rust host or native fiber owns
  opaque user execution state that the collector cannot enumerate, so an
  explicit GC request currently replies `false` rather than asserting that
  state is root-free. Their lack of BEAM frames makes a code check `false`.
- `async_dist` and `sensitive` process flags are stored and reported but do not
  yet apply their OTP runtime behavior.
- `min_heap_size` sets initial capacity and is reported through process flags,
  but garbage collection does not yet enforce it as a continuing post-GC heap
  floor.
- The in-process runtime is not a hostile-tenant isolation boundary. Process
  ownership and per-VM registries prevent accidental state sharing; they do not
  sandbox native code or malicious bytecode.

## Verification

Crate tests cover pid allocation, spawn defaults and flags, pending-work limit
bounds and composition, lifecycle cleanup, links, monitors, aliases, registered
names, liveness, signal classification, arrival ordering, selective receive,
staged delivery, timers, and distribution handoff values. Each
module with a shared lock also has a test that poisons it from a panicking
thread and then drives the structure from the survivor.

`tests/offheap_msg_fragment.rs` exercises message roots in both safe and
`unsafe-arena` configurations. The process oracle in `tests/oracle.rs` uses
committed cases; entries with executable OTP expressions are regenerated with
`cargo xtask gen-process-oracle`, while explicitly documented status cases are
checked against pinned OTP source. Higher-level scheduler tests verify actual
draining, waking, fixed residency, and `.beam` execution.

Useful focused commands are:

```bash
cargo test -p dreamvm-process --doc
cargo test -p dreamvm-process
cargo test -p dreamvm-process --features unsafe-arena
```

Run `just gate` before committing workspace changes. The full release path is
`just preflight`.

## Runtime and dependencies

`dreamvm-process` is sans-I/O and has no Tokio dependency. Synchronization is
limited to the shared registries, atomics, and staged-delivery structures
needed by sibling scheduler owners. Async runtimes, transport drivers, run
queues, and interpreter execution stay above this layer, following ADR 0002.
