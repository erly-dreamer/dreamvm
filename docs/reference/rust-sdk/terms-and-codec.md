# Terms and the Rust codec

`dreamvm` converts ordinary Rust values to ordinary BEAM terms. For most
application protocols, derive `Encode` and `Decode` and let calls, messages, and
replies perform the conversion.

```rust
use dreamvm::prelude::*;

#[derive(Debug, PartialEq, Encode, Decode)]
struct User {
    id: u64,
    display_name: String,
    avatar: Option<Bytes>,
}
```

This encodes as an Erlang map with atom keys:

```elixir
%{id: 42, display_name: "Ada", avatar: <<...>>}
```

Most native code needs only `use dreamvm::prelude::*`. Less common
codec types are available from `dreamvm::codec`.

## Choose a wire shape

Named structs default to maps. Maps are the forgiving choice for configuration
and protocols that may gain fields over time:

```rust
# use dreamvm::prelude::*;
#[derive(Encode, Decode)]
struct User {
    id: u64,
    #[term(rename = "displayName")]
    display_name: String,
    #[term(default)]
    retry_count: u32,
    avatar: Option<Bytes>,
}
```

`#[term(rename = "...")]` changes the atom key. `#[term(default)]` uses
`Default::default()` when the key is absent. An absent `Option<T>` field decodes
as `None`; derived `#[derive(Encode)]` map structs always omit `None` keys
(idiomatic for optional Erlang maps). Note for Elixir callers: dot access
(`map.field`) raises `KeyError` when a key is omitted, so Elixir consumers
should read optional fields via `Map.get(map, :field)` or `map[:field]`, or the
Rust side must use a custom `Encode` implementation or an explicit enum/atom
field to emit an explicit `:nil` entry. Derived decoding looks up only the
declared atom keys, so extra entries are ignored whatever their key type is. A
derive also rejects two fields that resolve to the same map key, so a rename
cannot silently overwrite another field.

Use a tagged tuple when the protocol has a fixed, record-like layout:

```rust
# use dreamvm::prelude::*;
#[derive(Encode, Decode)]
#[term(tag = "point")]
struct Point {
    x: i64,
    y: i64,
}
```

This encodes as `{point, X, Y}`. `#[term(tuple)]` selects the same shape and
uses the snake-case Rust type name as its tag. `tag = "..."` implies the tuple
shape, so writing both attributes is optional. Tuple structs are tagged tuples
by default. Tagged tuple decoding requires the exact tag and arity, which are
checked before decoding the fields.

Enums use familiar Erlang message shapes:

```rust
# use dreamvm::prelude::*;
#[derive(Encode, Decode)]
enum Command {
    Stop,
    Add(i64),
    Configure { retries: u32, note: Option<String> },
    #[term(tuple)]
    Move { x: i64, y: i64 },
    #[term(rename = "status")]
    GetStatus,
}
```

- A unit variant is an atom, such as `stop` or `status`.
- An unnamed variant is a tagged tuple, such as `{add, 4}`.
- A named variant is `{tag, Map}` by default. Its map fields follow the same
  rename, default, optional-field, and atom-key rules as a named struct.
- `#[term(tuple)]` on a named variant makes its fields positional, such as
  `{move, X, Y}`.

Names inferred from Rust identifiers use one canonical snake-case conversion.
Acronyms stay together, digits stay with their surrounding word, and raw
identifier syntax is not part of the wire name: `TCPReady` becomes
`tcp_ready`, `HTTP2Error` becomes `http2_error`, and `r#type` becomes `type`.
An explicit `rename` or `tag` is used exactly as written and must fit a BEAM
atom (at most 255 characters). Two unit variants
cannot share an atom tag, and two data variants cannot share a tagged-tuple
tag.

For generic protocol types, derives infer bounds from the fields they convert,
not from every type parameter. This matters when a field wrapper owns a wire
format that is independent of its marker type. Recursive generic protocols
remain supported.

## Built-in shapes

