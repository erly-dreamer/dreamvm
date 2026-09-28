# Use Elixir and Rust with DREAM

DREAM runs Elixir applications and exposes a Rust SDK for embedding the VM.
The selected runtime currently supports Rust calling Elixir through the SDK
and Rust-only process homes. Elixir starting a linked Rust service as an OTP
child awaits a selected resident binding.

## Run Elixir from a Rust application

Start with [Embedded Elixir](../../examples/embedded-elixir/). It shows a Rust
application loading Elixir code, calling it, and reloading a module. For a
smaller call example, use [Calling BEAM](../../examples/calling-beam/).

An existing Mix application can be packaged into an executable with
`dreamvm build`. The [Phoenix application](../../acceptance/phoenix_app/) is
the checked BEAM-only assembly path; [Application assembly](assembly.md)
explains its manifest and runtime profile.

## Test compatibility

Use the same Elixir input against pinned OTP and DREAM. The
[Phoenix acceptance suite](acceptance-testing.md) checks real endpoints,
LiveView wire behavior, distribution, and code reload. For a single BEAM
function called from Rust, [Test from Rust](testing-from-rust.md) shows the
fixture and oracle pattern.

The former supervised counter example used the owning-term native callback
path and is retained in Git history. It is not a current selected runtime
example.
