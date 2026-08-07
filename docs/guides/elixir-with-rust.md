# Adding Rust to an Elixir project

The usual ways to call Rust from Elixir — NIFs, ports, sidecars — all leave the
Rust outside the process model. A NIF runs on the caller's process and takes it
down if it panics. A port is an OS process behind a byte pipe. A sidecar is a
network hop with its own deployment story.

DREAM puts the Rust inside. A native service gets a pid, a mailbox, links and
monitors, and a place in your supervision tree, and Elixir talks to it with
`GenServer.call/2` — no bridge protocol, because there is nothing to bridge.

The runnable version is the
[supervised-counter example](../../examples/supervised-counter/).

## Project layout

Rust and Elixir live in one repository, with the Rust crate under `native/` by
convention:

- `native/counter/src/lib.rs` — the request protocol and the Rust service.
- `lib/supervised_counter/application.ex` — an ordinary OTP child spec.
- `dream.build.toml` — assembles the Mix application and the crate into one
  executable.

## The Rust side

Model the protocol as an enum, implement `TypedGenServer`, and register the
type under an atom so BEAM code can start it:

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::process::register_native_typed_gen_server;

#[derive(Clone, Decode, Encode, Request)]
#[reply(CounterReply)]
enum CounterCall {
    Increment(i64),
    Get,
    Crash,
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
        request: CounterCall,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CounterReply> {
        match request {
            CounterCall::Increment(by) => {
                self.value += by;
                TypedCallReply::Reply(CounterReply::Count(self.value))
            }
            CounterCall::Get => TypedCallReply::Reply(CounterReply::Count(self.value)),
            CounterCall::Crash => panic!("crash requested by the example"),
        }
    }
}

register_native_typed_gen_server!(supervised_counter, Counter, Counter::from_beam_args);
```

The enum lands on the shapes Elixir already writes: `Increment(i64)` encodes as
`{:increment, by}` and `Get` as the bare atom `:get`. See
[Messages and terms](messages-and-terms.md) for the full mapping.

`from_beam_args` is the constructor the BEAM side calls, receiving whatever
arguments the child spec passed. It runs again on every restart, which is what
gives a restarted process clean state.

Its parameter is generic over any type implementing `Decode`, so
`Vec<OwnedTerm>` above accepts the raw list, and a `#[derive(Decode)]` struct
would accept a decoded shape instead. Both spellings appear in the docs; they
are the same mechanism.

## The Elixir side

`register_native_typed_gen_server!` makes the Rust type startable as
`:supervised_counter`, so it goes into a supervision tree as an ordinary child
spec:

```elixir
children = [
  %{
    id: :counter,
    start: {:dreamvm, :spawn_native, [:supervised_counter, [], :counter]},
    restart: :permanent
  }
]

Supervisor.start_link(children, strategy: :one_for_one, name: MyApp.Supervisor)
```

`:dreamvm.spawn_native/3` takes the registered type, the init arguments, and
the name to register the process under. It has the same start-link shape as any
Elixir GenServer child, so the supervisor owns its restart policy and receives
its exits normally.

Calls are ordinary calls:

```elixir
{:count, 1} = GenServer.call(:counter, {:increment, 1})
{:count, 1} = GenServer.call(:counter, :get)
```

And crashes are ordinary crashes. `CounterCall::Crash` panics in Rust; DREAM
converts the unwind into an exit signal, the supervisor sees an abnormal exit,
and a replacement starts under the same registered name. Nothing in the Elixir
code special-cases the fact that the child is Rust.

## Development workflow

Assemble the application into an executable that doubles as your local tool:

```console
dreamvm build \
  --locked \
  --output build/bin/dreamvm
```

That executable replaces your system `mix` for this project:

```console
./build/bin/dreamvm mix test
./build/bin/dreamvm mix run --no-start
./build/bin/dreamvm mix phx.server
```

Mix compiles source and `priv` files into its ordinary `_build` directory, so
re-running a command recompiles only what changed and the usual reload
behaviour applies. The linked Rust service and the embedded language runtime
stay available across those cycles — you only rebuild the executable when the
Rust changes.

## Building for deployment

```console
dreamvm build \
  --locked \
  --eject build/assembled \
  --output build/bin/dreamvm
```

The result carries the production copy of the application and the linked Rust
service, with no loose `ebin`, no application source, and no system Elixir
required on the target. See [Application assembly](assembly.md) and
[Deployment](deployment.md).

## The other direction

If the project is really a Rust application that wants to run Elixir inside it,
the relationship inverts: Rust owns `main()`, starts the VM with
`Vm::start_blocking(VmConfig::new())`, and loads Elixir code into it. See
[Embedding DREAM](embedding.md) and the
[embedded-elixir example](../../examples/embedded-elixir/).

## What to read next

- [Supervision](supervision.md) — restart policies, from either side.
- [Phoenix and LiveView](phoenix-liveview.md) — a Phoenix application on DREAM.
- [Erlang with Rust](erlang-with-rust.md) and
  [Gleam with Rust](gleam-with-rust.md) — the same shape in the other BEAM
  languages.
- [Migrating Rustler NIFs](migrating-nifs.md) — if you already have a NIF.
