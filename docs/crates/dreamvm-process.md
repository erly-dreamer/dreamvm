# dreamvm-process

`dreamvm-process` owns process lifecycle semantics: spawning, message delivery,
links, monitors, exits, names, aliases, timers, suspension and hibernation.
Ordinary scheduling retains each resident's current home. Explicit scheduler
binding and offline-home evacuation use fenced owner transfer.

Layer: 6 (`crates/xtask/src/main.rs::layer_map`). This crate is sans-I/O, has
no Tokio dependency and forbids unsafe Rust in every composition.
`dreamvm-interp` owns instruction execution; `dreamvm-sched` owns resident
storage, execution loans, run queues and scheduling. Transport drivers and
host I/O remain above this layer.

## State and resident ownership

Production `ProcessKernel` owns one resident-independent `ProcessState` beside
the scheduler's `ResidentStore`. The Store owns complete resident bodies and
mutates them through exact scoped visits or `RunLease`. `ProcessTable` is the
standalone reference backend for process semantics, not a production scheduler
shard or an alternative runtime authority.

`ProcessState` owns VM-shared identities and directory access, names, aliases,
spawn/pending-work defaults, timers, outbound distribution work, routing and
typed higher-layer capabilities. Its methods cannot seat, visit, close or
publish residents. `Process` owns lifecycle status, hot flags (with rare flags
lazily boxed on first non-default mutation), inbox, receive metadata,
dictionary custody, and optional rare state (with common links, monitors, and
sequential-trace counters separated from ultra-cold system, introspection, and
suspend holders). The sole `ProcessHeap` is co-seated with that record, not a
field of `Process`, rare state, a PID side table or the term domain.

`ProcessAdmission` retains the still-private lifecycle record and its exact
heap as one cohort. `RuntimeResidentCandidate` and `RuntimePidPublication`
join PID generation, capacity, initial route and physical seating. Publication
installs the unique generation claim in the resident before effects become
visible. A rejected publication preserves source custody and rolls back its
private PID and process-limit reservation. A caller cannot publish a process
while dropping or substituting its heap.

`ResidentOwner` joins state and scoped resident visits. `ResidentOps` is the
semantic facade used by runtime consumers; it exposes neither `&mut Process`
nor a mutable scheduler table. Exact-current operations bind the actual
VM-qualified current resident before running, while peer operations retain
lookup qualification. The callback binding checks the original process address
and VM domain once. The facade holds the exclusive original `Process` borrow
and lends short borrows to resident-dependent callbacks alongside the disjoint
lease and Store metadata. Ordinary Rust borrowing releases them on unwind.
The standalone `ProcessTable` remains
unleased and resolves explicit target PIDs. `ProcessTermContext` lends the
same exclusive heap through an unwind-safe `Cell` holding a typed reborrow of the exact
`ProcessTermScope`; its guard restores the scope during unwinding. The nested
scope shares the parent's segment and qualification state. Fitting relationship
calls can consume an already-open current scope through the same effect
backend; refusing that effect retains its original invocation and result. An interior
interpreter burst borrows that same scope once; its original lender is restored
before cold dispatch, collection or handoff. Actual domain admission remains
lazy at the first qualified read. Higher-ranked
readers prevent term views from escaping, so no read or construction
capability survives mutation, collection or handoff. The executing resident's
`ResidentSlotRequests` keeps preemptible GC/system one-shots separate from
required inbox-prefix service.
`ResidentOps` reads that state without a per-instruction backend callback.

Common exit/halt walks return a move-only `ResidentRetirement`, joining PID and
exact directory close claim. The physical owner consumes it through the real
row or lease. Production termination must use the kernel's composite close,
which also revokes resources, ports, ETS, native routes and attachments.
`check-process-exit-callers` guards this boundary. Standalone
`ProcessTable::exit_process` is not a scheduler termination API.

The [ingress and control design](../design/process/process-ingress-control-frontier-inventory.md)
owns the detailed producer/consumer map. The
[process contract](../design/process/rust-beam-process-convergence.md) owns
same-pid execution across Rust and BEAM, and the
[mailbox design](../design/process/process-home-mailbox.md) owns native receive.
Native mailbox and send detachment advance under the caller's bounded service
allowance, retain the selected source across turns and report physical work even
on refusal. Running native sends keep their source in the Process through exact
destination acceptance and copy settlement. Cancellation strips its root and
continuation authority before retiring its remaining owners outside the lease.
Signal folding still revalidates the selected mailbox entry before each turn.

## PID lifecycle and transfer

The VM-qualified directory joins admission, liveness and route publication,
mirroring active and pending-spawn routes in a lock-free atomic snapshot inside
the fixed-size arrival cell while serializing mutations under its state lock.
Its lifecycle progresses through Reserved, PendingSpawn, Active, optional
Moving, Closing and Dead, followed by exact reclamation. Directory generation,
route epoch and controller claims do not wrap. Matching numeric PID, home or
epoch does not substitute for original directory provenance. Corrupt route
states fail closed; topology beyond scheduler index 65,535 rejects before
route mutation.

