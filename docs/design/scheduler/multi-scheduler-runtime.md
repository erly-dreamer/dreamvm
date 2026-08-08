# Multi-scheduler runtime

Status: describes the implemented split-table runtime. ADR 0043 selects the C3
PID, resident, ingress, wake, close, and transfer replacement, but production
has not adopted it.

DREAM runs BEAM work on dedicated scheduler threads. Each scheduler owns its
run queues and process table; all schedulers in one VM share the VM environment.
Tokio remains a separate executor for asynchronous I/O and other work that must
not block a scheduler.

This page describes the current runtime. [ADR 0014](../../decisions/0014-multi-scheduler-runtime.md)
records the decision to use dedicated scheduler threads, and
[ADR 0022](../../decisions/0022-decouple-delivery-from-scheduler-placement.md) records the
migration-stable delivery model. The crate-level ownership rules live in the
[`dreamvm-sched` scope](../../crates/dreamvm-sched.md).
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
     ProcessTable         ProcessTable         ProcessTable
     run queues           run queues           run queues
     SchedulerIo          SchedulerIo          SchedulerIo
          |                    |                    |
          +--------------------+--------------------+
                               |
                      shared Tokio runtime
                  I/O drivers and async tasks
```

[`SchedulerSet`](../../../crates/dreamvm-sched/src/scheduler_set.rs) builds the
schedulers over one `Arc<Environment>` and one pid generator. Each scheduler
has a one-based `SchedulerId`, its own `ProcessTable`, run queues, I/O state,
slot counters, caches, and profiling state. Atoms, code, ETS, persistent terms,
native imports, resource registries, runtime metrics, scheduler counts, the
halt latch, and the migration directory are VM-wide.

The scheduler count comes from `+S`; without an explicit value, release builds
use the host's available parallelism. `+S N:M` creates `N` schedulers and starts
`M` online. Unconfigured debug test binaries use a smaller default so a
workspace test run does not multiply its thread count by the host CPU count.
`erlang:system_info(schedulers)` and `schedulers_online` read these per-VM
values.

One scheduler is also the lifecycle coordinator. It owns boot and shutdown
coordination while sibling schedulers run the same slot state machine on their
threads. A shared halt latch carries `init:stop`, `init:reboot`, and
`erlang:halt` requests to the whole set.

## Ownership

A live BEAM process has two owned records:

- `Process`, in exactly one scheduler's `ProcessTable`, owns lifecycle state,
  mailbox, heap, links, monitors, timers, and resources.
- `Task`, in that scheduler's `Pool`, owns interpreter state and scheduling
  metadata.

Code that needs `&mut Process` runs on the owning scheduler. Another scheduler,
an async task, a distribution driver, or a Rust host never reaches into that
table. It sends a typed request or signal to the owner, which applies the work
at a slot boundary.

This keeps the interpreter hot path free of a per-process mutex. Shared VM
tables synchronize internally, but per-scheduler and per-process execution
state stays single-owner.

ADR 0043's replacement retains that local-owner property while joining the
records. Minting its `RunLease` consumes or withdraws the resident's one queue
token; a same-owner effect cannot mutate an already runnable resident while it
remains queued. Host child construction becomes a typed one-child admission
transaction rather than a callback over `&mut Scheduler`. Substrate effects,
lifecycle and service reads, exact resident inspection, and node-wide fanout
also receive distinct generation-bound query and reply authority instead of
routing by numeric scheduler home.

The main ownership boundaries are:

| State | Ownership and synchronization |
| --- | --- |
| `Environment` | Shared by `Arc`; mutable services provide their own narrow synchronization. |
| `ProcessTable` and `Pool` | Owned by one scheduler thread; never concurrently mutated. |
| Run queues | One FIFO Chase-Lev worker per scheduling lane; siblings hold steal handles. |
| Process mailbox and signal state | Owned with `Process`; remote producers stage through the process inbox. |
| Scheduler inboxes | Multi-producer transport, single-consumer drain by the owning scheduler. |
| `PortTable` | Owned by one scheduler; port-owning processes remain pinned. |
| Async BIF and VM context | Installed for one scheduler slot and cleared before ownership can move. |

The scheduler crate's lock order is documented in its scope file. New shared
state must fit that order rather than introducing an ad hoc path into a sibling
table.

## Run queues and process placement

The run queue has separate max, high, and combined normal/low lanes. Each lane
uses `crossbeam_deque::Worker::new_fifo`, preserving owner-side FIFO behavior
while allowing a sibling to take work from the steal end. Priority selection
and the normal/low rotation remain DREAM policy above the deque.

A child starts on the spawning scheduler. Idle schedulers probe siblings for
stealable work before parking. Busy schedulers also push a bounded amount of
movable work toward shorter queues. Watermarks, cooldowns, round-robin victim
selection, and batch limits keep shallow queues from continually exchanging the
same processes.

Fresh-child distribution and mid-flight migration are separate policies.
Fresh-child distribution is disabled in the stock daemon because a new child
can already inherit scheduler-bound state. Mid-flight stealing is enabled for
eligible compute work. The stock serving daemon disables it after fixed-work
Phoenix measurements exposed a severe scaling reversal; use
`DREAM_SERVING_STEAL=on` for the explicit correctness and diagnostic path.

`Process::is_migratable()` provides the lifecycle gate. The scheduler adds
task and resource checks. The following processes stay pinned:

- system processes and processes explicitly marked as pinned;
- processes with an active trap or non-`Send` CPU continuation;
- fibers, whose stacks are thread-bound after first poll;
- introspection participants while a stable snapshot is in progress;
- port owners, because their `PortTable` is scheduler-owned.

Socket delivery follows current residency through the VM registry and does not
by itself pin a process.

## Migration

Migration moves ownership; it does not share a process record. An idle
scheduler requests work from a busy sibling. At a slot boundary, the victim
removes the eligible `Process` and `Task`, sends both by value through the
migration channel, and reconciles the stolen queue token. The destination
installs the records at its own slot boundary before running the process.

The per-VM residency directory maps a pid to its current scheduler. Initial
placement is derived from the pid and scheduler count; migration publishes an
override. Routing that races ahead of a handoff is held until installation,
then replayed in arrival order. Exit removes the residency entry.

Taking a scheduler offline uses the same ownership protocol. The worker
evacuates movable residents and continues to service control work needed by
the VM-wide settle fence. Pinned work prevents a scheduler from being treated
as fully evacuated until it reaches a valid stopping point. In the C3 target,
a thread-affine host or fiber resident never enters flight. Before its final
thread exits, that owner closes admission, terminalizes the resident, and
destroys the attachment on the permitted thread. A generic recovery scheduler
may receive movable cleanup only after that terminal and cannot resurrect a
pinned payload.

The detailed handoff state machine is in
[Scheduler migration](scheduler-migration.md).

## Message and signal delivery

Every process has a migration-stable `Arc<InboxProducer>`. The inbox directory
maps the pid to that producer and its current scheduler. A sender on another
scheduler stages the message or signal in the producer and posts a wake hint to
the recorded owner. The owner drains staged entries into its local process
state.

Co-resident sends can use the direct path, but they first ingest staged entries
from the same producer. That single visibility point preserves per-sender order
when either process migrates and a pair changes between local and remote
delivery. A direct kill uses the high-priority signal lane and may deliberately
overtake ordinary messages, matching BEAM signal semantics.

That paragraph describes current production, which over-serializes unrelated
senders through one producer. ADR 0043 retains BEAM FIFO for each
sender-target pair, not a global wall-clock order. C3 owner-local arrival need
not drain unrelated remote staging. A consuming transfer fence instead orders
causally prior same-lane work before a migrated sender runs or a migrated target
uses a path-changing direct arrival.

Links, monitors, demonitoring, exits, group-leader changes, aliases, and host
queries follow the same residency rule. A producer reports work to the owning
scheduler; it does not mutate the destination table itself.

Distribution uses a separate event inbox. The primary scheduler owns the peer
pool and inbound coordinator; each sibling has a lightweight runtime service
that publishes ordered sends, relationship operations, distributed-spawn work,
and auto-connect requests to it between scheduler slots. Pid-targeted
completions use the migration-stable producer and re-check the current owner.
Registered-name work resolves through the VM-wide registry before taking that
same route.

Node-up and node-down work fans out to scheduler-local observers and cleanup
state, while `net_kernel` and off-VM completion remain primary-owned and run
once. Distribution is a foundation service: it starts before application
services and shuts down after them, so worker operations queued during a
graceful stop can still drain before peers, the listener, and EPMD are released.
Real two-worker named-node tests cover connection, relationship, migration,
lifecycle, and shutdown behavior.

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

## Asynchronous work and parking

I/O futures and other genuine async operations run on Tokio, not inside a
scheduler slot. The calling process parks with its continuation, and its owning
scheduler resumes it when the completion becomes ready. Trap-waiting processes
remain pinned so a future is polled by one scheduler for its lifetime.

Blocking module preparation likewise runs away from scheduler threads. Its
typed completion returns through a scheduler-owned inbox and wakes the owner;
the scheduler applies publication and `on_load` state at a slot boundary.

An idle scheduler checks local work, pending completions, and siblings before
parking. Its wake edges include:

- cross-scheduler and module-preparation inbox work;
- distribution and host events;
- socket and port delivery;
- receive timers and other deadlines;
- a sibling advertising stealable work;
- shutdown and halt requests.

The park has a bounded backstop, but ordinary internal completions have an
event-driven wake. Correctness must not depend on waiting for the backstop.

## Correctness invariants

- A process lives in exactly one scheduler table, or in one explicit migration
  handoff between tables.
- Only the owning scheduler mutates a process or task.
- Atom, code, ETS, persistent-term, and identity state is shared consistently
  across the VM.
- One sender's signals to one target reach it in BEAM order across migration;
  unrelated senders have no global wall-clock order.
- A queue token is consumed exactly once; current refused or failed migration
  restores runnable work to the victim. C3 lease minting also withdraws that
  token before any resident mutation and republishes at most one afterward.
- Reduction-counted preemption and per-process accounting do not depend on the
  process's current scheduler.
- Trap futures and fiber stacks never move after acquiring thread-bound state;
  their final thread terminalizes and destroys them before it exits.
- A VM-wide halt, stop, or settle request reaches every online and offline
  worker without leaving a waiter blocked.
- One-scheduler mode uses the same ownership and delivery rules without paying
  for sibling routing on the local fast path.

Violating these conditions is an internal runtime error. User bytecode and
configuration errors remain typed values at their normal boundaries.

## Verification

Real `.beam` fixtures cover BEAM-visible scheduling, messaging, links,
monitors, timers, traps, and shutdown behavior. Constructed tests isolate
ownership transitions that bytecode cannot force deterministically.

The concurrency coverage includes:

- loom models for scheduler inbox delivery and migration-stable process inboxes;
- concurrent producer/drain tests for loss, duplication, and per-sender order;
- real-thread migration, online-scheduler, and serving stress tests;
- process-placement and wakeup regression tests under shared Tokio runtimes;
- node-wide introspection tests across sibling process tables;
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
- Port-owning processes stay pinned until ports have an ownership-transfer
  protocol. This is a performance limitation, not a message-correctness gap.
- Fibers and active trap continuations stay pinned by design.
- The balancing policy is intentionally smaller than OTP's full migration-path
  machinery. Extend it only when a fairness or throughput measurement identifies
  a topology the current steal/push policy handles poorly.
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
- a scheduler has direct mutable access to its process table and run queues;
- slot-scoped VM context stays on one OS thread;
- async I/O remains independently scalable on Tokio.

A separate dirty-work pool can be added for measured blocking native work
without changing the normal scheduler model.
