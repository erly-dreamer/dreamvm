# Runtime ownership and handoff protocols

Status: Selected by the
[runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md).
Current C1/C3 and bounded native consumers implement parts of this contract;
general mixed-language handoff and resident movement remain unfinished.

## Purpose

Keep semantic identity, storage lifetime, process mutation, arrival ordering,
execution, and code lifetime distinct. These are roles, not a requirement to
allocate a separate receipt, wrapper, or table for every operation. A private
type can combine roles when their lifetime and exclusivity remain explicit.

The [operation-cost design](runtime-operation-costs.md) makes ordinary work
inexpensive under these contracts. The [process design](process/rust-beam-process-convergence.md)
selects same-pid Rust/BEAM handoff. Physical choices may change through complete
consumers; past layout selection is not proof of present operation cost.

## Authorities

| Role | Authority | Does not grant |
| --- | --- | --- |
| VM semantic context | Canonical identity and VM-qualified semantic lookup | Graph lifetime or process execution |
| Process heap owner | Mutable direct and typed cold storage | Another process, thread, or current code generation |
| Canonical Fragment | Immutable graph, roots, manifests, external leases | A borrow into a mutable process heap |
| Root inventory | Exact mutable locations needed by moving work | Ownership inferred from stack or capacity |
| Arrival authority | Exact accepted order, target generation, route and wake | Mutable resident access |
| Resident | One lifecycle, mailbox, process state, and active mode | Concurrent Rust and BEAM continuations |
| Execution lease | Exclusive current mutation/execution | Implicit ingress or code-generation ownership |
| Process operations | Scoped named effects and owned observations | Raw Store, resident, or heap escape |
| Host endpoint | Request, notification, independent completion | An unread mailbox or borrowed process word |
| Code server | Current/old generation and literal lifecycle | Native text ownership |
| Native service | VM-local artifacts and exact generation bindings | Generation lifecycle or an activation |
| Binding lease | One active or parked native use | Admission of unrelated code or another VM |
| Statepoint descriptor | Logical roots, effects, source, and reconstruction | Mutable state or code lifetime |

Current implementations use RegionSetOwner, ArrivalIngress, ResidentStore,
RunLease, ResidentOps, NativeCodeService, and CodeBindingLease for these roles.
Replacing a physical form does not collapse the roles or restore the old
owning-value runtime.

## Storage access and moving work

A word is inert bits. Exact live owner and lexical authority qualify its range,
start, kind, generation, and payload before access. Reuse a valid reader within
its scope. Do not repeatedly scan unrelated storage, and do not keep views
through invalidating mutation, collection, suspension, or handoff.

Fitting construction reserves actual output first and commits into the original
owner. Moving work prepares a candidate while preserving the source, collects
complete roots, rewrites roots and interiors, publishes once, and retires the
source. Refusal retains the correct original owner and values. An in-place
alternative also completes all fallible planning before irreversible mutation.

Every paused preparation is either independently owned or an enumerated
process-root holder. Root counts alone do not prove coverage. Literal origins,
external leases, resources, manifests, aliases, and final-owner accounting
survive construction, collection, transfer, cancellation, and close.

Current B5 and heap-only resident messages are implementation controls.
Preserving old storage, independent growth, and immutable mailbox backing are
open choices under their own safety/resource evidence. No choice gives a
borrowed process pointer to a shared graph.

## Arrival and mailbox ordering

One accepted arrival sequence includes messages and relationship/control
signals. Causally prior work is reconciled before an exact receive or
inspection answer. Priority handling retains its separate qualified order.
A wake is a prompt, not permission to execute or evidence of empty mail.

The empty-check and waiter installation fence prevents lost arrivals. Local
same-owner delivery may remain local. Cross-owner producers stage before wake
and validate exact target generation and close state. A numeric scheduler home
is not routing or ownership authority.

Unread values remain observable in the one logical mailbox across modes.
Source preparation does not remove them prematurely. A committed take creates
an independent result and updates counts exactly once. Required trace and
sequence state settle before user code observes delivery. No hidden channel,
tracker, or prefetched batch reconstructs a second unread queue.

The [ProcessHome design](process/process-home-mailbox.md) resolves receive,
cancel, timeout, close, and endpoint cost. It does not freeze one synchronized
state for every local preparation phase.

## Exclusive process execution

The resident has one legal pending or active execution mode. Run membership,
lease ownership, lifecycle, and attachment generations cannot describe two
simultaneous activations. Scoped process operations borrow the original
execution context and expose neither a transferable lease nor another mutable
process object.

External Rust homes own their user continuation but do not borrow resident
storage. Signals, inspection, close, and scheduler control remain owner work.
A parked parent cannot execute while its child owns the process. Native-only
processes retain lazy BEAM execution storage.

