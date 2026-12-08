# The process model

Every design decision in DREAM traces back to one idea the BEAM committed to
decades ago: make the unit of concurrency also the unit of failure.

A process runs its own code, owns its own state, and communicates only by
sending messages. When it fails, it fails alone, and something else decides
what happens next.

## Isolation is what makes it work

Lightweight concurrency is common. Go has goroutines, and Tokio, a runtime
for asynchronous Rust code, can schedule many tasks on a few threads.

What the BEAM adds is that a process cannot corrupt another one. It has no
pointer into a neighbour's memory, so when it fails, the failure is confined to
state nobody else can observe. That is what makes restarting a *complete*
repair rather than a hopeful one.

Rust tasks can share ownership of a value through an `Arc`, a reference-counted
pointer. A `Mutex` is a lock that gives one task at a time access to that value.
If a task panics halfway through an update, the next task can find the data
partly changed. Restarting the failed task leaves that shared value in place.

## Which is why "let it crash" works

"Let it crash" reads as recklessness until isolation is in place. Given
isolation, it is the opposite: an admission that most failures cannot be
meaningfully handled where they occur, plus a place to put the handling
instead.

The reasoning goes:

1. Some errors are part of the protocol: a bad password, a missing record. The
   caller can act on the response. In Rust, return a `Result`, which carries
   either a successful value or an error.
2. Some errors mean an assumption broke: a state machine in an impossible
   state, a dependency failing in a way retrying will not fix. The local code
   has no better response than starting over.
3. Threading category 2 upward produces error-handling code at every layer that
   cannot act on it, and a program that limps on with state nobody trusts.
4. Crashing hands the problem to a supervisor, which restarts the process with
   state known to be clean.

The dividing question is not how serious the error is. It is whether anyone
nearby has a better answer than starting over.

## Supervision makes recovery structural

A supervisor is a process whose only job is starting children and reacting to
their exits under a declared policy: restart always, restart only on abnormal
exit, or never.

```rust,ignore
// The supervisor owns the restart policy; callers address the worker by name.
let sup = node.spawn_supervisor_blocking(
    SupervisorSpec::new().intensity(3, Duration::from_secs(60)),
)?;
sup.start_child_blocking(Child::service(
    atom("webhook_worker"),
    ServiceSpec::typed(WebhookWorker::new).registered(atom("webhook_worker")),
))?;
// If webhook_worker panics on a bad payload, its private state is dropped
// and the supervisor starts a fresh instance under the same registered name.
```

Because supervision is data rather than per-call logic, recovery becomes a
property of how the system is *arranged* rather than something each module
implements. A supervisor that has never heard of your failure mode still
restarts your process cleanly.

Restart budgets keep supervision bounded. A supervisor that exceeds its
intensity gives up and terminates, escalating to *its* supervisor. Restarting
clears transient bad state; a process that keeps dying has a persistent fault,
and repeated restarts would hide it.

## Messages are copied

Sending a message copies it to the receiver. That cost is the price of the
guarantee: if the value were shared, the sender could mutate what the receiver
is reading, and isolation would be a convention rather than a property.

Large binaries are the pragmatic exception, shared by reference because they
are immutable.

Mailboxes are unbounded, which trades a send failure for queue growth: a
process that receives faster than it consumes accumulates messages rather than
crashing. Monitor mailbox depth under bursty load, and see
[VM tuning](../reference/operations/vm-tuning.md) for `max_heap_size` limits
and `message_queue_data` (`on_heap` vs. `off_heap`) mailbox memory controls.

## Message, signal, and priority ordering

Ordinary messages and control signals share one causal arrival order per
sender-receiver pair. If a linked exit signal arrives before an ordinary
message on a process that traps exits, the converted `{'EXIT', From, Reason}`
message stays ahead of that ordinary message in the mailbox rather than moving
to the tail. The same causal ordering applies to monitor `'DOWN'` notifications
and messages sent after the monitored exit.

Two BEAM priority rules refine ordinary FIFO order:

- **Direct `kill` preemption:** an untrappable `exit(Pid, kill)` vetoes further
  execution of the target while earlier signals already in transit settle in
  arrival order.
- **EEP-76 priority lane:** priority messages (delivered through a priority
  alias, priority monitor, or priority link) enter a dedicated FIFO lane that
  `receive` scans ahead of ordinary mail.

## What DREAM adds

DREAM's extension is that a native Rust process gets all of this (pid,
mailbox, links, monitors, and supervision) rather than an approximation of it.
BEAM code calling a Rust service uses the ordinary `gen_server` protocol, and a
supervisor restarting one has no special case for it.

The extension is additive. Pure BEAM code observes BEAM semantics unchanged;
what DREAM adds is available to code that asks for it.

Isolation is a property of the *model*, and Rust still lets you opt out. Two
native processes can capture the same `Arc<Mutex<_>>`. If one panics during
an update, the other still holds a reference to that state. Prefer passing
values in messages when restarting a process needs to clear its state.

## Related

- [Errors and process lifecycle](../guides/errors-and-lifecycle.md) and
  [Supervision](../guides/supervision.md) put this to work.
- [Ownership and lifetime](ownership-and-lifetime.md) covers who owns the VM
  these processes run in.
- [Scheduling and fairness](scheduling.md) explains how thousands of processes
  share a few threads.
