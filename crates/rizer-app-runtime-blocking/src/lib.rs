//! Blocking client for the OTP application BIF family.
//!
//! Pairs with the sans-io codec in `rizer-app-runtime` per ADR 0017:
//! the codec owns the wire shapes and decoders; this crate owns the
//! connection-driving client. A tool builder calls
//! [`AppRuntimeClient::connect`] and gets typed values back without
//! hand-assembling RPC envelopes or per-key term decoding.
//!
//! See `docs/crates/rizer-app-runtime-blocking.md` for full scope,
//! behavioural guarantees, performance budget, test strategy, and
//! design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_app_runtime_blocking::{
//!     AppRuntimeClient, ApplicationKey, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use rizer_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = AppRuntimeClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).unwrap();
//!
//! let apps = client.which_applications().unwrap();
//! for app in &apps {
//!     println!("{}: {}", app.name.as_str(), app.version);
//! }
//!
//! let kernel = Atom::from_utf8(b"kernel").unwrap();
//! let vsn = client.get_key(kernel, ApplicationKey::Vsn).unwrap();
//! println!("kernel vsn: {vsn:?}");
//!
//! client.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::AppRuntimeClient;
pub use error::AppRuntimeClientError;
pub use rizer_erldist_blocking::Adapter;

// Re-export the sans-io sibling's typed shapes so blocking-client consumers
// do not need a second dep just to name `ApplicationEntry` etc. Per
// ADR 0017's API-stability commitment, the type set surfaced from this
// crate matches what the pre-split `rizer-app-runtime` exposed.
pub use rizer_app_runtime::{
    AppKeys, AppRuntimeError, AppTimeout, ApplicationEntry, ApplicationKey, ApplicationKeyValue,
    ErrorKey, IntegerOrInfinity, ModCallback, PidOrModule, RpcEnvelope, StartPhase,
    TermDescription,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;
