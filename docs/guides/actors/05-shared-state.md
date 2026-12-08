# Shared state

Let several workers look up a book's price while one catalog owner updates
it. You can also share the currency for all prices or count how many lookups
the workers have made. On the BEAM, ETS provides in-memory key-value tables,
`persistent_term` stores read-optimized global constants, and `counters`
provides atomic integer arrays.

## Let one process publish prices

ETS (Erlang Term Storage) gives processes on one node access to the same
in-memory table. Create a named, protected table in the process that owns the
catalog. Other processes can read it by name, while only the owner can change
a price. Use `persistent_term` for the currency that readers need on every
quote but the application sets only at startup.

Run either block in the owner process on your DREAM node. In Erlang, use the
standard library modules directly.

```erlang
ets:new(book_prices, [named_table, set, protected]).
true = ets:insert(book_prices, {<<"book">>, 250}).
ok = persistent_term:put(book_currency, <<"USD">>).

[{<<"book">>, 250}] = ets:lookup(book_prices, <<"book">>).
<<"USD">> = persistent_term:get(book_currency).
```

In IEx (Elixir's interactive shell), the same library modules take the same
terms, the values passed between BEAM functions.

```elixir
:ets.new(:book_prices, [:named_table, :set, :protected])
true = :ets.insert(:book_prices, {"book", 250})
:ok = :persistent_term.put(:book_currency, "USD")

[{"book", 250}] = :ets.lookup(:book_prices, "book")
"USD" = :persistent_term.get(:book_currency)
```

The first element of the stored tuple is the lookup key. A missing book
returns an empty list. If the owner exits, the table goes away unless you
gave it an heir, a fallback process that inherits the table. Looking up
a missing table raises an error. The currency belongs to the VM and
survives the writer's exit. Replacing large
persistent terms can make readers do garbage collection, so keep frequently
updated prices in ETS.

## Read the same entries from Rust

In a Rust binary, put these dependencies in `Cargo.toml`.

```toml
[dependencies]
dreamvm = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Put the program below in `src/main.rs`. Each `#[beam_module]` names an
Erlang module and each `#[import]` describes an exported function. An
`Atom` is a symbolic name, such as the table name `book_prices`.

Pass a handle to the node where the owner created the table. The generated
functions take a deadline and return a Rust error if the BEAM call fails.

A Rust host can create the catalog itself. `with_process` gives the owner a
pid for the duration of its body. Use `ctx.apply` to create and seed the
table under that pid, then call `book_price` while the owner is still alive.

```rust
use dreamvm::imports::{ImportError, beam_module};
use dreamvm::prelude::*;
use std::time::Duration;

#[beam_module("ets")]
mod ets {
    #[import]
    pub fn lookup(table: Atom, sku: String) -> Vec<(String, u64)>;
}

#[beam_module("persistent_term")]
mod persistent_term {
    #[import]
    pub fn get(key: Atom) -> String;
}

async fn book_price(node: &Node) -> Result<Option<(u64, String)>, ImportError> {
    let timeout = Duration::from_secs(2);
    let rows = ets::lookup(node, atom("book_prices"), "book".into(), timeout).await?;
    let Some((_, cents)) = rows.into_iter().next() else {
        return Ok(None);
    };
    let currency = persistent_term::get(node, atom("book_currency"), timeout).await?;
    Ok(Some((cents, currency)))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(VmConfig::new()).await?;
    let node = vm.node();
    node.with_process(async |ctx| -> Result<(), Box<dyn std::error::Error>> {
        let options = vec![atom("named_table"), atom("set"), atom("protected")];
        let name = atom("book_prices");
        let table = ctx.apply::<Atom>("ets", "new", (name, options)).await?;
        let row = ("book", 250_u64);
        assert!(ctx.apply::<bool>("ets", "insert", (table, row)).await?);
        let currency = (atom("book_currency"), "USD");
        ctx.apply::<Atom>("persistent_term", "put", currency).await?;
        assert_eq!(book_price(node).await?, Some((250, "USD".into())));
        Ok(())
    }).await??;
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

Run `cargo run`. The lookup reads the owner's protected table from a
short-lived helper process. When the `with_process` body returns, the owner
exits and the table goes with it.

## Pass a handle to Rust data

If the catalog lives in a Rust index, callers can pass an opaque
`Resource<T>` around the same VM. Cloning the handle keeps the same backing
value alive. BEAM code can hold it or pass it to a Rust function for a lookup.

```rust
use dreamvm::resources::{Resource, ResourceError, resource};

#[resource(name = "catalog_index")]
struct CatalogIndex {
    titles: Vec<String>,
}

fn title_count() -> Result<usize, ResourceError> {
    let index = Resource::new(CatalogIndex { titles: vec!["book".into()] });
    index.with_value(|catalog| catalog.titles.len())
}
```

`Resource::new` attempts to bind to the current process owner when one is
available. It returns the handle even if binding fails. That's enough for a
read-only index. If a service hands out a lease that must expire on owner
exit, give the resource an owner-down hook and bind it explicitly.

```rust
# use dreamvm::prelude::ServiceContext;
# use dreamvm::resources::{Resource, resource};
use dreamvm::resources::ResourceOwnerError;
use std::sync::atomic::{AtomicBool, Ordering};

#[resource(name = "catalog_lease", on_owner_down = Self::expire)]
struct CatalogLease {
    expired: AtomicBool,
}

impl CatalogLease {
    fn expire(&self) {
        self.expired.store(true, Ordering::Relaxed);
    }
}

fn issue_lease(ctx: &ServiceContext<'_>) -> Result<Resource<CatalogLease>, ResourceOwnerError> {
    let lease = CatalogLease { expired: AtomicBool::new(false) };
    Resource::new_owned(lease, ctx.resource_owner())
}
```

The service can give out a lease only after binding succeeds. Its exit runs
the hook even if a reader still holds a handle. The reader can check the
`expired` flag while the lease value is still alive.

## Count across independent workers

For a metric entirely inside Rust, clone one `Arc<AtomicU64>` into each
worker. `Arc` gives the workers shared ownership, and each increment is a
single atomic operation. Relaxed ordering is enough when the number doesn't
publish other data.

```rust
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

let hits = Arc::new(AtomicU64::new(0));
let worker_hits = Arc::clone(&hits);
worker_hits.fetch_add(1, Ordering::Relaxed);
assert_eq!(hits.load(Ordering::Relaxed), 1);
```

For Erlang or Elixir callers, pass around a `counters` reference. Create it
once and give each worker the same reference. Index 1 is the first counter.

```erlang
Hits = counters:new(1, [atomics]).
ok = counters:add(Hits, 1, 1).
1 = counters:get(Hits, 1).
```

```elixir
hits = :counters.new(1, [:atomics])
:ok = :counters.add(hits, 1, 1)
1 = :counters.get(hits, 1)
```

A replacement worker can keep counting if another process retained the
reference. If updating the count must also reserve stock, put both decisions
in [one actor turn](01-why-processes-and-first-actor.md). For a count that
must survive a VM restart, follow the [durable grains guide](../grains/README.md).
