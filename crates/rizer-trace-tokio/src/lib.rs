//! Async tokio client for the OTP `dbg` tracer.
//!
//! A tool builder calls [`TraceTokioClient::trace`] to start an async
//! trace session with a recipe (patterns, process selectors, limits) and
//! drives it by calling `session.next_event().await` in a loop.
//!
//! The async counterpart of `rizer-trace-blocking`. Control-plane RPCs
//! (setup and teardown) use [`AsyncClient`] from `rizer-rpc-tokio`. The
//! tracer data stream is a blocking `std::net::TcpStream` driven inside
//! `tokio::task::spawn_blocking`; v0.1 does not require an async `Read`
//! adapter for `rizer-tracer-client`.
//!
//! See `docs/crates/rizer-trace-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-tokio` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_trace_tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     Limits, Pattern, PatternAction, PatternScope, ProcessFlags,
//!     ProcessSelector, Recipe, TraceTokioClient,
//! };
//! use rizer_symbols::{Atom, NodeName};
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = TraceTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).await?;
//!
//! let recipe = Recipe {
//!     patterns: vec![Pattern::Mfa {
//!         module: Atom::from_utf8(b"lists").unwrap(),
//!         function: Atom::from_utf8(b"seq").unwrap(),
//!         arity: 2,
//!         action: PatternAction::ReturnTrace,
//!         scope: PatternScope::Exported,
//!     }],
//!     processes: ProcessSelector::All,
//!     flags: ProcessFlags::default(),
//!     limits: Limits { max_events: Some(10), max_duration: None, read_timeout: None },
//! };
//!
//! let mut session = client.trace(&recipe).await?;
//! while let Some(event) = session.next_event().await? {
//!     println!("{:?}", event);
//! }
//! let summary = session.stop().await?;
//! println!("stop reason: {:?}", summary.stop_reason);
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod session;

pub use error::TraceTokioClientError;
pub use rizer_erldist::AsyncAdapter;
pub use session::{StopReason, TraceSummary, TraceTokioClient, TraceTokioSession};

// Re-export Recipe types from the blocking sibling.
pub use rizer_trace_blocking::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_tokio::ConnectOptions;
pub use rizer_trace_events::TraceEvent;
