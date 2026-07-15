//! Host logging and crashdumps for DREAM.
//!
//! OTP's `logger.beam` owns BEAM logging semantics and handler dispatch. DREAM
//! registers its embedded [`DREAMVM_LOG_HANDLER_BEAM`] as an additional
//! handler, which forwards standard logger events to the current VM's bounded
//! ring and the process-global `tracing` subscriber.
//!
//! [`Backend`] holds the VM-owned portion of the bridge. [`DreamLogBridge`]
//! optionally routes Rust `log` records into a selected backend; installing it
//! remains explicit because Rust permits only one global logger. [`init`] and
//! [`init_with_target`] offer an idempotent default `tracing` subscriber for
//! applications that do not install their own.
//!
//! The [`crashdump`] module provides DREAM's versioned CBOR format and an
//! OTP-shaped text encoder. See `docs/operator-observability.md` for the
//! operator-facing surface.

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
pub mod ring;
pub mod rolling;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn};

pub use backend::{Backend, configure, recent_events, set_format_depth, set_primary_level};
pub use bifs::{WarningMapMode, set_warning_map};
pub use boot_preamble::make_logger_preamble;
pub use crashdump::{
    CrashDump, CrashDumpError, crashdump_to_json, crashdump_to_text, emit_text, read_crashdump,
    write_crashdump,
};
pub use event::LogEvent;
pub use handler::{LogHandler, add_handler, remove_handler};
pub use level::{Level, Threshold};
pub use log_bridge::{ContextFn, DreamLogBridge, VmLogContext, install as install_log_bridge};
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