Closing immediately removes live visibility and routing and seals ingress.
One cleanup claimant retains the generation and process-limit charge until
resident destruction completes. Dead cells may remain pinned without retaining
the process-limit reservation. Reuse requires a later generation. A stale
producer or route cannot revive a process or admit a new relationship.

A BEAM `Created/PendingSpawn` child owns one detached `SpawnIntent` before a
scheduler task exists. Wakes and observations stay pending. Activation consumes
the intent, installs the task parked, marks Runnable and publishes its queue
seat last. Invalid MFA/fun/arity intents close once. A direct scheduler child's
Created reservation is private and resolves its entry before public Runnable
publication. Fresh argument installation requires that exact private child and
its empty execution-root census.

Fresh admission obtains the original lifecycle-coordinator permit before PID
or process-limit effects. Busy remains retained control work, not a
process-limit error. Accepted births carry the same permit through target
acknowledgement and metadata publication before opcode eligibility. Terminal
takeover cannot split that publication.

Private direct BEAM and Fiber argument installs move successful cohort
admissions into `ReservedProcess` inside their purpose-specific heap scope.
Native startup dictionary builds retain the same custody even when later
startup work reports an error. `into_runtime_admission` moves it into the
one-shot PID publication owner, which releases it after visibility or after
the candidate heap has rolled back. Same-PID apply preparation carries custody
beside its prepared `Task` until the scheduler installs or discards that task.

Production fenced owner transfer admits ordinary BEAM tasks and pending BEAM
spawn plans. It moves the complete original process, heap and BEAM Task,
including admitted generated continuation state, together with its inbox,
arrival claim, dictionary, relationships, timers, deferred builders, detach
sessions and pending terminals. RustHost, Fiber, taskless execution and parked
process-apply ancestry are not production-movable. Lower-layer inert custody
does not widen that admission contract; the
[scheduler migration design](../design/scheduler/scheduler-migration.md) owns
eligibility. The source remains
intact until forward and inverse storage are admitted. Target restoration
joins the original heap receipt and complete roots; source rollback restores
its original preadmitted storage without reconstructing builders or receipts.
An inert flight grants no projection, execution or root-inventory authority.
Directory route changes and arrival-consumer custody travel together.

Armed timers keep their original wheel home. Movement preadmits exact
cancellation controls and retirement observations; repeated movement preserves
that custody. Cancellation consumes a matching control once. Queue refusal
while its wheel lives retains the request; only exact wheel retirement allows
an otherwise unposted control to retire. No transfer destructor sends controls
or invokes user cleanup.

`Process.scheduler_binding` is the sole explicit residency binding. The
scheduler validates against configured siblings, including offline homes,
publishes the old value before mutation and stops user execution for a required
handoff. Zero clears binding without moving the resident. `SchedulerBindings`
separately owns VM CPU-affinity policy, nonwrapping generation and realized OS
results. Foreign policies and stale notifications cannot invoke a syscall;
a failed syscall preserves the previous realized binding.

Checked fitting receive cancellation uses the original ProcessState wheel
owner and records the same cancellation observation as owning settlement.
A refused kind, recipient or absent reference changes neither the wheel nor
that receipt. Candidate removal still commits through the Process transaction.

## Arrival and mailbox ordering

`Inbox` is one arrival-ordered stream of messages and typed process signals.
Link, unlink, monitor, exit and other signals convert to BEAM messages in their
original slots. Sender identity is canonical metadata; timers use OTP's
`clock_service` origin. Receive-event tracing belongs at enqueue publication,
not removal.

Multi-scheduler arrival uses one lazy `ArrivalIngress`; a single-scheduler VM
uses the same owner-local batch and Action consumer without installing a
shared route or transport notice. Admission reserves claim, queue and root
capacity before accepting the source. Accepted/observed frontiers and the
move-only drain claim own work; wake callbacks, notices and executor permits
are prompts. Publication makes data visible before waking the owner.

A quiet shared producer permits a direct Inbox copy while the stopped receiver
has no older arrival claim. A refused direct copy resumes publication through
that same shared producer after releasing its lock. Independent owner-local
claims belong to routes-disabled delivery; a copied fallback cannot install
one beside a routed ingress.

The requested mailbox mode starts with the private process and moves into its
publication cell before the PID becomes visible. That cell remains the mode
authority through resident movement and generation-claim withdrawal. Ingress
installation and mode changes serialize on the cell, followed by the staged
queue lock when an ingress exists. A selected detached send retains its
accepted mode through installation. Ordinary PID and name sends keep on-heap
fit available; alternate alias and priority sends retain their committed
Fragment decision. A fenced deferred build preserves the same choice rather
than consulting a newer mode. Receiver import transfers the actual
Fragment span and literal admissions to the original mailbox publication.

