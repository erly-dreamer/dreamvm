//! The native `:logger` / `error_logger` BIF surface.
//!
//! ## Native BIFs, not a loaded Erlang module
//!
//! B3 implements the `logger` / `error_logger` surface as **native DREAM
//! BIFs** rather than loading OTP's `logger.beam` / `error_logger.beam`. The
//! scope doc left this open; the native choice is right here because:
//!
//! - OTP's `logger` is a `logger_server` `gen_server` plus a `persistent_term`
//!   config cache plus `logger_config`/`logger_olp`/`logger_h_common` -- a
//!   large module graph whose entire job is filter + dispatch + config. DREAM
//!   already owns the filter (`backend::allow`), the config (`backend`), and
//!   the dispatch (`backend::emit` + `handler`). Loading OTP's modules on top
//!   would duplicate that machinery and require `persistent_term`, `ets`, and a
//!   live `logger_server` process just to reach the same observable behaviour.
//! - The observable API is what matters for BEAM-compat: the level entry
//!   points, `log/2,3,4`, `allow/2`, `macro_log/*`, `set_module_level/2`, the
//!   process-metadata trio, and `format_report/1` all return the same values
//!   and produce the same emitted events as OTP. The internal implementation is
//!   a documented, additive DREAM substitution (the same posture as the other
//!   native BIF crates).
//!
//! Each BIF is a `#[bif]` (ADR 0003). The bodies reach the global backend
//! (`crate::backend`) for the filter + config + ring buffer, exactly as OTP's
//! bodies reach the `persistent_term` cache.
//!
//! OTP source of truth: `lib/kernel/src/logger.erl` (the API surface and the
//! `do_log` / `log/2,3,4` clause logic), `lib/kernel/src/error_logger.erl`
//! (the legacy report shims and their level mapping).

use std::cell::RefCell;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

use crate::backend;
use crate::event::{LogEvent, flatten_meta, render_msg, render_report};
use crate::level::{Level, Threshold};
use crate::report::{ReportKind, frame};

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("static atom name is valid utf8"))
}

fn atom_ok() -> Term {
    atom("ok")
}

fn atom_bool(b: bool) -> Term {
    atom(if b { "true" } else { "false" })
}

/// `badarg` as a thrown `error:badarg` exception. The logger API raises
/// `badarg` from a handful of guards (e.g. non-map process metadata); this is
/// the no-interner construction matching the rest of the BIF surface.
fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

