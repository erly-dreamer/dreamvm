# Use Gleam and Rust with DREAM

DREAM runs Gleam's Erlang-target `.beam` output as BEAM code. Rust can embed
the VM and call loaded Gleam modules through the same dynamic or typed import
surface used for Erlang. A Gleam process starting or calling a linked Rust
service awaits a selected resident binding.

## Package Gleam code

A `dream.build.toml` manifest can run the pinned Gleam compiler and bundle its
Erlang shipment:

```toml
[runtime]
profile = "otp"

[[beam_projects]]
kind = "gleam"
project = "services/rules"
```

The project must target Erlang and have a committed `manifest.toml`. See
[Application assembly](assembly.md) for producer tools, lock behavior, and
runtime profiles. The generated executable runs the compiled BEAM code, but
does not include the Gleam compiler.

For Rust calling BEAM code, follow [Calling BEAM from Rust](calling-beam-from-rust.md).
Use a committed Gleam-generated `.beam` fixture and the pinned C BEAM as the
compatibility oracle. The former Gleam interop example with a linked Rust
server is retained in Git history; it is not a current selected runtime
example.
