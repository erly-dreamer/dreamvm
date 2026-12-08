# erly-types-stdlib

Give a Rust code browser type information for calls into Erlang's
standard library. erly-types-stdlib supplies function signatures and
named type definitions without starting a VM or reading an OTP
installation at run time.

Erlang identifies an export by module, function name, and arity (argument
count). A signature describes the argument and result types for one or
more clauses of that export.

## Quick start

Add `erly-types-stdlib` to your `Cargo.toml`.

```toml
[dependencies]
erly-types-stdlib = "0.1"
```

Look up the specification for reversing a list.

```rust
use erly_types_stdlib::{Mfa, build_signature, fresh_ctx};

fn main() {
    let ctx = fresh_ctx();
    let reverse: Mfa = "lists:reverse/1".parse().unwrap();
    let signature = build_signature(&ctx, &reverse).unwrap();

    assert_eq!(signature.clauses.len(), 1);
    assert_eq!(signature.clauses[0].args.len(), 1);
}
```

The lookup selected the one-argument form of `reverse`. Its clause
relates the element type of the input list to the element type of the
result, information a tooltip can retain even before it knows the element type.

## Use the corpus in an analysis

- `fresh_ctx` gives you a type context with standard-library type bodies
  already registered. Use `register_stdlib_types` to populate an existing
  `TypeCtx` instead.
- `build_signature` constructs a `Signature` in your context and returns
  `None` if the corpus has no entry for the requested function.
- `signature` looks up the builder itself. `Signature` and `SigClause`
  expose the clauses a checker can inspect.
- The optional `beam-check` feature adds checks against compiled modules.

The corpus is pure Rust and forbids unsafe code. Lookup works in memory,
so successive queries in an editor can share the same type context.

Licensed under `Apache-2.0`.
