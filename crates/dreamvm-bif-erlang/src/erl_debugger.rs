//! `erl_debugger` public BIFs (OTP 28+ process debugger).
//!
//! The native surface behind `lib/kernel/src/erl_debugger.erl` (whose Erlang
//! bodies are all `erlang:nif_error(undef)`; the real implementations live in
//! `erl_debugger.c`). This module implements the attach and breakpoint-install
//! half of the debugger; the hit, suspend, and resume half is the pure-Erlang
//! `erts_internal:breakpoint/4` plus the native
//! `erts_internal:notify_breakpoint_hit/3` intercept (see [`crate::debugger`]
//! for the protocol and the shared registry).
//!
//! ## Implemented (the attach + install core + auto-hit + badkey taxonomy)
//!
//! - `supported/0` - DREAM models the debugger as always available (it has no
//!   `+D` emulator-flag layer to gate on). OTP returns `false` unless started
//!   with `+D`; a differential comparison therefore runs the reference with
//!   `erl +D`, under which OTP also returns `true`.
//! - `instrumentations/0` / `toggle_instrumentations/1` - the
//!   `line_breakpoint` instrumentation. DREAM's `line` markers load and run on
//!   every module, so line breakpoints need no per-module opt-in; the toggle is
//!   accepted for API parity.
//! - `register/1`, `unregister/2`, `whereis/0` - the single-debugger
//!   registration, mirroring OTP's `debugger_pid` / `debugger_ref` globals.
//! - `breakpoint/3` - install or remove a line breakpoint at `(Module, Line)`.
//!   A worker that runs an installed line auto-suspends via the interpreter's
//!   `line`-marker hook (`dreamvm-interp` `ProcessImpl::op_line_marker`),
//!   delivering the same `{breakpoint, Pid, {M,F,A}, Line, Resume}` event OTP's
//!   `+beam_debug_info` executable line raises; no explicit
//!   `erts_internal:breakpoint/4` call is needed. The `{error, {badkey,
//!   Module}}` verdict for a not-loaded module is supplied by the interpreter
//!   intercept `try_intercept_erl_debugger_breakpoint_badkey` (the BIF
//!   cannot see the code table); argument-shape `badarg` stays here.
//!
//! ## Residual (substrate-blocked; documented, not implemented here)
//!
//! Two classes remain `nif_error(undef)` (their preloaded `erl_debugger.beam`
//! bodies), each for a precise substrate reason:
//!
//! 1. **Suspended-process register / stack inspection** -- `stack_frames/2`,
//!    `peek_stack_frame_slot/4`, `xregs_count/1`, `peek_xreg/3`. OTP reads a
//!    process suspended INSIDE `erts_internal:breakpoint/4`: the emulator's
//!    `i_enabled_line_breakpoint` saves the live X registers into a cleanup
//!    stack frame and calls `breakpoint/4`, which blocks in `receive`
//!    (`beam_bp.c` `erts_line_breakpoint_hit__prepare_call`). The debugger then
//!    walks `rp->stop` (CP-and-Y-interleaved stack), `rp->arg_reg` / `rp->arity`
//!    (the live X count), and reports each frame's `code` as a *raw machine
//!    address*. DREAM's breakpoint suspend is a native park of the *caller*
//!    frame (`DispatchStep::Wait` from `op_line_marker` /
//!    `try_debugger_breakpoint_hit`): it never enters `breakpoint/4`, never
//!    builds the xreg-saving cleanup frame, keeps `call_stack` + `y_stack` as
//!    separate structures (not one CP/Y-interleaved stack), and tracks no
//!    live-X-register count. So a DREAM-suspended process's state does not
//!    correspond to what OTP's `rp->stop` / `arg_reg` / `arity` hold at the same
//!    logical point, and `code` has no address analogue. Reconstructing OTP's
//!    tuple shape from DREAM's differently-structured state would be a
//!    false-parity mock, so these stay `undef` until DREAM models the OTP
//!    suspend-frame substrate.
//! 2. **Available-breakpoint enumeration + line-level taxonomy** --
//!    `breakpoints/1,3`, and `breakpoint/3`'s `{unsupported, Module}` /
//!    `{badkey | unsupported, Line}` verdicts. All need the module's
//!    `+beam_debug_info` `debugger_flags` + executable-line table. DREAM's
//!    loader DROPS the `debug_line` / `executable_line` markers at lowering
//!    (`dreamvm-ir` `lower.rs`, mirroring the un-instrumented emulator) and
//!    drives auto-hit off the ordinary `line` markers, so it carries no
//!    `+beam_debug_info` discriminator and cannot distinguish an executable
//!    line from a function head / comment. These stay `undef`.
//!
//! The attach / set-breakpoint / AUTO-HIT / suspend / resume loop + the
//! badkey-module taxonomy are complete without them.
//!
//! OTP source: `erts/emulator/beam/erl_debugger.c`.

