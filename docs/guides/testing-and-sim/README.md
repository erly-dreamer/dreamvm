# Testing and simulation

Check messages sent from Erlang or Elixir to Rust and reproduce bugs that
depend on a timeout or a broken connection. You'll run a live receipt test,
let a month pass on a simulated clock, and replay a double write against
the fix.

- **Check a reply or a protocol.** Use [Test from Rust and BEAM](01-testing-rust-and-beam.md)
  to run your project's usual suites, receive a message from an Erlang or Elixir
  process in Rust, or compare a function with stock Erlang/OTP.
- **Wait for a deadline.** Follow [Run on virtual time](02-deterministic-simulation.md)
  to let a process wait a month while your test runs on a single thread.
  Drive the compiled BEAM program from the command line or from a Rust test.
- **Find out who can still write after a partition.** In
  [Chaos and shrinking](03-chaos-and-shrinking.md), two workers commit the
  same daily report. Save the failing schedule and replay it against the fix.
