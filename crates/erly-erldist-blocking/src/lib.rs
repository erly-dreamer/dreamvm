//! Synchronous TCP adapter for `erly-erldist`.
//!
//! Drives the sans-io [`Handshake`](erly_erldist::Handshake) and [`Connection`] state machines over
//! `std::net::TcpStream`, owning the socket lifetime, the framing buffer,
//! the keepalive (tick) timer, and write coalescing. No runtime, no async,
//! no third-party socket abstractions.
//!
//! See `docs/crates/erly-erldist-blocking.md` for full scope, performance
//! budget, and open questions. Reference: `lib/kernel/src/dist_util.erl`
//! (handshake and tick driver), `erts/emulator/beam/dist.h` (DFLAG table),
//! `erts/doc/guides/erl_dist_protocol.md` (wire-protocol spec).
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG over
//! `erly-epmd-blocking` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod check_ip;
mod clock;
mod connection;
pub mod driver;
mod error;
mod events;
mod handshake;
mod internal;
mod listener;
mod options;
mod tick;
mod transport;
pub mod waker;

// Re-export erly-erldist public types so consumers do not need it as a direct
// dependency.
pub use erly_erldist::{
    Adapter, AdapterWaker, AsyncAdapter, AtomCacheStats, AuthStage, CloseReason, Connection, DFlag,
    DFlags, DistError, DistEvent, DistMessage, HandshakeIdentity, HandshakeRole, LocalAsyncAdapter,
    MonitorTarget, PeerInfo,
};

// Re-export AddressFamily from erly-epmd-blocking.
pub use erly_epmd_blocking::AddressFamily;

// Per-module public surface.
pub use check_ip::{
    IfaceProvider, SharedIfaceProvider, SystemIfaceProvider, check_ip_for_peer,
    check_ip_for_peer_with_provider, is_same_subnet, system_iface_provider,
};
pub use clock::ClockSource;
pub use connection::DistConnection;
pub use driver::{BlockingDistState, DriverError};
pub use error::DistBlockingError;
pub use events::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
pub use handshake::{connect, connect_at};
pub use internal::is_timeout_error;
pub use listener::{DistListener, DistListenerNoEpmd, bind, bind_without_epmd};
pub use options::{
    AcceptDecision, AcceptOptions, AliveResolution, ConnectOptions, DynamicNameAssigner,
    WaitPendingResolver,
};
pub use tick::TickConfig;
pub use transport::BlockingTransport;
pub use waker::PipeWaker;
