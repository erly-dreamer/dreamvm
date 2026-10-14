# Write BEAM-callable Rust functions

Declare `#[bif]` functions in a linked application crate and call them from
Erlang or Elixir with an ordinary module, function, and arity. Start with
[Call Rust from BEAM code](calling-rust-from-beam.md) for the smallest example
and assembly entry. The
[native function reference](../reference/rust-sdk/native-functions.md) covers
lexical `NativeCall` arguments, destination-owned results, costs, exceptions,
and supported Rustler normal/dirty callbacks.

Use a Rust process for retained state, asynchronous work, or blocking operations;
see [Process homes](process-homes.md). Synchronous native functions run on a
scheduler thread and must remain bounded. General process-aware callback reentry
into BEAM as the same pid remains unfinished.

The external linked-Rustler consumer loads a committed wrapper through the
public VM builder and checks exceptions, dirty CPU/I/O resource identity,
reload rejection, and independent VM activation. See
[Rust boundary evidence](../reference/rust-sdk/acceptance.md#rust-boundary-evidence)
for the focused evidence. The source in
[examples/ported-nif](../../examples/ported-nif/) remains a broader stock OTP
oracle.
