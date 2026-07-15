# Resilience

How DREAM's runtime behaves when things go wrong. Errors-as-values
at boundaries; fail-fast on invariant violations; the interpreter
stays in defined states across all valid bytecode.

This is the things-go-wrong axis, not the adversary axis. See
`trust-model.md` for the adversary axis.

## Errors at format boundaries

`dreamvm-loader` and the erly format crates it consumes treat
malformed inputs as data, not as exceptional control flow. Decode
errors surface as typed errors carrying enough diagnostic detail
to identify what went wrong:

- The chunk or term that failed to parse.
- The byte offset (when applicable).
- The expected shape vs the observed shape.

A malformed `.beam` file produces `Err(LoadError::...)`, not a
panic. The caller decides whether to abort, log, or surface the
error to the user.

## Errors at the BEAM-Rust boundary

Where DREAM crosses between Rust code and Erlang-level execution
(BIFs, the interpreter, error-model unwinding), errors take both
shapes simultaneously:

- **Rust side**: `Result<T, E>` with a typed error enum.
- **BEAM side**: an Erlang exception (`{badarg, ...}`, `{badmap,
  ...}`, etc.) with the canonical shape OTP defines.

A BIF that returns `Err(BifError::BadArg)` from Rust converts to
`{error, badarg}` on the Erlang side before the interpreter
observes it. The two shapes are isomorphic and the conversion
points are explicit, not implicit.

## State machines stay in defined states

The interpreter is a state machine. Across all valid bytecode (any
`.beam` the loader accepts), the interpreter:

- Never reaches `unreachable!()` in release builds.
- Never panics on a malformed instruction stream.
- Never corrupts a process's heap.
- Never violates reduction accounting in a way that starves other
  processes.

These are non-negotiable invariants. Violations are bugs, not
hardening opportunities.

## Hard caps as correctness bounds

Per-process and per-VM hard caps exist to give the runtime a clean
failure mode under pathological inputs, not as security limits and
not as performance targets:

- Max heap size per process: terminates the process with a
  `system_limit` exit reason, matching OTP.
- Max pending-message and pending-signal counts: terminate the owner with
  `{message_queue_overflow, N}` or `{signal_queue_overflow, N}`. Pending counts
  include cross-scheduler staging and native process-home bridges.
- Max atom table size: matches the OTP default (and is configurable
  per the atom-table design).

These caps exist so that pathological behaviour terminates the
offending unit (process, module load) cleanly rather than
destabilizing the VM. They are correctness bounds, not resource-
quota primitives.

## Fail-fast at framework invariants

Some invariants cannot be violated by valid bytecode and only fire
when DREAM's own code violates an internal contract:

- A layer-rule violation (a layer-N crate calling layer-N+1).
  Caught by `cargo xtask check-layers` at CI; a runtime
  manifestation indicates a missing dep declaration.
- An identity-type misuse that the type system cannot rule out.
  (E.g., constructing an `AtomIndex` outside the
  `dreamvm-atom-table` crate; the constructor is private.)
- A `Repr` variant whose discriminant got corrupted (e.g., by a
  GC bug). Falls into the same "DREAM bug" category as a heap
  corruption.

These are panic-worthy. The runtime's job is to surface them loud
and fast so a debug build catches them under test, not to mask them
with a fallback path.

## Degrade gracefully on user-facing input

DREAM is user-facing infrastructure. A crashing VM is worse than a
typed error reported to the user. So:

- The CLI surfaces structured errors with actionable messages,
  not stack traces.
- The library API returns `Result<T, E>` for any operation that
  can fail on user input.
- The interpreter converts Rust panics inside BIFs into Erlang-
  level exceptions (`{error, {panic, ...}}` matching OTP's NIF
  panic-isolation discipline).

## `unwrap` discipline

- `unwrap` after a length / shape guard the type system can't
  express is fine; the guard documents the invariant.
- `unwrap` on user-supplied input (loaded bytecode, CLI args,
  config files) is never fine -- use `Result` with a structured
  error.
- `unwrap` in tests is fine; tests are not user-facing.
- `unwrap` in `xtask` build-time code is fine; xtask is dev-
  tooling.

## No logging from foundation crates

Foundation crates (`dreamvm-term`, the erly format crates) return
data and errors. They do not log. Logging is a higher-tier concern
that lives in the application crates (`dreamvm`, `dreamvm-cli`)
and the v0.5+ observability crates (`dreamvm-logging`,
`dreamvm-observability`).

This keeps the foundation layer composable: a test driver, a
library consumer, and the CLI binary all decide how to surface
errors; none of them inherit logging machinery they didn't ask
for.

## Crashing a process vs crashing the VM

A crashing **process** is normal BEAM behaviour: `error`, `exit`,
or `throw` propagates through links and monitors. DREAM matches
this exactly.

A crashing **VM** is a DREAM bug. The interpreter has no business
panicking on valid bytecode. If it does, that is a P1 fix that
ships before the next release.

## The native panic contract (P1-P7)

A Rust `panic!` inside DREAM's native surface (a BIF body, a native
`RustProcess`, a resource destructor) must never take the VM down. The
contract turns such a panic into a *contained, typed* fault. Its seven
provisions:

- **P1** -- the interpreter / scheduler never unwinds on a caught native
  panic: the `#[bif]` dispatch and `RustProcessHost::drive` wrap the body
  in `catch_unwind`, isolating a panic to a process-level exit.
- **P2** -- a panicked *supervised host task* dies loudly, not silently:
  `dreamvm-host-runtime::supervise::spawn_supervised` owns the task's
  `JoinHandle` and surfaces the panic (`tracing::error!` + service label)
  rather than letting it vanish into a dropped handle.
