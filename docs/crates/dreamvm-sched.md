# dreamvm-sched

## Purpose

`dreamvm-sched` owns BEAM scheduling and native process runtime coordination.
It runs bounded interpreter turns, folds timers and asynchronous effects into
the owning resident, manages process admission and close, and coordinates
sibling scheduler homes within one VM.

Application authors normally use `Vm` and `Node`. This crate supplies the
runtime-owner boundary: `Scheduler`, `SchedulerSet`, shared `Environment`,
`ProcessKernel`, `Task`, I/O ingress and `BootExecutor`.

A completed BEAM scheduler result exposes `SchedulerRunError`: an uncaught
exception carries its detached reason and stacktrace after process close, while
operand, select-value and activation-retry failures retain their typed cause
and the process remains resident. `run_entry` converts these to the existing
interpreter error at its entry boundary.

## Composition

The runtime has three ownership levels:

- `Environment` owns VM-wide identity, atoms, BIF tables, code publication, ETS,
  persistent terms, shared control state and runtime services.
- Each scheduler owns its `ProcessState`, `ResidentStore`, I/O receivers,
  timers, port table, scratch space and accounting.
- Each resident body owns one lifecycle `Process`, its disjoint process heap,
  and its execution state. A BEAM `Task` contains interpreter state and code
  anchors, not another `Process` or mailbox.

`ProcessState` supplies resident-independent PID, name, alias, timer and
lifecycle services. `ResidentStore` alone composes those services with tasks,
run lanes, Rust attachments and fibers. `ProcessKernel` is the common owner
boundary for resident visits, effects, native receive, close and resource
callbacks; callers do not choose between resident storage implementations.
During a bound operation, resident operations hold the active lease's original
`Process` separately from Store and lease metadata. Shared callbacks observe
the same resident through a short read scope; peer effects briefly rejoin the
existing full scope using an explicit process borrow. Unwinding ends these
borrows before lease settlement.

Task and resident metadata operations use a fresh projection without opening
an unused process term scope. Both projections share the original lease,
execution-kind and complete-root qualification. The metadata projection can
observe the existing encode fence but carries no term view or collector
capability. Actual term and GC consumers retain the physical scope. Panic
recovery keeps the same withdrawn body and FIFO membership.

Ordinary parked BEAM signal service qualifies absent special obligations from
one unchanged Store body, then shares the original fold and post-fold wake
policy with retained service. Required-prefix and retained continuation work
keeps its prior path. One scalar monitor or demonitor and one following plain
bounded message may enter Inbox together. The original signal fold retains
FIFO order and raw reduction receipts. A following-front refusal restores that
source and services the accepted scalar before retry; accumulated retirement
incidents remain with that boundary. Priority and trace work retain their
original paths. Ordinary untraced scalar relationships use the existing
rootless identity publication before generic import preparation. Their
original Action retry, control-fetch, prefix and wake boundaries remain.
Rooted messages keep the one heap loan spanning their batch drain;
fault-injection builds retain the original import seam.
New BEAM signal folds run before unrelated native service
probes; trace holders and retained fold retries preserve their original order.
Ordinary General Service with an empty guarded ingress and at most one scalar
relationship or ordinary live alias reply can complete fetch, fold, receipt
and wake under one lease. It
uses the same ordinary qualification, signal budget and prefix completion;
message-only wake creates no fetch debit. Other controls, retained work and
fired receive deadlines retain the full service path. An already queued owner
keeps its original position, and the caller retires its original Service
observation after completion. Fault-injection builds retain the split wake
path so the status-to-queue race seam stays observable.
Alias completion resolves the original registry at the receiver and uses the
same reserved publication as the general fold, including token, Fragment,
placement and epoch custody. Priority, receive tracing, owned recipes and
reply-demonitor policy keep their existing consumers. Stale aliases keep
owning retirement outside the resident and heap loans.
Same-home direct conversion settles its raw signal receipt after ending the
heap loan and before restoring receiver membership. The receipt charges the
receiver's original allowance and VM total once. A postpublication incident
retains that receipt for the original drained Action or Service, including a
Service that has no remaining control signal to fold. Pending signals and
retained fold holders keep their unfinished receipt.
Once Action has installed the accepted cohort, a fresh ordinary General
Service may complete under the same resident lease. An older Service keeps its
original FIFO position and consumer. The fresh Service uses the same fold,
receipt, prefix and wake operations, and retires its nomination only after
completion. A refusal preserves that nomination and any admitted prefix for
retry. Retained General Service attempts this completion before repeating
intake. A retained kernel trace batch keeps
its original service even after its Process holder has retired. A declined
attempt preserves progress and any opened prefix for ordinary intake retry.
Idle trap queries examine owned states before qualifying matching residents;
they allocate no PID snapshot and retain the same live-route checks.

The default `beam` feature includes the interpreter, loader, code server, ETS,
ports, distribution integration and OTP services. `native-processes` provides
the smaller kernel without those BEAM facilities. It uses the same process
heap and GC sizing authority. Native-only operations reject unsupported BEAM
and remote capabilities with typed errors. At least one build shape must be
enabled.

BEAM-only integration targets require `beam`; observer-enabled BEAM targets
also require `test-observability`. Native-only library tests and independent
heap accounting controls remain available with `native-processes` alone.

`ProcessKernel` owns one bounded GC workspace per worker, initially empty.
Running BEAM scopes lend it separately from resident callback wiring. Parked,
taskless and Rust-host collection borrow it beside their existing exact owner
or native-absence proof. The cache holds only cleared inert buffers, so it adds
no resident roots or per-process heap state. Complete root inventories keep
small borrowed slot cohorts inline through the original category seal and GC
Rootset, while wider cohorts retain their admitting allocator. Empty queued
Fragment cohorts capture no allocator or backing; present cohorts keep their
original loans, ordering, placements and postcollection refresh. Kernel teardown releases its
backing before the original term lease. Heap growth retains its process
allocation origin; reusable staging and copied root words belong to Other.