/// Extract an atom's string content, if the term is an atom.
fn as_atom_str(t: &Term) -> Option<&str> {
    match &t.0 {
        Repr::Atom(a) => Some(a.atom().as_str()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Process metadata (thread-local)
// ---------------------------------------------------------------------------
//
// OTP stores logger process metadata in the process dictionary under
// `?LOGGER_META_KEY` (`logger.erl` `set_process_metadata/1`). DREAM's BIF
// function-pointer type carries no process handle, so the metadata is held in
// a thread-local: a DREAM process runs on one scheduler thread at a time, so
// reads/writes within a single logical operation see a consistent value. This
// is a documented approximation -- metadata does not survive a process being
// rescheduled onto a different thread mid-operation, which logger metadata in
// practice never relies on (it is set once near process start). The seam to a
// true per-process store is the process dictionary in `dreamvm-process`, wired
// when a consumer needs cross-yield metadata persistence.

thread_local! {
    static PROCESS_META: RefCell<Option<Term>> = const { RefCell::new(None) };
}

// ---------------------------------------------------------------------------
// Core emit helper
// ---------------------------------------------------------------------------

/// Apply the `allow/2` gate for `level` (using the `mfa`/`module` field of
/// `meta` if present), and on pass render + emit the event.
///
/// This is the shared body behind every level entry point, `log/*`, and
/// `macro_log/*`. The gate runs before `render_msg`, so a dropped event costs
/// only the gate -- matching OTP's `do_log` short-circuit (`logger.erl`).
fn do_log(level: Level, msg: &Term, meta: &Term) -> Term {
    let module = module_from_meta(meta);
    if !backend::allow(level, module.as_deref()) {
        return atom_ok();
    }
    let message = render_msg(msg);
    let meta_pairs = flatten_meta(meta);
    backend::emit(LogEvent::new(level, message, meta_pairs));
    atom_ok()
}

/// Extract the originating module from a meta map's `mfa` field
/// (`#{mfa := {Module, _, _}}`), if present. OTP's `do_log` uses this to pick
/// the per-module level (`logger.erl` `do_log(Level,Msg,#{mfa:={Module,_,_}})`).
fn module_from_meta(meta: &Term) -> Option<String> {
    let Repr::Map(pairs) = &meta.0 else {
        return None;
    };
    for (k, v) in pairs {
        if as_atom_str(k) == Some("mfa")
            && let Repr::Tuple(t) = &v.0
            && let Some(m) = t.first()
        {
            return as_atom_str(m).map(|s| s.to_string());
        }
    }
    None
}

/// Decide the `log/2` / level-fn `/1` message shape: a bare `StringOrReport`.
/// OTP `log(Level, StringOrReport)` -> `do_log(Level, StringOrReport, #{})`.
fn log_2(level: Level, string_or_report: &Term) -> Term {
    do_log(level, string_or_report, &empty_map())
}

/// Decide the `log/3` / level-fn `/2` message shape.
///
/// OTP `log/3` (`logger.erl:555`):
/// - `log(Level, StringOrReport, Metadata)` when `Metadata` is a map and
///   `StringOrReport` is not a fun -> `do_log(Level, StringOrReport, Metadata)`.
/// - otherwise `log(Level, FunOrFormat, Args)` -> `do_log(Level, {FunOrFormat,
///   Args}, #{})`.
fn log_3(level: Level, a: &Term, b: &Term) -> Term {
    if is_map(b) && !is_fun(a) {
        // (StringOrReport, Metadata)
        do_log(level, a, b)
    } else {
        // (Format, Args)
        let msg = Term(Repr::Tuple(vec![a.clone(), b.clone()]));
        do_log(level, &msg, &empty_map())
    }
}

/// `log/4` / level-fn `/3`: `(Format/Fun, Args, Metadata)`.
/// OTP `log(Level, FunOrFormat, Args, Metadata)` ->
/// `do_log(Level, {FunOrFormat, Args}, Metadata)` (`logger.erl:589`).
fn log_4(level: Level, a: &Term, b: &Term, meta: &Term) -> Term {
    let msg = Term(Repr::Tuple(vec![a.clone(), b.clone()]));
    do_log(level, &msg, meta)
}

fn empty_map() -> Term {
    Term(Repr::Map(Vec::new()))
}

fn is_map(t: &Term) -> bool {
    matches!(t.0, Repr::Map(_))
}

fn is_fun(t: &Term) -> bool {
    matches!(t.0, Repr::Fun(_))
}

// ---------------------------------------------------------------------------
// logger:allow/2  -- the hot gate
// ---------------------------------------------------------------------------

/// `logger:allow/2`: does an event at `Level` from `Module` pass the filter?
///
/// Real level-filter gate (replaces the v0.4 always-`false` stub). Returns
/// `badarg`-free `true`/`false`. OTP source: `logger.erl:596` `allow/2`.
#[dreamvm_bif_macro::bif(module = "logger", name = "allow", arity = 2, cost = 1)]
pub fn bif_logger_allow_2(level: Term, module: Term) -> Result<Term, Exception> {
    let Some(level) = as_atom_str(&level).and_then(Level::from_atom_name) else {
        // A non-level first arg cannot pass any threshold; OTP guards Module
        // is_atom and lets logger_config classify the level. Unknown level =>
        // not allowed (fail safe, no emit).
        return Ok(atom_bool(false));
    };
    let module = as_atom_str(&module).map(|s| s.to_string());
    Ok(atom_bool(backend::allow(level, module.as_deref())))
}

// ---------------------------------------------------------------------------
// logger:macro_log/3,4,5  -- the ?LOG_* macro expansion target
// ---------------------------------------------------------------------------

/// `logger:macro_log/3`: `(Location, Level, StringOrReport)`.
///
/// The `?LOG_*` macros (`logger.hrl`) expand to `macro_log`. `Location` is the
/// `#{mfa,line,file}` map captured at the call site; DREAM merges it as the
/// event metadata. OTP source: `logger.erl:604` `macro_log/3`.
#[dreamvm_bif_macro::bif(module = "logger", name = "macro_log", arity = 3, cost = 1)]
pub fn bif_logger_macro_log_3(location: Term, level: Term, msg: Term) -> Result<Term, Exception> {
    let Some(level) = as_atom_str(&level).and_then(Level::from_atom_name) else {
        return Ok(atom_ok());
    };
    // Location is the metadata for the macro forms.
    Ok(do_log(level, &msg, &location))
}

/// `logger:macro_log/4`: `(Location, Level, Format/Report, Args/Meta)`.
///
/// OTP `macro_log/4` (`logger.erl:623,626`) mirrors `log/3`'s clause split but
/// always carries `Location` as base metadata. DREAM treats arg4 as metadata
/// when it is a map (merged over location) and otherwise as format args.
#[dreamvm_bif_macro::bif(module = "logger", name = "macro_log", arity = 4, cost = 1)]
pub fn bif_logger_macro_log_4(
    location: Term,
    level: Term,
    msg: Term,
    args_or_meta: Term,
) -> Result<Term, Exception> {
    let Some(level) = as_atom_str(&level).and_then(Level::from_atom_name) else {
        return Ok(atom_ok());
    };
    if is_map(&args_or_meta) && !is_fun(&msg) {
        // (StringOrReport, Meta): meta = location merged with the given map.
        let meta = merge_maps(&location, &args_or_meta);
        Ok(do_log(level, &msg, &meta))
    } else {
        // (Format, Args): location is the metadata.
        let m = Term(Repr::Tuple(vec![msg, args_or_meta]));
        Ok(do_log(level, &m, &location))
    }
}

/// `logger:macro_log/5`: `(Location, Level, Format, Args, Meta)`.
///
/// OTP `macro_log/5` (`logger.erl:642`). DREAM merges `Location` under the
/// explicit `Meta` and emits `{Format, Args}`.
#[dreamvm_bif_macro::bif(module = "logger", name = "macro_log", arity = 5, cost = 1)]
pub fn bif_logger_macro_log_5(
    location: Term,
    level: Term,
    format: Term,
    arglist: Term,
    meta: Term,
) -> Result<Term, Exception> {
    let Some(level) = as_atom_str(&level).and_then(Level::from_atom_name) else {
        return Ok(atom_ok());
    };
    let meta = merge_maps(&location, &meta);
    let msg = Term(Repr::Tuple(vec![format, arglist]));
    Ok(do_log(level, &msg, &meta))
}

/// Merge two map terms; keys in `over` win over keys in `base`. Non-map inputs
/// are treated as empty.
fn merge_maps(base: &Term, over: &Term) -> Term {
    let mut pairs: Vec<(Term, Term)> = match &base.0 {
        Repr::Map(p) => p.clone(),
        _ => Vec::new(),
    };
    if let Repr::Map(p) = &over.0 {
        for (k, v) in p {
            if let Some(slot) = pairs.iter_mut().find(|(ek, _)| ek == k) {
                slot.1 = v.clone();
            } else {
                pairs.push((k.clone(), v.clone()));
            }
        }
    }
    Term(Repr::Map(pairs))
}

// ---------------------------------------------------------------------------
// logger:log/2,3,4
// ---------------------------------------------------------------------------

/// `logger:log/2`: `(Level, StringOrReport)`. OTP `logger.erl:526`.
#[dreamvm_bif_macro::bif(module = "logger", name = "log", arity = 2, cost = 1)]
pub fn bif_logger_log_2(level: Term, msg: Term) -> Result<Term, Exception> {
    match as_atom_str(&level).and_then(Level::from_atom_name) {
        Some(level) => Ok(log_2(level, &msg)),
        None => Ok(atom_ok()),
    }
}

/// `logger:log/3`: `(Level, StringOrReport, Meta)` | `(Level, Format, Args)`.
/// OTP `logger.erl:555-559`.
#[dreamvm_bif_macro::bif(module = "logger", name = "log", arity = 3, cost = 1)]
pub fn bif_logger_log_3(level: Term, a: Term, b: Term) -> Result<Term, Exception> {
    match as_atom_str(&level).and_then(Level::from_atom_name) {
        Some(level) => Ok(log_3(level, &a, &b)),
        None => Ok(atom_ok()),
    }
}

/// `logger:log/4`: `(Level, Format, Args, Meta)`. OTP `logger.erl:589`.
#[dreamvm_bif_macro::bif(module = "logger", name = "log", arity = 4, cost = 1)]
pub fn bif_logger_log_4(level: Term, a: Term, b: Term, meta: Term) -> Result<Term, Exception> {
    match as_atom_str(&level).and_then(Level::from_atom_name) {
        Some(level) => Ok(log_4(level, &a, &b, &meta)),
        None => Ok(atom_ok()),
    }
}

// ---------------------------------------------------------------------------
// The 8 level entry points: emergency/alert/critical/error/warning/notice/
// info/debug, each /1,/2,/3.
//
// OTP: each is `<level>(X) -> log(<level>, X)`, `<level>(A,B) -> log(<level>,
// A, B)`, `<level>(A,B,M) -> log(<level>, A, B, M)` (logger.erl:356-498).
// Written out per arity because the `#[bif]` proc-macro attribute does not
// accept `macro_rules!`-substituted `name = $name` tokens.
// ---------------------------------------------------------------------------

/// `logger:emergency/1`. OTP: `emergency(X) -> log(emergency, X)`.
#[dreamvm_bif_macro::bif(module = "logger", name = "emergency", arity = 1, cost = 1)]
pub fn bif_logger_emergency_1(msg: Term) -> Result<Term, Exception> {
    Ok(log_2(Level::Emergency, &msg))
}
/// `logger:emergency/2`.
#[dreamvm_bif_macro::bif(module = "logger", name = "emergency", arity = 2, cost = 1)]
pub fn bif_logger_emergency_2(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(log_3(Level::Emergency, &a, &b))
}
/// `logger:emergency/3`.
#[dreamvm_bif_macro::bif(module = "logger", name = "emergency", arity = 3, cost = 1)]
pub fn bif_logger_emergency_3(a: Term, b: Term, meta: Term) -> Result<Term, Exception> {
    Ok(log_4(Level::Emergency, &a, &b, &meta))
}

/// `logger:alert/1`.
#[dreamvm_bif_macro::bif(module = "logger", name = "alert", arity = 1, cost = 1)]
pub fn bif_logger_alert_1(msg: Term) -> Result<Term, Exception> {
    Ok(log_2(Level::Alert, &msg))
}
/// `logger:alert/2`.
#[dreamvm_bif_macro::bif(module = "logger", name = "alert", arity = 2, cost = 1)]
pub fn bif_logger_alert_2(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(log_3(Level::Alert, &a, &b))
}
/// `logger:alert/3`.
#[dreamvm_bif_macro::bif(module = "logger", name = "alert", arity = 3, cost = 1)]
pub fn bif_logger_alert_3(a: Term, b: Term, meta: Term) -> Result<Term, Exception> {
    Ok(log_4(Level::Alert, &a, &b, &meta))
}

/// `logger:critical/1`.
#[dreamvm_bif_macro::bif(module = "logger", name = "critical", arity = 1, cost = 1)]
pub fn bif_logger_critical_1(msg: Term) -> Result<Term, Exception> {
    Ok(log_2(Level::Critical, &msg))
}
/// `logger:critical/2`.
#[dreamvm_bif_macro::bif(module = "logger", name = "critical", arity = 2, cost = 1)]
pub fn bif_logger_critical_2(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(log_3(Level::Critical, &a, &b))
}
/// `logger:critical/3`.
#[dreamvm_bif_macro::bif(module = "logger", name = "critical", arity = 3, cost = 1)]
pub fn bif_logger_critical_3(a: Term, b: Term, meta: Term) -> Result<Term, Exception> {
    Ok(log_4(Level::Critical, &a, &b, &meta))
}

/// `logger:error/1`.
#[dreamvm_bif_macro::bif(module = "logger", name = "error", arity = 1, cost = 1)]
pub fn bif_logger_error_1(msg: Term) -> Result<Term, Exception> {
    Ok(log_2(Level::Error, &msg))
}
/// `logger:error/2`.
#[dreamvm_bif_macro::bif(module = "logger", name = "error", arity = 2, cost = 1)]
pub fn bif_logger_error_2(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(log_3(Level::Error, &a, &b))
}
/// `logger:error/3`.
#[dreamvm_bif_macro::bif(module = "logger", name = "error", arity = 3, cost = 1)]
pub fn bif_logger_error_3(a: Term, b: Term, meta: Term) -> Result<Term, Exception> {
    Ok(log_4(Level::Error, &a, &b, &meta))
}

/// `logger:warning/1`.
#[dreamvm_bif_macro::bif(module = "logger", name = "warning", arity = 1, cost = 1)]
pub fn bif_logger_warning_1(msg: Term) -> Result<Term, Exception> {
    Ok(log_2(Level::Warning, &msg))
}
/// `logger:warning/2`.
#[dreamvm_bif_macro::bif(module = "logger", name = "warning", arity = 2, cost = 1)]
pub fn bif_logger_warning_2(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(log_3(Level::Warning, &a, &b))
}
/// `logger:warning/3`.
#[dreamvm_bif_macro::bif(module = "logger", name = "warning", arity = 3, cost = 1)]
pub fn bif_logger_warning_3(a: Term, b: Term, meta: Term) -> Result<Term, Exception> {
    Ok(log_4(Level::Warning, &a, &b, &meta))
}

/// `logger:notice/1`.
#[dreamvm_bif_macro::bif(module = "logger", name = "notice", arity = 1, cost = 1)]
pub fn bif_logger_notice_1(msg: Term) -> Result<Term, Exception> {
    Ok(log_2(Level::Notice, &msg))
}
/// `logger:notice/2`.
#[dreamvm_bif_macro::bif(module = "logger", name = "notice", arity = 2, cost = 1)]
pub fn bif_logger_notice_2(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(log_3(Level::Notice, &a, &b))
}
/// `logger:notice/3`.
#[dreamvm_bif_macro::bif(module = "logger", name = "notice", arity = 3, cost = 1)]
pub fn bif_logger_notice_3(a: Term, b: Term, meta: Term) -> Result<Term, Exception> {
    Ok(log_4(Level::Notice, &a, &b, &meta))
}

/// `logger:info/1`.
#[dreamvm_bif_macro::bif(module = "logger", name = "info", arity = 1, cost = 1)]
pub fn bif_logger_info_1(msg: Term) -> Result<Term, Exception> {
    Ok(log_2(Level::Info, &msg))
}
/// `logger:info/2`.
#[dreamvm_bif_macro::bif(module = "logger", name = "info", arity = 2, cost = 1)]
pub fn bif_logger_info_2(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(log_3(Level::Info, &a, &b))
}
/// `logger:info/3`.
#[dreamvm_bif_macro::bif(module = "logger", name = "info", arity = 3, cost = 1)]
pub fn bif_logger_info_3(a: Term, b: Term, meta: Term) -> Result<Term, Exception> {
    Ok(log_4(Level::Info, &a, &b, &meta))
}

/// `logger:debug/1`.
#[dreamvm_bif_macro::bif(module = "logger", name = "debug", arity = 1, cost = 1)]
pub fn bif_logger_debug_1(msg: Term) -> Result<Term, Exception> {
    Ok(log_2(Level::Debug, &msg))
}
/// `logger:debug/2`.
#[dreamvm_bif_macro::bif(module = "logger", name = "debug", arity = 2, cost = 1)]
pub fn bif_logger_debug_2(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(log_3(Level::Debug, &a, &b))
}
/// `logger:debug/3`.
#[dreamvm_bif_macro::bif(module = "logger", name = "debug", arity = 3, cost = 1)]
pub fn bif_logger_debug_3(a: Term, b: Term, meta: Term) -> Result<Term, Exception> {
    Ok(log_4(Level::Debug, &a, &b, &meta))
}

// ---------------------------------------------------------------------------
// logger:set_module_level/2
// ---------------------------------------------------------------------------

/// `logger:set_module_level/2`: `(Module | [Module], Level) -> ok`.
///
/// OTP source: `logger.erl:1195`. DREAM accepts a single module atom or a list
/// of module atoms and records the per-module threshold consulted by the gate.
#[dreamvm_bif_macro::bif(module = "logger", name = "set_module_level", arity = 2, cost = 1)]
pub fn bif_logger_set_module_level_2(modules: Term, level: Term) -> Result<Term, Exception> {
    let Some(threshold) = as_atom_str(&level).and_then(Threshold::from_atom_name) else {
        return Err(badarg());
    };
    match &modules.0 {
        Repr::Atom(a) => {
            backend::set_module_level(a.atom().as_str(), threshold);
            Ok(atom_ok())
        }
        Repr::Cons(_) | Repr::Nil => {
            let mut cur = &modules;
            loop {
                match &cur.0 {
                    Repr::Cons(cell) => {
                        if let Some(m) = as_atom_str(&cell.0) {
                            backend::set_module_level(m, threshold);
                        } else {
                            return Err(badarg());
                        }
                        cur = &cell.1;
                    }
                    Repr::Nil => break,
                    _ => return Err(badarg()),
                }
            }
            Ok(atom_ok())
        }
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// logger process metadata
// ---------------------------------------------------------------------------

/// `logger:set_process_metadata/1`: `(Meta) -> ok` (badarg if not a map).
/// OTP source: `logger.erl:1324`.
#[dreamvm_bif_macro::bif(module = "logger", name = "set_process_metadata", arity = 1, cost = 1)]
pub fn bif_logger_set_process_metadata_1(meta: Term) -> Result<Term, Exception> {
    if !is_map(&meta) {
        return Err(badarg());
    }
    PROCESS_META.with(|m| *m.borrow_mut() = Some(meta));
    Ok(atom_ok())
}

/// `logger:get_process_metadata/0`: `() -> Meta | undefined`.
/// OTP source: `logger.erl:1361`.
#[dreamvm_bif_macro::bif(module = "logger", name = "get_process_metadata", arity = 0, cost = 1)]
pub fn bif_logger_get_process_metadata_0() -> Result<Term, Exception> {
    Ok(PROCESS_META.with(|m| m.borrow().clone().unwrap_or_else(|| atom("undefined"))))
}

/// `logger:update_process_metadata/1`: merge `Meta` over existing process
/// metadata (badarg if not a map). OTP source: `logger.erl:1346`.
#[dreamvm_bif_macro::bif(
    module = "logger",
    name = "update_process_metadata",
    arity = 1,
    cost = 1
)]
pub fn bif_logger_update_process_metadata_1(meta: Term) -> Result<Term, Exception> {
    if !is_map(&meta) {
        return Err(badarg());
    }
    PROCESS_META.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let merged = match borrow.as_ref() {
            Some(existing) => merge_maps(existing, &meta),
            None => meta,
        };
        *borrow = Some(merged);
    });
    Ok(atom_ok())
}

/// `logger:unset_process_metadata/0`. OTP source: `logger.erl` near 1361.
#[dreamvm_bif_macro::bif(
    module = "logger",
    name = "unset_process_metadata",
    arity = 0,
    cost = 1
)]
pub fn bif_logger_unset_process_metadata_0() -> Result<Term, Exception> {
    PROCESS_META.with(|m| *m.borrow_mut() = None);
    Ok(atom_ok())
}

