# erly-symbols

Build a Rust tool that can name the same function in a crash report and a
trace. erly-symbols gives those names a shared type, so you can use them
as lookup keys across files without running a VM.

On the BEAM, a function is identified by its module, name, and number of
arguments (its *arity*). Erlang writes that identity as `lists:reverse/1`.

## Quick start

Add `erly-symbols` to your `Cargo.toml`.

```toml
[dependencies]
erly-symbols = "0.1"
```

Turn a function label from a report into its three parts.

```rust
use erly_symbols::Mfa;

fn main() {
    let function: Mfa = "lists:reverse/1".parse().unwrap();
    assert_eq!(function.module.as_str(), "lists");
    assert_eq!(function.function.as_str(), "reverse");
    assert_eq!(function.arity, 1);
    assert_eq!(function.to_string(), "lists:reverse/1");
}
```

You can group samples by module or keep separate totals for functions
with different arities. Formatting the value gives you a label an Erlang
developer can use directly.

## Names and identities

- `Atom` holds a named constant such as `ok`. Parse input from a user with
  `Atom::from_utf8`, or use `Atom::known` for a known-valid literal.
- `NodeName` splits a distributed node's `name@host` into its parts.
  `Pid`, `Port`, and `Ref` carry the identity of a process, port, or reference.
- `ModuleRef`, `FunctionRef`, and `TypeRef` represent references used by
  language tools. The `term_hash` module supplies portable term hashing.

The crate is pure Rust, forbids unsafe code, and performs no I/O. Disable
the default `std` feature for a `no_std` build with allocation. Enable
`serde` when you need to serialize identities in your own formats.

Licensed under `Apache-2.0`.
