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
//! - `error_logger:limit_term/1`: depth-limits a report term to the configured
//!   `error_logger_format_depth`; called by `proc_lib` alongside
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
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::backend;
use crate::event::{LogEvent, flatten_meta, render_msg};
use crate::level::Level;

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

fn atom_ok() -> Term {
    Term::atom(Atom::from_utf8(b"ok").expect("static atom"))
}

fn as_atom_str(t: &Term) -> Option<&str> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str()),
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
///
/// stability: internal -- the logger-backend bridge, called only by the
/// first-party `dream_log_handler` shim. Not an author-facing verb. NOTE: the
/// module name predates the `dreamvm` naming law (increment A0 renamed only
/// `dream_mod.rs`); the rename rides `known-issues.md`.
#[dreamvm_bif_macro::bif(
    module = "dream_internal",
    name = "emit_log_event",
    arity = 1,
    cost = 2
)]
pub fn bif_dream_internal_emit_log_event_1(log_event: Term) -> Result<Term, Exception> {
    // Extract map pairs from either representation (small SortedMap or large HamtMap).
    let pairs_owned: Option<std::borrow::Cow<'_, [(dreamvm_term::Term, dreamvm_term::Term)]>> =
        match log_event.view() {
            ReprView::Map(sm) => Some(std::borrow::Cow::Borrowed(sm.as_slice())),
            ReprView::HamtMap(hamt) => {
                let mut v: Vec<(dreamvm_term::Term, dreamvm_term::Term)> =
                    hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                v.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
                Some(std::borrow::Cow::Owned(v))
            }
            _ => None,
        };
    let Some(pairs) = pairs_owned else {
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
        .unwrap_or_else(|| Term::map_from_pairs(vec![]));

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

/// `error_logger:get_format_depth/0` -> `unlimited | pos_integer()`.
///
/// Reads the `error_logger_format_depth` kernel-env value from the
/// process-global backend (seeded at boot by the CLI after consuming
/// `sys.config`).  Applies OTP's exact clamp: when the env value is an
/// integer, return `max(10, Depth)`; when absent or non-integer, return the
/// atom `unlimited`.
///
/// OTP source: `lib/kernel/src/error_logger.erl:get_format_depth/0`:
/// ```erlang
/// get_format_depth() ->
///     case application:get_env(kernel, error_logger_format_depth, unlimited) of
///         Depth when is_integer(Depth) -> max(10, Depth);
///         unlimited -> unlimited
///     end.
/// ```
///
/// DREAM reads from `backend::format_depth()` rather than `application:get_env`
/// directly because the `BifFn` calling convention carries no ETS / process
/// handle.  The boot path (CLI) pushes the kernel-env value into the backend
/// singleton immediately after seeding `sys.config`, so the BIF sees the live
/// value for any user configuration and `unlimited` before the env is set
/// (the OTP default).
#[dreamvm_bif_macro::bif(
    module = "error_logger",
    name = "get_format_depth",
    arity = 0,
    cost = 1
)]
pub fn bif_error_logger_get_format_depth_0() -> Result<Term, Exception> {
    match effective_format_depth() {
        Some(depth) => Ok(Term::int(depth)),
        None => Ok(Term::atom(
            Atom::from_utf8(b"unlimited").expect("static atom"),
        )),
    }
}

/// The configured format depth after OTP's `max(10, Depth)` clamp, or `None`
/// for `unlimited`.
///
/// Mirrors `error_logger.erl:get_format_depth/0` exactly:
///
/// ```erlang
/// get_format_depth() ->
///     case application:get_env(kernel, error_logger_format_depth, unlimited) of
///         Depth when is_integer(Depth) -> max(10, Depth);
///         unlimited -> unlimited
///     end.
/// ```
///
/// The env value is read from [`crate::backend::format_depth`], seeded at boot
/// from `sys.config`.  See [`bif_error_logger_get_format_depth_0`] for why the
/// BIF cannot reach `application:get_env` live (the `BifFn` calling convention
/// carries no ETS / process handle; the live env lives in the `ac_tab` ETS
/// table reached only from the interp/process layer).
fn effective_format_depth() -> Option<i64> {
    // OTP clamp: max(10, Depth). Absent / non-integer env -> unlimited (`None`).
    crate::backend::format_depth().map(|d| d.max(10))
}