Closing removes the resident index and body before marking its stable slot
vacant for reuse. Slot generations remain qualified; arena and hash-table
backing can retain capacity above the live population. Returning `process_count`
to its earlier value therefore does not promise cold-boot allocation bytes or
OS residency. Compaction must preserve directory and generation qualification.

A complete unclaimed scheduler may move during runtime assembly. Its Store
home claim then binds boot, process drive, fiber polling, close, shutdown and
drop to one OS thread. Per-scheduler mutable tables are not shared between
workers; off-thread work enters through owned effects or queries.

## Resident ownership and execution leases

One stable slot and boxed `ResidentBody` hold the exact Process, heap,
execution classification and queue membership. The private packed resident
coordinate is derived only after VM-domain PID validation. A PID, numeric
home, slot number or directory observation cannot grant mutable access.
Directory, route, resident, slot, attachment and lease generations have distinct
roles.

The resident body also owns its inline slot requests. GC and system-task yield
obligations are one-shots cleared at slot entry; required inbox-prefix service
is a separate level refreshed from the retained prefix and cleared only by
its owner acknowledgment. A GC retry seat can remain attached while empty as
pre-admitted capacity; only an occupied entry retains active GC work.
Active BEAM scopes lend this cell to `ResidentOps`,
so the interpreter checks an action without a scheduler callback per
instruction.

An accepted literal release enters the parked system-task service before its
unread scan freezes the source. Its retained Inbox continuation blocks the
ordinary signal fold until that service completes the semantic check. The
original persistent-term generation, public predecessors, complete roots and
fatal-signal guards still determine when the service may advance.

Successful stateless and process-dictionary result construction refreshes the
running owner's allocation-pressure occupancy from its committed contiguous
young stock. Tail fits and complete-root growth share this publication
boundary. The
refresh preserves the pending reservation, logical stack and sticky pressure;
stopped-peer builds cannot replace the sender's allocation cache.

Execution is exhaustively classified as pending spawn, taskless, BEAM,
RustHost or Fiber. Generated continuations remain in the real BEAM task.
Host and fiber attachments retain their exact activation and cleanup gates
without owning another lifecycle. There is no generic native-continuation
resident kind.

A non-cloneable thread-bound `RunLease` extracts the body while exclusively
borrowing the Store. Its normal disposition validates before an infallible
consuming tail. Armed drop restores the body as `RecoveryPending` without
queue publication; the owner must recover or close it before another lease.
Shared peer reads do not withdraw a body or disturb queue order. Mutable peer
visits preserve the exact seat and restore scheduling membership from the
status they leave behind. No borrowed resident or heap authority escapes a
scoped visit.

Close is one composite transaction. It claims Closing, withdraws execution
and the live directory claim, performs lifecycle fanout and cleanup, destroys
owned fields under containment, establishes Exited, publishes Dead and releases
the process-limit seat once. Host callbacks run once after Exiting; deferred
results retain a nondrivable tombstone rather than rerunning the callback.
Startup cleanup, attachment and terminal generations must join the same close.
A prepared close can qualify its resident after the live route is withdrawn;
a plain body without a live or closing claim is an invariant failure.

Storage retirement is returned from the common process exit walk and consumed
by the actual lease owner. User-owned payloads, resource destructors and
continuations retire outside heap/resident loans. Cleanup continues after an
incident and preserves the chronologically first panic for late reporting.
VM-wide publication and process-limit release still complete.

Panic containment travels with its exact retained retry payload while cold
match-spec, ETS, process, and owner-exit holders stay boxed off the inline
resident task path, and pre-admitted terminal cleanup occupies one compact
allocation per task, keeping `Task` and `ResidentBodyContents` within their
compile-time size bounds.
This structural bound does not by itself qualify whole-process density or PSS.

## Process admission and state

Process states are Created, Runnable, Running, Waiting, TrapWaiting,
Hibernated, Suspended, Exiting and Exited. A runnable BEAM resident has exactly
one run-lane entry and its Task in the same Store body. Running and parked
BEAM residents retain that Task. Exit removes stale membership and execution.

`PendingSpawn` is the public pre-task BEAM state. It owns a detached intent
and can receive suspend/resume before activation. Untraced local spawns whose
argument list has up to eight elements project inline immediates, local PIDs,
and resident zero-environment local closures directly without Fragment sealing,
or detach at most one general compound element without copying the outer list
spine; synchronous un-emitted spawn replies construct
their PID, reference, or `{Pid, Ref}` tuple directly in the caller's Young tail
when capacity permits, and immediate completed returns materialize on their
completion turn without opening a root-inventory pass. Multi-scheduler homes
drain bounded arrival-notice bursts per slot and briefly spin-poll their
doorbell before parking when sibling schedulers are online.
Activation installs the Task
and queue membership atomically: Created/Runnable become runnable, while
Suspended remains parked. A wake cannot fabricate a queue seat before a Task
exists. Introspection that requires a BEAM task waits for intent service
rather than reporting taskless `undefined`.

Direct admission uses an unpublished move-only reservation. Arity, entry,
placement, process-limit credit, argument import and Task capacity are
prepared before PID publication. Refusal releases the original reservations.
Final Task allocation is reserved before a pending intent is consumed.
Direct missing-entry failure is a typed admission error; asynchronous BEAM
spawn retains ordinary child `undef`, badarity or badfun lifecycle semantics.
An admitted literal-area claim stays with the private process through final
PID publication, without detaching its entry roots for another retirement
check. It is released only after publication becomes visible. Same-PID apply
keeps import claims beside its prepared Task through the existing task-entry
terminal, so release snapshots include the installed argument roots.

Mailbox graph-copy admissions stay beside the installed entry and publication
credit until the Inbox appends or cancels that original entry. The running
resident's postcommit terminal releases the credit after the Inbox authority
returns. Same-owner queue conversion retains its output iterator through the
original row replacement. Tuple projection returns its claims to the caller,
which carries them through its existing root or interpreter-task publication
terminal. Native-fiber and pre-entry child exit reasons retain claims through
the existing exit-selection terminal; failed resume drops the unpublished
reason before releasing its claim.

