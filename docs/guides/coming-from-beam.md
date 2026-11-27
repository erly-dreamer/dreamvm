# Coming from Erlang or Elixir

DREAM runs your Erlang, Elixir, and Gleam code on a Rust-implemented BEAM VM
and lets Rust services join your supervision trees as ordinary processes. You
keep `GenServer`, supervision, distribution, hot code reload, and Mix or
rebar3 workflows, while adding Rust where you want native speed or static
typing without NIF crash risks or extra network hops.

## Run existing BEAM code on DREAM

DREAM ships drop-in compatibility entry points (`dreamvm erl`, `dreamvm iex`,
`dreamvm elixir`, `dreamvm mix`, `dreamvm run`) so you can run existing BEAM
code before writing a single line of Rust.

After building `dreamvm` from source (`mise install && cargo build --release -p dreamvm-cli`),
run a compiled `.beam` module directly:

```console
./target/release/dreamvm run \
  crates/dreamvm-test-support/fixtures/factorial.beam \
  factorial:fact/1 20
```

Expected output:

```text
2432902008176640000
```

Once `dreamvm` is installed on `PATH` (see [Install DREAM](install.md)), run
standard Mix or Erlang commands under DREAM:

```console
dreamvm mix test
dreamvm erl -noshell -eval 'io:format("~p~n", [lists:seq(1, 5)]), halt(0).'
```

To scaffold a new mixed-language project with an Elixir, Erlang, or Gleam
application alongside a typed Rust service:

```console
dreamvm new --elixir my-elixir-app
dreamvm new --erlang my-erlang-app
dreamvm new --gleam my-gleam-app
```

## What stays familiar

Your `.beam` modules, OTP applications, process messages, links, monitors,
supervisors, and `GenServer.call/2` protocol remain standard BEAM concepts.
DREAM is tested continuously against the OTP release pinned in `mise.toml` on
the same compiled bytecode and inputs. Check the
[BEAM compatibility matrix](../reference/beam-compat-matrix.md) for current
module coverage and known gaps.

For an existing Mix or rebar3 application, package it into a standalone
executable with `dreamvm build`; see [Application assembly](assembly.md). The
[Phoenix acceptance application](../../acceptance/phoenix_app/) runs HTTP,
LiveView, Channels, PubSub, Presence, and distribution as a BEAM-only
application on DREAM.

## Call a Rust service from Elixir

A Rust `TypedGenServer` registers under an ordinary BEAM atom and speaks the
standard OTP `gen_server` protocol. From Elixir, callers do not need a bridge
library or custom serialization format:

```elixir
# Registering a Rust service as :price_engine makes it look like any GenServer.
{:scaled, total} = GenServer.call(:price_engine, {:scale, 100})

# Standard OTP :sys introspection works on native Rust services too.
pid = Process.whereis(:price_engine)
:ok = :sys.suspend(pid, 2_000)
status = :sys.get_status(pid, 2_000)
:ok = :sys.resume(pid, 2_000)
```

On the Rust side, `#[derive(Decode, Encode, Request)]` generates the BEAM term
codecs and ties the request enum to its reply type, while `TypedGenServer` and
`HandleCall` implement the `GenServer` callback:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Decode, Encode, Request)]
#[reply(PricingReply)]
enum PricingCall { Scale(i64) }

#[derive(Clone, Decode, Encode)]
enum PricingReply { Scaled(i64) }

struct PriceEngine { factor: i64 }

