# dreamvm-rust-process

Status: ready
Milestone: v0.4 (B2)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Lets a Rust struct act as a BEAM process: the struct implements a
trait that receives messages from its mailbox, may mutate its state,
and returns reply terms. The process is registered in the process
table with a real `Pid`, so other processes can address it, and it
exits through the same `ProcessTable::exit_process` path that
propagates exit signals to links and delivers `DOWN` to monitors.

At v0.4 the trait body itself cannot establish links/monitors or send
to peers from inside `handle_message`; full supervision-tree
participation (a Rust process linking to and monitoring its own peers
from its body) is deferred to G1 -- see *Deferred from v0.4 scope*.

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

- `RustProcess` trait: message dispatch through
  `handle_message(&mut self, msg: Term) -> Vec<Term>` and an optional
  `handle_exit(&mut self, reason: Term)` lifecycle callback for the exact
  fatal VM-side exit reason.
- Spawn integration: a `RustProcess` impl is spawned via
  `spawn_rust_process`, receiving a `Pid` and appearing in the process
  table (full `Scheduler` run-queue integration deferred -- see
  *Runtime stance*).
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

- Unit tests: spawn a `RustProcess`, send it a message via
  `ProcessTable::send`, drive the host, and assert `handle_message`
  saw the message (delivery and arrival order).
- Reply test: `handle_message` returns reply terms; `host.drive`
  surfaces them to the caller. (At v0.4 replies are returned to the
  driving caller, not routed into a second process's mailbox -- the
  trait body cannot send to peers yet; that lands with G1 linking.)
- Drop-hook test: verify the `ResourceDropHook` fires when the process
  exits (addresses post-mortem #5 + #9).

## Runtime stance

Synchronous at v0.4: the `RustProcessHost` is driven directly by the
caller via `host.drive(&mut table)`, which flushes pending mailbox
messages through `handle_message`. The crate does not depend on
`tokio` or `dreamvm-sched` (see the manifest); full `Scheduler` run-
queue integration is deferred to the milestone that needs it. The
`RustProcess` trait body must not block the driving thread (see the
`handle_message` contract in `trait_def.rs`).

**Panic containment.** A panic in a `RustProcess` body is caught at the
drive site (`RustProcessHost::drive` wraps each `handle_message` call in
`catch_unwind`); it never unwinds into the driving scheduler thread or
takes the VM down. The panicking process instead exits abnormally with
reason `rust_panic` -- the same reason atom the `#[bif]` macro raises for
a BIF-body panic -- routed through `ProcessTable::exit_process` so links
and monitors observe it BEAM-faithfully. The panic payload is logged via
`tracing::error!` so the fault is not lost behind the bare reason atom.

## Dependencies

- `dreamvm-term` (path dep). `Term`, `Repr`, `ResourceRef`.
- `dreamvm-resources` (path dep). `Resource<T>` typed wrapper.
- `dreamvm-gc` (path dep). `ForceCloseResourceDropHook` -- the non-noop
  hook re-exported from here that replaces the P1-installed
  `NoopResourceDropHook` at the two production call sites.
- `dreamvm-process` (path dep). `ProcessTable`, `SpawnOpts`,
  `ExitReason`.
- `dreamvm-mailbox` (path dep). `RecvResult` (mailbox drain).
- `dreamvm-atom-table` (path dep). `AtomTable` for constructing a
  `ProcessTable` (load-bearing in spawn/tests).
- `erly-symbols` (workspace dep). Canonical `Pid` (ADR 0004 -- identity
  types live in `erly-symbols`; this crate does not wrap them).

## Definition of done (v0.4 B2)

- [x] `RustProcess` trait implemented and unit-tested.
- [x] Spawn + message + exit lifecycle covered by 14 unit tests +
  1 doctest.
- [x] Drop-hook fires on process exit (addresses post-mortem #5 + #9);
  `force_close_resource_drop_hook_gates_on_last_reference` test verifies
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
