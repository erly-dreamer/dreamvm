# rizer-relup test fixtures

ETF-encoded `.relup` terms for the real-fixture round-trip tests.

## Contents

- `relup_fixtures.toml` -- the fixture corpus, committed and regenerated
  via `cargo xtask gen-relup-fixtures`.

## Regenerating

```
cargo xtask gen-relup-fixtures
```

Requires OTP (`escript`) on `PATH`, pinned via `mise.toml` at the workspace
root. Run `mise install` once to fetch the pinned versions.

## Fixture sources

Hand-crafted `.relup` source files live under
`crates/xtask/oracles/relup/src/`:

- `minimal.relup` -- one upgrade entry, one downgrade entry, each with
  `restart_new_emulator`. Exercises the OTP "core-app upgrade" pattern.
- `comprehensive.relup` -- one upgrade entry exercising every low-level
  instruction variant: `load_object_code`, `point_of_no_return`, `load`,
  `remove`, `purge`, `suspend` (with timeout variants), `code_change`
  (default and explicit mode), `resume`, `stop`, `start`, `sync_nodes`
  (list and MFA forms), `apply`, `restart_new_emulator`, `restart_emulator`.

A third fixture (systools-generated from a real release upgrade pair) is
deferred to v0.2 -- see the scope doc Out of scope / Deferred section.

## Oracle discipline

Per ADR 0008. The probe (`crates/xtask/oracles/relup/probe.erl`) calls
`file:consult/1` on each source file and emits `term_to_binary(Term)` as
hex ETF. The Rust test decodes each blob, calls `from_term`, and asserts
structural correctness and ASCII print output.
