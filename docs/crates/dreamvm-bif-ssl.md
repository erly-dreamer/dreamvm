# dreamvm-bif-ssl

Status: ready
Milestone: v0.4 (C2); post-v0.4 audit (iodata send, option-error shapes,
  function_clause guard, buffered recv, oracle reason-checks)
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

- `ssl:listen/2` -- bind a TLS listening socket (cert + key from file).
- `ssl:transport_accept/1` -- accept TCP connection and drive TLS handshake.
- `ssl:handshake/1` -- no-op passthrough; handshake done inside transport_accept.
- `ssl:handshake/2` -- as above with timeout (validated, ignored at v0.4).
- `ssl:accept/1` -- OTP compatibility alias for transport_accept/1.
- `ssl:accept/2` -- accept with timeout.
- `ssl:send/2` -- write bytes over a TLS connection.
- `ssl:recv/2` -- read bytes from a TLS connection.
- `ssl:recv/3` -- read bytes with timeout.
- `ssl:close/1` -- TLS close_notify + drop.
- `ssl:peercert/1` -- DER-encoded peer certificate.
- `ssl:controlling_process/2` -- ownership transfer (no-op at v0.4).
- `ssl:setopts/2` -- accept-and-ignore socket options.
- `ssl:getopts/2` -- placeholder option values.

## Cert / key loading

`ssl:listen/2`'s `Opts` list must include `{certfile, Path}` and
`{keyfile, Path}`. `rustls-pemfile` parses the PEM file into
`CertificateDer` and `PrivateKeyDer`. `rustls::ServerConfig` is
built from these with the ring crypto backend and `with_no_client_auth`
(mutual TLS deferred to v0.5).

## Deferred from v0.4 scope

- **`ssl:connect/3,4`** (client-side TLS). Phoenix HTTPS at v0.4
  only requires server-side TLS; client-side connect deferred to v0.5
  when Phoenix reverse-proxy upstream connections need it.
- **Mutual TLS (client certificate verification)**. `with_no_client_auth`
  is the server stance. Server-side mTLS not required for Phoenix's
  standard deployment; deferred to v0.5.
- **Full `ssl:setopts/2` enforcement**. Actual kernel socket options
  (`SO_NODELAY`, etc.) deferred to v0.5, same reasoning as
  `dreamvm-bif-inet`.
- **`ssl:controlling_process/2` ownership transfer**. Requires v0.5
  process model integration for `{ssl, Socket, Data}` message
  delivery.
- **TLS session resumption**. Correctness-irrelevant at v0.4
  single-tenant; deferred to v0.5 as a performance concern.
- **Trap-resume for blocking BIFs**. `accept`, `recv`, and `send` use
  `Handle::block_on` synchronously at v0.4. This blocks the scheduler
  thread for the duration of the I/O operation. Acceptable for v0.4
  single-process Phoenix acceptance loop testing; must be replaced by
  the trap-resume machinery before multi-process workloads land at v0.5.

## Out of scope

### Out of domain

- DER certificate parsing. Lives in `dreamvm-bif-asn1` (B3).
- TCP socket operations. Lives in `dreamvm-bif-inet` (A6).
- Public key cryptography. Lives in `dreamvm-bif-crypto` (A2).
- DTLS. Not required for HTTP/HTTPS transport.

## Test strategy

Integration tests exercise the full server-side TLS path:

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

What the oracle deliberately does NOT cover, and why:

- **The TLS handshake itself** (`transport_accept/1`, `handshake/1,2`,
  `accept/1,2` success paths). The handshake is non-deterministic against
  OTP (live network + crypto state); it is exercised by the round-trip
  integration test in `src/tls.rs` with a real client instead.
- **`setopts/2` / `getopts/2` error shapes that require a live socket**
  (`{options, {not_a_proplist, _}}`, `{options, {socket_options, ...}}`).
  These need a constructed `Repr::Resource` socket handle that is not
  reachable from an integration test, so they are covered by the lib-level
  unit tests in `src/tls.rs`, which build a real listener resource.
