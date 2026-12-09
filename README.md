# DreamVM

**DREAM** (Daniel's Rusty Erlang Abstract Machine) is a BEAM virtual machine
written in safe Rust that runs Erlang, Elixir, and Gleam applications
alongside first-class Rust processes. Each process is a lightweight actor
with its own state, mailbox, and crash boundary. You can also embed DREAM in
a standalone Rust binary with no Erlang installation.

**`dreamvm`** is the runtime crate and CLI that implement DREAM, much as
ERTS (the Erlang Runtime System) does for Erlang/OTP. Embed it as a Rust
library when your application owns `main`, or use its CLI to run, test, and
package a BEAM application with its Rust services.

Interoperability is only part of what `dreamvm` builds into the runtime.
Alongside Cranelift JIT and ahead-of-time compilation, DREAM ships with
[durable grains](docs/guides/grains/README.md) (key-addressed virtual actors
with snapshots, journaling, and reminders),
[capability-gated sandboxes and isolates](docs/guides/sandboxing.md) with CPU
fuel and memory quotas, [Erlang distribution](docs/guides/distribution/README.md)
over TCP, mutual TLS, and QUIC,
[deterministic simulation testing](docs/guides/testing-and-sim/README.md) with
virtual time and fault injection, live `dreamvm top` and
[time-travel replay debugging](docs/guides/observability-and-debugging/README.md),
and [single-binary builds](docs/guides/build-and-ops/README.md) with embedded
boot snapshots. See [the feature overview](docs/features.md) for the full list.

Starting from Mix, rebar3, or Gleam (the Elixir, Erlang, and Gleam build
tools)? Jump to [calling Rust from BEAM](#call-rust-from-beam) or
[trying DREAM in an existing BEAM project](#try-dream-in-an-existing-beam-project).

## Embed a cluster in one Rust program

Run a ticket desk and a kiosk as two named nodes inside one executable.
They connect over loopback TCP using a cookie (a shared cluster secret).
The kiosk addresses the desk by the atom `tickets`, an interned symbolic
name that stays the same when the supervisor replaces the worker.

Create a binary with `cargo new ticket-desk` and add these entries under
`[dependencies]` in its `Cargo.toml`. Tokio runs the async entry point.

```toml
dreamvm = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

For a smaller pure-Rust build, set `default-features = false` and
`features = ["actors", "cluster"]` on the `dreamvm` dependency.
Put this in `src/main.rs` and run `cargo run` from the project directory.

```rust
use dreamvm::{distribution::{VmCluster, VmClusterConfig}, prelude::*};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let desk = NodeName::parse("desk@127.0.0.1")?;
    let config = VmClusterConfig::new("local-demo")
        .node(desk.clone(), VmConfig::new())
        .node(NodeName::parse("kiosk@127.0.0.1")?, VmConfig::new());
    let cluster = VmCluster::start(config).await?;
    let [host, kiosk] = cluster.members() else {
        return Err("expected desk and kiosk".into());
    };
    let client = kiosk.node();

    let tickets = Child::process(atom("tickets"), || {
        ProcessSpec::async_task(|mut ctx| async move {
            let mut available = 3_u32;
            while let Some(message) = ctx.recv::<(Pid, u32)>().await {
                let Delivery::Info((reply_to, requested)) = message else { continue };
                if requested == 0 { return Err(ProcessExit::stop("invalid_request")); }
                let reserved = available.min(requested);
                available -= reserved;
                ctx.send(reply_to, reserved).map_err(|_| "reply_failed")?;
            }
            Ok(())
        }).named("tickets")
    });
    let tree = SupervisorSpec::new().child(tickets);
    let supervisor = host.node().spawn_supervisor(tree).await?;
    let first = host.node().whereis("tickets").ok_or("missing tickets")?.pid();
    let timeout = Duration::from_secs(10);

    client
        .with_process(async |ctx| -> Result<(), Box<dyn std::error::Error>> {
            for n in [2_u32, 0, 2] {
                client.send((atom("tickets"), desk.clone()), (ctx.pid(), n)).await?;
                if n == 0 {
                    supervisor.wait_for_restart(atom("tickets"), &first, timeout).await?;
                    println!("Desk restarted after a zero-seat request");
                } else {
                    let reply = ctx.recv_timeout::<u32>(timeout).await?;
                    assert!(matches!(reply, Delivery::Info(seats) if seats == n));
                    println!("Kiosk reserved {n} seats");
                }
            }
            Ok(())
        })
        .await??;

    for (_, outcome) in cluster.stop().await {
        assert_eq!(outcome?, ShutdownOutcome::Drained);
    }
    Ok(())
}
```

The kiosk got two seats again because the supervisor started a fresh desk with
three. Two real BEAM nodes and their private in-process name directory (EPMD)
ran in one Rust executable with no Erlang installed. An Erlang or Elixir node
on the same host can [join the running cluster](docs/guides/distribution/01-connecting-nodes.md)
over Erlang distribution using the demo cookie and the port from
`cluster.epmd_addr().port()` for `ERL_EPMD_PORT`.

## Call BEAM from Rust

Split a shipping label into its depot code and parcel number using Erlang's
built-in `binary:split/2` (the `2` counts its arguments). This program needs
only `dreamvm = "0.1"` and runs without an Erlang installation.

```rust
use dreamvm::{imports::beam_module, prelude::*};
use std::time::Duration;

#[beam_module("binary")]
mod label {
    #[import]
    pub fn split(text: &str, separator: &str) -> Vec<String>;
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let parts = label::split_blocking(vm.node(), "AMS:0042", ":", Duration::from_secs(2))?;
    let [depot, parcel] = parts.as_slice() else { return Err("invalid label".into()) };
    println!("Parcel {parcel} ships from {depot}");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

The parcel number comes back as a Rust string with its leading zeros intact.
Give your own compiled Erlang, Elixir, or Gleam module a typed binding the
same way in [Call BEAM from Rust](docs/guides/polyglot/03-calling-beam-from-rust.md).

## Call Rust from BEAM

A built-in function (BIF) lets you expose Rust directly under an Elixir module
alias or an Erlang module atom. Here one function rounds parcel weight up to
whole kilograms for Elixir callers, while the second prices a shipping zone
under an Erlang module name.

```rust
use dreamvm::bif::bif;

#[bif(elixir = "Parcel.Shipping")]
pub fn billable_kg(grams: u64) -> u64 {
    grams.div_ceil(1000)
}

#[bif(module = "shipping")]
pub fn zone_rate(kg: u64) -> u64 {
    kg * 4
}
```

**Elixir**

```elixir
2 = Parcel.Shipping.billable_kg(1_250) # matches 2
8 = :shipping.zone_rate(2)
```

**Erlang**

```erlang
8 = shipping:zone_rate(2). % matches 8
2 = 'Elixir.Parcel.Shipping':billable_kg(1250).
```

`elixir = "Parcel.Shipping"` registers an idiomatic Elixir alias (backed by
the BEAM atom `'Elixir.Parcel.Shipping'`), while `module = "shipping"`
registers a plain Erlang module atom (`:shipping` in Elixir), and either
language can call both. DREAM decodes each `u64` and returns an ordinary BEAM
integer on the calling process, with no C ABI glue, manual term decoding, or
separate worker.

With the [CLI and build tools](docs/guides/start/01-install.md) installed,
run `dreamvm new --elixir parcel` and `cd parcel`. Choose `--erlang` or
`--gleam` for those layouts. Append both annotated functions below the
existing `use dreamvm::bif::bif;` import in `native/service/src/lib.rs`.
Cargo compiles the Rust crate on your build machine.

```sh
dreamvm test
dreamvm dev
```

`dreamvm dev` opens an interactive Elixir or Erlang shell with hot reload.
Enter the shipping expressions above to price your parcel. For a stateful Rust
worker under an Elixir or Erlang supervision tree, follow
[Rust and BEAM together](docs/guides/polyglot/README.md).

## Try DREAM in an existing BEAM project

**Option A. Install a prebuilt archive.** Download the archive for Linux
with glibc (`x86_64` or `aarch64`) or macOS (`aarch64`) from
[GitHub Releases](https://github.com/erly-dreamer/dreamvm/releases).
Extract it and put its `bin/` directory on your `PATH`. Check the bundled
versions (Erlang/OTP 29.1.2 and Elixir 1.20.5), then run your Mix suite
from the project directory.

```sh
dreamvm doctor --compat
dreamvm mix test
```

For Mix, rebar3, or Gleam, you can also run `dreamvm init` followed by
`dreamvm test`. If your platform needs a source build, follow the
[installation guide](docs/guides/start/01-install.md).

**Option B. Install with mise.** If you use mise (a tool version manager),
follow the [mise plugin guide](mise-dream/README.md) to link the plugin from
a lightweight sparse checkout. Under `[tools]` in your project's `mise.toml`,
replace the `erlang` and `elixir` entries with `dream = "0.1.0"`.

Run `mise install` to download the same prebuilt archive and verify its
SHA-256 checksum. You keep the bare `erl`, `erlc`, `escript`, `elixir`,
`elixirc`, `iex`, and `mix` commands. Try `mise exec -- mix test`,
`mise exec -- rebar3 eunit`, or `mise exec -- gleam test` according to
your project. Keep rebar3 or Gleam installed separately if you use them.

The release includes Rust primitives for `:crypto` and runs OTP's `:ssl` on top
of them, so Hex can fetch packages with `mix deps.get`.
Third-party dynamic C libraries (`.so` NIFs, or native implemented functions)
can't be loaded. Supported Rust extensions, including Rustler crates, link
directly into the executable. Check your dependencies and TLS requirements
against the [known limitations](docs/reference/known-limitations.md) before switching.

## Where should the Rust code run?

| Approach | Crash and memory isolation | Call boundary | Messaging and supervision | Deployment |
| --- | --- | --- | --- | --- |
| C or Rustler NIF (Rustler is the Rust NIF library for stock OTP) | Rustler supports safe Rust. C or `unsafe` bugs can crash the VM, and slow calls need dirty schedulers. | In-process function call | Runs on the calling process with no PID, mailbox, or supervisor of its own | Shared library loaded by OTP |
| Erlang port (an OS subprocess over pipes) | OS isolates the executable's memory and crashes | Encoded messages over pipes | Port owner receives data and exit signals and can reopen the port | Ship the executable with the app |
| Separate microservice or sidecar | Separate OS process and address space | RPC or another wire protocol | Application handles requests and failures | Operate another service |
| **DREAM** | Safe Rust actors own their state. Async actors yield cooperatively off the BEAM schedulers, and supervisors can restart them after panics. `unsafe` native code shares the host process. | Direct BIF or mailbox message, with distribution across nodes | First-class BEAM PIDs, mailboxes, links, and OTP supervisors | Embed in Rust or build one mixed executable |

## Choose your starting point

| What do you want to do? | Start here |
| --- | --- |
| Embed a VM in a Rust application | [Start from Rust](docs/guides/start/02-start-from-rust.md) |
| Use Rust in a Mix, rebar3, or Gleam project | [Start from BEAM](docs/guides/start/03-start-from-beam.md) |
| Design a mailbox and restart failed workers | [Actors and supervision](docs/guides/actors/README.md) |
| Call across languages or link a Rustler extension | [Rust and BEAM together](docs/guides/polyglot/README.md) |
| Recover an account's state by key after its worker stops | [Durable grains](docs/guides/grains/README.md) |
| Connect an Erlang shell to a Rust service | [Distribution](docs/guides/distribution/README.md) |
| Limit the time and memory a tenant's rule can use | [Sandboxing](docs/guides/sandboxing.md) |
| Inspect compiled modules or serialized terms from Rust | [Standalone erly crates](docs/guides/standalone-erly-crates.md) |
| Render a Phoenix LiveView in Rust | [Rust LiveView SDK](https://github.com/erly-dreamer/dreamvm-liveview) |
| Find a walkthrough or a project to run | [Guides](docs/guides/README.md) and [examples](examples/README.md) |
| Check support for a workload | [Features](docs/features.md) and [documentation index](docs/README.md) |

## Compatibility

DREAM tests observable BEAM behavior against Erlang/OTP 29.1.2. Because both the runtime
and SDK are pre-1.0, check the modules your application uses in the
[BEAM compatibility matrix](docs/reference/beam-compat-matrix.md) and review
the [known limitations](docs/reference/known-limitations.md) before deploying.

## Contributing and license

The [contributor guide](CONTRIBUTING.md) covers workspace setup, tests, and
contribution terms. DREAM ships under the [Apache 2.0 license](LICENSE)
with accompanying [notices](NOTICE).