// ---------------------------------------------------------------------------
// logger:format_report/1
// ---------------------------------------------------------------------------

/// `logger:format_report/1`: `(Report) -> {Format, Args}`.
///
/// OTP returns a `{io:format(), [term()]}` pair (`logger.erl:671`). DREAM
/// renders the report to text and returns `{"~ts", [Rendered]}` -- a faithful
/// `{Format, Args}` shape whose formatted output equals the rendered report.
/// This keeps the contract (a printable format/args pair) without DREAM
/// reproducing OTP's exact `~tp:`-column layout, which no correct program
/// pattern-matches on.
#[dreamvm_bif_macro::bif(module = "logger", name = "format_report", arity = 1, cost = 2)]
pub fn bif_logger_format_report_1(report: Term) -> Result<Term, Exception> {
    let rendered = render_report(&report);
    let args = Term(Repr::Cons(Box::new((
        Term::binary(rendered.into_bytes()),
        Term::nil(),
    ))));
    Ok(Term(Repr::Tuple(vec![Term::binary(b"~ts".to_vec()), args])))
}

// ---------------------------------------------------------------------------
// error_logger:* legacy report shims
// ---------------------------------------------------------------------------

/// Shared body for the `error_logger:*_report` shims: frame the report with the
/// SASL title for `kind`, gate at `kind.level()`, and emit.
fn error_logger_report(kind: ReportKind, report: &Term) -> Term {
    let level = kind.level();
    if !backend::allow(level, None) {
        return atom_ok();
    }
    let body = render_report(report);
    backend::emit(LogEvent::new(level, frame(kind, &body), Vec::new()));
    atom_ok()
}