An on-heap to off-heap change publishes one ordered conversion control. With
no ingress or older local arrival, the control enters the Inbox under the cell
lock. An installed ingress accepts the control with its existing wake owner;
an older local claim is serviced before retry. The control retains its task
until its FIFO fold reserves the internal task seat, leaving the continuation
at its original signal position. Reversal changes the requested mode while the
conversion remains pending. Exit retires a queued control or installed marker
and task without consuming earlier system work.

Staged literal release, mailbox conversion and public system-task requests
share the existing system-work census. It remains visible through a borrowed
or restored arrival front and retires when that exact FIFO entry commits.
This lets the scheduler fold system work behind a retained Service without
treating it as a high-priority signal or reordering the staged prefix.

A guarded front remains live through root admission, heap installation and
infallible inbox publication. Retry restores the same front and source. A
permanent failure seals admission and retires that source and its suffix
outside ingress locks. Caller exit does not revoke accepted delivery, while
receiver exit retains no-delivery semantics. Native/socket producers must
reserve their delivery before committing descriptor mutations.

Rootless identity publication keeps its validated signal credit beside the
existing final Signal box, without term-import roles or a generic rooted
carrier. Native intake and ordinary BEAM monitor/demonitor intake share the
same signal finalizer, reservation, queue snapshot and source restoration.
Both preparation paths cancel queue conversion for an already pending direct
kill before reserving the next arrival.

An installed borrowed-literal message keeps its admissions in the existing
publication credit beside the original inbox entry. The credit releases them
after the entry is appended, or after a stale postcommit event drops the
unqueued entry and completes cancellation.

Sends changing between local and routed paths reconcile older work in the
same sender-target lane first. They need not drain unrelated senders. A
consuming transfer fence preserves order when the first send crossed a home
boundary and the next no longer does. Only the owning scheduler changes
lifecycle status or runnable membership.

Ordinary and priority lanes distinguish visible inner messages, fetched middle
work and an outer suffix. BEAM receive and self `process_info` message reads
consume the same inner projection; native scans and complete root inventory
retain their whole-Inbox contract. A mixed cohort cannot expose messages behind
an unhandled control. SaveFirst resets without fetching. SaveEnd fetches only
through its recorded boundary, leaving later replies and alias signals for the
next real fetch. A self-origin alias observation settles its original fold
before message count or pinning. A data-only snapshot can finish an inner
deferred message, but cannot expose a middle control or its suffix.

Deferred messages retain a placeholder at the original arrival position and
one process-owned builder with bounded progress. Completion replaces that
exact slot, including adjacent passive notifications. Builders' resident words
are roots. Whole-owner movement preserves them; exit retires them. A partially
built result cannot become a second arrival owner.

EEP-76 priority messages append to the priority prefix ahead of ordinary
traffic, preserving FIFO within each lane. Receiver-owned priority link or
monitor options and active priority aliases decide conversion at signal fold.
Port priority-link options belong to the caller's cold state, not a duplicate
Port relationship graph. Exit consumes them after successful fold or ignored
normal exit; unlink and ordinary relink reset them. Live priority-alias credit
comes from the alias registry, independently of unread priority messages.

Direct untrappable `kill` vetoes bytecode and trap resumption but does not
reorder preceding signals. It exits with `killed`. A nontrapping linked `kill`
exits with `kill`; its link is removed at fold, including when linked `normal`
is ignored. A `killed` link signal remains ordinary and trappable. Port exits
read current `trap_exit` at fold, converting in place or selecting full teardown.
A self fatal Port signal arms drain before another instruction is observable.

The outgoing monitor origin also owns the optional reference of a local
MONITOR parked by a logical BEAM turn. Its target, registered-name identity,
custom tag, alias and priority stay in the existing origin maps. The reference
is scalar detached metadata in GC and complete-owner transfer. Publication
preadmits local Action storage before consuming its signal. A pending MONITOR
and the triggering message or process signal share one prepared arrival batch;
refusal returns the original trigger without publishing either entry. Its
origin remains the scheduler's retry source. Matching cancellation clears the
pending reference together with the origin.

## Root and publication contracts

Resident messages store one `ExecutionWord`; a live sequence label is a second
word beside scalar metadata. Preserve/reset token states are scalar. There is
one RegionSet-backed representation in both queue modes, with no attached
message arm or parallel token queue. Queue mode affects accounting and BEAM
copy purpose, not access rights.

`ResidentStagedMessage` and `ResidentSignalPublicationRecipe` couple ordered
roots with original metadata. Scalar normal/kill/Port exits need no root;
reasons, alias payloads, labels and system-task IDs retain their actual roles.
A two-root recipe orders reason/payload before live label. Arity refusal
returns the complete draft. Detachment failure preserves sender token and
clock; publication installs payload and label together or retires their cohort.

