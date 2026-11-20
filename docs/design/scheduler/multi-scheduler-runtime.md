# Multi-scheduler runtime

Status: Current.

DREAM runs BEAM work on dedicated scheduler threads. Each scheduler owns one
resident store and its run lanes; all schedulers in one VM share the VM
environment. Tokio remains a separate executor for asynchronous I/O and other
work that must not block a scheduler.

This page describes the current runtime. [ADR 0014](../../decisions/0014-multi-scheduler-runtime.md)
records the decision to use dedicated scheduler threads, and
[ADR 0022](../../decisions/0022-decouple-delivery-from-scheduler-placement.md) records the
placement-independent delivery model. The crate-level ownership rules live in the
[`dreamvm-core-actor` scope](../../crates/dreamvm-core-actor.md) and
[`dreamvm-core-exec` scope](../../crates/dreamvm-core-exec.md).
[ADR 0043](../../decisions/0043-join-pid-admission-resident-and-transfer-authority.md)
owns the replacement contract and explicitly retains this thread topology.

## Topology

```text
                        Arc<Environment>
              atoms, code, ETS, BIFs, registries, metrics
                               |
          +--------------------+--------------------+
          |                    |                    |
     Scheduler 1          Scheduler 2          Scheduler N
     OS thread            OS thread            OS thread
     ProcessKernel        ProcessKernel        ProcessKernel
     ResidentStore        ResidentStore        ResidentStore
     SchedulerIo          SchedulerIo          SchedulerIo
          |                    |                    |
          +--------------------+--------------------+
                               |
                      shared Tokio runtime
                  I/O drivers and async tasks
```

[`SchedulerSet`](../../../crates/dreamvm-sched/src/scheduler_set.rs) builds the
schedulers over one `Arc<Environment>` and one pid generator. Each scheduler
has a one-based `SchedulerId`, a `ProcessKernel`, I/O state, slot counters,
caches, and profiling state. The kernel owns resident-independent
`ProcessState` beside the `ResidentStore`; the Store owns boxed resident bodies
and intrusive run lanes. Atoms, code, ETS, persistent terms, native imports,
resource registries, runtime metrics, scheduler counts, the halt latch, and the
static placement directory are VM-wide.

The scheduler count comes from `+S`; without an explicit value, release builds
use the host's available parallelism. `+S N:M` creates and drives `N` physical
schedulers with `M` initially eligible for ordinary bytecode execution. Offline
workers continue system service; online changes evacuate eligible unbound BEAM
residents and retain explicitly bound residents parked at their selected home. Unconfigured debug
test binaries use a smaller default so a workspace test run does not multiply
its thread count by the host CPU count. `erlang:system_info(schedulers)` and
`schedulers_online` read these per-VM values.

One scheduler is also the lifecycle coordinator. It owns boot and shutdown
coordination while sibling schedulers run the same slot state machine on their
threads. A shared halt latch carries `init:stop`, `init:reboot`, and
`erlang:halt` requests to the whole set.

## Runtime shapes and crate layout

The `dreamvm-sched` crate is split by ownership boundary rather than by the order
in which the code was implemented. It supports two related runtimes:

- `ProcessKernel` is the native-process runtime. It owns local processes,
  mailboxes, links, monitors, timers, native hosts, fibers, and host ingress.
- With the `beam` feature, `Scheduler` contains that kernel and adds BEAM
  execution, code services, ports, distribution, and OTP boot services.

The BEAM scheduler is composed from three ownership layers:

```text
Arc<Environment>                 shared by every scheduler in one VM
        |
Scheduler                       owned by one scheduler thread
  |- ProcessKernel              process state and resident authority
  |    |- ProcessState          resident-independent process services
  |    `- ResidentStore         resident bodies, BEAM tasks, and run lanes
  |- SchedulerIo                scheduler-local ports and inbox receivers
  `- ControllerSet              OTP boot and application services
        |
ResidentBody                    one process and one execution association
```

`Environment` is shared across the VM. `ProcessKernel` owns one `ProcessState`
and one `ResidentStore`. The Store owns each boxed process body, its optional
BEAM `Task`, and its sole lane membership. Receiving channel halves, the port
table, and slot caches remain scheduler-local. Static non-base placement is
VM-shared coordination state. Each seated resident has one current scheduler
owner; explicit binding and online-set changes can transfer that complete owner. Code outside the owner thread communicates through typed inboxes
rather than borrowing resident storage.

### Where code lives