| Rust value | BEAM term |
| --- | --- |
| Machine integer types through 64 bits, including `isize`/`usize` | integer |
| `bool` | atom `true` or `false` |
| `f32`, `f64` | float |
| `Atom`, `Pid`, `Ref`, `Port` | matching BEAM identity |
| `String` | UTF-8 binary |
| `Bytes` | binary |
| `Vec<T>` | proper list |
| `()` | empty tuple `{}` |
| `(A, ...)` | tuple; built-in Encode supports arities 1 through 6, Decode 1 through 7 |
| `Option<T>` | `T` or the atom `nil` |
| `HashMap<K, V, S>` | map |
| `Resource<T>` | local opaque resource term |
| `OwnedTerm` | any retained BEAM term, including an opaque nested field |
| `erly_etf::Term` | direct stack-safe term AST without byte-wire serialization |

`i128`, `u128` and `BigInt` support encoding; the built-in integer decoders
target the machine types listed above. `BTreeMap` has no built-in codec.

When working directly with `erly_etf::Term`, note that `Term::SmallInteger(u8)`,
`Term::Integer(i32)`, and `Term::BigInt(BigInt)` reflect the ETF wire tag
(`SMALL_INTEGER_EXT`, `INTEGER_EXT`, and `SMALL_BIG_EXT`/`LARGE_BIG_EXT`),
whose decoded numeric ranges can overlap when external encoders emit
non-minimal tags (for example, `1` encoded as `SMALL_BIG_EXT` decodes as
`Term::BigInt`). Prefer `erly_etf::term_to_i64` or `erly_etf::term_to_u64`
instead of matching a single integer variant.

BEAM floats are 64-bit. Decoding into `f32` uses Rust's ordinary lossy
narrowing conversion, including infinity for values outside the `f32` range.
Use `f64` when that is not acceptable.

A bare `Option<T>` uses the `nil` atom. An optional field in a derived map is
different: `None` means that the key is absent on decode, and derived
`#[derive(Encode)]` map structs always omit `None` keys on encode (so Elixir
callers using `map.field` dot syntax will raise `KeyError` unless they read via
`Map.get(map, :field)` / `map[:field]` or the Rust side uses a custom `Encode`
impl or explicit enum/atom field to emit `:nil`). `Some(atom("nil"))` and `None`
have the same bare wire shape,
so avoid that combination when the difference matters. The empty list is
distinct from the atom: for example, `Some(Vec::<u64>::new())` decodes from and
encodes to `[]`.

Rust's unit value `()` uses the empty tuple `{}`, matching Rustler. It is not
the atom `nil` and does not stand for an application-level `:ok`; use a fixed
atom or protocol enum when that is the intended reply.

`Vec<T>` accepts only proper lists and rejects an improper tail. Collection
map keys are ordinary codec values supported by their Rust codec; the atom-key
rule applies only to derived structs and named enum payloads.

## Binary data and copies

`Vec<u8>` is a list of integers, not a binary. Use `Bytes` for an owned binary:

```rust
# use dreamvm::prelude::*;
let payload = Bytes::from(vec![0x44, 0x52, 0x45, 0x41, 0x4d]);
# let _ = payload;
```

A derived field of type `Vec<u8>` is a compile error unless it says which shape
it means: `Bytes` for a binary, or `#[term(byte_list)]` when the protocol
really is a list of byte integers. Outside a derive, `ByteList` is the explicit
byte-list type:

```rust
# use dreamvm::prelude::*;
#[derive(Encode, Decode)]
struct Payload {
    body: Bytes,
    #[term(byte_list)]
    byte_values: Vec<u8>,
}
```

Nested forms such as `Option<Vec<u8>>` need the same acknowledgement, and
typed import signatures reject a bare `Vec<u8>` for the same reason.

Read `Bytes` through `as_slice()` or dereferencing. Use `into_vec()` to take
ownership. `Bytes` implements `Borrow<[u8]>`, so a map or set keyed by it can
be queried with an existing byte slice:

```rust
use std::collections::HashMap;

use dreamvm::codec::Bytes;

let labels = HashMap::from([(Bytes::from(b"ready".to_vec()), "ready")]);
assert_eq!(labels.get(b"ready".as_slice()), Some(&"ready"));
```