An inbox reservation brands one exact publication epoch, queue snapshot, lane,
counts and final state before heap writes. No source is consumed before target
capacity exists. Cancellation affects only the matching reservation. Once heap
installation commits, the consuming publication tail cannot allocate or fail.
A fitted direct/self/alias send uses this same transaction; a miss preserves the
original owning send. Untraced on-heap `DOWN` signal folds with internal PID
and reference origins likewise construct their five-tuple directly in the
stopped receiver's Young tail when capacity permits, cancelling the reservation
cleanly on capacity or shape misses. Alias liveness and priority still settle at receiver fold.

`execution_root_counts` and `visit_execution_roots_mut` cover exact process
categories, including inbox payloads/signals, active and message labels,
deferred builders, process-dictionary bucket roots and I/O options. The
dictionary's term cells stay under its `ResidentProcessDictionary` owner and
are visited through the term API; its entry count is not a root count. Counts
and mutable traversal must agree. They expose no word slice and cannot replace
the scheduler's complete process-plus-execution inventory. Term-bearing
spawn, eval, error, callback and transport values that outlive a lease use
`OwnedTerm` or `OwnedTermCohort` instead.

Parked `TrapFuture` completion supplies only a `ResumeRecipe`, not resident
words or borrowed term handles. Scheduler resume constructs results under the
actual destination lease. Yielding continuations use opaque generational root
IDs; the shared process-layer slab owns the words and inventories occupied
slots. Completed batch output reserves all slot/index/ID capacity before
insertion. Collection and transfer preserve exact root identities and source
ordinals. Independent send/receive match-spec banks have distinct generations
and semantic workspaces; storage admission does not certify event-time pattern
filtering or grant one bank another's roots.

Sources and arbitrary user destructors retire after heap, registry, arrival and
lifecycle loans end. Independent roles retire under containment even after one
panic. Allocation-complete publication callbacks must not allocate, retire user
owners or unwind after effects become visible. Typed extension callbacks must
be nonblocking and cannot retain mutable process access after return. VM teardown drops processes and heaps while the owning scheduler's term
lease remains live; the term domain coordinates closure but does not discover
process heaps.

## Relationships, aliases and registries

Name, alias and liveness registries are shared by sibling states within one
VM. Names map both ways and permit one registered name per live process or
Port. Registration rejects absent, exiting and queued-fatal targets before
mutation. Registered-name monitors keep both the visible name object and the
PID resolved at setup, so reassignment cannot redirect teardown.

Alias keys require a validated local reference in the exact VM domain.
Source-erased references classify locally only for the current node and
creation; stale, foreign and mismatched-domain references acquire no rights.
Process aliases and native completion aliases share the protocol but retain
distinct target kinds. Native completion senders must be nonblocking.

Alias preparation reserves its invisible owner row and priority/reply metadata.
Commit exposes it without allocation. Reserved and completion-channel targets
do not enable priority reception. A reply alias deactivates only when its
first ordered message installs successfully, preserving retry. Cancellation,
consumption and exit retire the original metadata and credit.

Local table-owned links can install both halves atomically. Routed links and
monitors enter the target's ordered signal path and serialize against close.
If admission wins, exit cleanup settles them; if close wins, link reports
`noproc` and monitor delivers a `noproc` DOWN. A genuinely unroutable remote
host monitor reports `noconnection`; a stale local incarnation reports `noproc`.
Target setup and its name claim commit together. A watcher's exit removes the
target half through its delivery route, never by writing a sibling record.

Unlink marks the caller half inactive before returning; process-info omits it
while the exact correlated acknowledgement remains retained. Stale/repeated
acks are no-ops. Crossed unlink and exit preserve the original handshake order.
Queued relationship cleanup prebuilds its terminal response before sealing
admission, so a retry cannot lose or duplicate half a relationship.

`demonitor(..., [flush])` folds outer staging before searching both lanes.
OTP matches `{_, Ref, _, _, _}`, including custom tags. Published DOWNs retain
private scalar reference identity for allocation-free exact removal. Deferred
DOWN/CHANGE flush prepares a complete rewrite before withdrawing builders;
first DOWN per distinct ref and all matching CHANGE entries retire with their
original placeholders. Wrong-reference refusal changes nothing.

`LiveSet` observes the canonical publication directory rather than owning a
second process. Node-wide enumeration/count must include all scheduler homes.
Shard snapshots include processes live for the whole walk; per-process requests
requalify lifecycle races. Hard purge waits for actual cleanup, not merely an
exit request. The iterator uses stable shard boundaries scaled by process
limit, not changing snapshot ranks. A close observer runs once outside shard
and arrival locks, allowing resource cleanup without reversing lock order.

Shared locks guard plain container operations and recover poisoned guards.
Spawn-default mutation works on a local clone before its one publication, so
panic cannot expose torn defaults or poison every scheduler's next operation.

## Receive, native homes and same-pid calls

