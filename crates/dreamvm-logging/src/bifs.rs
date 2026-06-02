//! The `dream_internal` native BIF surface for the logging backend.
//!
//! ## DREAM is a handler, not the BIF backend
//!
//! Option (a) from `docs/process/backlog.md` (*Known bugs -- latent*): the
//! native `logger:*` BIF intercepts that previously short-circuited OTP's
//! handler chain are removed. `logger.beam` now runs its full body, walking
//! every registered handler's `log/2` callback.
//!
//! DREAM installs itself as a handler (`dream_ring_buffer`, module
//! `dream_log_handler`) at daemon startup. The handler's `log/2` callback
//! calls `dream_internal:emit_log_event/1` (this module), which bridges the
//! event into DREAM's ring buffer + `tracing` bridge via `backend::emit`.
//!
//! This ensures:
//! - User-installed handlers (Phoenix `LoggerJSON.Formatters.Basic`,
//!   Elixir `:logger_std_h`, etc.) fire normally through the OTP chain.
//! - DREAM's ring buffer + crashdump path still receive every event.
//!
//! ## What stays here
//!
//! - `dream_internal:emit_log_event/1`: the only chain-side BIF; called by
//!   `dream_log_handler:log/2` to bridge events into `backend::emit`.
//! - `error_logger:get_format_depth/0`: pure accessor; called by
//!   `proc_lib:crash_report` in non-OTP-path contexts.
//! - `error_logger:limit_term/1`: pure accessor; called by `proc_lib` alongside
//!   `get_format_depth/0`.
//! - `error_logger:*_report/{1,2}`, `*_msg/{1,2}`, `format/2`,
//!   `add_report_handler/{1,2}`: legacy SASL shims; called by OTP behaviours
//!   that have not yet been updated to use `logger:log` directly.
//!
//! All `logger:*` chain-bypassing BIFs (log/2,3,4; macro_log/3,4,5; the 8 level
//! entry points) are removed. OTP's `logger.beam` handles those surfaces.
//! `Vm::run_scheduled` calls `Scheduler::init_otp_logger_ets` so the logger ETS
//! table exists when `logger.beam`'s `log_allowed` runs even without a live
//! `logger_server` gen_server (e.g., the gen_server / supervisor unit tests).
//!
//! OTP source of truth: `lib/kernel/src/logger.erl` (the log event shape),
//! `lib/kernel/src/logger_backend.erl` (the `Module:log/2` callback shape).

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

use crate::backend;
use crate::event::render_report;
use crate::event::{LogEvent, flatten_meta, render_msg};
use crate::level::{Level, Threshold};
use crate::report::{ReportKind, frame};

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

fn atom_ok() -> Term {
    Term::atom(Atom::from_utf8(b"ok").expect("static atom"))
}

fn as_atom_str(t: &Term) -> Option<&str> {
    match &t.0 {
        Repr::Atom(a) => Some(a.atom().as_str()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// dream_internal:emit_log_event/1
// ---------------------------------------------------------------------------
//
// Called by `dream_log_handler:log/2` (the DREAM OTP logger handler) with
// the OTP log-event map: `#{level => Level, msg => Msg, meta => Meta}`.
//
// This is the primary chain-side BIF. Everything that was a chain-bypassing
// BIF before option (a) is now handled by OTP's `logger.beam`.
//
// OTP log-event shape (`logger.erl:log_allowed/4`):
//   LogEvent = #{level := Level,
//                msg   := {string, Str}
//                       | {report, Report}
//                       | {Format :: atom()|string(), Args :: [term()]},
//                meta  := Meta :: #{atom() => term()}}

/// `dream_internal:emit_log_event/1`: bridge an OTP log-event map into DREAM's
/// ring buffer + `tracing` bridge.
///
/// Called by `dream_log_handler:log/2` -- the `logger_backend` callback. The
/// event has already passed the OTP primary-level and handler-level filters.
#[dreamvm_bif_macro::bif(
    module = "dream_internal",
    name = "emit_log_event",
    arity = 1,
    cost = 2
)]
pub fn bif_dream_internal_emit_log_event_1(log_event: Term) -> Result<Term, Exception> {
    let Repr::Map(pairs) = &log_event.0 else {
        return Ok(atom_ok());
    };

    let level = pairs
        .iter()
        .find(|(k, _)| as_atom_str(k) == Some("level"))
        .and_then(|(_, v)| as_atom_str(v))
        .and_then(Level::from_atom_name);

    let Some(level) = level else {
        return Ok(atom_ok());
    };

    let msg = pairs
        .iter()
        .find(|(k, _)| as_atom_str(k) == Some("msg"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(Term::nil);

    let meta = pairs
        .iter()
        .find(|(k, _)| as_atom_str(k) == Some("meta"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| Term(Repr::Map(Vec::new())));

    let message = render_msg(&msg);
    let meta_pairs = flatten_meta(&meta);
    backend::emit(LogEvent::new(level, message, meta_pairs));
    Ok(atom_ok())
}

// ---------------------------------------------------------------------------
// error_logger:get_format_depth/0  -- pure accessor, stays as a BIF
// ---------------------------------------------------------------------------
//
// Called by `proc_lib:crash_report/4` to determine output depth. Must be a
// BIF because `proc_lib.beam` calls it in contexts where `error_logger.beam`
// may not be loaded (e.g., the g4/g1d supervisor tests without a full OTP
// code path).

/// `error_logger:get_format_depth/0` -> `unlimited`.
///
/// OTP source: `error_logger.erl` `get_format_depth/0`.
#[dreamvm_bif_macro::bif(
    module = "error_logger",
    name = "get_format_depth",
    arity = 0,
    cost = 1
)]
pub fn bif_error_logger_get_format_depth_0() -> Result<Term, Exception> {
    Ok(Term::atom(
        Atom::from_utf8(b"unlimited").expect("static atom"),
    ))
}

/// `error_logger:limit_term/1` -> `Term` (identity when depth is unlimited).
///
/// OTP source: `error_logger.erl:limit_term/1`. DREAM always returns `unlimited`
/// from `get_format_depth/0`, so depth truncation is never applied.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "limit_term", arity = 1, cost = 1)]
pub fn bif_error_logger_limit_term_1(term: Term) -> Result<Term, Exception> {
    Ok(term)
}

// ---------------------------------------------------------------------------
// error_logger:* legacy SASL shims
// ---------------------------------------------------------------------------
//
// These cover the legacy OTP report/msg API used by `gen_server`/`supervisor`
// crash and progress reports. They do NOT go through the OTP handler chain
// (they emit directly to `backend::emit`). The full chain path is via
// `logger.beam` -> `logger_backend` -> `dream_log_handler:log/2` ->
// `emit_log_event/1`. The legacy shims here are for completeness / backwards
// compat in non-OTP-path test environments.

fn error_logger_report(kind: ReportKind, report: &Term) -> Term {
    let level = kind.level();
    if !backend::allow(level, None) {
        return atom_ok();
    }
    let body = render_report(report);
    backend::emit(LogEvent::new(level, frame(kind, &body), Vec::new()));
    atom_ok()
}

fn error_logger_msg(kind: ReportKind, format: &Term, args: &Term) -> Term {
    let level = kind.level();
    if !backend::allow(level, None) {
        return atom_ok();
    }
    let msg = Term(Repr::Tuple(vec![format.clone(), args.clone()]));
    let body = render_msg(&msg);
    backend::emit(LogEvent::new(level, frame(kind, &body), Vec::new()));
    atom_ok()
}

/// `error_logger:error_report/1`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "error_report", arity = 1, cost = 2)]
pub fn bif_error_logger_error_report_1(report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Error, &report))
}

