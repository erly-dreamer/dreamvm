# erly-source

Build a Rust editor command that can read an unfinished Erlang module and
still preserve the author's comments and spacing. erly-source parses
Erlang, Elixir, and Gleam text without loading code into a BEAM VM.

The result includes a concrete syntax tree. That means punctuation and
whitespace survive alongside declarations, so a tool can change one
part of a file and leave the rest as the author wrote it.

## Quick start

Add `erly-source` to your `Cargo.toml`.

```toml
[dependencies]
erly-source = "0.1"
```

Parse a small Erlang module and recover the text from the tree.

```rust
use erly_source::{Language, SyntaxNode, parse};

fn main() {
    let source = "-module(inventory).\n\n% Count each item.\ncount() -> 1.\n";
    let parsed = parse(Language::Erlang, source);
    assert!(parsed.errors.is_empty());

    let root = SyntaxNode::new_root(parsed.green);
    assert_eq!(root.text().to_string(), source);
}
```

The blank line and comment made the round trip through the tree. When
someone edits the file into an incomplete state, the parse result also
carries the locations where the grammar had to recover.

## Parse an editor buffer

- `Language` selects the grammar. The default build includes Erlang.
  Enable `elixir` or `gleam` to parse either of those languages.
- `ParsedSource` contains the tree-sitter tree and a lossless Rowan tree.
  Use `parse_with_options` to reuse a previous, edited tree.
- `ParseError` gives a byte range for each recovery site. `LineMap`
  converts byte positions into lines and columns for diagnostics.
- The `exdoc` feature adds Elixir documentation extraction and enables
  the Elixir grammar.

The Rust crate forbids unsafe code and accepts a string without file I/O.
Its tree-sitter parser and language grammars compile C code, so building
this crate requires a C toolchain.

Licensed under `Apache-2.0`.
