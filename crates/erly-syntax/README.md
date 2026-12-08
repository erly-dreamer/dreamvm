# erly-syntax

A Rust documentation tool can recover a module declaration or function
specification from compiler metadata, even if it has no source checkout.
erly-syntax reads the structures BEAM compilers leave behind without
running their code or linking a VM.

Erlang calls one top-level declaration a *form*. The compiler records it
as a tagged tuple, with a source position and the pieces of the declaration.

## Quick start

Add `erly-syntax` to your `Cargo.toml`.

```toml
[dependencies]
erly-syntax = "0.1"
```

Read the abstract form for a module declaration and print it as Erlang.

```rust
use erly_syntax::erl_ast::{Atom, Term};
use erly_syntax::{parse_form, print_form};

fn main() {
    let form = Term::Tuple(vec![
        Term::Atom(Atom::known("attribute")),
        Term::SmallInteger(1),
        Term::Atom(Atom::known("module")),
        Term::Atom(Atom::known("inventory")),
    ]);
    let declaration = parse_form(form).unwrap();
    assert_eq!(print_form(&declaration).trim_end(), "-module(inventory).");
}
```

The module name came from the compiler's tuple. Once it's parsed, a tool
can work with a declaration and render it again without guessing which
tuple field holds the name.

## Find the compiler format

- The default `erlang` feature covers `erl_ast`, the `core_erlang`
  intermediate representation, rewrites, specs, behaviours, EDoc comments,
  and supervisor child specifications.
- `elixir` reads Elixir's `Dbgi` debug information and typespecs. Enable
  `gleam` to read and write module interfaces in Gleam's `.cache` files.
- `beam-diff` compares compiled modules structurally. The always-available
  `dialect` module renders names and terms in Erlang, Elixir, or Gleam syntax.

The parsers are pure Rust, forbid unsafe code, and take their input from
the caller. For the concrete tree of a source file, including its original
spacing, use erly-source.

Licensed under `Apache-2.0`.
