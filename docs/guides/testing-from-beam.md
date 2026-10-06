# Test BEAM behavior against DREAM and OTP

ExUnit, EUnit, and Common Test can exercise BEAM code on DREAM through the
assembled executable's compatibility commands. Use the `mise.toml` pinned
C BEAM as the oracle for behavior that must match OTP. Runtime-installed
compiled Rust service factories are callable from BEAM; see
[Use Erlang and Rust](erlang-with-rust.md).

## Run a BEAM-side suite

Build the application executable from its manifest, then run its language
tool through that executable:

```console
dreamvm build --locked --output build/bin/dreamvm
./build/bin/dreamvm mix test
```

For Erlang, use its `erl`, `escript`, EUnit, or Common Test entry. The assembled
executable contains the selected runtime and bundled application graph. Loose
development `ebin` paths can take precedence when testing a source edit.

## Compare with pinned OTP

Use the same `.beam` file, input, and external fixtures on both runtimes.
Compare the complete observable result, including exceptions and output order.
A fixture that only passes on DREAM is useful for a local invariant; it does
not establish BEAM compatibility. [Test from Rust](testing-from-rust.md) shows
how to hold committed `.beam` bytes and an OTP oracle together.

The [Phoenix acceptance suite](acceptance-testing.md) runs real endpoints and
distribution in daemon processes. The stock Rustler source in
[`examples/ported-nif`](../../examples/ported-nif/) is an OTP-side corpus for
a future selected native port. It is not a current three-runtime comparison.
