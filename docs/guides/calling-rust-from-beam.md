# Call Rust from BEAM code

BEAM code can start runtime-installed compiled Rust service factories through
`dreamvm:spawn_native/2,3`; see [Use Erlang and Rust](erlang-with-rust.md).
Registration of BEAM-callable application Rust functions remains unavailable.
This page distinguishes process factories from that function surface.

## Choose a current path

- **BEAM code that needs a compiled Rust service:** use a factory installed
  by the runtime through `dreamvm:spawn_native/2,3`.
- **BEAM code that needs a VM service:** use the ordinary Erlang or Elixir
  implementation and compare its behavior with pinned OTP. The
  [Phoenix acceptance application](../../acceptance/phoenix_app/) exercises
  this path.
- **Rust that needs to call BEAM code:** embed DREAM from Rust and use typed
  imports or eval. Follow [Call BEAM code from Rust](calling-beam-from-rust.md)
  and the [Calling BEAM example](../../examples/calling-beam/).
- **Rust that needs pids and supervision without BEAM:** use
  `dreamvm-native` with `native-processes`. Start with the
  [native counter](../../examples/native-counter/) or
  [native supervision](../../examples/native-supervision/).

## Preserve BEAM behavior for a future native port

Keep the public module, function, arity, argument terms, return terms, and
exception behavior stable. Record a corpus of calls on the `mise.toml` pinned
C BEAM before moving an implementation to Rust. The `#[bif]` and Rustler
compatibility codecs have focused selected tests, including resource owner
identity, but those tests do not imply that a generated application can run
linked native entries yet. See [Native functions](native-functions.md) for the
current boundary and [Test from BEAM](testing-from-beam.md) for the oracle
workflow.
