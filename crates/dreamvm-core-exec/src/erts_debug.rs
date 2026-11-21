//! `erts_debug` BIFs that raise reasons a core BIF cannot (`beam_debug.c`):
//! the dirty-scheduler test BIFs and `instructions/0`.

use dreamvm_core_actor::TurnOutcome;
use dreamvm_core_word::{ATOM_ERROR, RawWord};

use crate::beam_ops::raise_beam_error;
use crate::interp::InterpTurnEnv;

/// `instructions/0`, `dirty_cpu/2`, `dirty_io/2` and `dirty/3`, or `None` for
/// any other `erts_debug` function.
///
/// DREAM's interpreter executes none of OTP's specific instructions, so
/// `instructions/0` lists none. DREAM has no dirty schedulers: `dirty_cpu/2`,
/// `dirty_io/2` and `dirty/3` on a dirty type raise `notsup`. On a normal
/// scheduler `dirty(normal, Op, Arg)` answers the `scheduler` and `error`
/// operations as `dirty_test` does; the stress operations (`copy`, `send`,
/// `wait`, `reschedule` and the exit probes) raise `notsup`.
pub(crate) fn try_eval(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let atoms = env.atoms?;
    let name = |w: RawWord| w.as_atom().and_then(|a| atoms.resolve(a));
    let raise = |env: &mut InterpTurnEnv<'_, '_>, reason: &str| {
        Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(atoms.intern(reason)),
        ))
    };
    Some(match (fname, arity) {
        ("instructions", 0) => Ok(RawWord::nil()),
        ("dirty_cpu" | "dirty_io", 2) => raise(env, "notsup"),
        ("dirty", 3) => match name(env.regs[0]).as_deref() {
            Some("normal") => dirty_normal(env, pc, reds),
            Some("dirty_cpu" | "dirty_io") => raise(env, "notsup"),
            _ => raise(env, "badarg"),
        },
        _ => return None,
    })
}

/// `dirty_test` on a normal scheduler for `dirty(normal, Op, Arg)`.
fn dirty_normal(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let atoms = env.atoms.expect("checked by the caller");
    let (op, arg) = (env.regs[1], env.regs[2]);
    let name = |w: RawWord| w.as_atom().and_then(|a| atoms.resolve(a));
    let reason = match (name(op).as_deref(), name(arg).as_deref()) {
        (Some("scheduler"), Some("type")) => return Ok(RawWord::atom(atoms.intern("normal"))),
        (
            Some("error"),
            Some(r @ ("notsup" | "undef" | "badarith" | "noproc" | "system_limit")),
        ) => r.to_owned(),
        (
            Some(
                "copy"
                | "send"
                | "wait"
                | "reschedule"
                | "ready_wait6_done"
                | "alive_waitexiting"
                | "alive_waitexitingonly",
            ),
            _,
        ) => "notsup".to_owned(),
        _ => "badarg".to_owned(),
    };
    Err(raise_beam_error(
        env,
        pc,
        reds,
        ATOM_ERROR,
        RawWord::atom(atoms.intern(&reason)),
    ))
}
