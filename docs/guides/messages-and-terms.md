# Messages and terms

Rust and BEAM code exchange BEAM terms: atoms, integers, binaries, lists,
tuples, and maps. A Rust type that crosses a process boundary needs a mapping
onto one of those shapes, and DREAM's codec derives generate it. This guide
covers the mapping, the choices it leaves you, and what to do when the shape is
not known ahead of time.

## `Encode` and `Decode`

```rust
use dreamvm::prelude::*;

#[derive(Clone, Debug, Encode, Decode)]
struct User {
    id: u64,
    display_name: String,
}
```

- Derive `Encode` when Rust sends the type.
- Derive `Decode` when Rust receives it.
- Derive both for a type that travels in both directions, which is most of
  them.

A named struct encodes as a map with atom keys by default, so `User` appears in
Elixir as `%{id: 1, display_name: "ada"}` and in Erlang as `#{id => 1,
display_name => <<"ada">>}`.

## Maps or tuples

The default map representation is the forgiving one: extra keys are ignored on
decode, and optional fields that are missing decode as `None`. That tolerance
is what you want for configuration and for protocols that will grow.

When the protocol is a fixed-shape record, the sort of thing Erlang code
pattern-matches on positionally, use `#[term(tuple)]`:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode)]
#[term(tuple)]
struct Point {
    x: i64,
    y: i64,
}
```

`Point` encodes as `{point, X, Y}`. The tag is the snake-cased Rust type name,
so the Rust type and the Erlang pattern stay in step without a second
declaration.

Tuple structs always encode as tagged tuples: `struct Pair(i64, i64)` is
`{pair, 1, 2}`. `#[term(tag = "...")]` and `#[term(rename = "...")]` choose a
different tag or map key when the Erlang name differs from the Rust one.

The tradeoff is the usual one between the two shapes on the BEAM: tuples are
compact and match positionally but break when the shape changes, and maps
survive schema growth at the cost of being looser. Choose per message, not per
project.

## Common types

| Rust | BEAM |
| --- | --- |
| `u64`, `i64`, `u32`, ... | integer |
| `String` | UTF-8 binary |
| `Vec<T>` | proper list |
| `Bytes` | binary |
| `Vec<u8>` | list of byte integers |
| `Option<T>` | the value, or the atom `nil` |
| `bool` | `true` / `false` |

`Bytes` matters more than it looks. `Vec<u8>` is a `Vec<T>` and encodes as a
list of integers: correct, but far larger and slower than the binary you
probably meant. Use `Bytes` for binary data and `Vec<u8>` for the list form.
A derived field can mark an intentional byte list with `#[term(byte_list)]`.

`Option<T>` is asymmetric inside a derived map: `#[derive(Encode)]` always
omits `None` keys rather than writing `nil` (idiomatic for optional Erlang
maps). Decoding accepts both an absent key and `nil`. Note for Elixir callers:
dot syntax (`map.field`) raises `KeyError` when the key is omitted, so Elixir
consumers should use `Map.get(map, :field)` or `map[:field]`; emitting an
explicit `:nil` value for a missing field requires a custom `Encode`
implementation or an explicit enum/atom field.
For a bare `Option<T>`, only the atom `nil` means `None`; an empty list is
still a value, so `Some(Vec::new())` round-trips as `[]`.

## Atoms

Field names become atom keys automatically. For an atom in your own code, use
`atom("...")` from the prelude:

```rust
# use dreamvm::prelude::*;
let ok_reply = (atom("ok"), 42_u64);
# let _ = ok_reply;
```

`atom` accepts only static strings, which is a deliberate limit. Atoms are
never garbage collected on the BEAM, so a program that interns them from
untrusted input can exhaust the atom table (the classic BEAM denial-of-service).
Restricting the convenient constructor to string literals
makes that mistake hard to reach by accident.

When a name really is chosen at runtime, `node.intern_atom("...")` does the job
and returns a `Result`, so the atom-limit failure is something you handle
rather than something that panics.

## Enums as message protocols

Enums are the natural fit for "one of several messages", and they land on the
Erlang shapes that BEAM code already expects:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode)]
enum Command {
    Stop,                                     // the atom `stop`
    Add(i64),                                 // `{add, 4}`
    Configure { retries: u32 },               // `{configure, #{retries => 3}}`
    #[term(tuple)]
    Move { x: i64, y: i64 },                  // `{move, X, Y}`
    #[term(rename = "status")]
    GetStatus,                                // the atom `status`
}
```

A unit variant becomes a bare atom, and a variant with data becomes a tagged
tuple. That is exactly the convention hand-written Erlang uses, so the Erlang
side pattern-matches on these without a translation layer.

## Nesting

Structs and enums nest freely, as long as every field type also implements the
traits:

```rust
# use dreamvm::prelude::*;
# #[derive(Clone, Debug, Encode, Decode)]
# enum Command { Stop }
#[derive(Clone, Debug, Encode, Decode)]
struct Update {
    id: String,
    command: Command,
    timestamp: Option<u64>,
}
```

## When the shape is unknown

Sometimes you are forwarding a payload, or accepting something whose structure
is the sender's business. `OwnedTerm` holds any term as a detached value that
owns its data, so it can be stored in a struct, cross threads, survive a
suspension point, or be forwarded unchanged:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode)]
struct Wrapper {
    event_id: u64,
    payload: OwnedTerm, // forwarded without parsing
}
```

`OwnedTerm` works as a nested `Decode` field, so a typed envelope can keep an
open payload beside ordinary values. Decoding copies that subterm out of the
message, so the payload does not keep the rest of the message alive. Inspect
it later with `as_atom`, `as_i64`, or `decode::<T>()` once you know its shape.

For data that only needs to be read during one decode, a `&str` or `&[u8]`
field borrows the binary payload instead of copying it.

## Typed requests and replies

`Request` plus `#[reply(T)]` links a request type to the type it replies with,
so a call site knows its own return type:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode, Request)]
#[reply(u64)]
enum CounterCall {
    Increment(u64),
    Get,
}
```

```rust
# use std::time::Duration;
# use dreamvm::prelude::*;
# #[derive(Clone, Debug, Encode, Decode, Request)]
# #[reply(u64)]
# enum CounterCall { Increment(u64), Get }
# fn demo(svc: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
// The compiler knows this is a u64.
let value = svc.call_blocking(CounterCall::Increment(5), Duration::from_secs(2))?;
# let _: u64 = value;
# Ok(())
# }
```

The pairing is checked once, at the type definition, instead of at every call
site, which is the difference between a protocol change breaking the build and
a protocol change breaking at runtime.

## What to read next

- [Where the two type systems meet](../concepts/type-systems.md): why a codec
  exists and where static typing stops.
- [Messaging](messaging.md): sending these types between processes.
- [Typed imports](imports.md): the same codec applied to BEAM function calls.
- [Native functions](native-functions.md): arguments and returns for `#[bif]`.
