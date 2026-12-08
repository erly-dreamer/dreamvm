# Messages and terms

Rust and BEAM processes exchange BEAM terms: atoms, integers, floats, binaries,
lists, tuples, PIDs, references, and maps. Any Rust type crossing a process
boundary maps onto one of those term shapes through `#[derive(Encode, Decode)]`.
This guide covers the default mappings, when to pick maps versus tuples, and how
to handle open payloads with `OwnedTerm`.

## `Encode` and `Decode`

```rust
use dreamvm::prelude::*;

#[derive(Clone, Debug, Encode, Decode)]
struct User {
    id: u64,
    display_name: String,
}
```

- Derive `Encode` when Rust sends or returns the type.
- Derive `Decode` when Rust receives it.
- Derive both when a type travels in both directions.

Named-field structs encode as BEAM maps with atom keys by default, so `User`
appears in Elixir as `%{id: 1, display_name: "ada"}` and in Erlang as
`#{id => 1, display_name => <<"ada">>}`.

## Maps versus tuples

Maps tolerate schema growth: unknown keys are ignored during decoding, and
missing `Option<T>` keys decode as `None`. That makes maps a natural default for
application state and evolving service APIs.

When Erlang or Gleam code matches records positionally as tagged tuples, add
`#[term(tuple)]`:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode)]
#[term(tuple)]
struct Point {
    x: i64,
    y: i64,
}
```

`Point` encodes as `{point, X, Y}` using the snake-cased Rust type name as the
leading tag atom. Tuple structs such as `struct Pair(i64, i64)` always encode as
tagged tuples (`{pair, 1, 2}`). Use `#[term(tag = "...")]` or
`#[term(rename = "...")]` when an existing BEAM tag or map key differs from the
Rust identifier.

## Common Rust-to-BEAM mappings

| Rust type | BEAM term |
| --- | --- |
| `u64`, `i64`, `u32`, `i32`, `usize`, ... | Integer (`BigInt` for wider values) |
| `f64`, `f32` | Float |
| `bool` | Atom `true` or `false` |
| `String`, `&str` | UTF-8 binary |
| `Bytes`, `&[u8]` | Binary |
| `Vec<T>` | Proper list |
| `Vec<u8>` (`#[term(byte_list)]` on derived fields) | Proper list of byte integers (`0..=255`) |
| `Option<T>` | Encoded value, or atom `nil` (omitted key inside derived maps) |

Use `Bytes` (from `dreamvm::prelude`) whenever a protocol expects a BEAM binary.
Because `Vec<u8>` follows the generic `Vec<T>` list rule rather than binary
semantics, deriving `Encode` or `Decode` on a struct or enum with a bare
`Vec<u8>` field is rejected at compile time to prevent accidental list
serialization; add `#[term(byte_list)]` on the field when a list of byte
integers is genuinely intended.

Inside a derived map struct, `Encode` omits fields whose value is `None`, while
`Decode` accepts both an omitted key and an explicit `:nil` value. When Elixir
code reads a map returned from Rust, use `Map.get(map, :field)` or `map[:field]`
for optional keys rather than `map.field` (which raises `KeyError` when a key is
absent). For a standalone `Option<T>` outside a map, `None` encodes as the atom
`nil`.

## Atoms and atom-table safety

Struct field names and enum tags compile to fixed atoms automatically. To create
an atom for a known name in Rust code, call `atom(...)`:

```rust
# use dreamvm::prelude::*;
let ok_reply = (atom("ok"), 42_u64);
# let _ = ok_reply;
```

`atom(name)` accepts `&str` for known constant names (panicking if `name`
exceeds OTP's 255-character atom length limit) and interns into the VM's atom
table when used. Because BEAM atoms remain in the atom table for the lifetime of
the VM, pass untrusted or dynamic runtime strings to `node.intern_atom(name)`,
which enforces both length and the VM's atom quota and returns
`Result<Atom, AtomInternError>`.

## Binary-keyed maps

By default, derived map structs use atom keys. When a protocol uses binary
(string) keys (for instance, JSON-shaped data or maps received from external
systems), annotate the struct with `#[term(keys = "binary")]`:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode)]
#[term(keys = "binary")]
struct ExternalConfig {
    host: String,
    port: u16,
}
```

`ExternalConfig` encodes as `#{<<"host">> => <<"localhost">>, <<"port">> => 8080}`
and decodes maps with binary keys. No atoms are interned for the field names.

On an enum, `#[term(keys = "binary")]` sets the default for all map-shaped
variants. Individual variants can override the container default:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode)]
#[term(keys = "binary")]
enum Event {
    Data { payload: Bytes, seq: u64 },
    #[term(keys = "atom")]
    Status { code: i64 },
}
```

`Event::Data` encodes as `{data, #{<<"payload">> => ..., <<"seq">> => 100}}`
(binary keys from the container default), while `Event::Status` encodes as
`{status, #{code => 200}}` (atom keys from the per-variant override). Variant
tags (the first atom in the `{tag, map}` tuple) always use atoms regardless of
the `keys` setting.

## Enums as message protocols

Rust enums map directly onto the atom and tagged-tuple conventions used across
Erlang, Elixir, and Gleam:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode)]
enum Command {
    Stop,                       // atom `stop`
    Add(i64),                   // `{add, 4}`
    Configure { retries: u32 }, // `{configure, #{retries => 3}}`
    #[term(tuple)]
    Move { x: i64, y: i64 },    // `{move, X, Y}`
    #[term(rename = "status")]
    GetStatus,                  // atom `status`
}
```

Unit variants become bare atoms, tuple variants become `{tag, ...}`, struct
variants default to `{tag, #{...}}`, and `#[term(tuple)]` flattens a struct
variant into a positional tuple `{tag, field1, field2}`. Structs and enums nest
freely whenever all inner fields implement `Encode` and `Decode`.

## Open payloads with `OwnedTerm`

When an actor routes or logs arbitrary BEAM payloads without knowing their
schema ahead of time, store `OwnedTerm`:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode)]
struct Envelope {
    event_id: u64,
    payload: OwnedTerm,
}
```

`OwnedTerm` copies the subterm into detached storage so it can live in actor
state, cross threads, or forward to another PID unchanged. You can inspect it
later with `as_atom`, `as_i64`, or `decode::<T>()`. When you only need zero-copy
read access during a single decode turn, borrow `&str` or `&[u8]` directly.

## Pairing requests with reply types

Adding `Request` and `#[reply(T)]` ties a call payload to its response type at
the definition site:

```rust
# use std::time::Duration;
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode, Request)]
#[reply(u64)]
enum QuotaCall {
    Remaining,
    Grant(u64),
}

fn check_remaining(service: &ProcessHandle) -> Result<u64, Box<dyn std::error::Error>> {
    let remaining = service.call_blocking(QuotaCall::Remaining, Duration::from_secs(2))?;
    Ok(remaining)
}
```

## What to read next

- [Type systems concept](../concepts/type-systems.md): how static Rust types and
  dynamic BEAM terms meet at mailbox boundaries.
- [Terms and codecs contract](../reference/rust-sdk/terms-and-codec.md):
  complete built-in type matrix and custom `Encode`/`Decode` implementations.
- [Messaging](messaging.md): calls, casts, info messages, and mailbox patterns.
- [Call BEAM code from Rust](calling-beam-from-rust.md) and
  [Call Rust from BEAM code](calling-rust-from-beam.md): using the same codec on
  `#[beam_module]` imports and `#[bif(typed)]` functions.