Birth, activation, failure, and teardown conserve one pid, one resident,
resource reservations, attachment and home permits, and one terminal.
Sequential notification follows state publication. A duplicated or stale
notification cannot acquire execution authority.

## Parent publication and reentry

General apply consumes the exclusive context, materializes owned arguments and
parent state, parks the native attachment, and gives the same resident an active
BEAM child. Publication precedes dispatch. Child moving GC, receive, yield,
exception, tracing, or reload sees complete roots and logical state.

The parent retains the required continuation, reductions, interrupt state,
exception edge, committed-effect phase, and any exact code lease. It is not a
machine stack, raw return address, or hidden helper process. The child reaches
one result, exception, cancellation, or process terminal before a legal parent
resumes under fresh authority.

An interpreted child can establish this protocol before broad generated
execution. Native execution later consumes the same logical handoff. A bounded
nonmoving leaf can avoid general publication only with exact effect, lifetime,
and failure facts.

## Effects, exception, and cancellation

An effect has one irreversible commit. Source refusal, destination refusal,
child failure, deoptimization, and tracing takeover retain the actual pending
work and paid phase. They cannot restart committed work or create a second
terminal. Exceptions reconstruct class, reason, stack, and frame state through
the same interpreter contract.

Cancellation follows the public operation's explicit linearization rules.
Pending receive cannot silently lose unread mail under a cancellation-safe
claim. Apply cancellation cannot resume a parent while its child is active.
All owned partial graphs and results retire once, including abandoned outcomes.

## Close and lifetime

Close revokes new execution and effects, wakes waiters, settles mandatory owned
work, and retires resident state. A notification or result cell can outlive the
resident safely under its own lifetime. Arbitrary Rust polling or a client
acknowledgement is not a prerequisite for process death and resident cleanup.

Thread-affine state, live OS threads, resources, and permits still follow actual
owner lifetime. A process may be BEAM-visible as dead while uninterruptible
host work finishes. That work cannot resume a child or regain process rights.
Panic containment keeps remaining cleanup owners live and consumes each once.

## Movement and supported scheduler changes

A supported transfer quiesces the original
execution owner, conserves complete resident state and ordered ingress, updates
route epochs, and admits the destination before it can execute. Placement policy
cannot steal ownership by looking up a pid. Pinned attachments retain final
thread rules or refuse movement safely.

Online-scheduler changes must match supported process and accounting semantics.
A global capacity number is not a physical scheduler-id implementation. Close,
offline, stale route, failed destination, and shutdown preserve one owner and
terminal. Optional balancing and NUMA policy follow measured need.

Explicit `{scheduler, N}` spawn placement seats the child in the selected final
owner before reporting success. Source preparation and target admission must
have complete failure cleanup without a visible orphan child. Scheduler binding
and online-set changes follow pinned OTP's bound/unbound rules; do not treat
all processes as movable or silently discard a validated scheduler id.
Pinned OTP validates both spawn placement and `process_flag(scheduler, N)`
against the configured total, not the online count. Zero means unbound. A
positive offline target is valid, but its bound process cannot execute BEAM
instructions until that scheduler is online. The pinned source authorities
are the scheduler branches in `erts/emulator/beam/erl_process.c` spawn-option
parsing and `erts/emulator/beam/bif.c` `process_flag/2`.

Transfer consumes a quiescent owner grant and restamps the current arrival route
before destination execution. Refusal leaves the original owner responsible
and cannot strand accepted ingress. Final-thread attachments either remain on
their legal owner or terminalize there before thread retirement. A numeric home
fallback or generic destructor on another thread is not a recovery mechanism.

## Native code lifetime

VM-neutral source identity, sealed text, committed code generation, service
binding, and activation lease are different facts. The code server alone owns
generation lifecycle. The service binds exact current/old capability and text;
active and parked execution own required leases.

Ordinary external calls resolve current code; retained local calls preserve
the admitted generation. Identical bytes or shared immutable text do not merge
VMs, literals, or generation rights. Stale compilation and purge cannot publish
an invalid view. The [native execution contract](native/native-execution-contract.md)
keeps the detailed publication and loader law.

## Proving a change

Use the existing producer and consumer, exact independent interpreter/OTP
controls, and focused ownership/failure tests. Validate roots, ordering,
linearization, generation, terminal, memory, and actual cost at the boundary
which changes. Required unsafe-foundation proof remains scoped to its kernel.

Do not reconstruct completed migration chronology as a new gating ledger.
A prototype answers a bounded question; integrated cutover qualifies and
removes the superseded implementation. Public docs describe available behavior
only when its consumer is activated.
