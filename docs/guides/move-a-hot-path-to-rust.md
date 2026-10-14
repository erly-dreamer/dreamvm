# Plan a hot path move to Rust

Measure the application path before rewriting a BEAM function. Record
throughput, tail latency, payload sizes, and failures on a release build.
[Performance and scheduling](performance.md) explains how to measure the
whole operation rather than only a Rust function body.

Keep the BEAM implementation as a control while preparing a linked lexical
Rust callback. A stock OTP corpus gives the Rust implementation an exact behavioral
oracle, including empty inputs, integer boundaries, invalid bytes, exceptions,
and output order.

A short bounded computation belongs in a lexical `#[bif]`; a long-lived worker
with state or waiting belongs in a native process home. The
[native function guide](native-functions.md) explains the selected codec and
scheduler rules. The [ported-NIF directory](../../examples/ported-nif/) keeps
a stock Rustler corpus but does not run a current DREAM port.

Run both implementations on the same BEAM inputs and compare encoded results and errors against pinned
OTP. Then repeat the original application-level measurement with codec and
scheduling costs included. A microbenchmark of the Rust body cannot establish
the application improvement.