| Area | Main files | Responsibility |
| --- | --- | --- |
| Public feature split | `lib.rs` | Selects native-only or BEAM-backed runtime exports. |
| Native process runtime | `process_kernel.rs` and `process_kernel/`, `spawn_child.rs`, `fiber.rs` | Process lifecycle, host effects, timers, native process homes, and fiber polling. |
| BEAM scheduler shell | `beam.rs` | Construction, public scheduler accessors, and composition of the subsystems below. |
| Shared VM state | `environment.rs`, `module_registry.rs`, `autoload.rs` | Atoms, BIF tables, code, ETS, registries, configuration, and code-load coordination. |
| Slot execution | `run_loop/` | Boundary drains, interpreter dispatch, result handling, exit policy, and module-load completion. |
| Resident and runnable work | `resident_store.rs`, `task.rs` | Stable resident slots, intrusive priority lanes, exact leases, and interpreter task state. |
| Scheduler-local I/O | `io.rs` | Port ownership and the receiving sides of distribution and runtime channels. |
| OTP services | `controllers/` | Boot executor, application controller, and embedded runtime fixtures. |
| Sibling coordination | `scheduler_set.rs`, `routing.rs`, `affinity.rs` | Scheduler construction, exact routing, placement, and affinity policy. |
| Diagnostics | `break_info.rs`, `drive_ledger.rs` | Break-menu snapshots and scheduler-drive diagnostics. |

The files are intentionally not one type per file. A helper stays near the
state machine whose invariant it serves; a new abstraction should be extracted
only when it has a distinct owner or contract.

## Ownership

A live process has one boxed `ResidentBody` under exactly one owner. It is
seated in that owner's `ResidentStore` or retained by a move-only transfer flight
with its original source placeholder. The body owns its `Process`, execution association, detached
resident roots, startup state, and resident-local monitor tags. A BEAM body
also owns its `Task`; taskless, Rust-host, and fiber bodies are exhaustive
execution variants rather than parallel process records. The Store separately
owns the body's sole parked, queued, leased, or closing membership.

Code that needs mutable resident state runs under the owning scheduler's exact
`RunLease`. Another scheduler, an async task, a distribution driver, or a Rust
host never reaches into that Store. It sends a typed request or signal to the
owner, which applies the work at a slot boundary.

This keeps the interpreter hot path free of a per-process mutex. Shared VM
tables synchronize internally, but per-scheduler and per-process execution
state stays single-owner.

Minting `RunLease` consumes or withdraws the resident's one membership token;
a same-owner mutable peer visit preserves the exact queue seat and restores
membership from the status it leaves behind. Shared peer reads do not withdraw
a body or disturb its lane. Host child construction uses a typed one-child admission transaction.
Substrate effects, lifecycle and service reads, exact resident inspection, and
node-wide fanout use narrow generation-bound operations rather than raw
resident storage or numeric-home authority.

The main ownership boundaries are:

| State | Ownership and synchronization |
| --- | --- |
| `Environment` | Shared by `Arc`; mutable services provide their own narrow synchronization. |
| `ProcessState` | Owned by one `ProcessKernel`; exposes resident-independent operations only. |
| `ResidentStore` | Owned by one scheduler thread; owns bodies, tasks, lane membership, and exact leases. |
| Run lanes | Intrusive owner-only FIFO lanes inside the Store; siblings cannot remove entries. |
| Process mailbox and signal state | Owned with `Process`; remote producers stage through the process inbox. |
| Scheduler inboxes | Multi-producer transport, single-consumer drain by the owning scheduler. |
| `PortTable` | Owned by one scheduler; connected-process identity and Port home remain distinct. |
| Async BIF and VM context | Installed for one scheduler slot and cleared before the next slot. |

## Shared environment and synchronization

Every BEAM scheduler in one DREAM VM owns its execution state and shares one
`Arc<Environment>`.

### What the environment owns

The environment contains state whose identity or contents apply to the whole
VM:

- the atom table and immutable BIF dispatch tables;
- module dispatch snapshots, the two-generation code server, code paths, and
  code-load coordination;
- ETS and persistent terms;
- native import, resource, socket, metrics, and observability registries;
- VM environment, init settings, scheduler counts, halt state, and residency
  information shared by scheduler siblings.

It does not own a scheduler's `ProcessState`, `ResidentStore`, port table,
receiving channel halves, slot counters, or interpreter scratch state. The
Store owns resident bodies, BEAM tasks, and run-lane membership. Those values
stay on the scheduler that is allowed to mutate them.

