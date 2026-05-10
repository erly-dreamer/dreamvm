//! Typed live wrapper over `application:which_applications/0`,
//! `application:get_all_env/1`, `application:get_all_key/1`,
//! `application:get_application/1`, and `application:get_key/2`.
//!
//! A tool builder calls [`AppRuntimeLive::which_applications`] /
//! [`AppRuntimeLive::get_all_env`] / [`AppRuntimeLive::get_all_key`] /
//! [`AppRuntimeLive::get_application`] / [`AppRuntimeLive::get_key`] and gets
//! back typed values -- without hand-assembling RPC envelopes or per-key term
//! decoding.
//!
//! See `docs/crates/rizer-app-runtime.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_app_runtime::{
//!     AppRuntimeLive, ApplicationKey, ConnectOptions, DFlags, HandshakeIdentity,
//!     HandshakeRole,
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
//! let mut live = AppRuntimeLive::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).unwrap();
//!
//! let apps = live.which_applications().unwrap();
//! for app in &apps {
//!     println!("{}: {}", app.name.as_str(), app.version);
//! }
//!
//! let kernel = Atom::from_utf8(b"kernel").unwrap();
//! let vsn = live.get_key(kernel, ApplicationKey::Vsn).unwrap();
//! println!("kernel vsn: {vsn:?}");
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod decoding;
mod encoding;
mod error;
mod keys;
mod types;

pub use client::AppRuntimeLive;
pub use error::{AppRuntimeLiveError, ErrorKey, TermDescription};
pub use keys::ApplicationKey;
pub use rizer_erldist_blocking::Adapter;
pub use types::{
    AppKeys, ApplicationEntry, ApplicationKeyValue, IntegerOrInfinity, ModCallback, StartPhase,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

/// Internal encoding / decoding helpers.
///
/// - Encoders: reachable only here.
/// - Decoders: also reachable transparently via `AppRuntimeLive::*`.
/// - In-workspace consumer of the sans-io subset: `rizer-cluster::app`,
///   which delegates its `which_applications` / `loaded_applications`
///   verbs here so the decoder logic is owned in one place.
///
/// External production consumers should not depend on this module:
/// shape and signatures may change without notice. Within-workspace
/// consumers (currently `rizer-cluster`) are updated in lockstep when
/// shapes change.
#[doc(hidden)]
pub mod _internals {
    pub use crate::decoding::{
        parse_get_all_env_reply, parse_get_all_key_reply, parse_get_application_reply,
        parse_get_key_reply, parse_which_applications_reply,
    };
    pub use crate::encoding::{
        RpcEnvelope, encode_get_all_env_call, encode_get_all_key_call, encode_get_application_call,
        encode_get_key_call, encode_loaded_applications_call, encode_which_applications_call,
    };
}
