# 1. What is a grain?

You can keep a separate count for each key without keeping an idle worker
alive for each one. You'll build a Rust counter, stop its worker, and call
the same address again to check that counting resumes where it left off.
At the ridge trailhead, each click of a sensor counts one hiker.

A **grain**, or virtual actor, gives each trailhead a stable address and a
little private state. The address has two parts, a type such as `trail_counter`
and a key such as `"ridge"`. When you send a crossing to that address, DREAM
starts a worker if the trail needs one. That running worker, called an
**activation**, owns the ridge count and handles one crossing at a time. The
lakeside trail gets its own key, so its hikers count toward a different total.

In Rust you might keep a table of counters and take a lock around each
increment. Suppose the ranger also wants to know which crossing brought the
count to one hundred. A single activation per key lets you make both decisions
in one handler. Two callers can arrive together and each will see its own
total, without either caller having to find a lock or start a worker.

The handler works like an Erlang `gen_server` or Elixir `GenServer` callback.
It receives a message and works with the process's private state.
You register the grain type once and DREAM finds or starts the worker for each
key. We'll try it in Rust here. You can also [write the handler in Elixir with
`DreamVM.Grain` or in Erlang with `dreamvm_grain`](05-elixir-and-erlang-grains.md).

## What happens between hikers?

A grain is **cold** when it has no running worker. The first call to a new
trail starts an activation with a count of zero. Once the trail goes quiet,
we'll have DREAM save a copy of the count (a **snapshot**) and release the
worker. Putting the grain to sleep this way is called **passivation**.

```mermaid
flowchart LR
    Cold["Cold ridge"] -->|First crossing| Activate["Activate at zero"]
    Activate --> Handle["Count a hiker and reply"]
    Handle -->|Quiet trail| Passivate["Passivate and save the count"]
    Passivate -->|Next crossing| Reactivate["Reactivate from the snapshot"]
    Reactivate --> Handle
```

## Give the ridge a counter

With Rust 1.100 or newer, create a binary project using Cargo, Rust's build
tool.

```sh
cargo new --bin trail-counter
cd trail-counter
```

Add these lines under the existing `[dependencies]` heading in `Cargo.toml`.
Tokio runs the asynchronous calls in this example.

```toml
dreamvm = { version = "0.1", default-features = false, features = ["actors", "grains"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Replace `src/main.rs` with the counter definition below. We'll add `main`
just after it.

```rust
use std::time::Duration;

use dreamvm::grain::{DurabilityMode, GrainCtx, GrainError, GrainOptions, GrainSpec};
use dreamvm::process::NoMessage;

struct TrailCounter;

impl GrainSpec for TrailCounter {
    const GRAIN_TYPE: &'static str = "trail_counter";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Snapshot)
        .idle_timeout(Some(Duration::from_secs(300)));

    type Key = String;
    type State = u64;
    type Call = ();
    type Reply = u64;
    type Cast = NoMessage;

    fn initial_state(_trail: &String) -> u64 {
        0
    }

    async fn handle_call(_call: (), ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
        Ok(ctx.update(|count| {
            *count = count.saturating_add(1);
            *count
        }))
    }
}
```

A call means "one hiker passed." Since the address already tells us which
trail, the message has nothing else to carry. Rust spells that empty value
`()`. We use a call because the sensor wants the new total back. A *cast* is
a message you can send when you don't need a reply.

Inside `ctx.update`, assigning to `*count` updates this trail's count in
place. The final `*count` returns the new total. With the default one-at-a-time
handling, the second hiker's call sees the count the first one left behind.
After five idle minutes, the worker is eligible for passivation.

## Put it to sleep and call it again

Append this import and `main` to `src/main.rs`. Registering `TrailCounter`
gives the node a handler and an in-memory store for its snapshots. You can
ask for the ridge reference while the trail is still quiet. It's the first
`ridge.call((), wait)` that wakes the worker.

```rust
use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::grain::InMemoryGrainStore;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(VmConfig::new()).await?;
    let node = vm.node();
    let store = InMemoryGrainStore::new();
    node.register_grain::<TrailCounter>(store)?;
    let wait = Duration::from_secs(5);
    let ridge = node.grain::<TrailCounter>("ridge");

    println!("First hiker: {}", ridge.call((), wait).await?);
    println!("Second hiker: {}", ridge.call((), wait).await?);

    ridge.passivate(wait).await?;
    println!("Active counters: {}", node.grain_info().active_grains);

    println!("Third hiker: {}", ridge.call((), wait).await?);
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

Each external call gives the worker up to five seconds to reply.
`ridge.passivate(wait).await?` asks the current worker to save and stop,
so you can watch a quiet night at the trailhead unfold between two calls.

If a call returns `GrainError::UnregisteredGrainType`, check that the host
registered the grain type before the call. A `GrainError::RegistrationKindMismatch`
during registration means the same type name already belongs to a different
kind of handler, such as a BEAM grain or a synchronous Rust grain.

Run `cargo run --quiet` from the project directory.

```text
First hiker: 1
Second hiker: 2
Active counters: 0
Third hiker: 3
```

Look at that zero between the second and third hikers. The ridge worker had
stopped, yet its snapshot still held Saturday's two crossings. When you
called the same address on Sunday, a fresh worker restored them and counted
the next hiker as the third.

Try running the program once more. The first hiker gets `1` because each run
creates a fresh in-memory store. To have tomorrow's program find today's
crossings, [give the counter a store on disk](02-persistence-and-backends.md).