### Synchronization choices

Shared fields use the narrowest synchronization that matches their access
pattern:

| State | Shape | Read and write discipline |
| --- | --- | --- |
| Atoms | `Arc<AtomTable>` | The atom table provides its own sharded synchronization. |
| BIF dispatch | `Arc<BifDispatch>` | Built once and read without locking. |
| Modules and exports | Composite `ArcSwap` publication | Each dispatcher entry borrows one immutable publication guard; writers prepare and atomically publish a successor. |
| Code server | `Arc<Mutex<CodeServer>>` | Serializes load, reload, delete, purge, and generation changes. |
| Code path | `Arc<RwLock<CodePath>>` | Frequent resolution snapshots, infrequent path changes. |
| ETS directory | `Arc<RwLock<EtsRegistry>>` | Directory changes take the write lock; table data has its own per-table synchronization. |
| Persistent terms and registries | Shared service handles | Each service owns its internal synchronization and exposes snapshots or typed operations. |
| Scalar runtime facts | Atomics or immutable values | Reads do not take a broad environment lock. |

The environment itself has no catch-all mutex. A single lock would make
unrelated atoms, code, ETS, metrics, and configuration operations contend and
would make it easy to hold VM-wide state across a scheduler slot.

### Lock order

When an operation genuinely needs more than one shared directory, acquire them
in this order:

```text
ets_registry -> code_server -> code_path -> modules
```

Most operations should take only one. Do not hold a guard while interpreting
bytecode, running an `on_load` function, waiting for another scheduler, doing
filesystem I/O, or invoking application code. Take a short snapshot, release
the guard, and perform the longer work against the owned snapshot.

The module-load flight mutex is a rendezvous outside this order. It chooses one
leader for a missing module and records parked followers. It must be released
before code-path I/O, parsing, lowering, hook execution, waiting, publication,
or acquisition of the locks above.

### Code snapshots and publication

Interpreter and JIT dispatcher entries borrow one immutable module-dispatch
publication guard. Scheduler settlement releases it, and re-entry acquires the
current publication even within the same logical turn. Process-owned module
and epoch caches retain ownership only when their pointers change. Retained
requests clone the service handles they need beyond that entry; constructing
the process-BIF context borrows the existing Environment owners. Init-argument
cache refresh releases its short read lock before dispatch.

The scheduler-triggered module-miss path prepares bytes, parses the BEAM file,
and lowers code away from the scheduler thread. The scheduler then applies the
typed completion at a slot boundary. Publication updates the code server and
module registry in the declared order and advances the code-load epoch so
interpreter and JIT caches cannot keep stale targets.

`on_load` remains scheduled VM work. Prepared code is not made generally
visible until the hook succeeds; failure aborts the transaction and wakes
parked callers with the same terminal result. ADR 0034 defines the transaction
and the remaining loader authorities.

### ETS and other snapshots

The ETS registry lock protects directory structure, not an entire table
operation. A lookup obtains the table handle under the directory read lock,
then works through that table's own synchronization. Deletion and ownership
cleanup use the directory write path. Code must not re-enter the interpreter
while retaining the directory guard.

Node-wide introspection follows the owner of the state it reports. Shared
environment services can be sampled once. Process data is captured through
owner-local Store operations, and port data through the scheduler-local port
owner. Contributions are combined only after all siblings reply; a partial
response is an error, not a plausible VM snapshot.

### Rules for adding new fields to Environment

Before adding a field to `Environment`, ask:

- Is the value truly one-per-VM, or does one scheduler or process own it?
- Can it become immutable after construction?
- Can readers use an owned snapshot rather than retain a guard?
- Does a service already own the needed synchronization?
- What is the lock order if an operation must compose it with code or ETS?
- What wakes a parked scheduler when an off-thread producer changes it?

Document the answer in the field's Rust docs and in the crate scope when it
changes an ownership invariant. Tests should cover independent VMs, concurrent
schedulers, publication races, and failure paths that release every waiter.

## Slot-boundary rule

`Scheduler::run_one` is the single place that folds outside work into
scheduler-owned state. A normal slot:

- observes halt and timer state;
- drains completed traps, distribution, sockets, ports, host effects, child
  starts, queries, and cross-scheduler signals;
- selects one runnable process and runs a bounded reduction slot;
- applies the result, accounts reductions, performs boundary GC, and handles
  lifecycle cleanup; and
