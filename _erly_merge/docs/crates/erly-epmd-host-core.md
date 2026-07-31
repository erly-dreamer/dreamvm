# erly-epmd-host-core

Status: ready
Release: v0.1
Layer: 4 (see xtask layer map)

## What this crate is

The Erlang Port Mapper Daemon (EPMD) **daemon**, as a sans-io state
machine: the server-side completion of `erly-epmd`'s client. It owns the
registration table and the request/response codec for the daemon side of
the EPMD wire protocol, decodes exactly the requests `erly-epmd`'s client
encodes, and emits exactly the responses that client decodes. It owns no
sockets, no timers, no clock beyond an injected creation seed -- the tokio
listener (`erly-epmd-host-tokio`) drives the wire.

A drop-in BEAM replacement that *requires* a system OTP epmd
to be installed is not actually drop-in, so erly ships the
daemon. A BYO-substrate runtime embeds this host (via
`erly-epmd-host-tokio`) the way `erlexec` starts `epmd` on
port 4369, removing the hard dependency on a system OTP
install.

**Dependencies:** `erly-epmd` (the EPMD client crate; this crate reuses
its shared wire tags `erly_epmd::tags` and the `NodeType` / `Protocol`
types so the two never diverge on the protocol constants). No `thiserror`
-- the single error type hand-implements `Display` / `Error` to keep the
crate dependency-free, matching `erly-epmd`.

**Why layer 4, not 8.** The existing `-host-core` crates (`erly-pg-host-
core`, `erly-file-host-core`, ...) host BEAM *process trees* over
`erly-node-substrate` and sit at layer 8. The EPMD daemon has no process
semantics whatsoever: it is a pure TCP-protocol registry. It consumes the
layer-3 client crate for shared constants and types, so it sits at layer 4
next to the distribution-protocol crates (`erly-erldist`). The `-host-core`
suffix marks it as the daemon (server) half of the `erly-epmd` family,
per the naming convention (ADR 0032).

Reference: `erts/epmd/src/epmd_srv.c` (the OTP daemon) and
`erts/doc/guides/erl_dist_protocol.md` (the EPMD wire-format spec). Every
message shape, the creation-counter policy, and the connection-liveness
model below cite `epmd_srv.c`.

## Scope

A registration table (`Registry`) plus a request decoder
(`decode_request`), a set of response encoders, and the orchestrating
state machine (`EpmdDaemon`) that turns a decoded request into a response
plus a connection directive.

### Public surface

- Re-exports of `NameLimitKind`, `NodeType` and `Protocol` from
  `erly-epmd`: `NodeRecord` carries the latter two and
  `RequestError::NameLengthExceeded` the first, so a caller inspecting
  the registry needs no direct dependency on the codec crate.
- `EpmdDaemon<C: CreationClock>` -- the daemon state machine.
  - `EpmdDaemon::new(listen_port, clock)` -- empty daemon; `listen_port`
    is echoed in `NAMES_RESP` (`epmd_srv.c:917`).
  - `EpmdDaemon::handle(conn, request) -> RequestOutcome` -- serve one
    decoded request from connection `conn`.
  - `EpmdDaemon::connection_closed(conn) -> Vec<String>` -- the
    connection-liveness model: drop any node bound to `conn` and return
    the names dropped (`epmd_srv.c:615-635` -> `node_unreg_sock`).
  - `EpmdDaemon::registry()` -- borrow the table for inspection.
- `RequestOutcome { reply: Option<Vec<u8>>, directive: ConnDirective }`.
- `ConnDirective` -- `Keep` (accepted registration; hold the connection
  open, `epmd_srv.c:841`), `Close` (one-shot transactions / refused
  registration), `CloseAlso(ConnId)` (a `STOP_REQ` closes the stopped
  node's connection, `epmd_srv.c:1071`), `StopDaemon` (an honoured
  `KILL_REQ`, `epmd_srv.c:1032`).
