# Terms and the Rust codec

`dreamvm-native` converts ordinary Rust values to ordinary BEAM terms. For most
application protocols, derive `Encode` and `Decode` and let calls, messages, and
replies perform the conversion.

```rust
use dreamvm_native::prelude::*;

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

Most native code needs only `use dreamvm_native::prelude::*`. Less common
codec types are available from `dreamvm_native::codec`.

## Choose a wire shape

Named structs default to maps. Maps are the forgiving choice for configuration
and protocols that may gain fields over time:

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

`#[term(rename = "...")]` changes the atom key. `#[term(default)]` uses
`Default::default()` when the key is absent. An absent `Option<T>` field decodes
as `None`; encoding `None` omits the key. Extra atom-keyed fields are ignored.
A non-atom key is rejected with `ConvErrorKind::NonAtomKey` because derived
field names are atoms. A derive also rejects two fields that resolve to the
same map key, so a rename cannot silently overwrite another field.

Use a tagged tuple when the protocol has a fixed, record-like layout:

```rust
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
by default. Tagged tuple decoding requires the exact tag and arity.

Enums use familiar Erlang message shapes:

```rust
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
An explicit `rename` or `tag` is used exactly as written. Two unit variants
cannot share an atom tag, and two data variants cannot share a tagged-tuple
tag.

For generic protocol types, derives infer bounds from the fields they convert,
not from every type parameter. This matters when a field wrapper owns a wire
format that is independent of its marker type. Recursive generic protocols
remain supported. `Inspect` applies the same rule and does not require a
redacted field's type to implement `Encode`.

An untagged enum is available for a decode-only union of newtype variants:

```rust
#[derive(Decode)]
#[term(untagged)]
enum Inbound {
    User(User),
    Sequence(u64),
}
```

Variants are tried in declaration order. Keep their shapes distinct: if two
variants accept the same term, the first wins. Every variant must contain
exactly one unnamed field. Deriving `Encode` is rejected because an untagged
outgoing representation would be ambiguous. If nothing matches, decoding
returns `ConvErrorKind::UnknownVariant`.

## Built-in shapes

| Rust value | BEAM term |
| --- | --- |
| Integer types and `BigInt` | integer |
| `bool` | atom `true` or `false` |
| `f32`, `f64` | float |
| `Atom`, `Pid`, `Ref`, `Port` | matching BEAM identity |
| `String` | UTF-8 binary |
| `Bytes` | binary |
| `ByteList` | proper list of byte integers |
| `Vec<T>` | proper list |
| `()` | empty tuple `{}` |
| `(A, ...)` | tuple, for arities 1 through 8 |
| `Option<T>` | `T` or the atom `nil` |
| `HashMap<K, V>`, `BTreeMap<K, V>` | map |
| `Resource<T>` | local opaque resource term |

BEAM floats are 64-bit. Decoding into `f32` uses Rust's ordinary lossy
narrowing conversion, including infinity for values outside the `f32` range.
Use `f64` when that is not acceptable.

A bare `Option<T>` uses the `nil` atom. An optional field in a derived map is
different: `None` means that the key is absent. `Some(atom("nil"))` and
`None` have the same bare wire shape, so avoid that combination when the
difference matters.

Rust's unit value `()` uses the empty tuple `{}`, matching Rustler. It is not
the atom `nil` and does not stand for an application-level `:ok`; use a fixed
atom or protocol enum when that is the intended reply.

`Vec<T>` accepts only proper lists. Decoding `[a | b]` returns
`ConvErrorKind::ImproperList` instead of silently dropping the tail. Its error
path names the list position where the improper tail begins. Collection
map keys are ordinary codec values and may have any BEAM shape; the atom-key
rule applies only to derived structs and named enum payloads.

## Binary data and copies

`Vec<u8>` is a list of integers, not a binary. Use `Bytes` for an owned binary:

```rust
let payload = Bytes::from(vec![0x44, 0x52, 0x45, 0x41, 0x4d]);
```

When a typed BIF, import, or application-environment signature intentionally
uses an integer byte list, say so with `ByteList`:

```rust
fn checksum(values: ByteList) -> u64 {
    values.iter().map(|byte| u64::from(*byte)).sum()
}
```

Those macro-owned signatures reject a direct `Vec<u8>` so a binary/list typo
is caught where the protocol is declared. `ByteList` keeps the proper-list
wire shape and offers the same slice and owned-`Vec` access as `Bytes`.

