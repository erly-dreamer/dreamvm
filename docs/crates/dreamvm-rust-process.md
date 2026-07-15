# dreamvm-rust-process

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Lets a Rust value participate in DREAM's process model. A
`RustProcess` receives messages from a normal process-table mailbox and exits
through the same lifecycle path that propagates linked exits and monitor
`DOWN`s. `RustProcessHost` wraps the value in a resource so teardown closes the
Rust state deterministically. `spawn_rust_process` uses the guarded process
table admission path and returns `SpawnLimitError` without allocating a pid or
host resource when the configured process-count limit is full.

The default `beam` feature emits the ordinary BEAM receive and sequential-trace
events while consuming a native mailbox entry. A `native-processes` build keeps
the same message and trace-token state transitions but omits the Erlang BIF
implementation crate. `dreamvm-sched` selects the appropriate feature and
drives heterogeneous hosts through the object-safe `DriveRustProcess` surface.

## Scope (v0.4 deliverable)

Per plan.md B2: Rust-as-process; first real consumer of
`dreamvm-resources` per post-mortem #9.

### v0.4 deliverable

- `RustProcess` trait: message dispatch through
  `handle_message(&mut self, msg: Term) -> Vec<Term>` and an optional
  `handle_exit(&mut self, reason: Term)` lifecycle callback for the exact
  fatal VM-side exit reason.
- Spawn integration: a `RustProcess` impl is spawned via
  `spawn_rust_process`, receiving a `Pid` and appearing in the process table.
  Admission respects the same configured process-count limit as BEAM spawn.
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
a BIF-body panic. The object-safe scheduler surface returns a `DriveOutcome`
with that fatal reason; the scheduler then runs its complete lifecycle cleanup
before link and monitor propagation. A caller using `RustProcessHost` directly
with a bare `ProcessTable` gets the smaller table-only lifecycle. The panic
payload is logged so the fault is not lost behind the reason atom.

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
  `ProcessTable::try_spawn()`, which uses the same `PidGenerator` as BEAM
  processes. `RustProcess` PIDs share the same monotonic counter and
  address space as bytecode-process PIDs. This is consistent with BEAM's
  model: NIF-scheduled processes also share the PID space with normal
  processes. No separate range is needed at v0.4.
