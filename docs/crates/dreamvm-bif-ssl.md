# dreamvm-bif-ssl

Status: ready
Milestone: v0.4 (C2); post-v0.4 audit (iodata send, option-error shapes,
  function_clause guard, buffered recv, oracle reason-checks); v0.5 A6
  follow-ups (controlling_process/2 owner re-target, read/write half split);
  v0.5 K1 (transport_accept/accept/recv/send trap via the shared
  `dreamvm_bif_inet::trap_io`; VM-owned TLS registry);
  v0.6 Network/TLS surface (ssl:connect/3,4; setopts/getopts real kernel
  socket options; ssl:cipher_suites/2,3; ssl:filter_cipher_suites/2;
  ssl:connection_information/1,2; ssl:getstat/{1,2} stub counters;
  server-side mutual TLS -- verify_peer client-cert verification);
  v0.6 negotiated-parameter introspection (ssl:suite_to_str/1,
  suite_to_openssl_str/1, str_to_suite/1; prepend/append_cipher_suites/2;
  ssl:versions/0; ssl:groups/0,1; ssl:eccs/0,1 -- honest rustls-backed
  subset); v0.7 PQ-hybrid TLS (x25519mlkem768 custom SupportedKxGroup:
  RustCrypto ml-kem + ring X25519, draft-ietf-tls-ecdhe-mlkem, default-offered
  leading -- see src/pq_kx.rs);
  v0.6 options-sweep (list-vs-binary payload mode default; ssl:handshake/3 +
  handshake/2 options-list form; connection_information legacy cipher_suite
  item -> {ok, []})
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the BIF surface consumed by OTP's `:ssl` application.
Backed by `rustls` 0.23 (no OpenSSL dependency) for TLS 1.2 and
TLS 1.3. `tokio-rustls` 0.26 drives the async TLS handshake;
`rustls-pemfile` 2.x parses PEM certificate and private key files.

The v0.4 deliverable is the subset of `:ssl` needed by Phoenix's
HTTPS transport and WebSocket upgrade path.

## Scope (v0.4 deliverable -- shipped at C2)

BIF list (all in module `ssl`):

- `ssl:listen/2` -- bind a TLS listening socket (cert + key from file). The
  server-side `{versions, ['tlsv1.3'] | ['tlsv1.2']}` restriction is honoured:
  the listener pins rustls's supported-versions list so a ClientHello requesting
  only the other version is rejected with a `protocol_version` alert, matching
  OTP. Absent (or both versions listed) -> rustls default (TLS 1.2 + 1.3).
  Differential-loopback verified against OTP 29.0.1; before this wiring the
  listener ignored `{versions, ...}` and a TLS-1.3-only server silently
  negotiated TLS 1.2 (a security-relevant divergence).
- `ssl:transport_accept/1` -- accept TCP connection and drive TLS handshake.
- `ssl:transport_accept/2` -- the OTP 21+ accept-with-timeout idiom
  (`transport_accept(ListenSocket, Timeout)`). Delegates to the `accept/2`
  accept-then-handshake-with-timeout path (DREAM collapses the TCP accept + TLS
  handshake into one call; the subsequent `ssl:handshake/2` negotiate is a
  passthrough). This is the arity the inets `httpd` acceptor drives over an
  `essl` (`{socket_type, {ssl, _}}`) server -- `http_transport:accept/3` ->
  `ssl:transport_accept(ListenSocket, 50000)`. Without it the acceptor loop
  raised `undef` and never served a TLS connection (httpd-over-HTTPS sweep).
- `ssl:handshake/1` -- no-op passthrough; handshake done inside transport_accept.
- `ssl:handshake/2` -- accepts either a `timeout()` (validated, ignored --
  handshake done in `transport_accept`) or a server-options list (the
  `handshake(ListenSocket, SslOptions)` form). An options list applies the
  post-handshake `active` and `{mode, _}` / `binary` / `list` socket options.
  Returns `{ok, SslSocket}`.
- `ssl:handshake/3` -- the OTP 21+ server accept idiom
  (`handshake(HsSocket, Options, Timeout)`). Validates the args, applies the
  `active` / `{mode, _}` socket options from `Options`, returns `{ok, Socket}`.
  (The `{handshake, hello}` paused-handshake `{ok, Socket, Ext}` form is not
  supported -- DREAM has no paused-handshake state machine; absent that option
  OTP returns the 2-tuple, which DREAM matches.)