/// Shared body for the `error_logger:*_msg`/`format` shims: a `{Format, Args}`
/// message framed with the SASL title.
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

/// `error_logger:error_report/1`. OTP source: `error_logger.erl:455` ->
/// `error_report(std_error, Report)` -> `logger:log(error, ...)`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "error_report", arity = 1, cost = 2)]
pub fn bif_error_logger_error_report_1(report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Error, &report))
}

/// `error_logger:error_report/2`: `(Type, Report)`. OTP source:
/// `error_logger.erl:479`. `Type` selects the legacy event tag; it does not
/// change the level, so DREAM ignores it for the emit (it would only matter to
/// a legacy gen_event report handler, which observes events via the handler
/// registry).
#[dreamvm_bif_macro::bif(module = "error_logger", name = "error_report", arity = 2, cost = 2)]
pub fn bif_error_logger_error_report_2(_type: Term, report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Error, &report))
}

/// `error_logger:warning_report/1`. OTP source: `error_logger.erl:509`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_report", arity = 1, cost = 2)]
pub fn bif_error_logger_warning_report_1(report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Warning, &report))
}

/// `error_logger:warning_report/2`. OTP source: `error_logger.erl:535`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_report", arity = 2, cost = 2)]
pub fn bif_error_logger_warning_report_2(_type: Term, report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Warning, &report))
}

