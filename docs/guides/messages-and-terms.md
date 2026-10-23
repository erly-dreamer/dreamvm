# Messages and terms

Rust and BEAM code exchange BEAM terms — atoms, integers, binaries, lists,
tuples, and maps. A Rust type that crosses a process boundary needs a mapping
onto one of those shapes, and DREAM's codec derives generate it. This guide
covers the mapping, the choices it leaves you, and what to do when the shape is
not known ahead of time.

## `Encode` and `Decode`

```rust
use dreamvm_native::prelude::*;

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

When the protocol is a fixed-shape record — the sort of thing Erlang code
pattern-matches on positionally — use `#[term(tuple)]`:

```rust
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

Tuple structs default to tagged tuples already; `#[term(map)]` forces the map
representation when you want it.

The tradeoff is the usual one between the two shapes on the BEAM: tuples are
compact and match positionally but break when the shape changes, and maps
survive schema growth at the cost of being looser. Choose per message, not per
project.

## Common types

| Rust | BEAM |
| --- | --- |
| `u64`, `i64`, `u32`, … | integer |
| `String` | UTF-8 binary |
| `Vec<T>` | proper list |
| `Bytes` | binary |
| `Vec<u8>` | list of byte integers |
| `Option<T>` | the value, or the atom `nil` |
| `bool` | `true` / `false` |

`Bytes` matters more than it looks. `Vec<u8>` is a `Vec<T>` and encodes as a
list of integers — correct, but far larger and slower than the binary you
probably meant. Use `Bytes` for binary data and `Vec<u8>` for the list form.
A derived field can mark an intentional byte list with `#[term(byte_list)]`.

`Option<T>` is asymmetric inside a derived map: `None` omits the key entirely
rather than writing `nil`. Decoding accepts both.
For a bare `Option<T>`, only the atom `nil` means `None`; an empty list is
still a value, so `Some(Vec::new())` round-trips as `[]`.

## Atoms

Field names become atom keys automatically. For an atom in your own code, use
`atom("...")` from the prelude:

```rust
let ok_reply = (atom("ok"), 42_u64);
```

`atom` accepts only static strings, which is a deliberate limit. Atoms are
never garbage collected on the BEAM, so a program that interns them from
untrusted input can exhaust the atom table — the classic BEAM
denial-of-service. Restricting the convenient constructor to string literals
makes that mistake hard to reach by accident.

When a name really is chosen at runtime, `node.intern_atom("...")` does the job
and returns a `Result`, so the atom-limit failure is something you handle
rather than something that panics.

## Enums as message protocols

Enums are the natural fit for "one of several messages", and they land on the
Erlang shapes that BEAM code already expects:

```rust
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
#[derive(Clone, Debug, Encode, Decode)]
struct Update {
    id: String,
    command: Command,
    timestamp: Option<u64>,
}
```

## When the shape is unknown

Sometimes you are forwarding a payload, or accepting something whose structure
is the sender's business. Two dynamic types cover that:

- **`TermRef<'a>`** — a borrowed, read-only view. Inspect a term without
  copying it.
- **`OwnedTerm`** — a detached term that owns its data. Use it when the term
  must be stored in a struct, survive a suspension point, or be forwarded.

```rust
#[derive(Clone, Debug, Encode, Decode)]
struct Wrapper {
    event_id: u64,
    payload: OwnedTerm, // forwarded without parsing
}
```

`OwnedTerm` works as a nested `Decode` field, so a typed envelope can retain an
open payload beside ordinary values and registered resources. The decoder
skips the payload's descendants and keeps its exact immutable source; it does
not turn a native resource into portable ETF data.

The borrow/own split is the same distinction Rust makes everywhere, applied to
term memory: `TermRef` is tied to the scope that produced it, and `OwnedTerm`
is what you need the moment the term outlives that scope.

A retained compound child shares the source backing. Keeping a small compound
payload can keep a large sibling binary or resource alive until that payload
is dropped. Inline integers and atoms are portable and do not retain sibling
backing. DREAM does not copy every opaque field to shorten that lifetime.

## Typed requests and replies

`Request` plus `#[reply(T)]` links a request type to the type it replies with,
so a call site knows its own return type:

```rust
#[derive(Clone, Debug, Encode, Decode, Request)]
#[reply(u64)]
enum CounterCall {
    Increment(u64),
    Get,
}
```

```rust
// The compiler knows this is a u64.
let value = svc.call_blocking(CounterCall::Increment(5), Duration::from_secs(2))?;
```

The pairing is checked once, at the type definition, instead of at every call
site — which is the difference between a protocol change breaking the build and
a protocol change breaking at runtime.

## What to read next

- [Where the two type systems meet](../concepts/type-systems.md) — why a codec
  exists and where static typing stops.
- [Messaging](messaging.md) — sending these types between processes.
- [Typed imports](imports.md) — the same codec applied to BEAM function calls.
- [Native functions](native-functions.md) — arguments and returns for `#[bif]`.