Selective receive keeps message roots until exact removal commits. Four receive
markers track watermarks and bound reference identities. Protected
introspection markers cannot be evicted by compiler marker reuse; exhaustion
refuses before target publication. Removal and signal conversion update cursor,
watermark and receive-generation state consistently.

The lazy receive-table owner also keeps live message-lane frontier caches.
Queue-conversion preparation admits and seeds those maxima before publishing
its marker; ordinary marker and request admission does not scan the mailbox.
Same-owner ordinals use the Inbox's checked nonzero publication epoch, so slot
reuse does not reset ordering.

Native receive uses owner-mediated candidates, not an arbitrary Rust predicate
inside the inbox. `MailboxAwaitState` retains references, deadline, scan state,
completion recipe and monitor/alias/timer cleanup. Append can resume at its
watermark; removal restarts scanning. Preparation joins receive trace, result,
exact removal and cleanup. Destination refusal keeps the prepared terminal
without rerunning a recipe or resending. Cancellation/exit retire only owned
pending state and duplicated roots.

A fitting native take advances detachment in its selecting turn. Untraced
portable integers, atoms, nil and the empty tuple project through the qualified
owner without a cohort or continuation allocation. Compound payloads retain a
process-owned session only when preparation yields or temporarily refuses
storage. Live sequence labels still reserve receiver cold state before removal.
Every path shares the exact candidate-removal and token-installation tail;
cancelled preparation retires after the heap loan ends.

Bounded detach revalidates the original lane/index/generation each resumed
turn. A signal removal or new preferred lane can invalidate a candidate while
leaving its message unread. That refusal consumes no message or trace token.
Tokenless fitted removal uses the ordinary exact proof. The packed loop can
also cancel an exact local receive deadline through its selected owner before
the infallible candidate commit. Active tokens and unavailable, migrated or
already-expired timer entries retain the full owning path. A cancellation
refusal preserves the candidate, timeout bookkeeping and source roots. Native reference scans do not alter
BEAM save pointers. The existing receive-coordinate generation also advances
when a skipped signal becomes a deferred ordering barrier or visible message
in place. Publication reserves that increment before mutation, so a retained
native cursor revisits the changed position while refusal preserves its source.
A process-owned request uses strict monitor-alias reply or
matching DOWN selection through the same resident mailbox owner. Timeout and
abandonment freeze cleanup to the already-published inbox prefix so later
direct replies and priority mail remain ordinary mailbox content. Inbound
`GenCall` classification and explicit ordinary BEAM call behavior remain
separate.

`dreamvm_native:get_state/1,2` uses standard `sys` requests, returns `'$busy'`
on timeout and `undefined` on target exit, and rejects self-call before effects.
Hosted suspended-system receive selects its original parent's trapped exit,
leaves ordinary mail/unrelated exits unread, and retains original proc_lib
parent metadata independently of dictionary ancestry names.

Async, Thread, Fiber and hosted services share one process identity and mailbox
with interpreted calls. The sole `ResidentProcessDictionary` owner remains in
native cold state or moves into the interpreter under the original heap loan.
Its bucket roots are visited as part of the complete process inventory, and
return custody is preadmitted. No unread-message copy or replacement dictionary
becomes a second semantic authority.

`ProcessBifContext::apply` and `apply_fun` retain owned inputs and a one-shot
result transform. Local funs retain defining code/captures under ordinary purge
rules; external funs resolve current exports. Nested callbacks retain original
tasks and ancestry roots. The private lexical admission marker never becomes
an observable result. Only after restoring caller task and dictionary, outside
the heap lease, may the transform receive the caught owned child result.
Cancellation, rejected selection and exit retire each target, argument cohort
and transform independently without invoking a refused continuation.

Native receive admits one active request. Empty, timeout, closed, storage
refusal and stale authority remain distinct. Runtime-owned deadline arbitration
considers eligible accepted mail at its defined cutoff; late timeout/cancel
work cannot affect a later request generation. Required receive tracing settles
before Rust resumes. Exact async inspection uses the owner-mediated probe.
Close revokes process effects and wakes clients without waiting indefinitely
for arbitrary Rust polling. Thread-affine bodies and permits follow their real
thread lifetime: blocked FFI may outlive visible process death but cannot regain
process rights. They cannot be freed early or moved as an ordinary attachment.

## Lifecycle actions, suspension and timers

Status is not queue membership. Every Runnable transition supplies one exact
scheduler disposition. Waiting BEAM receive and opted-in native mailbox waits
can wake on arrival; unrelated I/O cannot. Suspended/exiting residents admit
appropriate messages and signals without ordinary runnable publication.
Arrival Actions fold their accepted prefix under the real resident lease.
Successful instruction completion consumes pending self-GC before system-task
yield; nonpreemptible execution retains both. Later arrivals cannot enlarge a
captured required prefix retroactively. The prefix-service level remains tied
to that prefix until the resident owner acknowledges it, independently of
slot-entry one-shot cleanup.

