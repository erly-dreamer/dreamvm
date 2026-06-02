//! `telemetry:` module BIFs.
//!
//! The third-party `telemetry` library exposes attach / detach / execute
//! / span as a thin Erlang wrapper around `gen_server:call(telemetry_
//! handler_table, ...)`. From inside a closure (e.g. `for {key, fun} <-
//! handlers do :telemetry.attach(...) end` in `Phoenix.Logger.install/0`)
//! these gen_server calls park on a 5-second timeout receive that DREAM's
//! `apply_fun_inner` cannot honour (the recursive `dispatch_loop` runs on
//! the Rust stack and cannot yield).
//!
//! At v0.5 DREAM does not consume the telemetry handler chain (DREAM's
//! tracing backend collects events directly), so the attach / detach
//! operations are observably no-ops. Intercepting them as native BIFs
//! that return `ok` lets the Phoenix boot path complete without tripping
//! the apply_fun-park gap on every handler registration.
//!
//! Trigger for a real implementation: a Phase 5+ consumer that genuinely
//! relies on a `telemetry:attach`'d handler firing (Phoenix's built-in
//! handlers do not -- they log to the standard logger which DREAM also
//! bridges to its tracing backend).
//!
//! See `docs/process/backlog.md` *Known bugs (latent)* for the underlying
//! `apply_fun` cannot-park-on-receive substrate gap; this module's
//! intercepts are a band-aid that unblocks Phase 5 boot.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// Reduction cost for the telemetry intercepts. They are no-ops; charge 1.
pub const TELEMETRY_COST: u32 = 1;

fn atom_named(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

/// `telemetry:attach(HandlerId, EventName, Function, Config) -> ok | {error, _}`.
///
/// Returns `ok` unconditionally. The 4-arg form is what Phoenix.Logger.install
/// invokes; the handler chain is not wired through at v0.5.
#[dreamvm_bif_macro::bif(module = "telemetry", name = "attach", arity = 4, cost = 1)]
pub fn bif_telemetry_attach_4(
    _id: Term,
    _event: Term,
    _function: Term,
    _config: Term,
) -> Result<Term, Exception> {
    Ok(atom_named("ok"))
}

/// `telemetry:attach_many(HandlerId, EventNames, Function, Config) -> ok | {error, _}`.
#[dreamvm_bif_macro::bif(module = "telemetry", name = "attach_many", arity = 4, cost = 1)]
pub fn bif_telemetry_attach_many_4(
    _id: Term,
    _events: Term,
    _function: Term,
    _config: Term,
) -> Result<Term, Exception> {
    Ok(atom_named("ok"))
}

/// `telemetry:detach(HandlerId) -> ok | {error, not_found}`.
#[dreamvm_bif_macro::bif(module = "telemetry", name = "detach", arity = 1, cost = 1)]
pub fn bif_telemetry_detach_1(_id: Term) -> Result<Term, Exception> {
    Ok(atom_named("ok"))
}

/// `telemetry:execute(EventName, Measurements) -> ok`.
#[dreamvm_bif_macro::bif(module = "telemetry", name = "execute", arity = 2, cost = 1)]
pub fn bif_telemetry_execute_2(_event: Term, _measurements: Term) -> Result<Term, Exception> {
    Ok(atom_named("ok"))
}

/// `telemetry:execute(EventName, Measurements, Metadata) -> ok`.
#[dreamvm_bif_macro::bif(module = "telemetry", name = "execute", arity = 3, cost = 1)]
pub fn bif_telemetry_execute_3(
    _event: Term,
    _measurements: Term,
    _metadata: Term,
) -> Result<Term, Exception> {
    Ok(atom_named("ok"))
}

/// `telemetry:list_handlers(EventPrefix) -> [handler()]`.
#[dreamvm_bif_macro::bif(module = "telemetry", name = "list_handlers", arity = 1, cost = 1)]
pub fn bif_telemetry_list_handlers_1(_prefix: Term) -> Result<Term, Exception> {
    Ok(Term(Repr::Nil))
}
