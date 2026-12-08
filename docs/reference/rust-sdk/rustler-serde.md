# Use Serde values in a Rustler-compatible NIF

A native implemented function (NIF) lets BEAM code call Rust. If your Rust
type already implements Serde's traits, Rustler can translate it to and from
the terms your Erlang or Elixir caller receives.

- [Look up the BEAM shape of a Rust value](#shape-mapping).
- [Match an Elixir struct's module and field names](#name-structs-the-way-elixir-names-them).
- [Borrow text and bytes for one call](#borrow-incoming-text-and-bytes-inside-the-call).
- [Handle conversion failures](#error-surface).
- [Check the execution context](#execution-contexts) or [use the serializer and deserializer directly](#serializer-and-deserializer-types).

Enable Rustler's `serde` feature in your native crate, then wrap the
argument or result in `SerdeTerm`.

```toml
[dependencies]
rustler = { version = "=0.37.4", features = ["serde"] }
serde = { version = "1", features = ["derive"] }
```

```rust
use rustler::SerdeTerm;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct Reading {
    sensor: String,
    value: i64,
}

#[rustler::nif]
fn double(SerdeTerm(mut reading): SerdeTerm<Reading>) -> SerdeTerm<Reading> {
    reading.value = reading.value.saturating_mul(2);
    SerdeTerm(reading)
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

The same source uses Rustler 0.37.4 on stock BEAM and DREAM's shim in an
assembled executable. `SerdeTerm<T>` is the NIF-signature wrapper;
`rustler::serde::from_term` and `to_term` expose the same conversion as a
fallible operation when the function handles errors directly.

## Shape mapping

Serde describes a Rust data model. Rustler's serializer gives each part of
that model a BEAM representation:

| Rust/Serde shape | BEAM shape |
| --- | --- |
| booleans and numbers | booleans and numbers |
| `String`, `&str`, or Serde bytes | binary |
| `Option<T>` | the encoded `T`, or `nil` |
| sequence | list |
| tuple | tuple |
| map | map |
| named struct | map with a `__struct__` entry |
| unit enum variant | atom when it already exists, otherwise binary |
| enum variant with data | tagged tuple or struct-shaped map |

Characters are the one less-obvious scalar: a Rust `char` becomes a one-item
list containing its Unicode codepoint. Unit and unit structs become `nil`.
Non-finite `f64` values return `rustler::serde::Error::NonFiniteFloat`; BEAM
does not have an ordinary float term for NaN or infinity.

When `SerdeTerm<f64>` is the NIF's return type, it unwraps `NonFiniteFloat`, so
a NaN or infinity raises `nif_panicked`. Serde delegates `f32` directly to
Rustler's ordinary float encoder instead; OTP's `enif_make_double` rejects the
same values by raising `badarg`. DREAM preserves this `f32`/`f64` split because
existing Rustler callers can observe it. Prefer fallible `to_term` when
application code needs a uniform error policy.

For the full shape table, including newtype and tuple variants, see the
`rustler::serde` module documentation with the `serde` feature enabled.

Decoding keeps two Rustler naming rules that can surprise a new type. The
atoms `ok` and `error` decode as the Rust names `Ok` and `Err` wherever a
variant or struct field name is expected. That lets `Result` round-trip, but a
variant or field that Serde names `ok` or `error`, for example through
`#[serde(rename_all = "snake_case")]`, does not decode. An empty tuple variant
such as `Empty()` encodes as the one-element tuple `{Empty}`, which the decoder
does not accept as any enum shape. A map with duplicate keys, which a custom
`Serialize` implementation can produce, returns `rustler::serde::Error::InvalidMap`
rather than keeping either value.

## Name structs the way Elixir names them

Serde knows a Rust type's Rust name, while an Elixir struct carries its full
module atom. Rename the serialized struct when those names differ:

```rust
# use serde::{Deserialize, Serialize};
#[derive(Deserialize, Serialize)]
#[serde(rename = "Elixir.MyApp.Reading")]
struct Reading {
    sensor: String,
    value: i64,
}
# fn main() {}
```

Apply the same rule to enum variants that stand for Elixir record or struct
names. Rust `Result::Ok(value)` and `Result::Err(error)` are special-cased to
the `{ok, value}` and `{error, error}` tagged tuples.

Rustler never creates an atom merely because arbitrary serialized text looks
like a name. A struct name, field name, or enum tag is encoded as an existing
atom when that atom is already present in the VM; otherwise it is encoded as a
binary. This prevents unbounded input from growing the permanent atom table. In
normal Elixir applications the module and field atoms exist because the calling
module is loaded, though callers should reason from the term shape rather than
assuming every name is an atom.

## Borrow incoming text and bytes inside the call

Deserializing `&str` or a Serde visitor that requests borrowed bytes returns a
view into the incoming binary tied to the normal NIF call:

```rust
#[rustler::nif]
fn text_length(term: rustler::Term<'_>) -> rustler::NifResult<usize> {
    let text: &str = rustler::serde::from_term(term)?;
    Ok(text.len())
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

Use `String` or `Vec<u8>` when the value must be retained. A `Vec<u8>` uses
Serde's sequence representation unless a byte-oriented Serde adapter asks for
bytes explicitly.

Names are not borrowed. As in Rustler, an atom decoded as text, an enum
variant name, and a struct field name reach a Serde visitor as an owned
`String` through `visit_string`. Serde forwards that event to `visit_str` by
default, so derived types and visitors that implement `visit_str` work
unchanged; a hand-written visitor that only overrides `visit_borrowed_str`
does not see names. A `deserialize_identifier` request accepts a binary or an
integer, and an atom there returns `rustler::serde::Error::ExpectedBinary`.

## Error surface

The direct functions preserve the detailed Rustler 0.37.4 error enum:

```rust
# use serde::{Deserialize, Serialize};
# #[derive(Deserialize, Serialize)]
# struct Reading { sensor: String, value: i64 }
# fn convert<'a>(
#     env: rustler::Env<'a>,
#     term: rustler::Term<'a>,
# ) -> Result<rustler::Term<'a>, rustler::serde::Error> {
let decoded: Reading = rustler::serde::from_term(term)?;
let encoded = rustler::serde::to_term(env, decoded)?;
# Ok(encoded)
# }
# fn main() {}
```

`SerdeTerm` matches upstream's convenience contract: encoding unwraps
serialization errors, and decoding panics with `invalid conversion` when the
term does not match. The normal NIF panic boundary contains that panic as
`nif_panicked`, while `from_term` and `to_term` let callers return a structured
error instead.

OTP records the `f32` rejection as a pending exception. Discarding the encoded
term does not clear it: returning an ordinary term still raises `badarg`.
Raising an explicit exception afterward replaces the pending `badarg`, as it
does in ERTS. A load callback has a boolean/panic contract, so a discarded
non-finite encode does not by itself veto a callback that returns `true`.

## Execution contexts

Serde conversion is supported in ordinary, dirty, and initialization
Rustler-compatible `Env`s:

- **Dirty NIFs** run on a worker thread. Their arguments and results follow
  the same shape mapping as an ordinary NIF, including structs and enums
  whose names use atoms from the calling VM.
- **Module-load callbacks** can call `from_term` and `to_term` on the
  initialization `Env` passed to `init!(..., load = callback)`, including shapes
  whose Serde representation contains atoms such as `Result`, named structs, and
  enums. The callback runs with the identity of the process that called
  `load_nif/2`. As in any NIF context, creating atoms is permanent VM state, so keep
  unbounded or untrusted names out of Serde field and variant vocabulary.

## Serializer and deserializer types

`rustler::serde::Serializer` implements `serde::Serializer` over a call-scoped
`Env`, and `rustler::serde::Deserializer` implements `serde::Deserializer`
over a call-scoped `Term`. The public module also exports its `Error`, the two
conversion functions, and `rustler::serde::atoms`. These match the high-level
paths exposed by Rustler 0.37.4 without exposing the C NIF ABI or extending
term lifetimes beyond their owning call.