The first explicit suspension of a waiting/runnable/running process installs
Suspended; nested holds remain counted by caller and target. Messages retain
order. The final release prepares timer restoration before withdrawing the
hold and publishes one runnable disposition. Busy-Port send suspension is a
distinct retained trap purpose: process-info reports suspended, but it does not
invent an explicit hold or pause recipient timers. A retained Fiber trap
resumes its original continuation after the final busy/explicit hold clears.

Explicit suspension pauses the receive deadline and direct-PID recipient BIF
timers. Remaining durations survive nested holds and suspender exit; fired or
canceled entries cannot revive. A selected timeout cannot be undone by rearm.
Scalar timeout recipes build directly in a fitting receiver young tail even
when ingress supplies an incoming graph-copy allocation hint. That hint does
not select placement for receiver-owned recipes. Capacity and priority misses
retain ordinary complete-root construction, and encode-fence refusal retains
the original boxed recipe for retry.

`infinity` retains accepted-wait classification without a wheel entry. Matching
receive or timeout clears that state. Name-addressed timers keep fire-time name
lookup and do not join the recipient's paused cohort.

The recipient owns one timer-membership cohort; active wheel entries retain
only weak retirement authority. Paused payloads retain their sole owner and
public wrapped reference. Original wheel references stop answering read/cancel
after pause. Cohort locks span no wheel operation, callback or payload drop.
Exit preadmits cancellation and retires paused payloads outside locks. Traps
cannot resume the body while timer restoration still owns custody.

Timer BIF effects keep message argument roots until scheduler detachment.
After arming, detached payload lifetime is independent of caller exit. Timer
access routes canonical local references to their arming home, using one scalar
reply for sibling work; external references gain no wheel authority. Timers
armed before sibling wiring retain their original unstamped references and
remain owned by primary home zero through access, suspension, movement and
recipient exit. A closing target rejects new signals without turning local
`exit/2` into a resource error; its pending monitor still settles as `noproc`. Async
access prepares `ok` and optional info output before wheel mutation/publication.

## Introspection, system tasks and heap limits

Nonself `is_process_alive/1` uses a two-way ordered signal protocol. Only the
caller-side reply fold resolves its trap. Target exit/fatal retirement supplies
the preadmitted false reply; a direct table read cannot answer the barrier.
Self liveness observes the actual current process before creating the ordered
effect, without copying the borrowed PID into a request that will not be sent.

Introspection requests form exact arrival cutoffs. The target settles through
the request and leaves its later suffix untouched until reply publication,
including across destination refusal. A later kill cannot overtake an admitted
query. Snapshots retain request-position status rather than temporary service
Running. Canonical self `process_info` observes its original running call;
foreign queries use ordered `{Ref, Value}` replies. Exit supplies `undefined`
(or false for old-code scans). Result refusal reuses the same source rather
than reimporting or collecting. Suspended debugger refusal retires only its
query, not suspension or target lifecycle.

The selected process-info effect represents exact self-targeting with a
`Current` marker. Settlement can choose the running snapshot without carrying
or comparing a cloned PID; distinct targets retain their canonical identity.

Remote save-calls requests retain original flag/value graphs through service
or retirement independently of requester exit. Target death defaults to
`badarg`. Group-leader fast mutation shares the local target lease; busy or
sibling targets return false for the OTP wrapper's correlated signal fallback.
That signal defaults to `badarg` on target retirement. Remote group-leader
controls preserve one installation/transport receipt: missing nondistributed
peers return true, external targets naming this VM raise `badarg`, and installed
transport failures never replay effects.

Public system tasks and internal code checks share target signal order.
Public task IDs remain rooted until target completion and destination reply
construction. Earlier public GC/code checks precede a later internal check;
a later public task stays in the untouched suffix. Exit prebuilds false replies
before relationship retirement. A hard code-load scan may settle only its
qualified liveness fences while fatal work is held; it cannot remove unrelated
signals, and fatal settlement still precedes user execution.

`ProcessFlag` effects prepare the old-value result before mutating the
canonical process/heap owner. `min_bin_vheap_size` belongs only to the heap;
`monitor_nodes` retains normalized options and refcount. Priority acts at next
queue publication, `trap_exit` at fold, and `sensitive` masks tracing and
save-calls without deleting stored configuration. Recent-call history has one
shared depth/eviction rule for MFA/send/receive/timeout events and freezes
while sensitive.

Off-heap queue policy subtracts only graphs exclusively reachable from unread
messages and live labels from semantic max-heap occupancy. Shared ordinary
roots remain charged. `include_shared_binaries` subtracts only their exclusive
payload contribution. Physical RegionSet capacity still owns all graphs.
Ordinary GC enforces `min_heap_size`; Hibernate may compact below it. Semantic
young/old limits, binary-vheap policy and physical requested bytes are distinct.
The selected local-spawn effect retains the effective minimum after flooring
against the VM default and rounding up through the pinned OTP heap-size table.
Max-heap validation and child publication use that same semantic value. Direct
Rust heap constructors retain their documented exact logical capacity.

