# Shared state

Processes share no memory. That is what makes a crash survivable, and it is
also the first thing that feels missing when you need a cache, a routing table,
or configuration that dozens of processes read.

The BEAM's answers are ETS, `persistent_term`, and owner processes. This page
covers what each is for and what is actually reachable from Rust today, which
is less than you might expect.

## The honest starting point

**The Rust SDK has no ETS binding.** There is no `dreamvm::ets`, and ETS
does not appear in the SDK surface inventory. A Rust-only build
(`default-features = false, features = ["actors"]`, or adding `"cluster"` for
distributed actors) omits ETS from the binary entirely, along with the rest of
the BEAM engine (which requires `beam-core` or the default `full` profile).

So the option you reach for depends on which build you are in:

| Approach | Native-only build | Full BEAM build |
| --- | --- | --- |
| Owner process | Yes | Yes |
| ETS | No | Through typed imports |
| `persistent_term` | No | Through typed imports |
| Shared Rust memory | Yes, with caveats | Yes, with caveats |

## Start with an owner process

The default answer, and the one that works everywhere: give the state to a
process and let everyone else ask it.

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
    ServiceSpec::typed(|| RouteTable::load())
        .registered(atom("route_table")),
)?;
# Ok(())
# }
```

Readers call it by name, so a supervisor restart is invisible to them. The
state has exactly one owner, which means no locking, no torn reads, and a
single place where a corrupt value can be repaired by restarting.

The cost is that every read is a message round-trip, and the owner is a
serialization point. That is fine for a table read a few thousand times a
second and wrong for one read on every request in a hot path.

Reach for something else when the owner becomes the bottleneck, and measure
before believing it has.

## ETS, when you have the BEAM engine

ETS is the BEAM's in-memory table store: tables live outside any process heap,
one process owns each table, and others read it directly without a message.
Terms are copied in and out, so readers still cannot mutate what the writer
sees.

From Rust, reach it the same way you reach any BEAM function: a typed import:

```rust
# use dreamvm::prelude::*;
# use dreamvm::codec::Bytes;
# use dreamvm::imports::beam_module;
# #[derive(Decode)]
# #[term(tuple)]
# pub struct Row { key: Bytes, hits: u64 }
#[beam_module("ets")]
mod ets {
    #[import]
    pub fn lookup(table: Atom, key: Bytes) -> Vec<Row>;
}
# fn main() {}
```

This is a normal BEAM call with a normal deadline, so it is cheaper than a
round-trip to a busy owner process but not free. Table ownership, access rules,
and concurrency options are OTP's, unchanged: DREAM implements ETS to match
the pinned release, including its term-copying rules.

The owner can hand a table to another live local process with
`ets:give_away(Table, Recipient, Gift)`. The recipient becomes its owner and
receives `{'ETS-TRANSFER', Table, PreviousOwner, Gift}`. The table keeps its
contents and heir settings; the gift can be any BEAM value.

`ets:next_lookup(Table, Key)` and `ets:prev_lookup(Table, Key)` return
`{NeighborKey, Objects}`, or `'$end_of_table'` when no neighbor remains.
The key and its objects come from one table version. Ordered sets navigate
strictly above or below the anchor, even when that anchor is absent. Hash
tables require an existing or fixed deleted anchor and use the same traversal
order for both calls.

`ets:slot(Table, Slot)` returns the objects in a backend slot, or
`'$end_of_table'` at its terminal coordinate. Start at zero and increment until
that marker; slot numbers are private to the backend. Ordered tables use zero-based key ranks. Use
`safe_fixtable/2` when deleting during a hash slot walk. Each call reads one
table version, so its returned list cannot mix concurrent publications.

A caveat worth planning around: a table dies with its owning process. If BEAM
code owns the table, a Rust reader must handle the table disappearing during a
restart.

BEAM code can read bounded pages with
`ets:select(Table, MatchSpec, Limit)`, then call `ets:select(Continuation)`
until it returns `'$end_of_table'`. `match/3`, `match_object/3`, and
`select_reverse/3` use the same continuation protocol. A continuation reads
the current table on each call; it does not freeze the table. The table must
remain accessible to the calling process. A hash-table page can retain surplus
matches from a bucket in its continuation; the next call consumes them.

Keep a hash table fixed when deleting keys during `first/1` and `next/2`
navigation:

```erlang
ets:safe_fixtable(Table, true),
try walk_keys(Table, ets:first(Table))
after ets:safe_fixtable(Table, false)
end.
```

Fixation keeps deleted keys usable as `next/2` origins without exposing deleted
rows. Each process has a nested fixation count; balance every successful fix
with an unfix. Process exit releases that process's remaining fixes.
`ets:info(Table, safe_fixed)` reports the current fixation state and holders.
Fixation does not freeze the table's contents.

## `persistent_term` for read-mostly data

For configuration and lookup tables that are read constantly and written
rarely, `persistent_term` keeps one immutable value source. Eligible point
lookups retain that value, and `get/0` copies its list, pair and key containers
while retaining the same stored values. Replacing or erasing a value can ask
processes that still retain it to collect; reads keep their original values
through that release.

DREAM borrows a binding only when its complete key and value graph consists
of nonempty tuples, lists, maps, numbers, ordinary references, PIDs, Ports,
binaries and immediates. A native record, empty tuple, fun, resource or magic
reference anywhere in the binding selects owning copies for the whole graph.

Use the same typed-import route as the BEAM operations above. This store fits
configuration installed at startup; frequent writes usually belong in ETS or
an owner process.

## Sharing Rust memory directly

Two native processes can capture the same `Arc<Mutex<_>>`. Nothing stops you,
and sometimes it is genuinely the right call (for example, a large read-only
index that would be wasteful to copy, or a counter that several processes bump).

Be clear about what it costs. Shared mutable state is exactly the thing process
isolation was buying you: a panic while the lock is held poisons it, and a
restarted process rejoins holding state its supervisor did not reset. The
recovery guarantees stop applying to precisely the data you shared.

If you do it, prefer types that cannot be left inconsistent by a panic, such as
`Arc<AtomicU64>` or an `Arc<ArcSwap<_>>` style replace-whole-value pattern,
over a `Mutex` around a structure with invariants across fields.

## Choosing

- Start with an **owner process**. It is correct everywhere and the failure
  behaviour is the one the rest of the system assumes.
- Move to **ETS** when reads dominate and the owner is measurably the
  bottleneck, and you have the BEAM engine.
- Use **`persistent_term`** for data that is read constantly and written at
  startup.
- Use **shared Rust memory** when the copy is genuinely too expensive, and
  choose a representation a panic cannot corrupt.

## What to read next

- [The process model](../concepts/process-model.md): why isolation is worth
  the round-trip.
- [Typed imports](imports.md): how the ETS and `persistent_term` calls above
  are declared.
- [Performance and scheduling](performance.md): measuring before you decide
  the owner is too slow.
