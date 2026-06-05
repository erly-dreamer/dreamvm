//! `dreamvm-bif-ssl`: rustls-backed `:ssl` API surface.
//!
//! ## What this crate is
//!
//! Provides the BIF surface consumed by OTP's `:ssl` application. Backed by
//! `rustls` (no OpenSSL dependency) for TLS 1.2 and TLS 1.3.  `tokio-rustls`
//! drives the async TLS handshake; `rustls-pemfile` parses PEM cert/key files.
//!
//! The v0.4 target is the subset of `:ssl` needed by Phoenix's HTTPS transport
//! and its WebSocket upgrade path:
//!
//! - `ssl:listen/2` -- bind a TLS listening socket (cert + key from file).
//! - `ssl:transport_accept/1` -- accept TCP + drive TLS handshake.
//! - `ssl:handshake/1,2` -- no-op passthrough (handshake done in transport_accept).
//! - `ssl:accept/1,2` -- OTP compatibility alias for transport_accept.
//! - `ssl:send/2` -- write bytes over TLS.
//! - `ssl:recv/2,3` -- read bytes from TLS (with optional timeout).
//! - `ssl:close/1` -- send TLS close_notify + drop.
//! - `ssl:peercert/1` -- DER-encoded peer certificate.
//! - `ssl:controlling_process/2` -- ownership transfer (no-op at v0.4).
//! - `ssl:setopts/2` -- accept-and-ignore socket options.
//! - `ssl:getopts/2` -- placeholder option values.
//!
//! ## Backing crate choice
//!
//! `rustls` 0.23 with the `ring` backend.  Chosen over `native-tls` because
//! DREAM's no-OpenSSL constraint is a workspace discipline.  `tokio-rustls`
//! 0.26 is the async integration layer that pairs with `rustls` 0.23.
//! `rustls-pemfile` 2.x is the companion PEM parser.
//!
//! ## Blocking stance (v0.4)
//!
//! TLS handshake, send, and recv all use
//! `tokio::runtime::Handle::current().block_on(...)` synchronously, blocking
//! the scheduler thread.  This is the same stance as `dreamvm-bif-inet` (A6)
//! and `dreamvm-port`.  Trap-resume deferred to v0.5 when the interpreter's
//! async-yield machinery is wired.  Engineering consequence: in a
//! single-threaded scheduler the `accept` + `recv` calls will stall all BEAM
//! processes until the operation completes.  Acceptable at v0.4 for
//! Phoenix acceptance loop testing; must be replaced before multi-process
//! Phoenix workloads land at v0.5.
//!
//! ## Layer
//!
//! Layer 7.  Depends on `dreamvm-bif-traits` (layer 5), `dreamvm-error`
//! (layer 5), `dreamvm-term` (layer 4), `dreamvm-resources` (layer 5).
//! External crates (`rustls`, `tokio-rustls`, `rustls-pemfile`, `tokio`,
//! `erly-symbols`) are not workspace crates and are not subject to layer
//! enforcement.  Layer 7 is correct: this crate sits above the pure-BIF
//! layer (6) and composes non-trivial async I/O.
//!
//! ## OTP citations
//!
//! - `ssl:listen/2`:              `lib/ssl/src/ssl.erl:listen/2`
//! - `ssl:transport_accept/1`:    `lib/ssl/src/ssl.erl:transport_accept/1`
//! - `ssl:handshake/1,2`:         `lib/ssl/src/ssl.erl:handshake/1,2`
//! - `ssl:accept/1,2`:            `lib/ssl/src/ssl.erl:accept/1,2`
//! - `ssl:send/2`:                `lib/ssl/src/ssl.erl:send/2`
//! - `ssl:recv/2,3`:              `lib/ssl/src/ssl.erl:recv/2,3`
//! - `ssl:close/1`:               `lib/ssl/src/ssl.erl:close/1`
//! - `ssl:peercert/1`:            `lib/ssl/src/ssl.erl:peercert/1`
//! - `ssl:controlling_process/2`: `lib/ssl/src/ssl.erl:controlling_process/2`
//! - `ssl:setopts/2`:             `lib/ssl/src/ssl.erl:setopts/2`
//! - `ssl:getopts/2`:             `lib/ssl/src/ssl.erl:getopts/2`
//!
//! ## Scope doc
//!
//! `docs/crates/dreamvm-bif-ssl.md`.

#![forbid(unsafe_code)]

mod atoms;
mod dispatch;
mod resource;
mod tls;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use resource::{TlsListenerState, TlsSocketState};
// Owner-EOL cleanup: closes TLS sockets/listeners owned by an exiting process.
// Called from the scheduler's process-exit path.
pub use tls::close_owned_sockets_for_owner;
// Process-context BIF registry: `ssl:controlling_process/2` with mailbox flush.
// The interpreter must register these entries alongside `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY`
// to enable the full OTP-faithful mailbox-flush behaviour on owner transfer.
pub use tls::{PROCESS_BIF_REGISTRY, ProcessBifEntry, ProcessBifFn};
