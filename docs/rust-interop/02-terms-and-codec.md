# Terms and the Rust codec

`dreamvm-native` converts ordinary Rust values to ordinary BEAM terms. Derive
`Encode` and `Decode` on protocol types, choose a stable wire shape, and use the
same type from Rust, Erlang, or Elixir.

```rust
use dreamvm_native::prelude::*;

#[derive(Debug, PartialEq, Encode, Decode)]
struct User {
    id: u64,
    display_name: String,
    avatar: Option<Bytes>,
}
```

By default this struct is a BEAM map with atom keys. Extra map fields are
ignored when decoding. A missing required field returns `ConvError::MissingKey`;
an `Option<T>` field may be absent and encodes without a key when it is `None`.

Most application code reaches the codec through
`use dreamvm_native::prelude::*`. The lower-level implementation lives in
`dreamvm-nif`.

## Choose a wire shape

Named structs default to maps. This is a good choice for configuration and
protocols that may add optional fields:

```rust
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

`#[term(rename = "...")]` changes a map key. `#[term(default)]` uses
`Default::default()` when that key is absent. Optional fields do not need the
`default` attribute.

Use a tagged tuple when the protocol has a fixed, record-like layout:

```rust
#[derive(Encode, Decode)]
#[term(tuple, tag = "point")]
struct Point {
    x: i64,
    y: i64,
}
```

This encodes as `{point, X, Y}`. If `tag` is omitted, the derive uses the
snake-case Rust type name. Tuple-shaped decoding requires the exact arity, so a
map is usually easier to evolve.

Enums follow familiar Erlang message shapes:

```rust
#[derive(Encode, Decode)]
enum Command {
    Stop,
    Add(i64),
    Configure { retries: u32, enabled: bool },
    #[term(tuple)]
    Move { x: i64, y: i64 },
    #[term(rename = "status")]
    GetStatus,
}
```

- A unit variant is an atom, such as `stop` or `status`.
- An unnamed variant is a tagged tuple, such as `{add, 4}`.
- A named variant is `{tag, Map}` by default.
- `#[term(tuple)]` on a named variant makes its fields positional, such as
  `{move, X, Y}`.

Use `#[term(untagged)]` only for a decode-only union of structurally distinct
newtype variants:

```rust
#[derive(Decode)]
#[term(untagged)]
enum Inbound {
    User(User),
    Sequence(u64),
}
```

Variants are tried in declaration order. Deriving `Encode` for an untagged enum
is rejected because the outgoing representation would be ambiguous. If no
variant matches, decoding returns `ConvError::UnknownVariant`; mailbox code can
then handle the term as `Delivery::Foreign`.

## Built-in shapes

| Rust value | BEAM term |
| --- | --- |
| Integer types and `BigInt` | integer |
| `bool` | atom `true` or `false` |
| `f32`, `f64` | float |
| `Atom`, `Pid`, `Ref`, `Port` | matching BEAM identity |
| `String` | UTF-8 binary |
| `Bytes` | binary |
| `Vec<T>` | proper list |
| `(A, ...)` | tuple, for supported arities 1 through 8 |
| `Option<T>` | `T` or the atom `nil` |
| `HashMap<K, V>`, `BTreeMap<K, V>` | map |

A BEAM float is 64-bit. Decoding it as `f32` performs Rust's ordinary lossy
narrowing conversion; use `f64` when that loss is not acceptable.

A bare `Option<T>` uses the `nil` atom. An optional field in a derived map is
different: `None` means the key is absent. Avoid `Option<Atom>` when the inner
atom may itself be `nil`, since those two values have the same wire shape.

`Vec<T>` accepts only proper lists. Decoding `[a | b]` returns
`ConvError::ImproperList` instead of dropping the tail.

### Binary data

`Vec<u8>` is a list of integers, not a binary. Use `Bytes` for an owned binary:

```rust
let payload = Bytes::from(vec![0x44, 0x52, 0x45, 0x41, 0x4d]);
```

