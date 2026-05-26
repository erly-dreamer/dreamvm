# Changelog

All notable changes to DREAM are documented here. Format roughly
follows Keep a Changelog; pre-1.0 versioning per ADR 0007.

## [0.2.0] -- 2026-05-26

The process-model release. Ships the BEAM-faithful process lifecycle
(spawn / send / receive / link / monitor / hibernate), the per-process
generational copying GC, the `#[bif]` proc-macro, and the
`SchedulingPolicy` substrate for the v0.5 multi-pool roadmap. v0.1's
factorial headline continues to ship correctly through the new
scheduled execution path.

### Headline

`dreamvm-cli run factorial.beam factorial:fact/1 20` prints
`2432902008176640000` via the new scheduled execution path
(Vm::run_scheduled -> Scheduler -> Pool<LatencyPolicy> -> Dispatcher).
Demonstrates that the v0.2 substrate runs v0.1's headline workload
end-to-end.

### Crates added (7)

Foundation / traits (layer 5):
- `dreamvm-bif-traits` -- two traits (`BifProcess` + `SchedulingPolicy`)
  the `#[bif]` macro emits against. Decouples macro-generated wrapper
  code from any specific runtime crate; lets `dreamvm-bif-erlang`
  (layer 6) host `#[bif]`-decorated BIFs without depending on
  `dreamvm-interp` (layer 7).
- `dreamvm-mailbox` -- untyped FIFO process mailbox with BEAM-
  equivalent selective-receive (save-pointer optimisation; OTP
  semantics cited from `erl_proc_sig_queue.c`).
- `dreamvm-resources` -- `Arc<T>` wrappers with explicit-close +
  tombstone Drop coordination. `Resource<T>` (typed) + `ResourceRef`
  (type-erased) for the BIF surface to hold scarce Rust state.

Subsystems (layer 6):
- `dreamvm-gc` -- per-process generational copying GC, stop-the-world,
  matching BEAM defaults (233-slot initial heap, u16::MAX
  max_minor_gcs, escalation on counter saturation or old-gen full).
  Hibernate routes through the major-GC pipeline so ResourceDropHook
  fires consistently.
- `dreamvm-process` -- BEAM process lifecycle (spawn / link / monitor
  / exit / hibernate). PID identity wraps `erly_symbols::Pid` per
  ADR 0004. Signal dispatch is synchronous at v0.2; per-process
  signal queue with `handle_exit_signal` preemption is v0.3+.

Runtime (layer 7):
- `dreamvm-sched` -- single `Pool<LatencyPolicy>` + `Scheduler`
  coordinator. Composes `dreamvm-process::Process` (lifecycle) with
  `dreamvm-interp::ProcessImpl<P>` (execution) via `Task<P>` (lifecycle
  is canonical in ProcessTable; Task holds the execution slot).
  Spawn-intent handoff between `bif_spawn_3` and the pool via
  `drain_spawn_intents` after each slot.

Build-time (proc-macro):
- `dreamvm-bif-macro` -- the `#[bif]` proc-macro. Generates per-pool
  monomorphized wrappers with reduction accounting, panic isolation
  (catch_unwind + OnceLock-cached `rust_panic` atom), exception
  conversion, and metadata constants. Cost DSL accepts integer
  literals, `len(argN)`, and binary arithmetic with parens.

### v0.1 crates that grew at v0.2