/// `error_logger:limit_term/1` -> `Term`.
///
/// Depth-limits `Term` to the configured `error_logger_format_depth`, replacing
/// structure below the depth with the atom `'...'` exactly like OTP so a
/// configured-depth crash report byte-matches C BEAM's truncated output.
///
/// OTP source: `error_logger.erl:limit_term/1`:
///
/// ```erlang
/// limit_term(Term) ->
///     case get_format_depth() of
///         unlimited -> Term;
///         D -> io_lib:limit_term(Term, D)
///     end.
/// ```
///
/// [`limit::limit_term`] is a faithful port of `io_lib:limit_term/2`
/// (`lib/stdlib/src/io_lib.erl`): the `test_limit` fast-path (return the term
/// unchanged when nothing needs truncating) plus the `limit` rewrite. When the
/// depth is `unlimited` (the OTP default) this is identity.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "limit_term", arity = 1, cost = 1)]
pub fn bif_error_logger_limit_term_1(term: Term) -> Result<Term, Exception> {
    match effective_format_depth() {
        None => Ok(term),
        Some(depth) => Ok(limit::limit_term(term, depth)),
    }
}

/// A faithful port of `io_lib:limit_term/2` and its helpers
/// (`lib/stdlib/src/io_lib.erl`, OTP 29).
///
/// The intent (quoting the OTP source) is "to mimic the depth limitation of
/// `io_lib:write()` and `io_lib_pretty:print()`. The leaves (`'...'`) should
/// never be seen when printed with the same depth. Bitstrings are never
/// truncated."
///
/// `limit_term/2` first runs `test_limit` (a cheap walk that throws the moment
/// truncation would be needed); if nothing needs limiting the original term is
/// returned untouched, otherwise `limit` rewrites the term with `'...'` leaves.
/// Porting both arms -- rather than always rewriting -- matters because `limit`
/// and `test_limit` disagree about maps (`limit` applies one uniform depth to
/// every association value while `test_limit` decrements per association), so
/// only the two-phase form reproduces OTP's result for every input.
mod limit {
    use dreamvm_term::{ReprView, Term};
    use erly_symbols::Atom;

    /// The `'...'` truncation leaf.
    fn dots() -> Term {
        Term::atom(Atom::from_utf8(b"...").expect("static atom"))
    }

    /// `io_lib:limit_term(Term, Depth)`.
    ///
    /// ```erlang
    /// limit_term(Term, Depth) when is_integer(Depth), Depth >= -1 ->
    ///     try test_limit(Term, Depth) of
    ///         ok -> Term
    ///     catch
    ///         throw:limit -> limit(Term, Depth)
    ///     end.
    /// ```
    pub fn limit_term(term: Term, depth: i64) -> Term {
        if test_limit(&term, depth) {
            term
        } else {
            limit(&term, depth)
        }
    }

    /// `limit(Term, D)`. Returns the depth-limited rewrite.
    fn limit(term: &Term, d: i64) -> Term {
        if d == 0 {
            return dots();
        }
        match term.view() {
            // limit([H|T]=L, D)
            ReprView::Cons(head, tail) => {
                if d == 1 {
                    // ['...']
                    Term::cons(dots(), Term::nil())
                } else if printable_list(term) {
                    term.clone()
                } else {
                    Term::cons(limit(head, d - 1), limit_tail(tail, d - 1))
                }
            }
            // limit(Term, D) when is_map(Term)
            ReprView::Map(_) | ReprView::HamtMap(_) => limit_map(term, d),
            // limit({}=T, _D) -> T ; limit(T, D) when is_tuple(T)
            ReprView::Tuple(elems) => {
                if elems.is_empty() {
                    term.clone()
                } else if d == 1 {
                    // {'...'}
                    Term::tuple(vec![dots()])
                } else {
                    let mut out = Vec::with_capacity(elems.len());
                    out.push(limit(&elems[0], d - 1));
                    limit_tuple(elems, 1, d - 1, &mut out);
                    Term::tuple(out)
                }
            }
            // limit(<<_/bitstring>>=Term, D) -> keeps all bytes.
            // limit(Term, _D) -> Term  (atoms, numbers, pids, nil, ...).
            _ => term.clone(),
        }
    }

