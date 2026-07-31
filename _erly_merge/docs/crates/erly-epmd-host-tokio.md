# erly-epmd-host-tokio

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map)

## What this crate is

The tokio TCP listener that drives the `erly-epmd-host-core` EPMD daemon.
It binds the EPMD port (4369 by default), accepts connections, length-
frames request bytes, runs the sans-io `EpmdDaemon` state machine, and --
EPMD's defining behaviour -- **unregisters a node when its connection
closes** (`epmd_srv.c:615-635` -> `node_unreg_sock`). Sibling of
`erly-epmd-tokio` (the EPMD client) at the async-adapter tier.

A BYO-substrate runtime auto-starts an embedded EPMD the
way `erlexec` does, by serving this host on 4369 unless
pointed at an external daemon. This removes the hard
dependency on a system OTP install for a drop-in BEAM
replacement.

**Dependencies:** `erly-epmd-host-core` (the sans-io daemon), `tokio`
(net / io-util / rt / sync / macros / time -- `time` for the per-read idle
deadline), `thiserror` (the bind/accept error derive).

## Scope

A single entry type plus its accept loop.

### Public surface

- `EpmdHost` -- a bound, ready-to-serve EPMD host.
  - `EpmdHost::bind(addr) -> Result<EpmdHost, EpmdHostError>` -- bind the
    listener. Use `([127, 0, 0, 1], EPMD_PORT)` for the stock loopback
    daemon; bind port 0 for an ephemeral test port. The actually-bound
    port is echoed in `NAMES_RESP`.
  - `EpmdHost::local_addr() -> Result<SocketAddr, EpmdHostError>` -- the
    bound address (resolves the ephemeral port when binding port 0).
  - `EpmdHost::with_packet_timeout(self, Duration) -> EpmdHost` -- override
    how long a connection the daemon has not asked to keep may sit idle
    before it is dropped. Defaults to `erly-epmd-host-core`'s
    `PACKET_TIMEOUT`; the equivalent of OTP's `epmd -packet_timeout
    Seconds`.
  - `EpmdHost::serve(self) -> Result<(), EpmdHostError>` -- run the accept
    loop until an honoured `KILL_REQ` stops the server (or the future is
    dropped). Each connection is handled on its own task.
- `WallClock` -- the `CreationClock` impl supplying OTP's `current_time`
  seed (Unix seconds) for a new node's creation counter.
- `EpmdHostError` -- `Bind { addr, source }`, `Accept { source }`.

### How it drives the core

The daemon state is shared across connection tasks behind a
`tokio::sync::Mutex`. Per connection:

1. Read a 2-byte big-endian length prefix, gate it against
   `MAX_REQUEST_BODY`, then read that many body bytes. OTP checks the
   declared length against its fixed input buffer and closes the connection
   before reading a body it will not hold (`epmd_srv.c:673-682`); doing the
   same here keeps a 16-bit prefix from turning into a 64 KiB allocation per
   frame. Every read carries an idle deadline of `PACKET_TIMEOUT` until the
   daemon asks for the connection to be kept, so a peer that declares a body
   and then goes silent cannot hold its task and its buffer indefinitely.
   The deadline restarts on each byte received, mirroring the
   `s->mod_time = current_time(g)` OTP performs on every pass through
   `do_read`: it bounds silence, not slowness.
2. `decode_request` the body. A malformed frame drops the connection
   without replying, mirroring OTP's `do_request` (`epmd_srv.c` `return`s
   on every malformed input).
3. `EpmdDaemon::handle` produces a `RequestOutcome`; write the reply and
   honour the `ConnDirective`:
   - `Keep` -- hold the connection open; loop to detect its close. This is
     OTP's `s->keep = EPMD_TRUE` (`epmd_srv.c:841`): from here on the
     connection is exempt from the idle deadline, since staying silent is
     what the registration means.
   - `Close` -- close after replying (one-shot transactions, refused
     registration).
   - `CloseAlso(conn)` -- close the stopped node's connection too (a
     `STOP_REQ`), via a per-connection close channel.
   - `StopDaemon` -- signal the accept loop to stop (an honoured `KILL`).
4. On connection close, `EpmdDaemon::connection_closed` evicts any node
   bound to it -- the connection-liveness model.

### Local-peer enforcement

OTP gates `ALIVE2_REQ`, `STOP_REQ`, `KILL_REQ`, and `DUMP_REQ` to local
peers (`epmd_srv.c:762,1019,1041,954`). This crate serves the implemented
local-only set: `ALIVE2_REQ`, `STOP_REQ`, and `KILL_REQ`; `DUMP_REQ` is
out of scope. The driver binds loopback by default; the per-connection
peer address is checked before serving the implemented local-only request
types, and a non-local peer is dropped without a reply (matching the
daemon's `return`-without-reply). `PORT_PLEASE2_REQ` and `NAMES_REQ` are
served to any peer, as in OTP.

## Test strategy

The headline end-to-end proof: a **real `erly-epmd-tokio` client** drives
the host over a real loopback TCP connection (`tests/roundtrip.rs`) --
register, look the node up via `port_please` (returns the registered
port), list it via `names`, then drop the registration handle (which
shuts the socket) and confirm the node is gone. The `erly-epmd-tokio`
client is independently pinned to OTP's wire bytes via `erly-epmd`'s
ADR-0008 `epmd_oracle`, so a client that successfully parses the daemon's
replies proves the daemon emits OTP-shaped bytes. A second test confirms
duplicate-name refusal surfaces as the client's `RegistrationRejected`. A
third drives a raw socket that declares an over-long frame and confirms the
daemon closes that connection without reading a body, while continuing to
serve other clients.

Three more pin the idle deadline, each with the packet timeout shortened so
the test does not wait out OTP's 60 seconds: a client that declares a body
and then goes silent is still connected well inside the timeout and swept
once it elapses; a client that dribbles one frame across gaps shorter than
the timeout (total elapsed longer than it) is served, proving the deadline
bounds silence rather than slowness; and a registered node's connection
survives several timeouts of silence, proving `Keep` exempts it.

Per ADR 0036, the `-host-{core,tokio}` pair is a thin bridge over the
already-oracle-pinned `erly-epmd` codec and does not need its own
differential oracle.

## Performance budget

Cold path. One short-lived task per connection; the per-request work is a
mutex acquire plus a `HashMap` operation. "Don't be embarrassing" -- no
benchmark.

## Out of scope

Inherits `erly-epmd-host-core`'s out-of-scope set (brutal-kill relaxed
mode, `DUMP_REQ`, TLS). Adds no protocol of its own -- it is purely the
I/O driver.
