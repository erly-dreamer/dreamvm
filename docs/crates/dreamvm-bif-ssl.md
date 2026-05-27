# dreamvm-bif-ssl

Status: in progress
Milestone: v0.4 (C2)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the BIF surface consumed by OTP's `:ssl` application and the
`ssl_nif.so` native driver. Backed by `rustls` (no OpenSSL dependency)
for TLS 1.2 and TLS 1.3.

The v0.4 target is the subset of `:ssl` needed by Phoenix's HTTPS
transport and its WebSocket upgrade path. Certificate validation and
client-side handshake are the primary requirements.

Depends on `dreamvm-bif-asn1` (B3) for DER certificate parsing and on
`dreamvm-bif-inet` (A6) for the underlying TCP socket BIFs.

## Scope (v0.4 deliverable)

Per plan.md C2: `dreamvm-bif-ssl` -- rustls-backed `:ssl` API.
Depends on B3 + A6.

### v0.4 deliverable

BIF list:
- `ssl:connect/3,4` -- initiate a TLS client handshake.
- `ssl:listen/2` -- create a TLS listening socket.
- `ssl:accept/1,2` -- accept an inbound TLS connection.
- `ssl:send/2` -- send bytes over a TLS connection.
- `ssl:recv/2,3` -- receive bytes from a TLS connection.
- `ssl:close/1` -- close a TLS connection.
- `ssl:peercert/1` -- retrieve the peer's DER-encoded certificate.
- `ssl:setopts/2`, `ssl:getopts/2` -- TLS socket options.

This surface covers Phoenix's HTTPS listener and WebSocket upgrade.

### Deferred from v0.4 scope

- **Mutual TLS (client certificate verification).** Server-side
  mutual TLS is not required by Phoenix's standard deployment.
  Deferred to v0.5.
- **DTLS.** Out of domain for v0.4.

## Out of scope

### Out of domain

- DER certificate parsing. Lives in `dreamvm-bif-asn1` (B3).
- TCP socket operations. Lives in `dreamvm-bif-inet` (A6).
- Public key cryptography. Lives in `dreamvm-bif-crypto` (A2).

## Test strategy

- Integration tests: TLS client connects to a local `rustls` server;
  send and receive bytes over TLS; verify round-trip.
- `ssl:peercert/1` test: parse the peer certificate via
  `dreamvm-bif-asn1` and verify a known field.
- No differential oracle at v0.4 scope (TLS handshake is not
  deterministically reproducible against OTP); oracle deferred to Z1.

## Runtime stance

I/O-bearing. TLS is inherently async. The BIF surface is sans-io
(terms in, terms out) but the backing TLS handshake uses async I/O
via the inet layer.

## Dependencies (planned for C2)

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`.
- `dreamvm-bif-traits` (workspace dep). `#[bif]` macro surface.
- `dreamvm-bif-macro` (workspace dep). `#[bif]` attribute.
- `dreamvm-bif-asn1` (workspace path dep). DER certificate parsing.
- `dreamvm-bif-inet` (workspace path dep). TCP socket BIFs.
- `rustls` (workspace dep; to be added at C2).

## Definition of done (v0.4 C2)

- `:ssl` BIF list implemented via `#[bif]`.
- Integration tests exercising TLS connect/listen/accept/send/recv.
- Certificate validation test via `dreamvm-bif-asn1`.
- Scope doc at `Status: ready`.
- All five preflight gates green.

## Open questions

- **rustls version.** Pin at workspace level at C2 buildout.
- **TLS session resumption.** Needed for Phoenix performance but not
  for correctness. Decide at C2 whether to defer.