impl TypedGenServer for PriceEngine {
    type Calls = PricingCall;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<PricingCall> for PriceEngine {
    fn handle_call(
        &mut self,
        PricingCall::Scale(value): PricingCall,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<PricingReply, Self> {
        TypedCallReply::Reply(PricingReply::Scaled(value * self.factor))
    }
}
```

Every incoming BEAM term decodes into `PricingCall` before `handle_call` runs.
If the Rust handler panics, DREAM exits the process with reason
`{:rust_panic, message}` instead of crashing the VM, which links, monitors, and
supervisors observe and restart like any crashed `GenServer`.

See [Embedded Elixir](../../examples/embedded-elixir/) for this complete
Elixir-calling-Rust workflow with live `Code.compile_string/1` reload, and
[Gleam service](../../examples/gleam-service/) for starting a Rust service
directly from an OTP supervisor with `dreamvm_native:spawn_link/3`.

## Vocabulary bridge: BEAM to Rust

| BEAM concept | Rust / DREAM equivalent | Why it matters |
| --- | --- | --- |
| Process (`spawn`, `GenServer`) | `TypedGenServer` or `ProcessSpec` | Same pid, mailbox, links, monitors, and supervision; Rust state is owned by one process with no locks |
| Supervisor (`Supervisor`, `child_spec`) | `SupervisorSpec` and `Child` | Same restart strategies (`OneForOne`, etc.), restart intensity, and shutdown timeouts |
| Behaviour / Protocol | Rust `trait` (`TypedGenServer`, `Encode`) | Declares the callbacks a struct implements, checked at compile time |
| Immutable BEAM term | Owned Rust value or borrow (`&T`, `&mut T`) | Rust enforces single-owner or exclusive mutable access at compile time without a garbage collector |
| C NIF / Rustler NIF | `#[bif]` or DREAM's Rustler shim | Compiled and statically linked into the binary with no dynamic `.so` loading |
| BEAM scheduler | Process homes: Async (Tokio), OS Thread, or Fiber | Pick Tokio for async I/O, bounded OS threads for blocking calls, or fibers for cooperative VM work |
| Durable stateful GenServer + registry | Virtual actors (`DreamVM.Grain` / `dreamvm::grain`) | Address entities by `{Type, Id}` with lazy wake, crash replay, and idle passivation |
| Mix release / `rebar3 release` | `dreamvm build` | Packages BEAM apps, OTP stdlib, and linked Rust crates into one standalone binary |

## Choose how to combine Rust and BEAM

You can adopt Rust incrementally depending on what your application needs:

- **Embed or call BEAM from a Rust host:** Start with
  [Calling BEAM](../../examples/calling-beam/),
  [Embedded Elixir](../../examples/embedded-elixir/), or
  [Embedded rules](../../examples/embedded-rules/).
- **Link native Rust functions directly into BEAM modules:** Use `#[bif]` for
  new DREAM-native functions, or keep existing Rustler 0.37.4 source compiling
  for both stock OTP and DREAM through the Rustler shim. Read
  [Call Rust from BEAM code](calling-rust-from-beam.md),
  [Native functions](native-functions.md), and
  [Migrating Rustler NIFs](migrating-nifs.md), or inspect the
  [Rustler NIF oracle](../../acceptance/rustler_oracle/).
- **Build Phoenix LiveViews with typed Rust callbacks:** See
  [Phoenix and LiveView](phoenix-liveview.md) and
  [Tokenboard](../../examples/tokenboard/).
- **Use DREAM's process model in standalone Rust services:** Select the
  `actors` (or `actors, cluster`) profile on `dreamvm` when a Rust microservice
  needs pids, mailboxes, and supervision without embedding the BEAM engine. See
  [Native counter](../../examples/native-counter/) and
  [Native supervision](../../examples/native-supervision/).

## Test compatibility against OTP

Keep real `.beam` fixtures compiled with the `mise.toml`-pinned toolchain and
compare DREAM against stock OTP on the same inputs (return terms, exceptions,
mailbox ordering, and external effects). Read
[Test from BEAM](testing-from-beam.md),
[Interop testing](../../examples/interop-testing/), and
[Acceptance testing](acceptance-testing.md) for unit, differential, and
full-stack testing workflows.

## Continue from here

- [Elixir with Rust](elixir-with-rust.md)
- [Erlang with Rust](erlang-with-rust.md)
- [Gleam with Rust](gleam-with-rust.md)
- [Move a hot BEAM path to Rust](calling-rust-from-beam.md#move-a-hot-beam-path-to-rust)
- [Interactive development and hot reload](dev-workflow-and-hot-reload.md)
- [Application assembly](assembly.md)
