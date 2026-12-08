# erly-etf

Read the bytes an Erlang application wrote with `term_to_binary/1`, or
send it a value it can read with `binary_to_term/1`. erly-etf lets a Rust
queue consumer or log inspector do both without linking a VM.

External Term Format (ETF) preserves Erlang values such as tuples and
atoms. An atom is a named constant, so a Rust reader can distinguish the
status `ok` from the text string `"ok"`.

## Quick start

Add `erly-etf` to your `Cargo.toml`.

```toml
[dependencies]
erly-etf = "0.1"
```

Encode the Erlang reply `{ok, 42}` and read it back.

```rust
use erly_etf::{Atom, Term, decode_with_prefix, encode_with_prefix};

fn main() {
    let reply = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(42)]);
    let bytes = encode_with_prefix(&reply);
    assert_eq!(bytes[0], 131);
    assert_eq!(decode_with_prefix(&bytes).unwrap(), reply);
}
```

The first byte identifies the external format. The decoded tuple keeps
both its atom tag and its integer, so an Erlang consumer can match this
reply with the same pattern it uses for a local value.

## Working with payloads

- `Term` represents the decoded value. Borrow its contents to inspect
  them, or take ownership of a binary payload with `into_binary`.
- `term_to_i64` and `term_to_u64` read a number across ETF integer
  encodings, including wider encodings of small values.
- `decode_term` reads a term body and returns the unread tail. Use the
  `visitor` module when you want callbacks without building a term tree.
- The optional `consult` feature parses Erlang term text. The `packet`
  feature adds the packet formats understood by `erlang:decode_packet/3`.

The codec is pure Rust, forbids unsafe code, and performs no I/O. The
default `std` feature includes decoding of compressed term payloads.

Licensed under `Apache-2.0`.
