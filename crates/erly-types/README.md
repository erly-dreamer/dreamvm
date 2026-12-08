# erly-types

Check whether a value described by one BEAM type can fit another, all
inside a Rust program. erly-types lets a linter compare types, or an
editor narrow the possibilities at a branch, without executing a module
or depending on a VM.

Here a type denotes a set of possible values. Erlang's `ok` is an atom
(a named constant), so it can belong to a union alongside integers
without itself being a number.

## Quick start

Add `erly-types` to your `Cargo.toml`.

```toml
[dependencies]
erly-types = "0.1"
```

Ask which values can satisfy two descriptions at once.

```rust
use erly_types::{Atom, TypeCtx, ops};

fn main() {
    let ctx = TypeCtx::new();
    let ok = ctx.atom_lit(Atom::known("ok"));
    let count = ctx.integer();
    let reply = ctx.union(vec![ok, count]);

    assert!(ops::is_subtype(&ctx, ok, reply));
    assert!(ops::is_subtype(&ctx, count, reply));
    assert!(ops::is_empty(&ctx, ops::inf(&ctx, ok, count)));
}
```

Both alternatives fit the reply, but their intersection is empty.
A checker can use that last fact to explain why an integer guard can
never succeed in a branch where the value is already known to be `ok`.

## Build and compare types

- `TypeCtx` owns the types for an analysis. Keep the `Type` handles
  with the context that produced them when composing new types.
- `IntRange` and `IntBound` describe bounded integer sets.
  `ops::sup`, `ops::inf`, and `ops::negate` form unions, intersections,
  and complements.
- `render` produces a readable type for diagnostics. Enable `spec-lower`
  to translate parsed Erlang type specifications into this representation.

The type operations are pure Rust and the crate forbids unsafe code.
Pair it with erly-types-stdlib if you want to check calls against known
OTP library signatures in the same context.

Licensed under `Apache-2.0`.
