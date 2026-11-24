# Your first DREAM service

By the end of this guide you will have a Rust program that starts the DREAM
virtual machine, runs a stateful Rust process inside it, and talks to that
process over a typed protocol. No Erlang or Elixir is involved: DREAM's process
model works on its own, and this is the smallest useful way to see it.

The finished program is committed as the
[native-counter example](../../examples/native-counter/), which has a test that
runs on every build.

## What you will build

A counter service that owns a number and accepts three messages:

- `Increment` — a call that adds a number and replies with the new total.
- `Get` — a call that replies with the current total.
- `Add` — a cast, meaning fire-and-forget: it adds a number and never replies.

The distinction between a call and a cast is the same one Erlang's `gen_server`
makes. A call blocks the caller until a reply arrives; a cast returns as soon
as the message is queued.

## Prerequisites

- The Rust toolchain pinned in `rust-toolchain.toml` (currently 1.100.0).
- A DREAM source checkout. DREAM is not published to crates.io yet, so
  dependencies are path dependencies. See the
  [installation guide](install.md).

## Create the project

The CLI scaffolds a native-only project:

```console
dreamvm new --native my-counter
cd my-counter
```

To start from an ordinary `cargo new my-counter` instead, choose one of the
unified `dreamvm` compilation profiles (`actors` for pure-Rust local services,
`actors` + `cluster` for pure-Rust distributed actors, `beam-core` for minimal
embedded BEAM, or default `full`):

```toml
# Unified dreamvm SDK (target published profile selection; Apache-2.0)
[dependencies]
dreamvm = { version = "0.1", default-features = false, features = ["actors"] }
```

In a pre-release source checkout where path dependencies still point at
`crates/dreamvm-native`, use `native-processes` for the same pure-Rust actor
profile without the BEAM engine:

```toml
[dependencies]
dreamvm-native = { path = "../path/to/dreamvm/crates/dreamvm-native", default-features = false, features = ["native-processes"] }
```

Turning off default features and asking only for `actors` (or `native-processes`
during pre-release transition) gives you the process model without the BEAM
engine: pids, mailboxes, links, monitors, supervision, and all three process
homes, in a pure Rust dependency. Use `beam-core` or default `full` when the
application also needs to load Erlang or Elixir code.

## Define the protocol

Rust and BEAM code exchange ordinary BEAM terms, so a Rust type that crosses a
process boundary has to say how it maps onto one. The `Encode` and `Decode`
derives do that, and `Request` links a request type to the type it replies
with.

```rust
use dreamvm_native::prelude::*;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Count)]
struct Increment {
    by: u64,
}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(CurrentCount)]
struct Get;

#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
struct Add {
    by: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct CurrentCount {
    value: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct Count {
    value: u64,
}
```

`#[reply(Count)]` is what makes
`counter.call_blocking(Increment { by: 42 }, timeout)` return a `Count` and nothing else — the compiler knows the pairing, so there is
no downcast and no runtime type check at the call site.

`#[term(tuple)]` chooses the BEAM representation. A named struct encodes as a
map by default; `tuple` makes it a tagged tuple such as `{increment, 42}`,
which is the shape Erlang code usually pattern-matches on. Nothing here
requires BEAM code to exist — the representation only matters once a message
crosses into one — but choosing it up front costs nothing.

## Implement the service

The state is a single number:

```rust
struct Counter {
    value: u64,
}
```

`TypedGenServer` declares which messages the service handles. `Calls` lists the
request types, `Cast` names the single cast type, and `Info` covers plain
messages with no OTP envelope — `NoMessage` says this service does not expect
any.

```rust
# use dreamvm_native::prelude::*;
# #[derive(Clone, Debug, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(Count)]
# struct Increment { by: u64 }
# #[derive(Clone, Debug, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(CurrentCount)]
# struct Get;
# #[derive(Clone, Debug, Decode, Encode)]
# #[term(tuple)]
# struct Add { by: u64 }
# #[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
# #[term(tuple)]
# struct CurrentCount { value: u64 }
# #[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
# #[term(tuple)]
# struct Count { value: u64 }
# struct Counter { value: u64 }
# impl HandleCall<Increment> for Counter {
#     fn handle_call(&mut self, request: Increment, _: &mut ServiceContext<'_>) -> TypedCallReply<Count, Self> {
#         TypedCallReply::Reply(Count { value: request.by })
#     }
# }
# impl HandleCall<Get> for Counter {
#     fn handle_call(&mut self, _: Get, _: &mut ServiceContext<'_>) -> TypedCallReply<CurrentCount, Self> {
#         TypedCallReply::Reply(CurrentCount { value: self.value })
#     }
# }
impl TypedGenServer for Counter {
    type Calls = calls![Increment, Get];
    type Cast = Add;
    type Info = NoMessage;

    fn handle_cast(&mut self, message: Add, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        self.value += message.by;
        TypedAction::Continue
    }
}
```

Each call type gets its own `HandleCall` impl, so the reply type is checked per
request rather than per service:

```rust
# use dreamvm_native::prelude::*;
# #[derive(Clone, Debug, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(Count)]
# struct Increment { by: u64 }
# #[derive(Clone, Debug, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(CurrentCount)]
# struct Get;
# #[derive(Clone, Debug, Decode, Encode)]
# #[term(tuple)]
# struct Add { by: u64 }
# #[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
# #[term(tuple)]
# struct CurrentCount { value: u64 }
# #[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
# #[term(tuple)]
# struct Count { value: u64 }
# struct Counter { value: u64 }
# impl TypedGenServer for Counter {
#     type Calls = calls![Increment, Get];
#     type Cast = Add;
#     type Info = NoMessage;
#     fn handle_cast(&mut self, message: Add, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
#         self.value += message.by;
#         TypedAction::Continue
#     }
# }
impl HandleCall<Increment> for Counter {
    fn handle_call(
        &mut self,
        request: Increment,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Count, Self> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }
}

impl HandleCall<Get> for Counter {
    fn handle_call(
        &mut self,
        _request: Get,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CurrentCount, Self> {
        TypedCallReply::Reply(CurrentCount { value: self.value })
    }
}
```

Handlers take `&mut self`, so the state is plain owned Rust data with no locks
around it. Only one message is handled at a time, which is what makes that
safe.

A call whose request matches none of the listed types stops the service with
`{bad_call, Request}`, as an Erlang `gen_server` without a matching
`handle_call` clause crashes. A cast or plain message that does not decode as
`Cast` or `Info` is dropped.

## Start the VM and talk to it

```rust
# use dreamvm_native::prelude::*;
# #[derive(Clone, Debug, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(Count)]
# struct Increment { by: u64 }
# #[derive(Clone, Debug, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(CurrentCount)]
# struct Get;
# #[derive(Clone, Debug, Decode, Encode)]
# #[term(tuple)]
# struct Add { by: u64 }
# #[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
# #[term(tuple)]
# struct CurrentCount { value: u64 }
# #[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
# #[term(tuple)]
# struct Count { value: u64 }
# struct Counter { value: u64 }
# impl TypedGenServer for Counter {
#     type Calls = calls![Increment, Get];
#     type Cast = Add;
#     type Info = NoMessage;
#     fn handle_cast(&mut self, message: Add, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
#         self.value += message.by;
#         TypedAction::Continue
#     }
# }
# impl HandleCall<Increment> for Counter {
#     fn handle_call(&mut self, request: Increment, _: &mut ServiceContext<'_>) -> TypedCallReply<Count, Self> {
#         self.value += request.by;
#         TypedCallReply::Reply(Count { value: self.value })
#     }
# }
# impl HandleCall<Get> for Counter {
#     fn handle_call(&mut self, _: Get, _: &mut ServiceContext<'_>) -> TypedCallReply<CurrentCount, Self> {
#         TypedCallReply::Reply(CurrentCount { value: self.value })
#     }
# }
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let node = vm.node();

    let counter = node.spawn_service_blocking(ServiceSpec::typed(|| Counter { value: 0 }))?;

    let incremented = counter.call_blocking(Increment { by: 42 }, Duration::from_secs(2))?;
    println!("after increment: {}", incremented.value);

    counter.cast_blocking(Add { by: 8 })?;

    let current = counter.call_blocking(Get, Duration::from_secs(2))?;
    println!("current count: {}", current.value);

    if vm.stop_blocking() != ShutdownOutcome::Drained {
        return Err("DREAM stopped without a clean drain".into());
    }
    Ok(())
}
```

Running it prints:

```text
after increment: 42
current count: 50
```

Three details to carry forward:

- **Every call carries a timeout.** The service could crash, be busy, or live
  on a node that has gone away, so `call_blocking` takes an explicit
  `Duration`.
- **`spawn_service_blocking` takes a factory.** The closure runs again on every
  supervised restart, which is what lets a restarted process start from clean
  state.
- **`stop_blocking` reports what happened.** `ShutdownOutcome::Drained` means
  every process exited on its own; the other outcomes tell you the VM had to
  give up waiting. Checking it turns a silent partial shutdown into a visible
  one.

## What you just did

The counter ran as a real process. It has a pid, a mailbox, and the same
isolation an Erlang process has: if a handler panics, DREAM converts the unwind
into an exit signal, that one process dies, and the rest of the VM keeps
running. Put it under a supervisor and it comes back automatically.

The handle returned by `spawn_service_blocking` remembers which VM owns the
process, so a handle from one VM cannot be used to reach a same-numbered pid in
another. Call `pid()` on it when a protocol needs the plain BEAM pid.

## What to read next

- [Configuring DREAM with `dream.toml`](configuration.md) — unified project,
  profile, target, and runtime configuration (`dreamvm init` and
  `dreamvm config effective`).
- [Building and deploying](building-and-deploying.md) — assembling lean
  `dreamvm-runner` executables and running `dreamvm daemon`.
- [Unified `dream.toml` reference](../reference/configuration.md) — every
  schema field, precedence rung, feature preset, and environment variable.
- [Messages and terms](messages-and-terms.md) — the full mapping between Rust
  types and BEAM terms.
- [Supervision](supervision.md) — restart policies for the service you just
  wrote.
- [Process homes](process-homes.md) — when async is the wrong home and a thread
  or fiber is the right one.
- [Elixir with Rust](elixir-with-rust.md) — calling this service from a Mix
  application.
