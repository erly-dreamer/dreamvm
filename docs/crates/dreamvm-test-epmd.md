# dreamvm-test-epmd

Status: ready
Milestone: v0.5 (extracted at C2 from the duplicated per-crate harness)
Layer: exempt -- test infra (per ADR 0001)

## What this crate is

The shared private-EPMD harness for the distribution and node
integration suites. `dreamvm-node` (`DreamNode::listen` registers with
EPMD) and `dreamvm-distribution` (`DistServer::bind` registers via the
public erly `bind`) both need a live `epmd` daemon for their acceptor
tests. This crate runs a *private* `epmd` on an ephemeral port and tears
it down on drop, so the suites never touch a system-wide daemon and can
run in parallel. It is the single source of truth the two suites consume
as a `[dev-dependencies]` entry; previously the harness was duplicated as
`tests/common/mod.rs` under both crates.

## Scope

### API surface (`src/lib.rs`)

- `otp_command(program) -> Command` -- builds a `Command` for an OTP
  program, routed through `mise exec` when `ERLY_OTP_VERSION` is set so
  CI runs against the pinned OTP.
- `EpmdGuard` -- a private `epmd` daemon on an ephemeral port, killed on
  drop. Constructed via `start_on_free_port()` (the only public
  constructor); exposes `addr()` and `client()`. The free-port pick and
  the daemon bind are racy in isolation, so the raw `start(port)` form
  and the `free_port()` helper it relies on are private: every consumer
  goes through `start_on_free_port()`, which fences the pick-and-bind
  window behind a process-wide gate.
- `epmd_available() -> bool` -- PATH probe; tests self-skip when `epmd`
  is absent (headless-CI convention).
- `initiator_dflags() / initiator_identity(node)` -- the initiator-side
  distribution flags and handshake identity an erly client uses to dial
  DREAM.

### OTP reference

EPMD registration follows `lib/kernel/src/erl_epmd.erl` (`?EPMD_ALIVE2_REQ`).

## Out of scope

### Out of domain

- **Production EPMD client / server.** The real EPMD interop lives in
  erly (`erly-epmd-tokio`); this crate only orchestrates a throwaway
  daemon for tests and wraps that client.
- **A differential oracle.** This is test scaffolding, not a
  behaviour-must-match surface; ADR 0008 does not apply.

## Definition of done

- [x] Private `epmd` lifecycle (`EpmdGuard`) with drop-time teardown and
      a free-port-pick/bind race guard.
- [x] PATH-probe self-skip so the suites run headless without `epmd`.
- [x] Initiator dflags + identity helpers shared by both consumers.
- [x] Consumed as a `[dev-dependencies]` entry by `dreamvm-node` and
      `dreamvm-distribution`; no `tests/common/mod.rs` duplication remains.

## Runtime stance

Test-only. No non-test dependents (consumed solely via
`[dev-dependencies]`), so ADR 0005's scope-doc-before-dependents trigger
does not fire; this doc exists for parity with the rest of the workspace.
`unwrap`/`expect` are acceptable per the test-tooling carve-out in
`docs/stewardship/resilience.md`.

## Dependencies

- `erly-epmd-tokio` -- the real EPMD client (`EpmdClient`).
- `erly-erldist-tokio` -- `DFlag` / `DFlags` / `HandshakeIdentity`.
- `erly-symbols` -- canonical `NodeName`.
