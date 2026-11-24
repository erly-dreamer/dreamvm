# `erly-dist`

**Layer:** 3 (Erlang distribution protocol, TLS/QUIC transports, pools, and RPC)

## Purpose and ownership

`erly-dist` implements the OTP 23+ `DFLAGS_HANDSHAKE_23` handshake, 82-slot `AtomCache`, fragmented payload reassembly, control message codecs (`DOP_SEND`, `DOP_LINK`, `DOP_MONITOR_P`, `DOP_SPAWN_REQUEST`, `DOP_ALIAS_SEND`, `DOP_ALTACT_SIG_SEND`), `rpc` state machine (`Rpc`, `RpcCall`, `RpcEnvelope`), typed `inet` socket options (`inet_opts`), connection pools (`pool`), and optional `blocking`, `tokio`, `tls` (mutual TLS + `inet_tls_dist` CN/SAN verification over `ring`), and `quic` (`quinn` over `rustls-ring`) transports.

## Features

- Default (`[]`): sans-I/O distribution protocol (`erly_dist::*`), `erly_dist::rpc`, and `erly_dist::inet_opts`.
- `blocking`: synchronous `std::net` distribution and RPC adapters (`erly_dist::blocking`, `erly_dist::blocking::rpc`).
- `tokio`: async Tokio distribution and RPC adapters (`erly_dist::tokio`, `erly_dist::tokio::rpc`).
- `tls`: enables `erly_dist::blocking::tls` (when `blocking` is enabled) and `erly_dist::tokio::tls` (when `tokio` is enabled).
- `quic`: implies `tokio` + `tls` and enables multi-stream QUIC distribution (`erly_dist::tokio::quic`).
- `pool`: peer connection pool types (`erly_dist::pool`), plus `erly_dist::pool::blocking` (with `blocking`) and `erly_dist::pool::tokio` (with `tokio`).
- `test-helpers`: exposes test-only constructors on `NodeDownReason` for downstream test doubles.

## Boundaries

- **In scope:** Sans-I/O distribution protocol state machines, transport adapters, reconnect pools, and `rex`/`erpc` client framing.
- **Out of scope:** Local VM actor tables, process mailboxes, and cluster-wide hot code reload (`dreamvm-cluster`).

## Testing

Property/fuzz framing suites and live bidirectional TCP, mTLS, and QUIC distribution tests against pinned OTP.
