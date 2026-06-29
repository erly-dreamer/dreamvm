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
    match crate::backend::format_depth() {
        Some(depth) => {
            // OTP clamp: max(10, Depth).
            Ok(Term::int(depth.max(10)))
        }
        None => Ok(Term::atom(
            Atom::from_utf8(b"unlimited").expect("static atom"),
        )),
    }
}

/// `error_logger:limit_term/1` -> `Term` (identity when depth is `unlimited`).
///
/// OTP source: `error_logger.erl:limit_term/1`. When `get_format_depth/0`
/// returns `unlimited` (the default), this is identity; when an integer depth
/// is configured, OTP would call `io_lib:limit_term/2`. DREAM returns identity
/// in all cases: `limit_term` is only a display hint for crash reports and
/// silently passing a deeper term is safe (reports may be longer, not wrong).
#[dreamvm_bif_macro::bif(module = "error_logger", name = "limit_term", arity = 1, cost = 1)]
pub fn bif_error_logger_limit_term_1(term: Term) -> Result<Term, Exception> {
    Ok(term)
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
    /// `unlimited`.
    ///
    /// OTP `error_logger.erl:964-968`: `limit_term/1` returns the term
    /// unchanged when `get_format_depth/0` is `unlimited`, and only applies
    /// `io_lib:limit_term/2` truncation when the depth is an integer. With
    /// DREAM's depth fixed at `unlimited`, `limit_term/1` is always identity.
    #[test]
    fn limit_term_is_identity_at_unlimited_depth() {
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
