# Start from Rust

Build a parcel counter that answers requests from a Tokio application. You'll
send two batches to the same worker, read the running total after each one,
and see whether the VM drained its children on shutdown.

Erlang, Elixir, and Gleam compile to a shared bytecode format called BEAM.
If you already have an application in one of those languages, start with
[Start from BEAM](03-start-from-beam.md).

| In Rust | In DREAM and on the BEAM |
| --- | --- |
| A task that owns its state | A **process** (or actor) owns the counter and handles one message at a time. |
| A channel receiver | Each process has a **mailbox**. A *call* sends a request and waits for a reply. |
| A handle to one task | A **pid** identifies one running process. A registered name can point to its replacement. |
| A compile-time symbol | An **atom** is an interned symbolic name, such as `parcel_counter`. |
| A factory and a retry policy | A **supervisor** starts child processes and decides which ones to restart. |

## Create the counter

With Rust 1.100 or later, create a binary using Cargo. You can run this whole
example with Rust alone.

```sh
cargo new parcel-counter
cd parcel-counter
```

Add these entries to the existing `[dependencies]` table in `Cargo.toml`.

```toml
dreamvm = { version = "0.1", default-features = false, features = ["actors"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Replace `src/main.rs` with the following two blocks, in order. The request
declares its reply type, so the caller gets a `u32` when the worker answers.
`RestartType::Transient` tells the supervisor to restart the counter only
after an abnormal exit.

```rust
use dreamvm::prelude::*;
use std::time::Duration;

#[derive(Encode, Decode, Request)]
#[reply(u32)]
struct AddBatch {
    parcels: u32,
}

fn counter() -> Child {
    Child::process(atom("counter"), || {
        ProcessSpec::async_task(|mut ctx| async move {
            let mut total = 0u32;
            while let Some(delivery) = ctx.recv::<AddBatch>().await {
                if let Delivery::Call { msg, from } = delivery {
                    total = total
                        .checked_add(msg.parcels)
                        .ok_or_else(|| ProcessExit::stop("counter_overflow"))?;
                    let _ = ctx.reply(from, total);
                }
            }
            Ok(())
        })
        .registered(atom("parcel_counter"))
    })
    .restart(RestartType::Transient)
}
```

The supervisor knows its child as `counter`, while callers use the registered
name `parcel_counter`. The total belongs to one worker, so it needs no lock.
If the total overflows, the worker exits with a reason and the supervisor
runs the factory again, starting the replacement at zero.

## Call it twice and drain the VM

Append the entry point. The `Node` passed to the body of `Vm::run` lets the
host start the tree and address the worker by name. Each call has a deadline,
so the host can report a failed request even if a worker never replies.

```rust
type Error = Box<dyn std::error::Error>;

async fn count(node: Node) -> Result<(u32, u32), Error> {
    let tree = SupervisorSpec::new().child(counter());
    let _supervisor = node.spawn_supervisor(tree).await?;
    let timeout = Duration::from_secs(2);
    let first = node
        .call("parcel_counter", AddBatch { parcels: 3 }, timeout)
        .await?;
    let second = node
        .call("parcel_counter", AddBatch { parcels: 4 }, timeout)
        .await?;
    Ok((first, second))
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let (result, shutdown) = Vm::run(VmConfig::new(), count).await?;
    let (first, second) = result?;
    println!("Parcel totals: {first}, {second}");
    println!("Shutdown: {shutdown:?}");
    assert_eq!(shutdown, ShutdownOutcome::Drained);
    Ok(())
}
```

```console
$ cargo run --quiet
Parcel totals: 3, 7
Shutdown: Drained
```

The second reply counted seven parcels because both calls reached the worker
that owned the first three. By the time the host printed `Drained`, DREAM had
already shut down the supervision tree.

`Vm::run` returns `Result<(R, ShutdownOutcome), VmRunError<R>>`, where `R` is
whatever your body returns. Here the first `?` handles VM startup or shutdown
errors and the second handles errors from starting the tree or calling the
counter. Even if a call returns an error, the VM attempts to drain after the
body returns.

## Where to go next

- Give the counter separate request and notification handlers in the
  [typed Rust rate limiter](../../../examples/01-rust-rate-limiter/README.md).
- Watch a [supervised webhook worker](../../../examples/02-rust-supervised-workers/README.md)
  crash and answer again under the same name. [Supervision and failure](../actors/03-supervision-and-failure.md)
  explains how to choose which siblings restart with it.
- To carry typed service state across edits in `dreamvm dev`, see how
  [the reload guide](../polyglot/06-dev-reload-lints-and-specs.md#describe-what-can-survive-a-rust-reload)
  pairs `dreamvm::dev::ReloadableService` with `#[reload_service(name = "quote_cache", migrate = true)]`.
- If a new worker needs the old count after a restart, give it a stable address
  and persistent state in [What is a grain?](../grains/01-what-is-a-grain.md).
