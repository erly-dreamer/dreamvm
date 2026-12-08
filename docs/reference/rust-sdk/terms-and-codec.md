# Terms and the Rust codec

`dreamvm` converts Rust values directly to and from BEAM terms without an
intermediate serialization tree. For step-by-step examples of deriving structs,
enums, and request protocols, start with
[Messages and terms](../../guides/actors/02-messages-terms-and-codecs.md). Most code imports
`dreamvm::prelude::*`, with specialized traits and error types under
`dreamvm::codec`.

## Derived wire-shape attributes (`#[derive(Encode, Decode)]`)

- **Named structs** encode as atom-keyed Erlang maps (`#{field => Value}`) by
  default, ignoring unknown keys on decode and rejecting duplicate target field
  names at compile time:
  - `#[term(rename = "wireName")]` overrides a field's atom key or enum
    variant's atom tag (`<= 255` characters).
  - `#[term(default)]` substitutes `Default::default()` when a map key is
    absent.
  - `Option<T>` fields decode `None` when absent and omit `None` keys on
    encode. The derive matches the field's spelling, so only a field written
    `Option<T>` gets this handling; a type alias for an `Option` uses the
    ordinary field codec. Elixir callers reading optional map fields should use
    `Map.get(map, :field)` or `map[:field]` (dot syntax `map.field` raises
    `KeyError` on omitted keys unless a custom `Encode` or explicit atom/enum
    field emits `:nil`).
- **Tuple structs and `#[term(tuple)]` / `#[term(tag = "...")]`** encode as
  tagged tuples (`{tag, Field1, Field2}`), checking exact tag atom and arity
  before decoding fields. `#[term(tuple)]` defaults the tag to the snake-case
  type or variant name; `#[term(tag = "point")]` sets an explicit tag and
  implies tuple layout.
- **Enums** map unit variants to atoms (`Stop` -> `stop`), unnamed tuple
  variants to tagged tuples (`Add(4)` -> `{add, 4}`), named variants to
  `{tag, Map}` by default, and `#[term(tuple)]` named variants to positional
  tagged tuples (`{move, X, Y}`).
- **Snake-case conversion** keeps acronyms and adjacent digits intact and
  strips `r#` raw-identifier prefixes (`TCPReady` -> `tcp_ready`, `HTTP2Error`
  -> `http2_error`, `r#type` -> `type`).
- **Generic derives** infer trait bounds from converted field types rather than
  every type parameter, supporting marker types and recursive protocols.

### Elixir structs

Match a compiled Elixir `defstruct` with `#[term(elixir_struct = "...")]` on a
named Rust struct.

```rust
use dreamvm::codec::{Decode, Encode, OwnedTerm};

#[derive(Encode, Decode)]
#[term(elixir_struct = "MyApp.User")]
struct User {
    name: String,
    note: Option<String>,
}

let term = OwnedTerm::encode(&User { name: "Ada".into(), note: None })?;
assert!(term.decode::<User>()?.note.is_none());
# Ok::<(), Box<dyn std::error::Error>>(())
```

This represents `%MyApp.User{name: "Ada", note: nil}`. The encoder writes
every declared atom key, including `note: nil`, and sets `__struct__` to the
atom `Elixir.MyApp.User`. The decoder checks that exact module tag, ignores
unknown keys, and accepts a missing field only with `#[term(default)]`.
The module can be written with or without the `Elixir.` prefix. The derive
reserves `__struct__` and requires atom keys.

### Binary-keyed maps (`#[term(keys = "binary")]`)

Named structs default to atom keys. When a protocol uses binary (string) keys,
annotate with `#[term(keys = "binary")]`:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Debug, Encode, Decode)]
#[term(keys = "binary")]
struct ExternalConfig {
    host: String,
    port: u16,
}
```

This encodes field names as BEAM binaries rather than atoms:
`#{<<"host">> => <<"localhost">>, <<"port">> => 8080}`.

On enums, the attribute sets the default for all map-shaped variants. Individual
variants may override with their own `#[term(keys = "...")]`:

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
(binary keys inherited from the container), while `Event::Status` encodes as
`{status, #{code => 200}}` (atom keys from the per-variant override). Variant
tags always use atoms regardless of the `keys` setting.

