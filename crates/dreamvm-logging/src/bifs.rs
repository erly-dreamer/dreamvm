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
use std::sync::atomic::{AtomicBool, Ordering};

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

/// One-time latch for the "metadata stored but not merged into events" warning.
///
/// KNOWN DIVERGENCE (loud, not silent): OTP merges `'$logger_metadata$'` from
/// the per-process dictionary into every emitted event (`logger.erl:1893`).
/// DREAM stores process metadata (above) but `do_log` does not yet read it back
/// onto the emit path. The correct fix needs the `wants_process` BIF surface to
/// thread a process handle so metadata lives in the per-process dictionary (a
/// raw thread-local read under M:N scheduling would leak one process's metadata
/// onto another's events -- worse than dropping it). Until that substrate
/// exists, this latch fires a single `tracing::warn!` the first time process
/// metadata is set or updated, so the drop is observable at runtime rather than
/// silent. See `docs/crates/dreamvm-logging.md` (Deferred).
static META_DROP_WARNED: AtomicBool = AtomicBool::new(false);

/// Emit the process-metadata-not-merged warning exactly once per VM run.
fn warn_metadata_not_merged_once() {
    if META_DROP_WARNED
        .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        tracing::warn!(
            "logger process metadata is recorded but not yet merged into emitted \
             events (e.g. Phoenix request_id correlation will be absent); pending \
             the wants_process per-process-dictionary wiring -- see \
             docs/crates/dreamvm-logging.md"
        );
    }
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
//
// CAVEAT (latent divergence, see backlog.md `Known bugs (latent)`):
// these BIFs win Phase-0 precedence over the OTP user-module body. They
// emit directly to DREAM's `backend::emit` -- which feeds the
// tracing-bridge backend + the ring buffer -- and `return ok`. They do
// NOT walk the configured OTP handler chain
// (`logger_backend:log_allowed/3` -> `call_handlers` -> each handler's
// `log/2`). At v0.5 boot this is fine: the only registered handler is
// `logger_simple_h` and the tracing bridge replaces it. Phase 4/5 may
// install real handlers (Phoenix's logger formatter, Elixir's
// `:logger_std_h`) whose `log/2` callback would silently never fire
// through this BIF path. Fix options are documented in the backlog
// entry; revisit when the empirical loop surfaces a handler that
// DREAM's tracing bridge does not subsume.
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
    warn_metadata_not_merged_once();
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
    warn_metadata_not_merged_once();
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
// logger config + handler MFAs (Elixir `Logger.App` boot path)
// ---------------------------------------------------------------------------
//
// Elixir's `Logger.App.start/2` (Elixir 1.19 `lib/logger/lib/logger/app.ex`)
// calls a handful of `:logger` config/handler functions at application start.
// Without these in the registry an `undef` crashes the Logger application on
// the Phoenix boot path. The full list it touches, in order:
//
//   logger:get_primary_config/0                  (app.ex:55)
//   logger:set_primary_config/2 (level)          (app.ex:56)
//   logger:set_primary_config/2 (metadata)       (app.ex:61, conditional)
//   logger:add_primary_filter/2                  (app.ex:65,69)
//   logger:get_handler_config/1 (:default)       (app.ex:135)
//   logger:remove_handler/1 (:default)           (app.ex:136,157)
//   logger:add_handler/3 (:default)              (app.ex:137 revert / :154)
//   logger:remove_primary_filter/1               (Logger.App.stop/1, app.ex:93)
//
// Real behaviour where it is cheap and affects the `allow/2` gate
// (set_primary_config level, update_primary_config level, add/get/remove
// handler config). Graceful `ok` no-ops where a faithful impl needs substrate
// DREAM does not run (filter funs are Erlang closures the native logger does
// not execute; the application-controller module list for set_application_level).
//
// OTP source of truth: `lib/kernel/src/logger.erl` (the function bodies cited
// per-BIF below).

/// Look up a key in a map term by its atom name, returning the value if the map
/// contains an atom key with that name.
fn map_get_atom_key<'a>(map: &'a Term, key: &str) -> Option<&'a Term> {
    let Repr::Map(pairs) = &map.0 else {
        return None;
    };
    pairs
        .iter()
        .find(|(k, _)| as_atom_str(k) == Some(key))
        .map(|(_, v)| v)
}

