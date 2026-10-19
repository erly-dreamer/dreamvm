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
//!   returning `false` by default and `true` with `+D`, as OTP does.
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
//! ## Suspended-process inspection
//!
//! `xregs_count/1`, `peek_xreg/3`, `stack_frames/2`, and
//! `peek_stack_frame_slot/4` query an actually suspended nonself local process.
//! They use its original register bank, retained executing code generation,
//! logical call frames and frame slots. Frame code coordinates are opaque:
//! callers may compare them, but cannot dereference them or supply them as
//! execution addresses. A running or absent target returns `running`.
//!
//! A process stopped before an external BIF reports that BIF as its current
//! function. Its visible X registers contain the admitted BIF arguments, while
//! its stack retains the original caller frame and saved slots.
//!
//! Receive and hibernate stops, admitted BEAM calls, selected native call-source
//! stops and external stateless or process BIF prebody stops have inspection
//! context. Other intercepted, trapped and internal-pressure stops still need
//! their execution context retained at the original producer. Inspection
//! across every suspended execution family is
//! therefore incomplete; a register bank's capacity or GC root prefix does not
//! define its observable X-register extent.
//!
//! A query whose suspended context has not been retained raises
//! `error:system_limit`. It preserves the target's roots and suspension so
//! the caller can resume or terminate that same process.
//!
//! Load-time instrumentation snapshots and their `{unsupported, Module}`
//! verdict also remain incomplete. The registration, breakpoint and
//! enumeration operations above retain their existing behavior.
//!
//! OTP source: `erts/emulator/beam/erl_debugger.c`.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};

use erly_symbols::Atom;

use dreamvm_resources::DebuggerInspection;
use dreamvm_term::{
    LexicalBoundedMapField as Field, RegionSetBoundedMapProjection as Projection,
    RegionSetTermProjectionRejection,
};

// erl_debugger.c accepts only an OTP Small, then narrows its signed value to
// C int before rejecting negatives. Preserve both validation boundaries.
fn inspection_index(args: BifArgs<'_>, index: usize) -> Option<usize> {
    let value = args.with_term_ref(index, |value| value.as_small()).ok()??;
    if !(-(1_i64 << 59)..(1_i64 << 59)).contains(&value) {
        return None;
    }
    usize::try_from(value as i32).ok()
}

fn inspect_suspended<'call>(
    caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
    query: impl FnOnce(BifArgs<'call>) -> Option<DebuggerInspection>,
) -> NativeOutcome<'call> {
    if !crate::vm_registries::with_current_or_fallback(|vm| vm.debugger_enabled()) {
        return call
            .raise(ExceptionSpec::ErrorName("undef"))
            .expect("disabled inspection retains its exception terminal");
    }
    let target = match args.with_term_ref(0, |value| value.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) if &target != caller && process.is_local_pid(&target) => target,
        _ => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("invalid inspection retains its exception terminal");
        }
    };
    let Some(query) = query(args) else {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("invalid inspection index retains its exception terminal");
    };
    let wait = match process.select_introspection(
        target,
        dreamvm_process::SelectedIntrospectRequest::Debugger(query),
    ) {
        Ok(wait) => wait,
        Err(()) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("refused inspection retains its exception terminal");
        }
    };
    NativeOutcome::TrapFuture(Box::pin(async move {
        match wait.await {
            dreamvm_resources::ResidentIntrospectResult::Undefined => {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    |builder| {
                        let value = builder.atom(Atom::known("running"))?;
                        builder.select_result(value)
                    },
                ))
            }
            dreamvm_resources::ResidentIntrospectResult::DebuggerContextUnavailable => {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::raise_build(
                    dreamvm_error::Class::Error,
                    |builder| {
                        let reason = builder.atom(Atom::known("system_limit"))?;
                        builder.select_result(reason)
                    },
                ))
            }
            dreamvm_resources::ResidentIntrospectResult::Term(value) => {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_detached(value))
            }
            dreamvm_resources::ResidentIntrospectResult::TraceInfo(_) => {
                panic!("debugger inspection receives its original result purpose")
            }
        }
    }))
}

