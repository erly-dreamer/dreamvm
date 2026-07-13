# Process homes

This example runs one small job through DREAM's three bare Rust process homes:

- a thread process owns a blocking operation, replies, and then exits with a
  shutdown reason;
- an async process waits for that operation and sends its result onward;
- a linked fiber waits for the result with straight-line, blocking-looking code
  and observes the worker's exit while the scheduler continues running other
  processes.

All three decode the same typed job protocol. They are ordinary BEAM processes
with pids, mailboxes, links, and isolated failures. The example also sets the
thread-process ceiling to one and proves that a second thread process is
rejected immediately. `DreamConfig::new()` supplies no OTP, Elixir, or loose
code path; the test verifies that `lists` is unavailable before running the
pure-Rust job.

Run it from the DREAM repository root:

```console
cargo run --manifest-path examples/process-homes/Cargo.toml
```

Expected output:

```text
job result: 42
runtime: minimal
thread overflow: rejected
worker exit: observed
shutdown: Drained
```

The checked test makes the same assertions:

```console
cargo test --manifest-path examples/process-homes/Cargo.toml
```

Tokio remains the engine beneath `ProcessSpec::async_task`; DREAM does not
replace it. DREAM adds the process policy this example would otherwise assemble
from tasks, channels, thread permits, join tracking, and custom failure
messages. Use the async home for asynchronous libraries and I/O. Use the thread
home when an API genuinely blocks, and set a deliberate thread ceiling. Use the
fiber home for latency-coupled receive loops that benefit from ordinary
straight-line control flow. For callback-shaped services with state and
standard OTP lifecycle callbacks, start with `TypedGenServer` instead.

See the [process lifecycle guide](../../docs/rust-interop/05-lifecycle.md) for
links, exit reasons, init timeouts, and supervision.

## Build observations

These are observations from an x86-64 Linux release build, not performance
gates. Re-run them on the target system before making deployment decisions.

- `cargo build --release --frozen --manifest-path
  examples/process-homes/Cargo.toml` produced a 29,470,992-byte executable
  (28.1 MiB).
- Five instrumented runs measured 4.7-8.3 ms from entering `run_job` through
  `Dream::start` and all three process init handshakes (6.8 ms median).
- Three `/proc/<pid>/status` samples taken after those handshakes and before
  starting the job reported 15.6-15.8 MiB resident, including 2.7 MiB anonymous
  memory. File-backed executable pages account for the remainder.

The checked dependency graph rejects `dreamvm-cli`, `embedded-otp`, and
`embedded-elixir`. The runtime check independently calls `lists:reverse/1` and
expects `undef`, proving that the job did not acquire an OTP code path from the
host environment.