/// Build the OTP-shaped primary-config map for the current backend state.
///
/// OTP's `get_primary_config/0` returns a map with at least `level`,
/// `filter_default`, `filters`, and `metadata` keys (`logger.erl:1075` reads
/// the `?LOGGER_TABLE` primary entry minus `handlers`). DREAM reflects the live
/// primary level and supplies OTP's defaults for the keys it does not model as
/// dynamic state, so callers (notably Elixir, which reads `primary_config.metadata`
/// at `app.ex:61`) see a well-formed map.
fn primary_config_map() -> Term {
    let level = threshold_atom(backend::primary_level());
    pairs_to_map(vec![
        (atom("level"), level),
        (atom("filter_default"), atom("log")),
        (atom("filters"), Term::nil()),
        (atom("metadata"), empty_map()),
    ])
}

/// The atom name for a configured threshold (`debug`..`emergency` | `all` | `none`).
fn threshold_atom(t: Threshold) -> Term {
    match t {
        Threshold::None => atom("none"),
        Threshold::All => atom("all"),
        Threshold::Level(l) => atom(l.atom_name()),
    }
}

fn pairs_to_map(pairs: Vec<(Term, Term)>) -> Term {
    Term(Repr::Map(pairs))
}

/// Apply a primary-config map to the backend: if it carries a `level` key with
/// a valid threshold atom, set the primary level (the only key that feeds the
/// `allow/2` gate). Other keys (filter_default, filters, metadata) are accepted
/// and ignored. Returns `Ok(ok)` always (matching OTP's `ok | {error,_}`, where
/// a valid config returns `ok`).
fn apply_primary_config_map(config: &Term) -> Term {
    if let Some(level_term) = map_get_atom_key(config, "level")
        && let Some(t) = as_atom_str(level_term).and_then(Threshold::from_atom_name)
    {
        backend::set_primary_level(t);
    }
    atom_ok()
}

/// `logger:get_primary_config/0`. OTP source: `logger.erl:1075`.
#[dreamvm_bif_macro::bif(module = "logger", name = "get_primary_config", arity = 0, cost = 1)]
pub fn bif_logger_get_primary_config_0() -> Result<Term, Exception> {
    Ok(primary_config_map())
}

/// `logger:get_config/0` -> `#{primary, handlers, proxy, module_levels}`.
///
/// OTP source: `logger.erl:1380`. DREAM returns the live primary config plus
/// empty handler/proxy/module_levels collections in the OTP map shape (the
/// handler list is empty because DREAM's default emit path is the direct
/// `tracing` bridge, not a `?LOGGER_TABLE` handler row; registered handler ids
/// are queried via `get_handler_config/1`).
#[dreamvm_bif_macro::bif(module = "logger", name = "get_config", arity = 0, cost = 2)]
pub fn bif_logger_get_config_0() -> Result<Term, Exception> {
    Ok(pairs_to_map(vec![
        (atom("primary"), primary_config_map()),
        (atom("handlers"), Term::nil()),
        (atom("proxy"), empty_map()),
        (atom("module_levels"), Term::nil()),
    ]))
}

/// `logger:set_primary_config/2`: `(Key, Value) -> ok`.
///
/// OTP source: `logger.erl:875`. The `level` key feeds the `allow/2` gate and
/// is applied; every other key (`metadata`, `filter_default`, `filters`) is
/// accepted and recorded as a no-op (DREAM does not model those as dynamic
/// state). Elixir calls this with `:level` (app.ex:56) and `:metadata`
/// (app.ex:61).
#[dreamvm_bif_macro::bif(module = "logger", name = "set_primary_config", arity = 2, cost = 1)]
pub fn bif_logger_set_primary_config_2(key: Term, value: Term) -> Result<Term, Exception> {
    if as_atom_str(&key) == Some("level")
        && let Some(t) = as_atom_str(&value).and_then(Threshold::from_atom_name)
    {
        backend::set_primary_level(t);
    }
    Ok(atom_ok())
}

/// `logger:set_primary_config/1`: `(Config) -> ok`. Overwrites the primary
/// config. OTP source: `logger.erl:893`. DREAM applies the `level` key (the
/// gate input) and accepts the rest.
#[dreamvm_bif_macro::bif(module = "logger", name = "set_primary_config", arity = 1, cost = 1)]
pub fn bif_logger_set_primary_config_1(config: Term) -> Result<Term, Exception> {
    if !is_map(&config) {
        return Err(badarg());
    }
    Ok(apply_primary_config_map(&config))
}