- consumes the lease into one close, park, or queue disposition and publishes
  resulting wakeups.

Keep I/O, parsing, long native work, and waits away from this thread. Their
completion returns through a typed inbox and is applied at a later boundary.
The scheduler may take short snapshots from shared state, but it must not keep
an environment lock while interpreting a process or calling user code.

## Run lanes and process placement

The Store has separate max, high, and combined normal/low lanes. Each lane is
owner-only and preserves FIFO behavior. Priority selection and normal/low
rotation remain DREAM policy in the Store.

Ordinary BEAM births rotate across currently online homes using the spawning
scheduler's persistent cursor. An explicit scheduler option fixes the selected
home and binding against the configured total, including offline targets.
The original spawn completion retains its choice through retries. The target
seats the child before acknowledging admission; the startup gate prevents
execution and pre-entry terminal fanout before parent effects and reply settle.

Ordinary execution retains its current home. Idle schedulers do not steal
sibling tokens or automatically push residents based on lane depth. Explicit
binding and online reduction use the owner-granted complete-body path below.
Native attachments retain their actual thread and execution contracts.

Rust-host and fiber residents stay parked when their external attachment is
driven. Owner-local drive takes an exact lease, validates the attachment, and
restores the resident without placing native execution in a BEAM lane.

## Scheduler binding and online changes

The online count gates ordinary bytecode execution, not the existence of the
physical worker. An offline worker keeps servicing ingress, timers, finalizers,
queries, transfers and shutdown. Unbound ordinary BEAM residents and pending
spawn intents move to an online owner. Explicitly bound residents retain their
seats without bytecode dispatch until their home returns online. A running
slot finishes its original budget before that home acknowledges the change.

The VM serializes online-set requests. Activation publishes the new count;
completion waits for physical-home acknowledgements after evacuation and
suspension. Explicit process binding similarly nominates the original resident
for transfer to its selected home. Zero clears binding; positive values are
validated against total schedulers, not online schedulers. A valid offline
binding can suspend the caller before its call returns.

Movement conserves the complete Process, Task, heap, startup and terminal
state under one owner-granted transaction. Its source retains a nonrunnable
placeholder and preadmitted rollback while the destination validates, seats,
restamps arrival ownership and publishes the new route. Only acknowledgement
releases the source placeholder. No live RunLease crosses threads. Parked
process-apply ancestry and unsupported native attachments constrain eligibility.

