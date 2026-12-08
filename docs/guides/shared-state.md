# Shared state

Actors in DREAM share no mutable memory by default, which is why one crashed
process can restart without corrupting its peers. When dozens of actors need to
read a shared routing table, catalog index, or configuration snapshot, DREAM
offers five patterns depending on your Cargo profile and read/write workload.

## Choosing by compilation profile

| Approach | Pure-Rust `actors` profile | `full` (or `beam-core` + `ets`) profile | Best fit |
| --- | --- | --- | --- |
| **Owner actor (`TypedGenServer`)** | Yes | Yes | Moderate read/write rates where single-writer serialization and clean crash recovery matter most |
| **Durable virtual actors (`GrainSpec`)** | Yes (with `grains`) | Yes | Partitioned per-key state (one actor per account, cart, or tenant) |
| **Shared `Resource<T>` handle** | Yes | Yes | Reference-counted read-only indexes or atomic Rust structures passed in messages |
| **ETS (`#[beam_module("ets")]`)** | Not included | Yes | High-throughput concurrent BEAM and Rust table lookups outside actor heaps |
| **`persistent_term`** | Not included | Yes | Read-constantly, updated-rarely configuration installed at startup |

## Start with an owner actor

Giving state to a named `TypedGenServer` works in every profile and preserves
full supervision semantics:

```rust
# use dreamvm::prelude::*;
# struct RouteTable;
# impl RouteTable { fn load() -> Self { RouteTable } }
# impl TypedGenServer for RouteTable {
#     type Calls = NoMessage;
#     type Cast = NoMessage;
#     type Info = NoMessage;
# }
# use dreamvm::process::SpawnError;
# fn start(node: &Node) -> Result<(), SpawnError> {
node.spawn_service_blocking(
    ServiceSpec::typed(RouteTable::load).registered(atom("route_table")),
)?;
# Ok(())
# }
```

Readers query `atom("route_table")`, so supervisor restarts remain transparent.
Because every read is a message turn on one actor, measure throughput before
moving to shared tables; if state partitions naturally by entity ID (such as per
customer or per workspace), shard across [durable virtual actors](durable-grains.md)
so different keys run concurrently.

## Share Rust data behind `Resource<T>`

When constructing a large immutable lookup index in Rust that both Rust actors
and BEAM processes need to query without copying bytes across mailboxes, wrap an
immutable or lock-free type in `#[resource(name = "...")]` and `Resource::new`:

```rust
use dreamvm::resources::{Resource, resource};
use std::sync::atomic::{AtomicU64, Ordering};

#[resource(name = "hit_counter")]
struct HitCounter(AtomicU64);

let counter = Resource::new(HitCounter(AtomicU64::new(0)));
counter.with_value(|c| c.0.fetch_add(1, Ordering::Relaxed)).unwrap();
```

`Resource::new` creates a reference-counted resource and attempts to bind it to
the current process owner when one is available. It still returns the resource
if binding fails. Use `Resource::new_owned(value, cx.resource_owner())?` when
the resource must belong to a specific process. The call propagates binding
errors, and a successfully bound resource's `on_owner_down` hook runs when
the owner exits.

See [`06-rust-and-elixir-services`](../../examples/06-rust-and-elixir-services/)
for passing a `Resource<CatalogIndex>` across Rust and Elixir.

## ETS and `persistent_term` via typed imports

In `full` builds, ETS stores concurrent in-memory tables outside individual
process heaps, while `persistent_term` stores read-mostly configuration values.
Because a `#[term(tuple)]` Rust struct such as `CachedRoute` encodes as the
3-tuple `{cached_route, Key, Upstream}` (with the tag atom in slot 1), create
the named ETS table with `{:keypos, 2}` in Elixir (`{keypos, 2}` in Erlang) so
`ets:lookup/2` indexes on `key` rather than the tag atom:

```elixir
:ets.new(:route_cache, [:named_table, :set, :public, {:keypos, 2}, {:read_concurrency, true}])
:ets.insert(:route_cache, {:cached_route, "/api/v1", "http://127.0.0.1:8080"})
```

Rust code then queries the table through a `#[beam_module]` typed import:

```rust
# use dreamvm::prelude::*;
# use dreamvm::codec::Bytes;
# use dreamvm::imports::beam_module;
#[derive(Decode)]
#[term(tuple)]
pub struct CachedRoute {
    key: Bytes,
    upstream: String,
}

#[beam_module("ets")]
mod ets {
    #[import]
    pub fn lookup(table: Atom, key: Bytes) -> Vec<CachedRoute>;
}
# fn main() {}
```

An ETS table terminates with its owning process unless an heir process is
configured, so Rust callers should handle missing-table errors across owner
restarts. Use `persistent_term` only for values written at startup or changed
infrequently, as replacing or deleting entries triggers garbage-collection scans
across retaining processes.

For exact ETS table semantics, `safe_fixtable` cursor rules, and
`persistent_term` sharing details, see the
[BEAM compatibility matrix](../reference/beam-compat-matrix.md) and
[OTP implementation differences](../reference/otp-implementation-differences.md).

## Sharing `Arc` state directly between Rust actors

Two Rust actors in the same OS process can capture a shared `Arc<T>`. Keep in
mind that shared mutable locks step outside actor isolation: if one actor panics
while holding a `std::sync::Mutex`, the lock becomes poisoned, and a supervisor
restarting the crashed actor will not reset shared `Arc` state. Prefer immutable
data, `AtomicU64`, or copy-on-write whole-value swaps over multi-field mutexes.

## What to read next

- [The process model](../concepts/process-model.md): how isolated heaps prevent
  cascading state corruption.
- [Call BEAM code from Rust](calling-beam-from-rust.md): declaring
  `#[beam_module]` wrappers for `ets` and `persistent_term`.
- [Performance and scheduling](performance.md): measuring mailbox versus table
  costs on release builds.
