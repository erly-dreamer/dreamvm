# The process model

Every design decision in DREAM traces back to one idea the BEAM committed to
decades ago: make the unit of concurrency also the unit of failure.

A process runs its own code, owns its own state, and communicates only by
sending messages. When it fails, it fails alone, and something else decides
what happens next. Everything else here follows from taking that seriously.

## Isolation is what makes it work

Lightweight concurrency is common. Go has goroutines, Rust has Tokio tasks, and
both are cheap enough to spawn in large numbers.

What the BEAM adds is that a process cannot corrupt another one. It has no
pointer into a neighbour's memory, so when it fails, the failure is confined to
state nobody else can observe. That is what makes restarting a *complete*
repair rather than a hopeful one.

Compare the usual alternative. A Tokio task that panics while holding a `Mutex`
poisons it; tasks sharing an `Arc` can leave the shared value in a half-updated
state that outlives the panic. Restarting the task does not restore the
invariant, because the damage is not in the task.

## Which is why "let it crash" works

"Let it crash" reads as recklessness until isolation is in place. Given
isolation, it is the opposite: an admission that most failures cannot be
meaningfully handled where they occur, plus a place to put the handling
instead.

The reasoning goes:

1. Some errors are part of the protocol: a bad password, a missing record. The
   caller has a real response, so return a `Result`.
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

Because it is data rather than logic, recovery becomes a property of how the
system is *arranged* rather than something each module implements. A supervisor
that has never heard of your failure mode still restarts your process
correctly. This is the main reason BEAM systems tend to survive failures nobody
anticipated.

Restart budgets keep it honest. A supervisor that exceeds its intensity gives
up and terminates, escalating to *its* supervisor. Restarting works because it
clears transient bad state; a process that keeps dying does not have transient
bad state, and looping forever would hide a real failure.

## Messages are copied

Sending a message copies it to the receiver. That cost is the price of the
guarantee: if the value were shared, the sender could mutate what the receiver
is reading, and isolation would be a convention rather than a property.

Large binaries are the pragmatic exception, shared by reference because they
are immutable. The rule holds where it has to.

Mailboxes are unbounded, which trades a failure for a symptom: a process that
receives faster than it consumes accumulates rather than crashing. That is
usually the right default and occasionally the thing that eats your memory, so
mailbox depth is worth watching. See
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

One caveat: isolation is a property of the *model*, and Rust lets you opt
out. Two native processes can capture the same `Arc<Mutex<_>>`, and then a
panic in one leaves the other holding poisoned shared state. Nothing stops you,
and the recovery guarantees above stop applying to exactly the state you
shared. Prefer passing values in messages, and share memory only where you
would accept the same risk between threads.

## Related

- [Errors and process lifecycle](../guides/errors-and-lifecycle.md) and
  [Supervision](../guides/supervision.md) put this to work.
- [Ownership and lifetime](ownership-and-lifetime.md) covers who owns the VM
  these processes run in.
- [Scheduling and fairness](scheduling.md) explains how thousands of them share
  a few threads.