/// Return the suspended target's live X-register count. Requires `+D`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "xregs_count",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_xregs_count_selected<'call>(
    caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    inspect_suspended(caller, call, args, process, |_| {
        Some(DebuggerInspection::XCount)
    })
}

/// Read a suspended X register, bounded by its flat copy size. Requires `+D`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "peek_xreg",
    arity = 3,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_peek_xreg_selected<'call>(
    caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    inspect_suspended(caller, call, args, process, |args| {
        Some(DebuggerInspection::XRegister {
            index: inspection_index(args, 1)?,
            maximum_words: inspection_index(args, 2)?,
        })
    })
}

/// Return suspended stack frames with bounded slot values. Requires `+D`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "stack_frames",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_stack_frames_selected<'call>(
    caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    inspect_suspended(caller, call, args, process, |args| {
        Some(DebuggerInspection::StackFrames {
            maximum_words: inspection_index(args, 1)?,
        })
    })
}

/// Read one suspended frame slot by its oldest-first ordinal. Requires `+D`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "peek_stack_frame_slot",
    arity = 4,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_peek_stack_frame_slot_selected<'call>(
    caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    inspect_suspended(caller, call, args, process, |args| {
        Some(DebuggerInspection::StackSlot {
            frame: inspection_index(args, 1)?,
            slot: inspection_index(args, 2)?,
            maximum_words: inspection_index(args, 3)?,
        })
    })
}

/// Report the debugger capability through the selected lexical BIF boundary.
///
/// OTP starts with debugger support disabled and enables it with `+D`.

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

/// Report configured debug instrumentations. Requires debugger support.
/// Returns `#{line_breakpoint => boolean()}`.
/// OTP: `erl_debugger.c::erl_debugger_instrumentations_0`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "instrumentations",
    arity = 0,
    cost = 1
)]
pub fn bif_erl_debugger_instrumentations_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if !crate::vm_registries::with_current_or_fallback(|vm| vm.debugger_enabled()) {
        return call
            .raise(ExceptionSpec::ErrorName("undef"))
            .expect("disabled debugger retains its exception terminal");
    }
    let line_breakpoints =
        crate::vm_registries::with_current_or_fallback(|vm| vm.debugger_line_breakpoints());
    let outcome = call.return_built(args, &[], move |builder| {
        let val = builder.atom(Atom::known(if line_breakpoints { "true" } else { "false" }))?;
        let map = builder.ordered_atom_map(&[(Atom::known("line_breakpoint"), val)])?;
        builder.select(map)
    });
    match outcome {
        Ok(outcome) => outcome,
        Err(_) => call
            .raise(ExceptionSpec::SystemLimit)
            .expect("a refused instrumentations return retains its exception terminal"),
    }
}

/// Toggle debug instrumentations. Requires debugger support and a map of
/// `#{line_breakpoint => boolean()}`. Returns `ok`.
/// OTP: `erl_debugger.c::erl_debugger_toggle_instrumentations_1`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "toggle_instrumentations",
    arity = 1,
    cost = 1
)]
pub fn bif_erl_debugger_toggle_instrumentations_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if !crate::vm_registries::with_current_or_fallback(|vm| vm.debugger_enabled()) {
        return call
            .raise(ExceptionSpec::ErrorName("undef"))
            .expect("disabled debugger retains its exception terminal");
    }
    let pairs = match args.with_term_ref(0, |value| value.bounded_map_pairs(64, 0)) {
        Ok(Ok(Projection::Pairs(pairs))) => pairs,
        Ok(Ok(Projection::NotMap | Projection::Limit { .. })) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("invalid instrumentations map retains its exception terminal");
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("allocation refusal retains its exception terminal");
        }
        _ => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("unexpected projection refusal retains its exception terminal");
        }
    };
    let mut line_breakpoint_setting = None;
    for (key, value) in pairs {
        let (Field::Atom(key), Field::Atom(value)) = (key, value) else {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("invalid instrumentations map retains its exception terminal");
        };
        let enabled = match value.as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return call
                    .raise(ExceptionSpec::Badarg)
                    .expect("invalid instrumentations value retains its exception terminal");
            }
        };
        match key.as_str() {
            "line_breakpoint" => line_breakpoint_setting = Some(enabled),
            _ => {
                return call
                    .raise(ExceptionSpec::Badarg)
                    .expect("unknown instrumentation key retains its exception terminal");
            }
        }
    }
    if let Some(enabled) = line_breakpoint_setting {
        crate::vm_registries::with_current_or_fallback(|vm| {
            vm.set_debugger_line_breakpoints(enabled);
        });
    }
    call.return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("return refusal retains its exception terminal")
        })
}

