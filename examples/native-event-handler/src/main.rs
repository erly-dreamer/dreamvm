//! Rust callbacks run inside OTP's actual gen_event process. OTP owns the loop
//! and handler state; Rust supplies ordinary module:function/arity callbacks.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_native::bif::{BifErr, BifRet, BifVal, CoreBifEnv, bif, bif_module};
use dreamvm_native::codec::{Encode, RawWord, encode_to_bif_ctx};
use dreamvm_native::imports::beam_module;
use dreamvm_native::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(5);
// An observation of the error hook, not the handler's state. That state is
// always the integer passed by gen_event in the original process heap.
static ERROR_TERMINATIONS: AtomicUsize = AtomicUsize::new(0);
bif_module!("native_event_handler");

/// The handler state: a non-negative small integer.
fn count(args: &[BifVal<'_>], index: usize) -> Option<i64> {
    args[index].as_small().filter(|value| *value >= 0)
}

/// Whether argument `index` is the atom `expected`.
fn is_atom(
    env: &CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    index: usize,
    expected: &str,
) -> bool {
    args[index]
        .as_atom()
        .and_then(|id| env.atoms.with_str(id, |name| name == expected))
        .unwrap_or(false)
}

/// Build `value` on the calling process heap and return it.
fn reply<'call, T: Encode>(env: &mut CoreBifEnv<'_, 'call, '_>, value: &T) -> BifRet<'call> {
    match encode_to_bif_ctx(value, env.ctx, env.atoms) {
        Ok(term) => BifRet::ok(term),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

#[bif(arity = 1)]
fn init<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(state) = count(args, 0) else {
        return BifRet::err(BifErr::BadArg);
    };
    reply(env, &(atom("ok"), state))
}

#[bif(arity = 2)]
fn handle_event<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(next) = count(args, 1).and_then(|value| value.checked_add(1)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !is_atom(env, args, 0, "increment") {
        return BifRet::err(BifErr::BadArg);
    }
    reply(env, &(atom("ok"), next))
}

/// `env.self_pid` is the calling process: the original gen_event manager.
#[bif(arity = 2)]
fn handle_call<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(state) = count(args, 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !is_atom(env, args, 0, "inspect") {
        return BifRet::err(BifErr::BadArg);
    }
    let manager: RawWord = env.self_pid;
    reply(env, &(atom("ok"), (manager, state), state))
}

#[bif(arity = 2)]
fn handle_info<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(state) = count(args, 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    reply(env, &(atom("ok"), state))
}

// OTP gen_event calls terminate with `normal` on delete_handler/3 and with
// `{error, {'EXIT', {Reason, Stack}}}` after a callback raised. The argument
// slice carries the reason as a term word; a boxed (non-atom) reason is that
// error tuple.
#[bif(arity = 2)]
fn terminate<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let normal = is_atom(env, args, 0, "normal");
    let caught_error = args[0].as_atom().is_none() && args[0].as_small().is_none();
    let Some(state) = count(args, 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    if (!normal && !caught_error) || (caught_error && state != 0) {
        return BifRet::err(BifErr::BadArg);
    }
    if caught_error {
        ERROR_TERMINATIONS.fetch_add(1, Ordering::SeqCst);
    }
    let manager: RawWord = env.self_pid;
    reply(env, &(manager, state))
}

#[beam_module("gen_event")]
mod event_manager {
    #[import]
    pub(super) fn start() -> (Atom, Pid);
    #[import]
    pub(super) fn add_handler(manager: Pid, handler: Atom, initial: u64) -> Atom;
    #[import]
    pub(super) fn sync_notify(manager: Pid, event: Atom) -> Atom;
    #[import]
    pub(super) fn call(manager: Pid, handler: Atom, request: Atom) -> (Pid, u64);
    #[import]
    pub(super) fn delete_handler(manager: Pid, handler: Atom, reason: Atom) -> (Pid, u64);
    #[import]
    pub(super) fn which_handlers(manager: Pid) -> Vec<Atom>;
    #[import]
    pub(super) fn stop(manager: Pid) -> Atom;
}
#[beam_module("erlang")]
mod process {
    #[import]
    pub(super) fn is_process_alive(pid: Pid) -> bool;
    #[import]
    pub(super) fn function_exported(module: Atom, function: Atom, arity: u32) -> bool;
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let otp_root =
        std::env::var_os("DREAM_OTP_ROOT").ok_or("set DREAM_OTP_ROOT to `mise where erlang`")?;
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(std::path::PathBuf::from(otp_root).join("lib"))
            .start_application("kernel"),
    )?;
    let node = vm.node();
    let (ok, manager) = event_manager::start_blocking(node, TIMEOUT)?;
    assert_eq!(ok, atom("ok"));
    let handler = atom("native_event_handler");
    assert!(process::function_exported_blocking(
        node,
        handler.clone(),
        atom("terminate"),
        2,
        TIMEOUT
    )?);
    assert_eq!(
        event_manager::add_handler_blocking(node, manager.clone(), handler.clone(), 0, TIMEOUT)?,
        atom("ok")
    );
    assert_eq!(
        event_manager::sync_notify_blocking(node, manager.clone(), atom("increment"), TIMEOUT)?,
        atom("ok")
    );
    assert_eq!(
        event_manager::call_blocking(
            node,
            manager.clone(),
            handler.clone(),
            atom("inspect"),
            TIMEOUT
        )?,
        (manager.clone(), 1)
    );
    println!("event state: same_pid=true count=1");
    assert_eq!(
        event_manager::delete_handler_blocking(
            node,
            manager.clone(),
            handler.clone(),
            atom("normal"),
            TIMEOUT
        )?,
        (manager.clone(), 1)
    );
    assert!(event_manager::which_handlers_blocking(node, manager.clone(), TIMEOUT)?.is_empty());
    println!("normal removal: true");
    assert_eq!(
        event_manager::add_handler_blocking(node, manager.clone(), handler, 0, TIMEOUT)?,
        atom("ok")
    );
    assert_eq!(
        event_manager::sync_notify_blocking(node, manager.clone(), atom("fail"), TIMEOUT)?,
        atom("ok")
    );
    assert_eq!(ERROR_TERMINATIONS.load(Ordering::SeqCst), 1);
    assert!(event_manager::which_handlers_blocking(node, manager.clone(), TIMEOUT)?.is_empty());
    assert!(process::is_process_alive_blocking(
        node,
        manager.clone(),
        TIMEOUT
    )?);
    println!("callback error: handler_removed=true manager_alive=true");
    assert_eq!(
        event_manager::stop_blocking(node, manager, TIMEOUT)?,
        atom("ok")
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    println!("shutdown: Drained");
    Ok(())
}
