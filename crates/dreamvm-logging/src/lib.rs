//! `dreamvm-logging`: DREAM's structured-logging backend.
//!
//! ## What this crate is
//!
//! The `:logger`/`error_logger` backend for DREAM. Provides the ring buffer,
//! the `tracing` bridge, the crashdump writer/reader, and the DREAM-side OTP
//! logger handler (`dreamvm_log_handler`) that pipes events into the ring.
//!
//! ## DREAM is a handler, not the BIF backend (option a)
//!
//! Previous versions of this crate implemented `:logger` / `error_logger`
//! as native DREAM BIFs that short-circuited OTP's handler chain. That meant
//! user-installed handlers (Phoenix's `LoggerJSON.Formatters.Basic`, Elixir's
//! `:logger_std_h`, etc.) silently never fired.
//!
//! The fix (option (a) per `docs/process/backlog.md`): drop all `logger:*` /
//! `error_logger:*` BIF intercepts and let OTP's `logger.beam` /
//! `error_logger.beam` drive the handler chain. DREAM installs itself as a
//! handler (`dream_ring_buffer`, module `dreamvm_log_handler`) so the ring buffer
//! + crashdump path still receive every event.
//!
//! The only BIF that remains in this crate is
//! `dreamvm_internal:emit_log_event/1`, called by `dreamvm_log_handler:log/2`
//! (the OTP handler callback). See [`bifs`] for the implementation.
//!
//! ## Handler installation
//!
//! `dreamvm_log_handler.beam` is embedded in this crate as
//! [`DREAMVM_LOG_HANDLER_BEAM`] and preloaded into every `Scheduler` instance
//! (via `dreamvm-sched`). The boot script installs it via
//! `logger:add_handler(dream_ring_buffer, dreamvm_log_handler, #{})` after
//! `logger_server` starts and before `ensure_all_started(kernel)`.
//!
//! ## Shape
//!
//! - [`level`] -- the eight OTP levels, their severity ints, and the 8 -> 5
//!   `tracing` map (`docs/crates/dreamvm-logging.md`).
//! - [`event`] -- the rendered log-event model and `Term` -> event extraction.
//! - [`ring`] -- the bounded in-memory ring buffer (read via
//!   [`backend::recent_events`]).
//! - [`backend`] -- per-VM level config, handlers, and ring buffer, plus the
//!   bridge to the process-global `tracing` broker.
//! - [`handler`] -- the additional-handler registry (the Rust `LogHandler` trait
//!   fan-out for handlers added via the Rust API).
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
//! - [`bifs`] / [`dispatch`] -- the `dreamvm_internal:emit_log_event/1` BIF and
//!   its registry, aggregated by `dreamvm::build_bif_table`.
//!
//! ## Ring-buffer capacity / `VmConfig`
//!
//! Ring-buffer capacity is sourced from `dreamvm-config`'s `VmConfig`. The
//! Each scheduler owns a [`Backend`] initialised with
//! [`ring::DEFAULT_CAPACITY`]. Composition roots configure that explicit
//! backend before BEAM code runs.

pub mod backend;
pub mod bifs;
pub mod boot_preamble;
pub mod crashdump;
pub mod dispatch;
pub mod event;
pub mod handler;
pub mod level;
pub mod log_bridge;
pub mod native_panic;
pub mod report;
pub mod ring;
pub mod rolling;

// Re-export the registry surface the way `dreamvm` consumes the other BIF
// crates (`BIF_REGISTRY` + `BifFn`).
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn};

// Re-export the operator-facing surface: subscriber init, ring read, config.
pub use backend::{Backend, configure, recent_events, set_format_depth, set_primary_level};
// The `+W` warning-map setter, threaded from `configure_vm_flags` at node boot.
pub use bifs::{WarningMapMode, set_warning_map};
// Re-export the crashdump surface (Z2): the model + writer/reader/JSON render
// that `dreamvm-cli`'s `crashdump` subcommand consumes.
pub use boot_preamble::make_logger_preamble;
pub use crashdump::{
    CrashDump, CrashDumpError, crashdump_to_json, crashdump_to_text, emit_text, read_crashdump,
    write_crashdump,
};
pub use event::LogEvent;
pub use handler::{LogHandler, add_handler, remove_handler};
pub use level::{Level, Threshold};
// v0.8 C6: the Rust `log` crate -> OTP logger event bridge (native process logs).
pub use log_bridge::{ContextFn, DreamLogBridge, VmLogContext, install as install_log_bridge};
// P5: crash-path-only backtrace capture, consumed by the daemon panic hook.
pub use native_panic::capture_crash_backtrace;

pub mod subscriber;
pub use subscriber::{FileTarget, Format, Rotation, init, init_with_target};

/// The DREAM OTP logger handler module (`dreamvm_log_handler.beam`), embedded
/// at build time.
///
/// Registered via `logger:add_handler(dream_ring_buffer, dreamvm_log_handler, #{})`
/// at startup. Its `log/2` callback calls `dreamvm_internal:emit_log_event/1`
/// to forward events into the ring buffer + `tracing` bridge.
///
/// Source: `crates/dreamvm-logging/sources/dreamvm_log_handler.erl`.
/// Compiled by `cargo xtask gen-fixtures` against the mise-pinned OTP.
pub const DREAMVM_LOG_HANDLER_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_log_handler.beam");