Binary-keyed structs do not intern atoms for their field names, so they work
with maps from external systems that use string keys.

`#[term(keys = "binary")]` is rejected at compile time on `#[term(tag = "...")]`
structs, `#[term(tuple)]` structs, unit structs, tuple structs, tuple variants,
`#[term(tuple)]` named variants, fields, and enums with zero map-shaped variants
(it belongs on the container or variant).

The low-level `MapView::get_binary(key)` and `MapView::get_str(key)` methods
provide binary-key lookup in BIF implementations.

## Built-in shapes

| Rust value | BEAM term |
| --- | --- |
| Machine integer types through 64 bits, including `isize` / `usize` | integer |
| `i128`, `u128`, `BigInt` | arbitrary-precision integer (`Encode` and `Decode`; `i128` / `u128` return `OutOfRange` outside their bounds) |
| `bool` | atom `true` or `false` |
| `f32`, `f64` | 64-bit IEEE float (`f32` `Decode` narrows `f64` via `as f32` and returns `OutOfRange` when narrowing produces a non-finite `f32`) |
| `Atom`, `Pid`, `Ref`, `Port` | matching canonical BEAM identity |
| `String`, `&str` (`Decode`) | UTF-8 binary |
| `Bytes`, `&[u8]` (`Decode`) | whole-byte binary |
| `Vec<T>` | proper list (improper tails fail decode; `Vec<u8>` requires `#[term(byte_list)]`) |
| `()` | encodes as empty tuple `{}`; `Decode` accepts `{}` or the atom `:ok` (distinct from `:nil`) |
| `(A, ...)` | tuple (`Encode` and `Decode` arities `1..=16`) |
| `Option<T>` (standalone) | `T` or the atom `nil` (`Some(vec![])` remains `[]`, distinct from `nil`) |
| `HashMap<K, V, S>`, `BTreeMap<K, V>` | map (`Encode` and `Decode`) |
| `Resource<T>` | VM-local opaque resource reference |
| `OwnedTerm` | any detached BEAM term |
| `Json<T>` (`serde` feature) | UTF-8 binary of JSON text |
| `erly_etf::Term` | stack-safe external term representation without byte-wire framing |

When inspecting `erly_etf::Term` values directly, `Term::SmallInteger(u8)`,
`Term::Integer(i32)`, and `Term::BigInt(BigInt)` reflect the ETF wire tag
(`SMALL_INTEGER_EXT`, `INTEGER_EXT`, and `SMALL_BIG_EXT` / `LARGE_BIG_EXT`),
whose numeric ranges can overlap when external encoders emit non-minimal tags.
Prefer `erly_etf::term_to_i64` or `erly_etf::term_to_u64` instead of matching
one integer variant.

## Inspect a detached term

Use `OwnedTerm::with_view` to inspect children in place. The cursor and its
child words are usable inside the callback. Use `OwnedTerm::decode` when you
know the Rust type of the whole term.

```rust
use dreamvm::codec::{OwnedTerm, TermView};

let value = OwnedTerm::encode(&(42_i64, "ready"))?;
let status = value.with_view(|cursor| {
    let TermView::Tuple(tuple) = cursor.view(cursor.root()) else {
        return None;
    };
    cursor.decode::<String>(tuple.get(1)?).ok()
});
assert_eq!(status.as_deref(), Some("ready"));
# Ok::<(), Box<dyn std::error::Error>>(())
```

`kind()` distinguishes proper and improper lists, the empty list and the
atom `nil`, and whole-byte binaries and bitstrings. `as_bytes_cow` and
`as_str_cow` borrow contiguous reference-counted binaries and copy packed
or bit-shifted bytes. Use `from_etf` and `to_etf` to exchange external term
values.

`TermView::Big(big)` yields a borrowed `dreamvm::codec::BigIntView`. Call
`big.to_bigint()` to keep the integer after the callback returns.

## Binary data (`Bytes` vs `Vec<u8>`)

`Vec<u8>` follows generic proper-list semantics. Use `Bytes` for BEAM binaries:

