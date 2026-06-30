# Design overview

DREAM (Daniel's Rusty Erlang Abstract Machine) is a Rust BEAM-
compatible VM. It loads `.beam` files compiled by the canonical
Erlang / Elixir / Gleam toolchains, speaks Erlang distribution
(EPMD + dist + RPC), and participates as a real BEAM node in
clusters.

## Why DREAM

Prior Rust BEAM-runtime attempts (Lumen, Erjang) stalled before
becoming production tools. What's different now:

- **erly exists.** Foundation crates (`erly-symbols`, `erly-etf`,
  `erly-beam-format`, `erly-beam-disasm`, `erly-erldist`,
  `erly-types`, plus the host-tier crates DREAM consumes for file
  I/O, pg, RPC, EPMD, observability, and crash-dump generation)
  handle protocol / format / identity / type-lattice work that
  prior attempts built from scratch. DREAM starts with a substantial
  fraction of the C BEAM's substrate already implemented in Rust.
- **Cranelift is production-grade.** Wasmtime-backed, mature,
  ergonomic. Lumen used MLIR; Cranelift was not production-shape
  when Lumen started. DREAM gets a better JIT substrate than any
  prior attempt.
- **OTP's own JIT (`beam_asm`, OTP 24+) is documented.** The
  implementation is open-source; the design decisions are written
  down. DREAM can study the modern hot path rather than guessing.
- **erly-types lattice.** Set-theoretic type lattice from erly
  feeds DREAM at JIT time: type-specialized dispatch, BIF
  runtime-check elision, dead-code elimination at load.
- **Pre-1.0 design freedom.** No backcompat constraints
  pre-1.0; design decisions can move freely.

These don't guarantee success but they make the starting position
much further along.

## The compatibility contract

DREAM is BEAM-compatible by design. `.beam` files DREAM loads
produce behaviourally-equivalent results to C BEAM on the same
inputs. Where DREAM extends BEAM (typed mailboxes, native Rust
processes, pluggable schedulers, JIT-specialized dispatch), the
extensions are **additive**: pure-BEAM code observes BEAM semantics
unchanged.

The discipline that holds this up is differential testing against
the pinned OTP version (ADR 0008). Every BIF, every observable
bytecode behaviour, every protocol-format interaction has a
committed oracle file produced by driving real `erl -noshell`
against curated inputs. Tests assert DREAM matches; diffs to the
oracle are audited explicitly.

## Where DREAM is today

v0.1 through v0.6 have shipped (v0.6.0 tagged 2026-06-30, an
internal milestone gate). v0.6 is the production-grade OTP-fidelity
milestone: DREAM as a drop-in BEAM replacement, full OTP parity with
no known incompatibilities, multi-node Phoenix LiveView with
cross-node presence, and an empty BEAM-shaped parity backlog. Perf
was a REPORT for v0.6, not a gate.

**v0.7 is the current target: the performance + native-code
release.** The goal is parity-or-better -- as fast as C BEAM, or as
fast as safe Rust gets, with unsafe wins behind feature gates (ADR
0023, dropping the v0.6 1.5x ceiling); the headline levers are the
type-specializing JIT and the R6 scheduler-scaling work, plus NIFs.
The program lives in `docs/perf/`. 1.0 follows v0.6 after the API
soak per ADR 0007.

What v0.6 explicitly includes:

- **BEAM-compat parity sweep.** Every observable divergence from
  C BEAM on a `.beam` input gets surfaced and closed. The latent
  format / semantic / error-shape gaps that v0.5 deferred ("happens
  to work on ASCII," "Phoenix doesn't hit this path," "single-tenant
  is fine") are the headline.
- **Compat-binary tree.** `erl`, `erlc`, `iex`, `elixir`, `mix`,
  `gleam`, `epmd`, `heart`, `run_erl`, `to_erl` -- the binaries a
  BEAM developer reaches for. Elixir and Gleam runtimes compose
  on `erl`, so the work mostly collapses to a faithful `erl`, an
  `erlc` decision (shim system / embed / document), and packaging.
- **VM startup flags + boot config.** `+P`, `+Q`, `+S`, `+K`,
  `+M*`, `vm.args`, `.erlang.cookie`, `-pa` / `-pz`, `-eval` / `-s`
  / `-run`, `-config`.
- **Cluster ops primitives.** What BEAM ships and operators reach
  for: `release_handler` / rolling upgrade, drain, node health,
  dynamic add / remove. Not DREAM-specific tooling beyond what
  BEAM provides.
- **BEAM observability.** `:dbg`, `:recon`, `:fprof`, `:eprof`,
  `:lcnt`, `:msacc`, `observer_cli`, `erlang:trace/3`,
  `erlang:system_profile/2`, SASL error reports, `erl_crash.dump`.
  Erly provides several host-tier crates here (`erly-fprof`,
  `erly-eprof`, `erly-msacc`, `erly-crashdump`); DREAM consumes
  + wraps.
- **Multi-scheduler execution.** Threaded scheduler pool. BEAM
  has had this since R12 (2007). Single-scheduler will lose the
  perf comparison on multi-core hardware regardless of JIT tier.
- **Performance parity.** Comparable-or-better than C BEAM on the
  named workloads (LiveView IO, compute-bound microbenchmarks,
  distribution throughput, process spawn / exit rate). See
  `docs/stewardship/performance-bar.md`.

What v0.6 explicitly **does not** include (out of scope, not
deferred):

- **Multi-tenant primitives** (per-tenant resource limits, sandbox
  primitives, audit-log infrastructure). Out of the BEAM-parity
  scope; revisited from external sources if DREAM ever serves a
  multi-tenant deployment shape.
- **WASM, embedded microcontroller, unikernel** targets.
- **DREAM-specific OpenTelemetry / observability stack** beyond
  what BEAM ships. Telemetry handlers fire correctly per BEAM
  contract; new DREAM-shaped surfaces are out.

Some items are **CONTINGENT on the v0.6 perf bar**:

- **JIT Tier 2** (type-specialized dispatch). Lands if the perf
  bar requires it; skipped if Tier 1 plus LatencyPolicy plus
  multi-scheduler meets the gate.
- **X-register file scale** (NaN-boxing / tagged pointer rep).
  Same trigger.
- **Per-pool GC variation, CATree ETS, lock-free atom-table read
  path**, etc. All gated by measurement, not promise.

## Architecture in one paragraph

DREAM is structured as a layered Cargo workspace. The foundation
layers (4-5) own term representation, atom tables, exception
machinery, and `.beam` loading -- consuming only erly crates. The
runtime layer (6-7) owns IR, BIFs, the interpreter, and the top-
level library facade. The application layer (8) is the CLI binary.
Distribution (layer 10) shipped at v0.3; JIT (layer 11) shipped at
v0.4; the `dreamvm-node-substrate` seam (layer 7+) is the
post-v0.5 north star that converges DREAM onto erly's OTP-service
hosts.

The layer rule is enforced by `cargo xtask check-layers`; see
ADR 0001 and `docs/design/01-architecture.md` for the layer map.

## What ships when

The milestone arc (full detail in `docs/design/02-roadmap.md`):

- **v0.1**: factorial end-to-end. Loader + IR + interpreter + ~10
  BIFs. Shipped.
- **v0.2**: real processes. Spawn / send / receive / link /
  monitor. Generational GC. `#[bif]` macro. Shipped.
- **v0.3**: distribution begins. OTP behaviours (gen_server,
  supervisor, gen_statem, application). First curated NIFs.
  Shipped.
- **v0.4**: Cranelift JIT (Tier 1). TLS dist. pg cluster groups.
  Hot reload polish. Shipped.
- **v0.5**: Phoenix LiveView acceptance test. Full Phoenix stack
  clustered. Shipped.
- **v0.6**: production-grade. Drop-in BEAM replacement; full OTP
  parity; comparable-or-better perf vs C BEAM; empty BEAM-shaped
  backlog. Current target.
- **v1.0**: stability commitment per ADR 0007 (triggers after v0.6
  ships + ~3 months API soak + at least one external production
  consumer).

## Design docs in this directory

- `docs/design/00-overview.md` -- this file.
- `docs/design/01-architecture.md` -- crate map and layer tiers.
- `docs/design/02-roadmap.md` -- milestone arc, v0.6 scope detail.
- `docs/design/03-concurrency-run-loop.md` -- the K1 unified run loop:
  BIF trap-and-resume, reduction accounting, combined node drive.
- `docs/design/cluster-atomic-load.md` -- `code:atomic_load/1` single-
  node semantics, cross-node atomicity options (OTP `release_handler`
  vs DREAM 2PC), `restart_emulator` / `restart_new_emulator` handling.
