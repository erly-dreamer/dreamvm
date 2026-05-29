# dreamvm-bif-inet

Status: ready
Milestone: v0.4 (A6); post-v0.4 audit (iodata send, atom/tuple addresses,
  service-name port atoms, live peername/sockname, recv drain)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the TCP listener and socket BIFs consumed by OTP's `:gen_tcp`,
`:inet`, and `:socket` modules. At v0.4 the target surface is the
subset needed for inbound HTTP/HTTPS connections as exercised by
Phoenix's HTTP transport (Cowboy or Bandit listener loop).

## erly-consumption decision (resolved at A6)

Scanned `~/projects/erly/crates/` -- no `erly-tcp-tokio` or
`erly-inet-tokio` crate exists. A6 uses `tokio::net` directly.
If an erly adapter emerges at v0.5, `tcp.rs` is the only file that
changes.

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

## Dependencies

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`.
- `dreamvm-bif-traits` (workspace dep). BIF surface traits.
- `dreamvm-resources` (workspace dep). `Resource<T>`, `ResourceRef`.
- `erly-symbols` (workspace dep). `Atom`.
- `tokio` (workspace dep). `TcpListener`, `TcpStream`.

## Implementation notes (A6)

- **Blocking stance.** All async I/O uses `Handle::current().block_on(...)`.
  Full trap-resume (yielding back to the scheduler) is deferred to v0.5.
- **Arc-clone bridging.** `Resource<T>::with_value` gives `&T` inside a
  closure. Futures borrowing `&T` cannot escape. `ListenerState` and
  `SocketState` expose `clone_inner()` which clones the inner
  `Arc<Mutex<...>>`, allowing async I/O to be driven outside the closure.
- **Thread-local resource tables.** `LISTENER_TABLE` and `SOCKET_TABLE`
  are `thread_local!` `HashMap<usize, Resource<T>>` keyed by
  `ResourceRef::as_ptr()`. At v0.5 these become a typed `ResourceTable`
  API in `dreamvm-resources`.
- **BIF dispatch.** `BIF_REGISTRY: &[BifEntry]` + `BifTable` +
  `BifResolver` trait in `dispatch.rs`. 13 shim functions, one per BIF.

## Definition of done (v0.4 A6) -- complete

- `gen_tcp` + `inet` BIF list implemented (13 BIFs).
- 9 integration tests exercising listen/accept/connect/send/recv/close,
  peername/sockname, setopts/getopts, port query.
- Layer 6 confirmed; check-layers green.
- Scope doc at `Status: ready`.
- All five preflight gates green.

## v0.5 follow-ups

These are known limitations that are acceptable at v0.4 single-tenant
scope but must be addressed before multi-process workloads or multi-tenant
deployment at v0.5.

- **Mutex over `SocketInner` serialises send and recv on the same socket.**
  Full-duplex operation (concurrent send + recv from separate processes) is
  blocked at v0.4 because both paths acquire the same `Mutex<SocketInner>`.
  v0.5 should split `SocketInner` into independent read and write halves (the
  standard tokio `split()` / `into_split()` pattern) so send and recv can
  proceed concurrently.

- **Thread-local resource tables keyed by `ResourceRef::as_ptr()`.**
  `LISTENER_TABLE` and `SOCKET_TABLE` in `tcp.rs` are `thread_local!`
  `HashMap<usize, Resource<T>>`. The key is the raw pointer address of the
  underlying `ResourceInner<T>`. At v0.5 these will be replaced by a
  typed-downcast `ResourceTable` API in `dreamvm-resources`, which provides
  safe cross-thread access for multi-threaded scheduling.

- **No `ResourceDropHook` wired; terms that drop without explicit close leak.**
  `Resource<ListenerState>` and `Resource<SocketState>` have no
  `ResourceDropHook` registered, so if a process exits without calling
  `gen_tcp:close/1` the underlying TCP socket is not closed until the
  `Resource` is garbage-collected. Aligns with the v0.3 post-mortem
  `ResourceDropHook always None` finding. v0.5 should wire the drop hook to
  call `listener_close` / `socket_close` respectively.

- **Hostname resolution not implemented (only dotted IPv4 in `gen_tcp:connect`).**
  The `connect/3,4` implementation parses the host argument as a dotted IPv4
  address only. DNS hostname resolution (e.g., `"localhost"`,
  `"myhost.example.com"`) is not wired. v0.5 should use tokio's async DNS
  resolver (`tokio::net::lookup_host`) to support the full OTP `connect/3`
  address spec.

- **`Handle::block_on` caller-honored contract.**
  All async I/O in `tcp.rs` uses `Handle::current().block_on(...)`. Per the
  tokio contract, `block_on` panics if called from within an existing tokio
  worker thread. At v0.4 this is enforced by the single-threaded scheduler
  running BIFs outside any tokio worker context. v0.5's multi-threaded
  scheduler integration must ensure BIF calls that use `block_on` are
  dispatched onto a dedicated blocking thread (tokio's `spawn_blocking` or a
  dedicated OS thread pool).

## Post-v0.4 audit additions

- **iodata accepted in `gen_tcp:send/2`**: send now accepts iodata (nested
  binary/list) in addition to a flat binary; matches OTP's `gen_tcp:send/2`
  which calls `erlang:iolist_to_binary` before the OS write.
- **Atom and tuple addresses in `connect/3,4`**: the host argument now accepts
  `'localhost'` atom and `{byte,byte,byte,byte}` tuple IPv4 forms in addition
  to dotted-string binary; matches OTP's `inet_parse:address` shape set.
- **Service-name port atoms**: port arguments that are atoms (e.g., `http`,
  `https`) are resolved to their numeric port via `getservbyname`; matches OTP
  `inet:getservbyname/2`.
- **Live `peername`/`sockname`**: `inet:peername/1` and `inet:sockname/1` now
  query the kernel address from the live socket handle; the v0.4 stubs
  returned placeholder tuples.
- **`recv(_,0)` drains buffered data**: `gen_tcp:recv(Socket, 0)` drains all
  available bytes (OTP semantics); the v0.4 stub raised badarg on a zero
  length argument.
