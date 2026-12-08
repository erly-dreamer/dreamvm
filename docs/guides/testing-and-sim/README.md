# Testing and simulation

If a service returns the wrong reply, you can often catch it with the tests
you already have. When the result depends on a deadline or on which worker
can reach a peer, choose a test that gives you control over that part of
the run.

- **Check a reply or a protocol.** Use [Test from Rust and BEAM](01-testing-rust-and-beam.md)
  to run your project's usual suites, receive a message from a live Erlang
  process in Rust, or compare a function with stock Erlang/OTP.
- **Wait for a deadline.** Follow [Run on virtual time](02-deterministic-simulation.md)
  to let a process wait a month while your test runs on a single thread.
  Drive the compiled BEAM program from the command line or from a Rust test.
- **Find out who can still write after a partition.** In
  [Chaos and shrinking](03-chaos-and-shrinking.md), two workers commit the
  same daily report. Save the failing schedule and replay it against the fix.
