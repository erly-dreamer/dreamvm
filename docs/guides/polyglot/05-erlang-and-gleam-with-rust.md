# Use Rust from Erlang or Gleam

Call a Rust function from a rebar3 application, or put a Rust search index
under your Gleam supervisor. Both projects run on the BEAM, so each caller
can use its own language's types as long as the values reach Rust in the
shape it expects.

## Erlang and rebar3 with Rust

You'll need DREAM, Erlang/OTP, rebar3, and Rust on the build machine. Start
a new application with a library for its native functions.

```sh
rebar3 new app catalog
cd catalog
cargo new --lib native/catalog_native
```

Add `dreamvm = "0.1"` to `[dependencies]` in
`native/catalog_native/Cargo.toml`. In its `src/lib.rs`, export a function
that returns the length of a product code in bytes.

```rust
use dreamvm::bif::bif;

#[bif(module = "catalog_native")]
pub fn sku_bytes(sku: &str) -> usize {
    sku.len()
}
```

Save the Erlang caller as `src/catalog.erl`. Here `/0` means that
`run` takes no arguments, and the spec describes the value it returns.

```erlang
-module(catalog).
-export([run/0]).
-spec run() -> ok.
run() ->
    Bytes = catalog_native:sku_bytes(<<"mug">>),
    io:format("~B bytes~n", [Bytes]).
```

Erlang's `<<"mug">>` and Elixir's `"mug"` both pass a UTF-8 binary.
The equivalent Elixir call is `:catalog_native.sku_bytes("mug")` and
returns `3`. In Erlang, `"mug"` alone is a charlist (a list of integers).
Passing it to `sku_bytes/1` raises `badarg` when DREAM decodes the Rust
`&str`.

Save `dreamvm.toml` beside `rebar.config`. The companion module gives the
Rust exports a compiled BEAM module of their own.

```toml
[project]
name = "catalog"
runtime = "otp"
beam = { kind = "rebar3" }
entry = "catalog:run/0"

[rust]
manifest = "native/catalog_native/Cargo.toml"
companion_modules = ["catalog_native"]
```

```sh
dreamvm run
dreamvm check --specs
```

The first command calls `catalog:run/0` on DREAM and prints `3 bytes`.
The count came from Rust, while Erlang formatted the result. The second
command reads declarations in the compiled modules, including `-spec`,
exported types, and required behaviour callbacks. Exercise the function with
both a binary and a charlist to test its actual decoding.

**Supervise stateful Rust.** A factory registered in Rust can also be the
start function in an OTP child specification. For instance, once the
[fulfillment service](../../../examples/06-rust-and-elixir-services/src/stock_service.rs)
is linked, return the cache child from the Erlang supervisor's `init/1` callback.

```erlang
Init = {[{<<"mug">>, 5}], <<"demo-key">>},
Child = #{id => stock,
          start => {dreamvm_native, spawn_link, [inventory_cache, Init, stock]}},
{ok, {#{strategy => one_for_one}, [Child]}}.
```

`dreamvm_native:spawn_link/3` decodes `Init`, starts the child linked to
the supervisor, and registers it as `stock`. With `spawn_link/2`, the type
atom (`inventory_cache` here) doubles as the registered name. Both forms
return `{ok, Pid}` on success. Use `gen_server:call(stock, {price, <<"mug">>})`
from Erlang or `GenServer.call(:stock, {:price, "mug"})` from Elixir.

To keep per-key state across worker lifetimes, build the ledger in
[Elixir and Erlang grains](../grains/05-elixir-and-erlang-grains.md).
To replay message delivery across nodes, run a seeded scenario in
[deterministic simulation](../testing-and-sim/02-deterministic-simulation.md).

## Gleam with Rust

You'll need DREAM, Gleam targeting Erlang, Erlang/OTP, Rust, and the
[document search example](../../../examples/09-gleam-and-rust-workers/README.md)
from the DREAM checkout. Start in the checkout root and run the search app.

```sh
cd examples/09-gleam-and-rust-workers
dreamvm run
dreamvm test
```

Gleam indexes three runbooks, then asks the Rust worker which ones match
`"quorum lease timeout"`. The worker answers with scored documents and
reports its final counts when its supervisor shuts it down.

**Match the constructor.** A Gleam query carries the search text and
the maximum number of results.

```gleam
pub type RankQuery {
  RankQuery(text: String, limit: Int)
}
```

`RankQuery("lease", 3)` arrives as `{rank_query, <<"lease">>, 3}` in Erlang
or `{:rank_query, "lease", 3}` in Elixir. Give Rust the same tag and field
order with `#[term(tuple)]`. Named fields otherwise use the SDK's map encoding.

```rust
use dreamvm::prelude::*;

#[derive(Decode, Encode)]
#[term(tuple)]
pub struct RankQuery {
    pub text: String,
    pub limit: u32,
}
```

The scorer reads a bounded unsigned integer while Gleam's `Int` admits
negative values. The public `search` function checks that the limit is
between 1 and 100 before sending `Search(RankQuery(text, limit))`, so an
invalid limit returns `Error(InvalidLimit(limit))` without disturbing the
index.

**Start the worker from Gleam.** The example uses an Erlang supervisor in
`src/doc_search_ffi.erl`. Its child calls `dreamvm_native:spawn_link/3`
with the registered Rust factory `bm25_scorer`, the startup tuple, and the
process name `rust_bm25_scorer`. If your application already uses
`gleam_otp`, you can put that child directly under a Gleam supervisor.
In that project add the packages with `gleam add gleam_otp gleam_erlang`.

```gleam
import gleam/dynamic.{type Dynamic}
import gleam/erlang/atom.{type Atom}
import gleam/erlang/process.{type Pid}
import gleam/otp/actor
import gleam/otp/static_supervisor
import gleam/otp/supervision
import gleam/string

@external(erlang, "dreamvm_native", "spawn_link")
fn spawn_link(kind: Atom, options: #(Atom, Atom), name: Atom) -> Result(Pid, Dynamic)

fn start_scorer() -> actor.StartResult(Nil) {
  let options = #(atom.create("scorer_options"), atom.create("doc_search_events"))
  case spawn_link(atom.create("bm25_scorer"), options, atom.create("rust_bm25_scorer")) {
    Ok(pid) -> Ok(actor.Started(pid: pid, data: Nil))
    Error(reason) -> Error(actor.InitFailed(string.inspect(reason)))
  }
}

pub fn start_supervisor() {
  static_supervisor.new(static_supervisor.OneForOne)
  |> static_supervisor.add(supervision.worker(start_scorer))
  |> static_supervisor.start
}
```

Run one of the two supervisors so the name is free when it starts the child.
The Gleam adapter hands the supervisor the PID that Rust just started. A
restart invokes the factory again, and callers can reach the new index through
the same registered name.
