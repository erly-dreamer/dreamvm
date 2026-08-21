# Multi-scheduler runtime

Status: describes the implemented joined-resident runtime. Production has
adopted ADR 0043's scheduler-local resident, lease, ingress, wake, and close
authority. Live resident transfer remains future work.

DREAM runs BEAM work on dedicated scheduler threads. Each scheduler owns one
resident store and its run lanes; all schedulers in one VM share the VM
environment. Tokio remains a separate executor for asynchronous I/O and other
work that must not block a scheduler.

This page describes the current runtime. [ADR 0014](../../decisions/0014-multi-scheduler-runtime.md)
records the decision to use dedicated scheduler threads, and
[ADR 0022](../../decisions/0022-decouple-delivery-from-scheduler-placement.md) records the
placement-independent delivery model. The crate-level ownership rules live in the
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
schedulers and reports `M` online. Under pinned residency that online count is
configuration state, not an execution or placement gate. Unconfigured debug
test binaries use a smaller default so a workspace test run does not multiply
its thread count by the host CPU count. `erlang:system_info(schedulers)` and
`schedulers_online` read these per-VM values.

One scheduler is also the lifecycle coordinator. It owns boot and shutdown
coordination while sibling schedulers run the same slot state machine on their
threads. A shared halt latch carries `init:stop`, `init:reboot`, and
`erlang:halt` requests to the whole set.

## Ownership

A live process has one boxed `ResidentBody` in exactly one scheduler's
`ResidentStore`. The body owns its `Process`, execution association, detached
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
a same-owner effect cannot mutate an already runnable resident while it remains
queued. Host child construction uses a typed one-child admission transaction.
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
| `PortTable` | Owned by one scheduler; port-owning processes remain pinned. |
| Async BIF and VM context | Installed for one scheduler slot and cleared before the next slot. |

The scheduler crate's lock order is documented in its scope file. New shared
state must fit that order rather than introducing an ad hoc path into a sibling
table.

## Run lanes and process placement

The Store has separate max, high, and combined normal/low lanes. Each lane is
owner-only and preserves FIFO behavior. Priority selection and normal/low
rotation remain DREAM policy in the Store.

A child starts on the spawning scheduler and remains there. When that physical
owner differs from the PID's base home, the scheduler publishes one static
placement override before making the resident active. Exit removes that
override. Idle schedulers park only after checking their own runnable work and
ordinary event sources; they neither steal nor push resident work.

Thread-bound continuations, fibers, ports, sockets, timers, and other resident
state therefore remain with the same owner for their lifetime. Cross-scheduler
producers route messages and controls to that fixed owner rather than changing
residency.

Rust-host and fiber residents stay parked when their external attachment is
driven. Owner-local drive takes an exact lease, validates the attachment, and
restores the resident without placing native execution in a BEAM lane.

## Fixed residency and future transfer

Current production does not move live residents between schedulers. The per-VM
placement directory records only a non-base admission home and removes it on
exit. Reducing `schedulers_online` does not evacuate or suspend a physical
owner: every worker continues its complete event loop, admits local
descendants, and participates in shutdown.

The selected future owner-granted transfer protocol is described in
[Scheduler migration](scheduler-migration.md). That design is not current
runtime authority.

## Message and signal delivery

Every process has a stable `Arc<InboxProducer>`. The inbox directory
maps the pid to that producer and its current scheduler. A sender on another
scheduler stages the message or signal in the producer and posts a wake hint to
the recorded owner. The owner drains staged entries into its local process
state.

Co-resident sends can use the direct path, but they first ingest staged entries
from the same producer. That single visibility point preserves per-sender order
when a pair changes between local and remote delivery. A direct kill uses the
high-priority signal lane and may deliberately overtake ordinary messages,
matching BEAM signal semantics.

That paragraph describes current production, which over-serializes unrelated
senders through one producer. ADR 0043 retains BEAM FIFO for each
sender-target pair, not a global wall-clock order. C3 owner-local arrival need
not drain unrelated remote staging. A consuming transfer fence instead orders
causally prior same-lane work before a future transferred sender runs or target
uses a path-changing direct arrival.

Links, monitors, demonitoring, exits, group-leader changes, aliases, and host
queries follow the same residency rule. A producer reports work to the owning
scheduler; it does not mutate the destination table itself.

Distribution uses a separate event inbox. The primary scheduler owns the peer
pool and inbound coordinator; each sibling has a lightweight runtime service
that publishes ordered sends, relationship operations, distributed-spawn work,
and auto-connect requests to it between scheduler slots. Pid-targeted
completions use the stable producer and re-check the fixed owner.
Registered-name work resolves through the VM-wide registry before taking that
same route.

Node-up and node-down work fans out to scheduler-local observers and cleanup
state, while `net_kernel` and off-VM completion remain primary-owned and run
once. Distribution is a foundation service: it starts before application
services and shuts down after them, so worker operations queued during a
graceful stop can still drain before peers, the listener, and EPMD are released.
Real two-worker named-node tests cover connection, relationship, fixed-owner
routing, lifecycle, and shutdown behavior.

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
scheduler resumes it when the completion becomes ready. Trap-waiting processes
remain pinned so a future is polled by one scheduler for its lifetime.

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

## Correctness invariants

- A process lives in exactly one scheduler Store for its lifetime.
- Only the owning scheduler mutates a resident or its BEAM task, and it does so
  under an exact lease or consuming terminal authority.
- Atom, code, ETS, persistent-term, and identity state is shared consistently
  across the VM.
- One sender's signals to one target reach its fixed owner in BEAM order;
  unrelated senders have no global wall-clock order.
- A membership token is consumed exactly once. Lease minting withdraws that
  token before resident mutation and republishes at most one afterward.
- Reduction-counted preemption and per-process accounting do not depend on the
  process's current scheduler.
- Trap futures and fiber stacks never move after acquiring thread-bound state;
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
- real-thread fixed-owner publication, reported-online, and serving tests;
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
- Every process remains pinned until owner-granted transfer is implemented.
  This is a performance limitation, not a message-correctness gap.
- Fibers and active trap continuations require a thread-affine transfer or
  terminalization law even after general transfer exists.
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

A separate dirty-work pool can be added for measured blocking native work
without changing the normal scheduler model.
