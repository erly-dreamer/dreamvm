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
  `erly-types`) handle protocol / format / identity / type-lattice
  work that prior attempts built from scratch. DREAM starts with
  ~15% of the C BEAM's substrate already implemented in Rust.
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

## The v0.5 acceptance test

The headline target is a **3-node DREAM cluster running Phoenix
LiveView with Phoenix.PubSub + Phoenix.Presence across nodes, with
TLS, hot code reload, and the major BEAM strengths intact**.

If a `phoenix new myapp --live`-generated application can deploy
across 3 DREAM nodes, with cross-node Presence working, with code
reload working, with TLS endpoints serving -- DREAM is a drop-in
BEAM replacement for the canonical production stack.

Everything in the roadmap is shaped toward that acceptance test.
Tangential items (OpenTelemetry, multi-tenant primitives, WASM,
embedded microcontroller) are post-headline: they may come later,
but they are not on the path.

## Consumer profiles

Three notional consumer profiles, each with a worked example at
`~/projects/dreamvm-docs/worked-examples/`:

1. **Multi-tenant serverless platforms.** Function-execution
   platforms running untrusted user code. Multi-tenancy is the
   v0.5+ work (per `~/projects/dreamvm-docs/multi-tenant-security/`).
2. **Rust-first low-latency services.** Trading engines, embedded
   systems, hardware adjacency. Rust as the primary language with
   BEAM semantics on top for supervision and distribution.
3. **Single-binary CLIs.** Elixir-flavoured utilities shipping
   without bundling the C BEAM. Startup latency, static linking,
   cross-compilation.

The v0.5 acceptance test covers the OTP-application shape that all
three profiles depend on.

## Architecture in one paragraph

DREAM is structured as a layered Cargo workspace. The foundation
layers (4-5) own term representation, atom tables, exception
machinery, and `.beam` loading -- consuming only erly crates. The
runtime layer (6-7) owns IR, BIFs, the interpreter, and the top-
level library facade. The application layer (8) is the CLI binary.
Later milestones add the distribution tier (v0.3+), the JIT
(v0.4+), and the multi-tenant primitives (v0.5+).

The layer rule is enforced by `cargo xtask check-layers`; see
ADR 0001 and `docs/design/01-architecture.md` for the layer map.

## What ships when

The milestone arc (full detail in `docs/design/02-roadmap.md`):

- **v0.1**: factorial end-to-end. Loader + IR + interpreter + ~10
  BIFs. ~90 days.
- **v0.2**: real processes. Spawn / send / receive / link /
  monitor. Generational GC. `#[bif]` macro. ~3-4 months.
- **v0.3**: distribution begins. OTP behaviours (gen_server,
  supervisor, gen_statem, application). First curated NIFs.
  ~4-6 months.
- **v0.4**: Cranelift JIT. TLS dist. pg cluster groups. Hot
  reload polish.
- **v0.5**: Phoenix LiveView acceptance test. Full Phoenix stack
  clustered.
- **v0.6+**: production hardening, performance work,
  multi-tenant primitives.
- **v1.0**: stability commitment per ADR 0007.

## Where this design came from

This document synthesizes from `~/projects/dreamvm-docs/`, the
design exploration directory (~33 topic dirs, ~90 files, Phase 1-8
complete, smoke-tested across 5 personas). The braindumps are the
deep reference; the workspace docs (this one, the stewardship
docs, the ADRs, the scope docs) are the workspace-authoritative
posture for shipping work.

Both directories co-evolve. When implementation surfaces a new
design question, the answer goes back to `~/projects/dreamvm-docs/`
as a new topic doc or amendment to an existing one; the
workspace-side ADR / scope-doc references it.