- `ssl:accept/1` -- OTP compatibility alias for transport_accept/1.
- `ssl:accept/2` -- accept with timeout.
- `ssl:send/2` -- write bytes over a TLS connection.
- `ssl:recv/2` -- read bytes from a TLS connection.
- `ssl:recv/3` -- read bytes with timeout.
- `ssl:close/1` -- TLS close_notify + drop.
- `ssl:shutdown/2` -- direction-scoped close (`read | write | read_write`);
  emits close_notify on the write side, leaves the socket in the table
  (Bandit's WebSocket teardown calls `ssl:shutdown(Socket, write)`).
- `ssl:peercert/1` -- DER-encoded peer certificate.
- `ssl:controlling_process/2` -- ownership transfer (records the new
  controlling pid on the socket; see the A6 follow-up section).
- `ssl:setopts/2` -- accept-and-ignore for most options; `{active, _}` arms
  active-mode delivery (A7, see below); `{mode, list | binary}` / `binary` /
  `list` flips the live payload mode (see *Payload mode* below). `{active, N}`
  accepts the full signed
  16-bit range OTP allows (`-32768..=32767`); a non-positive `N` resolves to
  passive (OTP's fresh-socket `Active1 =< 0 -> false`,
  `ssl_gen_statem.erl:2055-2079`), a positive `N` arms `N` deliveries.
  An out-of-range integer or an unrecognised `{active, BadVal}` value returns
  `{error, {options, {socket_options, {active, BadVal}, einval}}}` (A7 hygiene:
  was silently dropped, leaving the socket passive) -- OTP wraps the inet
  `einval` this way (`ssl.erl:3300-3306`); the inet sibling rejects the same
  value with `{error, einval}`.
- `ssl:getopts/2` -- placeholder option values; `active` reports the live state.

## Cert / key loading

`ssl:listen/2`'s `Opts` list must include `{certfile, Path}` and
`{keyfile, Path}`. `rustls-pemfile` parses the PEM file into
`CertificateDer` and `PrivateKeyDer`. `rustls::ServerConfig` is
built from these with the ring crypto backend. The client-auth arm is
`with_no_client_auth` (default / `{verify, verify_none}`) or
`with_client_cert_verifier` when `{verify, verify_peer}` + CA roots are
configured -- see *Server-side mutual TLS* below.

## Deferred from v0.4 scope

- ~~**`ssl:connect/3,4`** (client-side TLS).~~ LANDED (v0.6). See
  *v0.6 Network/TLS surface* section below.
- ~~**Mutual TLS (client certificate verification on the server side)**.~~
  LANDED (v0.6). `ssl:listen/2` with `{verify, verify_peer}` + CA roots
  now requests + verifies the client cert. See *Server-side mutual TLS*
  below.
- ~~**Full `ssl:setopts/2` enforcement**.~~ LANDED (v0.6): `SO_NODELAY`,
  `keepalive`, `recbuf`, `sndbuf` applied via `socket2::SockRef`. See
  *v0.6 Network/TLS surface* section below.
- **`ssl:controlling_process/2` owner-check + mailbox flush (partial).**
  Owner re-target, mailbox flush via `PROCESS_BIF_REGISTRY`, and
  active-mode delivery re-target all landed (v0.6 #ssl-2). The
  remaining gap: the interpreter does not yet dispatch through
  `ssl::PROCESS_BIF_REGISTRY` (wiring step deferred). OTP
  `{error, not_owner}` check deferred (needs caller-pid in BIF
  surface). See *v0.6 Network/TLS surface -- landed* below.
- ~~**TLS session resumption**. Correctness-irrelevant at v0.4
  single-tenant; deferred as a performance concern.~~ LANDED (v0.6): the
  automatic modes (`{session_tickets, auto}`, `{reuse_sessions, true}`,
  server-side ticket issuance) plus the OTP-observable
  `{session_resumption, _}` `connection_information` item. `{session_tickets,
  manual}`'s no-auto-resume policy is also wired; the `{use_ticket, _}` opt-in
  resume + `{ssl, session_ticket, _}` receive message are scoped out (rustls
  0.23 makes the opaque ticket + PSK unreachable). See *v0.6 Network/TLS
  surface -- landed (client mTLS + session resumption)* below.
- **Trap-resume for blocking BIFs** -- **landed at v0.5 K1.**
  `transport_accept/1`, `accept/1,2`, `recv/2,3`, and `send/2` now trap via the
  shared `dreamvm_bif_inet::trap_io` (the TLS handshake + reads/writes are driven
  on a tokio worker task; the scheduler parks the caller and resumes it with the
  result) rather than `Handle::block_on`-ing the scheduler thread. `close`,
  `peercert`, `setopts`, `getopts`, `handshake` stay synchronous (no peer wait).
  TLS listeners, sockets, and client session stores now live in one VM-owned
  `TlsRegistry`. Accept/connect futures capture its `Arc` before crossing to a
  worker, then register completion through that explicit owner. Convention:
  `docs/design/03-concurrency-run-loop.md`.

## Out of scope

### Out of domain

- DER certificate parsing. Lives in `dreamvm-bif-asn1` (B3).
- TCP socket operations. Lives in `dreamvm-bif-inet` (A6).
- Public key cryptography. Lives in `dreamvm-bif-crypto` (A2).
- DTLS (`ssl`/`dtls` with `{protocol, dtls}`). Scoped gap, not just
  "not required". OTP 29.0.1 supports it: `ssl:listen(0, [{protocol, dtls}])`
  opens a UDP datagram socket and runs the DTLS state machine. DREAM cannot,
  for two structural reasons: (1) the TLS engine is `rustls`/`tokio-rustls`,
  which has **no DTLS implementation** at any version; and (2) DTLS rides on
  UDP datagrams (`gen_udp`), whereas DREAM's `ssl` shim wires only TCP byte
  streams (`tokio::net::TcpStream` under `tokio_rustls`). The `{protocol, _}`
  option is not parsed by `tls.rs` at all -- a `{protocol, dtls}` connect/listen
  on DREAM does not become a UDP DTLS endpoint. Closing this gap would require
  a separate DTLS engine (rustls upstream has none) plus a UDP transport path;
  it is out of v0.6 scope. Pure-TLS-over-TCP is unaffected.

## Performance budget

- **Per-BIF call overhead**: O(1) dispatch via the hand-rolled `BifTable`
  (mirrors `dreamvm-bif-inet`); MFA lookup is a `HashMap` hit at VM startup,
  then a function-pointer call per invocation.
- **Reduction costs are fixed baselines, not proportional to payload size.**
  Each BIF charges a flat cost sized to its class: pure term reads
  (`sockname`, `peername`, `peercert`, `connection_information`, `getstat`,
  `controlling_process`) ~3; option/cipher list work (`setopts`, `getopts`,
  `cipher_suites`) ~5-10; `send`/`recv` ~20-25; the wait-for-peer
  handshake BIFs (`listen`, `transport_accept`, `accept`, `connect`) ~50-100.
  The wait-for-peer BIFs trap and resume, so their real wall time is dominated
  by the TLS handshake on a tokio worker rather than by the reduction charge;
  making `send`/`recv` proportional to byte count is deferred to a perf-bar
  measurement. The `#[bif]` annotation and the `BIF_REGISTRY` constant for each
  BIF are kept in lockstep (the inventory-collected annotation is what the
  merged runtime table actually charges).
- **TLS crypto** delegates to `rustls` + the `ring` provider, which carry their
  own optimised implementations; DREAM adds only term marshalling and the
  resource-table bookkeeping around them.
- **Kernel socket options** (`setsockopt`/`getsockopt` for `nodelay`,
  `keepalive`, `recbuf`, `sndbuf`) operate on a dup fd captured at socket
  construction -- a single syscall per option, no rustls round-trip.
- **Benchmarks**: no ssl-specific criterion harness yet; the residual is a
  perf-bar item shared with the rest of the I/O-bearing BIF surface.

## Test strategy

Integration tests exercise the full server-side TLS path. The list below is
the illustrative v0.4 core; the live `src/tls.rs` test module has since grown
to ~70 cases covering the v0.5 / v0.6 surface (client `connect` + mTLS
rejection, `cipher_suites`, `connection_information`, `getstat`, `sni_hosts`,
active-mode delivery, `controlling_process` owner re-target, the signed
`active`-range contract, ...):

- `listen_without_certfile_returns_einval` -- missing opts return `{error, einval}`.
- `listen_on_port_zero_returns_resource` -- cert/key loaded; listener bound.
- `listen_with_invalid_port_returns_badarg` -- port 65536 raises `badarg`.
- `tls_round_trip_send_recv_close` -- listen, client connect (background),
  accept, handshake, send from client, recv on server, close.
- `peercert_returns_no_peercert_for_unauthenticated_client` -- server with
  `no_client_auth` returns `{error, no_peercert}`.
- `handshake_2_accepts_infinity` -- `ssl:handshake/2` with `infinity` timeout.
- `setopts_and_getopts_on_tls_socket` -- setopts/getopts smoke.

Test certificates are generated at runtime via `rcgen` (self-signed,
`localhost` SAN).

### Differential oracle

`tests/oracle.rs` + `tests/oracles/ssl_oracle.toml` carry a partial
differential oracle (ADR 0008). It dispatches `ssl:*` BIFs directly via
`BifTable` and asserts DREAM's output against OTP-verified shapes for the
deterministic, handshake-free surface:

- `ssl:listen/2` with empty options -> `{error, nooptions}`
  (OTP `ssl.erl:2351`).
- `ssl:listen/2` with a non-integer port and non-empty options ->
  `error:function_clause` (OTP general-clause `is_integer(Port)` guard).
- `ssl:setopts/2` / `ssl:getopts/2` with a non-`#sslsocket{}` socket
  argument -> `error:function_clause` (no matching clause in OTP).

A second committed oracle, `tests/tls_handshake_oracle.rs` +
`tests/oracles/tls_handshake_oracle.toml`, covers the handshake *outcome*
surface against OTP-observable cases: `verify_none`, `verify_peer` with a
trusted / untrusted CA, TLS 1.2-only and TLS 1.3-only version constraints,
ALPN negotiation, and peer-cert presence. Each entry drives DREAM's real
rustls handshake and asserts the success/failure classification and
negotiated parameters match OTP's documented behaviour.

What neither oracle covers, and why:

- **The raw handshake byte exchange** (`transport_accept/1`, `handshake/1,2`,
  `accept/1,2` success paths at the wire level). The on-the-wire handshake is
  non-deterministic against OTP (live network + crypto state); the
  *outcome* is pinned by `tls_handshake_oracle`, and the full round-trip is
  exercised by the integration test in `src/tls.rs` with a real client.
- **`setopts/2` / `getopts/2` error shapes that require a live socket**
  (`{options, {not_a_proplist, _}}`, `{options, {socket_options, ...}}`).
  These need a constructed `Repr::Resource` socket handle that is not
  reachable from an integration test, so they are covered by the lib-level
  unit tests in `src/tls.rs`, which build a real listener resource.
- **`send/2` iolist acceptance.** Successful sends need a connected socket;
  the nested-iolist flattening is covered by the round-trip test and by the
  `extract_binary_or_list_*` unit tests.

### httpd-over-HTTPS integration (cross-crate, `crates/dreamvm`)

The inets `httpd` + `ssl` *integration* -- an httpd serving over a TLS socket
(the `{socket_type, {essl, SslOpts}}` config) -- is pinned by the differential
test `crates/dreamvm/tests/httpd_https_diff.rs`. It boots a real OTP `httpd`
with `{socket_type, {essl, [{certfile,_},{keyfile,_}]}}` on a loopback TLS
socket (self-signed cert via `rcgen`), then drives raw `ssl:connect` HTTP/1.1
requests at it, on BOTH DREAM and the pinned OTP from the IDENTICAL
`httpd_https_probe` fixture, and diffs the normalized response bytes. It
exercises the whole TLS-over-httpd stack via OTP's own `http_transport`:
`ssl:listen/2` (httpd's listen socket) + `ssl:transport_accept/2` +
`ssl:handshake/2` (negotiate) + `ssl:controlling_process/2` + `ssl:setopts/2` +
`ssl:recv`/`ssl:send`/`ssl:close`, plus the in-VM `ssl` client. Scenarios:
static GET, mod_esi dynamic (chunked) over TLS, 404, keep-alive (two responses
over one TLS session), and a ~40 KiB response (ssl record chunking). The sweep
that added it surfaced and fixed the missing `ssl:transport_accept/2` arity.

## Runtime stance

I/O-bearing. TLS is inherently async. Per ADR 0002, the BIF surface is
sans-io but the backing handshake uses async I/O via the inet layer. The
v0.4 `Handle::block_on` stance was replaced at v0.5 K1 by trap-resume:
wait-for-peer BIFs (`listen`/`transport_accept`/`accept`/`recv`/`send`/
`connect`) park + resume via `dreamvm_bif_inet::trap_io`; non-waiting BIFs
stay synchronous and use `std`/`socket2` types directly for their sync
syscalls rather than blocking on a tokio future.

## Dependencies

- `dreamvm-term` (workspace). `Term`, `Repr`.
- `dreamvm-error` (workspace). `Exception`, `BifReturn`, `BifFn`.
- `dreamvm-bif-traits` (workspace). BIF surface helpers.
- `dreamvm-bif-macro` (workspace). The `#[bif]` macro.
- `dreamvm-bif-inet` (layer 6). The shared `trap_io` wait-for-peer helper.
- `dreamvm-process` (layer 6). `ProcessTable` for the `controlling_process/2`
  mailbox-flush path (`PROCESS_BIF_REGISTRY`).
- `dreamvm-mailbox` (layer 5). `RecvResult` for the mailbox flush.
- `dreamvm-resources` (workspace). `Resource<T>`, `ResourceRef`,
  `socket_delivery` active-mode registry.
- `erly-symbols` (workspace). `Atom`.
- `inventory` (workspace). Collects the `#[bif]`-submitted registrations.
- `tracing` (workspace). Structured trace-level diagnostics on the socket paths.
- `tokio` (workspace). Async runtime and net primitives.
- `rustls` (workspace). TLS 1.2 + 1.3 with ring backend.
- `ml-kem` (workspace). Pure-Rust FIPS 203 ML-KEM-768 for the `x25519mlkem768`
  PQ-hybrid kx group (`src/pq_kx.rs`). Direct external dep, not a cross-crate
  edge to `dreamvm-bif-crypto` (keeps the layer DAG intact).
- `tokio-rustls` (workspace). Async TLS I/O via tokio.
- `rustls-pemfile` (workspace). PEM cert + key parsing.
- `socket2` (workspace). `setsockopt`/`getsockopt` on a dup fd.
- `rcgen` (dev-dep). Self-signed cert generation for tests.

## Definition of done (v0.4 C2) -- all complete

This DoD is the v0.4 C2 milestone only; the v0.5 / v0.6 sections below append
the post-v0.4 surface (the live `BIF_REGISTRY` now carries 26 MFAs across 19
function names -- see the *Scope* section here plus the *v0.5* / *v0.6*
sections).

- `:ssl` BIF list implemented (14 v0.4 BIFs across 11 function names).
- Integration tests exercising TLS listen/accept/send/recv/close.
- Certificate loading via `{certfile, Path}` + `{keyfile, Path}` opts.
- `ssl:peercert/1` implemented (returns `{error, no_peercert}` when
  no client cert presented; returns `{ok, DER}` when mTLS is used).
- Scope doc at `Status: ready`.
- All five preflight gates green.

## A6 v0.5 follow-ups -- landed

- **Read/write half split (done).** `TlsSocketState` now splits the
  `TlsStream` into a `ReadHalf` / `WriteHalf` via `tokio::io::split` (the
  duplex-split pattern for a single TLS object, where the rustls record state
  is shared), each behind its own `Arc<Mutex<...>>`. `tls_socket_recv` locks
  only the read half and `tls_socket_send` locks only the write half, so a
  parked `recv` no longer blocks a concurrent `send`. Covered by
  `tls_send_proceeds_while_recv_is_blocked`. Closing shuts down the write half
  (close_notify) then takes both halves; an implicit drop of the last clone
  closes the fd on its own.

- **`ssl:controlling_process/2` (partial -- owner-pid re-target done).**
  The BIF now records the new controlling process pid on the socket resource
  (`TlsSocketState::set_owner`) and validates `(#sslsocket{}, pid)`
  (`function_clause` otherwise) / unknown-handle (`{error, einval}`). Same
  split as `dreamvm-bif-inet`: the owner-check (needs the caller pid) and the
  flush of already-queued `{ssl, Socket, _}` messages + active-mode delivery
  loop require the scheduler/process-model integration above this crate's
  layer. Recording the owner pid is the durable, layer-correct half. Covered by
  `controlling_process_records_new_owner` and the bad-arg / unknown-socket
  tests. OTP: `ssl.erl:2745` (`controlling_process/2` ->
  `ssl_gen_statem:new_user/2`).

## v0.5 -- active-mode `{ssl, Socket, Data}` delivery (A7, done)

`ssl:setopts({active, once | true | N})` arms a tokio reader task over the TLS
read half (A6's split `ReadHalf`); the task pushes `SocketMessage`s onto a
`std::sync::mpsc` channel in the process-global
`dreamvm_resources::socket_delivery` registry, which the scheduler drains and
renders as `{ssl, Socket, Data}` / `{ssl_closed, Socket}` /
`{ssl_error, Socket, Reason}` (and `{ssl_passive, Socket}` for active:N),
delivering to the controlling process and waking it. `getopts` reports the live
`active` state; `ssl:close/1` deregisters and signals the reader to stop. The
TCP and TLS paths share the registry and the scheduler drain (one `SocketKind`
selects the atom family); the per-resource arming glue is duplicated against
`TlsSocketState` rather than abstracted, matching the rest of the inet/ssl
split. Covered by `active_once_real_tls_socket_delivers_one_then_passive`
(real-handshake TLS socket) and the cross-crate scheduler tests in
`dreamvm-sched/tests/async_io_delivery.rs`.

The `controlling_process/2` owner-check + mailbox flush remain deferred (caller
pid not threaded through the BIF surface) -- same as `dreamvm-bif-inet`.

## Owner-EOL sweep -- `close_owned_sockets_for_owner` (task #63)

`pub fn close_owned_sockets_for_owner(registry: &TlsRegistry, owner: &dreamvm_term::Pid, handle: &tokio::runtime::Handle) -> usize`
(in `crates/dreamvm-bif-ssl/src/tls.rs`, re-exported from `crates/dreamvm-bif-ssl/src/lib.rs`)
is the TLS counterpart of `dreamvm_bif_inet::close_owned_sockets_for_owner`.
It is called from the same scheduler `close_owned_ports` path on process exit.
For every socket/listener entry in that VM registry whose recorded
owner matches the dying pid it:

1. Deregisters active-mode delivery (`socket_delivery::deregister(id)`).
2. Closes the fd via `tls_socket_close` / `tls_listener_close` on the
   inner `Arc<Mutex<...>>` handles (the `ssl:close/1` path).
3. Removes the registry entry, dropping the registry's `Resource<T>` clone.

Removing the table entry releases the refcount floor that kept
`ForceCloseResourceDropHook` from firing; the GC can then free the
`ResourceInner` allocation when the last user-space term is collected.

A TLS process that crashes or is killed while holding a socket without
calling `ssl:close/1` now releases the fd on exit rather than leaking it
(the table's clone would otherwise hold `strong_count >= 2` indefinitely,
blocking the GC hook permanently).

**`ssl:controlling_process/2` safety**: sockets handed off via
`ssl:controlling_process/2` have their owner re-targeted
(`TlsSocketState::set_owner`). The sweep compares against the dying pid
only, so a handed-off socket is not closed when the original acceptor
exits.

**No double-close**: a socket already closed via `ssl:close/1` is no
longer in the table. `tls_socket_close` / `tls_listener_close` are
idempotent regardless.

**Performance**: O(n) scan per process exit (n = live TLS sockets +
listeners); the tables are keyed by `Arc`-pointer, not by owner pid.

## v0.6 Network/TLS surface -- landed

### Payload mode: `{mode, list | binary}` / `binary` / `list`

OTP's `ssl` (like `gen_tcp`) delivers received bytes as an Erlang **charlist**
by default; `binary` / `{mode, binary}` switches them to binaries. Probed
against an OTP 29.0.1 real-TLS loopback:

```
ssl:connect(..., [{active, false}])           -> recv => {ok, "xyz"}    (list)
ssl:connect(..., [{active, false}, binary])   -> recv => {ok, <<"xyz">>}
active once, default mode                      -> {ssl, S, "xyz"}        (list)
active once, {mode, binary}                    -> {ssl, S, <<"xyz">>}
```

**Bug fixed (BEAM divergence):** DREAM previously hard-coded binary delivery for
both passive `recv` and active-mode messages and silently ignored the
`{mode, _}` / `binary` / `list` options. A plain `ssl:connect` / `ssl:listen`
relying on the OTP `list` default observed a binary where OTP gives a charlist.
Now a `binary_mode` flag (`Arc<AtomicBool>`, default `false` = list) lives on
`TlsSocketInner`, set from the `{mode, _}` / `binary` / `list` option on
`ssl:connect/3,4`, `ssl:handshake/2,3`, and `ssl:setopts/2`; the server side
inherits the listener's mode (`TlsListenerState::binary_mode`, parsed from the
`ssl:listen/2` opts) on each `transport_accept` / `accept`. The active-mode
reader renders the list-mode payload as a charlist via
`SocketMessage::Framed { http: false }` (the same path `dreamvm_bif_inet`'s
list-mode `gen_tcp` reader uses); passive `recv/2,3` renders via
`recv_payload_term`. Both read the flag live, so a mid-stream
`setopts({mode, _})` takes effect on the next read.

Phoenix/Bandit pass `binary` explicitly (and the server-side HTTP framing path
goes through `{packet, http_bin}` -> `Framed`, independent of this flag), so the
HTTPS acceptance path is unaffected. Covered by `recv_default_list_mode_returns_charlist`,
`recv_binary_mode_returns_binary`, `setopts_mode_list_flips_to_charlist`,
`handshake_3_applies_mode_opt`, and the `parse_mode_opt_recognises_all_spellings`
unit test. OTP: `inet:mod_options/2` folds `binary` / `list` / `{mode, _}` into
the `mode` field (`lib/kernel/src/inet.erl`); `ssl` threads the same set.

### ssl:connect/3,4 -- client-side TLS

`ssl:connect/3,4` opens an outbound TLS connection. The rustls
`ClientConfig` is built per-call from the options list. Supported
options:

- `{verify, verify_none}` -- skip server cert verification (dev/test).
  Uses a no-op `ServerCertVerifier`. The BEAM-observable contract: DREAM
  accepts any server cert, matching OTP's `{verify, verify_none}` stance.
- `{verify, verify_peer}` (default) + `{cacertfile, Path}` -- verify
  server cert chain against a PEM CA bundle.
- `{verify, verify_peer}` + `{cacerts, List}` -- inline CA trust anchors.
  Each list element is a bare DER binary, an OTP `{der, Der}` wrapper, or a
  `combined_cert()` record `#cert{der=Der, otp=_}` = `{cert, Der, _}`. The
  record form is exactly what `public_key:cacerts_get()` returns, so
  `{cacerts, public_key:cacerts_get()}` (the OTP HTTPS-client idiom and the
  OTP-25 `verify_peer` default) works as-is; DREAM reads each element's `der`
  field into the rustls root store. OTP: `ssl.erl` `client_option_cert/0`
  accepts `{cacerts, [der_encoded()] | [combined_cert()]}`;
  `ssl_config:init_cacerts/2`. Both `cacertfile` and `cacerts` roots are
  combined when both are given. The shared `extract_der_cert` helper also reads
  the `#cert{}` shape on the `ssl:listen/2` mTLS path.
- `{server_name_indication, HostString}` -- SNI override.
- `{alpn_advertised_protocols, [Binary]}` -- client-side ALPN protocol list
  (the server-side counterpart is `{alpn_preferred_protocols, _}` on
  `ssl:listen/2`; see the ALPN section below).
- `{active, true | once | N}` / `{versions, [tls_version()]}` -- honoured at
  connect time. The active-mode arm is parked on the socket and applied on-slot
  by the scheduler (`arm_pending_connect_active`, mirroring the gen_tcp connect
  path), because the connect trap future runs on a tokio worker where the
  socket-delivery registry is not installed. Differential-loopback verified
  against OTP 29.0.1; before this an `ssl:connect(... [{active, once}])` socket
  was never armed and a `receive {ssl, S, _}` blocked forever (DREAM delivered
  nothing where OTP delivers `{ssl, S, Data}` + `{ssl_closed, S}`).

- `{depth, N}` -- maximum number of non-self-issued intermediate certificates
  that may follow the peer cert in a valid path. Default `1` (OTP). rustls'
  `WebPkiServerVerifier` has no path-length knob, so DREAM wraps it in
  `DepthLimitedVerifier`, which rejects a presented chain whose intermediate
  count exceeds `depth` before delegating to webpki. A chain that exceeds the
  limit fails the handshake with a `{tls_alert, {handshake_failure, _}}` --
  matching OTP 29.0.1's `{bad_cert, max_path_length_reached}` handshake_failure
  (loopback-verified: `{depth, 0}` rejects a 1-intermediate chain, accepts a
  direct CA-signed cert; `{depth, 1}` accepts the 1-intermediate chain). The
  depth-limited verifier is cached keyed by (root set, depth) on the resumption
  path so depth enforcement and session resumption coexist. Covered by
  `depth_limited_verifier_rejects_overlong_chain` +
  `parse_connect_opts_depth_is_recorded`.

**Client `{verify_fun, {Fun, State}}` -- runs the fun on the VM per cert.** OTP
calls the fun per cert in the SERVER's chain to OVERRIDE the default decision (it
can both accept an untrusted cert AND reject a WebPki-valid one). DREAM captures
the fun + the native-callback handle on-slot (`build_verify_fun_driver`) and
wraps the server-cert verifier in `VerifyFunServerVerifier` (`crate::verify_fun`);
inside the rustls callback it applies `F(OtpCert, Event, UserState)` on the VM
per presented certificate over the real chain verdict, threading `UserState` and
honouring the return: `{valid,_}`/`{valid_peer,_}` continue (or OVERRIDE a
`{bad_cert,_}`), `{unknown,_}` continues on the `{bad_cert,_}` arm, `{fail,_}`
aborts the handshake. BOTH fun arities are supported: the closure's arity is read
on-slot and OTP's `apply_fun/5` dispatch is honoured -- `F(OtpCert, Event, UserState)`
for the 3-arity form, `F(OtpCert, DerCert, Event, UserState)` for the 4-arity form
(the raw presented DER is the 2nd argument, byte-for-byte). A fun of any other
arity is rejected with the honest `{error, {options, verify_fun}}` (OTP's
`opt_verify_fun/3` accepts only arity 3 or 4). The `OtpCert` is the DEEP
`pkix_decode_cert(_, otp)` term OTP's path validation actually hands the fun
(`dreamvm_bif_crypto::decode_otp_certificate_deep`): normalised `'SignatureAlgorithm'`
tags, a deep `'OTPSubjectPublicKeyInfo'` SPKI with the deep-decoded key
(`{'RSAPublicKey',N,E}` / `{'ECPoint',<<_>>}`), and deep-decoded `keyUsage` /
`basicConstraints` / `extKeyUsage` / `subjectAltName` / `subjectKeyIdentifier` /
`authorityKeyIdentifier` / `certificatePolicies` / `authorityInfoAccess` extension
values -- all byte-exact vs OTP 29.0.1 (`dreamvm-bif-crypto`
`deep_otp_certificate_matches_pkix_decode_cert`,
`deep_otp_certificate_san_ski_aki_match_otp`,
`deep_subject_alt_name_directory_name_matches_otp`,
`deep_authority_info_access_matches_otp`, `deep_certificate_policies_matches_otp`).
`Event` is
`valid` (CA) / `valid_peer` (peer) on a valid chain or `{bad_cert, Reason}` on a
rejected one. The apply is driven from the SYNCHRONOUS verifier via a blocking seam
(`block_in_place` on the native-callback one-shot; the scheduler thread fulfils
it), so it needs a multi-thread runtime with a handle installed. Where the seam
is UNAVAILABLE (no daemon / current-thread drive / un-encodable fun) DREAM keeps
the honest `{error, {options, verify_fun}}` rather than silently running default
WebPki validation -- the divergence was loopback-verified in BOTH directions vs
OTP 29.0.1 (`{fail,_}` made DREAM connect where OTP rejects; `{valid,_}` made
DREAM reject where OTP accepts). Contract logic covered by the `verify_fun::tests`
(real rcgen cert fixtures + a recording invoker); the on-VM apply + `{fail,_}`
abort proven end-to-end on a real `Scheduler` running an OTP-29-`erlc` fixture in
`dreamvm-sched/tests/verify_fun_dynamic.rs`; the seam-unavailable degradation by
`connect_with_verify_fun_without_seam_returns_options_error`.

RESIDUALS (precise). Two are rustls-seam-bounded (unreachable without a rustls
capability DREAM does not have); one is a bounded extension-decode surface.

(a) `{extension, #'Extension'{}}` events do NOT fire. OTP fires this event once
per certificate extension the ssl app does not itself recognise, letting the fun
adjudicate it. rustls' `ServerCertVerifier`/`ClientCertVerifier` callback exposes
ONLY a whole-chain accept/reject verdict -- it never surfaces an
extension-by-extension callback, and it fully parses/acts on the extensions it
cares about internally. There is no rustls seam from which to enumerate "extensions
unknown to the verifier" mid-validation, so the event is genuinely unreachable on
the current rustls verifier API. Firing it would require either a rustls API that
yields per-extension callbacks during path building, or DREAM re-implementing
path validation itself (parsing every cert's extensions and running the ssl app's
known-extension set) instead of delegating to rustls -- a substantially larger,
non-additive change. Documented as unreachable, not deferred.

(b) On a rejected chain the `{bad_cert, Reason}` event is attributed to the PEER
certificate (rustls gives ONE chain-level verdict, not a per-cert failure), and a
`{valid,_}` override does not re-run validation of the remaining certs. Same
rustls-seam limit: rustls does not expose which cert in the path failed.

(c) The abort's TLS alert atom is rustls' mapping (`ApplicationVerificationFailure
-> access_denied`), not OTP's per-`Reason` alert (`{fail,{bad_cert,_}}` ->
bad_certificate / `{fail,Other}` -> handshake_failure). The load-bearing behaviour
-- the handshake ABORTS on `{fail,_}` -- is faithful; only the alert-description
atom the peer observes is DREAM's. rustls' verifier callback returns a
`rustls::Error` whose alert mapping is fixed by rustls; surfacing OTP's exact
per-Reason alert would require rustls to accept a caller-chosen `AlertDescription`
from the verifier (it does not). Same alert-atom residual class as
`sni_fun`/`StaplingVerifier`.

(d) Extension deep-decode covers the load-bearing set a `verify_fun` / chain
validator inspects: `keyUsage`, `basicConstraints`, `extKeyUsage`,
`subjectAltName` (the `GeneralName` list -- `dNSName` / `iPAddress` / `rfc822Name`
/ `uniformResourceIdentifier` / `registeredID` / `directoryName`),
`subjectKeyIdentifier`, `authorityKeyIdentifier`, `authorityInfoAccess`, and
`certificatePolicies` -- all byte-exact vs OTP 29.0.1. Bounded residual (finite
ASN.1-decode surface, NOT rustls-bounded -- extend `deep_extension_value` in
`dreamvm-bif-crypto` to close): `cRLDistributionPoints` stays RAW BY DESIGN --
OTP's OTP-cert path calls `decode_extensions(_, crl_later)`, whose workaround
leaves it as the raw open type, so matching means keeping it raw here too; the
rarer standard extensions (`nameConstraints`, `policyConstraints`,
`policyMappings`, `issuerAltName`, `subjectInfoAccess`, `inhibitAnyPolicy`,
`subjectDirectoryAttributes`, ...) plus a `certificatePolicies` `UserNotice`
qualifier and the exotic `GeneralName` alternatives (`otherName` / `x400Address` /
`ediPartyName`) stay raw. A `verify_fun` that pattern-matches one of those rarer
deep values sees raw bytes.

(`{partial_chain, _}`, `{crl_check, _}`, and `{customize_hostname_check, _}`
remain accepted-and-ignored backlog notes.)

Mutual TLS (`{certfile, ...}` + `{keyfile, ...}` for client cert) deferred
(see Deferred section).

**Bug fixed (BEAM divergence, httpc-https-verify sweep):** `ssl:connect` with
`{verify, verify_peer}` (explicit OR the OTP-26 client default) and NO CA roots
now fails fast with
`{error, {options, incompatible, [{verify, verify_peer}, {cacerts, undefined}]}}`
-- the OTP config-validation error raised BEFORE the TCP/TLS connect -- rather
than attempting a handshake against an empty trust store and returning a
`{tls_alert, {unknown_ca, _}}` from the rejected handshake. The verdict was
already correct (the connection is refused either way; no bad cert is accepted),
but the error SHAPE must match C BEAM: a config error, not a TLS alert. This
mirrors the server-side `ssl:listen/2` check (`resolve_client_verifier`). The
check keys on the resolved root store being empty (`root_store.is_empty()` in
`build_client_config`), so a `cacertfile` that yields zero certs also trips it,
matching OTP's "cacerts == undefined" semantics. OTP:
`lib/ssl/src/ssl_config.erl` `opt_cacerts/3`. Covered by
`build_client_config_verify_peer_without_roots_is_incompatible`,
`build_client_config_bare_without_roots_is_incompatible`, and
`build_client_config_verify_none_without_roots_is_ok` (verify_none must NOT trip
it). The full httpc-https client verify surface (verify_peer accept/reject
verdicts + the `tls_alert` / `options-incompatible` error shapes, SNI, IP-SAN,
inline-DER trust anchors, hostname checking, TLS 1.2/1.3 pinning) is pinned
against OTP 29.0.1 by `crates/dreamvm/tests/httpc_https_verify_diff.rs` (the
`httpc_https_verify` self-asserting fixture). The `tls_alert` description STRING
differs between the rustls and OTP backends (e.g. `"invalid peer certificate:
UnknownIssuer"` vs OTP's `"TLS client: ... Unknown CA\n"`); the alert ATOM
(`unknown_ca` / `bad_certificate`) and the tuple shape match, and the oracle
asserts on the atom + shape, not the human-readable string. A documented
liveness caveat: a PERSISTENT TLS acceptor loop wedges after a client aborts a
handshake on a verify reject -- see the backlog `Network / TLS` entry; the
oracle uses single-shot responders to stay green.

The underlying socket is wrapped in `TlsStreamWrapper::Client` and
registered in the current VM's `TlsRegistry`. All post-connect BIFs (send/recv/close/
setopts/getopts/peercert/connection_information) work on client sockets
identically to server sockets.

### OCSP stapling -- `{stapling, staple | no_staple | map()}` (client-only in OTP)

**OCSP stapling is a CLIENT-ONLY option in OTP 29.** Verified against the pinned
OTP 29.0 source: `#certificate_status{}` (the stapled-response handshake record)
is only ever *decoded* in `lib/ssl` -- the OTP ssl server never *encodes/sends*
one, and there is no server-side option anywhere in OTP 29 to provide or load an
OCSP response. `ssl_config:opt_stapling/3` accepts `{stapling, _}` only on the
client role; on a server role it calls `assert_client_only(stapling, _)`. This
contradicts the common assumption that an OTP server can staple -- it cannot.
DREAM matches OTP exactly rather than inventing a non-OTP server extension (which
would be a NO-SURPRISES divergence: OTP errors where DREAM would succeed).

**Server side (`ssl:listen/2`, `handshake/2,3`):** a `{stapling, _}` option is
rejected with `{error, {option, client_only, stapling}}` BEFORE binding the
listener (`client_only_option_error`, `opt_key_present`), matching OTP's
`role_error(true, client_only, stapling)`. Serving staples is deliberately NOT
implemented -- OTP provides no such option, so it belongs (if ever) to a
DREAM-only NORTHSTAR extension under a distinct, non-OTP option name, never under
`stapling`.

**Client side (`ssl:connect/3,4`):** OTP's option shape is honoured:
- `{stapling, staple}` or `{stapling, #{ocsp_nonce => bool}}` (any map) enables
  stapling.
- `{stapling, no_staple}` (OTP default) disables it.
- Any other value -- **including `true` / `false`** -- is `{error, {options,
  {stapling, Value}}}`, raised before the dial (`validate_client_stapling`,
  `stapling_opt_verdict`), matching OTP's `option_error(stapling, Value)`. (A
  prior DREAM build wrongly accepted `{stapling, true}`.)

