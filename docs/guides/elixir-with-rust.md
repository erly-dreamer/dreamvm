# Use Elixir and Rust with DREAM

DREAM runs Mix and Phoenix applications on OTP 29 semantics while letting Elixir
and Rust share one process tree, memory space, and executable. Elixir can
supervise stateful Rust `GenServer` workers, run durable virtual actors with
`use DreamVM.Grain`, call statically linked `#[bif(typed)]` functions or
unchanged Rustler `0.37.4` NIF crates, and mount typed Rust LiveViews.

For packaging a Mix + Rust project into `build/<name>` with `dreamvm.toml`, see
[Application assembly](assembly.md) and the
[configuration reference](../reference/configuration.md).

## Supervise a Rust service from Elixir

Register a service factory in Rust with `dreamvm::register_service!` and start
it inside your Elixir `Application` supervision tree with
`DreamVM.Native.spawn_link/2,3`. It decodes the init argument, links the Rust
service to the supervisor, registers its name, and returns `{:ok, pid}` (or
`{:error, reason}`):

```elixir
children = [
  %{
    id: :inventory_cache,
    start: {DreamVM.Native, :spawn_link, [:inventory_cache, %{capacity: 1_000}, :inventory_cache]}
  }
]
```

Once started, Elixir callers use `GenServer.call(:inventory_cache, request)` and
`GenServer.cast/2` directly. When the Rust state derives `Inspect` (with
`#[inspect(redact)]` on sensitive fields) and the registered factory constructs
it with `ServiceSpec::typed_inspectable` (rather than `ServiceSpec::typed`,
which leaves state opaque), Elixir can inspect live state safely by PID:

```elixir
pid = Process.whereis(:inventory_cache)
{:ok, state_map} = DreamVM.Native.inspect_state(pid)
```

See [`06-rust-and-elixir-services`](../../examples/06-rust-and-elixir-services/)
for a complete Mix + Rust service walkthrough.

## Call across Elixir and Rust modules

Elixir module atoms carry an `"Elixir."` prefix at the BEAM level:

- **Calling Elixir from Rust:** declare `#[beam_module("Elixir.Fulfillment.TaxPolicy")]`
  to generate checked Rust functions that map Elixir exceptions to
  `ImportError::Raised`. See [Call BEAM code from Rust](calling-beam-from-rust.md).
- **Calling Rust from Elixir:** write `#[bif(module = "Elixir.MyApp.Native", typed)]`
  (listing `"Elixir.MyApp.Native"` under `[rust] companion_modules` in
  `dreamvm.toml` so `.beam` stubs are generated automatically), or keep an
  existing `@on_load :erlang.load_nif/2` module backed by a Rustler `0.37.4`
  crate. See [Call Rust from BEAM code](calling-rust-from-beam.md),
  [Migrating Rustler NIFs](migrating-nifs.md), and
  [`07-rust-bifs-and-rustler-nifs`](../../examples/07-rust-bifs-and-rustler-nifs/).

## Build Elixir grains and Rust LiveViews

- **Durable virtual actors (`use DreamVM.Grain`):** model keyed entities such as
  gift cards, carts, or sessions without writing Rust. Pass `storage_dir` on
  registration to persist state and recorded side-effect receipts (`effect/2`),
  deduplicate retries by `request_id`, and passivate idle grains automatically.
  See [Durable virtual actors](durable-grains.md) and
  [`08-elixir-durable-grains`](../../examples/08-elixir-durable-grains/).
- **Phoenix and typed Rust LiveViews:** DREAM runs unmodified Phoenix apps and
  lets individual routes mount Rust views (`dreamvm-liveview`) through
  `DreamVM.LiveView.Adapter`, combining Phoenix's WebSocket diff engine with
  compile-time checked `heex!` and `heex_svg!` templates. See
  [Phoenix and LiveView](phoenix-liveview.md) and
  [`10-phoenix-rust-liveview`](../../examples/10-phoenix-rust-liveview/).

## Live reload, checks, and testing

Run `dreamvm dev` inside your project directory to watch `.ex`, `.heex`,
`config/*.exs` (applying runtime config diffs live), `mix.exs`, and linked Rust
crates in one session while preserving open sockets and layout-compatible Rust
state. In Mix-owned projects (such as `07-rust-bifs-and-rustler-nifs` or
`10-phoenix-rust-liveview`), `dreamvm dev` opens an interactive IEx prompt where
you can call `DreamVM.code_info()` directly; in Rust-owned projects (such as
`06-rust-and-elixir-services`), `dreamvm dev` supervises the Rust host binary
instead, so call `DreamVM.code_info()` (`:dreamvm.code_info/0`) from application
code or inspect reachable named nodes live with `dreamvm top`. See
[Interactive development and hot reload](dev-workflow-and-hot-reload.md).

Run ExUnit and Rust test suites plus unified manifest, Rust boundary lint, Cargo
typecheck, and BEAM `@spec`/`@behaviour` verification with zero flags:

```console
dreamvm test
dreamvm check
```

See [Test from BEAM](testing-from-beam.md) and
[Test from Rust](testing-from-rust.md) for ExUnit and OTP differential suites.