Fresh ordinary BEAM births rotate across currently online homes; an explicit
scheduler option selects the birth home. Cross-home birth retains its startup
gate through parent link, monitor, alias, trace and reply publication. Only the
original acknowledgement installs final inherited state and releases entry.
The gate also withholds pre-entry terminal fanout, so a DOWN cannot overtake
the spawn reply. Cancellation closes that exact startup seat without opening
user execution or replaying child admission.

## Scheduler slots and run queues

`LatencyPolicy::SLOT_BUDGET` is 4,000 reductions. A drive turn observes halt,
expires timers, folds admitted arrivals and completions, services bounded
resident Actions, and leases one eligible BEAM resident for synchronous
dispatch. It then accounts work, applies the typed outcome, services collection,
spawn and terminal work, and restores or closes the resident.

Boundary work includes traps, socket/port delivery, distribution, host effects,
queries, child requests, file-device service and sibling controls. A second
resident-action drain after inbound effects prevents a newly runnable process
from being mistaken for quiescence. Retained work reports its actual wait
outcome, including `ResidentActionWait`, rather than `Drained`.
Empty off-VM service probes inspect their existing optional owner before
entering the large phase driver. Child and host-channel probes branch directly
on channel acceptance, preserving their original retained head and cutoff.
Inactive work creates no phase transport, allocation or replacement queue.

Run-lane membership is the scheduling authority. Sibling observers can read
queue depth but cannot steal another home's token. Priority and fairness rules
must preserve the same exact membership through park, wake, suspension,
introspection, callback and terminal retries. Native Rust work has no arbitrary
Rust reduction safepoints; its time is attributed separately rather than
reported as invented BEAM reductions, and native entry and continuation
wall-clock timing samples only when `long_schedule` observation is active.

Budget, call, BIF, send, receive and collection charging follows the
[reduction model](../design/scheduler/reduction-cost-model.md).
Receipts follow completed work through retries.
Scalar monitor and demonitor fronts share one original resident lease after
the control fetch and invocation budget boundary. Capacity and raw-count
receipt admission precede FIFO removal; empty BEAM queues skip unrelated front
classification while retained system work and prefix promotion stay ordered.
 Yielding BIF budget exhaustion
charges its logical work before surrendering physical allowance; private
service slices retain anti-spin bounds. A successful process-BIF return or
message removal honors the existing GC-desired yield before further bytecode.
Selected timer-reference construction attempts the physical young tail even
with sticky pressure. Only a capacity miss admits the complete root inventory;
the completed process-BIF return retains the same GC-desired yield.
Fitting local timer arms and wheel accesses also settle through the running
slot's existing effect lender. Self arms preadmit recipient and wheel capacity,
prepare the detached payload and reference, then publish the prevalidated return
before the infallible wheel and cohort commits. Compound payloads, suspension,
capacity misses and allocating duration results retain ordinary settlement.
A timer pass advances at most one hundred due heads through the same delivery
consumer, using one captured clock observation. It stops immediately when a
head retains a retry owner, so no later timer overtakes that source. This
matches the timeout scale of OTP's bounded wheel bump and avoids making a
receiver park between every already-due message.
Tokenless timed receive removal qualifies the original candidate before one
checked cancellation of its exact local receive-deadline entry. Candidate
commit and timeout reset then use the common process transaction without a
root-inventory admission. Missing or migrated entries, retained expiry and
trace work preserve the original owning path.




A selected distributed-spawn abandonment retains its original completion
across prepublication refusal. Its source retirement is a Service boundary:
it neither replays the callback nor turns an internal cleanup into an authored
schedule-out.

A Task retains its logical reduction allowance across positive-budget GC,
materialization and signal Service returns. Its accounting phase records the
ordinary prefix already published to Process and VM counters; running snapshots
and subsequent folds include only the remaining suffix. `ProcessImpl` remains
the sole owner of remaining reductions and virtual-work adjustment. True waits,
explicit yields, exhaustion, suspension and terminal completion close that allowance.
Postlease trace producers acknowledge their already published work. GC keeps
its direct public charge and debits any open interpreter allowance with that
same scaled cost, acknowledging it before the next ordinary fold. GC after a
closed turn does not reopen or debit an allowance. Running and parked
system-task collectors share this law. A spent allowance reaches ordinary
bytecode's authored call or return checkpoint, including zero-cost preparation;
it cannot resume an admitted native or BIF body. Instruction Service and GC
completion alone do not close the allowance. A retained post-dispatch collector
first finishes its original result and collection. Same-pid callback application moves the
allowance with the executing Task while its original caller parks closed.
Complete Task movement and rollback retain that scalar accounting state.

A selected signal pass takes its numeric limit from an open Task's remaining
`fcalls`; receive fetches use OTP's preferred allowance with the original
absolute bound. Taskless and RustHost signal service has no BEAM quota. The
Process keeps committed raw signal units and any CLA adjustment stretch across
physical Service refusal. Only a true signal budget boundary rounds and
publishes that combined receipt. A physical Service refusal retains the
receipt for the same signal invocation.

A native mailbox await closes at its accepted-send completion. Its earlier
prepublication preparation and refusal remain Service, even after arming the
mailbox-wait metadata. Physical schedule trace pairs and long-schedule timing
keep their slice policy; an implementation-only departure grants no new logical
allowance.

## Arrivals, signals, and wake invariants

A logical BEAM turn parks one outgoing local process MONITOR in its existing
origin metadata before looking up the target. This applies to live and dead
pids and resolved local names. Another resolved local process monitor, a same-target
non-message signal, a message to that live target, or actual schedule-out
publishes it. An actual local UNLINK retains its original call and correlation
until the MONITOR/UNLINK cohort and caller unlink mutation commit together;
unlinking an unlinked peer emits no signal and leaves the monitor pending. Self-sends and messages to an already dead target do not.
Dispatcher reentry, retained signal/materialization Service and same-turn native
restoration retain the pending request; quiet native budget refill declines it.
The completed-slot holder carries its original Service or schedule-out purpose,
so a positive-budget implementation return cannot publish a later monitor.
Actual receive/trap waits, explicit yields and reduction exhaustion publish
through that holder. Its existing FIFO retains the original result and close
across publication refusal. Demonitor cancels an unpublished request without a target withdrawal.

