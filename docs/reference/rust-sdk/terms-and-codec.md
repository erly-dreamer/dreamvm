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
A non-atom key is rejected because derived field names are atoms. A derive also rejects two fields that resolve to the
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
by default. Tagged tuple decoding requires the exact tag and arity, which are
checked before decoding the fields.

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

`i128`, `u128` and `BigInt` support encoding; the built-in integer decoders
target the machine types listed above. `BTreeMap` has no built-in codec.

BEAM floats are 64-bit. Decoding into `f32` uses Rust's ordinary lossy
narrowing conversion, including infinity for values outside the `f32` range.
Use `f64` when that is not acceptable.

A bare `Option<T>` uses the `nil` atom. An optional field in a derived map is
different: `None` means that the key is absent. `Some(atom("nil"))` and
`None` have the same bare wire shape, so avoid that combination when the
difference matters. The empty list is distinct from the atom: for example,
`Some(Vec::<u64>::new())` decodes from and encodes to `[]`.

Rust's unit value `()` uses the empty tuple `{}`, matching Rustler. It is not
the atom `nil` and does not stand for an application-level `:ok`; use a fixed
atom or protocol enum when that is the intended reply.

`Vec<T>` accepts only proper lists and rejects an improper tail. Collection
map keys are ordinary codec values supported by their Rust codec; the atom-key
rule applies only to derived structs and named enum payloads.

## Binary data and copies

`Vec<u8>` is a list of integers, not a binary. Use `Bytes` for an owned binary:

```rust
let payload = Bytes::from(vec![0x44, 0x52, 0x45, 0x41, 0x4d]);
```

An intentional byte list uses `Vec<u8>`. Derived protocol fields acknowledge
that shape with `#[term(byte_list)]`:

```rust
#[derive(Encode, Decode)]
struct Payload {
    body: Bytes,
    #[term(byte_list)]
    byte_values: Vec<u8>,
}
```

Use the field acknowledgement shown above for `Vec<u8>`. Without `#[term(byte_list)]`, deriving `Encode` or `Decode` for a field
that contains `Vec<u8>` reports the binary/list distinction at compile time.
The marker only acknowledges the list shape; it does not provide another
binary codec. Nested forms such as `Option<Vec<u8>>` require the same
acknowledgement.

Typed import signatures reject bare `Vec<u8>` to catch binary/list mistakes.
Use an acknowledged protocol field or the explicit owned-value call interface
when a BEAM function requires an integer byte list.

Read `Bytes` through `as_slice()` or dereferencing. Use `into_vec()` to take
ownership. `Bytes` implements `Borrow<[u8]>`, so a map or set keyed by it can
be queried with an existing byte slice:

```rust
use std::collections::HashMap;

use dreamvm_native::codec::Bytes;

let labels = HashMap::from([(Bytes::from(b"ready".to_vec()), "ready")]);
assert_eq!(labels.get(b"ready".as_slice()), Some(&"ready"));
```

Use `String` for an owned UTF-8 binary. Decoding `Bytes` or `String` produces
Rust-owned storage. `Decode` returns owned values; borrowed string, slice, and
term-view derives are not part of the native codec surface.

Encoding stages a destination-neutral recipe. The destination scheduler
installs it under its own heap and root authority. Moving a Rust value into a
call or send retains it until that admission; this does not promise that its
payload avoids copying during encoding or installation.

## Keep an arbitrary term

`OwnedTerm` retains an immutable value whose shape you do not need to decode.
It can outlive a call or cross a thread boundary. Clone it explicitly when you
need to retain a value while handing another owner to a runtime operation.
Same-VM binary and resource backing can remain shared.

Typed replies and messages normally use `Decode` to produce application
values. An owned BEAM result can instead be obtained with
`Node::eval_terms_blocking`, or its asynchronous `Node::eval_terms`
counterpart. These APIs retain the result's exact VM provenance. `OwnedTerm`
also implements `Decode`, so a derived protocol can keep an open payload
beside typed fields:

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::resources::Resource;

// Session is a registered resource type in this VM.
#[derive(Encode, Decode)]
#[term(tuple)]
struct Job {
    id: u64,
    session: Resource<Session>,
    payload: OwnedTerm,
}
```

The decoder reads the tuple or map structure it needs and retains the exact
source for `Resource<T>` and `OwnedTerm` fields. Opaque payloads can contain
maps, funs, binaries, resources, or any other owned term. This is local
in-VM ownership, not portable ETF serialization of a native resource. A
resource still must belong to the destination VM when encoded.

Retaining a field keeps its original immutable backing. A small compound
opaque field can therefore keep a large sibling binary or resource alive
until the last retained field is dropped. Inline values such as small
integers and atoms are portable and do not keep that backing alive. Decoding
does not copy every selected field to release unrelated siblings sooner; use
an explicit bounded copy only when an application needs that lifetime
tradeoff. `OwnedTerm` is not a process heap view.

Consume a retained value through `ProcessHandle::send_owned` or
`Node::send_owned`. Cancellation before ingress or a rejected send retires the
submitted owner; a successful send transfers it into queued work. Keep a clone
only when the application needs another owner.

For a manual codec, `Encode::encode` stages values through
`EncodeContext` and returns `BuiltTerm`. A custom `Decode` implementation
advances a `DecodeCursor` over the exact source under the runtime's work
budget. It can retain the current `OwnedTerm` or skip an unknown subtree
without decoding its descendants. `TermDocument` remains available when an
application explicitly needs a portable, source-free host representation.
Derives and native API verbs normally handle these mechanisms for application
code.

Dynamic atoms use `Node::intern_atom`, and fresh references use
`Node::make_ref`. A returned reference retains its VM identity and implements
`Encode`, so it can be a correlation tag:

```rust,ignore
let tag = node.make_ref()?;
worker.send(tag).await?;
```

The `Node` supplies VM ownership explicitly. There is no ambient term
construction environment.

The native codec currently has no `IoData` or `ByteList` wrapper. Normalize
mixed iodata in BEAM before requesting a `Bytes` result, or use an explicitly
modeled protocol. This does not limit ordinary BEAM iodata operations.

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

fn make_counter() -> Resource<SharedCounter> {
    Resource::new(SharedCounter(AtomicU64::new(0)))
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

Typed decoding supports `Resource<T>` at the root or nested inside derived
structs, lists, maps, and tuples. An opaque `OwnedTerm` field
can retain nested resource terms without projecting their Rust type. Lexical
native BIFs project arguments through
`BifArgs` and `NativeCall`; they do not generate typed Rust argument conversion.
See [Native functions](native-functions.md).

## Conversion failures

Typed decode failures contain `ConvError`, whose display reports a compact
expected/observed mismatch, for example:

```text
expected map, observed binary
```

The current type has no public error-kind or nested path API. The expected and
observed strings are private; do not parse display text as a stable protocol.
Use the owning operation's error enum to distinguish conversion from dispatch,
VM shutdown or a BEAM exception.

For explicit decoding, `OwnedDecodeSession<T>` retains the exact source across
pending, capacity and failure outcomes. Its synchronous `drive` helper returns
`(OwnedTerm, T)` on success or `(OwnedTerm, OwnedDecodeRejection)` on failure,
so the caller can inspect or decode the same result without replaying BEAM
code. The helper drives bounded steps synchronously; it does not yield the
host thread. Typed call, eval, Fiber, and import errors retain the exact failed
result in their `source` field. A caller can inspect or try a different
decoder without repeating an effectful operation.

Rustler-compatible NIF argument decode failures become `error:badarg`.
DREAM-native lexical functions validate projected arguments and select their
exception through the call context; see [Native functions](native-functions.md).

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
