//! Connect OTP's logger to DREAM's host diagnostics, and capture crash dumps.
//!
//! OTP's `logger` owns BEAM-side logging: primary and handler filters,
//! formatters, and handler dispatch. This crate adds a first-party
//! `dreamvm_log_handler` to that chain so every event that passes OTP's
//! filters also reaches a per-VM bounded ring buffer and the process-global
//! `tracing` subscriber. It also owns the structured crash-dump model DREAM
//! writes on a fatal fault.
//!
//! # Quick start
//!
//! An embedding application installs the default `tracing` subscriber once at
//! startup, then reads recent events back from the current VM's ring:
//!
//! ```no_run
//! use dreamvm_logging::{init, recent_events, Format};
//!
//! // Idempotent: returns false if an embedder already installed a subscriber.
//! init(Format::Text, "info");
//!
//! // After OTP code logs, the current VM's ring holds the rendered events.
//! let _recent = recent_events();
//! ```
//!
//! # Background: the logger and ring model
//!
//! OTP's `logger` dispatches each allowed event to its registered handlers.
//! DREAM does not replace that machinery: it registers `dreamvm_log_handler`
//! alongside OTP's own `default` handler, so the BEAM-side chain (filters,
//! formatters, `logger_std_h`) keeps running unchanged. The DREAM handler
//! forwards each event into the owning VM's [`Backend`], which renders the
//! message to text, appends it to a bounded [`ring::RingBuffer`], fans it out
//! to any registered Rust [`LogHandler`]s, and emits a `tracing` event with
//! the original OTP severity preserved as the `otp.level` field. The ring is
//! what a crash dump reads back so the operator sees the last events before a
//! fault.
//!
//! Rust code that uses the `log` facade can join the same path through
//! [`DreamLogBridge`]; installing it is explicit because a Rust process allows
//! only one global `log` logger.
//!
//! # Main entry points
//!
//! - [`Backend`] holds the per-VM ring, level thresholds, and Rust handler
//!   registry; [`backend::emit`] and [`recent_events`] drive the current VM's
//!   backend.
//! - [`init`] / [`init_with_target`] install an idempotent default `tracing`
//!   subscriber (text or JSON, stderr or file, optional size rotation).
//! - [`DreamLogBridge`] adapts the Rust `log` facade onto a VM backend.
//! - [`Level`] / [`Threshold`] model OTP's eight severities and the `allow/2`
//!   gate.
//! - [`DREAMVM_LOG_HANDLER_BEAM`] is the embedded handler module the boot
//!   preamble registers with OTP's `logger`.
//! - The [`crashdump`] module provides the versioned CBOR model, the OTP-shaped
//!   text encoder, and the JSON view `dreamvm crashdump` prints.
//!
//! # Related crates
//!
//! - `dreamvm-cli` is the composition root that calls [`init_with_target`],
//!   installs the log bridge, and writes crash dumps.
//! - `dreamvm-config` resolves the `[logging]` settings (`level`, `file`,
//!   rotation) this crate consumes.
//! - `dreamvm-resources` holds the per-VM settings, including the native
//!   `error_logger:warning_map/0` mode.
//! - `erly-crashdump` and `erly-crashdump-encode` provide the OTP text-format
//!   encoder this crate maps its [`crashdump::CrashDump`] model onto.
//!
//! # Runtime stance
//!
//! Synchronous. [`Backend::emit`] runs inline on the caller's thread, so
//! registered [`LogHandler`]s must be quick and non-blocking. The crate uses no
//! async runtime. The global `tracing` subscriber and Rust `log` logger are
//! process-wide resources even when several VMs share a process, so installing
//! them is explicit and idempotent. The crate does not provide metrics,
//! OpenTelemetry export, journald transport, or a live diagnostics endpoint.
//!
//! [`ring::RingBuffer`]: crate::ring::RingBuffer

pub mod backend;
pub mod bifs;
pub mod boot_preamble;
#[doc(hidden)]
pub mod core_bifs;
pub mod crashdump;
pub mod event;
pub mod handler;
pub mod level;
pub mod log_bridge;
pub mod native_panic;
pub mod ring;
pub mod rolling;

pub use backend::{Backend, configure, recent_events, set_primary_level};
pub use bifs::{WarningMapMode, set_warning_map};
pub use boot_preamble::make_logger_preamble;
#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;
pub use crashdump::{
    CrashDump, CrashDumpError, crashdump_to_json, crashdump_to_text, emit_text, read_crashdump,
    write_crashdump,
};
pub use event::LogEvent;
pub use handler::{LogHandler, add_handler, remove_handler};
pub use level::{Level, Threshold};
pub use log_bridge::{ContextFn, DreamLogBridge, VmLogContext, install as install_log_bridge};
pub use native_panic::capture_crash_backtrace;

/// Retain the selected logging BIF providers in the final binary.
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        bifs::bif_dreamvm_internal_emit_log_event_1_shim as *const (),
        bifs::bif_error_logger_warning_map_0_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}

pub mod subscriber;
pub use subscriber::{FileTarget, Format, Rotation, init, init_with_target};

/// The DREAM OTP logger handler module (`dreamvm_log_handler.beam`), embedded
/// at build time.
///
/// Registered via `logger:add_handler(dream_ring_buffer, dreamvm_log_handler,
/// #{})` at startup. Its `log/2` callback calls
/// `dreamvm_internal:emit_log_event/1` with an ETF binary to forward events
/// into the ring buffer and the `tracing` bridge.
///
/// Source: `crates/dreamvm-logging/sources/dreamvm_log_handler.erl`, compiled
/// by `cargo xtask gen-fixtures` against the pinned OTP.
pub const DREAMVM_LOG_HANDLER_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_log_handler.beam");
