# Use Elixir and Rust with DREAM

DREAM runs Elixir applications and exposes a Rust SDK for embedding the VM.
Rust can call Elixir through typed imports or eval, and Elixir can call Rust
services through the ordinary `GenServer.call` protocol. Linked `#[bif]`
functions also let Elixir call short Rust operations directly; see
[Call Rust from BEAM code](calling-rust-from-beam.md).

## Run Elixir from a Rust application

Start with [Embedded Elixir](../../examples/embedded-elixir/). It shows a Rust
application loading Elixir code, calling it, and reloading a module. For a
smaller call example, use [Calling BEAM](../../examples/calling-beam/).

An existing Mix application can be packaged into an executable with
`dreamvm build`. The [Phoenix application](../../acceptance/phoenix_app/) is
the checked BEAM-only assembly path; [Application assembly](assembly.md)
explains its manifest and runtime profile.

During daily development, run `dreamvm dev` (or `dreamvm iex -S mix`) in the Mix
project directory without writing a `dream.build.toml` first. DREAM intercepts
`:erlang.load_nif/2` for local `native/*` Rustler crates, compiles them against
its safe Rustler compatibility shim, and hot-reloads edits to `.ex`, `.heex`,
`native/*/src/*.rs`, `config/*.exs`, and `mix.exs` dependencies in place; see
[Interactive development and hot reload](dev-workflow-and-hot-reload.md).

## Embedded Elixir wrappers and companion modules

Elixir code running on DREAM can use the bundled `DreamVm`, `DreamVm.Native`,
and `DreamVm.Sim` modules directly for typed service starting, build metadata,
simulation faults, and Erlang-side `:dreamvm_debug` utilities such as
`ShadowRing` capture and breakpoints:

```elixir
{:ok, pid} = DreamVm.Native.spawn_link(:worker, [seed: 1], :worker_srv)
info = DreamVm.Native.build_info()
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
`:dreamvm.spawn_native(type, arguments, name)`, which returns `{:ok, pid}`
after initialization and readiness and links the child to its caller. The
runtime must supply the named factory. See
[Start a compiled Rust service](erlang-with-rust.md#start-a-compiled-rust-service-from-erlang)
for arguments and failure results, and [Supervision](supervision.md) for child
lifecycle rules.

## Test compatibility

Use the same Elixir input against pinned OTP and DREAM. The
[Phoenix acceptance suite](acceptance-testing.md) checks real endpoints,
LiveView wire behavior, distribution, and code reload. For a single BEAM
function called from Rust, [Test from Rust](testing-from-rust.md) shows the
fixture and oracle pattern.