    /// `limit_tail(T, D)`.
    ///
    /// ```erlang
    /// limit_tail([], _D) -> [];
    /// limit_tail(_, 1) -> ['...'];
    /// limit_tail([H|T], D) -> [limit(H, D-1)|limit_tail(T, D-1)];
    /// limit_tail(Other, D) -> limit(Other, D-1).
    /// ```
    fn limit_tail(tail: &Term, d: i64) -> Term {
        match tail.view() {
            ReprView::Nil => Term::nil(),
            _ if d == 1 => Term::cons(dots(), Term::nil()),
            ReprView::Cons(head, next) => Term::cons(limit(head, d - 1), limit_tail(next, d - 1)),
            // Improper tail (non-list, non-nil).
            _ => limit(tail, d - 1),
        }
    }

    /// `limit_tuple(T, I, D)` -- the elements after the first, appended to `out`.
    ///
    /// ```erlang
    /// limit_tuple(T, I, _D) when I > tuple_size(T) -> [];
    /// limit_tuple(_, _I, 1) -> ['...'];
    /// limit_tuple(T, I, D) -> [limit(element(I, T), D-1)|limit_tuple(T, I+1, D-1)].
    /// ```
    ///
    /// `i` is the 0-based index of the next element to consider (OTP's 1-based
    /// `I` starts at 2 for the second element).
    fn limit_tuple(elems: &[Term], i: usize, d: i64, out: &mut Vec<Term>) {
        if i >= elems.len() {
            return;
        }
        if d == 1 {
            out.push(dots());
            return;
        }
        out.push(limit(&elems[i], d - 1));
        limit_tuple(elems, i + 1, d - 1, out);
    }

    /// `limit_map(Map, D)`.
    ///
    /// ```erlang
    /// limit_map(Map, D) -> limit_map_body(maps:iterator(Map), D + 1, D, []).
    /// limit_map_body(_I, 0, _D0, Acc) -> maps:from_list(Acc);
    /// limit_map_body(I, D, D0, Acc) ->
    ///     case maps:next(I) of
    ///         {K, V, NextI} -> limit_map_body(NextI, D-1, D0, [limit_map_assoc(K,V,D0)|Acc]);
    ///         none -> maps:from_list(Acc)
    ///     end.
    /// limit_map_assoc(K, V, D) -> {K, limit(V, D - 1)}.  %% keys kept as-is
    /// ```
    ///
    /// OTP keeps `D + 1` associations (one extra so the printed `,...` shows)
    /// and applies the same depth `D - 1` to every kept value. `maps:iterator/1`
    /// on a small (flat) map yields key-sorted order; DREAM's small map stores
    /// pairs key-sorted (`SortedMap::as_slice`), so the kept prefix matches.
    fn limit_map(term: &Term, d: i64) -> Term {
        let pairs = sorted_pairs(term);
        // D + 1 associations kept (d >= 1 here, so this is >= 2 and non-negative).
        let keep = (d + 1) as usize;
        let out: Vec<(Term, Term)> = pairs
            .iter()
            .take(keep)
            .map(|(k, v)| (k.clone(), limit(v, d - 1)))
            .collect();
        Term::map_from_pairs(out)
    }

    /// Map associations in key-sorted order, mirroring `maps:iterator/1` on a
    /// small (flat) map. Large (HAMT) maps have no ordering guarantee in OTP
    /// either; sorting is the closest deterministic stand-in.
    fn sorted_pairs(term: &Term) -> Vec<(Term, Term)> {
        match term.view() {
            ReprView::Map(sm) => sm.as_slice().to_vec(),
            ReprView::HamtMap(hamt) => {
                let mut v: Vec<(Term, Term)> =
                    hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                v.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
                v
            }
            _ => Vec::new(),
        }
    }

    /// `test_limit(Term, D)` -- returns `true` (OTP's `ok`) when the term fits
    /// within `D` and needs no truncation, `false` (OTP's `throw:limit`) when it
    /// does.
    fn test_limit(term: &Term, d: i64) -> bool {
        if d == 0 {
            return false;
        }
        match term.view() {
            ReprView::Cons(head, tail) => {
                if d == 1 {
                    printable_list(term)
                } else if printable_list(term) {
                    true
                } else {
                    test_limit(head, d - 1) && test_limit_tail(tail, d - 1)
                }
            }
            ReprView::Map(_) | ReprView::HamtMap(_) => test_limit_map(term, d),
            ReprView::Tuple(elems) => {
                if elems.is_empty() {
                    true
                } else {
                    test_limit_tuple(elems, 0, d)
                }
            }
            _ => true,
        }
    }

