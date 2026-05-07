# rizer

A composable toolbox of Rust crates for working with the BEAM and
BEAM-based languages (Erlang, Elixir, Gleam).

This is a deliberately small ecosystem of focused crates: BEAM file
formats, the Erlang distribution protocol, project introspection,
identity types, source trees, type lattices, hot code reload safety,
cluster observability, and analysis primitives. Each crate is meant
to stand on its own, compose cleanly with the others, and be ready
to reach for in production-like scenarios.

See `docs/README.md` for navigation,
`docs/stewardship/README.md` for goals and non-goals, and
`docs/design/00-overview.md` for the planned tier map.

## Status

Pre-1.0. No backwards-compatibility commitments. No publication to
crates.io until a real second consumer exists.

## Sister project

Many of the disciplines here were forged in `diarizer`
(`~/projects/diarizer`), a static analyzer for the BEAM languages.
The two repos are not coupled; code may be borrowed in either
direction, but they are free to diverge.
