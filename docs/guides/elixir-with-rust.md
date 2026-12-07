# Use Elixir and Rust with DREAM

DREAM runs Mix and Phoenix applications on OTP 29 semantics while letting Elixir
and Rust share one process tree, memory space, and executable. Elixir can
supervise stateful Rust `GenServer` workers, run durable virtual actors with
`use DreamVM.Grain`, call statically linked `#[bif(typed)]` functions or
unchanged Rustler `0.37.4` NIF crates, and mount typed Rust LiveViews.

For packaging a Mix + Rust project into `build/<name>` with `dreamvm.toml`, see
[Application assembly](assembly.md) and the
[configuration reference](../reference/configuration.md).

## Call your first Rust function from a Mix project

You need `dreamvm` and [Rust](https://rustup.rs). Start from any Mix project;
no `dreamvm.toml` is required.

1. Create a Rust library under `native/`:

   ```console
   dreamvm mix new shop
   cd shop
   cargo new --lib native/fast-price
   ```

2. Add the DREAM SDK to `native/fast-price/Cargo.toml`:

   ```toml
   [dependencies]
   dreamvm = "=0.1.0-dev"
   ```

3. Replace `native/fast-price/src/lib.rs`. `module` is the name Elixir calls:

   ```rust,ignore
   use dreamvm::bif::bif;

   #[bif(module = "shop_native", typed)]
   fn total_cents(price: i64, quantity: i64) -> i64 {
       price * quantity
   }
   ```

4. Call it from `test/shop_test.exs` like any Erlang module:

   ```elixir
   defmodule ShopTest do
     use ExUnit.Case

     test "Rust totals the cart" do
       assert :shop_native.total_cents(250, 3) == 750
     end
   end
   ```

5. Run the tests:

   ```console
   $ dreamvm mix test
   dreamvm: building Rust crate `fast-price`
   ...
   Result: 1 passed
   ```

The first run compiles the SDK and takes a few minutes; later runs rebuild only
what changed. Any Mix task works the same way, as does plain `mix` after
[`dreamvm link`](../reference/dreamvm-cli.md#compatibility-command-names-dreamvm-link).

DREAM looks for Rust crates in the packages Mix uses for the current
`MIX_ENV`: your project, its umbrella applications, `path:` dependencies, and
fetched dependencies. It also writes a small companion `.beam` file for each
`#[bif]` module, so the Elixir compiler and `:code.which/1` know
`:shop_native`. These files live in `.dreamvm/`, which ignores itself in Git.

If something goes wrong:

| Message | What to do |
| --- | --- |
| ``Rust crate `x` failed to build`` | Fix the Rust error printed below it. |
| `crate-type = ["cdylib", "rlib"]` | Add `"rlib"` to `crate-type` in the crate's `Cargo.toml`, as the message shows. |
| ``defines the BEAM module `x`, and so does ...`` | An Elixir or Erlang module has the same name. Rename the Rust one, or set [`companion_modules = []`](../reference/configuration.md#rust) to let its Rust functions replace the Elixir ones of the same name and arity. |
| ``Rust crates `a` and `b` both define the BEAM module `x` `` | Give each crate its own `module` name. |
| `cannot prepare Rust crates; Mix cannot read ...` | Fix the error printed below it, usually one in `mix.exs`. Mix does not run until then. |
| `but this dreamvm was built from revision ...` | The crate takes the SDK from another Git revision. Depend on it by version, as in step 2. |

To ship the function in one executable, continue with
[Application assembly](assembly.md).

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
  and call `MyApp.Native` without defining it in Elixir, or keep an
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
