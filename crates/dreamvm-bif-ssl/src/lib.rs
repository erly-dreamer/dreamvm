//! TLS operations for OTP's `ssl` application, backed by rustls.
//!
//! Provides TLS 1.2 and TLS 1.3 listeners and client connections, certificate
//! verification, SNI and ALPN negotiation, active and passive data delivery,
//! socket ownership and process-exit cleanup, session resumption, connection
//! inspection, and cipher-suite and capability queries. Application code calls
//! OTP's `ssl` module; this crate is the native implementation the runtime
//! dispatches to, not a Rust application API.
//!
//! # Quick start
//!
//! A VM host installs one [`TlsRegistry`] per scheduler thread before the `ssl`
//! application starts. The registry holds listeners, sockets, and the client
//! session and certificate-verifier caches; BIFs capture it so asynchronous
//! work never depends on a thread-local fallback.
//!
//! ```no_run
//! use std::sync::Arc;
//! use dreamvm_bif_ssl::{TlsRegistry, set_current_tls_registry};
//!
//! let registry = Arc::new(TlsRegistry::new());
//! set_current_tls_registry(registry);
//! ```
//!
//! # Background
//!
//! OTP's `ssl` application presents a synchronous API (`ssl:connect/3,4`,
//! `ssl:recv/2,3`, `ssl:close/1`) over what is internally a state machine
//! driving a TCP socket through the TLS handshake and record protocol. DREAM
//! implements that BIF surface in safe Rust on top of rustls and tokio-rustls.
//! Operations that may wait for a peer (handshake, accept, connect, recv) trap
//! through `dreamvm_bif_inet::trap_io`: the scheduler parks the calling BEAM
//! process while a Tokio worker drives the I/O, then resumes the process with
//! the result. Metadata reads (`peercert/1`, `connection_information/1,2`,
//! `sockname/1`) stay synchronous and never block on the runtime.
//!
//! # Main entry points
//!
//! - [`TlsRegistry`]: VM-owned store of TLS listeners, sockets, and the bounded
//!   client resumption state.
//! - [`set_current_tls_registry`] / [`clear_current_tls_registry`]: install or
//!   clear the current scheduler thread's registry.
//! - Canonical `#[bif]` inventory: the selected `ssl:*` lexical entry points
//!   installed at VM startup.
//! - [`close_owned_sockets_for_owner`]: releases TLS resources still owned by a
//!   process when it exits.
//!
//! # Related crates
//!
//! - `dreamvm-bif-inet` supplies the scheduler-aware I/O trap and the TCP/UDP
//!   socket substrate this crate builds on.
//! - `dreamvm-bif-crypto` provides the certificate and OCSP verification
//!   helpers reused for peer verification and stapling.
//! - `dreamvm-process` supplies the process-aware ownership handoff used by
//!   `ssl:controlling_process/2`.
//! - `dreamvm-native` is the public facade that assembles a running VM.
//!
//! # Runtime stance and limitations
//!
//! This crate contains no `unsafe` code and makes no blocking call from a BIF;
//! every peer wait traps into the scheduler. It supports TLS 1.2 and TLS 1.3
//! over TCP only, so DTLS is absent. The cipher, group, signature, and version
//! capability queries reflect what rustls's *ring* backend exposes, which is
//! narrower than OTP's OpenSSL-backed set. Other current gaps include staged
//! ClientHello handshakes on the client side, TLS 1.2 renegotiation, and manual
//! session-ticket replay.
//!
//! File-backed `ssl:listen/2` configuration does not read or parse PEM on a
//! scheduler worker. DREAM validates the option shape, parks the calling
//! process while its bounded blocking pool builds the TLS configuration, then
//! resumes that process to bind and register the listener. Cancellation before
//! resume cannot leave a bound or registered listener behind.
//!
//! Automatic client resumption is isolated per VM. rustls requires the
//! certificate-verifier identity that created a ticket to stay alive, so the
//! registry retains a bounded set of verifier identities alongside its bounded
//! session cache. A capacity eviction or failed cache lookup causes a full
//! verified handshake; it never bypasses certificate verification.
//!
//! One intentional divergence: `ssl:update_keys/2` on a TLS 1.2 socket returns
//! `{error, not_supported}` instead of crashing the caller. OTP 29 crashes the
//! calling process there (no version guard, despite the BIF being documented
//! TLS-1.3-only); DREAM returns a clean error and keeps the connection usable.
//! The divergence favours resilience over bug-for-bug replication of an
//! upstream crash and is reversible.

#![forbid(unsafe_code)]

mod atoms;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod dispatch;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod ho_dispatch;
mod pq_kx;
#[cfg(feature = "term-heap-kernel-migration")]
mod query_selected;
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
