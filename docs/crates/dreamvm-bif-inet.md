# dreamvm-bif-inet

Status: in progress
Milestone: v0.4 (A6)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the TCP listener and socket BIFs consumed by OTP's `:gen_tcp`,
`:inet`, and `:socket` modules. At v0.4 the target surface is the
subset needed for inbound HTTP/HTTPS connections as exercised by
Phoenix's HTTP transport (Cowboy or Bandit listener loop).

The erly-consumption shape (whether to consume an erly host-tier-1
crate or `tokio::net` directly) is an open question resolved at A6
buildout. See plan.md Open questions.

## Scope (v0.4 deliverable)

Per plan.md A6: `gen_tcp`, `inet`, `socket` BIFs for HTTP/HTTPS
transport.

### v0.4 deliverable

BIF list:
- `gen_tcp:listen/2` -- create a listening TCP socket.
- `gen_tcp:accept/1,2` -- accept an inbound connection.
- `gen_tcp:connect/3,4` -- outbound TCP connect.
- `gen_tcp:send/2` -- send bytes on a connected socket.
- `gen_tcp:recv/2,3` -- receive bytes from a connected socket.
- `gen_tcp:close/1` -- close a socket.
- `inet:setopts/2` -- set socket options.
- `inet:getopts/2` -- get socket options.
- `inet:peername/1`, `inet:sockname/1` -- address info.

This covers the surface exercised by Cowboy/Bandit HTTP accept loops
and Phoenix Channels WebSocket upgrades.

### Deferred from v0.4 scope

- **UDP sockets (`gen_udp:`).** Not required for Phoenix HTTP/WS.
  Deferred to v0.5.
- **SCTP (`gen_sctp:`).** Out of domain for v0.4.

## Out of scope

### Out of domain

- TLS. Lives in `dreamvm-bif-ssl` (C2).
- Port driver mechanisms. Lives in `dreamvm-port`.

## Test strategy

- Integration tests: listen on a local port; connect from a thread;
  send and receive bytes; close. Verifies the full round-trip.
- No differential oracle at v0.4 scope (socket I/O is not
  deterministically reproducible against OTP); oracle deferred to Z1.

## Runtime stance

I/O-bearing. TCP sockets require async I/O. Per ADR 0002, the BIF
surface is sans-io (terms in, terms out) but the backing implementation
uses `tokio::net` or an erly adapter.

## Dependencies (planned for A6)

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`.
- `dreamvm-bif-traits` (workspace dep). `#[bif]` macro surface.
- `dreamvm-bif-macro` (workspace dep). `#[bif]` attribute.
- `tokio` (workspace dep) or an erly host-tier-1 crate (TBD).

## Definition of done (v0.4 A6)

- `gen_tcp` + `inet` BIF list implemented via `#[bif]`.
- Integration tests exercising listen/accept/connect/send/recv/close.
- Layer assignment confirmed (may adjust to 7 if tokio dep is direct).
- Scope doc at `Status: ready`.
- All five preflight gates green.

## Open questions

- **erly-consumption shape.** Does an erly crate (e.g. an
  `erly-inet-tokio`) exist in the right shape, or does A6 depend on
  `tokio::net` directly? Resolve at A6 buildout by reading
  `~/projects/erly/crates/`. If no fitting crate exists, build it
  in erly first per the "Working on erly directly" pattern.
- **Layer adjustment.** If the tokio runtime dependency is direct
  (not mediated by an erly crate), the layer may need to move to 7.
  Confirm at A6.