use dreamvm_error::Exception;
use dreamvm_process::ProcessTable;
use dreamvm_term::{Pid, ReprView, Term};
use erly_symbols::Atom;

use crate::debugger;

#[inline]
fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

/// Extract an internal pid from a `Term`, or `badarg`.
fn pid_arg(t: &Term, table: &ProcessTable) -> Result<Pid, Exception> {
    match t.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => Ok(p.clone()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Extract an immediate-integer session argument, or `badarg`.
fn session_arg(t: &Term) -> Result<i64, Exception> {
    match t.view() {
        ReprView::Int(n) => Ok(n),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erl_debugger:supported() -> boolean()`.
///
/// DREAM always supports the debugger (no `+D` gate). OTP returns `true` when
/// started with `+D`; see the module doc for the differential-testing note.
///
/// OTP source: `erl_debugger.c::erl_debugger_supported_0`.
#[dreamvm_bif_macro::bif(module = "erl_debugger", name = "supported", arity = 0, cost = 1)]
pub fn bif_erl_debugger_supported() -> Result<Term, Exception> {
    Ok(atom("true"))
}

/// `erl_debugger:instrumentations() -> #{instrumentation() => boolean()}`.
///
/// The single instrumentation DREAM exposes is `line_breakpoint`, always on
/// (line markers load on every module).
///
/// OTP source: `erl_debugger.c::erl_debugger_instrumentations_0`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "instrumentations",
    arity = 0,
    cost = 1
)]
pub fn bif_erl_debugger_instrumentations() -> Result<Term, Exception> {
    Ok(Term::map_from_pairs(vec![(
        atom("line_breakpoint"),
        atom("true"),
    )]))
}

/// `erl_debugger:toggle_instrumentations(#{instrumentation() => boolean()}) -> ok`.
///
/// Accepted for API parity; DREAM's line breakpoints are always available so
/// the toggle is a no-op beyond validating the argument shape.
///
/// OTP source: `erl_debugger.c::erl_debugger_toggle_instrumentations_1`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "toggle_instrumentations",
    arity = 1,
    cost = 1
)]
pub fn bif_erl_debugger_toggle_instrumentations(toggles: Term) -> Result<Term, Exception> {
    if !matches!(toggles.view(), ReprView::Map(_)) {
        return Err(Exception::badarg_no_interner());
    }
    Ok(atom("ok"))
}

/// `erl_debugger:register(Pid) -> {ok, Session} | {error, already_exists}`.
///
/// Registers `Pid` as *the* node debugger, minting a session token. Fails with
/// `{error, already_exists}` when a debugger is already registered.
///
/// OTP source: `erl_debugger.c::erl_debugger_register_1`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "register",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_register(
    _caller: &Pid,
    pid: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let p = pid_arg(&pid, table)?;
    if let Some((registered, session)) = debugger::registered() {
        if registered.local_parts(table.identity_domain()).is_some()
            && table.is_alive_observed(&registered)
        {
            return Ok(Term::tuple(vec![atom("error"), atom("already_exists")]));
        }
        debugger::unregister(&registered, session);
    }
    match debugger::register(p) {
        Some(session) => Ok(Term::tuple(vec![atom("ok"), Term::int(session as i64)])),
        None => Ok(Term::tuple(vec![atom("error"), atom("already_exists")])),
    }
}

