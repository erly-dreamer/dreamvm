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
//! ## Implemented (attach + install + auto-hit + enumeration + full taxonomy)
//!
//! - `supported/0` - the selected runtime reads the per-VM `+D` boot mode,
//!   returning `false` by default and `true` with `+D`, as OTP does. The inverse
//!   profile retains its older always-enabled debugger behavior.
//! - `instrumentations/0` / `toggle_instrumentations/1` - the
//!   `line_breakpoint` instrumentation, which DREAM applies to every module it
//!   loads. OTP snapshots the flag into each module's code header at load
//!   (`erts/emulator/beam/emu/emu_load.c`, `hdr->debugger_flags =
//!   erts_debugger_flags`), so toggling it off affects only modules loaded
//!   afterwards. DREAM has no per-module off state to snapshot, so late
//!   instrumentation changes remain outside the selected debugger mode cut.
//! - `register/1`, `unregister/2`, `whereis/0` - the single-debugger
//!   registration, mirroring OTP's `debugger_pid` / `debugger_ref` globals.
//! - `breakpoint/3` - install or remove a line breakpoint at `(Module, Line)`.
//!   A worker that runs an installed line auto-suspends via the interpreter's
//!   `line`-marker hook (`dreamvm-interp` `ProcessImpl::op_line_marker`),
//!   delivering the same `{breakpoint, Pid, {M,F,A}, Line, Resume}` event OTP's
//!   `+beam_debug_info` executable line raises; no explicit
//!   `erts_internal:breakpoint/4` call is needed. The whole error taxonomy
//!   (`{badkey, Module}`, `{badkey, Line}`, `{unsupported, Line}`) is supplied
//!   by the interpreter intercept `try_intercept_erl_debugger_breakpoint`,
//!   which sees the code table this layer-6 BIF cannot; argument-shape `badarg`
//!   stays here.
//! - `breakpoints/1,3` - enumerate a module's available line breakpoints. Also
//!   interpreter intercepts (`try_intercept_erl_debugger_breakpoints`), for the
//!   same code-table reason.
//!
//! ## Where breakpoints can go
//!
//! Only a module compiled with `erlc +beam_debug_info` carries line
//! breakpoints. Its `debug_line Kind Location Index Live` markers name every
//! stoppable point; the `line` kind is armable, the `entry` kind marks a
//! function head and is not. `cover:compile_beam/1`'s `executable_line` markers
//! are coverage points and are never armable. DREAM retains all of these at
//! lowering into `dreamvm_ir::DreamModule`'s `line_map` (locations) and
//! `breakpoint_lines` (armable sites), which is what lets `breakpoint/3`
//! distinguish "no such line" (`badkey`) from "that line cannot hold a
//! breakpoint" (`unsupported`), exactly as OTP's line table does.
//!
//! `{unsupported, Module}` is the one verdict DREAM does not produce. OTP
//! raises it when a module's code-header snapshot of the global
//! line-breakpoint instrumentation flag was off at load time, which needs the
//! module-load / `toggle_instrumentations` substrate DREAM does not model.
//! It is NOT the verdict for a module compiled without `+beam_debug_info`: OTP answers
//! that with `{badkey, Line}` / `{unsupported, Line}` off the module's location
//! table, which is what DREAM answers too.
//!
//! ## Residual (substrate-blocked; documented, not implemented here)
//!
//! One class remains `nif_error(undef)` (its preloaded `erl_debugger.beam`
//! body), for a precise substrate reason:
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
//!
//! The attach / set-breakpoint / AUTO-HIT / suspend / resume loop, breakpoint
//! enumeration, and the error taxonomy are complete without it.
//!
//! OTP source: `erts/emulator/beam/erl_debugger.c`.
//!
//! The selected build currently retains only `supported/0` in this module.
//! Its breakpoint and enumeration calls are handled by interpreter intercepts;
//! other selected debugger BIFs remain a documented compatibility gap.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_symbols::Atom;

/// Report the debugger capability through the selected lexical BIF boundary.
///
/// OTP starts with debugger support disabled and enables it with `+D`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erl_debugger", name = "supported", arity = 0, cost = 1)]
pub fn bif_erl_debugger_supported_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let enabled = crate::vm_registries::with_current_or_fallback(|vm| vm.debugger_enabled());
    let value = if enabled { "true" } else { "false" };
    call.return_atom(args, Atom::known(value))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected debugger capability leaves an exception terminal")
        })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[rustfmt::skip]
mod legacy {
use dreamvm_error::Exception;
#[cfg(test)]
use dreamvm_process::ProcessTable;
use dreamvm_term::{Pid, ReprView, Term};
use erly_symbols::Atom;

use crate::debugger;

#[inline]
fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

/// Extract an internal pid from a `Term`, or `badarg`.
fn pid_arg(t: &Term, table: &dreamvm_process::ResidentOps<'_>) -> Result<Pid, Exception> {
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
/// DREAM applies the `line_breakpoint` instrumentation to every module it
/// loads, so the toggle changes nothing; it is accepted for API parity.
///
/// The argument check is OTP's, exactly: the map must be a map, every key must
/// be a known instrumentation (`line_breakpoint` is the only one), and every
/// value must be `true` or `false`. OTP enforces the key check by counting the
/// keys it recognised and comparing against the map size, so an unknown key
/// raises `badarg` rather than being ignored.
///
/// OTP source: `erl_debugger.c::erl_debugger_toggle_instrumentations_1`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "toggle_instrumentations",
    arity = 1,
    cost = 1
)]
pub fn bif_erl_debugger_toggle_instrumentations(toggles: Term) -> Result<Term, Exception> {
    let ReprView::Map(map) = toggles.view() else {
        return Err(Exception::badarg_no_interner());
    };
    for (key, value) in map.iter() {
        let known_key = matches!(key.view(),
            ReprView::Atom(a) if a.atom().as_str() == "line_breakpoint");
        let boolean_value = matches!(value.view(),
            ReprView::Atom(a) if matches!(a.atom().as_str(), "true" | "false"));
        if !known_key || !boolean_value {
            return Err(Exception::badarg_no_interner());
        }
    }
    Ok(atom("ok"))
}

