# Changelog

All notable changes to DREAM are documented here. Format roughly
follows Keep a Changelog; pre-1.0 versioning per ADR 0007.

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
