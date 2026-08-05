# Adding Rust to a Gleam project

Gleam and Rust are both statically typed, and both end up talking to a
dynamically typed runtime at the edges. DREAM lets them meet in the middle:
declare the message types on each side, and they exchange ordinary tagged BEAM
tuples with no NIF bridge, port protocol, or serialization layer in between.

The Rust service gets a pid and participates in supervision the same way a
Gleam or Erlang process does.

The runnable version is the
[gleam-interop example](../../examples/gleam-interop/).

## The Gleam side

Declare the message types, plus the two externals you need to start and call
the service:

```gleam
/// A request understood by the Rust counter.
///
/// The Rust derive uses the same lowercase constructor name and field order,
/// so `Increment(2)` crosses the boundary as `{increment, 2}`.
pub type CounterCall {
  Increment(Int)
}

/// A reply returned by the Rust counter as `{count, value}`.
pub type CounterReply {
  Count(Int)
}

type NativeModule {
  GleamCounter
}

type ServerName {
  Counter
}

type Pid

type SpawnError

@external(erlang, "dreamvm", "spawn_native")
fn spawn_native(
  module: NativeModule,
  arguments: List(Nil),
  name: ServerName,
) -> Result(Pid, SpawnError)

@external(erlang, "gen_server", "call")
fn call(server: Pid, request: CounterCall) -> CounterReply
```

`NativeModule` and `ServerName` exist so that `GleamCounter` and `Counter` are
typed constructors rather than bare atoms — Gleam compiles a nullary
constructor to the snake-cased atom, which is exactly what
`dreamvm:spawn_native/3` expects.

Then it reads like ordinary Gleam:

```gleam
pub fn run() -> #(Int, Int) {
  let assert Ok(counter) = spawn_native(GleamCounter, [], Counter)
  let Count(first) = call(counter, Increment(40))
  let Count(second) = call(counter, Increment(2))
  #(first, second)
}
```

## The Rust side

The same protocol, declared in Rust:

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::process::register_native_typed_gen_server;

#[derive(Clone, Decode, Encode, Request)]
#[reply(CounterReply)]
enum CounterCall {
    Increment(i64),
}

#[derive(Clone, Decode, Encode)]
enum CounterReply {
    Count(i64),
}

struct Counter {
    value: i64,
}

impl Counter {
    fn from_beam_args(_args: Vec<OwnedTerm>) -> Result<Self, String> {
        Ok(Self { value: 0 })
    }
}

impl TypedGenServer for Counter {
    type Calls = CounterCall;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<CounterCall> for Counter {
    fn handle_call(
        &mut self,
        req: CounterCall,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CounterReply> {
        let CounterCall::Increment(by) = req;
        self.value += by;
        TypedCallReply::Reply(CounterReply::Count(self.value))
    }
}

// Makes this type startable from BEAM code as `gleam_counter`.
register_native_typed_gen_server!(gleam_counter, Counter, Counter::from_beam_args);
```

Both sides describe the same wire shape independently, and neither generates
the other. Each compiler checks its own half, so a mismatch between them
surfaces as a decode failure at runtime. Keep the protocol small and cover it
with a test that calls across the boundary.

## Supervision

The service has a standard BEAM pid, so it goes into a Gleam supervisor like
any other child, and it answers `gen_server` lifecycle messages. Shutdowns and
restarts manage the Rust process the same way they manage a Gleam one.

## Development workflow

Gleam compiles ahead of time, so it stays a build input. Extract the assembled
executable's tools to a directory and put them on `PATH`:

```console
dreamvm link build/dream-tools
export PATH="$PWD/build/dream-tools:$PATH"
```

Then use Gleam's own tooling, running the result against DREAM:

```console
gleam export erlang-shipment
erl -pa build/erlang-shipment/gleam_interop/ebin -noshell -eval '...'
```

Re-run `gleam export erlang-shipment` after each edit. The loose `-pa`
directory takes precedence over the bundled BEAM files, so the Rust service and
runtime stay loaded while your Gleam code changes underneath.

## Building for deployment

```console
dreamvm build --manifest dream.build.toml --locked --output build/bin/gleam-interop
```

One manifest builds the Gleam project, links the Rust crate, and embeds the OTP
runtime. The output needs neither Erlang nor Gleam installed on the deployment
machine.

## What to read next

- [Messages and terms](messages-and-terms.md) — the encoding both sides target.
- [Application assembly](assembly.md) — the manifest format.
- [Gleam interop example](../../examples/gleam-interop/) — this guide as a
  checked project.
- [Elixir with Rust](elixir-with-rust.md) and
  [Erlang with Rust](erlang-with-rust.md) — the same pattern elsewhere.