Use `String` for an owned UTF-8 binary. Decoding `Bytes` or `String` copies the
binary into Rust-owned storage. A `&str` or `&[u8]` borrows the binary
instead, for code that reads the value during one decode, such as a manual
`Decode` implementation.

## Keep an arbitrary term

`OwnedTerm` holds a BEAM value whose shape you do not need to decode. It owns
its data, so it can outlive a call or cross a thread boundary. Decoding an
`OwnedTerm` field copies that subterm out of the message. Ask for one directly
as an evaluation result, and inspect it later with `as_atom`, `as_i64`, or
`decode::<T>()`:

```rust
# use std::time::Duration;
# use dreamvm::prelude::*;
# fn demo(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
let result: OwnedTerm = node.eval_blocking(
    "erlang",
    "list_to_tuple",
    &[vec![atom("ok"), atom("ready")]],
    Duration::from_secs(2),
)?;
let (status, value): (Atom, Atom) = result.decode()?;
# let _ = (status, value);
# Ok(())
# }
```

`OwnedTerm` also implements `Encode` and `Decode`, so a derived protocol can
keep an open payload beside typed fields, and a received term can be sent on
unchanged:

```rust
# use dreamvm::prelude::*;
#[derive(Encode, Decode)]
#[term(tuple)]
struct Job {
    id: u64,
    payload: OwnedTerm,
}
```

Two `OwnedTerm`s are equal exactly when the terms are `=:=` in Erlang: atoms
compare by name, `1` differs from `1.0`, `0.0` differs from `-0.0`, and maps
compare by their entries in any order. `OwnedTerm` also implements `Hash`
consistently, so it can key a `HashMap`. A term with no external form, such as
a local fun, equals only itself.

Dynamic atoms use `Node::intern_atom`, and fresh references use
`Node::make_ref`. `Ref` implements `Encode`, so a reference can be a
correlation tag:

```rust
# use dreamvm::prelude::*;
# async fn tag(node: &Node, worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
let tag = node.make_ref()?;
worker.send(tag).await?;
# Ok(())
# }
```

## Implement the codec by hand

Most types derive both traits. A manual implementation writes into a
`dreamvm::codec::raw::TermSink` and reads from a `TurnDecoder` lent for one
decoding turn; both use the codec's own error types:

```rust
use dreamvm::codec::raw::{BrandWord, RawWord, TermSink, TurnDecoder};
use dreamvm::codec::{Decode, DecodeError, Encode, EncodeError};

/// Milliseconds on the wire, `std::time::Duration` in Rust.
struct Millis(std::time::Duration);

impl Encode for Millis {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        let millis = u64::try_from(self.0.as_millis()).unwrap_or(u64::MAX);
        sink.write_u64(millis)
    }
}

impl<'a> Decode<'a> for Millis {
    fn decode_beam<'turn>(
        decoder: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, DecodeError> {
        let millis: u64 = decoder.decode(word)?;
        Ok(Millis(std::time::Duration::from_millis(millis)))
    }
}
```

The sink also writes atoms, binaries, tuples, lists, and maps; the decoder
reads tuple elements, list cells, and map fields, and decodes any nested
`Decode` value.

## Share Rust state with a resource

A resource puts `Send + Sync + 'static` Rust state behind an opaque BEAM term.
Encoding, decoding, or cloning a `Resource<T>` shares one reference-counted
allocation; it does not clone `T`.

```rust
use dreamvm::resources::{Resource, ResourceError, resource};
use std::sync::atomic::{AtomicU64, Ordering};

#[resource(name = "shared_counter")]
struct SharedCounter(AtomicU64);

fn increment(counter: &Resource<SharedCounter>) -> Result<u64, ResourceError> {
    counter
        .with_value(|state| state.0.fetch_add(1, Ordering::Relaxed) + 1)
}

fn make_counter() -> Resource<SharedCounter> {
    Resource::new(SharedCounter(AtomicU64::new(0)))
}
# let counter = make_counter();
# assert_eq!(increment(&counter), Ok(1));
```

