# `dreamvm-core-exec`

Layer: 8 (depends on `dreamvm-core-word`, `dreamvm-core-heap`, `dreamvm-core-bif`, `dreamvm-core-code`, and `dreamvm-core-actor`).

## Purpose

`dreamvm-core-exec` is DREAM's end-to-end execution runtime: it combines the
single-loop 64-bit bytecode interpreter (`run_turn`), lowered OTP 29 opcode
helpers (`beam_ops`), and the polyglot cooperative scheduler
(`SchedulerRuntime<D: RuntimeDriver>`), plus `--emit=asm` codegen verification
probes (`asm_probe_*`).

## Scope

- **Bytecode interpreter (`interp::run_turn`, `beam_ops`).** Executes
  `BytecodeStream` (`Insn(u64)`) over `InterpTurnEnv`, keeping hot state
  local and returning 16-byte `TurnOutcome` in `(rax, rdx)`. Implements OTP 29
  arithmetic, bitwise ops, tuples, lists, `FlatMap`/`HAMT` access and updates,
  closures and `make_fun3`/`call_fun`, `ExportIC` cross-module calls,
  `BifIC` core BIF calls, `try`/`catch` exception unwinding with symbolic
  stacktraces, selective `receive` with `recv_mark`/`recv_set`, `LocalTimerWheel`
  `after` timeouts, binary construction, and `bs_match` bit-syntax parsing.
- **Polyglot scheduler (`runtime::SchedulerRuntime<D>`).** Parameterized over
  `RuntimeDriver` with two drivers:
  - `RealDriver`: monotonic wall-clock time via `std::time::Instant`.
  - `SimDriver`: deterministic virtual-clock discrete-event simulation that
    jumps across `LocalTimerWheel` epochs on quiescence in zero wall-clock
    sleep time.
  Spawns and schedules both BEAM bytecode actors (`spawn_beam`) and Rust
  `AsyncActorBody` actors (`spawn_rust_async`) under unified `Pid`s, performs
  zero-slab `send_direct` message delivery, fires `{'DOWN', ...}` monitor
  tuples on exit, and invalidates expired `reply_alias_token`s.
- **Codegen probes (`lib.rs::asm_probe_*`).** Exports non-generic
  `#[inline(never)]` functions across immediate tagging, `TurnRead`,
  `BifCtx`, `FlatMap`/`HAMT`, `bs_get_u32_be`, `EtsShard`, `MailboxQueue`,
  `LocalTimerWheel`, `OriginAlloc`, and `run_turn` for `--emit=asm` checks.

## Out of scope

### Out of domain

- **Native machine-code compilation and W^X artifact execution.** Owned by
  `dreamvm-core-jit` (same layer, depending downward on `dreamvm-core-exec`
  for shared opcode semantics).
- **CLI process lifecycle, distribution transport, and Tokio host integration.**
  Owned by higher host crates outside the core execution engine.

### Deferred (with engineering reason)

- **Multi-core work-stealing `MultiSchedulerPool` and `FlightRing` trace
  recorder.** `SchedulerRuntime<D>` is currently a single-scheduler cooperative
  loop; multi-worker pool dispatch and lock-free flight recording depend on
  completing `ActorTable` cross-scheduler signal queues in `dreamvm-core-actor`.

## Runtime stance

`#![forbid(unsafe_code)]`. Synchronous cooperative scheduler loop; `RealDriver`
reads monotonic clock time, while `SimDriver` is deterministic and side-effect
free.

## Verification

- `tests/beam_otp29_spine.rs`: loads and executes real OTP 29 `.beam` fixtures
  end-to-end across tail recursion, selective receive, monitors, and timers,
  comparing outputs with `erl`.
- `tests/beam_closures_maps_floats_exc.rs`: differential tests against OTP 29
  for closures, `FlatMap`/`HAMT` operations, IEEE-754 floats, and
  `try`/`catch` exceptions.
- `tests/beam_core_bifs_otp29.rs`: verifies `CORE_BIF_TABLE` and ETS BIF
  execution inside BEAM turns.
- `tests/full_origin_accounting.rs`: verifies zero leaked bytes across
  `Processes`, `Binary`, `Code`, and `Ets` in `OriginAlloc` after runtime drop.
