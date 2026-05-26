# Changelog

All notable changes to DREAM are documented here. Format roughly
follows Keep a Changelog; pre-1.0 versioning per ADR 0007.

## [0.3.0] -- 2026-05-27

The stdlib-core + distribution-begins + first-NIFs + OTP-behaviour-
substrate release. Ships 10 new crates and the substrate for OTP
behaviours (gen_server / supervisor / gen_statem / application) to
run on DREAM at the callback-body level. Full behaviour-loop
end-to-end + cross-node distribution defer to v0.4 with documented
engineering reasons (the ~30 BEAM opcodes the OTP behaviour modules
emit are enumerated for the v0.4 interp-coverage chunk).

### Headline

The v0.1 factorial(20) and v0.2 ring(3,300) headlines continue to
ship correctly. New v0.3 acceptance via the release binary at the
callback-body level:

```
$ dreamvm-cli run g1_counter.beam g1_counter:init/1 '[]'
{ok,0}

$ dreamvm-cli run g1_crasher.beam g1_crasher:init/1 '[]'
{ok,alive}
```

Callback-body verification (gen_server `init/1`, `handle_call/3`,
`handle_cast/2`, `terminate/2`) passes on the v0.3 substrate -- the
process-BIF surface, signal queue, ETS, persistent_term, and
code-server two-version model all execute the standard OTP module
bodies correctly. The full gen_server.behaviour boot loop (mailbox
round-trip through `gen:do_call` etc.) lands at v0.4 alongside the
opcode-coverage chunk.

### Crates added (10)

Foundation BIFs (layer 6):
- `dreamvm-bif-lists` -- 38 `lists:*` BIFs on `#[bif]` (load-bearing
  subset for OTP behaviours + Phoenix-readiness survey); higher-order
  functions deferred to v0.4 pending `Dispatcher::apply_fun`.
- `dreamvm-bif-maps` -- 18 `maps:*` BIFs on `#[bif]`; sorted-Vec map
  repr via `Repr::Map(Vec<(Term, Term)>)`; higher-order deferred.
- `dreamvm-persistent-term` -- 7 BIFs (get/0-2, put/2, erase/0-1,
  info/0). Global K-V with `RwLock<HashMap>`; heap-scan-on-write
  coordination deferred to v0.5+ (deep-copy-on-get is correct at v0.3
  scale per `Term::clone()` deep-ownership semantics).
- `dreamvm-bif-crypto` -- `crypto:hash/2` (sha/sha1/sha256/sha512/
  md5/sha3_256/sha3_512) + `strong_rand_bytes/1` via `ring`;
  streaming hash + HMAC + bignum deferred to v0.4 with the
  `Repr::Resource` extension.
- `dreamvm-bif-jiffy` -- `jiffy:encode/1` + `decode/1` via
  `serde_json`. Full term-JSON mapping including maps; 35 unit tests
  + 22 oracle entries.

Mid-stack subsystems (layer 7):
- `dreamvm-ets` -- four logical table types (set / bag /
  duplicate_bag / ordered_set) over Hash + BTreeMap backends with
  table-level rwlock. Match-spec compiler + interpreter (list-body
  shape per OTP); 20 BIFs incl. `select/2`, `match/2`; heir /
  give_away protocol; owner-exit signaling. `update_element` +
  CATree deferred to v0.4.
- `dreamvm-code-server` -- two-version module model (curr + old);
  soft / hard purge with module-precise process-stack scanning;
  on_load detection + rollback (Fail restores old -> curr); boot-
  script interpreter (8 instruction types); `erts_code_purger`
  equivalent as sub-module.
- `dreamvm-port` -- Erlang Port driver mechanism via
  `tokio::process::Child` + pipe I/O; 5 BIFs (`open_port/2`,
  `port_command/2`, `port_close/1`, `port_info/1-2`). Owner-EOL
  hook API present; scheduler wiring deferred to G1+.

Distribution (layer 8):
- `dreamvm-distribution` -- initiator-only client. Consumes erly
  Wave 2 (`erly-erldist-tokio`, `-epmd-tokio`, `-rpc-tokio`).
  Bridges incoming dist control messages to the in-VM process model;
  19 unit tests; visible-node mode deferred to v0.5.
- `dreamvm-node` -- per-node coordinator. Wraps `erly-node-tokio`;
  owns per-peer dist connection pool (single-peer at v0.3); routes
  incoming dist signals to `dreamvm-mailbox` via the E2 signal
  queue path; populates `pending_signal_wakeups` so the scheduler
  wakes parked-on-receive processes (closes the C1->C2 contract).

### v0.1/v0.2 crates that grew at v0.3

- `dreamvm-interp` -- D1 ring.beam fix (`CallExt` + `Send` IP
  advancement bug); E2 dispatcher signal-drain at `LoopRec`; F1
  process-BIF wakeup drain; G1 `Repr::Map` introduction (sorted by
  `Term::cmp` per the bif-maps invariant).
