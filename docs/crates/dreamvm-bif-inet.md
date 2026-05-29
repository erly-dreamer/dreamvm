# dreamvm-bif-inet

Status: ready
Milestone: v0.4 (A6); post-v0.4 audit (iodata send, atom/tuple addresses,
  service-name port atoms, live peername/sockname, recv drain); v0.5 A6
  follow-ups (controlling_process/2, read/write half split, drop-on-drop close,
  async DNS)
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
- `gen_tcp:controlling_process/2` -- transfer the controlling process (records
  the new owner pid on the socket; see the A6 follow-up section).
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

## A6 v0.5 follow-ups -- landed

These were the v0.4 limitations the A6 follow-up chunk resolved.

- **Read/write half split (done).** `SocketState` now splits the `TcpStream`
  into an `OwnedReadHalf` and an `OwnedWriteHalf` (`TcpStream::into_split`),
  each behind its own `Arc<Mutex<...>>`. `socket_recv` locks only the read
  half and `socket_send` locks only the write half, so a parked `recv` no
  longer blocks a concurrent `send`. Covered by
  `send_proceeds_while_recv_is_blocked`.

- **Drop-on-drop close (done).** Closing a socket is driven by dropping its
  owned halves: when the last `Arc` clone of a half drops, the OS fd closes.
  `gen_tcp:close/1` takes the halves explicitly for a deterministic close; a
  process that exits without `close/1` still releases the fd once the last
  clone drops. `ListenerInner` carries an explicit `Drop` for a deterministic
  listener close. Covered by `dropping_socket_resource_closes_the_fd`. (The
  thread-local table still pins a clone until `close/1` removes it -- see the
  `ResourceTable` deferral below.)

- **Async DNS hostnames (done).** `gen_tcp:connect/3` now resolves string/atom
  hostnames (`"localhost"`, `"db.example.com"`) via `tokio::net::lookup_host`
  (no new dependency -- tokio's `net` feature). IP literals and `{A,B,C,D}` /
  `{A..H}` tuples still resolve with no DNS. An unresolvable name returns
  `{error, nxdomain}` (OTP `inet:format_error(nxdomain)`). Covered by
  `connect_resolves_localhost_hostname` and
  `connect_unresolvable_hostname_returns_nxdomain`.

- **`gen_tcp:controlling_process/2` (partial -- owner-pid re-target done).**
  The BIF now records the new controlling process pid on the socket resource
  (`SocketState::set_owner`) and validates `(socket, pid)` / unknown-handle
  (`{error, einval}`) per OTP `inet.erl:4584` (`tcp_controlling_process/2`).
  The two halves that need the scheduler/process-model integration above this
  crate's layer are *not* in A6: the OTP owner-check (`{error, not_owner}`)
  needs the caller pid (the `fn(&[Term]) -> ...` BIF surface does not thread it
  down at L6), and the flush of already-queued `{tcp, Socket, _}` messages from
  the old owner's mailbox plus the active-mode `{tcp, Socket, Data}` delivery
  loop need cross-process mailbox access. Recording the owner pid is the
  durable, layer-correct half: the socket carries its controlling pid for the
  delivery loop to read once it is wired. Covered by
  `controlling_process_records_new_owner` and the bad-arg / unknown-socket
  tests.

## v0.5 follow-ups -- still deferred

These remain acceptable at single-tenant scope and depend on cross-crate
integration outside A6.

- **Active-mode socket-message delivery + controlling_process mailbox flush.**
  Active mode (`{active, true | once | N}`) is not delivered: there is no
  socket-to-mailbox pump and the BIF surface cannot reach a process mailbox at
  L6/L7. Wiring active-mode delivery (and the `tcp_sync_input` flush in
  `controlling_process/2`) lands with the scheduler/process-model socket
  integration. The owner pid recorded by `controlling_process/2` is the input
  that loop reads.

- **Thread-local resource tables keyed by `ResourceRef::as_ptr()`.**
  `LISTENER_TABLE` and `SOCKET_TABLE` in `tcp.rs` are `thread_local!`
  `HashMap<usize, Resource<T>>`. The key is the raw pointer address of the
  underlying `ResourceInner<T>`. At v0.5 these will be replaced by a
  typed-downcast `ResourceTable` API in `dreamvm-resources`, which provides
  safe cross-thread access for multi-threaded scheduling. This table also pins
  a `Resource` clone until `gen_tcp:close/1` removes it, which is why an
  implicit GC drop does not yet fire on its own.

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