A derived protocol makes an intentional byte list explicit:

```rust
#[derive(Encode, Decode)]
struct Payload {
    body: Bytes,
    #[term(byte_list)]
    byte_values: Vec<u8>,
}
```

`ByteList` is also available inside a derived protocol. When an existing
protocol type needs to keep `Vec<u8>`, use the field acknowledgement shown
above. Without `#[term(byte_list)]`, deriving `Encode` or `Decode` for a field
that contains `Vec<u8>` reports the binary/list distinction at compile time.
The marker only acknowledges the list shape; it does not provide another
binary codec. Nested forms such as `Option<Vec<u8>>` require the same
acknowledgement.

Read the buffer through `as_slice()`, `AsRef<[u8]>`, or dereferencing. Use
`into_vec()` when the next operation should take ownership of the bytes.
`Bytes` and `ByteList` also implement `Borrow<[u8]>`, so a map or set keyed by
either wrapper can be queried with an existing byte slice:

```rust
use std::collections::HashMap;

use dreamvm_native::codec::Bytes;

let labels = HashMap::from([(Bytes::from(b"ready".to_vec()), "ready")]);
assert_eq!(labels.get(b"ready".as_slice()), Some(&"ready"));
```

Use `String` for an owned UTF-8 binary. Decoding either `Bytes` or `String`
copies the binary into Rust-owned storage. Use `DecodeRef` with `&[u8]` or
`&str` for a borrowed view of a byte-aligned binary. `&str` also validates
UTF-8.

That borrow is an authoring contract, not permission to expose VM storage.
Directly borrowable binary backing is lent only for the lexical call scope.
Packed inline binaries use bounded storage owned by that same scope. An
internal projection that returns an owned temporary buffer does not satisfy
`DecodeRef<'a>` and cannot be used to activate the selected codec adapter.

Encoding a `Bytes` or `String` by reference copies its buffer. The by-value
`Encode::encode_owned` path avoids that preliminary clone, and derived types
and containers preserve the by-value handoff for their fields. DREAM's term
binary uses shared backing storage, so constructing that backing may still
allocate or copy. `encode_owned` is a useful copy reduction, not a promise of
end-to-end zero-copy transport.

The borrowed scalar types `[u8]` and `str` deliberately have no direct `Encode`
implementation. A term must own its data, so make that handoff explicit with
`Bytes`, `String`, `.to_vec()`, or `.to_owned()`. A reference to an already
owned encodable value, such as `&Bytes`, remains encodable through the blanket
`Encode for &T` implementation.

## Decode owned values or borrowed views

`Decode` produces a Rust value that owns what it needs. `DecodeRef<'a>` may
borrow binary data from the input term:

```rust
use dreamvm_native::prelude::*;

#[derive(DecodeRef)]
struct Header<'a> {
    name: &'a str,
    payload: &'a [u8],
    version: u32,
}
```

`TermRef<'a>` itself implements `DecodeRef<'a>`, so a borrowed protocol can
keep one field open without exposing DREAM's internal term representation:

```rust
#[derive(DecodeRef)]
struct Routed<'a> {
    route: &'a str,
    payload: TermRef<'a>,
}
```

The open field is still a borrow of the input term. It cannot outlive that
backing or cross a suspension or thread boundary; call `to_owned()` when either
is required.

Small scalars, tuples, and `Option<T>` implement `DecodeRef` when their contents
do. Owned collections (`Vec`, `HashMap`, and `BTreeMap`), `String`, `Bytes`,
`BigInt`, resources, and iodata use `Decode` instead. In particular, there is
currently no borrowed collection decode such as `Vec<&str>`.

The lifetime comes from the term backing. A slot-backed borrow cannot cross a
suspend point; decode or detach it first. A received message remains valid
while its delivery owns that backing. See
[Environment and suspension](env-and-suspend.md) for the complete rule.

## Keep an arbitrary term

The codec exposes three term-facing types:

- `TermRef<'a>` is a read-only borrowed view. It is `Copy`, but is neither
  `Send` nor `Sync`. It can be compared, sorted, or used as a local map key
  without detaching the value.
- `OwnedTerm` is a detached term that is `Send` and may outlive a call or cross
  a thread boundary.
- `TermBuilder` is the sink used by `Encode`. Derives and native API verbs
  normally create it for you.

Detach a term when you do not know its Rust shape or need to keep it:

