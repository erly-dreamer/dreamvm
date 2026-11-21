//! The `erl_debugger` BIFs and `erts_internal:notify_breakpoint_hit/3`
//! (`erts/emulator/beam/erl_debugger.c`).
//!
//! Every BIF but `supported/0` raises `undef` before it looks at its arguments
//! unless debugger support is on (`BIF_UNDEF_IF_NO_DEBUGGER_SUPPORT`). The flags
//! and the registered debugger live on the code server
//! ([`dreamvm_core_code::debugger::DebuggerSupport`]).

use dreamvm_core_code::TypeTestKind;
use dreamvm_core_word::{ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, RawWord, TAG_TUPLE};

use crate::beam_ops::{
    alloc_tuple_gc, eval_is_function2, eval_type_test, raise_bif_error_with_frame,
};
use crate::cluster::{KernelTurnCtx, emit_beam_send};
use crate::interp::InterpTurnEnv;
use dreamvm_core_actor::TurnOutcome;

type BifResult = Result<RawWord, Result<usize, TurnOutcome>>;

/// Evaluates an `erl_debugger` BIF or `erts_internal:notify_breakpoint_hit/3`.
pub fn try_eval_erl_debugger_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    module: &str,
    fname: &str,
    arity: u8,
) -> Option<BifResult> {
    let known = match module {
        "erl_debugger" => matches!(
            (fname, arity),
            ("supported", 0)
                | ("instrumentations", 0)
                | ("toggle_instrumentations", 1)
                | ("register", 1)
                | ("unregister", 2)
                | ("whereis", 0)
                | ("breakpoint", 3)
        ),
        "erts_internal" => (fname, arity) == ("notify_breakpoint_hit", 3),
        _ => false,
    };
    if !known {
        return None;
    }
    let debugger = &env.code_server?.debugger;
    if (fname, arity) == ("supported", 0) {
        return Some(Ok(bool_word(debugger.enabled())));
    }
    let call = Call {
        pc,
        reds,
        module,
        fname,
        arity,
    };
    if !debugger.enabled() {
        return Some(Err(call.raise(env, "undef")));
    }
    Some(match (fname, arity) {
        ("instrumentations", 0) => {
            let atoms = env.atoms?;
            let key = RawWord::atom(atoms.intern("line_breakpoint"));
            let value = bool_word(debugger.line_breakpoints());
            Ok(crate::beam_ops::alloc_flatmap_gc(env, &[(key, value)]))
        }
        ("toggle_instrumentations", 1) => toggle_instrumentations(env, &call),
        ("register", 1) => register(env, kctx, &call),
        ("unregister", 2) => unregister(env, &call),
        ("whereis", 0) => Ok(match debugger.registered() {
            Some((pid, _)) if kctx.dir.is_alive(pid) => pid,
            _ => RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
        }),
        ("breakpoint", 3) => breakpoint(env, &call),
        _ => notify_breakpoint_hit(env, kctx, &call),
    })
}

struct Call<'a> {
    pc: usize,
    reds: u32,
    module: &'a str,
    fname: &'a str,
    arity: u8,
}

impl Call<'_> {
    /// Raises `error:Reason` with this BIF and its arguments on top of the stack.
    fn raise(&self, env: &mut InterpTurnEnv<'_, '_>, reason: &str) -> Result<usize, TurnOutcome> {
        let atoms = env.atoms.expect("a BIF call has an atom table");
        let (m, f, r) = (
            atoms.intern(self.module),
            atoms.intern(self.fname),
            atoms.intern(reason),
        );
        let args: Vec<RawWord> = env.regs[..usize::from(self.arity)].to_vec();
        raise_bif_error_with_frame(env, self.pc, self.reds, RawWord::atom(r), m, f, &args, None)
    }

    fn badarg(&self, env: &mut InterpTurnEnv<'_, '_>) -> BifResult {
        Err(self.raise(env, "badarg"))
    }
}

fn bool_word(b: bool) -> RawWord {
    RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE })
}

/// `#{line_breakpoint => Bool}`: every key must be known and every value a
/// boolean, or nothing changes and the call raises `badarg`.
fn toggle_instrumentations(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let toggles = env.regs[0];
    if !eval_type_test(env.heap, TypeTestKind::Map, toggles) {
        return call.badarg(env);
    }
    let Some(atoms) = env.atoms else {
        return call.badarg(env);
    };
    let key = RawWord::atom(atoms.intern("line_breakpoint"));
    let (size, value) = env
        .heap
        .with_turn_read(toggles, |read, _| {
            let size = dreamvm_core_heap::term_cmp::map_size(read, toggles)?;
            let value = dreamvm_core_heap::term_cmp::map_get_general(read, toggles, key, None)
                .ok()
                .flatten();
            Some((size, value))
        })
        .flatten()
        .unwrap_or((usize::MAX, None));
    let set = match value {
        None => None,
        Some(v) if v == RawWord::atom(ATOM_TRUE) => Some(true),
        Some(v) if v == RawWord::atom(ATOM_FALSE) => Some(false),
        Some(_) => return call.badarg(env),
    };
    if size != usize::from(set.is_some()) {
        return call.badarg(env);
    }
    if let (Some(on), Some(cs)) = (set, env.code_server) {
        cs.debugger.set_line_breakpoints(on);
    }
    Ok(RawWord::atom(ATOM_OK))
}

