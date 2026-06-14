//! Tokio async adapter for `erly-erldist`.
//!
//! Drives the sans-io [`Handshake`](erly_erldist::Handshake) and [`Connection`] state machines over
//! `tokio::net::TcpStream`, owning the socket lifetime, the framing buffer,
//! the keepalive (tick) timer, and write coalescing. No blocking I/O, no
//! `std::net` socket types.
//!
//! See `docs/crates/erly-erldist-tokio.md` for full scope, performance
//! budget, and open questions. Reference: `lib/kernel/src/dist_util.erl`
//! (handshake and tick driver), `erts/emulator/beam/dist.h` (DFLAG table),
//! `erts/doc/guides/erl_dist_protocol.md` (wire-protocol spec).
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG over
//! `erly-epmd-tokio` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod connection;
mod error;
mod events;
mod handshake;
mod listener;
mod options;
mod transport;

// Re-export erly-erldist public types so consumers do not need it as a direct
// dependency.
pub use erly_erldist::{
    AsyncAdapter, AtomCacheStats, AuthStage, CloseReason, Connection, DFlag, DFlags, DistError,
    DistEvent, DistMessage, HandshakeIdentity, HandshakeRole, LocalAsyncAdapter, MonitorTarget,
    NodeDownReason, PeerInfo, TrafficObserver,
};

// Re-export epmd types useful for configuration.
pub use erly_epmd_tokio::{EpmdClient, EpmdRegistration};

// Per-module public surface.
pub use connection::DistConnection;
pub use error::DistTokioError;
pub use events::{DistConnectionEvent, DistConnectionStats};
pub use handshake::{connect, connect_at};
pub use listener::{
    AcceptedDistHandshake, DistListener, DistListenerNoEpmd, bind, bind_without_epmd,
};
pub use options::{
    AcceptDecision, AcceptOptions, AliveResolution, ConnectOptions, DynamicNameAssigner,
    WaitPendingResolver,
};