```rust
fn keep_for_later(term: TermRef<'_>) -> OwnedTerm {
    term.to_owned()
}

fn round_trip() -> Result<User, ConvError> {
    let stored = OwnedTerm::encode_owned(User {
        id: 1,
        display_name: "Ada".to_owned(),
        avatar: None,
    });
    stored.decode()
}
```

Detaching copies the term structure into independent storage. Shared binary and
resource backing can remain reference-counted rather than copying the payload
bytes or Rust state. `OwnedTerm::borrow()` returns a `TermRef` for inspection or
borrowed decoding.

`TermRef` and `OwnedTerm` equality, ordering, and hashing follow BEAM's exact
term semantics, so either can be a `HashMap`, `HashSet`, or `BTreeMap` key for
as long as its backing remains alive. Integer `1` sorts before float `1.0` and
hashes differently; use `cmp_arith` when those values should compare as
numerically equal. Choose `OwnedTerm` only when the value must survive its
borrow or cross a thread or suspension boundary.

When that retained value is ready for a mailbox, consume it through
`ProcessHandle::send_owned` or `Node::send_owned`. These methods pass its
detached storage directly to the VM instead of encoding and detaching it
again:

```rust,ignore
let retained = OwnedTerm::encode_owned(work_result);
worker.send_owned(retained).await?;
```

The send consumes the owner. Cancelling before ingress or receiving an error
drops the value; success moves it into the queued message. Cloning first is the
explicit way to keep another owner. Binaries and resources keep their
reference-counted backing on a same-VM send.

Some values need a VM to construct them. Fixed atoms and portable terms do not;
dynamic atoms use `Node::intern_atom`, and a fresh reference uses
`Node::make_ref`. The returned `dreamvm_native::process::Ref` retains that VM's
identity provenance, is cloneable across tasks, and implements `Encode`, so it
can be used directly as a correlation tag:

```rust,ignore
let tag = node.make_ref()?;
worker.send(tag).await?;
```

The `Node` supplies the VM ownership explicitly. DREAM does not expose an
ambient term environment or require an intermediate `OwnedTerm`.

## Accept iodata

`IoData` is a decode-only convenience for Erlang and Elixir iodata. It accepts
a binary, a byte list, nested iolists, and a binary improper tail, then flattens
the result into owned bytes:

```rust
use dreamvm_native::codec::IoData;

fn consume(body: IoData) -> Vec<u8> {
    body.into_vec()
}
```

Use `as_slice()`, `AsRef<[u8]>`, or dereferencing when the consumer only needs
to borrow the flattened bytes. `IoData` also supports the borrowed-slice map
and set lookup shown above. When a function accepts iodata and returns one
binary, `into_bytes()` moves the flattened allocation into the binary wrapper:

```rust
use dreamvm_native::codec::{Bytes, IoData};

fn normalize(body: IoData) -> Bytes {
    body.into_bytes()
}
```

Bytes must be in `0..=255`. A non-binary improper tail or any other invalid
element returns a `WrongType` conversion error describing the expected iodata
shape and the value it received. Use `Bytes` when the protocol requires one
binary instead of general iodata.

## Share Rust state with a resource

A resource puts `Send + Sync + 'static` Rust state behind an opaque BEAM term.
Encoding, decoding, or cloning a `Resource<T>` shares one reference-counted
allocation; it does not clone `T`.

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::resources::{Resource, ResourceError, resource};
use std::sync::atomic::{AtomicU64, Ordering};

#[resource(name = "shared_counter")]
struct SharedCounter(AtomicU64);

fn increment(counter: &Resource<SharedCounter>) -> Result<u64, ResourceError> {
    counter
        .with_value(|state| state.0.fetch_add(1, Ordering::Relaxed) + 1)
}

fn make_counter_term() -> OwnedTerm {
    let counter = Resource::new(SharedCounter(AtomicU64::new(0)));
    OwnedTerm::encode(&counter)
}
```

`#[resource]` implements the type registration and host-process-wide
live-instance counter. Create a registered resource with `Resource::new`. A
type that implements `OnOwnerDown` can bind its cleanup hook to the current
BEAM process explicitly.

The resource name is a diagnostic label. If two linked Rust types choose the
same name, their live counts are added; it does not make the types mutually
decodable.

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::resources::{
    OnOwnerDown, Resource, ResourceOwner, ResourceOwnerError, resource,
};

