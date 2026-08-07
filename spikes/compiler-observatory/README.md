# Compiler-observatory spike (throwaway)

Bounded feasibility spike for the compiler-observatory bindgen variant
scoped in `docs/design/rust-liveview.md` ("Bindgen feasibility" section).
Findings live in `docs/design/jit/compiler-observatory.md` — that document is
the durable deliverable; everything in this directory is throwaway-quality
capture code and is not wired into the workspace build.

Contents:

- `sample/counter_live.ex` — an Elixir LiveView mirroring the Rust
  `Counter` view (`examples/tokenboard/native/liveview`): same assigns
  (`count`, `label`, `ticks`), same events (`inc`, `set`), same tick push.
- `observe.exs` — the observatory driver. Runs under the DREAM-hosted
  Elixir (`dreamvm elixir observe.exs`), installs a compilation tracer,
  compiles the sample module with phoenix_live_view on the code path, and
  harvests: tracer events, the LiveView behaviour callback specs, the
  HEEx template's per-dynamic assigns sets, and the ExCk inferred-type
  signatures. Emits `out/harvest.json`.
- `generate.exs` — reads `out/harvest.json`, emits the generated Rust
  artifacts under `out/` (trait skeleton + typed assigns struct).

Prerequisites: the acceptance app's deps fetched and compiled
(`just acceptance-fixtures`, or `mix deps.get && MIX_ENV=prod mix
deps.compile` in `acceptance/phoenix_app`), and a `dreamvm` binary.

Run:

```bash
cd spikes/compiler-observatory
$DREAM_CLI_BIN elixir observe.exs
$DREAM_CLI_BIN elixir generate.exs
```