/// `error_logger:info_report/1`. OTP source: `error_logger.erl:620`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "info_report", arity = 1, cost = 2)]
pub fn bif_error_logger_info_report_1(report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Info, &report))
}

/// `error_logger:info_report/2`. OTP source: `error_logger.erl:644`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "info_report", arity = 2, cost = 2)]
pub fn bif_error_logger_info_report_2(_type: Term, report: Term) -> Result<Term, Exception> {
    Ok(error_logger_report(ReportKind::Info, &report))
}

/// `error_logger:error_msg/1`: `(Format)` with no args. OTP source:
/// `error_logger.erl:367`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "error_msg", arity = 1, cost = 2)]
pub fn bif_error_logger_error_msg_1(format: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Error, &format, &Term::nil()))
}

/// `error_logger:error_msg/2`: `(Format, Args)`. OTP source:
/// `error_logger.erl:402`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "error_msg", arity = 2, cost = 2)]
pub fn bif_error_logger_error_msg_2(format: Term, arglist: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Error, &format, &arglist))
}

/// `error_logger:format/2`: alias for `error_msg/2`. OTP source:
/// `error_logger.erl:412` `format(Format, Args) -> error_msg(Format, Args)`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "format", arity = 2, cost = 2)]
pub fn bif_error_logger_format_2(format: Term, arglist: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Error, &format, &arglist))
}