The *request* leg needs no extra wiring: rustls always emits the `status_request`
extension in the ClientHello (`CertificateStatusRequest::build_ocsp()`) and
passes the server's stapled response -- possibly empty -- to the
`ServerCertVerifier`'s `ocsp_response` argument (TLS 1.2 and TLS 1.3). The
*enforcement* leg is `StaplingVerifier`: when stapling is enabled under
`{verify, verify_peer}`, `build_client_config` wraps the (depth-limited webpki)
verifier so that an **empty** `ocsp_response` hard-fails the handshake with a
`bad_certificate` alert -- reproducing OTP's `{bad_cert, missing_ocsp_staple}`
-> `?BAD_CERTIFICATE` (`ssl_certificate:cert_status_check/5`,
`ssl_handshake.erl`). Before this wrapper a DREAM stapling client SUCCEEDED
against a non-stapling server where OTP FAILS -- the dominant observable
divergence, now closed. Under `{verify, verify_none}` no cert validation runs, so
(as in OTP) the staple is not enforced. Stapling forces the fresh (non-shared)
verifier path, so it does not share the resumption-cached verifier `Arc`; a
stapling client that cannot abbreviate simply does a full handshake that
re-presents and re-enforces the staple.

Covered by `stapling_verifier_rejects_missing_staple_with_bad_certificate` (a
real rcgen CA->leaf chain: empty staple -> `bad_certificate` alert atom via
`tls_alert_reason`; present staple -> inner verifier accepts),
`stapling_opt_verdict_classifies_values`,
`validate_client_stapling_accepts_valid_and_absent`,
`validate_client_stapling_rejects_bool_with_options_error`,
`listen_with_stapling_opt_is_client_only_error`, and
`parse_connect_opts_stapling_staple_sets_flag` (staple + map forms).