`#[resource]` implements the type registration and host-process-wide
live-instance counter. The resource name is a diagnostic label. If two linked
Rust types choose the same name, their live counts are added; it does not make
the types mutually decodable.

A type that implements `OnOwnerDown` can bind its cleanup hook to a process,
which runs when that process exits:

```rust
use dreamvm::prelude::*;
use dreamvm::resources::{
    OnOwnerDown, Resource, ResourceOwner, ResourceOwnerError, resource,
};

#[resource(name = "session")]
struct Session;

impl OnOwnerDown for Session {
    fn on_owner_down(&self, _owner: Pid) {
        // Release state associated with the process here.
    }
}

fn open_session(owner: &ResourceOwner) -> Result<Resource<Session>, ResourceOwnerError> {
    Resource::new_owned(Session, owner)
}
```

Native process and service contexts lend their owner through
`resource_owner()`. Registration fails if the process has exited or its VM has
stopped; none of these cases silently creates an untracked resource. Use
`track_owner(&new_owner)` for an explicit ownership handoff.

Use `with_value` or `with_value_mut` to access the state. They hold the
resource's mutex while the closure runs, so do not block or re-enter the same
resource from that closure. `close` drops the state once and makes every
shared handle observe the closed state; the handle remains available for
`is_closed` or fallible access. Decoding as the wrong `Resource<T>` type
returns a decode error.

Resources are local handles, not serialized values. Send portable data or a
pid or reference protocol when other code needs to interact with the resource
from outside the VM.

## Conversion failures

A failed typed decode is a `DecodeError`: `WrongType { expected, actual }`,
`MissingField`, `DuplicateField`, `OutOfRange`, or `Resource` for a handle of
another type or a closed one. Operations that decode a reply keep the term
that failed, so the caller can inspect it or try another type without
repeating the operation:

- `CallError::Decode { source, error }` and `EvalError::Decode { source, error }`
  keep the reply as an `OwnedTerm`.
- Cohort-based BEAM calls (`Node::eval_args`, `AsyncCtx::apply_typed_caught`,
  `Fiber::apply_typed_caught`, and `#[beam_module]` `eval::`, `apply::`, and
  `fiber::` wrappers) report `ResultDecode(DecodeFailure)`. `DecodeFailure`
  formats the exact nested field and list-index path where decoding failed
  (such as `expected i64 at .items[3].price, got atom 'nil'`) and retains
  `raw_term()` plus `fallback_decode::<T>()` so callers can recover from
  malformed return terms without re-executing side-effecting BEAM functions.

For heterogeneous multi-argument BEAM calls, `BeamCohortEncode` is implemented
for `()` through 16-element Rust tuples (`(A0,)`, `(A0, A1)`, ..., up to 16
arguments). The outer Rust tuple is always the argument list: pass `((x, y),)`
for a single 2-tuple BEAM argument and `(items,)` for a single list argument.

Rustler-compatible NIF argument decode failures become `error:badarg`. A
`#[bif]` callback decodes its own arguments and chooses its exception; see
[Native functions](native-functions.md).

## Atom safety

Decoding does not intern atoms from input. Derived field names and enum tags
come from the Rust type, and incoming atoms are compared with those fixed
names. An unknown tag fails decoding without growing the VM atom table.

Decoding an arbitrary `Atom` clones the identity already present in the term;
it does not create an atom from a string or binary.

For construction, use `atom("tag")` from the prelude when the name is fixed in
the program. The function accepts only static names and returns the canonical
`Atom` identity. A host task creates a runtime-selected name with
`Node::intern_atom`, which applies the owning VM's atom limit. It returns
`AtomInternError::VmStopped` when a retained node no longer has a running VM,
`NameTooLong` for a name over OTP's 255-character limit, and
`TableFull { limit }` when the VM's atom table is full.

## Where to go next

- [Messaging](messaging.md) adds typed requests, replies, and open-mailbox
  handling to these protocol types.
- [Where Rust code runs](process-homes.md) explains which process home should decode
  a message.
- [Coming from Rust](../../guides/coming-from-rust.md) puts terms, processes, and failure
  handling together.