/// `{ok, Session}`, or `{error, already_exists}` while a live debugger holds
/// the registration; a dead holder is replaced.
fn register(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    call: &Call<'_>,
) -> BifResult {
    let pid = env.regs[0];
    if pid.as_pid().is_none() {
        return call.badarg(env);
    }
    let Some(cs) = env.code_server else {
        return call.badarg(env);
    };
    let dir = kctx.dir;
    let result = cs
        .debugger
        .register(pid, session_id(), |holder| dir.is_alive(holder));
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let pair = match result {
        Ok(session) => [RawWord::atom(ATOM_OK), RawWord::small(i64::from(session))],
        Err(_) => [
            RawWord::atom(ATOM_ERROR),
            RawWord::atom(atoms.intern("already_exists")),
        ],
    };
    Ok(alloc_tuple_gc(env, &pair))
}

/// `ok`, or `badarg` when the registered debugger names another session.
fn unregister(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let (pid, session) = (env.regs[0], env.regs[1]);
    let (Some(_), Some(session)) = (pid.as_pid(), session.as_small()) else {
        return call.badarg(env);
    };
    let Some(cs) = env.code_server else {
        return call.badarg(env);
    };
    match cs.debugger.unregister(pid, session) {
        Ok(()) => Ok(RawWord::atom(ATOM_OK)),
        Err(_) => call.badarg(env),
    }
}

/// A fresh session number (`erts_sched_local_random`), a small integer.
fn session_id() -> u32 {
    let mut x = dreamvm_core_word::alloc_ref_id() ^ 0x9E37_79B9_7F4A_7C15;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (x ^ (x >> 31)) as u32
}

/// `erl_debugger:breakpoint(Module, Line, Enable)`.
fn breakpoint(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let (module, line, enable) = (env.regs[0], env.regs[1], env.regs[2]);
    let Some(module_atom) = module.as_atom() else {
        return call.badarg(env);
    };
    // OTP narrows the line to a C int before it tests it.
    if !line.as_small().is_some_and(|l| (l as i32) > 0) {
        return call.badarg(env);
    }
    if enable != RawWord::atom(ATOM_TRUE) && enable != RawWord::atom(ATOM_FALSE) {
        return call.badarg(env);
    }
    let Some(atoms) = env.atoms else {
        return call.badarg(env);
    };
    let loaded = env
        .code_server
        .and_then(|cs| cs.get_active(module_atom))
        .is_some();
    let (kind, source) = if loaded {
        ("unsupported", module)
    } else {
        ("badkey", module)
    };
    let kind = RawWord::atom(atoms.intern(kind));
    let reason = alloc_tuple_gc(env, &[kind, source]);
    Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), reason]))
}

/// `erts_internal:notify_breakpoint_hit({M, F, A}, Line, Resume)`: sends
/// `{debugger_event, Session, {breakpoint, self(), MFA, Line, Resume}}` to the
/// registered debugger and answers `ok`, `noproc` when there is none, or `abort`
/// when the caller is the debugger.
fn notify_breakpoint_hit(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    call: &Call<'_>,
) -> BifResult {
    let (mfa, line, resume) = (env.regs[0], env.regs[1], env.regs[2]);
    let mfa_ok = tuple3_elements(env.heap, mfa).is_some_and(|[m, f, a]| {
        m.as_atom().is_some() && f.as_atom().is_some() && a.as_small().is_some()
    });
    if !mfa_ok
        || line.as_small().is_none()
        || !eval_is_function2(
            env.heap,
            resume,
            RawWord::small(0),
            env.module,
            env.code_server,
        )
    {
        return call.badarg(env);
    }
    let Some(cs) = env.code_server else {
        return call.badarg(env);
    };
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let registered = cs.debugger.registered();
    let Some((debugger, session)) = registered else {
        return Ok(RawWord::atom(atoms.intern("noproc")));
    };
    if debugger == env.self_pid {
        return Ok(RawWord::atom(atoms.intern("abort")));
    }
    if !kctx.dir.is_alive(debugger) {
        return Ok(RawWord::atom(atoms.intern("noproc")));
    }
    let event = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(atoms.intern("breakpoint")),
            env.self_pid,
            mfa,
            line,
            resume,
        ],
    );
    let msg = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(atoms.intern("debugger_event")),
            RawWord::small(i64::from(session)),
            event,
        ],
    );
    if emit_beam_send(env, Some(kctx), debugger, msg).is_err() {
        return Ok(RawWord::atom(atoms.intern("noproc")));
    }
    Ok(RawWord::atom(ATOM_OK))
}

fn tuple3_elements(
    heap: &dreamvm_core_heap::region::RegionOwner,
    w: RawWord,
) -> Option<[RawWord; 3]> {
    if w.tag() != TAG_TUPLE {
        return None;
    }
    heap.with_turn_read(w, |read, bw| {
        if read.tuple_arity(bw)? != 3 {
            return None;
        }
        Some([
            read.tuple_element_1based(bw, 1)?.raw(),
            read.tuple_element_1based(bw, 2)?.raw(),
            read.tuple_element_1based(bw, 3)?.raw(),
        ])
    })
    .flatten()
}