**OCSP-response content validation (shipped):** a *present* staple is now fully
validated, not merely trusted. `StaplingVerifier` runs
`dreamvm_bif_crypto::ocsp::validate_staple` -- a Rust mirror of OTP's
`public_key:pkix_ocsp_validate/5` -- over the stapled `OCSPResponse`:
`BasicOCSPResponse` responder-signature check (responder = the issuer or a
delegated `id-kp-OCSPSigning` cert), `producedAt`/`thisUpdate`/`nextUpdate`
freshness, and the `good`/`revoked`/`unknown` cert-status. The verdict maps onto
OTP's alerts: `good` -> accept, `revoked` -> `certificate_revoked` (`{bad_cert,
{revoked, _}}`), everything else (unknown status, bad responder signature, stale,
nonce mismatch, no matching single response, malformed) -> undetermined ->
`bad_certificate` (`{bad_cert, {revocation_status_undetermined, _}}`). Covered by
`dreamvm-bif-crypto/tests/ocsp_validate.rs` over real OCSP-response DER fixtures.

**OCSP nonce -- unreachable via rustls (documented residual, not faked):** the
`{stapling, #{ocsp_nonce => true}}` opt-in cannot be honoured on the client.
rustls' `CertificateStatusRequest::build_ocsp()` (0.23, `src/msgs/handshake.rs`)
hardcodes empty `responder_ids` and empty request `extensions`, and both that
enum and `OcspCertificateStatusRequest` are `pub(crate)` -- there is NO public
API to inject the RFC 8954 nonce request extension into the ClientHello
`status_request`. Same unreachable-seam class as the verify_fun `{extension}`
residual above.

The residual is NARROW because OTP does not send a nonce by DEFAULT either:
`?DEFAULT_OCSP_NONCE_OPT = false` (`ssl_internal.hrl`), so `{stapling, staple}`
and `#{}` yield `tls_handshake:ocsp_nonce/1 = undefined` -- no nonce sent, none
checked. DREAM passes `None` to `validate_staple`, taking exactly OTP's
`pubkey_ocsp:verify_nonce/2` `{undefined, _} -> {ok, _}` arm (accept regardless
of any response nonce). So `{stapling, staple}` / `#{}` are FULL PARITY. The
nonce COMPARISON itself is complete and tested (all three `verify_nonce` arms:
match / mismatch / requested-but-absent, `ocsp_validate.rs`); only the client
SEND leg is missing. The sole behavioural divergence is under `#{ocsp_nonce =>
true}` AND an OCSP-response-replay attack: OTP sends a fresh nonce and REJECTS a
response echoing a stale/foreign nonce (`nonce_mismatch`); DREAM, unable to send
the nonce, accepts it. DREAM ENABLES stapling (matching OTP's connect success in
the normal case) rather than erroring on the map -- erroring would be the LARGER
surprise (OTP connects fine where DREAM would refuse a valid option). Closing it
requires a rustls API to set OCSP request extensions.

### ssl:setopts/2 and inet:setopts/2 -- real kernel socket options

The following options are now applied to the underlying TCP socket via
`setsockopt` using `socket2::SockRef` on a dup fd captured at socket
construction (`AsFd::as_fd().try_clone_to_owned()`):

| Option | syscall | Notes |
|--------|---------|-------|
| `{nodelay, Bool}` | `TCP_NODELAY` | Nagle algorithm off/on |
| `{keepalive, Bool}` | `SO_KEEPALIVE` | TCP keepalive probes |
| `{recbuf, N}` | `SO_RCVBUF` | Linux doubles and clamps to rmem_max |
| `{sndbuf, N}` | `SO_SNDBUF` | Linux doubles and clamps to wmem_max |

Options that affect rustls config (`versions`, `ciphers`, `verify`, etc.)
are accepted and silently ignored post-handshake (config is immutable).
`{active, _}` continues to arm/disarm the active-mode delivery loop.

### ssl:getopts/2 and inet:getopts/2 -- real socket state reads

`nodelay`, `keepalive`, `recbuf`, and `sndbuf` are now read from the kernel
socket state via `getsockopt` on the dup fd. `active` continues to report
the live delivery state. Linux note: `SO_RCVBUF` / `SO_SNDBUF` reads may
return double the set value (kernel clamps + doubles the buffer).

### ssl:cipher_suites/2,3 and ssl:filter_cipher_suites/2

`ssl:cipher_suites(Description, Version)` returns the rustls ring provider's
cipher suite list for the given TLS version as OTP-compatible
`erl_cipher_suite()` maps (`#{cipher => ..., key_exchange => ..., mac => ..., prf => ...}`).

Supported versions: `tlsv1.3` (3 suites), `tlsv1.2` (6 suites).
Unsupported versions (`tlsv1.1`, `tlsv1`) return `[]`.
`anonymous` description always returns `[]` (no anonymous suites in rustls).

`ssl:cipher_suites(Description, Version, StringType)` (the `/3` rfc / openssl
form) returns `[string()]` -- each suite name is a **charlist**, NOT a binary.
OTP's spec is `cipher_suites/3 -> [string()]` and
`ssl_cipher_format:suite_map_to_str/1` builds names with `atom_to_list ++ ...`.
A prior implementation emitted `[binary()]`, which `is_list/1` rejected -- a
silent BEAM divergence on the element type. Fixed; pinned by
`cipher_suites_3_string_form_returns_charlists_not_binaries`.

`ssl:filter_cipher_suites(Suites, Filters)` applies each `{Key, Fun}` entry
in `Filters` against the corresponding key in each suite's `erl_cipher_suite()`
map using AND semantics -- a suite is retained only if every supplied filter
fun returns `true`. Empty `Filters` (`[]`) returns `Suites` unchanged (fast
path, no fun invocations). Dispatch goes through `SslHoBifTable` in
`dreamvm-interp` -- the same synchronous `apply_fun` dispatch pattern as
`dreamvm-bif-lists`' higher-order BIFs.

OTP semantics honoured:
- First-match-wins for duplicate keys (mirrors `proplists:get_value`).
- Unknown filter keys silently ignored.
- Non-boolean return from a filter fun raises `badarg` (OTP raises
  `case_clause`; the exception class differs but the failure is explicit
  rather than silent).

DREAM deviation: `ssl_cipher:crypto_support_filters/0` is not applied. All
suites returned by `ssl:cipher_suites/2` are already ring-backed by
construction; the crypto-support filter would pass unconditionally anyway.

### Suite-name codecs: ssl:suite_to_str/1, suite_to_openssl_str/1, str_to_suite/1

Pure, deterministic, handshake-free codecs over the `erl_cipher_suite()`
namespace (no network, independent of which suites rustls can negotiate):

- `ssl:suite_to_str(Map) -> string()` -- the RFC name (a charlist).
- `ssl:suite_to_openssl_str(Map) -> string()` -- the OpenSSL name. TLS 1.3
  (`key_exchange => any`) uses the RFC name; pre-1.3 AEAD suites use the
  OpenSSL dash form.
- `ssl:str_to_suite(Name) -> erl_cipher_suite() | {error, {not_recognized, Name}}`
  -- accepts BOTH RFC and OpenSSL name strings (OTP routes both through
  `suite_openssl_str_to_map`). The input is echoed back verbatim in the
  error tuple, including non-charlist inputs (e.g. a binary), matching OTP's
  `try ... catch _:_ -> {error, {not_recognized, Name}}`.

Implemented over the **AEAD cipher namespace** (GCM / CCM / CHACHA20_POLY1305)
via a single static name table, byte-faithful to OTP 29's
`ssl_cipher_format:suite_map_to_str/1` + `suite_map_to_openssl_str/1`
(verified by the `cipher_negotiation_oracle` differential test). This covers
every suite `ssl:cipher_suites/2,3` returns in OTP 29 plus the broader TLS 1.2
AEAD shapes a caller might construct.

Documented gap: legacy non-AEAD suites (CBC / RC4 / 3DES with SRP / PSK / anon
key exchanges) are not enumerated. rustls cannot negotiate any of them and
they are removed or deprecated in modern TLS; reproducing OTP's ~200-clause
legacy name tables would be dead surface. For a legacy / unknown suite,
`str_to_suite/1` returns OTP's exact `{error, {not_recognized, Name}}` and
`suite_to_str/1` raises `function_clause` (the map matches no AEAD arm) --
both match OTP for any input OTP itself rejects; they diverge only on legacy
suites DREAM has no way to use.

Note: there is **no** `ssl:openssl_str_to_suite/1` in OTP 29 -- the OpenSSL
direction is one-way (`suite_to_openssl_str/1`); `str_to_suite/1` already
accepts OpenSSL names on input.

### ssl:prepend_cipher_suites/2, append_cipher_suites/2

Map-list reorder ops over a suite list:

- `prepend_cipher_suites(Preferred, Suites) -> Preferred ++ (Suites -- Preferred)`
  (move `Preferred` to the head, dropping duplicates from the tail).
- `append_cipher_suites(Deferred, Suites) -> (Suites -- Deferred) ++ Deferred`
  (move `Deferred` to the tail).

The `(A -- B)` step is Erlang `lists:subtract/2` (first-occurrence removal,
order preserving). These cover the common deterministic map-list form (what
`cipher_suites/2,3` output feeds into). The filter-list form (first arg is a
`[{key_exchange|...,Fun}]` proplist) is the higher-order
`filter_cipher_suites/2` path already covered by `SslHoBifTable`.

### ssl:versions/0, groups/0,1, eccs/0,1 -- capability introspection

These advertise DREAM's negotiation capability. The **shape** matches OTP;
the **contents** are DREAM's honest rustls-backed subset (never OTP's larger
advertised list -- a fabricated capability is a silent BEAM divergence).

