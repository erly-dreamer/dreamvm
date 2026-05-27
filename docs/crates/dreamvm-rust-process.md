# dreamvm-rust-process

Status: in progress
Milestone: v0.4 (B2)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Lets a Rust struct act as a first-class BEAM process: the struct
implements a trait that receives messages from the scheduler mailbox,
sends messages to other processes, and participates in supervision
trees exactly like a BEAM process.

This is the first real consumer of `dreamvm-resources` (post-mortem
item #9 from the v0.3 post-mortem): a Rust process wraps its state in
a `Resource<T>` so the GC can track its lifetime and fire the drop hook
when the process exits.

Rust processes enable v0.4 integration tests that need a native Rust
component interacting with the BEAM actor model without spawning a
separate OS thread or green task.

## Scope (v0.4 deliverable)

Per plan.md B2: Rust-as-process; first real consumer of
`dreamvm-resources` per post-mortem #9.

### v0.4 deliverable

- `RustProcess` trait: `handle_message(&mut self, msg: Term) -> Vec<Term>`.
- Spawn integration: a `RustProcess` impl can be spawned via the
  scheduler, receiving a `Pid` and appearing in the process table.
- `Resource<T>` wrapping of process state: GC drop hook fires on
  process exit.
- Mailbox integration: messages sent to the process's `Pid` arrive via
  `handle_message`.
- Unit tests exercising the spawn + message + exit lifecycle.

### Deferred from v0.4 scope

- **Process linking and monitoring.** The basic `RustProcess` trait
  does not require linking at v0.4; that lands when the OTP behaviour
  end-to-end (G1) needs cross-process monitoring.

## Out of scope

### Out of domain

- BEAM bytecode execution. `RustProcess` is the native-Rust alternative
  to bytecode processes; bytecode execution lives in `dreamvm-interp`.

## Test strategy

- Unit tests: spawn a `RustProcess`, send it a message, assert
  `handle_message` sees the message.
- Integration test: `RustProcess` sends a message back to the spawning
  process; spawner receives it via mailbox.
- Drop-hook test: verify the `ResourceDropHook` fires when the process
  exits (addresses post-mortem #5 + #9).

## Runtime stance

Async-capable. Depends on `tokio` indirectly via `dreamvm-sched`.
The `RustProcess` trait body is free to perform I/O.

## Dependencies (planned for B2)

- `dreamvm-term` (workspace dep). `Term`, `Repr`, `Pid`.
- `dreamvm-resources` (workspace dep). `Resource<T>`, `ResourceDropHook`.
- `dreamvm-process` (workspace dep). `ProcessTable`.
- `dreamvm-mailbox` (workspace dep). `Mailbox`.

## Definition of done (v0.4 B2)

- `RustProcess` trait implemented and unit-tested.
- Spawn + message + exit lifecycle covered by integration test.
- Drop-hook fires on process exit (addresses post-mortem #5 + #9).
- Scope doc at `Status: ready`.
- All five preflight gates green.

## Open questions

- **Process identity.** Does a `RustProcess` get a `erly_symbols::Pid`
  allocated by the same counter as BEAM processes, or a separate range?
  Decide at B2 buildout by checking how `dreamvm-sched` allocates pids.