/// `erl_debugger:unregister(Pid, Session) -> ok`.
///
/// Clears the registered debugger iff `Pid`/`Session` match. A different pid
/// is a no-op; a matching pid with the wrong session raises `badarg`.
///
/// OTP source: `erl_debugger.c::erl_debugger_unregister_2`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "unregister",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_unregister(
    _caller: &Pid,
    pid: Term,
    session: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let p = pid_arg(&pid, table)?;
    let s = session_arg(&session)?;
    if let Some((registered, current_session)) = debugger::registered() {
        let is_registered_pid =
            registered.local_parts(table.identity_domain()).is_some() && registered == p;
        if is_registered_pid {
            if i64::from(current_session) != s {
                return Err(Exception::badarg_no_interner());
            }
            debugger::unregister(&p, current_session);
        }
    }
    Ok(atom("ok"))
}

/// `erl_debugger:whereis() -> undefined | pid()`.
///
/// OTP source: `erl_debugger.c::erl_debugger_whereis_0`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "whereis",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_whereis(
    _caller: &Pid,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    Ok(match debugger::whereis() {
        Some(p)
            if p.local_parts(table.identity_domain()).is_some() && table.is_alive_observed(&p) =>
        {
            Term::pid(p)
        }
        None => atom("undefined"),
        Some(_) => atom("undefined"),
    })
}