    /// `test_limit_tail(T, D)`.
    fn test_limit_tail(tail: &Term, d: i64) -> bool {
        match tail.view() {
            ReprView::Nil => true,
            _ if d == 1 => false,
            ReprView::Cons(head, next) => test_limit(head, d - 1) && test_limit_tail(next, d - 1),
            _ => test_limit(tail, d - 1),
        }
    }

    /// `test_limit_tuple(T, I, Sz, D)`. `i` is 0-based.
    fn test_limit_tuple(elems: &[Term], i: usize, d: i64) -> bool {
        if i >= elems.len() {
            return true;
        }
        if d == 1 {
            return false;
        }
        test_limit(&elems[i], d - 1) && test_limit_tuple(elems, i + 1, d - 1)
    }

    /// `test_limit_map(Map, D)`.
    ///
    /// ```erlang
    /// test_limit_map_body(_I, 0) -> throw(limit);
    /// test_limit_map_body(I, D) ->
    ///     case maps:next(I) of
    ///         {K, V, NextI} -> test_limit_map_assoc(K, V, D), test_limit_map_body(NextI, D-1);
    ///         none -> ok
    ///     end.
    /// test_limit_map_assoc(K, V, D) -> test_limit(K, D-1), test_limit(V, D-1).
    /// ```
    fn test_limit_map(term: &Term, d: i64) -> bool {
        let pairs = sorted_pairs(term);
        let mut d = d;
        for (k, v) in &pairs {
            if d == 0 {
                return false;
            }
            if !test_limit(k, d - 1) || !test_limit(v, d - 1) {
                return false;
            }
            d -= 1;
        }
        true
    }

    /// `printable_latin1_list/1` (the default `+pc latin1` range).
    ///
    /// A flat list of printable Latin-1 characters: each element an integer in
    /// `0x20..=0x7E` or `0xA0..=0xFF`, or one of the escapes `\b \t \n \v \f \r
    /// \e`. The empty list is printable; any improper tail or non-char element
    /// makes it non-printable.
    fn printable_list(term: &Term) -> bool {
        let mut cur = term.clone();
        loop {
            match cur.view() {
                ReprView::Nil => return true,
                ReprView::Cons(head, tail) => {
                    let ReprView::Int(c) = head.view() else {
                        return false;
                    };
                    if !is_printable_latin1(c) {
                        return false;
                    }
                    cur = tail.clone();
                }
                _ => return false,
            }
        }
    }

    fn is_printable_latin1(c: i64) -> bool {
        matches!(c, 0x20..=0x7E | 0xA0..=0xFF)
            || matches!(c, 0x08 | 0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x1B)
    }
}

/// The node-wide `error_logger` warning-map mode, set from the `+W` emulator
/// flag at node boot and read back by `error_logger:warning_map/0`. Mirrors
/// OTP's `erts_error_logger_warnings` C global (`erl_init.c`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarningMapMode {
    /// `+W w` / default -- warnings stay `warning`.
    Warning,
    /// `+W i` -- warnings are mapped to `info`.
    Info,
    /// `+W e` -- warnings are mapped to `error`.
    Error,
}

/// Process-global warning-map mode. `0` = `warning` (OTP default), `1` =
/// `info`, `2` = `error`. Set once at node boot from `+W`; default `warning`
/// matches `erts_error_logger_warnings = am_warning`.
static WARNING_MAP: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Install the `+W` warning-map mode so `error_logger:warning_map/0` reports it.
/// Called once at node boot (`configure_vm_flags`). Without a `+W` flag the
/// default (`warning`) is left untouched.
pub fn set_warning_map(mode: WarningMapMode) {
    let code = match mode {
        WarningMapMode::Warning => 0,
        WarningMapMode::Info => 1,
        WarningMapMode::Error => 2,
    };
    WARNING_MAP.store(code, std::sync::atomic::Ordering::Relaxed);
}

