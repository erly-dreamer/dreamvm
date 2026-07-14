# dreamvm-test-epmd

Layer: test infrastructure, exempt from the production layer map

## Purpose

`dreamvm-test-epmd` gives distribution tests a private EPMD daemon. Each
`EpmdGuard` binds an OS-assigned loopback port, serves the real EPMD protocol on
a dedicated runtime thread, and shuts the daemon down when the guard is
dropped.

Tests do not need a system `epmd` process, do not compete for the standard EPMD
port, and can run in parallel. The guard works from both ordinary `#[test]`
functions and Tokio tests because it does not borrow or nest the caller's
runtime.

## Public API

- `EpmdGuard::start()` starts the daemon and fails the test if loopback binding
  fails.
- `EpmdGuard::addr()` returns its private socket address.
- `EpmdGuard::client()` returns an `erly_epmd_tokio::EpmdClient` configured for
  that address.
- `initiator_dflags()` returns the normal visible-node flags used by
  distribution integration tests.
- `initiator_identity(node)` builds a matching initiator handshake identity.

The daemon supports the protocol operations the tests depend on, including
`ALIVE2_REQ`, `PORT_PLEASE2_REQ`, and `NAMES_REQ`. Registrations disappear when
their owning connection closes, matching EPMD's lifecycle contract.

## Ownership boundaries

The EPMD protocol and implementations belong to erly. This crate only manages
their lifecycle for tests:

- `erly-epmd-host-tokio` supplies the in-process daemon;
- `erly-epmd-tokio` supplies the client; and
- `erly-erldist-tokio` and `erly-symbols` supply handshake flags and node
  identity.

Production EPMD composition belongs to `dreamvm-node`. Its `EpmdLease` selects
an embedded or external daemon and owns the registration lifetime. This test
crate is not part of that runtime API.

## Verification

The focused tests register a node, query it by name and port, list it, and
confirm that closing the registration removes it. They also prove that two
private daemons can coexist:

```console
cargo test -p dreamvm-test-epmd
just gate
```

Distribution and node integration tests consume this crate as a development
dependency. Test failures are loud; a missing external `epmd` is never treated
as a reason to skip coverage.
