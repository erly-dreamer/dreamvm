//! `dreamvm-bif-ssl`: rustls-backed `:ssl` API surface.
//!
//! ## What this crate is
//!
//! Provides the BIF surface consumed by OTP's `:ssl` application. Backed by
//! `rustls` 0.23 (no OpenSSL dependency) for TLS 1.2 and TLS 1.3.
//! `tokio-rustls` 0.26 drives the async TLS handshake; `rustls-pemfile` 2.x
//! parses PEM cert/key files; `socket2` applies kernel socket options on a
//! dup fd.
//!
//! The shipped surface covers server-side and client-side TLS for Phoenix's
//! HTTPS transport, its WebSocket upgrade path, and the Bandit /
//! ThousandIsland socket lifecycle:
//!
//! - `ssl:listen/2` -- bind a TLS listening socket (cert + key, or
//!   `{sni_hosts, [...]}` for server-side SNI dispatch).
//! - `ssl:transport_accept/1`, `ssl:accept/1,2` -- accept TCP + drive the TLS
//!   handshake (the OTP `accept` aliases route here).
//! - `ssl:handshake/1,2` -- no-op passthrough (handshake done in accept).
//! - `ssl:connect/3,4` -- client-side outbound TLS (`verify_none` /
//!   `verify_peer` + `cacertfile`, SNI, ALPN).
//! - `ssl:send/2`, `ssl:recv/2,3` -- TLS write / read (with optional timeout).
//! - `ssl:close/1` -- send TLS close_notify + drop.
//! - `ssl:peercert/1` -- DER-encoded peer certificate.
//! - `ssl:sockname/1`, `ssl:peername/1` -- local / peer address + port.
//! - `ssl:negotiated_protocol/1` -- the ALPN-negotiated protocol.
//! - `ssl:connection_information/1,2` -- negotiated TLS session metadata.
//! - `ssl:cipher_suites/2,3`, `ssl:filter_cipher_suites/2` -- rustls-backed
//!   cipher suite discovery.
//! - `ssl:getstat/1,2` -- real byte / packet counters.
//! - `ssl:controlling_process/2` -- re-targets the controlling pid and the
//!   active-mode delivery loop (mailbox-flush path in [`PROCESS_BIF_REGISTRY`]
//!   awaits cross-crate interpreter wiring; see the scope doc).
//! - `ssl:setopts/2`, `ssl:getopts/2` -- real kernel socket options
//!   (`nodelay`, `keepalive`, `recbuf`, `sndbuf` via `setsockopt`/`getsockopt`)
//!   plus active-mode `{ssl, Socket, Data}` delivery arming.
//!
//! ## Backing crate choice
//!
//! `rustls` 0.23 with the `ring` backend.  Chosen over `native-tls` because
//! DREAM's no-OpenSSL constraint is a workspace discipline.  `tokio-rustls`
//! 0.26 is the async integration layer that pairs with `rustls` 0.23.
//! `rustls-pemfile` 2.x is the companion PEM parser.
//!
//! ## Concurrency stance
//!
//! The wait-for-peer BIFs (`transport_accept/1`, `accept/1,2`, `recv/2,3`,
//! `send/2`, `connect/3,4`) trap via the shared `dreamvm_bif_inet::trap_io`:
//! the TLS handshake / read / write is driven on a tokio worker task and the
//! scheduler parks the caller, resuming it with the result, rather than
//! blocking the scheduler thread.  The non-waiting BIFs (`close`, `peercert`,
//! `sockname`, `peername`, `setopts`, `getopts`, `handshake`,
//! `connection_information`, `cipher_suites`, `getstat`) stay synchronous; the
//! sync syscalls they make (`getsockopt`/`setsockopt`, local-addr reads) use
//! `std`/`socket2` types directly rather than blocking on a tokio future.  The
//! TLS resources and client sessions live in the current VM's `TlsRegistry`.
//! Accept/connect futures capture that registry before moving to a worker, so
//! off-thread completion never depends on thread-local ambient state. See
//! `docs/design/03-concurrency-run-loop.md`.
//!
//! ## Layer
//!
//! Layer 7.  Depends on `dreamvm-bif-inet` (layer 6, the shared `trap_io`
//! helper), `dreamvm-bif-traits` / `dreamvm-error` / `dreamvm-resources`
//! (layer 5), `dreamvm-term` (layer 4).  External crates (`rustls`,
//! `tokio-rustls`, `rustls-pemfile`, `socket2`, `tokio`, `erly-symbols`) are
//! not workspace crates and are not subject to layer enforcement.  Layer 7 is
//! correct: this crate sits above the pure-BIF layer (6) and composes
//! non-trivial async I/O.
//!
//! ## OTP citations
//!
//! See the per-BIF citation block in `docs/crates/dreamvm-bif-ssl.md`; each
//! BIF body in `tls.rs` carries the precise `lib/ssl/src/ssl.erl` line ref.
//!
//! ## Scope doc
//!
//! `docs/crates/dreamvm-bif-ssl.md`.

#![forbid(unsafe_code)]

mod atoms;
mod dispatch;
mod pq_kx;
mod resource;
mod tls;
mod verify_fun;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable, SslHoBifTable};
// Dynamic `{sni_fun, F}` accept surface: the LazyConfigAcceptor + per-ClientHello
// VM-callback accept helper, and the listener-side state it needs. Exposed so an
// end-to-end test (a real Scheduler running the fun on the VM + a real TLS
// client) can drive the exact accept path `transport_accept` traps into.
pub use resource::{SniFunState, TlsListenerCell};
pub use tls::tls_listener_accept_sni;
pub use tls::{TlsRegistry, clear_current_tls_registry, set_current_tls_registry};
// End-to-end proof seam for `{verify_fun, {F, InitState}}`: runs the fun per
// presented certificate on the VM through the native-callback handle (the exact
// logic the rustls verifier wrappers run). Exposed (doc-hidden) so a real
// Scheduler test can drive the on-VM apply + `{fail,_}` abort. See
// `dreamvm-sched/tests/verify_fun_dynamic.rs`.
#[doc(hidden)]
pub use verify_fun::drive_verify_fun_over_chain;
// Same seam for the OLD-STYLE bare arity-1 `{verify_fun, F}`: OTP's
// `convert_verify_fun/0` wrap (the fun runs only on a `{bad_cert,_}` event with
// a `[Reason]` arg + boolean return). See `dreamvm-sched/tests/verify_fun_dynamic.rs`.
#[doc(hidden)]
pub use verify_fun::drive_bare_verify_fun_over_chain;
// Owner-EOL cleanup: closes TLS sockets/listeners owned by an exiting process.
// Called from the scheduler's process-exit path.
pub use tls::close_owned_sockets_for_owner;
// Socket-holder migration pin (K-A chunk 5h): true iff the pid owns any live
// TLS socket/listener resource. Consulted by the scheduler's migration-grant
// predicate to keep a TLS-serving process pinned to its home scheduler.
pub use tls::any_socket_owned_by;
// Connect-time active-mode arm: applies a `{active, _}` parked by an `ssl:connect`
// trap on-slot (mirrors `dreamvm_bif_inet::arm_pending_connect_active`). Called
// from the scheduler's trap-resume path for an `{ok, Socket}` result.
pub use tls::arm_pending_connect_active;
// `ssl:controlling_process/2` (process-context, mailbox flush) registers via
// the shared `dreamvm_process::ProcessBifRegistration` inventory in `tls.rs`.
// `ProcessBifTable::new` collects it automatically in any binary that links
// this crate; there is no longer a per-crate registry symbol to re-export or
// a manual `extend_from` aggregation step.
