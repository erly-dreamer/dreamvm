//! Rustls-backed operations for OTP's `ssl` application.
//!
//! The crate provides TLS 1.2 and TLS 1.3 listeners and clients, certificate
//! verification, SNI, ALPN, active delivery, socket ownership, session reuse,
//! connection inspection, and capability queries. Application code normally
//! calls OTP's `ssl` module rather than this Rust API.
//!
//! Operations that wait for a peer trap through
//! [`dreamvm_bif_inet::trap_io`]. Tokio drives the handshake or I/O while the
//! scheduler parks the calling BEAM process. Listeners, connections, and
//! client sessions live in a VM-owned [`TlsRegistry`], which asynchronous work
//! captures explicitly.
//!
//! The implementation uses rustls and does not yet cover every OpenSSL-backed
//! OTP feature. DTLS, staged ClientHello handshakes, TLS 1.2 renegotiation,
//! manual ticket replay, and several post-handshake connection operations are
//! current compatibility gaps. See the
//! [crate scope](../../../docs/crates/dreamvm-bif-ssl.md) for the exact
//! boundary and verification paths.

#![forbid(unsafe_code)]

mod atoms;
mod dispatch;
mod pq_kx;
mod resource;
mod tls;
mod verify_fun;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable, SslHoBifTable};
// Dynamic `{sni_fun, F}` accept surface. Exposed for the scheduler integration
// and its end-to-end callback tests.
pub use resource::{SniFunState, TlsListenerCell};
pub use tls::tls_listener_accept_sni;
pub use tls::{TlsRegistry, clear_current_tls_registry, set_current_tls_registry};
// Test seam for `{verify_fun, {F, InitState}}`: run the callback through the
// same native-callback handle used by the rustls verifier.
#[doc(hidden)]
pub use verify_fun::drive_verify_fun_over_chain;
// Equivalent test seam for OTP's bare arity-1 `{verify_fun, F}` form.
#[doc(hidden)]
pub use verify_fun::drive_bare_verify_fun_over_chain;
// Close TLS sockets and listeners when their owner exits.
pub use tls::close_owned_sockets_for_owner;
// Keep a process with live TLS resources on the scheduler that owns its I/O.
pub use tls::any_socket_owned_by;
// Apply a connect-time `{active, _}` option after the async trap resumes.
pub use tls::arm_pending_connect_active;
// Process-aware functions register through the shared inventory in `tls.rs`.
