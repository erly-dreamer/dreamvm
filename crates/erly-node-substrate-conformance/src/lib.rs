//! NodeSubstrate conformance / test-double crate (ADR 0034): one trivial
//! gen_server-style host generic over
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate), proving the seam
//! abstracts the same host code over both a real `erly-node-blocking` `Node`
//! and a foreign-scheduler stub.
//!
//! This is **permanent test-only conformance infrastructure, not a shipped
//! capability**. The [`StubSubstrate`] it houses is the reference test-double
//! consumed across the host-crate test suites. Its job is to make the seam's
//! central claim executable: the host code below is byte-identical regardless
//! of which substrate drives it, and the `tests/cross_substrate.rs` harness
//! runs that one host loop against both `Node` and [`StubSubstrate`].
//!
//! The minimal host -- [`EchoHost`] -- models the shape of a real OTP-service
//! host (init, one `handle_call`, reply): on a `'$gen_call'` carrying
//! `{echo, X}` it replies `X`. The [`StubSubstrate`] is a hand-rolled
//! `NodeSubstrate` impl with an in-memory process table and a recorded outbound
//! queue -- the DREAM shape in miniature -- so a test can assert the host
//! called the substrate's reply op without any real I/O.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod battery;
mod host;
mod observe;
mod stub;
mod subject;

pub use battery::{run_all, run_identity, run_signals};
pub use host::EchoHost;
pub use observe::{DownTarget, Observed};
pub use stub::{StubError, StubOpLog, StubSubstrate, StubSubstrateOp};
pub use subject::ConformanceSubject;
