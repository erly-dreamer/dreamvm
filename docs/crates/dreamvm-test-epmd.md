# dreamvm-test-epmd

Status: ready
Milestone: v0.5 (extracted at C2 from the duplicated per-crate harness)
Layer: exempt -- test infra (per ADR 0001)

## What this crate is

The shared in-process EPMD harness for the distribution and node
integration suites. `dreamvm-node` (`DreamNode::listen` registers with
EPMD) and `dreamvm-distribution` (`DistServer::bind` registers via the
public erly `bind`) both need a live `epmd` daemon for their acceptor
tests. This crate runs the erly-owned EPMD daemon
([`erly_epmd_host_tokio::EpmdHost`]) *in process* on an ephemeral port
and tears it down on drop, so the suites never touch a system-wide
daemon, need no external OTP `epmd` binary, and can run in parallel. It
is the single source of truth the two suites consume as a
`[dev-dependencies]` entry; previously the harness was duplicated as
`tests/common/mod.rs` under both crates.

The in-process daemon speaks the real EPMD protocol (`ALIVE2_REQ`
register, `PORT_PLEASE2_REQ`, `NAMES_REQ`) and honours EPMD's
unregister-on-connection-close semantics (`epmd_srv.c:615-635`), so DREAM
nodes registering via `erly_epmd_tokio::EpmdClient` against the guard's
`addr()` behave exactly as they would against C `epmd`: the client
registration lifecycle is unchanged. The daemon runs on its own dedicated
current-thread tokio runtime on a background thread, so `EpmdGuard` is
constructible and droppable from any context -- a plain `#[test]`, a
`#[tokio::test]`, anywhere -- without nesting runtimes.

## Scope

### API surface (`src/lib.rs`)

- `EpmdGuard` -- an in-process `erly_epmd_host_tokio::EpmdHost` daemon
  bound to an ephemeral loopback port, shut down on drop. Constructed via
  `start()` (always succeeds; panics only on a genuine OS bind failure)
  or `start_on_free_port()` (the `Option`-returning alias retained for
  call-site source-compat -- always `Some` now). Exposes `addr()` and
  `client()`. There is no free-port-pick race: `EpmdHost::bind` binds
  `127.0.0.1:0` directly and reports the OS-assigned port, so the old
  pick-and-bind gate is gone.
- `initiator_dflags() / initiator_identity(node)` -- the initiator-side
  distribution flags and handshake identity an erly client uses to dial
  DREAM.

The external-OTP-`epmd` machinery (the `otp_command` builder, the raw
`start(port)`/`free_port()` pair, the pick-and-bind gate, and the
`epmd_available()` PATH probe with its self-skip) is removed: the daemon
is in-process, so `epmd` is always available and the consumer tests no
longer self-skip.

### OTP reference

EPMD registration follows `lib/kernel/src/erl_epmd.erl` (`?EPMD_ALIVE2_REQ`).

## Out of scope

### Out of domain

- **Production EPMD client / server.** The real EPMD interop lives in
  erly (`erly-epmd-tokio` client, `erly-epmd-host-{core,tokio}` daemon);
  this crate only orchestrates the daemon for tests and wraps the client.
- **The production daemon's embedded EPMD.** Embedding the in-process
  EPMD host in the `dreamvm-cli daemon` (so a deployed DREAM node hosts
  its own EPMD without the external binary) is a separate chunk owned
  elsewhere; this crate is the test-harness half only.
- **A differential oracle.** This is test scaffolding, not a
  behaviour-must-match surface; ADR 0008 does not apply.

## Definition of done

- [x] In-process EPMD lifecycle (`EpmdGuard` over
      `erly_epmd_host_tokio::EpmdHost`) with drop-time teardown; runs on
      its own background-thread runtime so it is usable from sync and
      `#[tokio::test]` contexts alike.
- [x] No external OTP `epmd` binary required; the consumer suites run
      on headless CI hosts with no self-skip.
- [x] Round-trip coverage proving the in-process daemon answers
      `NAMES_REQ` + `PORT_PLEASE2_REQ` for a registered node and
      unregisters it on connection close (`tests/in_process_roundtrip.rs`).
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

- `erly-epmd-host-tokio` -- the in-process EPMD daemon (`EpmdHost`).
- `erly-epmd-tokio` -- the real EPMD client (`EpmdClient`).
- `erly-erldist-tokio` -- `DFlag` / `DFlags` / `HandshakeIdentity`.
- `erly-symbols` -- canonical `NodeName`.
- `tokio` -- the runtime hosting the in-process daemon's accept loop.