Unresolved local names publish their noproc DOWN immediately without arming a
caller self-fetch. Receive can fetch it; self introspection alone need not.
Native HostOp acknowledgements retain their separate immediate-publication
contract. These rules follow pinned OTP `proc_queue_signal`,
`erts_proc_sig_send_pending` and `prepend_pending_sig_maybe`; the unsettled
`monitor_publication_oracle` complements settled effect-script coverage.

There is one logical resident mailbox and accepted arrival order across BEAM
and Rust execution modes. Cross-home producers resolve an exact PID route,
admit a complete message/control batch to lazy `ArrivalIngress`, then post a
coalesced notice when its frontier becomes nonquiet. The receiver qualifies
that notice and folds the claimed prefix under its own lease. Nested replies
use transferable routes; the preparing home's local shortcut cannot become
another worker's delivery authority.

Single-scheduler delivery uses exact local resident admission without creating
a shared route or notice. Eligible same-owner copies may build directly into
the stopped receiver's inbox after reserving all roots, lane and trace work.
An older arrival, unsupported graph, trace/token requirement or capacity miss
keeps the staged path. A matching pending local MONITOR can join a quiet
receiver's direct copy: its canonical target maps reserve before copying, and
its target half installs before the copied message publishes under that same
stopped owner. A copy or admission miss retains the original monitor and
message for their queued cohort; it cannot stage an unprefixed copied message.
An active caller may retire its pending Action only after the existing guarded
arrival-front probe proves it empty and no earlier signal, trace, or required
prefix remains. A new same-VM monitor with no older parked monitor publishes
its origin without probing the target heap, including a sibling-owned target; the later
target half remains ordered. A sibling demonitor publishes its prepared signal
through the same route and pending-monitor transaction before removing the
caller origin. Custom tags keep owning settlement for postloan retirement.
The canonical BIF masks [flush] for an active single-process monitor; effects
that still request a flush retain their original OTP-helper continuation.
Aliases retain the queued cohort for a matching monitor at the shared alias
copy boundary, including owning settlement after Dispatcher declines.
PID sends and alias replies on a local shared route can copy directly into a
quiet stopped receiver's Inbox. The producer lock stays held through
publication, and the receiver must have an empty arrival-owner frontier with
no prior signals.
Alias liveness, effective priority, copy debit and signal units settle under
the same transaction. Reply-demonitor teardown retains its ordered signal
fold; an outstanding arrival, wake or unsupported receiver keeps the staged
path. Accepted direct publication consumes a one-shot reply alias even if
postpublication containment reports an incident.
Untraced sibling PID sends and alias replies may detach one immutable payload
inside the Dispatcher with a bounded work allowance. Physical detach work
includes discovery, validation and output passes; its allowance is independent
of the completed paid copy-word limit. A completed exact fee
without retained literal owners publishes through the original prepared route,
including a matching pending monitor prefix and the accepted receiver mode.
A pending detach, retained literal observation or publication refusal leaves the
source and original selected-send request unchanged for owning settlement.
The scheduler retains cancellation and unpublished output owners until the
running and heap loans restore, then retires them before a same-slot native
continuation. An occupied retirement seat blocks further fitting effects and
quiet native continuation. Accepted publication cannot return for replay even
when its wake callback panics; the durable arrival remains receiver-owned.
An unrelated pending monitor does not disable copying to another target.
An untraced self-alias send can copy through the running owner's fitting
message writer while the exact ingress frontier is quiet. It publishes an
alias signal, whose lifetime and priority remain subject to the receiver's
later ordered fold. A postlease continuation retains the same logical slot
and does not itself fold ordinary arrivals.
Accepted publication is never replayed after peer restoration or sender
settlement refuses. A selected local send retains its occurrence-expanded copy
observation with the original sender payload until final admission. The actual
accepted heap or Fragment placement selects alternate-send overhead; ordinary
PID/name fees depend only on the payload and preserve receiver heap fitting.
Receiver mode is captured at admission and remains the allocation policy for
that message even after a later mode change. Trace copies do not alter the payload receipt.
Final literal claims live only through the nonyielding publication boundary,
and a changed literal admission retains the source for owning preparation.
Taskful Fiber sends and their native request and mailbox-await continuations
retain the same Process-owned source across bounded detachment, final lookup
and copy settlement. Canceling an unpublished request withdraws that source
and retires its owners after the resident lease.

An Action or wake is a prompt to service the exact resident, not permission to
run bytecode. General Service owns ordered signal folding and retained trace,
build and introspection work. Suspended and exhausted-receive residents can
need immediate service while remaining ineligible for bytecode. Committed
progress keeps service eligible; genuine storage refusal retains retry backoff.
An empty BEAM run lane with already due Service work is not idle. The slot
driver advances that owner through another bounded pass before reporting an
Action wait to ordinary, boot or embedded drivers, so an accepted control and
message cohort cannot wait for an unrelated idle poll between its entries.

Required self-observation and receive service capture a fixed accepted control
prefix. They consume committed fronts from that claim and leave later arrivals
staged. The interrupted opcode alone acknowledges its completion receipt.
Receive candidates keep their exact lane and seat while service refreshes
scalar generation coordinates. Priority alias messages in a completed cohort
join their lane together. An unfinished prefix, alias conversion or trace
change cannot be bypassed by a later message.

Fatal signal folding preserves the accepted prefix ahead of death and answers
the remaining relationship requests through canonical exit cleanup. It does
not discard signals while searching for a kill. A counted direct kill can
retire unresumable opcode progress but still owes the original prefix and
retryable terminal. A trapped linked exit remains ordered mailbox data where
its operation's interruption contract requires that.

Native receive fences the exact empty check and waiter publication against
lost arrival. Source preparation retains the unread entry and complete roots
until independent payload, trace, sequence and result ownership are prepared.
Commit removes it once and updates counts and cursor atomically with terminal
arbitration against cancellation/close. Notifications never own unread mail.
Fiber trap polling also settles the original enqueue receive-trace cohort
before removing a mailbox entry or resuming Rust. Trace preparation or
publication refusal retains the trap notification and schedules the existing
general Service; it cannot consume the trace's bookmarked source first.
The detailed endpoint and timeout contracts live in
[ProcessHome receive](../design/process/process-home-mailbox.md).