Inbox fragment accounting distinguishes consumed fragments awaiting absorption
and queued on-heap fragments; `mbuf_words()` reports both. Its vector and
physical counters share one lazy owner. An attached literal-area span admits
that owner even when its semantic word total is zero; nonzero semantic fragment
word accounting also admits it. Empty messages and ordinary root visits do not
create it; literal-release collection admits it before visiting message
carriers. Each queued message retains the storage mode selected when it was
published, so changing the process mode affects later messages without
reclassifying unread ones. A
collection absorbs received fragments and queued on-heap fragments while
preserving queued off-heap fragments. GC desire follows received-fragment
pressure, virtual-binary pressure or explicit request. Heap observations
include on-heap unread payloads and exclude off-heap unread payloads, even after
physical incorporation; they also exclude Inbox-exclusive Fragment BinRef
credit. Physical capacity plus actual Fragment extent counts once.
Current safe heap observation sums published core/buffer/cold-vector extents
and retained payload allocations; it is not coallocated-header geometry,
allocator usable size or a VM-wide total.

Single-message Inbox publication accepts either an ordinary root or one
cohort output, retaining its exact Fragment span and literal-area admissions
in the reserved message or signal carrier. Other cohort arities are refused
without consuming their unpublished result.

Mailbox graph-copy admissions remain on the original message or signal
publication credit through its actual Inbox append or cancellation. Postcommit
cancellation drops the unpublished entry before returning the credit's claims;
successful publication releases them after the Inbox authority has returned.

Retired literal areas use one accepted internal-task owner and one captured
target generation. The release signal snapshots the visible SameOwner,
priority and ordinary message lane ends at publication; later arrivals do not
extend that original unread prefix, and retries retain its lane cursors. The
original Inbox signal box retains a rootless continuation until its unread
scan and GC-need check finish. This keeps later signals ordered and lets the
handler inspect its live queue successor on each true budget slice. Physical
refusal preserves the current raw-count receipt and twenty-five-message
cadence; a semantic budget yield resets only the handler slice.

