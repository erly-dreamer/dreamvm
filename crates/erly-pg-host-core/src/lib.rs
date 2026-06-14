//! Substrate-generic `pg` scope host for the BEAM distribution protocol.
//!
//! `erly-pg-host-core` is the runtime-neutral core of the `erly-pg-host`
//! family. It provides [`PgHost<M>`] -- a `pg` scope host generic over any
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) -- together with
//! [`PgHostError`], and the pure peer-broadcast protocol codec types
//! [`GroupDelta`], [`PeerMessage`], [`PeerVersion`], and
//! [`decode_peer_message`].
//!
//! BYO-substrate runtimes (DREAM) consume this crate directly. The thin
//! runtime bridges (`erly-pg-host-blocking`, `erly-pg-host-tokio`) wrap
//! it for `erly-node-blocking` and `erly-node-tokio` consumers.
//!
//! See `docs/crates/erly-pg-host-core.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); **never bound to a concrete Node**.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod protocol;

pub use error::PgHostError;
pub use host::{PgHost, ScopeSnapshot};
pub use protocol::{GroupDelta, PeerMessage, PeerVersion, decode_peer_message};
