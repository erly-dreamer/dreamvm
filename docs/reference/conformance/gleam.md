# Gleam conformance status

This page summarizes DREAM's current Gleam support against the pinned Gleam
`1.19.2` and Erlang/OTP `29.1.2` toolchains in `mise.toml`. Unlike
[Erlang/OTP](otp.md), [Elixir](elixir.md), and [Phoenix](phoenix.md), which
are generated from per-case corpus baselines, Gleam ecosystem packages
(`gleam_stdlib` and `gleam_otp`) currently sit at the `recipe` tier in
`ecosystem-matrix.toml` rather than the `baselined` per-case diff tier.

For a hands-on guide to calling Rust services from Gleam, see
[Gleam with Rust](../../guides/polyglot/05-erlang-and-gleam-with-rust.md) and
[`examples/09-gleam-and-rust-workers`](../../../examples/09-gleam-and-rust-workers/).

## Toolchain and artifact contract

- **Pinned compiler:** Gleam `1.19.2`, targeting Erlang/OTP `29.1.2`.
- **Runtime execution:** DREAM runs the standard Erlang `.beam` modules and
  `.app` descriptors produced by `gleam export erlang-shipment`.
- **Type-cache tooling:** `erly-syntax::gleam_cache` parses and serializes
  Gleam 1.19+ `bitcode` `_gleam_artefacts/*.cache` (`ModuleInterface`) files for
  compile-time companion and type inspection, independent of runtime execution.
- **Project assembly and dev loop:** `dreamvm build` with `dreamvm.toml`
  (`beam = { kind = "gleam" }` or `[[project.beam_projects]] kind = "gleam"`)
  exports locked Erlang shipments requiring `manifest.toml`, `dreamvm new --gleam`
  scaffolds a Gleam and Rust project, and `dreamvm dev` hot-reloads `.gleam`
  and `.erl` edits.

## Verified end-to-end coverage

| Area | Verification target | Status |
| --- | --- | --- |
| Boot and `application_controller` | `dream_gleam_application_controller_diff` (`erl -noshell -eval` injects `-boot no_dot_erlang`) | Passing against OTP `29.1.2` |
| Locked shipment, stdlib, and OTP actors | `dream_build_beam_projects` (`gleam_stdlib` `1.0.5`, `gleam_otp` `1.2.0`, `gleam_erlang` `1.3.0`) | Passing against OTP `29.1.2` |
| Gleam + Rust supervision interop | DREAM Gleam + Rust integration test (`dreamvm_native:spawn_link/2,3`, `#[term(tuple)]`, `gleam_otp`, supervisor shutdown); see learning project [`examples/09-gleam-and-rust-workers`](../../../examples/09-gleam-and-rust-workers/) | Passing on DREAM (additive native interop; no stock OTP counterpart) |
| `.cache` `ModuleInterface` codec | `erly-syntax` (`gleam_cache_fixtures`, `gleam_stdlib_option`, `gleam_stdlib_result`) | Passing |

## Anchored ecosystem packages

`ecosystem-matrix.toml` anchors upstream package suites to the locked Gleam
fixture manifest using the `gleeunit` runner:

| Package | Pinned tag | Tier | Scope note |
| --- | --- | --- | --- |
| `gleam_stdlib` | `v1.0.5` | `recipe` | Covered via locked shipment probes; full per-case `gleeunit` baseline pending |
| `gleam_otp` | `v1.2.0` | `recipe` | Subject calls, selective monitor receives, one-for-one restart, and supervisor shutdown verified; full suite baseline pending |