The typed area release operation carries OTP signal work across BEAM, Taskless and
RustHost homes; the operation source, rather than the current execution home,
determines that work. Each target keeps its completed Major across copy
refusal and blocks mutable scopes while required copying remains. Unsupported
graph capabilities use owned imports instead of borrowed-release service. The
[GC scope](dreamvm-gc.md#native-literal-release-and-unread-observations) owns
binary-pressure and complete release qualification.

## Distribution and sequential tracing

Typed pending distribution operations describe process effects; they do not
frame bytes, select transports or perform I/O. Messages, exit reasons, trace
labels and delayed spawn outcomes detach before entering outboxes. Every
committed outbound operation receives a source-owned sequence and drains in
that order. A connected admission captures its original connection epoch;
a cold request binds only at its first controller. Old-controller cleanup
cannot consume replacement or unbound requests.

Remote monitor setup cancellation distinguishes queued and handed-off work.
Unpublished setup cancels directly; published setup queues demonitor behind it.
By-name cleanup uses the original saved reference/PID binding. Inbound
relationship admission prebuilds exact `noproc` fallback before touching target
routes. Repeated demonitor is inert. Inbound unlink acknowledges through its
connection owner before target fold, retaining correlation and arrival order.

Off-VM calls use one reference for reply alias and distribution monitor.
Cancellation before establishment removes the pending request; after it,
connection-owned demonitor cleanup remains. Terminal DOWN/node-down consumes
the reply alias without redundant demonitor.

A callback selecting distributed-spawn abandonment immediately returns the
atom `true` without retained result pins; settlement replaces it with the actual
boolean. The selected operation admits its result and source retirement before
removing the caller's reply state and every matching unsent request. It preserves the remaining outbox order and retains reply tags,
request payloads and replaced cleanup for postlease retirement. A sent linked
or monitored request retains the original connection epoch for late cleanup.

Late distributed-spawn cleanup uses one bounded shared registry, with no
expiry/eviction of existing entries. Capacity exhaustion quarantines the peer
and node-down resolves its relationships. Default capacity is 4,096, with a
checked nonzero smaller assembly option. Reconnect remains fenced until every
home applies node-down. Captured pending reply ownership retires even if atom
admission prevents a local `noconnection` result. Inbound spawn rejects unknown,
improper and initiator-only options as `badopt` before creating a child;
`scheduler` is range-checked and placement remains the scheduler's decision.
Reply types permit relationship confirmation only with a real accepted child.

Sequential trace state is process-local and moves with the process. The token
is the latest event/wire snapshot, not a second counter owner. Send increments
the clock without last-count; receive preserves the incoming snapshot and
updates local counters; child inheritance seeds both counters. Clearing one
token preserves its counters. Full unsigned counters and signed-sixty-bit
outgoing projection follow OTP; sender identity preserves PID versus node-atom
variants. Exit bumps/captures the token only for link-death frames.

VM reset uses a canonical nonwrapping service generation. Local copies preserve
it; foreign ingress adopts the destination stamp at final publication without
changing wire tuples. Stale work cannot overwrite fresh tokens. Reset reserves
all owner fences before activation and waits for them; exhaustion leaves the
old generation and returns `system_limit`. Scrubbing removes stale labels while
retaining message/monitor ownership and fresh postactivation tokens.

## Runtime extension and tracing boundaries

Higher layers install typed export lookup, trace validation/barrier, native
spawner and delivery capabilities through scheduler ownership. Lexical process
BIFs receive `NativeCall`, `BifArgs` and a heapless `ProcessBifContext`, not
`ResidentOps` or a raw heap. Effects retain canonical identities and argument
positions until complete-root settlement. Atom interning admits canonical
identity or `system_limit`; read-only lookup returns absence. Public/private
NIF visibility changes resolution, not ownership. Rustler metadata alone does
not certify a loaded NIF generation or resource capability.

Self-GC and yield effects commit only after their synchronous return installs.
Loader work captures one immutable path/archive snapshot before its worker;
retry does not resample search order. Fun-name metadata grants no code lease.
System-information query vocabulary stays pure and routes to existing host,
VM, identity and CPU-topology owners rather than another settings registry.

Trace recipes retain canonical process or Port subjects, original sender and
recipient-liveness result, timestamps, owned message/reason/match results and
frozen session routes. Local delivery, ETF and custom callbacks consume the
same roles. Port subjects never become synthetic PIDs. Ordinary RECEIVE traces
retain their exact publication epoch and lane; send and receive banks stay
independent. Trace-pattern validation and code barriers use the installed
compiler and VM generation, not a parallel match-spec or code owner.

Trace changes retain their exact one-shot acknowledgement across refusal.
Applied, target gone, semantic/storage refusal, stale generation and unserved
retirement remain distinct. Sources, session owners and custom admission
cohorts retire outside guards and leases before acknowledgement; a contained
retirement incident cannot become an applied result. Exit fanout snapshots
trace routes while the process is live and prepares distinct reason owners
before close. Replacement of a user reason after a terminal panic preserves
already-clocked link labels without repeating the sequence increment.

## Limits and verification

`PendingWorkLimit` accepts finite `1..=i64::MAX`; `None` means unbounded.
Effective limits are the tighter of live VM defaults and process constraints.
Scheduler-owned state caches the coherent defaults by publication generation.
BEAM slot entry and exit and Fiber enforcement read independently at their
respective boundaries; each combines one defaults snapshot with local limits.
Tightening affects existing processes, while relaxation cannot erase their own
stricter policy. Bytecode, Fiber, hosted and native-only consumers share this
lookup. `ProcessSummary` reports effective limits and current counts.

System-task priorities validate but do not yet have separate OTP per-priority
queues; requests retain signal arrival order. GC replies follow completed
accounted collection. Opaque Rust-host/Fiber user state cannot be asserted
root-free: explicit GC can return false, and lack of BEAM frames makes code
checks false. Broader native request-send, message-expression and unsupported
literal/copy boundaries retain their owning consumer work. The in-process
runtime is not a hostile-tenant isolation boundary.

`fault-inject` enables race-window test hooks. `test-observability` adds stopped
resident/reference and VM lifecycle counters and erases their ordinary-build
operations. `alias-owner-bench` enables the standalone workload and optional
CPU-affinity dependency. No feature permits unsafe code or selects another
heap/process owner.

Crate tests cover admission and generation reuse, close, relationship races,
arrival/priority ordering, marker and receive removal laws, cancellation,
limits, transfer restoration and poison recovery. UI tests enforce scoped
resident access. Loom models cover route epochs and current routing/wake
protocols. Real `.beam` runtime differentials establish pinned-OTP observations,
including custom tags, timer and suspension behavior, same-pid calls and
introspection cutoffs. Inspect original mailbox values inside the receiver for
identity tests: `process_info(..., messages)` copies its output.

Use affected checks for the changed boundary and the
[working loop](../process/loop.md) for integration and final acceptance.
Physical counters prove only their named ownership/work domains; they do not
replace matched timing or complete memory accounting.

## Identity-index hasher comparison

The direct, default-off `identity-index-fxhash` feature compares FxHash with
RandomState in the existing local PID publication, alias and qualified
relationship indexes. It changes only their private build hasher. Exact
canonical keys, VM qualification, reservations, ownership and lock boundaries
remain unchanged; no runtime selector or facade feature forwards it.

The decision is whether these fixed identity keys need repeated SipHash work
on ordinary monitor/send paths. Compare the exact mixed daemon command with
ordinary release binaries and require unchanged output and affected lifecycle,
relationship and fault coverage. Retain the simpler selected hasher only with
a measured reduction in executed work; remove the comparison after the verdict.
