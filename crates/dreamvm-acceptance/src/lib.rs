//! Shared support for DREAM's whole-system acceptance tests.
//!
//! The integration tests exercise real VM nodes, OS processes, sockets,
//! certificates, and BEAM artifacts. This library contains the pieces shared
//! by those tests:
//!
//! - [`pki`] creates a temporary CA and the certificates used by cluster and
//!   HTTPS scenarios.
//! - [`port`] reserves TCP ports while multi-process test clusters are being
//!   assembled.
//! - [`prerequisite`] lets ordinary workspace runs explain why an external
//!   scenario could not run. The release acceptance recipe turns the same
//!   condition into a failure.
//! - [`ws_load`] drives Phoenix Channel traffic for the LiveView load tests.
//!
//! Run the release suite with `just acceptance`. The recipe builds the
//! artifacts it needs and rejects skipped or pending scenarios.

#![forbid(unsafe_code)]

pub mod pki;
pub mod port;
pub mod prerequisite;
pub mod ws_load;