#[resource(name = "session")]
struct Session;

impl OnOwnerDown for Session {
    fn on_owner_down(&self, _owner: &Pid) {
        // Release state associated with the process here.
    }
}

fn open_session_from_bif() -> Result<Resource<Session>, ResourceOwnerError> {
    let owner = ResourceOwner::current()?;
    Resource::new_owned(Session, &owner)
}
```

`ResourceOwner` carries both the pid and its VM scope. Capture it in a
synchronous BIF or intercepted native call, then move it into async work if
construction finishes later. Capture fails outside an interpreter process
slot. Native async, thread, and fiber bodies instead clone the capability from
`ctx.resource_owner()` or `fiber.resource_owner()`. Registration fails if the
process exits or its VM stops after capture. None of these cases silently
creates an untracked resource. Use `track_owner(&new_owner)` for an explicit
ownership handoff.

Use `with_value` or `with_value_mut` to access the state. They hold the
resource's mutex while the closure runs, so do not block or re-enter the same
resource from that closure. `close` borrows the handle, drops the state once,
and makes every shared handle observe the closed state. The handle remains
available as a tombstone for `is_closed` or fallible access. Decoding as the
wrong `Resource<T>` type returns a conversion error.

Resources are local handles, not serialized values. ETF encoding and Erlang
distribution reject resource terms. Send portable data or a pid/reference
protocol when another node needs to interact with the resource.

A synchronous `#[bif]` can name `Resource<T>` directly in its arguments and
return type. The macro decodes and encodes the opaque handle without exposing
its raw term representation. The
[native extension example](../../../examples/native-extension) passes one
resource through several BEAM calls and reads the shared Rust state each time.

## Conversion failures

Rust-facing decode operations return `ConvError`. Its display text is meant to
be useful on its own:

```text
at profile.age: expected integer, got binary (3 bytes)
```

Derived structs, enums, lists, tuples, and maps retain field or element context
as decoding descends. `error.path()` returns display text such as
`profile.rows[2][value]`. Code can match `error.path_segments()` as a slice of
`ConvErrorPathSegment::Field`, `Index`, `MapKey`, and `MapValue` values without
parsing that string. Use `error.kind()` to distinguish the reason:

- `WrongType` carries the expected and received term shapes.
- `IntRange` names the Rust integer type that could not hold the value.
- `Utf8` carries the first invalid byte offset.
- `MissingKey` names an absent required field.
- `UnknownVariant` carries the accepted variants and received tag or shape.
- `NonAtomKey` describes the offending key in a derived map shape.
- `ImproperList` describes the non-list tail.

Match the kind and path in protocol tests when the distinction matters:

```rust
use dreamvm_native::codec::{ConvError, ConvErrorKind, ConvErrorPathSegment};

fn is_missing_display_name(error: &ConvError) -> bool {
    matches!(
        error.kind(),
        ConvErrorKind::MissingKey { key: "display_name" }
    ) && matches!(
        error.path_segments(),
        [ConvErrorPathSegment::Field("profile"),
         ConvErrorPathSegment::Field("display_name")]
    )
}
```

At a BIF boundary, all conversion failures become `error:badarg`, matching the
ordinary BEAM contract for an invalid native argument.

## Atom safety

Decoding does not intern atoms from input. Derived field names and enum tags
come from the Rust type, and incoming atoms are compared with those fixed
names. An unknown tag returns `ConvErrorKind::UnknownVariant` rather than
growing the VM atom table.

Decoding an arbitrary `Atom` clones the identity already present in the term;
it does not create an atom from a string or binary.

For construction, use `atom("tag")` from the prelude when the name is fixed in
the program. The function accepts only static names and returns the canonical
`Atom` identity. A host task creates a runtime-selected name with
`Node::intern_atom`; a `#[bif]` body uses `EnvOps::intern_atom`. Both dynamic
paths apply the owning VM's atom limit. The host path returns
`AtomInternError::VmStopped` when a retained node no longer has a running VM;
`AtomInternError::Rejected` keeps the underlying `AtomTableError` inspectable.

## Where to go next

- [Messaging](messaging.md) adds typed requests, replies, and open-mailbox
  handling to these protocol types.
- [Where Rust code runs](process-homes.md) explains which process home should decode
  a message.
- [Coming from Rust](../../guides/coming-from-rust.md) puts terms, processes, and failure
  handling together.
