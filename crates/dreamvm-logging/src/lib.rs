//! `dreamvm-logging`: DREAM's structured-logging backend.
//!
//! ## What this crate is
//!
//! Replaces the no-op `:logger`/`error_logger` stubs with a working `:logger`
//! handler chain that bridges OTP log events to the host's `tracing`
//! ecosystem, keeps a bounded in-memory ring buffer of recent events, and
//! wires the `error_logger`/SASL report path that OTP behaviours emit on
//! crash. The CBOR crashdump writer is a later v0.5 chunk (Z2), not scoped
//! here -- it reads the ring buffer this crate exposes.
//!
//! ## Shape (B3)
//!
//! - [`level`] -- the eight OTP levels, their severity ints, and the 8 -> 5
//!   `tracing` map (`docs/crates/dreamvm-logging.md`).
//! - [`event`] -- the rendered log-event model and `Term` -> event extraction.
//! - [`ring`] -- the bounded in-memory ring buffer (read via
//!   [`backend::recent_events`]).
//! - [`backend`] -- the process-global singleton: level config, the `allow/2`
//!   hot-gate, the ring buffer, and the `tracing` bridge. The default handler
//!   is a direct callback on the emitting thread (resolving the scope-doc
//!   open question; see [`backend`]).
//! - [`handler`] -- the additional-handler registry (the `gen_event` /
//!   `logger:add_handler` fan-out for user-added handlers).
//! - [`subscriber`] -- `tracing-subscriber` init (text/JSON, `DREAM_LOG` >
//!   `RUST_LOG` > default env filter). Idempotent.
//! - [`report`] -- `error_logger` / SASL report shaping (titles + levels).
//! - [`crashdump`] -- the CBOR crashdump data model ([`crashdump::CrashDump`]),
//!   its versioned/self-describing writer ([`crashdump::write_crashdump`]), and
//!   the reader ([`crashdump::read_crashdump`] + [`crashdump::crashdump_to_json`])
//!   that `dreamvm-cli`'s `crashdump` subcommand renders (v0.5 Z2). The model
//!   mirrors OTP's `erl_crash.dump` section set; the one section reachable from
//!   this crate today is the ring buffer (see the module docs for what is
//!   captured vs deferred).
//! - [`bifs`] / [`dispatch`] -- the native `logger:*` / `error_logger:*` BIF
//!   surface and its registry, aggregated by `dreamvm::build_bif_table`.
//!
//! ## `:logger` is native BIFs, not a loaded module
//!
//! See [`bifs`] for the rationale: DREAM already owns the filter, config, and
//! dispatch the OTP `logger` module graph exists to provide, so the surface is
//! implemented as native DREAM BIFs whose observable behaviour matches OTP.
//!
//! ## Ring-buffer capacity / `VmConfig`
//!
//! The scope doc sources ring-buffer capacity from `dreamvm-config`'s
//! `VmConfig`. That crate is still a W0 stub at B3 (B2 has not landed), so the
//! backend initialises with [`ring::DEFAULT_CAPACITY`] and exposes
//! [`backend::configure`] as the seam B2 calls at VM start once `VmConfig`
//! exists. This avoids a build-order coupling to an unbuilt crate; documented
//! here and in the scope doc.

pub mod backend;
pub mod bifs;
pub mod crashdump;
pub mod dispatch;
pub mod event;
pub mod handler;
pub mod level;
pub mod report;
pub mod ring;

// Re-export the registry surface the way `dreamvm` consumes the other BIF
// crates (`BIF_REGISTRY` + `BifFn`).
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn};

// Re-export the operator-facing surface: subscriber init, ring read, config.
pub use backend::{configure, recent_events, set_primary_level};
// Re-export the crashdump surface (Z2): the model + writer/reader/JSON render
// that `dreamvm-cli`'s `crashdump` subcommand consumes.
pub use crashdump::{
    CrashDump, CrashDumpError, crashdump_to_json, read_crashdump, write_crashdump,
};
pub use event::LogEvent;
pub use handler::{LogHandler, add_handler, remove_handler};
pub use level::{Level, Threshold};

pub mod subscriber;
pub use subscriber::{Format, init};