/// `error_logger:warning_msg/1`. OTP source: `error_logger.erl:551`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_msg", arity = 1, cost = 2)]
pub fn bif_error_logger_warning_msg_1(format: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Warning, &format, &Term::nil()))
}

/// `error_logger:warning_msg/2`. OTP source: `error_logger.erl:578`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_msg", arity = 2, cost = 2)]
pub fn bif_error_logger_warning_msg_2(format: Term, arglist: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Warning, &format, &arglist))
}

/// `error_logger:info_msg/1`. OTP source: `error_logger.erl:659`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "info_msg", arity = 1, cost = 2)]
pub fn bif_error_logger_info_msg_1(format: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Info, &format, &Term::nil()))
}

/// `error_logger:info_msg/2`. OTP source: `error_logger.erl:694`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "info_msg", arity = 2, cost = 2)]
pub fn bif_error_logger_info_msg_2(format: Term, arglist: Term) -> Result<Term, Exception> {
    Ok(error_logger_msg(ReportKind::Info, &format, &arglist))
}

/// `error_logger:get_format_depth/0` -> `unlimited`.
///
/// Carried over from the v0.4 stub: `supervisor:format_log/1,2` calls it. With
/// the real logger pipeline the depth still defaults to `unlimited` (DREAM does
/// not truncate report terms), matching OTP when
/// `kernel.error_logger_format_depth` is unset. OTP source:
/// `error_logger.erl` `get_format_depth/0`.
#[dreamvm_bif_macro::bif(
    module = "error_logger",
    name = "get_format_depth",
    arity = 0,
    cost = 1
)]
pub fn bif_error_logger_get_format_depth_0() -> Result<Term, Exception> {
    Ok(atom("unlimited"))
}