- `decode_request(body) -> Result<Request, RequestError>` -- decode one
  request body (the bytes after the 2-byte length prefix; the driver does
  framing). The server-side mirror of `erly-epmd`'s client encoders.
- `Request` -- `Alive2(Alive2Req)`, `PortPlease2 { name }`, `Names`,
  `Kill`, `Stop { name }`.
- `Alive2Req` -- the decoded `ALIVE2_REQ` payload.
- Response encoders, producing the exact bytes OTP's `epmd_srv.c::reply`
  writes (no length prefix on responses):
  - `encode_alive2_resp(result, creation, highest_version)` -- selects
    `ALIVE2_X_RESP` (tag 118, 32-bit creation) for version-6+ nodes and
    legacy `ALIVE2_RESP` (tag 121, 16-bit) otherwise (`epmd_srv.c:821-830`).
  - `encode_port2_resp_found(rec, name)` / `encode_port2_resp_not_found()`
    (`epmd_srv.c:875-907`).
  - `encode_names_resp(epmd_port, entries)` -- the 4-byte port plus one
    `name <Name> at port <Port>\n` line per node (`epmd_srv.c:912-950`;
    the line syntax is load-bearing, parsed by `erl_epmd.erl`).
  - `encode_stop_resp_stopped()` / `encode_stop_resp_noexist()`
    (`epmd_srv.c:1062,1075`).
- `Registry<C>` -- the table: `register`, `lookup`, `iter`,
  `unregister_by_name`, `drop_connection`, `len`, `is_empty`.
- `NodeRecord` -- a registered node as echoed in `PORT2_RESP`.
- `RegisterOutcome` -- `Accepted { creation }` / `NameInUse`.
- `ConnId(u64)` -- identifies the connection a registration is bound to.
- `CreationClock` -- the sans-io seam for OTP's `current_time(g)` seed; the
  tokio driver supplies a wall-clock impl, tests a deterministic one.
- `RequestError` -- `Empty`, `UnknownTag`, `Truncated`, `FieldOverrun`,
  `NameLengthExceeded`, `ExtraLengthExceeded`, `NameContainsNul`,
  `BadUtf8InName`, `UnknownNodeType`, `UnknownProtocol`.
- `MAX_REQUEST_BODY` -- 3057, the largest request-frame body OTP's epmd will
  read: it gates the two-byte length prefix against its fixed `INBUF_SIZE`
  input buffer and closes the connection on a bad size, before reading any
  body (`epmd_int.h:262,275`, `epmd_srv.c:673-682`). Drivers apply it at the
  same point, so the 16-bit prefix cannot make the daemon allocate 64 KiB
  for a frame the decoder would reject.
- `EPMD_PORT` -- 4369 (`epmd.h:ERLANG_EPMD_PORT`).
- `PACKET_TIMEOUT` -- 60 seconds, how long a connection the daemon has not
  asked to keep may sit idle before a driver closes it. OTP sweeps every
  connection whose `keep` flag is false once its last activity is older
  than `g->packet_timeout` (`epmd_srv.c::main_loop`), which defaults to
  `CLOSE_TIMEOUT` (`epmd_int.h`) and is overridable with
  `epmd -packet_timeout Seconds`. The daemon owns no timers; this is the
  value drivers honour, and `ConnDirective::Keep` is the `keep` flag that
  exempts a registration connection from it.

### The connection-liveness model

EPMD's defining behaviour: an `ALIVE2_REQ` registration is tied to the
TCP connection that sent it. OTP sets `s->keep` on the connection
(`epmd_srv.c:841`) and keeps it open; when that connection closes -- read
returns 0, errors, *or even sends any further bytes* (`epmd_srv.c:615-635`)
-- the node is unregistered via `node_unreg_sock` (`:1309`). This crate
models the same: `register` records the `ConnId`; `drop_connection(conn)`
evicts every node bound to it. The driver calls `connection_closed` when
its socket closes.

### The creation counter

