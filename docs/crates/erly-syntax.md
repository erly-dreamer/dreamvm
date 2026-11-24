# `erly-syntax`

**Layer:** 2 (sans-I/O BEAM ASTs, specs, behaviours, and structural diff)

## Purpose and ownership

`erly-syntax` provides pure-Rust, C-free representations and parsers for Erlang abstract forms (`erl_parse` / `Dbgi`), Core Erlang, AST rewrites, `-spec` and `-type` declarations, EDoc tags, OTP childspecs and behaviour callbacks, Elixir `Dbgi` and `@spec` chunks, Gleam `.cache` module interfaces, and structural `.beam` diffing.

## Boundaries

- **In scope:** Deterministic, filesystem-free syntax and metadata analysis over `.beam` debug chunks and Erlang/Core Erlang forms.
- **Out of scope:** Lossless source-file CST parsing via C `tree-sitter` grammars (`erly-source`) and set-theoretic subtyping (`erly-types`).

## Testing

Differential AST, spec, Elixir `Dbgi`, and Gleam `.cache` oracle suites against the `mise.toml`-pinned Erlang, Elixir, and Gleam toolchains.
