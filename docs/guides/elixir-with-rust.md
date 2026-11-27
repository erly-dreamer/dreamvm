# Use Elixir and Rust with DREAM

DREAM runs Elixir applications and exposes a Rust SDK for embedding the VM.
Rust can call Elixir through typed imports or eval, and Elixir can call Rust
services through the ordinary `GenServer.call/2` protocol. Linked `#[bif]`
functions and supported Rustler 0.37.4 crates also let Elixir call Rust
functions directly; see [Call Rust from BEAM code](calling-rust-from-beam.md).

## Assemble a Mix application with `dream.toml`

Add a unified `dream.toml` at your Mix project root (or run `dreamvm init` to
generate one automatically):

```toml
[project]
name = "my_app"
runtime = "elixir"
beam = { kind = "mix" }
start_apps = ["my_app"]

[rust]
companion_modules = ["Elixir.MyApp.Native"]

[build]
codegen = "jit"
snapshot = true
```

Build and run the self-contained executable:

```console
dreamvm build --locked --output dist/my_app
./dist/my_app daemon --start my_app
```

When `[rust]` omits `manifest`, `dreamvm build` auto-discovers
`native/Cargo.toml`, `native/service/Cargo.toml`, or root `Cargo.toml` and
links crates that depend on `dreamvm`, `dreamvm-liveview`, or `rustler`. The
[Phoenix acceptance application](../../acceptance/phoenix_app/) demonstrates a
full BEAM-only Mix assembly, and the [Rustler NIF oracle](../../acceptance/rustler_oracle/)
demonstrates a Mix application with a statically linked Rustler crate. See
[Application assembly](assembly.md).

## Run Elixir from a Rust host and iterate with `dreamvm dev`

To embed Elixir inside a Rust binary, start with
[Embedded Elixir](../../examples/embedded-elixir/), which loads Elixir code,
calls it, and reloads a module live. For a smaller call example, see
[Calling BEAM](../../examples/calling-beam/).

During daily development, run `dreamvm dev` (or `dreamvm iex -S mix`) in the
Mix project directory without writing a `dream.toml` first. DREAM intercepts
`:erlang.load_nif/2` for local `native/*` Rustler crates, compiles them against
its safe Rustler compatibility shim, and hot-reloads edits to `.ex`, `.heex`,
`native/*/src/*.rs`, `config/*.exs`, and `mix.exs` dependencies in place; see
[Interactive development and hot reload](dev-workflow-and-hot-reload.md).

## Embedded Elixir wrappers and companion modules

Elixir code running on DREAM can use the bundled `DreamVM`, `DreamVM.Native`,
`DreamVM.Sim`, and `DreamVM.Debug` modules directly for typed service starting,
build metadata, simulation faults, tail-call frame capture, and breakpoints:

```elixir
{:ok, pid} = DreamVM.Native.spawn_link(:worker, [seed: 1], :worker_srv)
info = DreamVM.build_info()
```

When exposing pure-Rust `#[bif]` functions directly under an Elixir module
atom (such as `Elixir.MyApp.Native`), list the module in `dream.toml` under
`[rust] companion_modules` so `dreamvm dev` and `dreamvm build` synthesize
discoverable `.beam` stubs. Verify cross-module `@spec` and `@behaviour`
contracts with `dreamvm check --specs`, and inspect live native heap and
scheduler metrics with `dreamvm top`.

## Start a compiled Rust service from Elixir

A runtime-installed Rust service factory can participate in an Elixir
supervision tree. Its child start function calls
`DreamVM.Native.spawn_link(type, arguments, name)` (or `:dreamvm_native.spawn_link/3`),
which returns `{:ok, pid}` after initialization and readiness and links the
child to its caller:

```elixir
children = [
  %{
    id: :price_engine,
    start: {DreamVM.Native, :spawn_link, [:price_engine_factory, [factor: 2], :price_engine]}
  }
]
```

See [Start a compiled Rust service](erlang-with-rust.md#start-a-compiled-rust-service-from-erlang)
for arguments and failure results, and [Supervision](supervision.md) for child
lifecycle rules.

## Test compatibility

Run ExUnit on DREAM with `dreamvm mix test` and compare against the pinned OTP
release on the same inputs. The [acceptance testing guide](acceptance-testing.md)
covers full-stack Phoenix endpoints, LiveView wire behavior, distribution, and
code reload. For Rust-side tests calling BEAM modules, see
[Test from Rust](testing-from-rust.md); for BEAM-side suites, see
[Test from BEAM](testing-from-beam.md).
