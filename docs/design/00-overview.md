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

`v0.7.0` is the latest tagged internal milestone. It delivered the
performance and native-code program: the type-specializing JIT,
multi-scheduler scaling, and the curated Rust-native NIF boundary. Detailed
tag history lives in `CHANGELOG.md` and the annotated tag; current measurements
live under `docs/perf/`.

v0.8 is the current target. It focuses on Rust and BEAM interoperability: the
`dreamvm-native` SDK, native process homes and lifecycle, mixed-language
assembly, embedding, examples, documentation, and test-suite work. Current
priorities live in `docs/process/plan.md`; the durable unfinished queue lives in
`docs/process/backlog.md`.

DREAM is still pre-1.0 and built from source. Read
`docs/known-limitations.md` before treating a milestone summary as a deployment
claim.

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
- **v0.6**: OTP-fidelity milestone, compatibility command tree, and
  multi-node Phoenix acceptance. Shipped.
- **v0.7**: performance, multi-scheduler scaling, and the curated
  Rust-native code boundary. Shipped.
- **v0.8**: Rust and BEAM interoperability, assembly, embedding,
  examples, and test-suite work. Current.
- **v0.9**: additive DREAM extensions and pre-1.0 structural polish.
- **v1.0**: stability commitment when ADR 0007's external-use, soak,
  and coordinated API-review conditions are met.

## Design docs in this directory

- `docs/design/00-overview.md` -- this file.
- `docs/design/01-architecture.md` -- crate map and layer tiers.
- `docs/design/02-roadmap.md` -- concise milestone map.
- `docs/design/03-concurrency-run-loop.md` -- the K1 unified run loop:
  BIF trap-and-resume, reduction accounting, combined node drive.
- `docs/design/cluster-atomic-load.md` -- `code:atomic_load/1` single-
  node semantics, cross-node atomicity options (OTP `release_handler`
  vs DREAM 2PC), `restart_emulator` / `restart_new_emulator` handling.