/// `error_logger:warning_map/0` -> `warning` | `info` | `error`.
///
/// OTP source: `lib/kernel/src/error_logger.erl:180` -- NIF stub backed by
/// `erts/emulator/beam/erl_bif_info.c:4327` (`error_logger_warning_map_0`),
/// which returns the `erts_error_logger_warnings` global; listed in
/// `erts/emulator/beam/bif.tab:471`. The global is set by the `+W <w|i|e>`
/// emulator flag (`erts/emulator/beam/erl_init.c::erl_start` `case 'W'`),
/// defaulting to `am_warning` (`erl_init.c:1352`).
///
/// DREAM threads the parsed `+W` flag into [`set_warning_map`] at node boot
/// (`configure_vm_flags`); this reads it back. With no `+W` the default is
/// `warning`.
///
/// Called by `error_logger:maybe_map_warnings/3` (`error_logger.erl:332`)
/// when a warning-level event is routed through the legacy gen_event path:
/// `+W e` makes warnings render as `error` reports, `+W i` as `info`.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_map", arity = 0, cost = 1)]
pub fn bif_error_logger_warning_map_0() -> Result<Term, Exception> {
    let name: &[u8] = match WARNING_MAP.load(std::sync::atomic::Ordering::Relaxed) {
        1 => b"info",
        2 => b"error",
        _ => b"warning",
    };
    Ok(Term::atom(Atom::from_utf8(name).expect("static atom")))
}

