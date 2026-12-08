# Call Rust and supervise it from Elixir

Give a Mix checkout app a Rust function for pricing and a supervised Rust
process for stock reservations. You'll call the first by module name and send
requests to the second with the same `GenServer.call/2` you'd use for an
Elixir worker.

## Call a Rust function from Mix

With DREAM, Elixir, OTP, and Rust installed, create a Mix project and a Rust
library inside it. If you already have a Mix app, run just the last command
from its root.

```sh
dreamvm mix new shop
cd shop
cargo new --lib native/pricing
```

Add `dreamvm = "0.1"` under `[dependencies]` in `native/pricing/Cargo.toml`.
Replace `native/pricing/src/lib.rs` with this function. The `#[bif]` attribute
exports a built-in function whose Rust signature tells DREAM how to decode its
arguments and encode its answer.

```rust
use dreamvm::bif::bif;

#[bif(elixir = "MyApp.Native")]
pub fn total_cents(unit_cents: u32, quantity: u32) -> u64 {
    u64::from(unit_cents) * u64::from(quantity)
}
```

Run the call as a Mix task from the project root.

```console
$ dreamvm mix run -e 'IO.inspect(MyApp.Native.total_cents(250, 3))'
750
```

DREAM found the Rust crate under `native/` and supplied the companion BEAM
module before Mix evaluated the call. That same module's name in Erlang includes
the `Elixir.` prefix, so an Erlang caller in the app can evaluate
`'Elixir.MyApp.Native':total_cents(250, 3).` A negative quantity fails to
decode as `u32` and raises `ArgumentError` in Elixir (`badarg` in Erlang).

For a function with a domain error, the
[webhook example](../../../examples/07-rust-bifs-and-rustler-nifs/README.md)
returns a Rust `Result`. Its Elixir test matches `{:error, :bad_signature}`
when it changes the signed body.

## Put a Rust cache under the application supervisor

A checkout needs to remember how many mugs the last customer reserved.
In the [fulfillment example](../../../examples/06-rust-and-elixir-services/README.md),
Rust registers an inventory factory with
`dreamvm::register_service!("inventory_cache", start)`. The factory decodes
the initial stock and warehouse key and builds a fresh cache at each start.
Add the child specification where your Elixir application starts its supervisor.

```elixir
init = {[{"mug", 5}, {"poster", 2}], "demo-key"}

children = [
  %{
    id: :inventory_cache,
    start: {DreamVM.Native, :spawn_link, [:inventory_cache, init, :inventory_cache]}
  }
]

Supervisor.start_link(children, strategy: :one_for_one)
```

The supervisor calls `DreamVM.Native.spawn_link/3` with the factory name,
initial value, and local process name. It gets `{:ok, pid}` on success,
where the PID identifies this particular cache process. When the local name
matches the factory, you can shorten the start arguments to
`[:inventory_cache, init]` and the supervisor calls `spawn_link/2`.

When DREAM runs Elixir, it makes the `DreamVM` modules available in Elixir's
existing code directory. They load on first use, including with an on-disk
Elixir installation.

Once the cache is running, reserve two of the five mugs with either call below.

```elixir
{:reserved, 3} = GenServer.call(:inventory_cache, {:reserve, "mug", 2})
```

```erlang
{reserved, 3} = gen_server:call(inventory_cache, {reserve, <<"mug">>, 2}).
```

The reply carries the remaining stock. Another checkout can send to the
same registered name, even after a supervisor restart gives the cache a new
PID and resets its stock to the factory's starting quantities.

From a clone of the DREAM repository, run the order walkthrough and restart
tests.

```sh
cd examples/06-rust-and-elixir-services
dreamvm run
dreamvm test
```

## Give each account its own durable state

When you need a balance to survive a worker exit, give each account a grain
address such as `{:ledger_grain, "acct-alice"}`. Implement the worker in
Elixir with `use DreamVM.Grain`. Its `activate/2` handles a fresh account or
restores a snapshot, and its `handle_call/3` returns the deposit reply and
updated balance. Follow [Elixir and Erlang grains](../grains/05-elixir-and-erlang-grains.md)
to register the ledger with a storage directory, deposit twice with the
same request ID, and read the balance after the worker wakes up.

## Mount a Rust view in Phoenix

Add `dreamvm-liveview = "0.1"` under `[dependencies]` in your Phoenix
project's linked Rust crate. Implement its `LiveView` trait, a set of
callbacks like an Elixir behaviour. Give the view a name with
`const NAME: &'static str = "dashboard";`. The string literal is a
compile-time constant valid for the life of the program. Register the type
with `register_live_view!` (the `!` marks a Rust macro call).

The crate bundles the Elixir bridge that provides `DreamVM.LiveView`. In
your Phoenix view module, use the same name to route events to Rust.

```elixir
defmodule MyAppWeb.DashboardLive do
  use DreamVM.LiveView, view: "dashboard"
end
```

Inside a browser scope that already aliases `MyAppWeb`, add
`live "/dashboard", DashboardLive, :index`. Phoenix owns the socket and
sends the browser diffs when Rust updates the assigns. To run a complete
view and click through an update, use the dashboard example in the
[Rust LiveView project](https://github.com/erly-dreamer/dreamvm-liveview/tree/main/examples/phoenix-rust-liveview).
