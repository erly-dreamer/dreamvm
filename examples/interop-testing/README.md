# Testing Erlang and Rust together

**Why this matters.** You can test Erlang and Rust code together in a single
process, without needing a separate Erlang installation or test runner. Write
your Erlang test code inline or use precompiled fixtures, and verify
cross-language behavior in ordinary Rust tests.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/lib.rs`](src/lib.rs) | **DREAM / Rust Domain Code** | Typed Rust `RiskEngine` service answering Erlang `gen_server:call/2` requests |
| [`beam/checkout_guard.erl`](beam/checkout_guard.erl) | **BEAM Domain Code** | Small Erlang module compiled in memory during tests to exercise the Rust service |
| [`fixtures/factorial-oracle.toml`](fixtures/factorial-oracle.toml) | **OTP Oracle Fixture** | Reference outputs captured from OTP 29.1.2 for committed `.beam` compatibility testing |
| [`tests/interop.rs`](tests/interop.rs) | **Test Scaffolding** | Three `dreamvm-test` integration tests: live inline Erlang, committed fixture replay, and missing-OTP error checking |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Manifest pairing `dreamvm` with `dreamvm-test` as a dev-dependency |

This example tests an Erlang module and its Rust service in one running DREAM
VM. `checkout_guard.erl` makes an ordinary `gen_server:call/2`; the registered
process is a typed Rust service. The test compiles the small Erlang module in
memory, loads it, and checks the decisions returned through the real protocol.

The second test shows the durable-fixture path. It loads DREAM's committed
`factorial.beam` fixture and replays results captured from OTP 29.1.2. Use that
shape for larger modules and compatibility tests where the reference bytes must
not be produced by the VM under test.

The third test removes every OTP discovery path and matches
`TestVmError::NoOtpRoot`. Setup failures are typed, so a test can distinguish a
missing toolchain from a failure in the module under test without parsing an
error message.

## Prerequisites

- the Rust toolchain pinned by DREAM's `rust-toolchain.toml`;
- the OTP version pinned in `mise.toml` for the inline Erlang test.

Run the example from the DREAM repository root:

```console
mise install
mise exec -- cargo test \
  --manifest-path examples/interop-testing/Cargo.toml
```

Expected result:

```text
test result: ok. 3 passed; 0 failed
```

`load_erl` and `eval_erl` each take a deadline, sized for a release build on an
idle machine. `load_erl` runs the Erlang compiler inside the VM, so an
unoptimized build makes it seconds of work rather than milliseconds, and
`cargo test` builds in debug by default; the test already scales its deadlines
for that. If you are sharing a machine with other heavy jobs, buy more headroom
without editing anything:

```console
DREAM_EXAMPLE_TIMEOUT_SCALE=10 \
mise exec -- cargo test --manifest-path examples/interop-testing/Cargo.toml
```

`LiveVm::with_otp()` first checks `DREAM_OTP_ROOT`, then asks the `erl` on
`PATH` for its OTP root. It uses the compiler modules from that tree inside
DREAM; it does not invoke `erlc`. The committed factorial test uses `Vm::new()`
and needs no installed OTP at runtime.

Choose `LiveVm` when registered processes or mailbox state must survive across
several operations. Choose `Vm` for self-contained module calls; every call
gets a fresh scheduler, so processes do not carry over to the next call.

The native library has one runtime dependency, `dreamvm`. Tests add the
public `dreamvm-test` facade. DREAM's crates are not published yet, so this
repository example uses path dependencies; applications use the corresponding
package versions once releases are available.

Start with [`tests/interop.rs`](tests/interop.rs). The source comments explain
when to use inline Erlang and when to keep a compiled fixture and oracle.

## What to read next

- [Calling BEAM](../calling-beam/) for the call patterns being tested
