# `erly-source`

**Layer:** 2 (lossless source CSTs and documentation extraction)

## Purpose and ownership

`erly-source` isolates C-backed `tree-sitter` grammars (`tree-sitter-erlang`, `tree-sitter-elixir`, `tree-sitter-gleam`) and `rowan` lossless concrete syntax trees, Elixir quoted-AST source projection, and EEP-48 / ExDoc documentation rendering.

## Boundaries

- **In scope:** Fault-tolerant source parsing for incomplete or untrusted `.erl`, `.hrl`, `.ex`, `.exs`, and `.gleam` files and documentation rendering.
- **Out of scope:** `.beam`-backed metadata analysis (`erly-syntax`), keeping the DREAM runtime and `dreamvm check --specs` 100% free of C `tree-sitter` dependencies.

## Testing

Lossless source round-trip tests and differential quoting/doc oracles against pinned OTP and Elixir.
