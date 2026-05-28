//! Sans-io codec for the OTP application BIF family:
//! `application:which_applications/0`, `application:loaded_applications/0`,
//! `application:get_all_env/1`, `application:get_all_key/1`,
//! `application:get_application/1`, and `application:get_key/2`.
//!
//! This crate owns the wire encoders, reply decoders, and typed
//! shapes. No I/O, no `Adapter`, no connection management. The live
//! client that drives the round trip lives in
//! `erly-app-runtime-blocking` (ADR 0017's sans-io / -live pair).
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The `Live` consumer: `erly-app-runtime-blocking` calls the encoder,
//!   drives the round trip through a `erly-erldist-blocking`
//!   adapter, and feeds the reply back through the decoder.
//! - The sans-io consumer: `erly-cluster::app` calls the encoder to
//!   build an `(PendingId, DistMessage, ReplyParser<T>)` triple that
//!   composes with cluster's own `Adapter` trait.
//!
//! See `docs/crates/erly-app-runtime.md` for full scope,
//! behavioural guarantees, performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-rpc` per ADR 0009. Sans-io per
//! ADR 0002 (this crate is foundation-tier for the application-BIF
//! codec).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod keys;
mod types;

pub use decoding::{
    parse_get_all_env_reply, parse_get_all_key_reply, parse_get_application_reply,
    parse_get_key_reply, parse_loaded_applications_reply, parse_which_applications_reply,
};
pub use encoding::{
    RpcEnvelope, encode_get_all_env_call, encode_get_all_key_call, encode_get_application_call,
    encode_get_key_call, encode_loaded_applications_call, encode_which_applications_call,
    encode_which_applications_with_timeout_call,
};
pub use error::{AppRuntimeError, ErrorKey, TermDescription};
pub use keys::ApplicationKey;
pub use types::{
    AppKeys, AppTimeout, ApplicationEntry, ApplicationKeyValue, IntegerOrInfinity, ModCallback,
    PidOrModule, StartPhase,
};
