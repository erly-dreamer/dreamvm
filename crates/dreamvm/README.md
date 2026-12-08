# dreamvm

Give a Rust service a mailbox and let it own its state. DREAM runs that
service as a BEAM process, so callers can send it messages, wait for a reply,
or watch for its exit. A process here is a lightweight worker inside your
program. Many of them can share one OS process.

## Choose a starting point

- **Pure Rust actors.** Start with the `actors` feature and the counter below.
  When a worker needs restarting, give its factory to a supervisor, a process
  that watches its children and starts replacements.
- **Rust and BEAM together.** Use `dreamvm = "0.1"` for the default `full`
  runtime. Rust services can share a node with compiled Erlang, Elixir, and
  Gleam modules. If you already have a BEAM application, start with the
  [guide to calling Rust from BEAM](https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/polyglot/01-rust-bifs-for-beam.md).
- **Durable grains.** The `grains` feature, included in `full`, lets you
  address a worker by a key such as a trail name. With a durable store,
  the ridge counter can go idle, release its worker, and
  recover its count on the next call. The [grains guide](https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/grains/README.md)
  shows how to define one in Rust, Elixir, or Erlang.

## Quick start

Create a binary crate with `cargo new ticket-counter`, change into
`ticket-counter`, and add this entry under `[dependencies]` in `Cargo.toml`.

```toml
dreamvm = { version = "0.1", default-features = false, features = ["actors"] }
```

In `src/main.rs`, give a ticket counter one request type. The `Request` derive
ties that message to its reply type, so the caller gets a Rust integer back.

```rust
use dreamvm::prelude::*;
use std::time::Duration;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(u64)]
struct NextTicket;

struct TicketCounter(u64);

impl TypedGenServer for TicketCounter {
    type Calls = NextTicket;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<NextTicket> for TicketCounter {
    fn handle_call(
        &mut self,
        _request: NextTicket,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        self.0 += 1;
        TypedCallReply::Reply(self.0)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let counter = vm.node().spawn_service_once_blocking(TicketCounter(0))?;
    let timeout = Duration::from_secs(2);
    for _ in 0..2 {
        println!("ticket {}", counter.call_blocking(NextTicket, timeout)?);
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

Run `cargo run --quiet` from the crate directory.

```text
ticket 1
ticket 2
```

The second ticket came from the same counter as the first. Only the worker
touches the number, so another caller can use the same mailbox and the counter
will still issue one ticket at a time.

## Cargo features

| Feature | What it enables |
| --- | --- |
| `actors` | Local Rust processes, typed services, Tokio tasks, and supervision. |
| `beam-core` | An embedded BEAM interpreter for compiled modules and script sandboxes. |
| `beam-std` | Standard runtime facilities including Erlang Term Storage (ETS), file access, and networking. |
| `cluster` | Erlang distribution over TCP. Add `tls` for encrypted connections. |
| `grains` | Keyed virtual actors, storage providers, and durable reminders. |
| `full` (default) | Actors and BEAM execution together with JIT and ahead-of-time compilation, clustering, TLS, and grains. |
| `embedded-otp`, `embedded-elixir` | Package the corresponding language libraries into your executable. |

`VmConfig::new()` starts with an empty module search path. To make application
modules available, follow the [embedding guide](https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/rust-sdk/embedding.md#vmconfig-code-path-and-profile-builders).
For the complete API and feature list, see [dreamvm on docs.rs](https://docs.rs/dreamvm/0.1).

DREAM is licensed under [Apache-2.0](https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE).
