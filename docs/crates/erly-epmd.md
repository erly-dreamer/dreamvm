# `erly-epmd`

**Layer:** 2 (Erlang Port Mapper Daemon wire protocol, cookies, and adapters)

## Purpose and ownership

`erly-epmd` implements the EPMD TCP/4369 client and daemon state machines (`ALIVE2_REQ`, `PORT_PLEASE2_REQ`, `NAMES_REQ`, `DUMP_REQ`, `KILL_REQ`), `.erlang.cookie` discovery (`cookie`), and optional `blocking` and `tokio` socket drivers.

## Boundaries

- **In scope:** Sans-I/O EPMD wire framing, daemon registration table state machine (`host`), cookie file permissions/fallbacks, and thin transport adapters.
- **Out of scope:** Distribution handshake and control-message framing (`erly-dist`).

## Testing

Wire-byte differential tests and live interoperability tests against stock OTP `epmd`.
