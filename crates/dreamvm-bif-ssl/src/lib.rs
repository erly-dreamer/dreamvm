//! SSL integration for DREAM.
//!
//! Applications call OTP's `ssl` module. In the selected runtime, the pinned
//! `ssl.beam` implements TLS listeners, connections, data transfer, options,
//! metadata, and cache operations over DREAM's selected transport and process
//! substrate. This crate registers no selected `ssl:*` BIF override.
//!
//! The inverse-gated native implementation uses rustls and tokio-rustls for
//! TLS 1.2 and TLS 1.3 over TCP. It retains its listener and connection
//! registry, certificate verification, SNI and ALPN handling, active and
//! passive delivery, and process-exit cleanup. A peer wait traps so the
//! scheduler can run another BEAM process while Tokio drives the I/O.
//!
//! # VM integration
//!
//! [`TlsRegistry`] is the VM-owned registry for the native implementation.
//! The selected scheduler retains the registry and owner-exit hook, but no
//! selected native TLS socket producer currently publishes a resource into it.
//! [`set_current_tls_registry`] and [`clear_current_tls_registry`] manage the
//! scheduler thread's current registry; [`close_owned_sockets_for_owner`]
//! releases native resources owned by a terminating process.
//!
//! The inverse-gated rustls implementation has narrower cipher and group
//! support than the pinned OTP SSL application and does not implement DTLS.
//! These limitations do not describe the selected `ssl.beam` path.

#![forbid(unsafe_code)]

mod atoms;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod dispatch;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod ho_dispatch;
mod pq_kx;
mod resource;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod tls;
#[cfg(feature = "term-heap-kernel-migration")]
#[path = "tls_selected.rs"]
mod tls;
mod verify_fun;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use ho_dispatch::SslHoBifTable;
// Dynamic `{sni_fun, F}` accept surface. Exposed for the scheduler integration
// and its end-to-end callback tests.
pub use resource::{SniFunState, TlsListenerCell, TlsListenerShared};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use tls::resume_ssl_filter_cipher_suites;
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
// Apply a connect-time `{active, _}` option after the async trap resumes.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use tls::arm_pending_connect_active;
// Process-aware functions register through the shared inventory in `tls.rs`.
