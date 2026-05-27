# dreamvm-rust-process

Status: ready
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
- **Replace `dreamvm_gc::NoopResourceDropHook` with a real
  `ResourceDropHook` impl** that releases the `Resource<T>`'s typed
  state when the GC collects a `Repr::Resource(_)` term. P1 wired
  `NoopResourceDropHook` at every `gc_minor` / `gc_major` /
  `hibernate` site in `dreamvm-sched` + `dreamvm-process` as a stub;
  B2 is the first chunk with a real Resource consumer, so it owns
  swapping the noop for a hook that actually drops typed state.
  Sites to update: `crates/dreamvm-sched/src/lib.rs` (around the
  `gc_minor` slot call) and `crates/dreamvm-process/src/signals.rs`
  (the `hibernate` call). The noop remains only for test fixtures
  that have no real Resource consumers.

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

- `dreamvm-term` (workspace dep). `Term`, `Repr`, `Pid`,
  `ResourceRef`, `ErasedResource` (relocated here at P1).
- `dreamvm-resources` (workspace dep). `Resource<T>` typed wrapper.
- `dreamvm-gc` (workspace dep). `ResourceDropHook`,
  `NoopResourceDropHook` -- B2 ships a non-noop hook impl that
  replaces the P1-installed stub at the two production call sites.
- `dreamvm-process` (workspace dep). `ProcessTable`.
- `dreamvm-mailbox` (workspace dep). `Mailbox`.

## Definition of done (v0.4 B2)

- [x] `RustProcess` trait implemented and unit-tested.
- [x] Spawn + message + exit lifecycle covered by 13 unit tests +
  1 doctest.
- [x] Drop-hook fires on process exit (addresses post-mortem #5 + #9);
  `force_close_resource_drop_hook_fires_on_resource_term` test verifies
  the GC hook path directly.
- [x] `NoopResourceDropHook` replaced at the two P1-stubbed sites
  (`dreamvm-sched` `gc_minor`, `dreamvm-process` `hibernate`);
  `ForceCloseResourceDropHook` is the production hook.
- [x] `Resource::with_value_mut` added to `dreamvm-resources` (B2
  also owns this small extension -- first consumer is the host).
- [x] Scope doc at `Status: ready`.
- [x] All five preflight gates green.

## Open questions

- **Process identity.** *(resolved at B2)* `spawn_rust_process` calls
  `ProcessTable::spawn()`, which uses the same `PidGenerator` as BEAM
  processes. `RustProcess` PIDs share the same monotonic counter and
  address space as bytecode-process PIDs. This is consistent with BEAM's
  model: NIF-scheduled processes also share the PID space with normal
  processes. No separate range is needed at v0.4.
