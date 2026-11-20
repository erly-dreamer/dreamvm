# Use Serde values in a Rustler-compatible NIF

Rust types that already implement Serde can cross DREAM's Rustler boundary
without a second hand-written `Encoder` and `Decoder`. Enable Rustler's
`serde` feature and wrap the argument or result in `SerdeTerm`:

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
    reading.value *= 2;
    SerdeTerm(reading)
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

The same source uses Rustler 0.37.4 on stock BEAM and DREAM's shim in an
assembled executable. `SerdeTerm<T>` is the convenient NIF-signature form;
`rustler::serde::from_term` and `to_term` expose the same conversion as a
fallible operation when the function needs to handle an error itself.

## Read the common shapes first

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

There is one upstream edge worth knowing when the convenient wrapper is the
NIF's return type. `SerdeTerm<f64>` unwraps that `NonFiniteFloat` error, so a
NaN or infinity raises `nif_panicked`. Serde delegates `f32` directly to
Rustler's ordinary float encoder instead; OTP's `enif_make_double` rejects the
same values by raising `badarg`. DREAM preserves that seemingly asymmetric
`f32`/`f64` behavior because existing Rustler callers can observe it. Prefer
fallible `to_term` when application code wants to choose its own error policy.

The complete source-compatible table, including newtype and tuple variants,
is in [`rustler::serde` rustdoc](../../../crates/dreamvm-rustler-shim/src/core_rustler/serde_impl.rs).

The fallible conversion functions also work inside a module load callback for
shapes that do not need atom creation or lookup, such as strings and numeric
containers. That environment has a private term arena and reference mint, but
deliberately no fabricated process or atom authority. Encoding `None`, unit,
or named struct/enum shapes therefore remains unavailable there; use an
ordinary NIF call when conversion needs to admit atom names. Dirty NIFs use the
full call conversion surface inside their worker-local arena, borrowing the
exact VM only when atom admission or existing lookup is required.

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
the familiar `{ok, value}` and `{error, error}` tagged tuples.

Rustler never creates an atom merely because arbitrary serialized text looks
like a name. A struct name, field name, or enum tag is encoded as an existing
atom when that atom is already present in the VM; otherwise it is encoded as a
binary. This avoids turning unbounded input into permanent atoms. In normal
Elixir applications the module and field atoms normally exist because the
calling module is loaded, but code should reason from the term shape rather
than assuming every name is an atom.

## Borrow incoming text and bytes only inside the call

Deserializing `&str` or a Serde visitor that requests borrowed bytes returns a
view into the incoming binary. It avoids a copy, and Rust ties the view to the
normal NIF call:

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

## Choose the error surface deliberately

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

`SerdeTerm` intentionally matches upstream's convenience contract: encoding
unwraps serialization errors, and decoding panics with `invalid conversion`
when the term does not match. The normal NIF panic boundary contains that
panic as `nif_panicked`, but the direct functions are preferable when callers
need a more specific failure policy. The stock-BEAM/shim corpus exercises the
actual generated NIF boundary for all three non-finite values at both float
widths, rather than inferring behavior from the serializer alone.

OTP records the `f32` rejection as a pending exception. Discarding the encoded
term does not clear it: returning an ordinary term still raises `badarg`.
Raising an explicit exception afterward replaces the pending `badarg`, as it
does in ERTS. A load callback has a different bool/panic contract, so a
discarded non-finite encode does not by itself veto a callback that returns
`true`.

## Know the current execution boundary

Serde conversion is supported in ordinary, dirty, and initialization
Rustler-compatible Envs. Dirty calls detach argv and run conversion in a
worker-local term arena, so strings, numbers, binaries, atom-bearing
structs/enums, and containers work normally. Atom creation and existing lookup
borrow a call-bounded capability for the selected VM; no ambient VM or process
table enters the worker.

The direct `from_term` and `to_term` functions can use the initialization
`Env` passed to a Rustler load callback, including shapes whose Serde
representation contains atoms such as `Result`, named structs, and enums. OTP
binds this callback to the real process that called `load_nif/2`; DREAM gives
the private initialization arena a narrow view of that caller and VM rather
than fabricating an identity. The stock/shim check covers an atom-bearing
`Result` round trip during load. As in any NIF context, creating atoms is
permanent VM state, so keep unbounded or untrusted names out of Serde field and
variant vocabulary.

## If you need the machinery

`rustler::serde::Serializer` implements `serde::Serializer` over a call-scoped
`Env`, and `rustler::serde::Deserializer` implements `serde::Deserializer`
over a call-scoped `Term`. The public module also exports its `Error`, the two
conversion functions, and `rustler::serde::atoms`. These are the same
high-level paths exposed by Rustler 0.37.4; they do not expose the raw C NIF
ABI or make terms portable beyond their owning call.
