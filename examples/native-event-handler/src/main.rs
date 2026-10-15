//! Rust callbacks run inside OTP's actual gen_event process. OTP owns the loop
//! and handler state; Rust supplies ordinary module:function/arity callbacks.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_native::bif::{
    BifArgs, ExceptionSpec, NativeCall, NativeOutcome, ProcessBifContext, bif, bif_module,
};
use dreamvm_native::imports::beam_module;
use dreamvm_native::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(5);
// An observation of the error hook, not the handler's state. That state is
// always the integer passed by gen_event in the original process heap.
static ERROR_TERMINATIONS: AtomicUsize = AtomicUsize::new(0);
bif_module!("native_event_handler");

fn count(args: BifArgs<'_>, index: usize) -> Option<i64> {
    args.with_term_ref(index, |value| value.as_small())
        .ok()
        .flatten()
        .filter(|value| *value >= 0)
}
fn is_atom(args: BifArgs<'_>, index: usize, expected: &str) -> bool {
    args.with_term_ref(index, |value| value.as_atom())
        .ok()
        .and_then(Result::ok)
        .flatten()
        .is_some_and(|atom| atom.as_str() == expected)
}

#[bif(arity = 1)]
fn init<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    if count(args, 0).is_none() {
        return call.raise(ExceptionSpec::Badarg).expect("one terminal");
    }
    call.return_built(args, &[0], |builder| {
        let ok = builder.atom(atom("ok"))?;
        let state = builder.argument(0)?;
        let result = builder.tuple(&[ok, state])?;
        builder.select(result)
    })
    .expect("return initial handler state")
}

#[bif(arity = 2)]
fn handle_event<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    let Some(next) = count(args, 1).and_then(|value| value.checked_add(1)) else {
        return call.raise(ExceptionSpec::Badarg).expect("one terminal");
    };
    if !is_atom(args, 0, "increment") {
        return call.raise(ExceptionSpec::Badarg).expect("one terminal");
    }
    call.return_built(args, &[], |builder| {
        let ok = builder.atom(atom("ok"))?;
        let state = builder.small(next)?;
        let result = builder.tuple(&[ok, state])?;
        builder.select(result)
    })
    .expect("return next handler state")
}

#[bif(arity = 2, wants_process = true)]
fn handle_call<'call>(
    pid: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if !is_atom(args, 0, "inspect") || count(args, 1).is_none() {
        return call.raise(ExceptionSpec::Badarg).expect("one terminal");
    }
    call.return_built(args, &[1], |builder| {
        let ok = builder.atom(atom("ok"))?;
        let pid = builder.pid(pid.clone())?;
        let state = builder.argument(0)?;
        let reply = builder.tuple(&[pid, state])?;
        let result = builder.tuple(&[ok, reply, state])?;
        builder.select(result)
    })
    .expect("reply as the original event manager")
}

#[bif(arity = 2)]
fn handle_info<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_built(args, &[1], |builder| {
        let ok = builder.atom(atom("ok"))?;
        let state = builder.argument(0)?;
        let result = builder.tuple(&[ok, state])?;
        builder.select(result)
    })
    .expect("preserve handler state")
}

#[bif(arity = 2, wants_process = true)]
fn terminate<'call>(
    pid: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let normal = is_atom(args, 0, "normal");
    let caught_badarg = args
        .with_term_ref(0, |reason| {
            let tag = reason
                .with_tuple_element(0, |tag| tag.as_atom())
                .ok()??
                .ok()??;
            if tag.as_str() != "error" {
                return None;
            }
            reason
                .with_tuple_element(1, |caught| {
                    let exit = caught
                        .with_tuple_element(0, |tag| tag.as_atom())
                        .ok()??
                        .ok()??;
                    if exit.as_str() != "EXIT" {
                        return None;
                    }
                    caught
                        .with_tuple_element(1, |failure| {
                            let badarg = failure
                                .with_tuple_element(0, |tag| tag.as_atom())
                                .ok()??
                                .ok()??;
                            Some(badarg.as_str() == "badarg")
                        })
                        .ok()
                        .flatten()
                        .flatten()
                })
                .ok()
                .flatten()
                .flatten()
        })
        .ok()
        .flatten()
        .unwrap_or(false);
    if (!normal && !caught_badarg) || (caught_badarg && count(args, 1) != Some(0)) {
        return call.raise(ExceptionSpec::Badarg).expect("one terminal");
    }
    let outcome = call
        .return_built(args, &[1], |builder| {
            let pid = builder.pid(pid.clone())?;
            let state = builder.argument(0)?;
            let result = builder.tuple(&[pid, state])?;
            builder.select(result)
        })
        .expect("return final original handler state");
    if caught_badarg {
        ERROR_TERMINATIONS.fetch_add(1, Ordering::SeqCst);
    }
    outcome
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
        VmConfig::new().library_dirs([std::path::PathBuf::from(otp_root).join("lib")]),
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