- **`send/2` iolist acceptance.** Successful sends need a connected socket;
  the nested-iolist flattening is covered by the round-trip test and by the
  `extract_binary_or_list_*` unit tests.

## Runtime stance

I/O-bearing. TLS is inherently async. Per ADR 0002, the BIF surface is
sans-io but the backing handshake uses async I/O via the inet layer.
Blocking stance at v0.4 (`Handle::block_on`); trap-resume at v0.5.

## Dependencies

- `dreamvm-term` (workspace). `Term`, `Repr`.
- `dreamvm-error` (workspace). `Exception`.
- `dreamvm-bif-traits` (workspace). `#[bif]` macro surface.
- `dreamvm-resources` (workspace). `Resource<T>`, `ResourceRef`.
- `erly-symbols` (workspace). `Atom`.
- `tokio` (workspace). Async runtime and net primitives.
- `rustls` (workspace). TLS 1.2 + 1.3 with ring backend.
- `tokio-rustls` (workspace). Async TLS I/O via tokio.
- `rustls-pemfile` (workspace). PEM cert + key parsing.
- `rcgen` (dev-dep). Self-signed cert generation for tests.

## Definition of done (v0.4 C2) -- all complete

- `:ssl` BIF list implemented (14 BIFs across 11 functions).
- Integration tests exercising TLS listen/accept/send/recv/close.
- Certificate loading via `{certfile, Path}` + `{keyfile, Path}` opts.
- `ssl:peercert/1` implemented (returns `{error, no_peercert}` when
  no client cert presented; returns `{ok, DER}` when mTLS is used).
- Scope doc at `Status: ready`.
- All five preflight gates green.

## v0.5 follow-ups

These are known limitations at v0.4 single-tenant scope that must be
addressed before multi-process workloads or multi-tenant deployment at v0.5.

- **Mutex over `TlsSocketState` serialises send and recv on the same socket.**
  Same duplex caveat as `dreamvm-bif-inet` (`SocketInner`). v0.5 should split
  `TlsSocketState` into independent read and write halves so concurrent send
  and recv from separate processes can proceed without serialisation.

- **PEM temp files in tests are not cleaned up.**
  `write_temp_pem` writes to `/tmp/dreamvm-ssl-test-*.pem` but never removes
  the files. Cosmetic for development; a CI job on shared infrastructure may
  accumulate stale files. v0.5 cleanup: use `tempfile` crate or explicit
  `std::fs::remove_file` in test teardown.

- **`ssl:controlling_process/2` is a no-op at v0.4.**
  The BIF accepts any `(Resource, Pid)` and returns `ok` without actually
  transferring socket ownership. Phoenix uses `controlling_process/2` to hand a
  newly-accepted TLS socket to a fresh connection process; the message-delivery
  contract (`{ssl, Socket, Data}` delivered to the new owner) is silently
  broken at v0.4. This is a correctness gap that must be resolved before
  multi-process Phoenix workloads at v0.5. Requires the v0.5 process model /
  socket ownership integration.

## OTP citations

- `ssl:listen/2`:              `lib/ssl/src/ssl.erl:listen/2`
- `ssl:transport_accept/1`:    `lib/ssl/src/ssl.erl:transport_accept/1`
- `ssl:handshake/1,2`:         `lib/ssl/src/ssl.erl:handshake/1,2`
- `ssl:accept/1,2`:            `lib/ssl/src/ssl.erl:accept/1,2`
- `ssl:send/2`:                `lib/ssl/src/ssl.erl:send/2`
- `ssl:recv/2,3`:              `lib/ssl/src/ssl.erl:recv/2,3`
- `ssl:close/1`:               `lib/ssl/src/ssl.erl:close/1`
- `ssl:peercert/1`:            `lib/ssl/src/ssl.erl:peercert/1`
- `ssl:controlling_process/2`: `lib/ssl/src/ssl.erl:controlling_process/2`
- `ssl:setopts/2`:             `lib/ssl/src/ssl.erl:setopts/2`
- `ssl:getopts/2`:             `lib/ssl/src/ssl.erl:getopts/2`