Use `String` for an owned UTF-8 binary. On decode, `&[u8]` and `&str` provide
borrowed, zero-copy views when the input is a byte-aligned binary and, for
`&str`, valid UTF-8.

Borrowed `&[u8]` and `&str` values do not implement `Encode`. Term construction
must own the resulting bytes, so make the transfer explicit with `Bytes`,
`String`, `.to_vec()`, or `.to_owned()`. When a send, call, or reply owns its
payload, `Encode::encode_owned` lets owned buffers move through derived structs
and containers.

### Iodata

`IoData` is a decode-only convenience for Erlang and Elixir iodata. It accepts a
binary, a byte list, or nested iodata and returns flattened bytes:

```rust
fn consume(body: IoData) {
    write_bytes(body.as_slice());
}
```

Invalid byte values and invalid improper tails return a conversion error. Use
`Bytes` when the protocol specifically requires one binary rather than general
iodata.

## Borrow or own a term

The codec has three term-facing types:

- `TermRef<'a>` is a read-only borrowed view. It is `Copy`, but deliberately
  neither `Send` nor `Sync`. The lifetime belongs to the call slot, received
  message, or owned term that keeps the data alive.
- `OwnedTerm` is a detached BEAM term. It is `Send` and may cross a thread
  boundary or survive a suspension.
- `TermBuilder` is the opaque sink used by `Encode`. Most code never constructs
  one directly because derives, calls, sends, and replies do that work.

`Decode` produces an owned Rust value. `DecodeRef` produces a borrowed value
without copying when every field supports it:

```rust
#[derive(DecodeRef)]
struct Header<'a> {
    name: &'a str,
    payload: &'a [u8],
    version: u32,
}
```

Owned collections such as `Vec<T>`, maps, `String`, and `BigInt` use `Decode`,
not `DecodeRef`. Scalar fields can appear beside borrowed fields because they
copy their small value.

Detach an arbitrary term when its concrete Rust shape is unknown or it must
outlive its current backing:

```rust
fn keep_for_later(term: TermRef<'_>) -> OwnedTerm {
    term.to_owned()
}

let stored = OwnedTerm::encode_owned(User {
    id: 1,
    display_name: "Ada".to_owned(),
    avatar: None,
});
let user: User = stored.decode()?;
```

`OwnedTerm::borrow()` returns a `TermRef` for inspection or borrowed decoding.
Its `Ord` implementation follows BEAM's exact total term order. Use
`cmp_arith` when integer `1` and float `1.0` should compare as numerically
equal.

For code that can suspend, the backing lifetime matters. A slot-backed borrow
cannot cross a suspend point; detach or decode it first. A received message owns
detached storage and remains valid while that delivery is alive. See
[Environment and suspension](03-env-and-suspend.md) for the complete rule.

## Conversion failures

Rust-facing decode operations return `ConvError`. Its variants distinguish a
wrong term shape, out-of-range integer, invalid UTF-8, missing map key, unknown
enum variant, non-atom struct key, and improper list. Match the variant in tests
when the distinction matters:

```rust
assert!(matches!(
    result,
    Err(ConvError::MissingKey { key: "display_name" })
));
```

At a BIF boundary, a conversion failure becomes `error:badarg`, matching the
ordinary BEAM contract for an invalid native argument.

## Atom safety

Decoding does not intern atoms from input. Derived field names and enum tags
come from the Rust type, while incoming atoms are compared with those known
names. An unknown tag returns `ConvError::UnknownVariant` rather than growing
the VM atom table.

Decoding an arbitrary `Atom` copies the identity already present in the term;
it does not create an atom from a string or binary.

## Where to go next

- [Messaging](04-messaging.md) adds `Request`, typed replies, and open-mailbox
  handling to these protocol types.
- [Where Rust code runs](01-tiers.md) explains which process home should decode
  the message.
- [Coming from Rust](11-coming-from-rust.md) puts terms, processes, and failure
  handling together in one introduction.
- The focused implementation tests are in `crates/dreamvm-nif/tests` and
  `crates/dreamvm-nif-derive/tests`.