- **P3** -- a **poisoned** `Resource<T>` (a holder panicked mid-mutation)
  behaves as dead: `with_value` / `with_value_mut` return
  `ResourceError::Poisoned` and `is_closed()` reports it closed, rather
  than handing back torn state. `dreamvm-resources::resource`.
- **P4** -- a caught native-process panic surfaces to BEAM as
  `{rust_panic, Msg}`, with `Msg` the panic message as a binary
  **hard-capped at `MAX_PANIC_MSG_BYTES` (256)** so a runaway payload
  cannot bloat the exit signal every linked / monitoring process
  receives. The cap is a correctness bound.
  `dreamvm-resources::native_panic::rust_panic_reason`. (The pure-BEAM
  BIF tier keeps the bare `error:rust_panic` reason;
  `{rust_panic, Msg}` is the additive native-process-tier form.)
- **P5** -- a backtrace is captured **only on the genuine crash path**,
  never on a caught + recovered panic (which would pay stack-walk cost on
  a hot recovery path and leave a misleading trace).
  `dreamvm-logging::capture_crash_backtrace`.
- **P6** -- the daemon panic hook (`std::panic::set_hook`) is **gated**:
  a panic that is about to be caught + isolated must not overwrite the
  crash dump or spam stderr with a PANIC banner meant for a genuine
  crash. The synchronous catch sites hold a thread-local
  `dreamvm-resources::CaughtDispatch` guard across their `catch_unwind`;
  the hook (which runs on the panicking thread before the stack unwinds)
  consults `in_caught_dispatch()` and stays quiet when it is set.
- **P7** -- a panicking `T::drop` on a native resource is caught, never
  unwound into the GC collector or the explicit-close call site: both the
  `force_close` and the natural (`Arc`-drop) paths run the destructor
  inside `catch_unwind`. `dreamvm-resources::resource::drop_caught`.

## Sync `Handle::block_on` in a BIF body is an anti-pattern

A BIF body that calls `tokio::runtime::Handle::block_on(future)`
synchronously blocks the scheduler thread for the duration of the
async call, freezing every other BEAM process. The trap+resume
substrate (the `Trap` BIF return + scheduler-side polling) exists
specifically to avoid this. The sync `block_on` pattern shouldn't
coexist with it.

Most sync-`block_on` BIFs exist because the underlying op uses
tokio types (`TcpStream`, `TlsListener`) for syscalls that are
actually synchronous (`close`, `peer_addr`, `local_addr`, `bind`).
The fix is to use `std::net` types directly -- no runtime needed,
no scheduler blocked. The existing `bif_listen_2_inner` shim shows
the pattern (`std::net::TcpListener::bind` + `from_std`).

For BIFs that ARE genuinely async (recv, send, accept, pg query):
return `BifReturn::Trap(future)` and let the scheduler drive it
without blocking other processes.

The old `run_blocking_io` helper combined `block_in_place` with
`Handle::block_on`; it has been removed. Each new BIF must still classify its
operation explicitly: use the synchronous standard-library API when the work is
synchronous, or return a trap for work that genuinely waits on asynchronous I/O.
The `dreamvm-bif-inet` resource modules and `dreamvm-bif-file::trap` document
the current boundary-specific patterns.

## Review substrate decisions through user journeys

Substrate refactors can change application behavior even when their types stay
internal. Use the [user-journey smoke test](../process/smoke-test-discipline.md)
while designing them: check the effect on an application using the process
model, an embedder driving lifecycle, and an operator diagnosing failure. This
brings API and operational consequences into the design before they become
compatibility bugs.

## Model-checking with loom

`loom` is the concurrency model-checking harness for DREAM's multi-scheduler
substrate. It replaces `std::sync::Mutex` and `std::sync::Arc` with
instrumented equivalents that explore every possible interleaving of lock
acquire/release and reference-count operations across threads.

Loom tests live in `tests/loom_*.rs` in the crates they exercise, gated on
`#[cfg(loom)]`. The run command is:

```text
RUSTFLAGS="--cfg loom" cargo test -p <crate> --test loom_<name>
```

Loom complements cargo-fuzz (which exercises single-threaded format inputs).
Use loom for any concurrent primitive that DREAM owns:

- `SocketDeliveryRegistry` concurrent `register` + `drain` (v0.5 Phase 2).
- MPSC signal queue (v0.6 multi-scheduler substrate).
- `DistInboxRouter` sharding (v0.6-CONTINGENT).
- `PortTable` `Send + Sync` guarantees (v0.6-CONTINGENT).

Production source files wire the cfg gate in their import block:

```rust
#[cfg(not(loom))]
use std::sync::{Arc, Mutex};
#[cfg(loom)]
use loom::sync::{Arc, Mutex};
```

Thread-local slot machinery (`set_current_registry`, the scheduler-slot
`thread_local!` shims) is excluded from loom compilation with
`#[cfg(not(loom))]`; loom tests exercise the concurrent data structure
directly via `Arc<Registry>`.

## Single-scheduler assumptions accrete silently

DREAM ships a single-scheduler VM with K1 trapping; multi-scheduler
is active v0.6 work. Each substrate decision (a global trap registry,
a thread-local `pending_trap`, a single `current_pid`) bakes in a
single-scheduler invariant. The cost of unwinding them grows with
each release; designing for multi-scheduler now is cheaper.

Bias the simpler refactor that way. "Would this be different if I
knew multi-scheduler was coming v0.6?" is a real question at every
substrate-design step. The answer "no" is fine; surface the answer
"yes, and the multi-scheduler shape costs the same to build now,"
and prefer it.
