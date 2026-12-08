//! Shared support for DREAM's whole-system acceptance tests.
//!
//! The integration tests exercise real VM nodes, OS processes, sockets,
//! certificates, and BEAM artifacts. This library holds the pieces shared by
//! those tests:
//!
//! - [`pki`] mints a temporary CA and the certificates used by cluster and
//!   HTTPS scenarios.
//! - [`port`] reserves TCP ports while multi-process test clusters are being
//!   assembled.
//! - [`prerequisite`] lets ordinary workspace runs report why an external
//!   scenario could not run; the release acceptance recipe turns the same
//!   condition into a failure.
//! - [`ws_load`] drives Phoenix Channel and LiveView traffic for the load
//!   tests.
//!
//! Run the release suite with `just acceptance`. The recipe builds the
//! artifacts it needs and rejects skipped or pending scenarios. The sibling
//! LiveView parity harness under `acceptance/liveview_parity/`
//! (`just liveview-parity` and `just liveview-parity-browser`) also reuses this
//! crate's TLS and WebSocket helpers. The library is test infrastructure: it
//! links no runtime crate into a shipped DREAM artifact.

#![forbid(unsafe_code)]

pub mod https;
pub mod pki;
pub mod port;
pub mod prerequisite;
pub mod ws;
pub mod ws_load;

/// Runs guides whose Rust examples use multiple workspace crates.
#[cfg(doctest)]
mod doc_pages {
    #[doc = include_str!("../../../docs/guides/standalone-erly-crates.md")]
    pub struct StandaloneErlyCrates;
}
