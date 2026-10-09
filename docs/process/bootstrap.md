# Repository orientation

This page helps a maintainer resume work without relying on an earlier session.
Read [AGENTS.md](../../AGENTS.md) first for the project contract, build commands,
and common pitfalls.

This repository is self-contained. No home-directory bootstrap, session plan,
or external documentation checkout is required or authoritative for grounding.

## Project posture

DREAM is a Rust implementation of a BEAM-compatible virtual machine built on
erly foundation crates. Compatibility is the default: a `.beam` file should
observe the same behavior on DREAM and the pinned OTP release unless a feature
is explicitly documented as an additive DREAM extension.

`v0.7.0` is the latest tagged internal milestone. v0.8 Rust and BEAM
interoperability is the current program. [The roadmap](../design/roadmap.md)
maps milestone outcomes; [plan.md](plan.md) and [backlog.md](backlog.md) own
current priorities and unfinished work.

The main engineering constraints are:

- layered dependencies checked by `cargo xtask check-layers`;
- canonical atom, pid, port, and reference identities from `erly-symbols`;
- real `.beam` fixtures for bytecode execution tests;
- differential testing where behavior must match OTP;
- safe Rust by default, with benchmarked and feature-gated exceptions;
- no public API compatibility shims before 1.0 when a cleaner design is
  available.

The stewardship documents under [`docs/stewardship/`](../stewardship/) explain
the reasoning and boundaries in more detail.

## Resume current work

- Inspect `git status --short`, the current diff, and recent commits. Preserve
  unfamiliar worktree changes. The main checkout may already be on the active
  work branch; do not reset it to `main`, create a routine recovery branch, or
  stash work merely to obtain a clean-looking start.
- Read [plan.md](plan.md) for the active project direction.
- Follow the relevant [maintainer plan](../plans/) for the current focused arc.
- Read the relevant [crate scope document](../crates/) before changing a crate.
- Consult [backlog.md](backlog.md) when selecting or placing durable unfinished
  work.
- Read relevant [ADRs](../decisions/) when a design boundary is involved.
- Verify any status claim against current code and tests before acting on it.

`plan.md` is intentionally brief. Git owns chronology, ADRs own decisions, and
the backlog or crate scope documents own unfinished work. Do not reconstruct a
session log in the plan.

File 02 is accepted at the C1 authority and deletion boundary on the
production C3 resident base. Ordinary execution uses the sole B5 process heap,
complete root inventory, canonical Fragment transfer, resident and RunLease
contracts. The replaced owning-term, collector, callback, selector, and
fallback authorities are deleted. Integrated gate, workspace tests and
serialized preflight validate the authority composition and its pinned-OTP
behavior. Subsequent affected
interpreter, CLI, lint and density checks qualify the complete match-spec
owner cold-storage correction; acceptance reuses the unaffected preflight
evidence.

Ordinary CLI run and daemon accounts use the qualified global allocation
provider and original-owner contexts. `erlang:memory` reports live requested
blocks without double-charging shared imports. Independent embedded runtimes
remain unsupported unless actual global observation and complete adapter
contexts are certified. File 02 stops here; file 03 `ProcessHome`, later
resident movement, C2 policy and C5 native execution remain separate work.

## Environment

- Run `mise install` for the Erlang, Elixir, Gleam, cargo-nextest, and other
  tools pinned in `mise.toml`. Use `mise current` to inspect the active
  versions.
- Keep the erly checkout available at `../erly/`; DREAM uses path dependencies
  during development.
- OTP source used for compatibility research lives at
  `~/github/erlang/otp/`. Verify behavior there rather than relying on memory.
- Use targeted affected tests while iterating. Branch checkpoints may be
  incomplete or known-red and do not require `just gate`. For a file 02
  runtime-authority candidate, batch `just gate` and workspace nextest. Use
  `just preflight` once for the final file 02 acceptance or another explicit
  release boundary.
- `just preflight` is the strict release-validation path. It fails up front if
  a pinned language install, the offline Hex fixture cache, `cargo-nextest`, or
  Unix PTY support is missing. Before that strict check, it installs missing
  Hex and rebar3 archives, prepares the Hex registry cache, and downloads
  packages named by the committed fixture locks. Use
  `cargo xtask check-preflight-prerequisites` for a read-only check of that
  environment.
- Verify that Cargo's target and temporary directories are on disk rather than
  the RAM-backed `/tmp`; [AGENTS.md](../../AGENTS.md) documents worktree
  isolation. The `just` recipes set `TMPDIR` automatically. In the main
  checkout, the init and guard scripts intentionally no-op and the alias-only
  Cargo config otherwise resolves to an in-tree target. Check for a concurrent
  Cargo, rustc, or nextest user, then export
  `CARGO_TARGET_DIR=/home/devuser/dream-main-disk` and
  `TMPDIR=/home/devuser/dream-main-disk/tmp` before building. Coordinate or
  wait if that warm cache is already in use.
- Performance measurement needs Linux `perf` (the `scripts/perf-*.sh` harness
  counts `task-clock:u`/`cycles:u`/`instructions:u` on child processes, which
  works at the default `kernel.perf_event_paranoid=2`; `perf record -g`
  profiling needs `1` or `CAP_PERFMON`). On hybrid P/E-core CPUs read the
  counter rules in
  [quiet-host-measurement.md](../perf/quiet-host-measurement.md) before
  trusting any number. `just release-pgo` additionally needs
  `rustup component add llvm-tools`.
- Elixir and Gleam compiler sources for compatibility research live at
  `~/github/elixir-lang/elixir/` and `~/github/gleam-lang/gleam/`; like the
  OTP checkout, cite them instead of memory.

## Find the right documentation

- [Documentation index](../README.md): task and audience routes.
- [Architecture](../design/architecture.md): crate layers and ownership.
- [Roadmap](../design/roadmap.md): milestone direction.
- [Maintainer plans](../plans/): active and intentionally paused focused arcs.
- [Rust interop](../reference/rust-sdk/README.md): native SDK and Rust/BEAM boundary.
- [Working loop](loop.md): implement, verify, route findings, and commit.
- [Orchestration](orchestration.md): parallel worktree and integration rules.
- [Upstream issues](upstream-issues.md): findings to report or follow
  upstream.
- [Upstream footguns](upstream-footguns.md): surprising ecosystem behavior
  to audit when touching the same surface.

When context becomes uncertain, re-read the owning source, scope document, or
ADR. A quick check is cheaper than carrying a guessed invariant into code.