Foreign no-force process-info uses the existing fixed-home query lane before
target prefix service. A standalone scheduler uses that same read under its
sole local owner, without requiring sibling transport wiring. Only the actual
nonrunning owner can qualify the read.
Pending control signals, unclaimed ingress, unread arrivals beyond the inner
prefix, required prefix work, frozen collection sources and owner movement
reject it. Old inner messages alone do not. BEAM, taskless and borrowable
RustHost scopes reuse the selected introspection snapshot and detached reply
builders with their complete root inventories, without target heap allocation.
Pending births can serve source-free Process fields through the same builder;
requests needing their uninstalled execution or birth sources retain fallback.

The original caller retains its validated call, item receipt and logical
allowance in its existing materialization seat. This owner-control wait is
private Service, with no BEAM trap, receive marker or pending-monitor flush.
A generation-qualified completion installs the frozen result once; caller
allocation refusal retains that exact result. Busy, moving and unavailable
homes return the original invocation to ordered signal transport. Missing
owners produce `undefined` without an item debit or receive-cursor change.
Completion consumption rechecks the caller's current directory home. Moving
or refused forwarding retains the same envelope in the existing trusted HostOp
FIFO; a settled destination receives that original frozen result. Complete Task
transfer preserves its call and logical allowance. Caller exit and stale
completion retire detached owners after resident loans.

## Multiple schedulers and owner movement

`SchedulerSet` builds sibling homes over one Environment. Scheduler IDs are
one-based. The base PID placement projection and static overrides route toward
an owner; exact current directory and arrival claims decide delivery.

Reducing `schedulers_online` prevents fresh ordinary bytecode execution on
offline homes while those workers continue ingress, timers, finalizers and
control work. Unbound BEAM residents and pending spawn intents evacuate through
the owner-granted complete-body handoff. Explicitly bound residents remain
queued at their original home until it returns online. A running slot finishes
its original budget before its home acknowledges the transition. The visible
count changes at request activation; the caller result waits for physical-home
acknowledgements. Native bodies retain their home.

Movement transfers the complete original Process, heap and Task. The source
retains a nonrunnable Migrating placeholder and a preadmitted inverse rollback.
Destination seating precedes pinned route publication and acknowledgement;
only that acknowledgement frees the source placeholder. Arrival claims,
timers, effects and pending locators are restored or restamped under their
original guards. Allocation refusal retains the original flight or exact
installed target custody. No RunLease crosses workers, no split Process/Task
transport exists, and no thief selects a resident.

Fiber/thread-affine state and parked callback ancestry constrain movement.
The source services unrelated residents during a pending handoff. Halt
arbitration permits prepared movement publication only under the shared halt
authority, without allocation or user retirement inside that guard.

Node-wide observations collect every home's contribution and restore global
ordering. Shared ETS/environment snapshots do not excuse missing sibling
acknowledgements, including offline homes. Port IDs use one VM sequence while
port tables stay local. Applied-ingress fences repeat when settling one home
routes work after another has arrived; a consumed marker alone is not a
quiescence proof. Stopped workers fail their waiter rather than strand it.

Selected binary-split output first attempts one nonmoving cursor cohort under
the original interpreter root owner. A miss retains its existing prepared-plan
and complete-inventory installation route. The scheduler does not build a
second root holder or advance split progress before accumulator publication.

## Traps, fibers, and same-pid application

Async BIFs park in TrapWaiting and resume through indexed completion service;
unrelated mailbox input cannot resume their continuation. A completed future
supplies a move-only resume recipe with one terminal result. Result construction
uses the parked resident's exact complete roots and publishes before user code
can continue. Failure/cancellation retires its original sources outside loans.
Do not replace pending-work indices with a full resident scan.

Exit interruption retains signal order. Fatal and direct exits interrupt
ordinary traps; a trapped linked exit can remain behind the in-flight operation.
The retained hard `code:load_binary/3` candidate is a distinct barrier: its
validated scan and final publication complete before queued exits are delivered,
with no post-call user instruction. Purge liveness replies still settle through
the exact original reply fences.

Async, Thread and Fiber homes, services and external `with_process` callers use
one PID, dictionary, mailbox and resource owner for interpreted same-pid calls.
Only one Rust/BEAM continuation executes at a time. Thread receive/probe keeps
its original OS thread and pool permit. Fiber parks its actual coroutine and
boot Task under complete roots and resumes on the original scheduler thread.
If a Fiber's BEAM child returns with an ordered mailbox-mode conversion still
pending, Service retains that Task and its one result until the marker retires.
Signal and system-task work runs with the child's complete moving roots before
the opaque Fiber resumes. Fatal exit and VM close can retire the parked caller.
Cancellation, panic, future drop and VM stop retire the original body through
the common terminal authority.

Resident request admission reserves the host send recipe holder before alias
or monitor publication. Storage refusal returns the complete original request
to the trusted FIFO head. The accepted tail moves that preadmitted holder into
send preflight without allocation; BEAM Fiber restores the recipe directly in
its existing Task send state. Cross-home local requests retain their prepared
monitor and demonitor in one active-only holder, reserved before either
delivery is prepared or published. Fiber group installation writes refused
source custody back to the caller and returns only scalar status through the
Task loan. Source retirement remains outside resident loans.

A process-aware callback parks its actual caller Task while child execution
uses the same heap and moved dictionary. Count, root visitation and process-code
scans walk the actual ancestor chain, including native banks and exact code
leases. Normal completion restores the caller before invoking its one-shot
Rust result transform. Publication refusal retains that completion, never
repeats the callback. Parked ancestry prevents unsupported migration.

RustHost activation, arrivals and demand-driven receive use the same bounded
General Service lane. Idle hosts require no global drive/collection polling.
A prompt acknowledgement lasts until real owner entry, so repeated
cancel/rearm cannot replenish the producer lane without service.