[Owner transfer](scheduler-migration.md) describes the current implementation;
[runtime ownership](../runtime-authority-protocols.md#movement-and-supported-scheduler-changes)
states its cross-subsystem contract. General work stealing and optional load
balancing are separate choices.

## Message and signal delivery

Cross-owner delivery resolves the exact pid generation through PidDirectory
and publishes detached work to ArrivalIngress. The owning scheduler consumes
the generation-bound owner claim and folds that work into its resident. Wake
publication prompts that owner; it does not grant execution or resident access.
InboxDirectory is a read-only diagnostic facade over the joined publication
authority, not a second route writer.

At one scheduler, routes are disabled and owner-local delivery requires no
remote ingress allocation. Co-resident arrival retains an exact-owner path.
Ordering preserves each sender-target pair and causally prior signals, not a
global wall-clock ordering between unrelated senders. Receive and exact
inspection reconcile their required accepted prefix before answering.

Ordinary residency is fixed between supported transfers. Transfer quiesces and
restamps this same ingress before destination execution. A direct kill follows
its qualified high-priority signal law while earlier effects settle; ordinary
signals do not acquire that priority automatically.

Links, monitors, demonitoring, exits, group-leader changes, aliases, and host
queries follow the same residency rule. A producer reports work to the owning
scheduler; it does not mutate the destination table itself.

Distribution uses a separate event inbox. The primary scheduler owns the peer
pool and inbound coordinator; each sibling has a lightweight runtime service
that publishes ordered sends, relationship operations, distributed-spawn work,
and auto-connect requests to it between scheduler slots. Pid-targeted
completions use exact generation-bound ingress and re-check the current exact owner.
Registered-name work resolves through the VM-wide registry before taking that
same route.

Node-up and node-down work fans out to scheduler-local observers and cleanup
state, while `net_kernel` and off-VM completion remain primary-owned and run
once. Distribution is a foundation service: it starts before application
services and shuts down after them, so worker operations queued during a
graceful stop can still drain before peers, the listener, and EPMD are released.
Real two-worker named-node tests cover connection, relationship, owner-routed
delivery, lifecycle, and shutdown behavior.

An unnamed CLI VM uses the same ownership rule for on-demand distribution.
Assembly gives each sibling a dormant command endpoint but creates no
distribution resources. `net_kernel:start/1,2` acquires the listener on the
primary, atomically publishes the complete identity snapshot only after the
last recoverable host step, and waits for every sibling to observe that
generation and install its worker-operation capability before replying.
Existing and pending internal identities already follow the shared identity
domain; there is no per-process-table identity alias to install. The dormant
distribution-owner gate reads one shared phase atomic without touching the
endpoint, host-operation sender, or external ingress; ordinary scheduler work
continues independently. Active siblings publish through a nonblocking
64-entry FIFO and retain at most one unsent batch while backpressured; ordinary
sibling slots stop until that batch is admitted.

Bridge construction and dynamic-runtime binding validate their shared VM
through a purpose-specific scope accessor which does not latch host ingress.
The primary bounded sender used for the applied quiescence fence is acquired
only when activation starts and is retained as part of that active capability.
Activation polling drains worker FIFO capacity without running a primary BEAM
slot before every endpoint acknowledges.

The primary checks the worker FIFO every 64 scheduler slots, drains at most 64
batches, and always attempts a primary slot before another drain. Listener
and peer-pool service run once per outer drive pass, separately from this
cadence; an idle primary reaches the next outer service pass after ending its
slot batch. Shutdown stops admission, crosses the VM-wide quiescence fence,
drains capacity while a final endpoint batch is retained, and performs one
final unbounded primary drain after every endpoint acknowledges. A
single-scheduler VM uses the same lifecycle without a bridge.

For the unnamed CLI owner, `net_kernel:stop/0` first commits by closing
listener ingress, then applies that same quiescence fence. It drains all worker
traffic without dispatching ordinary BEAM work, reports peer node-down events,
settles scheduler-owned old-incarnation work and per-incarnation
connect/control queues, terminates the native `net_kernel`, consumes the
lifecycle authority to reset the shared identity domain, releases EPMD, and
returns every endpoint to `Dormant`. A later
`net_kernel:start/1,2` creates a fresh incarnation on those endpoints. Any
failure after listener ingress closes is fail-closed rather than publishing a
partially reset VM.

## Reductions and fairness

BEAM preemption remains reduction-counted. An interpreter slot starts with the
normal context budget, charges instructions and BIF work, and yields when the
budget is exhausted. The scheduler records any final-operation overshoot rather
than clamping the slot to its nominal budget. Moving a process changes its
owner, not its reduction history.

Priority and reduction policy are independent of thread count. More schedulers
increase the number of slots that can run concurrently; they do not introduce
Tokio's cooperative task budget into BEAM scheduling.

VM-wide statistics gather one contribution from each scheduler where the
reported value is scheduler-owned. Snapshot work is reduction-accounted by the
process that performs it. Exact reads do not stop sibling schedulers, so a
cross-scheduler snapshot can observe neighboring slots at slightly different
instants, as documented by the introspection surface.

The former inline same-process continuation and raw fast-resume probes are
deleted. Production conservatively returns to ordinary Store selection after a
slot until an exact expected-resident selector can preserve fairness without a
second queue or quiet-state authority.

## Asynchronous work and parking

I/O futures and other genuine async operations run on Tokio, not inside a
scheduler slot. The calling process parks with its continuation, and its owning
scheduler resumes it when the completion becomes ready. A supported transfer
qualifies the complete retained operation; thread-bound continuations remain
on their legal owner rather than moving by PID alone.

Blocking module preparation likewise runs away from scheduler threads. Its
typed completion returns through a scheduler-owned inbox and wakes the owner;
the scheduler applies publication and `on_load` state at a slot boundary.

An idle scheduler checks local work and pending completions before parking. Its
wake edges include:

- cross-scheduler and module-preparation inbox work;
- distribution and host events;
- socket and port delivery;
- receive timers and other deadlines;
- shutdown and halt requests.

The park has a bounded backstop, but ordinary internal completions have an
event-driven wake. Correctness must not depend on waiting for the backstop.

## Decomposition change checklist

When adding scheduler state, decide its owner before choosing its type:

- VM-wide immutable or internally synchronized state belongs in
  `Environment`.
- State touched only by one scheduler thread belongs on `Scheduler`,
  `ProcessKernel`, `ResidentStore`, or `SchedulerIo`.
- Process lifecycle and execution state belong in one `ResidentBody` cohort.
  A BEAM resident's interpreter state remains in its Store-owned `Task`.
- Off-thread producers need a typed request and a wake edge, not a shared
  mutable resident store.
- Process removal must use the scheduler termination seam so links, monitors,
  ports, resources, native routes, ETS ownership, and tracing are cleaned up in
  one place.

Run `cargo xtask check-layers` after changing dependencies. Concurrency changes
also need focused real-thread coverage, and state-machine races should use loom
where a small model can express the invariant.

## Correctness invariants

- A process has one seated or in-flight owner, never independently owned
  Process and Task records.
- Only the owning scheduler mutates a resident or its BEAM task, and it does so
  under an exact lease or consuming terminal authority.
- Atom, code, ETS, persistent-term, and identity state is shared consistently
  across the VM.
- One sender's signals to one target reach its current exact owner in BEAM order;
  unrelated senders have no global wall-clock order.
- A membership token is consumed exactly once. Lease minting withdraws that
  token before resident mutation and republishes at most one afterward.
- Reduction-counted preemption and per-process accounting do not depend on the
  process's current scheduler.
- Thread-bound continuations and fiber stacks retain their legal owner;
  their final thread terminalizes and destroys them before it exits.
- Exit, halt, and owner shutdown use one composite close path. It retires
  attachment state and external owners, marks the process exited before body
  destruction, settles the directory and admission charge, and contains the
  first destructor panic until all selected residents have been attempted.
- A VM-wide halt, stop, or settle request reaches every physical worker without
  leaving a waiter blocked, regardless of its reported online state.
- One-scheduler mode uses the same ownership and delivery rules without paying
  for sibling routing on the local fast path.

Violating these conditions is an internal runtime error. User bytecode and
configuration errors remain typed values at their normal boundaries.

## Verification

Real `.beam` fixtures cover BEAM-visible scheduling, messaging, links,
monitors, timers, traps, and shutdown behavior. Constructed tests isolate
ownership transitions that bytecode cannot force deterministically.

The concurrency coverage includes:

- loom models for scheduler inbox delivery and stable process inboxes;
- concurrent producer/drain tests for loss, duplication, and per-sender order;
- real-thread owner publication, online evacuation, binding and offline
  system-service tests;
- process-placement and wakeup regression tests under shared Tokio runtimes;
- node-wide introspection tests across sibling resident stores;
- full application and distribution acceptance coverage at supported scheduler
  counts.

`just gate` checks the ordinary invariants. `just preflight` runs the full local
CI sweep. Periodic high-`N` testing remains useful because the normal debug
suite deliberately uses a small scheduler default.

## Current limits and follow-ups

- The generic embedded runtime still needs an explicit composition to install
  dormant dynamic-distribution endpoints. The unnamed CLI composition supplies
  that owner and has two-worker start, connection, alias-reply, boot-handoff,
  stop/reset, peer node-down, dormancy, same-name restart, and
  publication-order coverage. Other embedded compositions must install and
  drive an equivalent owner explicitly.
- Ordinary residents are not automatically balanced by load. Wider native
  attachment mobility and NUMA policy remain separate work.
- Fibers and other thread-bound continuations require an explicit transfer or
  final-thread terminalization law; current ordinary BEAM transfer does not
  grant that capability.
- Same-process schedulers share allocator, native code, Tokio, CPU, OOM, and
  abort domains. Scheduler ownership is not a security or hostile-tenant
  boundary.

Durable work belongs in the [backlog](../../process/backlog.md); this page should
continue to describe the runtime that exists.

## Why schedulers are not Tokio tasks

The interpreter executes a synchronous reduction slot with no `.await` point.
Making that loop a Tokio task would hold an executor worker through CPU-bound
work, or require a blocking-pool handoff for every slot. It would also combine
Tokio's cooperative task budget with BEAM's reduction budget and force shared
locking around state that is currently owned by one scheduler.

Dedicated threads preserve the useful properties of the BEAM model:

- reduction accounting is the only preemption authority;
- a scheduler has direct mutable access to its Store and exact run lease;
- slot-scoped VM context stays on one OS thread;
- async I/O remains independently scalable on Tokio.

Blocking native work uses the existing off-thread callback backend. Logical
dirty execution seats gate admission independently of the dedicated normal
scheduler threads; they do not imply a separate physical worker pool.
