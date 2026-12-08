# Process homes

Use an `Async` process for a download that can await I/O, a `Thread` for a
blocking library, and a `Fiber` for a sequence of calls that should read like
ordinary synchronous code. Use `with_process` when an existing async task
needs a temporary mailbox. A blocking system call ties up the thread running
it, so keep it off async workers and BEAM schedulers.

## Follow one document through three homes

In the [document ingestion example](../../../examples/03-rust-process-homes/README.md),
an async fetcher downloads a document, a thread verifies its digest, and a
fiber coordinates the two. To an Erlang or Elixir client, each has an ordinary
pid and mailbox. The home determines what else can run while the Rust code
waits.

| Where the code runs | How it waits | Example |
| --- | --- | --- |
| `ProcessSpec::async_task` on a VM scheduler | A pending `.await` lets the scheduler poll another process. | The fetcher awaits a Tokio timer that stands in for network I/O. |
| `ProcessSpec::thread` on a dedicated OS thread | A synchronous read or long computation occupies that process's thread. | The hasher can spend its turn checking every byte. |
| `ProcessSpec::fiber` on a VM scheduler | A call to `fiber.recv`, `fiber.call`, or `fiber.sleep` can park the fiber's stack. | The coordinator can wait for a fetch, then call the hasher on the next line. |
| `node.with_process` on the caller's async task | The task polls the body and can lend it local state for the duration. | A client can receive a reply under its own temporary pid. |

The default `dreamvm = "0.1"` dependency includes all three homes. For a
Rust-only pipeline, the example enables just the `actors` and `fiber` features.

## Receive and answer a download request

Inside the [fetcher](../../../examples/03-rust-process-homes/src/async_fetcher.rs),
`ctx.recv::<FetchDocument>()` decodes the next mailbox item as a
`Delivery<FetchDocument>`. The call carries both the request and its return
address. In the fetcher's loop, `downloads` counts attempts per document.

```rust,ignore
while let Some(delivery) = ctx.recv::<FetchDocument>().await {
    if let Delivery::Call { msg, from } = delivery {
        let attempt = downloads.entry(msg.doc_id.clone()).or_default();
        *attempt += 1;
        let body = download(&msg.doc_id, *attempt).await;
        let _ = ctx.reply(from, FetchedDocument { body });
    }
}
```

During the download other actors can run. This fetcher handles its next
message only when the download and reply finish. A cast or info send arrives
as a different `Delivery` variant. Each receive removes the head of the
mailbox, including a `Delivery::Foreign` that preserves an unexpected term (any BEAM value).
This call-only fetcher ignores other deliveries. Match those variants too
if your worker needs to keep or forward them.

## Bound the blocking work

Start the pipeline with a single permit for thread work.

```rust
use dreamvm::prelude::*;

let config = VmConfig::new().thread_ceiling(1);
let vm = Vm::start_blocking(config)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

Use `*_blocking` on ordinary threads. Inside `#[tokio::main]` or
`#[tokio::test]`, use `Vm::start(config).await?` and the other
[async methods](../start/04-troubleshooting.md#a-_blocking-call-panics-in-tokiotest).

The [hasher](../../../examples/03-rust-process-homes/src/blocking_hasher.rs)
holds that permit for its lifetime, even between jobs. While hashing the
first document it tries to spawn another thread process. The spawn returns
`SpawnError::ThreadPoolSaturated { ceiling: 1 }` immediately, so the caller
can handle capacity explicitly. Shutdown joins a thread process even after
the drain timeout expires, so give blocking I/O its own deadline.

The [coordinator](../../../examples/03-rust-process-homes/src/fiber_coordinator.rs)
uses `fiber.call` to wait for the hasher. A blocking file read or
`std::thread::sleep` inside the fiber would hold its scheduler for the whole
wait. A long CPU loop has the same effect in either a fiber or an async
worker. Keep that work in the thread home.

## Borrow a pid for one operation

An existing async task can enter `with_process` when it needs a BEAM
identity. With `beam-core` enabled, compare the pid Rust sees with the one
returned by Erlang's `self()` or Elixir's `self()`.

```rust
# use dreamvm::prelude::*;
async fn check_identity(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
    node.with_process(async |ctx| -> Result<(), EvalError> {
        let me = ctx.pid();
        let seen = ctx.apply::<Pid>("erlang", "self", ()).await?;
        assert_eq!(seen, me);
        Ok(())
    }).await??;
    Ok(())
}
```

The assertion compares two views of the same running process, so BEAM code
called this way also sees its mailbox and process dictionary, a per-process
key-value store. Think of thread-local storage scoped to the actor. The temporary
process exits when the body returns. In `ctx.apply::<Resp>`, `Resp` is the
Rust reply type. For the arguments, use `()` for
no arguments, `(value,)` for one argument, and `((x, y),)` for one tuple.

From the repository root, run the pipeline to see why the coordinator keeps
the hasher's pid.

```sh
cd examples/03-rust-process-homes
dreamvm run
```

The first document finishes in one attempt with the thread ceiling in
effect. The truncated document takes two attempts. Its replacement hasher
announces a new pid, which lets the coordinator finish the job after the
original hasher has exited.

Continue to [shared state](05-shared-state.md) to choose which values should
survive their worker and which should be released with it.