/// `logger:update_primary_config/1`: merge `Config` over the existing primary
/// config. OTP source: `logger.erl:990`. DREAM applies the `level` key if
/// present (a merge that omits `level` leaves the gate threshold unchanged).
#[dreamvm_bif_macro::bif(module = "logger", name = "update_primary_config", arity = 1, cost = 1)]
pub fn bif_logger_update_primary_config_1(config: Term) -> Result<Term, Exception> {
    if !is_map(&config) {
        return Err(badarg());
    }
    Ok(apply_primary_config_map(&config))
}

/// `logger:add_primary_filter/2`: `(FilterId, Filter) -> ok`.
///
/// OTP source: `logger.erl:763`. Graceful no-op: a primary filter is an Erlang
/// `{Fun, Args}` predicate applied to every event by the OTP logger pipeline.
/// DREAM's native emit path does not run the OTP filter chain, so the filter
/// fun is not invoked; the call returns `ok` so Elixir's `Logger.App` boot
/// (which adds `:logger_process_level` and `:logger_translator` primary
/// filters, app.ex:65/69) does not hit an `undef`. Recorded as a divergence in
/// the scope doc: log-event translation/redaction those filters perform is not
/// applied. The DREAM-internal `allow/2` level gate is unaffected.
#[dreamvm_bif_macro::bif(module = "logger", name = "add_primary_filter", arity = 2, cost = 1)]
pub fn bif_logger_add_primary_filter_2(_filter_id: Term, _filter: Term) -> Result<Term, Exception> {
    Ok(atom_ok())
}

/// `logger:remove_primary_filter/1`: `(FilterId) -> ok`. OTP source:
/// `logger.erl:806`. Graceful no-op (see `add_primary_filter/2`); used by
/// `Logger.App.stop/1` (app.ex:93).
#[dreamvm_bif_macro::bif(module = "logger", name = "remove_primary_filter", arity = 1, cost = 1)]
pub fn bif_logger_remove_primary_filter_1(_filter_id: Term) -> Result<Term, Exception> {
    Ok(atom_ok())
}

/// `logger_formatter:check_config/1`: `(Config) -> ok | {error,_}`.
///
/// OTP source: `logger_formatter.erl:718` -- validates a formatter's config
/// map (chars_limit / single_line / legacy_header / depth / max_size /
/// report_cb / template / time_designator / time_offset).
///
/// DREAM's native log emit path bypasses the OTP formatter pipeline -- the
/// `tracing` bridge backend formats events directly -- so an unsupported
/// formatter config doesn't actually reach a formatter call. But
/// `logger_server:check_formatter/1` calls `Mod:check_config(Config)` on
/// every handler config set/update; without a registered
/// `logger_formatter:check_config/1` the call raises `undef`, which OTP's
/// catch wraps as `{callback_crashed, {error, undef, ...}}` and propagates
/// back to `logger:set_handler_config/3` as the gen_server reply. That
/// breaks `internal_init_logger`'s `case set_handler_config of ok -> ok;
/// {error,{not_found,simple}} -> ok end` (case_clause on the unexpected
/// shape), which was the Phase 3 iter-11 kernel-boot blocker.
///
/// Native return: always `ok`. The formatter chain is documented elsewhere
/// as a divergence; for boot correctness the validation result is what
/// matters, and the config terms we receive from OTP-shipped kernel are
/// always well-formed.
#[dreamvm_bif_macro::bif(
    module = "logger_formatter",
    name = "check_config",
    arity = 1,
    cost = 1
)]
pub fn bif_logger_formatter_check_config_1(_config: Term) -> Result<Term, Exception> {
    Ok(atom_ok())
}

/// `logger:add_handler/3`: `(HandlerId, Module, Config) -> ok | {error,_}`.
///
/// OTP source: `logger.erl:849`. DREAM records the handler id + its configured
/// level into the backend handler-config registry so `get_handler_config/1` /
/// `remove_handler/1` round-trip. The handler module's callback is not invoked
/// (the default `tracing` bridge already emits every passing event); this is the
/// documented additive substitution. The `HandlerId` must be an atom (OTP guard).
#[dreamvm_bif_macro::bif(module = "logger", name = "add_handler", arity = 3, cost = 2)]
pub fn bif_logger_add_handler_3(
    handler_id: Term,
    _module: Term,
    config: Term,
) -> Result<Term, Exception> {
    let Some(id) = as_atom_str(&handler_id) else {
        return Err(badarg());
    };
    // The handler level defaults to `all` (OTP's handler default) unless the
    // config map specifies one; this is what get_handler_config/1 reflects back.
    let level = map_get_atom_key(&config, "level")
        .and_then(as_atom_str)
        .and_then(Threshold::from_atom_name)
        .unwrap_or(Threshold::All);
    backend::register_handler_config(id, level);
    Ok(atom_ok())
}

