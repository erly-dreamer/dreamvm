# `erly-dist`

**Layer:** 3 (Erlang distribution protocol, TLS/QUIC transports, pools, and RPC)

## Purpose and ownership

`erly-dist` implements the OTP 23+ `DFLAGS_HANDSHAKE_23` handshake, 82-slot `AtomCache`, fragmented payload reassembly, control message codecs (`DOP_SEND`, `DOP_LINK`, `DOP_MONITOR_P`, `DOP_SPAWN_REQUEST`, `DOP_ALIAS_SEND`, `DOP_ALTACT_SIG_SEND`), generic `RpcCall` client drivers, connection pools (`pool`), and optional `blocking`, `tokio`, `tls` (mutual TLS + `inet_tls_dist` CN/SAN verification over `ring`), and `quic` (`quinn` over `rustls-ring`) transports.

## Boundaries

- **In scope:** Sans-I/O distribution protocol state machines, transport adapters, reconnect pools, and `rex`/`erpc` client framing.
- **Out of scope:** Local VM actor tables, process mailboxes, and cluster-wide hot code reload (`dreamvm-cluster`).

## Testing

Property/fuzz framing suites and live bidirectional TCP, mTLS, and QUIC distribution tests against pinned OTP.