// ---------------------------------------------------------------------------
// error_logger:* legacy SASL surface -- DROPPED (option (a) extension).
// ---------------------------------------------------------------------------
//
// `error_logger.beam`'s body in OTP forwards every legacy entry point to
// `logger:log/3` with a `#{label => {?MODULE, _}}` metadata frame
// (`lib/kernel/src/error_logger.erl::error_report` etc.). The native
// chain-bypassing shims that used to live here emitted directly to
// `backend::emit` and silently never invoked any user-installed handler.
//
// With the logger:* intercepts already dropped (option (a)), and
// `error_logger.beam` autoloading cleanly in DREAM (proven by the
// phase3_otp_module_loadability test + the `error_logger` OTP fixture
// preloaded by `build_gen_server_vm`), letting the user-module body run is
// the BEAM-faithful path: error_logger calls -> logger:log/3 -> handler
// chain -> `dream_log_handler` + any user handler. Phoenix's `LoggerJSON`,
// Elixir's `:logger_std_h`, custom backends now see `gen_server` /
// `supervisor` crash + progress reports correctly.
//
// The pure accessors `get_format_depth/0` and `limit_term/1` stay above:
// they are not chain-bypassing -- they're called by `proc_lib:crash_report`
// to depth-limit reported terms before formatting. Native is faster and
// produces identical output.

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    // Serialise the format_depth tests -- they mutate the global backend.
    use std::sync::Mutex as DepthMutex;
    static DEPTH_SERIAL: DepthMutex<()> = DepthMutex::new(());

    /// `error_logger:get_format_depth/0` returns `unlimited` when the kernel env
    /// key `error_logger_format_depth` is unset.
    ///
    /// OTP `error_logger.erl:986-992`:
    /// ```erlang
    /// get_format_depth() ->
    ///     case application:get_env(kernel, error_logger_format_depth, unlimited) of
    ///         Depth when is_integer(Depth) -> max(10, Depth);
    ///         unlimited -> unlimited
    ///     end.
    /// ```
    #[test]
    fn get_format_depth_returns_unlimited_when_unset() {
        let _g = DEPTH_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::backend::set_format_depth(None);
        let got = bif_error_logger_get_format_depth_0_inner().expect("infallible accessor");
        match got.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "unlimited"),
            other => panic!("expected atom `unlimited`, got {other:?}"),
        }
    }

    /// `error_logger:get_format_depth/0` returns `max(10, Depth)` when the
    /// kernel env key is an integer.
    ///
    /// OTP: `max(10, Depth)` -- a depth of 10 is the minimum meaningful value.
    #[test]
    fn get_format_depth_returns_clamped_integer_when_set() {
        let _g = DEPTH_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // A value above the floor: returned as-is.
        crate::backend::set_format_depth(Some(30));
        let got = bif_error_logger_get_format_depth_0_inner().expect("infallible accessor");
        match got.view() {
            ReprView::Int(n) => assert_eq!(n, 30, "expected 30"),
            other => panic!("expected integer 30, got {other:?}"),
        }
        // A value below the OTP floor of 10: clamped to 10.
        crate::backend::set_format_depth(Some(3));
        let got2 = bif_error_logger_get_format_depth_0_inner().expect("infallible accessor");
        match got2.view() {
            ReprView::Int(n) => assert_eq!(n, 10, "expected 10 (OTP floor)"),
            other => panic!("expected integer 10, got {other:?}"),
        }
    }

    /// `error_logger:get_format_depth/0` returns `unlimited` when the boot path
    /// passes `None` (signalling a non-integer env value).
    ///
    /// OTP: the pattern match covers only `is_integer(Depth)` and the atom
    /// `unlimited` -- any other value from the env falls through to `unlimited`.
    /// The boot path normalises non-integer values to `None` before calling
    /// `set_format_depth`, so the BIF sees the correct OTP default.
    #[test]
    fn get_format_depth_returns_unlimited_for_non_integer_env() {
        let _g = DEPTH_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // Boot path: non-integer env value -> None -> unlimited.
        crate::backend::set_format_depth(None);
        let got = bif_error_logger_get_format_depth_0_inner().expect("infallible accessor");
        match got.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "unlimited"),
            other => panic!("expected atom `unlimited`, got {other:?}"),
        }
    }

    /// `error_logger:limit_term/1` is identity while the format depth is
    /// `unlimited` (the OTP default).
    ///
    /// OTP `error_logger.erl:limit_term/1`: returns the term unchanged when
    /// `get_format_depth/0` is `unlimited`, and only applies
    /// `io_lib:limit_term/2` truncation when the depth is an integer.
    #[test]
    fn limit_term_is_identity_at_unlimited_depth() {
        let _g = DEPTH_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::backend::set_format_depth(None);

        // A small atom term: identity must return the same value.
        let input = Term::atom(Atom::from_utf8(b"some_report").expect("static atom"));
        let got = bif_error_logger_limit_term_1_inner(input.clone()).expect("infallible accessor");
        assert_eq!(
            got, input,
            "limit_term/1 must be identity at unlimited depth"
        );

        // A nested structure must also pass through untouched (no truncation).
        let nested = Term::map_from_pairs(vec![(
            Term::atom(Atom::from_utf8(b"k").expect("static atom")),
            Term::nil(),
        )]);
        let got_nested =
            bif_error_logger_limit_term_1_inner(nested.clone()).expect("infallible accessor");
        assert_eq!(
            got_nested, nested,
            "nested term must pass through unchanged"
        );
    }

    // -----------------------------------------------------------------------
    // limit_term/1 truncation -- ported io_lib:limit_term/2, differential
    // fixtures pinned to OTP 29 `mise exec -- erl` output.
    // -----------------------------------------------------------------------

    fn atom(s: &str) -> Term {
        Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
    }

    /// Build a proper list from elements.
    fn list(elems: Vec<Term>) -> Term {
        elems
            .into_iter()
            .rev()
            .fold(Term::nil(), |acc, e| Term::cons(e, acc))
    }

    /// Render a term the way OTP's `~p` would for the shapes these fixtures
    /// exercise (atoms, small ints, tuples, proper lists, latin1 strings, maps
    /// with atom/int keys). Enough to assert the truncated *structure* matches
    /// the OTP oracle strings without pulling a full term printer into the test.
    fn fmt(t: &Term) -> String {
        match t.view() {
            ReprView::Int(n) => n.to_string(),
            ReprView::Atom(a) => {
                let s = a.atom().as_str();
                // Unquoted atoms start lowercase and are alnum/_; else quote.
                let unquoted = s.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                    && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if unquoted {
                    s.to_string()
                } else {
                    format!("'{s}'")
                }
            }
            ReprView::Tuple(elems) => {
                let inner: Vec<String> = elems.iter().map(fmt).collect();
                format!("{{{}}}", inner.join(","))
            }
            ReprView::Nil => "[]".to_string(),
            ReprView::Cons(_, _) => {
                // Latin1 string? print as "...".
                if let Some(s) = as_string(t) {
                    return format!("\"{s}\"");
                }
                let (elems, tail) = collect_list(t);
                let parts: Vec<String> = elems.iter().map(fmt).collect();
                match tail {
                    Some(rest) => format!("[{}|{}]", parts.join(","), fmt(&rest)),
                    None => format!("[{}]", parts.join(",")),
                }
            }
            ReprView::Map(sm) => {
                let inner: Vec<String> = sm
                    .as_slice()
                    .iter()
                    .map(|(k, v)| format!("{} => {}", fmt(k), fmt(v)))
                    .collect();
                format!("#{{{}}}", inner.join(","))
            }
            ReprView::HamtMap(hamt) => {
                let mut pairs: Vec<(Term, Term)> =
                    hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
                let inner: Vec<String> = pairs
                    .iter()
                    .map(|(k, v)| format!("{} => {}", fmt(k), fmt(v)))
                    .collect();
                format!("#{{{}}}", inner.join(","))
            }
            other => format!("{other:?}"),
        }
    }

    fn as_string(t: &Term) -> Option<String> {
        let (elems, tail) = collect_list(t);
        if tail.is_some() || elems.is_empty() {
            return None;
        }
        let mut s = String::new();
        for e in &elems {
            match e.view() {
                ReprView::Int(c @ 0x20..=0x7E) => s.push(c as u8 as char),
                _ => return None,
            }
        }
        Some(s)
    }

    fn collect_list(t: &Term) -> (Vec<Term>, Option<Term>) {
        let mut elems = Vec::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => return (elems, None),
                ReprView::Cons(h, tl) => {
                    elems.push(h.clone());
                    cur = tl.clone();
                }
                _ => return (elems, Some(cur.clone())),
            }
        }
    }

    fn limit_at(term: Term, depth: i64) -> Term {
        let _g = DEPTH_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // effective_format_depth applies max(10, _); pass the depth pre-clamped
        // so the fixture depth is exactly what limit_term uses.
        crate::backend::set_format_depth(Some(depth.max(10)));
        // ...but the fixtures below want the *raw* depth. Drive the ported
        // routine directly for depths under the OTP floor.
        super::limit::limit_term(term, depth)
    }

    /// Nested tuples/lists/maps truncate to `'...'` exactly like OTP 29.
    ///
    /// OTP 29 oracle (`io_lib:limit_term(T, 5)`):
    /// ```text
    /// {a,{b,{'...'}},[1,'...'],#{k1 => '...'}}
    /// ```
    #[test]
    fn limit_term_truncates_nested_structure_like_otp() {
        // {a, {b,{c,{d,{e,{f,g}}}}}, [1,2,[3,[4,[5,[6,[7]]]]]], #{k1=>#{k2=>#{k3=>#{k4=>deep}}}}}
        let deep_tuple = atom("g");
        let deep_tuple = Term::tuple(vec![atom("f"), deep_tuple]);
        let deep_tuple = Term::tuple(vec![atom("e"), deep_tuple]);
        let deep_tuple = Term::tuple(vec![atom("d"), deep_tuple]);
        let deep_tuple = Term::tuple(vec![atom("c"), deep_tuple]);
        let deep_tuple = Term::tuple(vec![atom("b"), deep_tuple]);

        let deep_list = list(vec![Term::int(7)]);
        let deep_list = list(vec![Term::int(6), deep_list]);
        let deep_list = list(vec![Term::int(5), deep_list]);
        let deep_list = list(vec![Term::int(4), deep_list]);
        let deep_list = list(vec![Term::int(3), deep_list]);
        let deep_list = list(vec![Term::int(1), Term::int(2), deep_list]);

        let inner = Term::map_from_pairs(vec![(atom("k4"), atom("deep"))]);
        let inner = Term::map_from_pairs(vec![(atom("k3"), inner)]);
        let inner = Term::map_from_pairs(vec![(atom("k2"), inner)]);
        let deep_map = Term::map_from_pairs(vec![(atom("k1"), inner)]);

        let t = Term::tuple(vec![atom("a"), deep_tuple, deep_list, deep_map]);

        let got = limit_at(t, 5);
        assert_eq!(fmt(&got), "{a,{b,{'...'}},[1,'...'],#{k1 => '...'}}");
    }

    /// Depth 1 collapses a non-empty list to `['...']` and a tuple to `{'...'}`.
    ///
    /// OTP 29: `io_lib:limit_term([1,2,3,4], 1)` -> `['...']`;
    /// `io_lib:limit_term({1,2,3}, 1)` -> `{'...'}`.
    #[test]
    fn limit_term_depth_one_collapses_containers() {
        let got_list = limit_at(list(vec![Term::int(1), Term::int(2), Term::int(3)]), 1);
        assert_eq!(fmt(&got_list), "['...']");

        let got_tuple = limit_at(Term::tuple(vec![Term::int(1), Term::int(2)]), 1);
        assert_eq!(fmt(&got_tuple), "{'...'}");
    }

    /// A printable latin1 string is never truncated by depth.
    ///
    /// OTP 29: `io_lib:limit_term("hello world printable", 3)` -> the string
    /// unchanged.
    #[test]
    fn limit_term_keeps_printable_strings_whole() {
        let s = "hello world printable";
        let str_term = list(s.bytes().map(|b| Term::int(b as i64)).collect());
        let got = limit_at(str_term, 3);
        assert_eq!(fmt(&got), "\"hello world printable\"");
    }

    /// An improper list within the depth budget survives unchanged.
    ///
    /// OTP 29: `io_lib:limit_term([1,2|foo], 5)` -> `[1,2|foo]`.
    #[test]
    fn limit_term_preserves_improper_list_within_depth() {
        let improper = Term::cons(Term::int(1), Term::cons(Term::int(2), atom("foo")));
        let got = limit_at(improper, 5);
        assert_eq!(fmt(&got), "[1,2|foo]");
    }

    /// A map wider than the depth keeps `D + 1` associations in key order.
    ///
    /// OTP 29: `io_lib:limit_term(#{1=>a,2=>b,3=>c,4=>d,5=>e,6=>f}, 3)` ->
    /// `#{1 => a,2 => b,3 => c,4 => d}`.
    #[test]
    fn limit_term_truncates_wide_map_by_count() {
        let m = Term::map_from_pairs(vec![
            (Term::int(1), atom("a")),
            (Term::int(2), atom("b")),
            (Term::int(3), atom("c")),
            (Term::int(4), atom("d")),
            (Term::int(5), atom("e")),
            (Term::int(6), atom("f")),
        ]);
        let got = limit_at(m, 3);
        assert_eq!(fmt(&got), "#{1 => a,2 => b,3 => c,4 => d}");
    }

    /// `unlimited` depth (`None`) leaves even a deeply nested term untouched.
    #[test]
    fn limit_term_bif_identity_when_unlimited() {
        let _g = DEPTH_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::backend::set_format_depth(None);
        let t = Term::tuple(vec![
            atom("a"),
            Term::tuple(vec![atom("b"), Term::tuple(vec![atom("c"), atom("d")])]),
        ]);
        let got = bif_error_logger_limit_term_1_inner(t.clone()).expect("infallible accessor");
        assert_eq!(got, t, "unlimited depth must be identity");
    }

    /// The BIF applies OTP's `max(10, Depth)` clamp before truncating: a term
    /// nested 12 deep is truncated at depth 10, not at the raw configured 5.
    #[test]
    fn limit_term_bif_applies_min_depth_clamp() {
        let _g = DEPTH_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::backend::set_format_depth(Some(5)); // clamps to 10

        // Build a right-nested tuple 12 levels deep: {x,{x,{x,...{x,leaf}}}}.
        let mut t = atom("leaf");
        for _ in 0..12 {
            t = Term::tuple(vec![atom("x"), t]);
        }
        let got = bif_error_logger_limit_term_1_inner(t).expect("infallible accessor");
        // At depth 10 the innermost levels collapse to {'...'}; a raw depth of 5
        // would collapse much earlier. Assert truncation happened AND that it
        // matches the depth-10 oracle rather than depth-5.
        let s = fmt(&got);
        assert!(s.contains("'...'"), "expected truncation, got {s}");
        // OTP 29: io_lib:limit_term({x,{x,...12 deep...,leaf}}, 10) collapses at
        // the 10th level (depth decrements by 2 per tuple: element slot + tail).
        let expected = "{x,{x,{x,{x,{x,'...'}}}}}";
        assert_eq!(s, expected);
    }

    fn warning_map_atom() -> String {
        match bif_error_logger_warning_map_0_inner()
            .expect("infallible accessor")
            .view()
        {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            other => panic!("expected an atom, got {other:?}"),
        }
    }

    /// `error_logger:warning_map/0` defaults to `warning` and tracks the `+W`
    /// mode threaded in via [`set_warning_map`].
    ///
    /// OTP `erl_init.c:1352` sets the default to `am_warning`; `+W <w|i|e>`
    /// (`erl_init.c` `case 'W'`) maps it to `warning`/`info`/`error`, returned
    /// by `erl_bif_info.c:4327`. Single test (shared process-global state) that
    /// restores the default so no sibling test observes a stale mode.
    #[test]
    fn warning_map_tracks_plus_w_flag() {
        assert_eq!(warning_map_atom(), "warning", "default is warning (no +W)");

        set_warning_map(WarningMapMode::Info);
        assert_eq!(warning_map_atom(), "info", "+W i -> info");

        set_warning_map(WarningMapMode::Error);
        assert_eq!(warning_map_atom(), "error", "+W e -> error");

        set_warning_map(WarningMapMode::Warning);
        assert_eq!(warning_map_atom(), "warning", "+W w -> warning");
    }
}
