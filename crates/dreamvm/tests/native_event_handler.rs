//! Rust callbacks running inside OTP's real `gen_event` process via
//! `CoreBifEnv`, differentially verified against the committed stock OTP
//! `native_event_handler.beam` fixture.

#![cfg(all(feature = "actors", feature = "beam-core"))]
#![forbid(unsafe_code)]

use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm::bif::{BifErr, BifRet, BifVal, bif, bif_module};
use dreamvm::codec::Encode;
use dreamvm::codec::raw::{RawWord, encode_to_bif_ctx};
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_core_bif::CoreBifEnv;

const TIMEOUT: Duration = Duration::from_secs(5);
const EXPECTED: &[&str] = &[
    "event state: same_pid=true count=1",
    "normal removal: true",
    "callback error: handler_removed=true manager_alive=true",
];

static ERROR_TERMINATIONS: AtomicUsize = AtomicUsize::new(0);
bif_module!("native_event_handler_test");

fn count(args: &[BifVal<'_>], index: usize) -> Option<i64> {
    args[index].as_small().filter(|value| *value >= 0)
}

fn is_atom(
    env: &CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    index: usize,
    expected: &str,
) -> bool {
    args[index]
        .as_atom(dreamvm_core_bif::BIF_RAW)
        .and_then(|id| env.meta.atoms.with_str(id, |name| name == expected))
        .unwrap_or(false)
}

fn reply<'call, T: Encode>(env: &mut CoreBifEnv<'_, 'call, '_>, value: &T) -> BifRet<'call> {
    match encode_to_bif_ctx(value, env.ctx, env.meta.atoms) {
        Ok(term) => BifRet::ok(term),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

#[bif(raw, arity = 1)]
fn init<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(state) = count(args, 0) else {
        return BifRet::err(BifErr::BadArg);
    };
    reply(env, &(atom("ok"), state))
}

#[bif(raw, arity = 2)]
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

#[bif(raw, arity = 2)]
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
    let manager: RawWord = env.meta.self_pid;
    reply(env, &(atom("ok"), (manager, state), state))
}

#[bif(raw, arity = 2)]
fn handle_info<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(state) = count(args, 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    reply(env, &(atom("ok"), state))
}

#[bif(raw, arity = 2)]
fn terminate<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let normal = is_atom(env, args, 0, "normal");
    let caught_error =
        args[0].as_atom(dreamvm_core_bif::BIF_RAW).is_none() && args[0].as_small().is_none();
    let Some(state) = count(args, 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    if (!normal && !caught_error) || (caught_error && state != 0) {
        return BifRet::err(BifErr::BadArg);
    }
    if caught_error {
        ERROR_TERMINATIONS.fetch_add(1, Ordering::SeqCst);
    }
    let manager: RawWord = env.meta.self_pid;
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

fn stock_observations(output: &Output) -> Vec<String> {
    assert!(
        output.status.success(),
        "stock OTP gen_event failed: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| EXPECTED.iter().any(|expected| line == expected))
        .map(str::to_owned)
        .collect()
}

#[test]
fn rust_gen_event_callbacks_match_stock_otp_handler_ownership() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");

    // 1. Run the committed pure-Erlang gen_event handler on stock OTP.
    let ebin = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        ebin.path().join("native_event_handler.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("native_event_handler"),
    )
    .expect("stage fixture");
    let mut stock_cmd = Command::new(otp.executable("erl").expect("erl executable"));
    stock_cmd
        .args(["+S", "2", "-noshell", "-noinput", "-pa"])
        .arg(ebin.path())
        .args(["-eval", "ok=native_event_handler:run(),halt(0)."]);
    let stock = dreamvm_test::toolchain::output_bounded(&mut stock_cmd, Duration::from_secs(15));
    let stock_lines = stock_observations(&stock);
    assert_eq!(stock_lines, EXPECTED);

    // 2. Run the linked Rust `CoreBifEnv` callbacks inside DREAM's OTP `gen_event`
    // process without putting `native_event_handler.beam` on DREAM's code path.
    ERROR_TERMINATIONS.store(0, Ordering::SeqCst);
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .start_application("kernel"),
    )
    .expect("VM boots");
    let node = vm.node();
    let mut dream_lines = Vec::new();

    let (ok, manager) = event_manager::start_blocking(node, TIMEOUT).expect("gen_event:start");
    assert_eq!(ok, atom("ok"));
    let handler = atom("native_event_handler_test");
    assert!(
        process::function_exported_blocking(node, handler.clone(), atom("terminate"), 2, TIMEOUT)
            .expect("function_exported")
    );
    assert_eq!(
        event_manager::add_handler_blocking(node, manager.clone(), handler.clone(), 0, TIMEOUT)
            .expect("add_handler"),
        atom("ok")
    );
    assert_eq!(
        event_manager::sync_notify_blocking(node, manager.clone(), atom("increment"), TIMEOUT)
            .expect("sync_notify increment"),
        atom("ok")
    );
    assert_eq!(
        event_manager::call_blocking(
            node,
            manager.clone(),
            handler.clone(),
            atom("inspect"),
            TIMEOUT,
        )
        .expect("call inspect"),
        (manager.clone(), 1)
    );
    dream_lines.push("event state: same_pid=true count=1".to_owned());

    assert_eq!(
        event_manager::delete_handler_blocking(
            node,
            manager.clone(),
            handler.clone(),
            atom("normal"),
            TIMEOUT,
        )
        .expect("delete_handler"),
        (manager.clone(), 1)
    );
    assert!(
        event_manager::which_handlers_blocking(node, manager.clone(), TIMEOUT)
            .expect("which_handlers")
            .is_empty()
    );
    dream_lines.push("normal removal: true".to_owned());

    assert_eq!(
        event_manager::add_handler_blocking(node, manager.clone(), handler, 0, TIMEOUT)
            .expect("re-add handler"),
        atom("ok")
    );
    assert_eq!(
        event_manager::sync_notify_blocking(node, manager.clone(), atom("fail"), TIMEOUT)
            .expect("sync_notify fail"),
        atom("ok")
    );
    assert_eq!(ERROR_TERMINATIONS.load(Ordering::SeqCst), 1);
    assert!(
        event_manager::which_handlers_blocking(node, manager.clone(), TIMEOUT)
            .expect("which_handlers after error")
            .is_empty()
    );
    assert!(
        process::is_process_alive_blocking(node, manager.clone(), TIMEOUT)
            .expect("manager stays alive")
    );
    dream_lines.push("callback error: handler_removed=true manager_alive=true".to_owned());

    assert_eq!(
        event_manager::stop_blocking(node, manager, TIMEOUT).expect("gen_event:stop"),
        atom("ok")
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(dream_lines, stock_lines);
}
