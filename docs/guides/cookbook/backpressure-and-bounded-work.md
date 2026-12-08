# Bound queued work and caller wait time

Use these Rust host recipes when a hot grain, a slow reply, or a blocking job holds up other callers.
Choose where to refuse work, how long to wait, and which thread will run it.

- [Reject excess grain calls](#reject-excess-grain-calls)
- [Give a grain call a deadline](#give-a-grain-call-a-deadline)
- [Run blocking work on a dedicated thread](#run-blocking-work-on-a-dedicated-thread)
- [Shed optional messages by mailbox depth](#shed-optional-messages-by-mailbox-depth)

## Reject excess grain calls

Set `max_queued_requests` when one key can attract more work than a single
grain can finish. With `dreamvm = "0.1"`, this Rust counter admits at most
eight requests per active key. That includes the running *turn*, the
work the grain does to handle one message.

```rust
use dreamvm::grain::{GrainCtx, GrainError, GrainOptions, GrainSpec};
use dreamvm::process::NoMessage;

struct Counter;

impl GrainSpec for Counter {
    const GRAIN_TYPE: &'static str = "counter";
    const OPTIONS: GrainOptions = GrainOptions::single().max_queued_requests(8);
    type Key = String;
    type State = u64;
    type Call = u32;
    type Reply = u64;
    type Cast = NoMessage;

    fn initial_state(_: &String) -> u64 { 0 }

    async fn handle_call(delta: u32, ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
        Ok(ctx.update(|total| {
            *total = total.saturating_add(u64::from(delta));
            *total
        }))
    }
}
```

Register it with `node.register_grain_in_memory::<Counter>()?`. A full
activation returns `GrainError::ActivationQueueFull` before accepting the
extra request. For [Erlang and Elixir grains](../grains/05-elixir-and-erlang-grains.md),
the limit counts waiting requests and excludes the running turn.

## Give a grain call a deadline

Pass the caller's latency budget as a `Duration` to `call`. Keep a
refused increment distinct from one whose result is unknown. After registration,
get a handle for one key with `let counter = node.grain::<Counter>("ridge");`
and pass `&counter` to `increment`.

```rust,ignore
use dreamvm::grain::GrainRef;
use std::time::Duration;

enum Increment {
    Applied(u64),
    Busy,
    OutcomeUnknown,
}

async fn increment(counter: &GrainRef<Counter>) -> Result<Increment, GrainError> {
    match counter.call(1_u32, Duration::from_millis(250)).await {
        Ok(total) => Ok(Increment::Applied(total)),
        Err(GrainError::ActivationQueueFull) => Ok(Increment::Busy),
        Err(GrainError::CallTimedOut) => Ok(Increment::OutcomeUnknown),
        Err(other) => Err(other),
    }
}
```

A busy caller can back off and submit again. After a timeout, the original
increment could still take effect. For a retriable write, carry the same
[request ID](../../reference/rust-sdk/grains.md) across attempts.

## Run blocking work on a dedicated thread

When a job hashes a buffer or calls a blocking library, spawn a
`ProcessSpec::thread` worker once at startup. Its receive loop and the
work it performs run on a dedicated OS thread, leaving BEAM schedulers
and Tokio workers free. Calling `ctx.ready()` tells the caller waiting on
`spawn_process` that initialization is complete.

```rust
use dreamvm::prelude::*;

async fn start_checksum_worker(node: &Node) -> Result<ProcessHandle, SpawnError> {
    node.spawn_process(ProcessSpec::thread(|mut ctx| {
        ctx.ready();
        while let Some(delivery) = ctx.recv::<Vec<u8>>() {
            if let Delivery::Info(bytes) = delivery {
                let checksum = bytes.iter().fold(0_u32, |sum, &byte| {
                    sum.wrapping_add(u32::from(byte))
                });
                println!("checksum {checksum}");
            }
        }
        Ok(())
    })).await
}
```

Send a job with `worker.send(vec![1_u8, 2, 3]).await?` to print
`checksum 6`. A plain `worker.send(bytes)` puts the buffer in the mailbox,
so `recv` delivers it as `Delivery::Info(bytes)`. One thread handles one
buffer at a time. Moving the work off a scheduler still leaves you
responsible for how many jobs can wait.

## Shed optional messages by mailbox depth

Sample `ProcessHandle::summary()` before sending best-effort work, such as a
preview checksum that a later update can replace. Report a skipped preview
to the producer so it can count how many updates it dropped.

```rust
use dreamvm::process::ProcessHandle;

async fn try_preview(
    worker: &ProcessHandle,
    bytes: Vec<u8>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let Some(process) = worker.summary().await? else {
        return Ok(false);
    };
    if !process.alive || process.message_queue_len >= 64 {
        return Ok(false);
    }

    worker.send(bytes).await?;
    Ok(true)
}
```

The depth counts unread messages in this process's DREAM mailbox. Another
producer can send after your sample, and the worker can exit before your
send. Use a shared permit pool or a bounded channel when capacity must be
enforced at admission.