`get_creation` (`epmd_srv.c:738-746`): a version-6+ node's creation is the
raw `cr_counter` (4..2^32-1); an older node's is `cr_counter % 3 + 1`
(1..3). `bump_creation` (`:733-737`): increment, floor at 4. A brand-new
name seeds `cr_counter` from `current_time(g)` (`:1475`); a re-registered
name resumes from its last counter and bumps (`:1447`). This crate keeps a
`name -> last_creation` map -- the observable part of OTP's `unreg` FIFO,
which exists purely so a re-registration finds the old counter -- backed
by a departed-name FIFO capped at OTP's `MAX_UNREG_COUNT`
(`epmd_int.h:255`, `:1454-1465`) so a long-lived daemon with high node-name
churn does not retain a counter for every name it has ever seen. The
new-name seed comes from the injected `CreationClock`.

## Test strategy

Sans-io round-trip through **both** crates' codecs (`src/lib.rs` tests):
the `erly-epmd` client encodes a request, the daemon serves it and the
client decodes the daemon's reply -- register -> port_please (returns the
port) -> names (lists it) -> connection-close (drops it). Because the
`erly-epmd` client is itself pinned to OTP's wire bytes via its ADR-0008
`epmd_oracle`, this round-trip transitively pins the daemon's request
decoding and response encoding to OTP. Additional unit tests cover the
duplicate-name refusal (creation=99), re-registration creation bump,
legacy low-version `ALIVE2_RESP`, `KILL` honoured-when-empty /
refused-when-populated, `STOP` (`STOPPED` / `NOEXIST`), and the
malformed-frame typed errors, including ALIVE2 name / extra limits,
field overruns, unknown discriminator bytes, PORT2 NUL / UTF-8 /
character-limit checks, STOP empty / UTF-8 checks, non-empty extra
echoing, multiple `NAMES_RESP` entries, empty-registry `NAMES_RESP`,
and multi-registration connection drops. STOP treats the first NUL as
the end of the name, matching OTP's C-string lookup path rather than
rejecting it as a malformed node name. The strongest end-to-end proof, a
real `erly-epmd-tokio` client driving the daemon over TCP, lives in
`erly-epmd-host-tokio`'s integration test.

Per ADR 0036, this `-host-{core,tokio}` pair is a thin bridge over the
already-oracle-pinned `erly-epmd` codec, so it does not need its own
differential oracle: the round-trip against the OTP-pinned client is the
discipline. (The pair is also not a *new* format/protocol decoder; it is
the server half of `erly-epmd`'s already-tested protocol.)

## Performance budget

Cold path. The daemon serves at most a handful of registrations and
lookups per node lifetime; the table is a `HashMap` keyed by node name.
"Don't be embarrassing" applies -- no benchmark.

## Out of scope

- **TLS / the `epmd -relaxed_command_check` brutal-kill mode**
  (out-of-domain): `KILL_REQ` is honoured only when the table is empty,
  matching the stock daemon's default (`epmd_srv.c:1018-1037`); the
  relaxed-command-check mode that lets `KILL`/`STOP` run with nodes
  present is an operator escape hatch, not protocol behaviour a BYO-substrate runtime needs.
- **`DUMP_REQ`** (out-of-domain): the local-only full-registry
  dump (`epmd_srv.c:952`) is a debug surface for the `epmd
  -dump` CLI. A tool builder embedding this daemon reads the
  table via `Registry::iter()` rather than parsing the
  human-readable DUMP wire shape. The tag constant stays
  exposed in `erly_epmd::tags::DUMP_REQ` for completeness.
- **Local-peer enforcement** (lives in the driver): OTP's `s->local_peer`
  checks that gate `ALIVE2`/`STOP`/`KILL`/`DUMP` to local addresses
  (`epmd_srv.c:762,1019,1041`) are an address-family concern, so they
  live in `erly-epmd-host-tokio` where the peer address is known, not in
  this sans-io core.