/// `erl_debugger:register(Pid) -> {ok, Session} | {error, already_exists}`.
///
/// Registers `Pid` as *the* node debugger, minting a session token. Fails with
/// `{error, already_exists}` when a debugger is already registered.
///
/// OTP source: `erl_debugger.c::erl_debugger_register_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "whereis",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_whereis(
    _caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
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
/// **Error taxonomy.** `{error, {badkey, Module}}` (module not loaded),
/// `{error, {badkey, Line}}` (the module's location table never names that
/// line), and `{error, {unsupported, Line}}` (it names the line, but no
/// breakpoint site sits there -- a function head, a coverage point, or any line
/// in a module built without `+beam_debug_info`) are all supplied by the
/// interpreter intercept `try_intercept_erl_debugger_breakpoint`, which sees
/// the code table this layer-6 BIF cannot. This `#[bif]` body therefore runs
/// (and installs, returning `ok`) only once the intercept has confirmed the
/// line is armable. `{error, {unsupported, Module}}` is not produced; see the
/// module doc for why. Argument-shape `badarg` (non-atom module,
/// non-positive-integer line, non-boolean flag) is enforced here.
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
        let reg = bif_erl_debugger_register_inner(
            &caller,
            pid_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let (_, session) = debugger::registered().expect("a debugger is now registered");
        assert_eq!(
            reg,
            Term::tuple(vec![atom("ok"), Term::int(session as i64)])
        );
        // whereis -> the registered pid
        assert_eq!(
            bif_erl_debugger_whereis_inner(
                &caller,
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .unwrap(),
            pid_term
        );
        // second register -> {error, already_exists}
        let again = bif_erl_debugger_register_inner(
            &caller,
            pid_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(
            again,
            Term::tuple(vec![atom("error"), atom("already_exists")])
        );
        assert!(
            bif_erl_debugger_unregister_inner(
                &caller,
                pid_term.clone(),
                Term::int(i64::from(session) + 1),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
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
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .unwrap(),
            atom("ok")
        );
        assert_eq!(
            bif_erl_debugger_whereis_inner(
                &caller,
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .unwrap(),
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
            bif_erl_debugger_register_inner(
                &caller,
                source_erased,
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .is_err(),
            "an exact-visible external pid must not acquire local debugger authority"
        );

        let (_foreign_table, foreign) = table_and_pid();
        assert!(
            bif_erl_debugger_register_inner(
                &caller,
                Term::pid(foreign),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "an internal pid from another VM domain must be rejected"
        );
        crate::vm_registries::clear_current_vm();
    }

    #[test]
    fn stale_registration_does_not_block_replacement() {
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(vm);
        let (mut table, first) = table_and_pid();
        bif_erl_debugger_register_inner(
            &first,
            Term::pid(first.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();

        table.exit_process(&first, ExitReason::Normal);
        assert_eq!(
            bif_erl_debugger_whereis_inner(
                &first,
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .unwrap(),
            atom("undefined"),
            "whereis hides a stale debugger registration"
        );
        let second_key = table.spawn(SpawnOpts::default());
        let second = table
            .resident_pid(&second_key)
            .expect("replacement pid belongs to this process table");
        let result = bif_erl_debugger_register_inner(
            &second,
            Term::pid(second.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();

        assert!(matches!(result.view(), ReprView::Tuple(items)
                if matches!(items.first().map(Term::view), Some(ReprView::Atom(a)) if a.atom().as_str() == "ok")));
        assert_eq!(
            bif_erl_debugger_whereis_inner(
                &second,
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .unwrap(),
            Term::pid(second)
        );
        crate::vm_registries::clear_current_vm();
    }

    /// The suspended-process register / stack inspectors must NOT acquire a
    /// native implementation: with none registered, a call falls through to the
    /// preloaded `erl_debugger.beam` body (`erlang:nif_error(undef)`) and raises
    /// `undef`, which is the truthful answer -- DREAM tracks no live-X-register
    /// count and has no CP/Y-interleaved stack to walk.
    ///
    /// The interpreter's `resume_live_x_extent` is an advisory GC-rootset bound
    /// derived from the resume opcode, and its own doc records that the arena
    /// collector roots the full X bank because that approximation omitted live
    /// values at some suspension points. Answering `xregs_count/1` from it would
    /// report a number that is not the live-X count, so this test pins the
    /// absence.
    #[test]
    fn suspend_point_inspectors_have_no_native_implementation() {
        let table = crate::BifTable::new();
        for (function, arity) in [
            ("xregs_count", 1),
            ("peek_xreg", 3),
            ("stack_frames", 2),
            ("peek_stack_frame_slot", 4),
        ] {
            assert!(
                table.lookup("erl_debugger", function, arity).is_none(),
                "erl_debugger:{function}/{arity} must stay undef, not answer from \
                 an approximate live-X bound"
            );
        }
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
}