```rust
# use dreamvm::prelude::*;
#[derive(Encode, Decode)]
struct Payload {
    body: Bytes,
    #[term(byte_list)]
    byte_values: Vec<u8>,
}
```

Derived fields containing `Vec<u8>` (including `Option<Vec<u8>>`) and
`#[beam_module]` import signatures reject bare `Vec<u8>` at compile time unless
`#[term(byte_list)]` or `ByteList` opts into integer-list encoding explicitly.

`Bytes` dereferences to `[u8]`, converts via `into_vec()`, and implements
`Borrow<[u8]>` for slice lookups in `HashMap` / `HashSet`:

```rust
use std::collections::HashMap;
use dreamvm::codec::Bytes;

let labels = HashMap::from([(Bytes::from(b"ready".to_vec()), "ready")]);
assert_eq!(labels.get(b"ready".as_slice()), Some(&"ready"));
```

Decoding `Bytes` or `String` copies into Rust-owned storage. `&[u8]` and `&str`
borrow large binaries without copying; small binaries, and binaries that start
at a bit offset inside another binary (such as `B` after
`<<_:1, B:3/binary, _:7>> = Bin`), are copied once into storage that lasts for
the current turn. Every one of these types accepts any binary, wherever it
starts.

## Serde types as JSON text (`Json<T>`)