- `dreamvm-term`: `Repr::NonValue` variant + `Term::NON_VALUE` const
  + `Term::is_non_value()` + `Term::atom(Atom)` constructor (for
  the macro's panic-recovery branch).
- `dreamvm-error`: `Exception::badarg_no_interner()` and
  `Exception::badarith_no_interner()` constructors that produce
  Exceptions with the correct `reason_code_index` using OnceLock-
  cached atoms.
- `dreamvm-ir`: new opcodes for v0.2 process model (PutList, PutTuple,
  GetTupleElement, IsTaggedTuple, IsPid).
- `dreamvm-bif-erlang`: 18 v0.1 BIFs rewritten on `#[bif]` (oracle
  unchanged, byte-identical against OTP 28.3); 3 new v0.2 process
  BIFs (`spawn/3`, `send/2`, `self/0`) via a parallel
  `ProcessBifTable` (hand-written; the `#[bif(wants_process = true)]`
  macro extension is v0.3 work).
- `dreamvm-interp`: `SchedulingPolicy` generic + `Dispatcher<P>` +
  `LatencyPolicy` (A1 reshape); `ProcessImpl<P>::set_exception` +
  `charge_reductions`; `Repr::NonValue`-aware dispatch loop;
  `WaitingForMessage` error + `ProcessBifCtx` for v0.2 process BIFs.
- `dreamvm`: `Vm::run_scheduled(module, function, args)` -- builds a
  Scheduler, spawns the entry process, drains the pool, returns the
  entry's value. The CLI's `run` subcommand routes through this for
  both single-process (factorial) and multi-process (ring) modules.
- `dreamvm-cli`: `run` subcommand wired through `Vm::run_scheduled`;
  handles the v0.2 `Repr::NonValue` sentinel in `format_term`.
- `dreamvm-test-harness`: term-notation parser extension (atoms,
  lists, tuples, Pid/Ref placeholders) for C3 oracles.
- `dreamvm-test-fixtures`: ring.erl source + ring.beam fixture
  committed for the v0.2 process-model demonstration.

### Discipline

- 9 ADRs (0001-0009). ADR 0009 (feature-gated unsafe performance
  paths) codifies the safe-by-default + per-crate opt-in pattern
  for hot paths that have a real safety/performance trade-off the
  type system can't span. ADR 0001 amended with the dev-dep /
  build-dep exemption for layer enforcement. ADR 0003 amended with
  the v0.2 partial-compliance exception (3 process BIFs hand-
  written pending the v0.3 `#[bif(wants_process = true)]` macro
  extension).
- Per-crate scope docs (ADR 0005) for all 18 v0.2-shipping crates,
  walked through the 7-item Definition of Done at C6.
- Layer rule enforced by `cargo xtask check-layers`. Layer map
  updated: layer 5 adds dreamvm-mailbox / dreamvm-resources /
  dreamvm-bif-traits; layer 6 adds dreamvm-gc / dreamvm-process;
  layer 7 adds dreamvm-sched. dreamvm-bif-macro joins the excluded
  set (proc-macro crate sits outside the runtime layer graph).
- Differential oracle coverage (ADR 0008):
  - `dreamvm-bif-erlang`: 42 entries (42 BifTable BIFs + 3 process
    BIFs via separate dispatch); spot-check passes against OTP 28.3
    with no value drift after the `#[bif]` rewrite.
  - `dreamvm-interp`: 10 entries (unchanged from v0.1).
  - `dreamvm-process`: 6 entries (spawn / linked-exit / DOWN /
    demonitor-flush / trap_exit-to-message / normal-exit).
  - `dreamvm-mailbox`: 8 entries (FIFO + selective-skip + save-
    pointer mechanics).
- Smoke-test discipline pass (per
  `docs/process/smoke-test-discipline.md`): 2 personas (day-1 v0.3
  OTP-behaviour implementor + GC-stress evaluator) read the
  substrate; verdicts BLOCKED + AMBIGUOUS with all findings routed
  to v0.3 chunks with concrete engineering reasons.
- Criterion benchmark harness (C4) with per-crate benches under
  `crates/dreamvm-{interp,bif-erlang,mailbox,gc}/benches/`. Uses
  `iter_batched` to keep input construction outside the timed
  region; baseline numbers feed ADR 0009's measurement gate.

### Known issues deferred to v0.3

- **v0.3 D1 (ring.beam end-to-end)**: the C1 `ring.beam` fixture
  runs the full v0.2 substrate (spawn-intent handoff, scheduler,
  dispatch_loop receive-handling, wakeup on message arrival) but
  returns a Pid where it should return the hop count. Suspected:
  function-exit register convention with case + receive + spawn
  sequence in `dreamvm-interp` / `dreamvm-ir` lowering. Needs a
  focused debug pass with a smaller reproduction case.
- **v0.3 D2 (GC trigger wire-up)**: `dreamvm-gc` ships correct
  collection semantics but the scheduler does not yet call
  `gc_minor`/`gc_major` between slots, and the `ResourceDropHook`
  from `dreamvm-resources` is not installed into `ProcessHeap` by
  the scheduler. The 17 unit tests are the only exercise; no real
  `.beam` workload exercises the trigger. Wire-up + ResourceDropHook
  installation + GC-stress differential oracle land together at D2.
- Process BIF surface expansion (process_flag, monitor/2,
  demonitor/1, exit/2, link/1, unlink/1, spawn_link/3): bundled
  with the `#[bif(wants_process = true)]` macro extension and the
  v0.3 signal queue.

### Toolchain

- Rust 1.85+ (edition 2024).
- OTP 28.3 (pinned via `mise.toml`).
- Elixir 1.19.4-otp-28 (pinned via `mise.toml`).
- Gleam 1.15.0 (pinned via `mise.toml`).

## [0.1.0] -- 2026-05-26

The bootstrap release. Proves the end-to-end loader → IR →
interpreter → BIF path with a Rust BEAM-compatible VM that loads
`.beam` files compiled by the canonical Erlang toolchain and runs
them.

### Headline

`dreamvm-cli run factorial.beam factorial:fact/1 20` prints
`2432902008176640000`, matching C BEAM exactly.

### Crates shipped (11)

Foundation (layer 4-5):
- `dreamvm-term` -- `Term(Repr)` + in-VM identity wrappers
  (`AtomIndex`, `Pid`, `Ref`, `Port`, `BifRef`). BEAM term ordering
  with deterministic Rust-Ord tie-breaks.
- `dreamvm-loader` -- `.beam` file loader producing `ModuleRepr` +
  `ModuleRegistry`.
- `dreamvm-atom-table` -- sharded in-VM atom table with index-
  recycling GC and ABA-safe generation counter.
- `dreamvm-error` -- three-class exception machinery (error / exit /
  throw) with OTP-faithful `freason` bit layout and pre-built
  exception constructors.

IR + BIFs (layer 6):
- `dreamvm-ir` -- fixed-size IR `Instruction` enum + lowering from
  `erly_beam_disasm::Instruction`; `BifResolver` trait for BIF
  resolution at lowering time.
- `dreamvm-bif-erlang` -- 18 hand-written BIFs from `erlang:`
  (arithmetic, comparison, type tests, exception-raising).

Runtime (layer 7):
- `dreamvm-interp` -- synchronous bytecode interpreter; handles
  Move / Allocate / Deallocate / Call / CallOnly / CallExt /
  CallExtOnly / Return / IsEqExact / IsInteger / IsAtom / SelectVal /
  GcBif1 / GcBif2 / Bif1 / Bif2.
- `dreamvm` -- top-level `Vm` facade. Non-generic public surface;
  per-pool machinery encapsulated behind the Vm handle.

Application (layer 8):
- `dreamvm-cli` -- the `dreamvm-cli` binary. `run` and `inspect
  chunks / atoms / ir` subcommands.

Test infrastructure (exempt from layer rule):
- `dreamvm-test-fixtures` -- committed `.beam` fixtures + `.erl`
  sources (factorial, arith, compare, guards, exceptions); xtask
  `gen-fixtures` regenerates against pinned OTP.
- `dreamvm-test-harness` -- BDD-shaped fluent helpers
  (`given_module`.`when_called`.`then_returns`/`then_exception`),
  oracle TOML deserialization, `assert_matches_oracle`.

### Discipline

- 11 ADRs (0001-0008 plus 0033 MSRV bump).
- Stewardship docs (posture, goals, scope-and-completeness, BEAM
  compatibility, trust, resilience, performance, simplicity, test,
  ecosystem citizenship).
- Process docs (bootstrap, loop, plan, smoke-test-discipline).
- Layer rule enforced by `cargo xtask check-layers`.
- Differential oracle coverage:
  - `dreamvm-bif-erlang`: 34 entries against OTP 28.3.
  - `dreamvm-interp`: 10 entries against OTP 28.3.
- GitHub Actions CI workflow runs `just preflight` (fmt + build +
  clippy `-D warnings` + test + check-layers).
- All 11 v0.1 scope docs at `Status: ready` per ADR 0005's release-
  readiness checklist.

### What v0.1 does NOT include

Per the milestone roadmap, the following land in subsequent
milestones:

- Process spawning, mailboxes, message passing (v0.2 --
  `dreamvm-process`, `dreamvm-mailbox`, `dreamvm-sched`).
- Generational garbage collection (v0.2 -- `dreamvm-gc`).
- The `#[bif]` proc-macro (v0.2 -- `dreamvm-bif-macro`).
- Distribution + OTP behaviours (v0.3 -- `dreamvm-distribution`,
  `dreamvm-node`, gen_server / supervisor / etc.).
- ETS (v0.3 -- `dreamvm-ets`).
- Hot code reload (v0.3 -- `dreamvm-code-server`).
- Cranelift JIT (v0.4 -- `dreamvm-jit-cranelift`).
- TLS distribution + pg + Phoenix LiveView clustered (v0.5 --
  the headline acceptance test).

### Toolchain

- Rust 1.85+ (edition 2024).
- OTP 28.3 (pinned via `mise.toml`).
- Elixir 1.19.4-otp-28 (pinned via `mise.toml`).
- Gleam 1.15.0 (pinned via `mise.toml`).

### Acknowledgements

DREAM consumes erly foundation crates via path dependency:
`erly-symbols`, `erly-etf`, `erly-beam-format`, `erly-beam-disasm`.
The two-workspace shape (DREAM standalone, erly standalone) is
documented in ADR 0006 and the erly-consumption design notes.