- `dreamvm-sched` -- D2 GC trigger wireup (`gc_minor`/`gc_major`
  between slots with `ResourceDropHook` slot); C2 signal-wakeup
  drain path.
- `dreamvm-gc` -- D2 ResourceDropHook contract finalised.
- `dreamvm-process` -- E2 signal queue (typed `Signal` enum: Exit /
  Down / Monitor / Link / Unlink) + `pending_signal_wakeups` stash
  + `trap_exit` gating. F1 module-precise purge check.
- `dreamvm-mailbox` -- E2 signal queue separation.
- `dreamvm-bif-erlang` -- F1 process-BIF expansion onto
  `#[bif(wants_process = true)]`: migrated 3 v0.2 hand-rolls +
  added 13 new BIFs (process_flag, monitor/2-3, demonitor/1-2,
  exit/2, link/1, unlink/1, spawn_link/3, send/3, cancel_timer/2,
  process_info/2, function_exported/3). Closes the v0.2 partial-
  ADR-0003 exception.
- `dreamvm-bif-macro` -- E1 `#[bif(wants_process = true)]` macro
  extension.
- `dreamvm-bif-traits` -- E1 trait surface adjustments.
- `dreamvm-term` -- G1 `Repr::Map` materialised in lowering.
- `dreamvm-ir` -- G1 Map literal lowering (sorted-Vec per
  bif-maps invariant).
- `dreamvm-loader`, `dreamvm-test-fixtures`, `dreamvm-test-harness`,
  `dreamvm`, `dreamvm-cli` -- G1 grew fixtures + acceptance tests +
  the `otp/` fixture prefix in the harness.

### Discipline

- 9 ADRs (0001-0009, no new ADRs at v0.3). ADR 0003 v0.2 partial-
  compliance exception closes when F1 migrates the 3 hand-rolled
  process BIFs onto `#[bif(wants_process = true)]`.
- Per-crate scope docs (ADR 0005) for all 26 v0.3-shipping +
  v0.3-grown crates, walked through the 7-item Definition of Done
  at Z3.
- Layer rule enforced (`cargo xtask check-layers`). Layer map adds:
  layer 6 (bif-lists, bif-maps, persistent-term, bif-crypto,
  bif-jiffy); layer 7 (ets, code-server, port); layer 8
  (distribution, node alongside cli).
- Differential oracle coverage (ADR 0008): consolidated via Z1's
  new `gen-all-oracles` xtask subcommand. 11 OTP-backed oracles
  pass against OTP 28.3 + 3 hand-curated (jiffy, distribution,
  node) with documented engineering reasons.
- Smoke-test discipline pass (Z2): 2 personas (day-1 v0.4
  implementor + Phoenix-readiness evaluator). Findings routed:
  TCP listener BIFs gap (v0.4 scope clarification); `Repr::Resource`
  extension as v0.4 P1; ETS BIF-shim `#[bif]` wiring as v0.4 sweep.
- Worktree-isolated parallelism pattern validated: 4-5 chunks ran
  concurrently in isolated git worktrees with rebase + ff-only
  merge back, preserving linear history.

### Known issues deferred to v0.4

- **Full OTP behaviour-loop end-to-end**: ~30 BEAM opcodes that
  `gen_server.beam` / `proc_lib.beam` / `supervisor.beam` emit are
  not yet in `dreamvm-interp`'s dispatch table. Enumerated in
  `docs/crates/dreamvm-interp.md`'s v0.4 opcode-coverage section.
- **Cross-node dist round-trip integration test**: a sibling-`erl`-
  spawn acceptance test is needed; deferred to a v0.4 G1-style
  chunk.
- **`Repr::Resource(ResourceRef)` variant**: blocks streaming hash,
  `bif-ssl`, `bif-public-key`, `bif-asn1`, stateful NIFs.
- **TCP listener BIFs** (`inet:*`, `gen_tcp:*`, `socket:*`): not
  owned by any v0.3 chunk. Needed for any Phoenix HTTP serving.
- **HMAC** (`crypto:mac/4`): blocks Plug.Crypto, Phoenix.Token,
  signed cookies.
- **Fun-invocation surface** (`Dispatcher::apply_fun` at layer 7
  callable from layer-6 BIFs): blocks higher-order lists/maps BIFs.
- **ETS `update_element/3`, `update_counter/3-4`, CATree**: blocked
  on per-shard locking design.
- **JIT-amenable Term representation + GC<->JIT contract**: v0.4 JIT
  pre-foundation work.

### Toolchain

- Rust 1.85+ (edition 2024).
- OTP 28.3 (pinned via `mise.toml`).
- Elixir 1.19.4-otp-28 (pinned via `mise.toml`).
- Gleam 1.15.0 (pinned via `mise.toml`).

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
