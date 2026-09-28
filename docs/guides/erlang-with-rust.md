# Use Erlang and Rust with DREAM

DREAM runs Erlang modules from Rust and assembles BEAM applications into a
single executable. Erlang starting a linked Rust service through
`dreamvm:spawn_native/3` awaits a selected resident binding.

## Call Erlang from Rust

[Calling BEAM](../../examples/calling-beam/) shows typed imports and dynamic
calls from Rust into a loaded Erlang module. [Embedded rules](../../examples/embedded-rules/)
compiles and packages Erlang source from a Rust build. Both keep ordinary
BEAM calls on the selected runtime.

For an existing rebar3 project, add a `[[beam_projects]]` entry to
`dream.build.toml`:

```toml
[runtime]
profile = "otp"

[[beam_projects]]
kind = "rebar3"
project = "services/catalog"
```

`dreamvm build` runs the producer and bundles its application graph. See
[Application assembly](assembly.md) for lock handling, source paths, and
compatibility commands.

## Compare with OTP

Run the same committed `.beam` and input under DREAM and the `mise.toml`
pinned C BEAM. [Test from Rust](testing-from-rust.md) explains the fixture
pattern. The former Erlang interop example with a BEAM-started Rust server is
retained in Git history; it is not a current selected runtime example.