The [process contract](../design/process/rust-beam-process-convergence.md) and
[same-pid apply contract](../design/process/rust-beam-process-convergence.md#process-owned-apply-transition) own the detailed
home, nesting, cancellation and original-caller restoration rules.

The [native-function guide](../guides/native-functions.md#call-beam-from-a-process-aware-function)
shows the supported owned callback boundary.

## I/O, distribution, and host effects

Before parking, the scheduler checks accepted host, bounded external and child
spawn ingress as well as its I/O queues. Trusted channel lookahead retains the
original FIFO head through admission and shutdown. A queued suffix behind a
refused operation does not make the scheduler executable; child ingress uses
its original route owner to distinguish ready work from movement refusal. Successful selected apply
and off-thread send phases advance without a timer sleep; a refused phase
keeps its original source and retry backoff. A productive bounded detach slice
prompts the next outer pass without extending the current slice. Completing a Rust-host operation
can expose a queued apply in the same slot. Off-thread local calls and bare
sends publish through the same accepted arrival frontier, so a completed call
cannot bypass earlier staged info or cast messages. A refused call retains its
original monitored reply route and source until the same publication retries. Timer prompts reuse an already
armed earlier deadline, while an earlier new deadline admits its own wake.


Distribution adapters and Rust hosts produce owned effects. Only the scheduler
consumer mutates resident state. `DistInbox` handles delivery, relationships,
exit, spawn and node events; wire output returns to the outer node driver.
Outbound categories preserve their own prepare/commit transactions and merge
by per-scheduler commit stamp when claimed. The driver retains the whole claim
before awaiting so dropping a drive future cannot lose committed output.

Dynamic distribution stop fences ingress, folds old-incarnation relationships
and discards undeliverable output before resetting identity. No ordinary BEAM
slot runs in that final system drain. Internal PIDs and validated local keys
remain usable across identity projection changes.

Trusted compiled-in host effects use the unbounded first-party lane. External
Node ingress is bounded, awaits capacity off-thread, and drains in bounded
bursts. Reply, cancellation and target exit arbitrate through one original
call route. A native-only remote refusal remains typed; the older push-only
substrate monitor retains its explicit DOWN(noconnection) behavior when its
already-returned reference cannot route.

Classic-inet owner transfer first installs the caller's final trap, pauses and
quiesces the reader, then delivers the entire pre-cutoff prefix under the old
owner before granting the target. Retained delivery suffixes and a fresh
registry drain complete before provider cutoff. Fatal signals precede forwarding
and ownership publication. Before cutoff, admission refusal rolls back; after
pause, cancellation/target refusal fails closed with the old owner retained and
the provider passive. Target rejection retains OTP's partial matching-prefix
effects without consuming unrelated mailbox data.

Busy-port commands retain the original unsent request through drain-only
waiting and requalify eligibility on reoffer; accepted callbacks never repeat.
`nosuspend` checks busy state before decoding command data. Packet overflow
uses the canonical Port exit. Port links preserve their exact admission,
priority option and consumed-EXIT facts across retries; a late missing Port
cannot synthesize an already consumed EXIT. Connected ownership is separate
from links.

Synchronous port/monitor cleanup does not require an entered Tokio runtime.
Host-backed open and other runtime-dependent recipes check availability before
source detachment or publication. Close-only paths still physically release
sockets and OS children after the enter guard is gone. Resource finalization
uses the owning kernel's no-process callback environment and ordinary target
routing, not fabricated sender state or an off-thread resident borrow.

## Code publication and boot

One immutable ModuleRegistry snapshot joins exact activated dispatch owners,
exports, functions and ETF entry visibility. CodeServer remains the callable
current/old lifecycle owner. Batch seed and preload admission prepares both
under the CodeServer writer before either changes, then commits and publishes
without a fallible gap. The registry writer suspends permanent call-link
admission through the dispatch and trace commit, including native sealing;
concurrent new entries defer to that writer instead of observing a partial
cohort. A failed batch aborts all staged members. Independent
VMs activate their own identities even from identical portable seeds.
A selected pending MFA spawn seeds its private child with the admitted current
callable lease only when it matches the resolved activated module. A changed or
unpublished generation keeps the existing activated-module fallback. Failed
births release the lease before any child is published.

Readers retain the exact generations in their snapshot. Deletion removes
current callable/dispatch views atomically while preserving monotonic already
admitted ETF export visibility. Native artifacts and bindings do not replace
that module or generation authority. Selected bounded integer native invocation
uses the existing bank/root loan and escape transaction; unsupported admission
retains canonical dispatch. Details live in the
[native execution contract](../design/native/native-execution-contract.md).

Each dispatcher entry borrows VM services from Environment and one ArcSwap
publication guard. Settlement releases that guard before re-entry acquires the
latest code view. Init-argument cache refresh takes only a brief environment
read lock before lending its cached owner beside the disjoint cleanup spare.
Retained code, purge, ETS and init operations clone their exact required owners
at admission; ordinary context construction clones no shared service handles.

Dispatcher-backed term-control entries use the Task's lexical workspace
attachment before borrowing the original process-BIF context.
Workspace admission remains fallible; refusal keeps ordinary bytecode in charge.

The direct `scoped-transaction-jit` candidate uses the same selected Task,
Dispatcher, lexical workspace and pending-operation owners. Its word-free
outcomes settle through the ordinary scheduler paths after the loan closes.
Completed source offers are one-shot and source-qualified; a queued Service
can inspect a ready transaction without changing the existing scheduling or
reduction allowance. The candidate remains default off while its complete
consumer and failure controls are qualified.

`BootExecutor` runs real boot directives through the embedded interpreter.
Direct driver admission is fallible and unpublished until complete. Boot
metadata records the owning script header, selected root and original init
identity; helper scripts and name-registry edits do not replace them. Minimal
application-only runtimes do not implicitly start init. Group-leader
inheritance selects registered user or the live init fallback so application
masters keep working after the transient boot driver exits.

Boot directive failures carry their detached BEAM reasons in typed
`BootExecError` variants. Protocol classification reads bounded tag/scalar
roles without serializing the reason. Bounded diagnostic formatting is
separate and marks unavailable/truncated values. Driver wiring errors,
interpreter crashes, wedges and watchdogs have distinct variants; consumers
must not parse Display text to discover a failure class. The
[boot design](../design/boot-startup.md) owns the complete startup protocol.

## Garbage collection and limits

One `RootInventory` covers Process, Task, Store-held work, inbox, timers and
startup cleanup. Running, both hibernate forms and taskless collection use
typed lifecycle scopes of that schema. Exhaustive owner-shape classification
seals root authorities; no alternate nested borrow supplies a partial list.
Term and RegionSet storage use safe initialized buffers and typed cold records.

Every moving build reserves and qualifies its complete roots before replacing
storage. Refusal retains the original roots and unpublished result. A fitting
nonmoving write can avoid full enumeration only while exact source pins,
publication and destination remain qualified. A moving fallback rejoins the
same holder and complete inventory. Deterministic inventory/schema rejection
is fatal containment, not an endless allocation retry.

Binary append, exception, module-info, native-record, map and semantic-result
transactions keep their original request and destination snapshot through
collection. Committed earlier effects and body work cannot be repeated when
later exception/result allocation refuses. Caught handler registers publish as
one transaction. Off-heap message accounting passes its policy to collection
completion so fragment credit survives the sweep.

Source-free native outbound recipes build in the kernel's private bounded
scratch heap. They neither enumerate nor mutate the sender's resident roots.
Selected off-VM calls, sends and eval arguments reuse that same empty cache.
The original source and plan remain available on precommit storage refusal.
Resident trace labels and paid send sources retain their existing bounded
root-qualified detach path. Scratch storage retires before the kernel's
original term lease during shutdown.

RustHost dispatch requests collection from committed young occupancy,
received fragments, cold allocation, binary credit or max-heap pressure.
Unpressured inline messages need no collection. Existing Minor escalation and
occupied Old space select a stronger request, while explicit Major requests
retain precedence. These constant-time hints do not replace the collector's
exact root-qualified max-heap admission.

An admitted literal release precedes new ordinary native GC, even before its
original dependency is ready. Canonical release service advances that dependency
and its Major can subsume an already queued Minor. An existing retained GC
continuation keeps its original progress and purpose.
Unread messages do not postpone an admitted RustHost collection. Both runtime
compositions preserve the complete Inbox and its exact off-heap exclusion.
Native-only builds retain process visitation ordinals; its collector alone
admits message and label slots as a verified prefix of the same complete bank.
Fragment carrier positions follow the assigned slots. Frozen collection phases
leave new arrivals staged until resumption; terminal takeover discards the
original marks before changing that source.

Process limits, heap sizing and combined BEAM heap/stack accounting remain
owner-enforced bounds. Max-heap termination may mark Exiting before selecting
its terminal; that status alone does not own exit fanout or skip cleanup.
An accepted persistent-literal copy freezes ordinary Taskless and Rust-host
heap mutation. Once an exact owner exit is selected, its terminal prefix and
reason construction may still use the complete root inventory to finish the
irreversible close. The release request and receipt remain pending until close
drops the heap and publishes the exact resident generation as Dead.
Unread mailbox storage, detached message roles and shared backings must retain
truthful accounting through collection, transfer and final release. Broader
cold-family and literal-copy parity obligations remain open below.

ETF decoding first admits the original semantic Young request. If its bounded
nonmoving cursor then declines physical storage, the existing selected decoder
performs complete-root growth. A smaller retained Old reserve or cold directory
must not turn that physical miss into repeated billed Minor collections. The
cursor-build decision is shared with interpreter settlement. Each caller
prepares its actual destination after measurement and policy admission, before
construction; only the caller publishes that completed result.

The test-only running-root counters also count allocation requests from root
counting through completed collection and root writeback. An installed-provider
real-bytecode control checks each warmed fitting Minor at this boundary, with
fresh live Young data and retained Old data. BIF result construction and its
completion holder precede the collection boundary and remain separate costs.

## Shutdown

Any sibling can request the VM's shared halt transaction. Immediate halt
reserves its winner before sealing admission, publishes the final code despite
contained close incidents, and permits no further process slots. Runtime
owners keep driving teardown, port/distribution and fence work until quiescent;
refusing the whole drive turn would strand that work.

`init:stop` is cooperative application drain. The original init relay consumes
one control, keeps callback term/code admission and I/O forwarding live, and
waits for the actual application-controller path. After application cleanup,
it sends the prepared shutdown EXIT to the exact boot Heart and waits for that
process before sealing. Reboot uses its separate sentinel without Heart
SHUT_DOWN. Immediate halt can supersede the pending drain, but later stop
controls cannot replay it.

OTP's interpreted application controller owns application order and termination
policy. The runtime drives schedulers, timers and I/O until the managed tree
exits or its bounded drain expires, then joins workers. Minimal runtimes without
that controller retain the explicit fallback. Node-down draining preserves the
first reason and bounds elapsed time from that verdict even under continuously
runnable work; it does not wait for unrelated idle external capabilities.

Process cleanup propagates links/monitors, unregisters names, clears placement,
cancels traps/timers, closes ports/sockets, releases ETS ownership/fixations and
retires native resources. Scheduler Drop consumes its single shutdown authority
on the home thread, resolves abandoned lease recovery and closes every resident.
Fiber destruction must stay on its pinned thread. Startup failures retain their
original pending cleanup rather than minting a replacement terminal.

Ordinary local teardown releases fixations even on surviving siblings' ETS
tables. Storage refusal retains the exact cleanup cursor and finite backoff;
Drop may wait, but cannot report successful release while keeping fixations.
Immediate whole-VM halt has its separate allocation-free table-deletion rule
and suppresses heir publication. Only the last scheduler owner seals shared
code and term admission. A consumed kernel reaches lower destruction with an
empty resident/host/fiber graph.

Resource shutdown rejects new callback allocation and drains reserved payloads
through the resource domain. If no scheduler remains after abnormal teardown,
final attachment destruction uses contained Rust Drop rather than invoking
custom callbacks on an arbitrary thread. The
[finalization design](../design/native/rustler-resource-finalization.md) owns
that lifecycle.

Signal-fold preparation qualifies the exact BEAM candidate, trace holder,
encode fence and required prefix through one lease before canonical admission.
The original Process retains its fold holder across publication retries.
Completed signal counts settle once into the co-owned Process and open Task
under one lease, then publish the same visible debit to runtime metrics.
Non-BEAM owners share that receipt settlement and retain their existing fold
preparation.

## Observability and scheduler controls

Trace events, process/system information, statistics and monitor messages are
BEAM compatibility surfaces. They observe the original process, physical home,
mailbox and continuation even while Rust or callback work is parked. Trace
publication prepares its source, destination and route before commit; retries
retain that exact event and cannot repeat user tracer callbacks. Required
exception/exit events settle before handler entry or physical close.

Bulk/session trace changes visit canonical process seats and local ports under
the original lifecycle grants. Future defaults publish only after existing
visits complete for selectors with future semantics. Priority reception
readback joins current links, monitors and live aliases rather than a cached
flag or presence of old unread priority messages.

Scheduler/runnable profile events are edge-triggered: budget exhaustion alone
does not make a runnable process inactive. Microstate phases track actual aux,
emulator, GC, sleep and other boundaries in the VM's shared owner. Nested VM
entry pauses and restores the outer span. Reset preserves the active phase
while restarting its interval.

CPU binding requests retain exact VM/home/generation and apply on the owning
thread. Setters return the prior policy after admission without waiting for
thread syscalls; only successful syscalls change realized assignments. A
thread-bound guard restores the original affinity mask before the host thread
is reused. Linux capture/restoration uses rustix. Other platforms report
unsupported binding; boot `+sbt` requires support/topology, while `+stbt` can
retain unbound policy. Logical dirty-CPU seats gate future callback admission
without creating another physical pool or interrupting active callbacks.

`test-observability` adds diagnostic root/work/authority and code-service
counters; ordinary builds omit them. It preserves native-only composition by
forwarding observers only to already enabled optional BEAM dependencies.
Running-root counters describe examined X/Y/other slots, including conservative
initialized extents. They do not claim to cover taskless or hibernate
collections; the collector aggregate does. Wall-time sums can overlap and are
not CPU-time shares. Normal-release measurements must not use observer builds.
`fault-inject` adds test race/refusal hooks. Named direct-crate benchmark and
scoped experiment features grant only their declared workload/capability.
`unsafe-jit` is default off and does not grant broad generated-entry acceptance;
scoped unsafe permissions remain with their audited modules and governing ADRs.

## Failure behavior and current limitations

User-supplied format/protocol/configuration failures return typed errors or
terminate the affected process with BEAM semantics. Missing tasks, duplicate
queue membership, cross-thread fiber polling, invalid root schemas and ownership
joins are framework invariant failures. Do not continue with corrupted state.
The runtime is not an in-process hostile-tenant security boundary.

Open work and qualified observations:

- Multi-scheduling block/unblock flags do not yet suspend scheduler owners;
  system information must not invent a blocked state.
- Reduction snapshots can include the caller's in-flight turn without stopping
  every sibling at one simultaneous instant.
- Runtime CPU statistics cover sampled scheduler turns and attributed blocking
  callbacks, including dirty work whose caller died. Ongoing sibling/worker
  prefixes and other off-slot producers remain incomplete; unsupported sampling
  returns `notsup`.
- Reclaimed-GC words omit some boxed payloads, some system-monitor fields remain
  approximate, and busy-port/distribution events require real implemented
  backpressure. These do not establish complete OTP accounting parity.
- Message cold-family geometry and literal-copy accounting retain their
  explicit parity obligations. Fiber boot-bank cost, broader generated
  execution, native lifecycle acceptance and whole-runtime performance recovery
  remain in the [runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md)
  and [continuation plan](../plans/runtime-architecture-continuation.md).

## Verification and design evidence

Use real committed BEAM fixtures, pinned-OTP differentials and affected
root/resource/cancellation tests. Native-only and feature-unified consumers
must preserve their composition. Focused checks serve implementation questions;
integrated gate, workspace nextest and preflight follow the
[working loop](../process/loop.md).

Useful scheduler suites include `multi_scheduler_stress`,
`pinned_residency_delivery`, `cross_sched_signal_routing`,
`cross_sched_timer_delivery`, `cross_sched_bare_receive_wakeup`,
`signal_message_arrival_order`, `trap_interrupt_signal_preservation`,
`purge_live_frame_oracle`, `hibernate`, `fiber_integration`, `fiber_effects`,
`native_host_heap_residency`, `shutdown_drain`, `shutdown_live_set`,
`vm_environment_isolation`, `scheduler_profile_oracle`, and
`selected_call_trace_oracle`. Many require `test-observability`; Cargo.toml
records the exact test requirements. Kernel and Store unit tests cover lease,
close, refusal, restore and queue-membership laws.

Movement changes require complete-body rollback, route/arrival preservation,
root and resource coverage, not only a fresh-child placement test. Mailbox
identity tests inspect the original value in its receiver: process-info copies
cannot establish original object identity. Shutdown coverage distinguishes
logical close from real socket EOF/rebind and OS-child termination.

Related authorities:

- [Runtime ownership and handoffs](../design/runtime-authority-protocols.md)
- [Scheduler concurrency](../design/scheduler/concurrency-run-loop.md)
- [Multiple schedulers](../design/scheduler/multi-scheduler-runtime.md)
- [Owner movement](../design/runtime-authority-protocols.md#movement-and-supported-scheduler-changes)
- [Process and same-pid contract](../design/process/rust-beam-process-convergence.md)
- [Shared mailbox](../design/process/process-home-mailbox.md)
- [Reduction accounting](../design/scheduler/reduction-cost-model.md)
- [Observability](../design/observability/beam-observability-surface.md)
- [Boot](../design/boot-startup.md)

Physical choices are revisable through complete real consumers. An isolated
layout or microbenchmark result does not qualify whole-runtime speed; current
standing and the retained performance reference belong to
[performance status](../perf/status.md) and the
[C1/C3 recovery lessons](../perf/c1-c3-recovery-lessons.md).
