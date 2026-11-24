# `erly-epmd`

**Layer:** 3 (Erlang Port Mapper Daemon wire protocol, cookies, and adapters)

## Purpose and ownership

`erly-epmd` implements the EPMD TCP/4369 client and daemon state machines (`ALIVE2_REQ`, `PORT_PLEASE2_REQ`, `NAMES_REQ`, `KILL_REQ`, `STOP_REQ`), `.erlang.cookie` discovery (`cookie`), and optional `blocking` and `tokio` socket drivers.

## Features

- `cookie` (enabled by default): `.erlang.cookie` discovery, permission validation, and minting (`erly_epmd::cookie`).
- `host`: Sans-I/O EPMD daemon state machine (`erly_epmd::host`).
- `blocking`: Synchronous `std::net` EPMD client (`erly_epmd::blocking`).
- `tokio`: Async Tokio EPMD client (`erly_epmd::tokio`) and, when combined with `host`, `EpmdHost` (`erly_epmd::tokio::host` / `erly_epmd::tokio::EpmdHost`).

## Boundaries

- **In scope:** Sans-I/O EPMD wire framing, daemon registration table state machine (`host`), cookie file permissions/fallbacks, and thin transport adapters.
- **Out of scope:** Distribution handshake and control-message framing (`erly-dist`).

## Testing

Wire-byte differential tests and live interoperability tests against stock OTP `epmd`.