A type that already implements [serde](https://serde.rs)'s traits can cross the
boundary as JSON. Turn on the `serde` feature of `dreamvm`, which is off by
default, and wrap the value in `dreamvm::codec::Json`:

```rust,ignore
use dreamvm::bif::bif;
use dreamvm::codec::Json;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Settings {
    theme: String,
    volume: u8,
}

#[bif(module = "settings")]
fn louder(mut settings: Json<Settings>) -> Json<Settings> {
    settings.volume = settings.volume.saturating_add(1);
    settings
}
```

BEAM code sees one binary, such as `<<"{\"theme\":\"dark\",\"volume\":4}">>`,
and reads it with `json:decode/1` in Erlang or `JSON.decode!/1` in Elixir.
Derive `Encode` and `Decode` instead when BEAM code should get a map it can
match on.

Decoding returns `DecodeError::WrongType` for a term that is not a binary and
`DecodeError::InvalidJson` for a binary that is not JSON of the expected shape.
Encoding returns `EncodeError::JsonEncode` for a value JSON cannot express, such
as a map keyed by lists, and `EncodeError::SystemLimit` when the sandbox's memory
quota has no room for the text.

## Detached arbitrary terms (`OwnedTerm`)

`OwnedTerm` retains an arbitrary BEAM value across threads or suspension points
and implements `Encode`, `Decode`, `Eq` (matching Erlang `=:=`, where `1`
differs from `1.0` and `0.0` differs from `-0.0`), and `Hash`:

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

`OwnedTerm`'s `Display` prints the term in Erlang syntax, as
`erlang:display/1` does: `{badmatch,3}`, `[<<"tier">>,1.500000e+00]`,
`'Quoted Atom'`, and a pid from another node as `<Channel.Number.Serial>`.
`Display` has no length limit, and a term that shares subterms prints each
share in full, so use `term.display_limited(max_bytes)` for a term from an
untrusted source: it stops at the cap and ends with `...` when the term did not
fit. `ScriptEvalError` prints an exception reason that way.

Mint correlation references with `Node::make_ref`, which returns a canonical
`Ref` implementing `Encode`:

```rust
# use dreamvm::prelude::*;
# async fn tag(node: &Node, worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
let tag = node.make_ref()?;
worker.send(tag).await?;
# Ok(())
# }
```

## Manual `Encode` and `Decode` implementations

Custom wire formats write directly into a `dreamvm::codec::raw::TermSink` and
read from a turn-scoped `dreamvm::codec::raw::TurnDecoder`:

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

## Shared Rust state behind `Resource<T>`

`#[resource(name = "...")]` registers `Send + Sync + 'static` Rust state behind
an opaque VM-local BEAM reference handle. Cloning, encoding, or decoding
`Resource<T>` shares one reference-counted allocation:

```rust
use dreamvm::resources::{Resource, ResourceError, resource};
use std::sync::atomic::{AtomicU64, Ordering};

#[resource(name = "shared_counter")]
struct SharedCounter(AtomicU64);

fn increment(counter: &Resource<SharedCounter>) -> Result<u64, ResourceError> {
    counter.with_value(|state| state.0.fetch_add(1, Ordering::Relaxed).wrapping_add(1))
}

fn make_counter() -> Resource<SharedCounter> {
    Resource::new(SharedCounter(AtomicU64::new(0)))
}
# let counter = make_counter();
# assert_eq!(increment(&counter), Ok(1));
```

Types implementing `OnOwnerDown` bind process-exit cleanup through
`Resource::new_owned(value, owner)` (using `ctx.resource_owner()` on a native
process or service context, and `track_owner(&new_owner)` for ownership
handoff):

```rust
use dreamvm::prelude::*;
use dreamvm::resources::{
    OnOwnerDown, Resource, ResourceOwner, ResourceOwnerError, resource,
};

#[resource(name = "session")]
struct Session;

impl OnOwnerDown for Session {
    fn on_owner_down(&self, _owner: Pid) {
        // Release state tied to the owning process.
    }
}

fn open_session(owner: &ResourceOwner) -> Result<Resource<Session>, ResourceOwnerError> {
    Resource::new_owned(Session, owner)
}
```

BEAM code sees one resource as one term for as long as the resource lives,
however often Rust encodes it. Two replies carrying the same `Resource<T>`
compare equal with `=:=`, act as one map key, hash alike with
`erlang:phash2/1`, and serialize to the same `term_to_binary` bytes, while two
different resources stay unequal. A resource lives while a `Resource<T>`
handle or a BEAM term for it exists, so `binary_to_term` on saved bytes gives
back the same resource while Rust still holds it, even after BEAM collected
every earlier copy. Once the last handle and term are gone, the bytes decode
to a plain reference that no longer decodes as the resource. `close` does not
end the identity: later terms stay equal to earlier ones, and decoding one
gives a handle whose accessors return `ResourceError::AlreadyClosed`. This is
how OTP treats NIF resource terms.

`with_value` and `with_value_mut` hold the resource guard while the closure
runs, so keep closures short and non-reentrant. `close` drops the inner state
once and causes later accesses to return `ResourceError::AlreadyClosed`; locks
poisoned by a panic return `ResourceError::Poisoned`.

## Conversion errors and `EvalArgs`

`DecodeError` classifies shape mismatches (`WrongType { expected, actual }`,
`MissingField`, `DuplicateField`, `OutOfRange`, and `Resource`). Boundary
operations retain the raw term alongside decode errors:

- `CallError::Decode { source, error }` and `EvalError::Decode { source, error }`
  keep the reply as an `OwnedTerm`.
- BEAM calls (`Node::eval`, `Node::eval_mfa`, `AsyncCtx::apply_mfa_caught`,
  `Fiber::apply_mfa_caught`, and `#[beam_module]` `eval::`, `apply::`, and
  `fiber::` wrappers) return `ResultDecode(DecodeFailure)` on structured decode
  failures, reporting the exact field/index path (for example
  `expected i64 at .items[3].price, got atom 'nil'`) and exposing `raw_term()`
  plus `fallback_decode::<T>()`.

`dreamvm::codec::EvalArgs` accepts `()` and tuples of up to 16 arguments.
Pass `((x, y),)` for one BEAM tuple and `(items,)` for one BEAM list. Slices,
arrays, and vectors support up to 255 arguments. Use `&[OwnedTerm]` when a
dynamic argument list mixes types.

## Atom safety

`Decode` never interns new atoms from wire input: derived field names and enum
tags compare against fixed compile-time identifiers, and decoding `Atom` clones
an atom identity already admitted in the VM.

Construct compile-time atoms with `atom("tag")` from `dreamvm::prelude`
(`<= 255` Unicode characters). For runtime-chosen names, call
`Node::intern_atom`, which enforces the owning VM's `AtomLimit` and reports
`AtomInternError::{VmStopped, NameTooLong, TableFull}`.
