# 3. Passivation, effects, and reminders

Set an idle timeout to release a quiet grain, then use a passivation barrier
to find out exactly how its worker stopped. With a journal you can also
reuse an external receipt during replay and schedule a durable reminder
that wakes the grain when payment is due.

Start with the [Rust trail counter](01-what-is-a-grain.md) for the idle
timeout and barrier. For the same operations on the BEAM, including
`effect/2` and `handle_reminder/2`, follow the
[Erlang and Elixir ledger](05-elixir-and-erlang-grains.md).

## Wait for one worker to stop

In the counter's `impl GrainSpec`, set the time since its last activity
after which an idle sweep may put it to sleep. Here the grain keeps a
journal and becomes eligible after five minutes. Use `idle_timeout(None)`
to exclude this type from idle sweeps.

```rust
# use dreamvm::grain::{DurabilityMode, GrainOptions};
# use std::time::Duration;
const OPTIONS: GrainOptions = GrainOptions::single()
    .durability(DurabilityMode::Journal)
    .idle_timeout(Some(Duration::from_secs(300)));
```

You can exercise the same shutdown path without waiting five minutes.
Replace the passivation call in Chapter 1's `main` with this
block, between the second and third crossings. Run it with `cargo run`.

```rust
# use dreamvm::grain::{GrainError, GrainRef, GrainSpec};
# use std::time::Duration;
# async fn passivate<G: GrainSpec>(ridge: &GrainRef<G>, wait: Duration) -> Result<(), GrainError> {
use dreamvm::grain::PassivationOutcome;

let stopped = ridge.passivate(wait).await?;
assert!(matches!(stopped, PassivationOutcome::Passivated { .. }));
assert_eq!(ridge.await_passivation(wait).await?, PassivationOutcome::AlreadyCold);
# Ok(())
# }
```

The first call asked the ridge worker to finish its turn, save its count,
and leave. The second just looked for a worker to wait on. By then the
ridge was cold, and the third crossing can still use the same address.

An **epoch** identifies a particular activation of a key. Both barriers
attach to the epoch they observe, so even if a new hiker wakes the grain
before your task resumes, the result still describes the original worker.
Use `passivate` to request departure, or `await_passivation`
to observe departure when the idle policy or another caller initiates it.

| `PassivationOutcome` | What happened to the observed activation |
| --- | --- |
| `AlreadyCold` | The host found no local resident to wait for. |
| `Passivated { epoch }` | The worker finished cleanly. In snapshot or journal mode its state is saved. |
| `Evicted { epoch }` | The worker left without a final save. Recovery uses what was already stored. |
| `Fenced(reason)` | The worker lost permission to act, for example when its lease expired. |
| `Migrated { epoch, destination }` | The worker moved. The destination names the new node when known. |
| `Shutdown` | The grain host shut down while the caller was waiting. |

If the caller gets `Err(GrainError::CallTimedOut)`, a request already in
progress can still finish. If the passivation hook fails, the barrier
returns the error and the worker can stay resident with its unsaved state.

## Sweep the idle grains on one node

To check all eligible residents at once, insert this block in the same
`main` before `vm.stop()`. The async sweep requests passivation concurrently
and shares one deadline across the batch. A crossing that just arrived
keeps the ridge out of the batch until its quiet period has elapsed.

```rust
# use dreamvm::process::Node;
# use std::time::Duration;
# async fn sweep(node: &Node, wait: Duration) {
let sweep = node.sweep_idle_grains_now_async(wait).await;
println!("{} saved, {} already gone, {} timed out",
    sweep.passivated, sweep.already_cold, sweep.timed_out);
for (key, error) in sweep.failed {
    eprintln!("{key:?}: {error}");
}
# }
```

With a five-minute idle timeout, this sweep finds no candidates. To see
a save, change the timeout to `Some(Duration::ZERO)` and run the program
again. The ridge becomes eligible as soon as the third crossing finishes.
If new mail
keeps a selected worker busy, look for its key and `PassivationRefused`
in `failed`. From synchronous Rust, `node.sweep_idle_grains_now(wait)`
returns the same report while blocking the calling thread.

## Keep the receipt when a transfer replays

In the [runnable payment ledger](../../../examples/04-rust-durable-grains/README.md),
Bob's account checks whether the sender qualifies for a fee waiver before it
reports the incoming transfer. Inside the handler, the reference you get
from `ctx.grain` carries the transfer's call chain and remaining deadline.

```rust,ignore
let waiver = ctx.grain::<LedgerGrain>(&sender).call(LedgerCall::FeeWaiver).await?;
```

Both accounts use `ReentrancyPolicy::CallChain`, so Alice can answer Bob
while her own transfer is waiting on him. To give this lookup a shorter
budget, use `.call_with_timeout(LedgerCall::FeeWaiver, Duration::from_millis(100))`
on the same scoped reference. It can't extend the caller's deadline.

Bob's `receive_transfer` handler then asks the audit service for a receipt.
The example uses an in-memory service that counts how often it's called.

```rust,ignore
let receipt = ctx
    .effect(|| Ok(audit_gateway::report_transfer(&transfer_id, cents)))
    .await?;
```

In journal mode the live handler calls the service and records its reply.
When DREAM replays that turn, the handler gets the recorded receipt at the
same point without contacting the service again. Keep effects in the same
order in code that replays old turns.

The service can accept a transfer just before the worker crashes, leaving
no receipt in the journal. Send the same transfer ID on every attempt so
the service can return its original receipt in that window. Outside journal
mode `effect` runs the operation without recording its result.

## Deliver the receipt on settlement day

The ledger schedules a one-shot reminder in the same handler. Its deadline
is in Unix epoch milliseconds, and the receipt travels with it as bytes.

```rust
# use dreamvm::grain::{GrainCtx, GrainError, GrainSpec, ReminderSchedule};
# async fn schedule<G: GrainSpec>(ctx: &GrainCtx<G>, settle_at_ms: u64, receipt: String) -> Result<(), GrainError> {
let schedule = ReminderSchedule::OneShot { due_epoch_ms: settle_at_ms };
let reminder_id = ctx
    .schedule_reminder("settlement", schedule, receipt.clone().into_bytes())
    .await?;
# Ok(())
# }
```

Keep the returned ID if the transfer can be cancelled. Within a later
turn, `ctx.cancel_reminder(reminder_id).await?` tells you whether a
reminder was removed. When settlement comes due, DREAM wakes the account
and delivers the saved bytes to its `GrainSpec` callback.

```rust,ignore
async fn on_reminder(reminder: ReminderDelivery, ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
    let receipt = String::from_utf8_lossy(&reminder.payload);
    ctx.update(|s| s.settlement_notices.push(format!("settled {receipt}")));
    Ok(())
}
```

A failed delivery remains due for retry. From the repository root, run
the ledger to see both recovery paths against a store on disk.

```sh
cd examples/04-rust-durable-grains
cargo run
```

After Bob's worker is evicted, his balance comes back to 2,500 cents and
the audit service still counts one call. Later the whole VM restarts.
Advancing the example's reminder clock wakes Bob again, this time with
the receipt his earlier worker scheduled for settlement.