- `ssl:versions/0` -- OTP-shaped proplist. `supported` / `available` /
  `implemented` report `['tlsv1.3','tlsv1.2']` (rustls); the DTLS lists are
  empty. DREAM honestly omits the deprecated `tlsv1.1` / `tlsv1` that OTP
  still lists under `available` / `implemented` -- rustls cannot speak them.
- `ssl:groups/0,1` -- `[x25519mlkem768, x25519, secp384r1, secp256r1]`: the PQ
  hybrid `x25519mlkem768` leads (matching OTP 29's default ordering), then the
  rustls ring provider's classical groups as fallback. `groups(default)` returns
  the same; any other argument raises `function_clause`. See *Post-quantum
  (ML-KEM) hybrid* below.
- `ssl:eccs/0,1` -- the same curve set for ECDHE. `eccs('tlsv1.2')` (and the
  older TLS / DTLS versions) returns the list; `eccs('tlsv1.3')` returns OTP's
  `{error, {badarg, not_sup_in, 'tlsv1.3'}}` (1.3 negotiates curves via
  `supported_groups`, not the ECC extension); other versions raise
  `function_clause`.

**Post-quantum (ML-KEM) hybrid -- CLOSED (pure Rust, no aws-lc-rs).** OTP 29
ships PQ-hybrid TLS default-on. Verified against OTP 29.0.1
(`mise exec -- erl`, `ssl:groups(default)`):

```
[x25519mlkem768, x25519, x448, secp521r1, secp384r1, secp256r1,
 brainpoolP512r1tls13, brainpoolP384r1tls13, brainpoolP256r1tls13]
```

The default-offered TLS 1.3 `supported_groups` LEAD with the hybrid
`x25519mlkem768` (ML-KEM-768 + X25519), gated on the linked OpenSSL 3.5+
exposing ML-KEM (`tls_v1:default_pqc_hybrid_groups/0`, filtered by
`crypto:supports(kems)`). rustls 0.23.40's ring provider ships only classical
groups; its ML-KEM lives in the **aws-lc-rs** provider (C toolchain / NASM),
which DREAM does not link.

DREAM closes this the DREAM-aligned way instead. `src/pq_kx.rs` implements
`x25519mlkem768` as a custom rustls `SupportedKxGroup`:

- **ML-KEM-768** via the pure-Rust RustCrypto `ml-kem` crate (FIPS 203) -- the
  same primitive `dreamvm-bif-crypto` already ships for
  `crypto:encapsulate_key/2` and the SSH `mlkem768x25519-sha256` kex. Pulled as
  a direct external dep on `dreamvm-bif-ssl` (not a cross-crate edge to
  `dreamvm-bif-crypto`, which would add a same-layer DAG edge for one primitive);
  `cargo xtask check-layers` stays green.
- **X25519** via rustls's own ring `kx_group::X25519`, reused unchanged.
- Combined per **`draft-ietf-tls-ecdhe-mlkem`** (codepoint `0x11ec`,
  post-quantum-first): ClientHello share = ML-KEM-768 encapsulation key (1184) ++
  X25519 public (32); ServerHello share = ML-KEM-768 ciphertext (1088) ++ X25519
  public (32); shared secret = ML-KEM secret (32) ++ X25519 secret (32). The
  `Hybrid`/`Layout` combinator is a faithful port of rustls 0.23.40's own
  `crypto::aws_lc_rs::pq::hybrid` reference (upstream's is `pub(crate)`), so the
  wire construction stays auditable against the authority byte-for-byte.

`dream_provider()` prepends the hybrid to the ring group set, and BOTH the
client (`versioned_client_builder`) and server (`versioned_server_builder`)
config paths build from it via `builder_with_provider` -- so the hybrid is
offered regardless of any process-default provider another crate installs. The
classical groups are preserved as fallback (offered second; via
`ActiveKeyExchange::hybrid_component` the classical x25519 share also rides in
the same ClientHello, so a classical-only peer completes without a
HelloRetryRequest).

**Evidence.** `tls::tests::x25519mlkem768_negotiated_in_dream_handshake` drives a
real TLS 1.3 handshake between two DREAM peers built from the production config
builders and asserts both sides negotiate `x25519mlkem768`
(`negotiated_key_exchange_group()`); `pq_kx`'s unit round trips verify the KEM +
full-hybrid secret agreement and the wire-share lengths. The OTP-interop leg: a
default OTP 29 peer leads its own offer with `x25519mlkem768`, so it is selected
against DREAM (both lead with it) -- and the classical fallback keeps the
existing `httpc_https_verify_diff` / `httpd_https_diff` DREAM<->OTP-29 interop
tests green. Automated OTP<->DREAM live-handshake packet capture was not driven in
this lane; the DREAM-side negotiation proof plus OTP's documented default
ordering establish parity.

Residual honest narrowness vs OTP (still flagged, not closed here): the
classical tail lacks x448 / brainpool / FFDHE (a rustls ring limitation, not a
PQ gap). The `cipher_negotiation_oracle::groups_reports_pq_hybrid_lead_then_classical_fallback`
test pins the offered set and must be updated alongside this doc if that tail
widens.

### ssl:connection_information/1,2

Returns a proplist of negotiated TLS session metadata:

- `{protocol, Atom}` -- e.g. `tlsv1.3`, `tlsv1.2`
- `{session_resumption, boolean()}` -- abbreviated (resumed) handshake.
- `{selected_cipher_suite, Map}` -- OTP `erl_cipher_suite()` map shape
  (`#{cipher := aes_256_gcm, key_exchange := any, mac := aead, prf := sha384}`),
  built via `cipher_desc_to_map` from the negotiated suite -- OTP-canonical
  atoms, NOT the rustls debug string. The legacy `cipher_suite` item (removed in
  OTP 23, `ssl.erl:2769`) is NOT a recognised key: a
  `connection_information(S, [cipher_suite])` returns `{ok, []}`, matching OTP
  29.0.1.
- SNI, role-split + charlist (mutual-TLS/SNI sweep fix). The SNI value is a
  **charlist** (OTP's `inet:hostname()` form), NOT a binary, and the key is
  role-specific (verified against an OTP 29.0.1 loopback probe):
  - server side: `{sni_hostname, Charlist}` -- the SNI the client sent in its
    ClientHello, captured via `ServerConnection::server_name()`.
  - client side: `{server_name_indication, Charlist}` -- the SNI DREAM sent,
    echoed as a charlist; `sni_hostname` is omitted client-side.
  The previous code returned the SNI as a binary under `sni_hostname` on both
  roles -- a BEAM divergence on both the value type and the client key name.
- `{session_id, <<>>}` -- bounded rustls limit: rustls does not expose the
  session id via its public API; OTP returns the real 32-byte id (TLS 1.3) /
  session id (TLS 1.2). Documented gap.

Documented gaps NOT returned by `/1` (OTP does return them; DREAM cannot):

- `{session_data, Binary}` -- OTP returns `term_to_binary(#session{})`, the full
  internal OTP session record serialised for external cache storage. DREAM has no
  equivalent internal session record to serialise (rustls manages session state
  opaquely). Unknown key -> `{ok, []}` on `/2`.
- The ssl options echo (`{verify, _}`, `{versions, _}`, `{ciphers, _}`,
  `{session_tickets, _}`, and ~20 more option keys) -- OTP's `ssl_options_list/1`
  appends the full negotiated options map to `connection_information/1`'s
  proplist. DREAM does not store the full options map in `TlsSessionInfo` and
  cannot echo them back. The keys are recognised as unknown and silently dropped
  by `/2`, matching OTP's behaviour for unrecognised keys -- but `/1` omits them
  entirely rather than echoing them back as OTP does. This gap is visible to
  callers that iterate over `/1`'s output and look for option keys. Closing it
  would require threading the full options proplist through to `TlsSessionInfo`.

Deliberately NOT returned by `/1` (OTP 29.0.1 also omits these):

- `peer_cert` -- reached only via `ssl:peercert/1`; never a
  `connection_information` key in OTP. `connection_information(S, [peer_cert])`
  returns `{ok, []}` matching OTP.
- `client_random` / `server_random` -- OTP's `security_info/1` set, returned
  only by `/2` with an explicit key list. OTP gives the real 32-byte ClientHello
  / ServerHello randoms; rustls does not expose them via its public API
  (`dangerous_extract_secrets` yields traffic secrets, not the handshake
  randoms), so DREAM's `/2` resolves them to `undefined` (bounded rustls limit)
  and `/1` omits them.
- `ticket` -- NOT a real OTP 29.0.1 `connection_information` key. Probed
  against OTP 29.0.1: `connection_information(C, [ticket])` returns `{ok, []}`.
  `session_data` (above) is the correct key for session serialisation.

`connection_information/2` accepts an item name list and filters to those keys
(unknown keys silently dropped, matching OTP).

### Design: TlsStreamWrapper + session info capture

`TlsSocketState` is now unified for server and client sockets via a
`TlsStreamWrapper` enum that wraps `server::TlsStream` / `client::TlsStream`
and delegates `AsyncRead + AsyncWrite`. Session metadata (`TlsSessionInfo`:
protocol, cipher, peer cert DER) and the fd dup (`socket_fd: Arc<OwnedFd>`)
are captured from the rustls `CommonState` before the stream is split.

## v0.5 follow-ups -- still deferred

- **PEM temp files in tests are not cleaned up.**
  `write_temp_pem` writes to `/tmp/dreamvm-ssl-test-*.pem` but never removes
  the files. Cosmetic for development; a CI job on shared infrastructure may
  accumulate stale files. v0.5 cleanup: use `tempfile` crate or explicit
  `std::fs::remove_file` in test teardown.

## v0.6 Network/TLS surface -- landed

### ssl:getstat/{1,2} -- real byte/packet counters

`TlsSocketState` now carries atomic `recv_oct / recv_cnt / recv_max` and
`send_oct / send_cnt / send_max` counters on an `Arc<SocketCounters>` shared
between the outer resource state and the `TlsSocketInner` (so both the BIF
path and the active-mode tokio reader task update the same cells). Counters
are incremented on every `tls_socket_send`, `tls_socket_recv`, and
active-mode reader read.

`getstat/1` and `getstat/2` now return real values. `recv_avg` and `send_avg`
are derived (total octets / count). `recv_dvi` is always 0 (mean absolute
deviation is not tracked; Bandit/ThousandIsland do not use this value for
decisions). `send_pend` is always 0 (DREAM writes synchronously via tokio --
no DREAM-level pending send buffer).

### ssl:controlling_process/2 -- mailbox flush

The full OTP-faithful mailbox flush (analogous to `tcp_sync_input/3` in
`lib/kernel/src/inet.erl:4623`) is implemented in
`bif_controlling_process_2_proc_inner`, which takes `&mut ProcessTable` and
drains `{ssl, Sock, _}` / `{ssl_closed, Sock}` / `{ssl_error, Sock, _}` /
`{ssl_passive, Sock}` messages from the old owner's mailbox, re-delivering
them to the new owner.

This function is registered in `ssl::PROCESS_BIF_REGISTRY` (a new concept
local to this crate, mirroring `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY`).
The interpreter must be extended to load `ssl::PROCESS_BIF_REGISTRY` the same
way it loads `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY`; until that cross-crate
wiring lands, `ssl:controlling_process/2` is dispatched through the regular
BIF table (ownership transfer + delivery registry re-target, no mailbox flush).
The OTP owner-check (`{error, not_owner}`) remains unimplemented (same gap as
`gen_tcp:controlling_process/2` in `dreamvm-bif-inet`).

### ssl:listen/2 -- SNI server-side dispatch via {sni_hosts, ...}

`ssl:listen/2` now accepts `{sni_hosts, [{HostName, HostOpts}]}` in its
options list. Each `HostName` is a binary or string DNS name; `HostOpts` must
include `{certfile, Path}` and `{keyfile, Path}`. The `bif_listen_2` path
builds a `rustls::server::ResolvesServerCertUsingSni` resolver from the per-
host cert/key pairs and uses `ServerConfig::builder().with_cert_resolver(...)`.

If both `sni_fun` and `sni_hosts` are present,
`{error, {options, incompatible, [sni_fun, sni_hosts]}}` is returned, matching
OTP's mutual-exclusion rule -- `option_incompatible([sni_fun, sni_hosts])` ->
`throw_error({options, incompatible, [sni_fun, sni_hosts]})`
(`ssl_config.erl:1072` + `ssl_config.erl:1742`, verified against OTP 29.0.1).
(A prior DREAM build returned the fabricated shape
`{options, {mutually_exclusive, sni_fun, sni_hosts}}`, which no OTP produces --
fixed.)

#### `{sni_fun, F}` -- dynamic per-ClientHello callback (LANDED)

The `{sni_fun, F}` option applies the Erlang closure `F(SNIHostname)` on the VM
per ClientHello and serves the cert it selects. DREAM drives the accept with a
rustls `LazyConfigAcceptor`: pause at the ClientHello, read the SNI, apply `F`
on the VM through the native-callback handle (off the scheduler thread), build
the per-SNI `ServerConfig`, and resume. See `tls::tls_listener_accept_sni` and
`docs/design/native-callback-into-beam.md`.

Both former substrate blockers are cleared: (A) the `NativeCallbackHandle` was
relocated from `dreamvm-sched` to `dreamvm-node-substrate` (reachable
same-layer) and is installed in a per-slot thread-local
(`set_current_native_callback_handle`, mirroring `async_bif::set_current_vm_state`);
(B) `HostOp::ApplyFunNative` applies the CLOSURE value. At `ssl:listen/2` the fun
is captured as ETF (`dream_to_etf`) into the listener `Resource`; each on-slot
`transport_accept` grabs a handle from the thread-local and moves it + the fun
into the accept trap. When no handle is installed (off-slot: a unit test, or a
daemon-less embed) `ssl:listen/2` keeps the honest `{error, {options, sni_fun}}`
rather than silently serving the default cert.

**Verified OTP 29.0.1 contract** (`ssl.erl:1855`, `ssl_gen_statem.erl:1352`,
`ssl_config.erl:1070-1079`):

- `F` has arity 1, called with the SNI `ServerName` as a `string()` charlist.
- `F(ServerName)` returns `[server_option() | common_option()]` (a full ssl
  options list OTP merges over the listener options and re-runs through
  `ssl_config:init/2` to rebuild the cert_db per ClientHello), or `undefined`
  (continue with the default cert/options), or `unrecognized` (fatal
  `unrecognized_name` alert). A crashing fun -> fatal `handshake_failure`
  (`sni_fun_crashed`).
- OTP implements `{sni_hosts, Hosts}` by *synthesising* an sni_fun:
  `fun(Host) -> proplists:get_value(Host, Hosts) end` (`ssl_config.erl:1076`).
  Both paths converge on one per-ClientHello callback. This is why the STATIC
  `sni_hosts` table works in DREAM (pre-resolved into a rustls
  `ResolvesServerCertUsingSni`) while a raw `sni_fun` closure does not.

`sni_hosts` and `sni_fun` are two paths to the same per-ClientHello callback:
DREAM pre-resolves a STATIC `sni_hosts` `{Host, Opts}` list into a rustls
`ResolvesServerCertUsingSni` up front (the enumerable cert set), while an opaque
`sni_fun` closure -- whose recognised-hostname domain cannot be enumerated -- is
applied at handshake time via the `LazyConfigAcceptor` route above.

**Outcome mapping** (`resolve_sni_config`, matching
`ssl_gen_statem:update_ssl_options_from_sni/2`):

- `undefined` -> the listener's default cert (the `listen/2` certfile/keyfile).
- an options list -> a per-SNI `ServerConfig` built from its `{certfile, _}` +
  `{keyfile, _}`. (The inline `certs` / `certs_keys` / DER forms are a follow-on;
  the common file-path form is covered.)
- `unrecognized` -> the handshake is ABORTED. **Fidelity note:** OTP sends a
  fatal `unrecognized_name` alert; DREAM drops the connection (an aborted
  handshake -> `{error, ...}` to the accept caller) rather than emitting that
  exact alert byte -- rustls' `LazyConfigAcceptor` offers no clean seam to send a
  chosen alert without a config. The server-side decision (reject this SNI) is
  faithful; the alert description the CLIENT sees is not. Documented in
  `docs/design/native-callback-into-beam.md`.
- a crashed fun (`{'EXIT', _}`) -> the handshake is aborted (OTP:
  `handshake_failure` / `sni_fun_crashed`).

A `sni_fun` REQUIRES a default `{certfile, _}` + `{keyfile, _}` on the listener:
it is both the `undefined` fallback and the config served when the ClientHello
carries no SNI (OTP calls `sni_fun` only when the client sends an SNI). All four
accept variants (`transport_accept/1,2`, `accept/1,2`) honour the callback via
the shared accept-trap body.

### ALPN -- server `{alpn_preferred_protocols, _}` + client `{alpn_advertised_protocols, _}`

ALPN (Application-Layer Protocol Negotiation, RFC 7301) is wired on both
sides, with the OTP-correct, side-specific option names:

- **Server (`ssl:listen/2`): `{alpn_preferred_protocols, [binary()]}`.** The
  server advertises this ordered list and selects the first protocol that
  matches one offered by the client (rustls's `ServerConfig.alpn_protocols`
  matches OTP's "first in the list that matches" rule). This is the HTTP/2
  `h2` negotiation path a real Phoenix/Bandit HTTPS server drives. Threaded
  through `bif_listen_2` -> `parse_listen_alpn` -> `load_server_config` /
  `load_server_config_sni`. The negotiated protocol is read back via
  `ssl:negotiated_protocol/1`. Absent option => no ALPN advertised =>
  `{error, protocol_not_negotiated}`. OTP: server option
  `lib/ssl/src/ssl.erl:1805`, `ssl_config.erl:1192`.

- **Client (`ssl:connect/3,4`): `{alpn_advertised_protocols, [binary()]}`.**
  The client offers this list; the server picks one. OTP enforces
  `alpn_advertised_protocols` is client-only (`assert_client_only/2`,
  `ssl_config.erl:1200`) and `alpn_preferred_protocols` is server-only.
  OTP: client option `lib/ssl/src/ssl.erl:1409`.

**Bug fixed (BEAM divergence):** previously the *client* path matched the
*server* option name (`alpn_preferred_protocols`), so a real OTP client
passing `{alpn_advertised_protocols, ...}` had its ALPN list silently
dropped (no negotiation -- HTTP/2 over `ssl:connect` broke). And the
*server* (`ssl:listen/2`) parsed no ALPN option at all, so a Phoenix
HTTPS server could never negotiate `h2`. Both are now wired with the
correct side-specific names. Covered by
`listen_alpn_preferred_protocols_negotiates_h2_server_side` (DREAM server,
real rustls client offering `h2`, asserts `negotiated_protocol/1` =>
`{ok, <<"h2">>}`; failing-first proven by neutralising the server parse),
`listen_without_alpn_does_not_negotiate_server_side` (no option => no
negotiation), and the client side by `tls_handshake_oracle` H-0009 (DREAM
client with `alpn_advertised_protocols` against a rustls `h2` server).

### Server-side mutual TLS -- client certificate verification

`ssl:listen/2` now honours `{verify, verify_peer}` for full server-side
client-certificate verification. When `verify_peer` is set with CA roots
(`{cacertfile, Path}` and/or `{cacerts, [Der | {der, Der}]}`), the server
*requests* a client certificate during the handshake and *verifies* it
against the configured roots via a `rustls::server::WebPkiClientVerifier`.
`{verify, verify_none}` (default for a server) keeps the historical
`with_no_client_auth()` stance -- no client cert requested.

`{fail_if_no_peer_cert, Bool}` maps to the verifier's client-auth mode:

- `true` (the OTP default when `Role == server andalso Verify ==
  verify_peer`, changed in OTP 26.0) -> mandatory client auth
  (`WebPkiClientVerifier::builder(roots).build()`): a client that sends
  no cert is rejected with a TLS alert.
- `false` -> optional client auth
  (`.allow_unauthenticated().build()`): a missing cert is accepted, but
  a *present* cert must still chain to the roots.

The verified chain is surfaced to `ssl:peercert/1` via the existing
`TlsSessionInfo` peer-cert capture (the same plumbing the client-side
verify path uses).

OTP 29.0.1 option-to-behaviour matrix (verified against a live
`ssl:listen`/`ssl:connect` probe and `lib/ssl/src/ssl_config.erl`
`opt_verification/3`):

| Server options | Client | Outcome |
|---|---|---|
| `verify_peer` + roots | trusted cert | `{ok, Socket}` |
| `verify_peer` + roots | untrusted cert | `{error, _}` (`unknown_ca` alert) |
| `verify_peer` + roots + `fail=true` | no cert | `{error, _}` (`handshake_failure`) |
| `verify_peer` + roots + `fail=false` | no cert | `{ok, Socket}` |
| `verify_none` + `fail=true` | -- | `{error, {options, incompatible, [{verify,verify_none},{fail_if_no_peer_cert,true}]}}` |
| `verify_peer` + no roots | -- | `{error, {options, incompatible, [{verify,verify_peer},{cacerts,undefined}]}}` |

The two option-incompatibility shapes are returned from `ssl:listen/2`
before binding (OTP: `ssl_config.erl:711` for the verify_none +
fail_if_no_peer_cert=true case; `opt_cacerts/3` for the verify_peer +
no-roots case). An untrusted or missing-when-required client cert fails
the handshake honestly: the rustls verifier sends a TLS alert, surfaced
through `ssl:transport_accept/1` / `ssl:handshake/1,2` as `{error, _}` --
never a silent accept.

Code: `parse_server_verify_opts` + `resolve_client_verifier` in
`crates/dreamvm-bif-ssl/src/tls.rs` build the verifier;
`load_server_config` / `load_server_config_sni` select the client-auth
arm; `bif_listen_2` threads it through. Six real-handshake tests
(`listen_verify_peer_*`, `listen_verify_none_with_fail_true_is_incompatible`,
`listen_verify_peer_without_cacerts_is_incompatible`) drive a live rustls
client (trusted / untrusted / no-cert) against a DREAM `ssl:listen` server
and assert the OTP-probed outcomes.

OTP: `lib/ssl/src/ssl.erl:listen/2`, `lib/ssl/src/ssl_config.erl`
`opt_verification/3`, `lib/ssl/src/ssl.erl:2088-2094`
(`fail_if_no_peer_cert` semantics).

**Landed:**

- **Custom `{verify_fun, {Fun, State}}` -- runs the fun on the VM per cert
  (client + server).** OTP lets callers override the default chain-verification
  predicate with an Erlang fun called per cert (it can both accept an
  otherwise-untrusted cert and reject a WebPki-valid one). DREAM wraps the
  resolved verifier in `VerifyFunServerVerifier` (client, server-cert) /
  `VerifyFunClientVerifier` (server, mTLS client-cert) and applies
  the fun on the VM per presented certificate via the native-callback handle
  (`crate::verify_fun`) at the fun's own arity (3-arity
  `F(OtpCert, Event, UserState)` or 4-arity `F(OtpCert, DerCert, Event, UserState)`),
  threading `UserState` and honouring `{valid,_}`/`{valid_peer,_}`/`{unknown,_}`/`{fail,_}`.
  See the client-side "`{verify_fun, ...}` -- runs the fun on the VM per cert" note
  above for the full contract, the blocking-seam gate, the seam-unavailable degradation
  (both `ssl:connect` and `ssl:listen` keep the honest `{error, {options,
  verify_fun}}` when no daemon handle / current-thread drive), and the RESIDUALS
  (rustls-bounded: no `{extension,_}` events; peer-attributed `{bad_cert,_}`;
  rustls alert atom -- plus a bounded extension-decode surface: the load-bearing
  set `keyUsage`/`basicConstraints`/`extKeyUsage`/`subjectAltName`/
  `subjectKeyIdentifier`/`authorityKeyIdentifier`/`authorityInfoAccess`/
  `certificatePolicies` is deep-decoded in the `pkix_decode_cert(_, otp)`
  `OtpCert`; `cRLDistributionPoints` stays raw by design and the rarer standard
  extensions remain raw open types). Server-side wiring additionally
  requires an underlying client-cert verifier (`verify_peer` + roots); a
  `verify_none` server keeps the honest option error. Proven end-to-end on a real
  `Scheduler` in `dreamvm-sched/tests/verify_fun_dynamic.rs`.
  `{customize_hostname_check, [{match_fun, _}]}` is still not honoured (rustls
  uses its built-in RFC 6125 hostname matching); bounded gap.

**Deferred (routed to backlog):**

- **Server-side mTLS differential oracle entry.** The handshake oracle
  (`tests/tls_handshake_oracle.rs`) currently drives only the *client*
  side (`ssl:connect` against a rustls server). Adding a server-driving
  harness (DREAM `ssl:listen` vs a rustls client) is a larger oracle
  refactor; the server-side outcomes are pinned by the six
  real-handshake `src/tls.rs` tests (differential-by-construction from
  the live OTP 29.0.1 probe). Backlog Network/TLS cluster.

## v0.6 Network/TLS surface -- still deferred

- **`ssl:controlling_process/2` process-context dispatch wiring.** The mailbox
  flush implementation is in `ssl::PROCESS_BIF_REGISTRY`; the interpreter needs
  to register it. Cross-crate change; deferred.

- **`ssl:controlling_process/2` OTP owner-check (`{error, not_owner}`).** Same
  gap as `gen_tcp:controlling_process/2`. Needs caller pid threading.

- **`{sni_fun, F}` per-connection SNI dispatch (Option B).** The BIF now
  rejects `{sni_fun, F}` with `{error, {options, sni_fun}}` (honest error).
  Full per-connection dispatch would require an async bridge from the rustls
  handshake task back to the BEAM scheduler (Option B). Deferred post-v0.6.
  Callers should use `{sni_hosts, [...]}` with a static cert map.

- ~~**`ssl:connection_information` `sni_hostname` field.**~~ LANDED. rustls
  server-side DOES expose the SNI post-handshake via
  `ServerConnection::server_name()`; the accept path captures it into
  `TlsSessionInfo`. The mutual-TLS/SNI sweep additionally fixed the value type
  (charlist, not binary) and the per-role key split (`sni_hostname` server-side,
  `server_name_indication` client-side). See the
  *ssl:connection_information/1,2* section above.

- **OCSP stapling.** `{ocsp_stapling, true}` in `ssl:listen/2` opts. Not
  required for Phoenix. Deferred.

## v0.6 Network/TLS surface -- landed (client mTLS + session resumption)

### Client-side mutual TLS -- presenting a client certificate

`ssl:connect/3,4` honours the OTP client-cert options so a DREAM client can
authenticate to a `verify_peer` / `fail_if_no_peer_cert` server (full mTLS,
both directions):

- File form: `{certfile, Path}` + `{keyfile, Path}` (+ optional
  `{password, Pwd}` -- encrypted-PEM keys are not supported by the ring
  backend and a non-empty password is rejected with `{error, einval}`).
- DER form: `{cert, Der | [Der]}` + `{key, {Algorithm, Der}}`, where
  `Algorithm` is the OTP key-record tag (`RSAPrivateKey` -> PKCS#1,
  `ECPrivateKey` -> SEC1, `PrivateKeyInfo` / `DSAPrivateKey` -> PKCS#8).

When a client cert is configured, `build_client_config` switches from
`with_no_client_auth()` to `with_client_auth_cert(chain, key)`; otherwise no
cert is presented. The file form takes precedence over the DER form when both
are supplied (OTP `ssl_handshake` merge order). The two forms map to OTP's
`common_option_legacy()` (`lib/ssl/src/ssl.erl:1091-1095`).

The verified client cert is surfaced to the **server's** `ssl:peercert/1` and
to `connection_information` `{peer_cert, Der}` (the server-side accept path
captures `peer_certificates()` into `TlsSessionInfo`). Covered by
`connect_with_certfile_keyfile_passes_mtls`, `connect_with_cert_key_der_passes_mtls`,
`connect_with_mismatched_client_cert_is_rejected`, and the load-bearing
`server_peercert_returns_the_presented_client_cert` (a DREAM `verify_peer`
server's `ssl:peercert/1` returns byte-for-byte the client's presented cert).

OTP: `ssl:connect/3,4` client cert options `lib/ssl/src/ssl.erl:1091-1095`;
`ssl:peercert/1` `lib/ssl/src/ssl.erl:peercert/1`.

### TLS session resumption -- `{session_tickets, auto}` + `{reuse_sessions, true}`

The OTP-observable *automatic* resumption modes are wired:

- **Client `{session_tickets, auto}` (TLS 1.3)** and **`{reuse_sessions, true}`
  (TLS 1.2)** install resumption over the **current VM's shared
  `ClientSessionStore`** (a 256-entry in-memory cache -- rustls's recommended
  default), so a later `ssl:connect` in that VM to the same server
  reuses an earlier connection's ticket / session id and performs an
  abbreviated handshake. This mirrors OTP's per-VM `ssl_session_cache`. The
  store is keyed internally by server name, so different hosts do not
  cross-contaminate. `{session_tickets, disabled}` (OTP client default) and
  `{reuse_sessions, false}` leave resumption off.

  A subtlety: rustls binds a stored session to the *identity* of the
  `ServerCertVerifier` and `ResolvesClientCert` `Arc`s it was created with
  (`persist::compatible_config` uses `Weak::ptr_eq`). Because DREAM rebuilds
  `ClientConfig` per `ssl:connect`, the resumption path reuses **shared `Arc`s**:
  an immutable process-global `VerifyNone` + no-auth resolver for `verify_none`, and a
  per-root-set-cached `WebPkiServerVerifier` (`VERIFY_PEER_VERIFIERS`, keyed by
  the sorted trust-anchor DER bytes) for `verify_peer`. Without this, every
  connect would build a fresh verifier and resumption would never engage.

- **Server `{session_tickets, stateless|stateful}` / `{reuse_sessions, true}`
  (`ssl:listen/2`)** install a ring `Ticketer` on the `ServerConfig` so the
  server issues TLS 1.3 NewSessionTickets (rustls's default ticketer is a
  no-op). TLS 1.2 stateful resumption already works via rustls's default
  256-entry server `session_storage` because a listener reuses its
  `ServerConfig` across `transport_accept` calls. Absent / `disabled` (OTP
  server default) issues no tickets.

- **Observability:** `ssl:connection_information/1,2` now returns
  `{session_resumption, boolean()}` (sourced from rustls's
  `CommonState::handshake_kind() == Resumed`), the OTP-observable resumption
  signal. OTP: `connection_info()` type `lib/ssl/src/ssl.erl:2124-2130`.

Covered by `tls13_client_session_tickets_auto_resumes_second_connection`
(verify_none, end-to-end: connect twice, second is `{session_resumption, true}`),
`tls13_verify_peer_session_resumes_with_shared_root_verifier` (the keyed
`verify_peer` shared-verifier path), `connection_information_reports_session_resumption_false_on_fresh_conn`,
and the option-parse matrix tests.

**`{session_tickets, manual}` (client) -- the no-auto-resume policy is wired:**

`manual` mode is now distinct from `auto`. It installs the shared store wrapped
by `ManualTicketStore`, which *receives* TLS 1.3 tickets (`insert_tls13_ticket`
delegates to the inner cache) but **never auto-takes** them
(`take_tls13_ticket` returns `None`). So a second `manual` connect *without*
`{use_ticket, _}` does NOT silently resume -- matching OTP.

This closes a real BEAM divergence: before `ManualTicketStore`, `manual` shared
the same auto-taking store as `auto`, so a second `manual` connect resumed
silently. Proven against OTP 29.0.1 loopback (`manual` second connect reports
`{session_resumption, false}`; `auto` reports `true`). Covered by
`tls13_client_session_tickets_manual_does_not_auto_resume` (failing-first
regression guard) and `parse_connect_opts_session_tickets_manual`.

**Scoped out (honest) -- the precise rustls 0.23 limitation:**

- **The `{ssl, session_ticket, Ticket}` receive message + functional
  `{use_ticket, [Ticket]}` resume.** OTP's `Ticket` is a map
  (`#{sni, cipher_suite, psk, ticket, timestamp}`, verified empirically against
  OTP 29.0.1) carrying the **derived PSK** (resumption secret) and the **opaque
  ticket bytes**; `{use_ticket, _}` consumes those to reconstruct a PSK offer.
  rustls 0.23's `Tls13ClientSessionValue` exposes **neither** the opaque ticket
  (`ticket()` is `pub(crate)`) nor the PSK (`secret()` is `pub(crate)`) nor a
  constructor (`new()` is `pub(crate)`), and offers no serialization API. The
  resumption secret is therefore **structurally unreachable** through rustls's
  public surface: a ticket cannot be exported to the user process, nor
  reconstructed from user-supplied bytes to drive `{use_ticket, _}`. Emitting an
  `sni`-only ticket map the user cannot resume with would be a misleading
  half-implementation (OTP itself does NOT resume from an `sni`-only ticket --
  verified), so the receive message is deliberately not emitted. There is also
  no in-crate path to push a one-shot control message into the controlling
  process's mailbox: `BifReturn` has no side-message variant, and the only
  cross-task->mailbox channel (`socket_delivery::SocketMessage`) lives in
  `dreamvm-resources` and only carries socket *data* (`{ssl, S, Data}`), not the
  `{ssl, session_ticket, _}` control shape.
- **Explicit `{reuse_session, Ref}` reference form (TLS 1.2 by reference)** --
  same rustls-opacity boundary; the automatic store-backed path is implemented
  instead.
- **`early_data` (0-RTT)** -- scoped out. rustls *does* support client 0-RTT
  (`ClientConfig::enable_early_data` + `tokio-rustls`'s `TlsConnector::early_data`)
  and server acceptance (`ServerConfig::max_early_data_size`), but (a) client
  0-RTT requires a captured/offered ticket, which is gated on the unreachable
  PSK above, and (b) DREAM's `ssl:connect` collapses the handshake into a single
  trap returning a finished stream, with no place to write 0-RTT data
  mid-handshake or surface OTP's `{ssl, SslSocket, {early_data, accepted|rejected}}`
  event. Wiring only the server `max_early_data_size` flag (without a working,
  testable client 0-RTT path and without the accept/reject event) would be a
  dead config toggle -- avoided per "do not half-implement 0-RTT."

OTP: `client_option_tls13()` `{session_tickets, disabled | manual | auto}`
(`lib/ssl/src/ssl.erl:1631`); `client_option_pre_tls13()`
`{reuse_sessions, boolean() | save}` (`lib/ssl/src/ssl.erl:1698`);
`server_option_tls13()` `{session_tickets, disabled | stateful | stateless}`
(`lib/ssl/src/ssl.erl:2063`).

## v0.6 Network/TLS surface -- landed (session / handshake-continue / capability sweep)

The session/handshake-continue/cipher-introspection sweep against OTP 29.0.1
added the remaining `ssl` API the basic + mTLS + SNI sweeps had not covered.
Two groups: pure/capturable BIFs implemented faithfully, and post-handshake
control BIFs bounded by an architecture limit with OTP's honest error.

### ssl:format_error/1 -- printable error string

`ssl:format_error(Error) -> string()` renders an error reason as a printable
charlist, byte-faithful to OTP's `do_format_error/1`
(`lib/ssl/src/ssl.erl:3717`):

- `{error, Reason}` is unwrapped to `Reason` (OTP's two `format_error/1`
  clauses).
- A charlist reason (`is_list`) is returned verbatim (already a message).
- `closed` -> `"TLS connection is closed"`.
- `{tls_alert, {_, Description}}` -> the alert `Description` chardata.
- A POSIX errno atom -> the `inet:format_error/1` string (`einval` ->
  `"invalid argument"`, `enotconn` -> `"socket is not connected"`, ...), via a
  focused errno table mirroring `erl_posix_msg`.
- Anything else (including `timeout`, a non-errno atom) ->
  `"Unexpected error: <reason>"` (OTP's `unexpected_format/1` catch-all).

The result is a charlist (`string()`), not a binary. Verified against an OTP
29.0.1 probe. Covered by `format_error_matches_otp_shapes`,
`format_error_returns_charlist_not_binary`.

### ssl:signature_algs/2 -- capability introspection (honest rustls subset)

`ssl:signature_algs(Description, Version) -> [sign_scheme()]`, the same
honest-subset doctrine as `eccs`/`groups`: SHAPE matches OTP, CONTENTS are the
rustls ring provider's negotiable `SignatureScheme` set, never OTP's larger
advertised list (no ML-DSA / SLH-DSA / brainpool / DSA / SHA-1 -- rustls cannot
use them, so advertising them would be a silent BEAM divergence).

- `'tlsv1.3'` -> the `sign_scheme()` atom list (`eddsa_ed25519`,
  `ecdsa_secp{256r1,384r1}_*`, `rsa_pss_pss_*`, `rsa_pss_rsae_*`,
  `rsa_pkcs1_*`), in OTP `default` preference order.
- `'tlsv1.2'` / `'dtlsv1.2'` -> the pre-1.3 mixed list of `{Hash, Sign}`
  tuples + `rsa_pss_*` atoms.
- `default` / `all` / `exclusive` return the same subset (OTP's `all` adds
  legacy schemes rustls cannot use; the distinction is meaningless for DREAM's
  subset, which contains no legacy or cross-version-ambiguous scheme).
- An unsupported version atom raises OTP's exact
  `error:{signature_algs_not_supported_in_protocol_version, Version}`; a
  non-atom version or unknown description raises `function_clause`.

The honest subset is derived from rustls 0.23.40's
`crypto::ring::SUPPORTED_SIG_ALGS.mapping`. Covered by
`signature_algs_tls13_is_atom_list_rustls_subset`,
`signature_algs_tls12_has_pre13_tuple_shape`,
`signature_algs_bad_version_and_description`. OTP:
`lib/ssl/src/ssl.erl:signature_algs/2` (3126-3151).

### ssl:tls_version/1 -- internal version-record helper

`ssl:tls_version(Version)` (OTP's `-doc false` internal API) takes a TLS
protocol-version *record* `{Major, Minor}` and returns it; a DTLS record is
converted to the corresponding TLS record. It is NOT the atom->record
converter -- `tls_version('tlsv1.3')` raises `function_clause` in OTP (the guard
`?TLS_1_X(Version)` matches only the tuple form). DREAM accepts `{3, 1..4}`
(returned as-is) and the DTLS records `{254, 253}` -> `{3, 3}` /
`{254, 255}` -> `{3, 2}` (per `dtls_v1:corresponding_tls_version/1`); any other
argument raises `function_clause`. Verified against OTP 29.0.1. Covered by
`tls_version_passes_through_tls_records`. OTP: `lib/ssl/src/ssl.erl:3782`.

### ssl:clear_pem_cache/0 -- PEM cache flush (honest no-op)

`ssl:clear_pem_cache() -> ok`. OTP keeps a `ssl_pem_cache` ETS table of parsed
PEM files; `clear_pem_cache/0` flushes it. DREAM has no PEM cache -- every
`ssl:listen/2` / `ssl:connect/3,4` reparses the cert/key file via
`rustls-pemfile` on each call -- so there is nothing to flush. `ok` is the
honest, behaviourally-equivalent answer (after the call, the next cert load
reparses from disk, exactly as OTP guarantees post-flush). Covered by
`clear_pem_cache_returns_ok`. OTP: `lib/ssl/src/ssl.erl:3705`.

### Post-handshake control ops -- bounded by the split-stream architecture

`ssl:renegotiate/1`, `ssl:update_keys/2`, `ssl:export_key_materials/4`,
`ssl:prf/5`, `ssl:handshake_continue/2,3`, and `ssl:handshake_cancel/1` all
require the live rustls `Connection` *after* the handshake completes. DREAM
splits the `tokio_rustls::TlsStream` into read/write halves via
`tokio::io::split` once the handshake finishes (so a parked `recv` does not
block a concurrent `send` -- the A6 duplex split). `tokio::io::split` consumes
the stream and hides the inner rustls `Connection`, so it is **structurally
unreachable** for these post-handshake control operations (rustls
`export_keying_material` needs `&Connection`, `refresh_traffic_keys` needs
`&mut Connection`). The session metadata DREAM *does* surface
(`connection_information`, `negotiated_protocol`, `peercert`) was captured into
`TlsSessionInfo` at handshake-complete time, before the split; these
caller-parameterised control ops cannot be precomputed there.

Each BIF returns OTP's **exact honest error for the case OTP itself declines**,
never a silent success, and validates its arguments so a caller's error-shape
assertions hold. Verified against an OTP 29.0.1 live TLS-1.3 loopback:

| BIF | connected (TLS 1.3) | listener | bad term |
|---|---|---|---|
| `renegotiate/1` | `{error, notsup}` (= OTP TLS-1.3; rustls cannot renegotiate; OTP TLS-1.2 returns `ok`) | `{error, enotconn}` | `function_clause` |
| `update_keys/2` | valid `write`/`read_write` -> `{error, not_supported}` (live conn gone); bad Type -> `{error, {illegal_parameter, Type}}` (= OTP) | `{error, not_supported}` | `{error, not_supported}` (OTP catch-all) |
| `export_key_materials/4` | `{error, notsup}` (live conn gone; OTP returns `{ok, [Material]}` or `{error, exporter_master_secret_already_consumed}`) | `{error, enotconn}` | `function_clause` |
| `prf/5` | `{error, notsup}` (live conn gone; OTP returns `{ok, Bytes}` for canonical `master_secret + [client_random, server_random]` form on both TLS 1.2 and 1.3) | `{error, enotconn}` | `function_clause` |
| `handshake_continue/2,3` | `{error, notsup}` | `{error, notsup}` | `function_clause` |
| `handshake_cancel/1` | `{error, notsup}` | `{error, notsup}` | `function_clause` |

`renegotiate/1` on a TLS-1.3 connected DREAM socket matches OTP's TLS-1.3
behaviour exactly (`{error, notsup}`: TLS 1.3 removed renegotiation per
RFC 8446). On a TLS-1.2 socket OTP returns `ok` (the renegotiate completes);
DREAM returns `{error, notsup}` for TLS-1.2 as well because rustls cannot
renegotiate at any version. This is an architectural limit, not a fixable gap.
For `update_keys/2`, `export_key_materials/4`, and `prf/5` the
would-be-`ok` paths degrade to the honest `{error, notsup}` / `not_supported`
once the live `Connection` is consumed -- DREAM cannot replicate OTP's successful
result. The `Type`-validation and listener branches match OTP exactly.

**Correction:** an earlier version of this table stated that `prf/5` on TLS 1.3
raises `error:badarg` matching OTP. This was incorrect. OTP 29.0.1 routes the
canonical `(Socket, master_secret, Label, [client_random, server_random], N)`
form through `export_key_materials/4` internally and returns `{ok, Bytes}` on
both TLS 1.2 and 1.3. `error:badarg` is raised by OTP only for non-canonical
secret/seed forms that hit the legacy `prf/4` catch-all clause. DREAM returns
`{error, notsup}` for any connected socket -- the honest architectural limit
rather than a false argument-error signal.

`handshake_continue/2,3` + `handshake_cancel/1`: DREAM runs **no
paused-handshake state machine** -- `ssl:handshake/1,2,3` always completes the
handshake inside `transport_accept` and returns the 2-tuple `{ok, Socket}` (the
`{handshake, hello}` -> `{ok, Socket, Ext}` staged form is unsupported; rustls'
tokio_rustls driver exposes no "pause after ClientHello, resume later" seam), so
a caller never obtains a paused `HsSocket`. `handshake_continue` honours OTP's
`is_list(Options)` / `?IS_TIMEOUT(Timeout)` guards (`function_clause` on
violation) before returning `{error, notsup}`.

Covered by `renegotiate_notsup_connected_enotconn_listener`,
`update_keys_type_validation_and_honest_notsupported`,
`export_key_materials_honest_notsup`, `prf_notsup_connected_enotconn_listener`,
`handshake_continue_and_cancel_are_honest_notsup` (each drives a real TLS-1.3
loopback handshake to build the connected-socket resource).

**Lifts when:** a future DREAM refactor keeps the rustls `Connection`
reachable post-handshake (e.g. a custom split that retains a handle to the
`tokio_rustls` stream's `get_ref().1`), at which point `update_keys/2` and
`export_key_materials/4` can return the real result. The PQ / TLS-1.3
session-ticket gaps documented elsewhere are separate rustls-opacity limits.

## VM-owned wire accounting

Each TLS listener or client connection captures the current VM's
`IoAccounting` before the handshake future starts. `CountingStream` retains the
explicit handle below rustls and counts encrypted wire bytes, including TLS
framing, on whichever runtime thread polls the connection. Accepted sockets
inherit their listener's handle.

## OTP citations

- `ssl:listen/2`:                       `lib/ssl/src/ssl.erl:listen/2`
- `ssl:transport_accept/1`:             `lib/ssl/src/ssl.erl:transport_accept/1`
- `ssl:handshake/1,2,3`:                `lib/ssl/src/ssl.erl:handshake/1,2,3`
- `ssl` / `gen_tcp` payload `{mode, _}`: `lib/kernel/src/inet.erl:mod_options/2`
- `ssl:accept/1,2`:                     `lib/ssl/src/ssl.erl:accept/1,2`
- `ssl:connect/3,4`:                    `lib/ssl/src/ssl.erl:connect/3,4`
- `ssl:send/2`:                         `lib/ssl/src/ssl.erl:send/2`
- `ssl:recv/2,3`:                       `lib/ssl/src/ssl.erl:recv/2,3`
- `ssl:close/1`:                        `lib/ssl/src/ssl.erl:close/1`
- `ssl:shutdown/2`:                     `lib/ssl/src/ssl.erl:shutdown/2` -> `ssl_gen_statem:shutdown/2`
- `ssl:peercert/1`:                     `lib/ssl/src/ssl.erl:peercert/1`
- `ssl:controlling_process/2`:          `lib/ssl/src/ssl.erl:controlling_process/2`
- `ssl:setopts/2`:                      `lib/ssl/src/ssl.erl:setopts/2`
- `ssl:getopts/2`:                      `lib/ssl/src/ssl.erl:getopts/2`
- `ssl:connection_information/1,2`:     `lib/ssl/src/ssl.erl:connection_information/1,2`
- `ssl:cipher_suites/2,3`:             `lib/ssl/src/ssl.erl:cipher_suites/2,3`
- `ssl:negotiated_protocol/1`:          `lib/ssl/src/ssl.erl:negotiated_protocol/1`
- ALPN server opt (`alpn_preferred_protocols`):  `lib/ssl/src/ssl.erl:1805`
- ALPN client opt (`alpn_advertised_protocols`): `lib/ssl/src/ssl.erl:1409`
- ALPN client-only assertion:           `lib/ssl/src/ssl_config.erl:1200`
- `ssl:filter_cipher_suites/2`:         `lib/ssl/src/ssl.erl:filter_cipher_suites/2`
- `ssl:listen/2` `verify_peer` opts:    `lib/ssl/src/ssl_config.erl:opt_verification/3`
- `fail_if_no_peer_cert` semantics:     `lib/ssl/src/ssl.erl:2088` + `ssl_config.erl:708-712`
- `inet:setopts/2` kernel options:      `erts/preloaded/src/prim_inet.erl:setopts/2`
- `ssl:format_error/1`:                 `lib/ssl/src/ssl.erl:3717` (`do_format_error/1`)
- `ssl:signature_algs/2`:               `lib/ssl/src/ssl.erl:3126-3151`
- `ssl:tls_version/1`:                  `lib/ssl/src/ssl.erl:3782`
- `ssl:clear_pem_cache/0`:              `lib/ssl/src/ssl.erl:3705`
- `ssl:renegotiate/1`:                  `lib/ssl/src/ssl.erl:3523-3542`
- `ssl:update_keys/2`:                  `lib/ssl/src/ssl.erl:3566-3577`
- `ssl:export_key_materials/4,5`:       `lib/ssl/src/ssl.erl:3593-3629`
- `ssl:prf/5`:                          `lib/ssl/src/ssl.erl:3665-3686`
- `ssl:handshake_continue/2,3`:         `lib/ssl/src/ssl.erl:2561-2578`
- `ssl:handshake_cancel/1`:             `lib/ssl/src/ssl.erl:2586`