/// Register one local PID as debugger. Requires the VM's `+D` boot mode.
/// An occupied live registration returns `{error, already_exists}`.
/// OTP: `erl_debugger.c::erl_debugger_register_1`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "register",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_register_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    selected_debugger_operation(call, args, process, false)
}

/// Remove the matching debugger PID/session. A different PID succeeds;
/// a matching PID with a wrong small-integer session raises `badarg`.
/// Requires `+D`. OTP: `erl_debugger.c::erl_debugger_unregister_2`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "unregister",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_unregister_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    selected_debugger_operation(call, args, process, true)
}

fn selected_debugger_operation<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
    unregister: bool,
) -> NativeOutcome<'call> {
    let raise = |call: &mut NativeCall<'call>, spec| {
        call.raise(spec)
            .expect("a rejected debugger operation retains its exception terminal")
    };
    if !crate::vm_registries::with_current_or_fallback(|vm| vm.debugger_enabled()) {
        return raise(call, ExceptionSpec::ErrorName("undef"));
    }
    let pid = match args.with_term_ref(0, |value| value.with_pid(Clone::clone)) {
        Ok(Ok(Some(pid))) if pid.local_parts(process.identity_domain()).is_some() => pid,
        Ok(Ok(_)) => return raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => {
            return raise(call, ExceptionSpec::SystemLimit);
        }
        _ => return raise(call, ExceptionSpec::RustPanic),
    };
    let operation = if unregister {
        let session = match args.with_term_ref(1, |value| value.as_small()) {
            Ok(Some(session)) => session,
            Ok(None) => return raise(call, ExceptionSpec::Badarg),
            Err(_) => return raise(call, ExceptionSpec::RustPanic),
        };
        dreamvm_process::process_bif::SelectedDebuggerOperation::Unregister { pid, session }
    } else {
        dreamvm_process::process_bif::SelectedDebuggerOperation::Register { pid }
    };
    match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => {
            process
                .select_debugger(operation)
                .expect("one debugger call selects one effect");
            outcome
        }
        Err(_) => raise(call, ExceptionSpec::SystemLimit),
    }
}

/// Return the live registered debugger PID, or `undefined`. Requires `+D`.
/// OTP: `erl_debugger.c::erl_debugger_whereis_0`.
#[dreamvm_bif_macro::bif(
    module = "erl_debugger",
    name = "whereis",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_erl_debugger_whereis_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if !crate::vm_registries::with_current_or_fallback(|vm| vm.debugger_enabled()) {
        return call
            .raise(ExceptionSpec::ErrorName("undef"))
            .expect("disabled debugger retains its exception terminal");
    }
    match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => {
            process
                .select_debugger(dreamvm_process::process_bif::SelectedDebuggerOperation::Whereis)
                .expect("one debugger observation selects one effect");
            outcome
        }
        Err(_) => call
            .raise(ExceptionSpec::SystemLimit)
            .expect("a refused debugger observation retains its exception terminal"),
    }
}