/// `erl_debugger:breakpoint(Module, Line, Flag) -> ok | {error, Reason}`.
///
/// Installs (`Flag = true`) or removes (`false`) a line breakpoint at
/// `(Module, Line)`. Once installed, a process executing that source line hits
/// the breakpoint via the interpreter's `line`-marker hook (see
/// [`crate::debugger`]).
///
/// **Error taxonomy.** OTP additionally returns `{error, {badkey, Module}}`
/// (module not loaded), `{error, {unsupported, Module}}` (loaded without
/// line-breakpoint support), and `{error, {badkey | unsupported, Line}}` (line
/// not executable / a function head). The `{badkey, Module}` verdict IS
/// supplied -- by the interpreter intercept
/// `try_intercept_erl_debugger_breakpoint_badkey`, which sees the code table
/// this layer-6 BIF cannot -- so this `#[bif]` body runs (and installs
/// unconditionally, returning `ok`) only once the intercept has confirmed the
/// module is loaded. The `unsupported` + line-level verdicts stay unreachable
/// (DREAM drops the `+beam_debug_info` executable-line table; see the module
/// doc). Argument-shape `badarg` (non-atom module, non-positive-integer line,
/// non-boolean flag) is enforced here.
///
/// OTP source: `erl_debugger.c::erl_debugger_breakpoint_3`.
#[dreamvm_bif_macro::bif(module = "erl_debugger", name = "breakpoint", arity = 3, cost = 1)]
pub fn bif_erl_debugger_breakpoint(
    module: Term,
    line: Term,
    flag: Term,
) -> Result<Term, Exception> {
    let m = match module.view() {
        ReprView::Atom(a) => a.atom().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let l = match line.view() {
        ReprView::Int(n) if n > 0 && n <= u32::MAX as i64 => n as u32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let enable = match flag.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => true,
        ReprView::Atom(a) if a.atom().as_str() == "false" => false,
        _ => return Err(Exception::badarg_no_interner()),
    };
    if enable {
        debugger::set_line_breakpoint(m, l);
    } else {
        debugger::clear_line_breakpoint(&m, l);
    }
    Ok(atom("ok"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::{ExitReason, SpawnOpts};
    use std::sync::Arc;

    fn table_and_pid() -> (ProcessTable, Pid) {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let key = table.spawn(SpawnOpts::default());
        let pid = table
            .resident_pid(&key)
            .expect("spawned pid belongs to this process table");
        (table, pid)
    }

    #[test]
    fn supported_is_true() {
        assert_eq!(bif_erl_debugger_supported_inner().unwrap(), atom("true"));
    }

    #[test]
    fn register_whereis_unregister_roundtrip() {
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(vm);
        let (mut table, caller) = table_and_pid();
        let pid_term = Term::pid(caller.clone());
        // register succeeds and mints a session, visible via the registry.
        let reg = bif_erl_debugger_register_inner(&caller, pid_term.clone(), &mut table).unwrap();
        let (_, session) = debugger::registered().expect("a debugger is now registered");
        assert_eq!(
            reg,
            Term::tuple(vec![atom("ok"), Term::int(session as i64)])
        );
        // whereis -> the registered pid
        assert_eq!(
            bif_erl_debugger_whereis_inner(&caller, &mut table).unwrap(),
            pid_term
        );
        // second register -> {error, already_exists}
        let again = bif_erl_debugger_register_inner(&caller, pid_term.clone(), &mut table).unwrap();
        assert_eq!(
            again,
            Term::tuple(vec![atom("error"), atom("already_exists")])
        );
        assert!(
            bif_erl_debugger_unregister_inner(
                &caller,
                pid_term.clone(),
                Term::int(i64::from(session) + 1),
                &mut table,
            )
            .is_err(),
            "the registered pid with the wrong session must raise badarg"
        );
        // unregister with the right session clears it
        assert_eq!(
            bif_erl_debugger_unregister_inner(
                &caller,
                pid_term,
                Term::int(session as i64),
                &mut table,
            )
            .unwrap(),
            atom("ok")
        );
        assert_eq!(
            bif_erl_debugger_whereis_inner(&caller, &mut table).unwrap(),
            atom("undefined")
        );
        crate::vm_registries::clear_current_vm();
    }

    #[test]
    fn register_rejects_source_erased_and_foreign_pids() {
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(vm);
        let (mut table, caller) = table_and_pid();

        let source_erased = Term::pid(Pid::external(caller.to_erly()));
        assert!(
            bif_erl_debugger_register_inner(&caller, source_erased, &mut table).is_err(),
            "an exact-visible external pid must not acquire local debugger authority"
        );

        let (_foreign_table, foreign) = table_and_pid();
        assert!(
            bif_erl_debugger_register_inner(&caller, Term::pid(foreign), &mut table,).is_err(),
            "an internal pid from another VM domain must be rejected"
        );
        crate::vm_registries::clear_current_vm();
    }

    #[test]
    fn stale_registration_does_not_block_replacement() {
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(vm);
        let (mut table, first) = table_and_pid();
        bif_erl_debugger_register_inner(&first, Term::pid(first.clone()), &mut table).unwrap();

        table.exit_process(&first, ExitReason::Normal);
        assert_eq!(
            bif_erl_debugger_whereis_inner(&first, &mut table).unwrap(),
            atom("undefined"),
            "whereis hides a stale debugger registration"
        );
        let second_key = table.spawn(SpawnOpts::default());
        let second = table
            .resident_pid(&second_key)
            .expect("replacement pid belongs to this process table");
        let result =
            bif_erl_debugger_register_inner(&second, Term::pid(second.clone()), &mut table)
                .unwrap();

        assert!(matches!(result.view(), ReprView::Tuple(items)
                if matches!(items.first().map(Term::view), Some(ReprView::Atom(a)) if a.atom().as_str() == "ok")));
        assert_eq!(
            bif_erl_debugger_whereis_inner(&second, &mut table).unwrap(),
            Term::pid(second)
        );
        crate::vm_registries::clear_current_vm();
    }

    #[test]
    fn breakpoint_install_and_remove() {
        let vm = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(vm);
        let m = Atom::from_utf8(b"dbg_bif_test_mod").unwrap();
        assert_eq!(
            bif_erl_debugger_breakpoint_inner(Term::atom(m.clone()), Term::int(17), atom("true"))
                .unwrap(),
            atom("ok")
        );
        assert!(debugger::is_line_breakpoint(&m, 17));
        assert_eq!(
            bif_erl_debugger_breakpoint_inner(Term::atom(m.clone()), Term::int(17), atom("false"))
                .unwrap(),
            atom("ok")
        );
        assert!(!debugger::is_line_breakpoint(&m, 17));
        // badarg on a non-integer line
        assert!(
            bif_erl_debugger_breakpoint_inner(Term::atom(m), atom("nope"), atom("true")).is_err()
        );
        crate::vm_registries::clear_current_vm();
    }
}
