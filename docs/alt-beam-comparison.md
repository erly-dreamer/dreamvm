# Alternative BEAM runtime comparison

A factual snapshot of known alternative BEAM runtimes and closely
related projects. Intended for Persona 3-style evaluators (academic
survey, competitive positioning) and for internal orientation when
the question arises.

**Scope note.** This table covers projects that implement or have
attempted to implement a BEAM-compatible *runtime*: something that
can load and execute `.beam` bytecode directly, or that targeted that
goal. Projects that compile *to* BEAM (Gleam, Caramel, Alpaca) are
listed separately below; they run on C BEAM, not on their own runtime.

## Runtime comparison

| Project | Language | Execution strategy | BEAM compat target | Multi-scheduler | Status |
| ------- | -------- | ------------------ | ------------------ | --------------- | ------ |
| C BEAM (OTP ERTS) | C + inline ASM | Interpreter + native JIT (OTP 24+, x86-64 / aarch64) | Reference implementation | Yes (SMP, default +S N) | Active; OTP 28 current as of 2026 |
| DREAM | Rust | Interpreter + Cranelift JIT (Tier 1 at v0.5; Tier 2 at v0.6+) | Full BEAM compat; differential oracle against pinned OTP (ADR 0008) | No (v0.5 single-scheduler; multi-scheduler at v0.6+) | Active; v0.5 ships a 3-node Phoenix LiveView cluster |
| Lumen | Rust | AOT compilation via MLIR; no process-scheduler runtime model | Subset of Core Erlang / Elixir; not full BEAM compat | N/A (AOT, no scheduler) | Stalled; last substantive commit late 2022; archived |
| Erjang | JVM (Clojure / Java) | Interpreter on the JVM; JVM threads as schedulers | Near-full BEAM compat target; tracked OTP 17-era ABI | Via JVM thread pool | Stalled; last release 0.4.0 (2015); effectively unmaintained |

### Notes on each project

**C BEAM (OTP ERTS).**  The reference.  Written in C with hand-
written x86-64 and aarch64 JIT assembler (`beam_asm`, landed OTP
24).  Preemptive M:N scheduling; SMP; generational GC per process.
Source: `https://github.com/erlang/otp`.

**DREAM.**  Ground-up Rust implementation.  Loads real OTP `.beam`
files; speaks Erlang distribution (EPMD + dist protocol + RPC);
participates as a real BEAM node in clusters.  Interpreter substrate
active; Cranelift JIT at Tier 1 (latency) from v0.4; Tier 2
(type-specialized dispatch via erly-types) at v0.6+.  Compatibility
target is full BEAM fidelity: differential testing against the
pinned OTP version gates every merge.  v0.5 ships the Phoenix
LiveView cluster acceptance test (3 nodes, mTLS, PubSub + Presence
cross-node, hot code reload).  Source: this repository.

**Lumen.**  A Rust-based compiler backend targeting native code
via MLIR (not a runtime VM).  The architecture was AOT compilation
from Core Erlang / Elixir source to native binaries -- a different
design axis than DREAM: no process scheduler, no dist, no dynamic
code loading at runtime.  Stalled before reaching a usable state;
the organisation that backed it (EIR, then Dockyard) pivoted away.
Last substantive activity: late 2022.  Repository:
`https://github.com/GetFirefly/firefly` (formerly `lumen`).
Status verified against repository commit history and GitHub
archive state (no commits 2023+).

**Erjang.**  A JVM-based BEAM implementation written in Java /
Clojure.  Tracked OTP compatibility through the OTP 17 era and
implemented a substantial BIF set.  JVM threads served as the
scheduler; NIFs were bridged via JNI.  Effectively unmaintained
since 2015-2016; the last tagged release is 0.4.0.  Repository:
`https://github.com/trifork/erjang`.

## Compile-to-BEAM languages (not separate runtimes)

These projects compile a non-Erlang source language to `.beam`
bytecode and run on C BEAM (or any BEAM-compatible runtime, including
DREAM).  They are not BEAM runtimes themselves.

- **Gleam** (`https://github.com/gleam-lang/gleam`).  A statically-
  typed language compiling to `.beam` (and also to JavaScript).
  Active.  There is no separate "GleamVM"; Gleam programs run on
  standard OTP ERTS or any BEAM-compatible runtime.  DREAM runs
  Gleam-compiled `.beam` files under the same BEAM-compat contract
  as Erlang / Elixir output.

- **Caramel** (`https://github.com/AbstractMachinesLab/caramel`).
  An OCaml-surface language that compiled to Core Erlang (and then
  to `.beam`).  Not a runtime.  Development is stalled; the
  repository has not seen significant activity since 2022.  DREAM
  does not integrate with it directly; Caramel-compiled `.beam` files
  would load under normal BEAM-compat rules.

- **Alpaca** (`https://github.com/alpaca-lang/alpaca`).  An ML-
  family language compiling to Core Erlang / `.beam`.  Stalled.

## What this table is not

This is not a performance benchmark.  DREAM v0.5 records a ~1030ms
cold-start baseline (single-node, dist-less, no JIT warm-up); a
head-to-head throughput harness (DREAM vs C BEAM on the Phoenix
cluster benchmark) is queued for v0.6 per
`docs/stewardship/performance-bar.md`.  The Lumen and Erjang
projects never published a Phoenix-compatible baseline; comparison
is not meaningful for that axis.
