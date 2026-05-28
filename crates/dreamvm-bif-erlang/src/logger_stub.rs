//! `logger:*` BIF stubs for v0.4.
//!
//! DREAM does not ship a real logger pipeline at v0.4; the supervisor and
//! gen_server error-reporting paths still call `logger:allow/2` and
//! `logger:macro_log/3,4,5` to decide whether to emit a report. Returning
//! `false` from `allow/2` short-circuits the report at the call site (per
//! `lib/kernel/include/logger.hrl` `?DO_LOG` macro), so the rest of the
//! report-formatting + dispatch never runs.
//!
//! These stubs unblock the supervisor/gen_server happy paths without
//! pulling in the full logger machinery (logger_config, persistent_term
//! caches, handler tables, ets-backed module-level cache, etc.). The full
//! logger lands at v0.5 alongside `dreamvm-logging`.
//!
//! OTP sources cited for behavioural-compat correctness:
//! - `lib/kernel/src/logger.erl` `allow/2`, `macro_log/3,4,5`
//! - `lib/kernel/include/logger.hrl` `?DO_LOG` macro

use dreamvm_error::Exception;
use dreamvm_term::Term;

#[inline]
fn atom_false() -> Term {
    use std::sync::OnceLock;
    static FALSE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = FALSE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("false is valid atom"))
        .clone();
    Term::atom(a)
}

#[inline]
fn atom_ok() -> Term {
    use std::sync::OnceLock;
    static OK: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = OK
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("ok is valid atom"))
        .clone();
    Term::atom(a)
}

/// `logger:allow/2` -- always returns `false` at v0.4.
///
/// Short-circuits the `?DO_LOG` macro's case-expression so the subsequent
/// `erlang:apply(logger, macro_log, ...)` branch is not taken. This keeps the
/// supervisor/gen_server error-reporting path bytecode-loadable without
/// requiring the full logger pipeline.
///
/// OTP source: `lib/kernel/src/logger.erl:596` -- delegates to
/// `logger_config:allow/2`. The real implementation consults a
/// persistent_term-cached per-module level integer. DREAM's stub bypasses
/// that lookup; the cost is suppressed reports, which is acceptable at v0.4.
#[dreamvm_bif_macro::bif(module = "logger", name = "allow", arity = 2, cost = 1)]
pub fn bif_logger_allow_2(_level: Term, _module: Term) -> Result<Term, Exception> {
    Ok(atom_false())
}

/// `logger:macro_log/3` -- v0.4 no-op stub.
///
/// Called from `?DO_LOG` only when `logger:allow/2` returns `true`. Our
/// `allow/2` returns `false`, so this stub should be unreachable from the
/// hrl macro path. It is registered defensively for direct callers.
#[dreamvm_bif_macro::bif(module = "logger", name = "macro_log", arity = 3, cost = 1)]
pub fn bif_logger_macro_log_3(
    _location: Term,
    _level: Term,
    _msg: Term,
) -> Result<Term, Exception> {
    Ok(atom_ok())
}

/// `logger:macro_log/4` -- v0.4 no-op stub.
#[dreamvm_bif_macro::bif(module = "logger", name = "macro_log", arity = 4, cost = 1)]
pub fn bif_logger_macro_log_4(
    _location: Term,
    _level: Term,
    _msg: Term,
    _meta: Term,
) -> Result<Term, Exception> {
    Ok(atom_ok())
}

/// `logger:macro_log/5` -- v0.4 no-op stub.
#[dreamvm_bif_macro::bif(module = "logger", name = "macro_log", arity = 5, cost = 1)]
pub fn bif_logger_macro_log_5(
    _location: Term,
    _level: Term,
    _format: Term,
    _args: Term,
    _meta: Term,
) -> Result<Term, Exception> {
    Ok(atom_ok())
}

/// `error_logger:get_format_depth/0` -- v0.4 stub returns `unlimited`.
///
/// Called from `supervisor:format_log/1,2`. Real OTP consults
/// `application:get_env(kernel, error_logger_format_depth)`. Returning
/// `unlimited` lets the format helpers build full terms; the reports
/// they produce are never emitted (allow/2 = false), so depth is moot.
#[dreamvm_bif_macro::bif(
    module = "error_logger",
    name = "get_format_depth",
    arity = 0,
    cost = 1
)]
pub fn bif_error_logger_get_format_depth_0() -> Result<Term, Exception> {
    use std::sync::OnceLock;
    static UNLIMITED: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = UNLIMITED
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"unlimited").expect("unlimited is valid atom")
        })
        .clone();
    Ok(Term::atom(a))
}

// Suppress dead-code warnings for the generated inner accessors when downstream
// crates do not consume every BIF from this module. The macro expansion is
// `pub`, so it is callable from `dispatch.rs` via the shim wrappers.
#[allow(dead_code)]
const _: () = ();
