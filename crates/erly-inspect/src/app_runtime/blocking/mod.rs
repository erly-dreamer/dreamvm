//! Blocking client for OTP application queries and lifecycle mutations.
//!
//! Requires the `blocking` feature. Connects to a BEAM node over the
//! Erlang distribution protocol and calls `application` module functions
//! with typed results. Owns the dist connection; each method is a
//! synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::app_runtime::blocking::{
//!     AppRuntimeClient, ApplicationKey, Atom, ConnectOptions, DFlags, HandshakeIdentity,
//!     HandshakeRole, NodeName,
//! };
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = AppRuntimeClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let apps = client.which_applications().unwrap();
//! for app in &apps {
//!     eprintln!("{}: {}", app.name.as_str(), app.version);
//! }
//!
//! let vsn = client.get_key(Atom::known("kernel"), ApplicationKey::Vsn).unwrap();
//! eprintln!("kernel vsn: {vsn:?}");
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the application family. The
//! sans-io codec ([`crate::app_runtime`]) owns the wire shapes and reply
//! parsers; this crate owns the connection lifecycle and the
//! request/reply round-trip. You call [`AppRuntimeClient::connect`],
//! invoke methods, and get typed values back without hand-assembling
//! RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, application, which_applications, [])` from
//! an Erlang shell, except the reply is typed (`Vec<ApplicationEntry>`
//! rather than a raw list of `{Name, Desc, Vsn}` tuples whose
//! strings arrive as charlists).
//!
//! If you need async rather than blocking, use the tokio sibling
//! `crate::app_runtime::tokio` (feature `tokio`). If you need full
//! protocol control (custom transport, pooling, etc.), use the
//! [`crate::app_runtime`] codec directly.
//!
//! ## Main entry points
//!
//! - [`AppRuntimeClient`] - the client handle. Construct via
//!   [`AppRuntimeClient::connect`] (standalone) or
//!   [`AppRuntimeClient::with_adapter`] (pre-existing transport).
//! - **Running applications**: `which_applications`,
//!   `which_applications_with_timeout`.
//! - **Loaded applications**: `loaded_applications`.
//! - **Environment and spec keys**: `get_all_env`, `get_all_key`,
//!   `get_key`.
//! - **Process / module lookup**: `get_application`.
//! - **Lifecycle mutations**: `load`, `unload`, `start`,
//!   `start_with_type`, `stop`, `ensure_started`,
//!   `ensure_started_with_type`, `ensure_all_started`,
//!   `ensure_all_started_with_type`, `ensure_all_started_with_mode`,
//!   `permit`.
//! - **Environment mutations**: `set_env`, `set_env_with_opts`,
//!   `set_env_kv`, `set_env_kv_with_opts`, `unset_env`,
//!   `unset_env_with_opts`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`crate::app_runtime::ApplicationEntry`],
//! [`ApplicationKey`], [`ApplicationKeyValue`], etc.) are re-exported
//! so you do not need to reach into the codec module for the common
//! cases.
//!
//! ## Related modules
//!
//! - [`crate::app_runtime`] - the sans-io codec. Use directly if you drive
//!   your own transport.
//! - `crate::app_runtime::tokio` - async tokio sibling with the same API
//!   shape (feature `tokio`).
//!
//! ## Runtime stance
//!
//! Blocking. The default [`DistConnection`] transport spawns no internal
//! thread; each method call drives the connection until the reply
//! arrives, the configured reply-wait budget expires
//! ([`AppRuntimeClientError::RpcTimeout`]), or the transport fails
//! ([`AppRuntimeClientError::NodeDown`] or an adapter error). A reply
//! that arrives wrapped in `{badrpc, _}` surfaces as
//! [`AppRuntimeClientError::BadRpc`]. [`AppRuntimeClient`] is not
//! `Clone`; share it via `Arc<Mutex<>>` if multiple callers need access.
//! Constructor failures (zero creation, EPMD lookup, dist handshake)
//! surface as `Connect` or `ZeroCreation` from
//! [`AppRuntimeClient::connect`].
mod client;
mod error;

pub use crate::deps::erly_erldist_blocking::Adapter;
pub use client::AppRuntimeClient;
pub use error::AppRuntimeClientError;

// Re-export the codec module's typed shapes so blocking-client callers
// can name `ApplicationEntry` etc. from this module without reaching
// into `crate::app_runtime`.
pub use crate::app_runtime::{
    AppEnv, AppKeys, AppRuntimeError, AppTimeout, ApplicationEntry, ApplicationKey,
    ApplicationKeyValue, AppsArg, ErrorKey, IntegerOrInfinity, ModCallback, PidOrModule,
    RestartType, SetEnvOpts, StartMode, StartPhase, TermDescription,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};