/// `logger:remove_handler/1`: `(HandlerId) -> ok | {error,{not_found,Id}}`.
///
/// OTP source: `logger.erl:856`. Returns `ok` if a handler with that id was
/// registered, else `{error, {not_found, HandlerId}}` (matching OTP; Elixir's
/// `remove_erlang_handler` pattern-matches `:ok`, app.ex:136).
#[dreamvm_bif_macro::bif(module = "logger", name = "remove_handler", arity = 1, cost = 1)]
pub fn bif_logger_remove_handler_1(handler_id: Term) -> Result<Term, Exception> {
    let Some(id) = as_atom_str(&handler_id) else {
        return Err(badarg());
    };
    if backend::unregister_handler_config(id) {
        Ok(atom_ok())
    } else {
        Ok(not_found_error(&handler_id))
    }
}

/// `logger:get_handler_config/1`: `(HandlerId) -> {ok, Config} | {error,{not_found,Id}}`.
///
/// OTP source: `logger.erl:1084`. Returns `{ok, #{id => Id, level => Level,
/// module => logger_std_h}}` for a registered handler, reflecting the level it
/// was added at; `{error,{not_found,Id}}` otherwise.
#[dreamvm_bif_macro::bif(module = "logger", name = "get_handler_config", arity = 1, cost = 1)]
pub fn bif_logger_get_handler_config_1(handler_id: Term) -> Result<Term, Exception> {
    let Some(id) = as_atom_str(&handler_id) else {
        return Err(badarg());
    };
    match backend::handler_config(id) {
        Some(level) => {
            let config = pairs_to_map(vec![
                (atom("id"), handler_id.clone()),
                (atom("level"), threshold_atom(level)),
                (atom("module"), atom("logger_std_h")),
            ]);
            Ok(Term(Repr::Tuple(vec![atom_ok(), config])))
        }
        None => Ok(not_found_error(&handler_id)),
    }
}

/// `logger:set_application_level/2`: `(App, Level) -> ok | {error,{not_loaded,App}}`.
///
/// OTP source: `logger.erl:1232` -- it resolves `application:get_key(App,
/// modules)` then calls `set_module_level/2` on each. DREAM does not run the
/// application controller's module index here, so it cannot enumerate an app's
/// modules; it returns `{error, {not_loaded, App}}` (OTP's own answer when the
/// app's module list is unavailable) rather than silently claiming success.
/// This is honest: it does not pretend to have set per-module levels it could
/// not resolve. Per-module gating via `logger:set_module_level/2` (which DREAM
/// implements for real) is unaffected.
#[dreamvm_bif_macro::bif(module = "logger", name = "set_application_level", arity = 2, cost = 1)]
pub fn bif_logger_set_application_level_2(app: Term, level: Term) -> Result<Term, Exception> {
    // Validate the level argument (OTP would badarg an invalid level via the
    // downstream set_module_level guard).
    if as_atom_str(&level)
        .and_then(Threshold::from_atom_name)
        .is_none()
    {
        return Err(badarg());
    }
    Ok(Term(Repr::Tuple(vec![
        atom("error"),
        Term(Repr::Tuple(vec![atom("not_loaded"), app])),
    ])))
}

/// Build `{error, {not_found, Id}}`.
fn not_found_error(id: &Term) -> Term {
    Term(Repr::Tuple(vec![
        atom("error"),
        Term(Repr::Tuple(vec![atom("not_found"), id.clone()])),
    ]))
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

/// `error_logger:add_report_handler/1`: `(Module) -> ok`.
///
/// OTP source: `error_logger.erl:776` -> `add_report_handler(Module, [])`.
/// In OTP this adds `error_logger` as a `logger` handler and registers
/// `Module` as a `gen_event` handler on the `error_logger` event manager.
/// DREAM registers the module name into the backend handler-config registry
/// (at `info` level, OTP's `error_logger` handler default, `error_logger.erl:799`)
/// so the call succeeds and the handler id round-trips. The legacy
/// `{error_report, ...}` gen_event callback is not driven -- the SASL report
/// path already flows through the same emit pipeline. Documented divergence.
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

/// `error_logger:add_report_handler/2`: `(Module, Args) -> ok`. OTP source:
/// `error_logger.erl:798`. `Args` is the gen_event init arg, irrelevant to
/// DREAM's substitution; behaves as `add_report_handler/1`.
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