/// `error_logger:error_report/2`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "error_report", arity = 2, cost = 2)]
pub fn bif_error_logger_error_report_2(_type: Term, report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Error, &report))
}

/// `error_logger:warning_report/1`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_report", arity = 1, cost = 2)]
pub fn bif_error_logger_warning_report_1(report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Warning, &report))
}

/// `error_logger:warning_report/2`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_report", arity = 2, cost = 2)]
pub fn bif_error_logger_warning_report_2(_type: Term, report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Warning, &report))
}

/// `error_logger:info_report/1`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "info_report", arity = 1, cost = 2)]
pub fn bif_error_logger_info_report_1(report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Info, &report))
}

/// `error_logger:info_report/2`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "info_report", arity = 2, cost = 2)]
pub fn bif_error_logger_info_report_2(_type: Term, report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Info, &report))
}

/// `error_logger:error_msg/1`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "error_msg", arity = 1, cost = 2)]
pub fn bif_error_logger_error_msg_1(format: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Error, &format, &Term::nil()))
}

/// `error_logger:error_msg/2`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "error_msg", arity = 2, cost = 2)]
pub fn bif_error_logger_error_msg_2(format: Term, arglist: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Error, &format, &arglist))
}

/// `error_logger:format/2`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "format", arity = 2, cost = 2)]
pub fn bif_error_logger_format_2(format: Term, arglist: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Error, &format, &arglist))
}

/// `error_logger:warning_msg/1`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_msg", arity = 1, cost = 2)]
pub fn bif_error_logger_warning_msg_1(format: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Warning, &format, &Term::nil()))
}

/// `error_logger:warning_msg/2`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_msg", arity = 2, cost = 2)]
pub fn bif_error_logger_warning_msg_2(format: Term, arglist: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Warning, &format, &arglist))
}

/// `error_logger:info_msg/1`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "info_msg", arity = 1, cost = 2)]
pub fn bif_error_logger_info_msg_1(format: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Info, &format, &Term::nil()))
}

/// `error_logger:info_msg/2`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "info_msg", arity = 2, cost = 2)]
pub fn bif_error_logger_info_msg_2(format: Term, arglist: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Info, &format, &arglist))
}

/// `error_logger:add_report_handler/1`.
#[dreamvm_bif_macro::bif(
    module = "error_logger",
    name = "add_report_handler",
    arity = 1,
    cost = 2
)]
pub fn bif_error_logger_add_report_handler_1(module: Term) -> Result<Term, Exception> {
    if let Some(id) = as_atom_str(&module) {
        backend::register_handler_config(id, Threshold::Level(Level::Info));
    }
    Ok(atom_ok())
}

/// `error_logger:add_report_handler/2`.
#[dreamvm_bif_macro::bif(
    module = "error_logger",
    name = "add_report_handler",
    arity = 2,
    cost = 2
)]
pub fn bif_error_logger_add_report_handler_2(module: Term, _args: Term) -> Result<Term, Exception> {
    if let Some(id) = as_atom_str(&module) {
        backend::register_handler_config(id, Threshold::Level(Level::Info));
    }
    Ok(atom_ok())
}
