//! A same-pid apply resolves `M:F(Args)` as `erlang:apply/3` does: loaded
//! exports, BIF exports, `error_handler` autoload of an unloaded module, and
//! `undef` with OTP's stack shape otherwise.
//!
//! Every case runs its apply inside a fiber or async home, so the whole file
//! needs one of those features.

#![cfg(any(feature = "fiber", feature = "tokio"))]

#[cfg(feature = "fiber")]
use std::sync::mpsc;
use std::time::Duration;

#[cfg(feature = "tokio")]
use dreamvm_bif_macro::bif;
#[cfg(feature = "fiber")]
use dreamvm_host_runtime::FiberApplyError;
#[cfg(feature = "tokio")]
use dreamvm_host_runtime::reentrant_bif::{BifAsyncCtx, BifCallError};
#[cfg(feature = "tokio")]
use dreamvm_host_runtime::{Delivery, DownObject, EvalError};
use dreamvm_host_runtime::{ProcessSpec, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
#[cfg(feature = "tokio")]
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(5);

/// A VM with the pinned OTP libraries on its code path, as `erl` has.
fn otp_vm() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib")))
        .expect("VM boots with OTP on the code path")
}

#[cfg(feature = "tokio")]
fn caller() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("caller runtime")
}

/// `true` when `err` is `error:undef`.
#[cfg(feature = "tokio")]
fn is_undef(err: &EvalError) -> bool {
    matches!(err, EvalError::Raised { class, reason, .. }
        if class.to_string() == "error" && reason.as_atom() == Some(atom("undef")))
}

#[cfg(feature = "tokio")]
#[bif(module = "borrowed_apply_probe", name = "echo", typed)]
async fn echo_borrowed_args(ctx: &mut BifAsyncCtx<'_>) -> Result<String, BifCallError> {
    let call = {
        let text = String::from("BIF");
        let args = [text.as_str()];
        ctx.apply::<String>("erlang", "iolist_to_binary", args.as_slice())
    };
    call.await
}

#[test]
#[cfg(feature = "tokio")]
fn eval_and_apply_futures_outlive_borrowed_arguments() {
    let vm = otp_vm();
    let node = vm.node();
    caller().block_on(async {
        let evaluation = {
            let node = node.clone();
            let text = String::from("eval");
            node.eval::<String>("erlang", "iolist_to_binary", (text.as_str(),), TIMEOUT)
        };
        assert_eq!(evaluation.await.unwrap(), "eval");

        node.with_process(async |ctx| {
            let call = {
                let module = String::from("erlang");
                let function = String::from("iolist_to_binary");
                let text = String::from("apply");
                ctx.apply::<String>(&module, &function, (text.as_str(),))
            };
            assert_eq!(call.await.unwrap(), "apply");
            let echoed: String = ctx.apply("borrowed_apply_probe", "echo", ()).await.unwrap();
            assert_eq!(echoed, "BIF");
        })
        .await
        .expect("borrowed process");
    });
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "tokio")]
fn async_apply_resolves_bifs_unloaded_modules_and_undef() {
    let vm = otp_vm();
    let node = vm.node().clone();
    caller()
        .block_on(node.with_process(async |ctx| {
            // A BIF export.
            assert_eq!(
                ctx.apply::<i64>("erlang", "abs", &[-5_i64]).await.unwrap(),
                5
            );
            match ctx
                .apply_caught::<OwnedTerm>("erlang", "error", &[atom("boom")])
                .await
            {
                Err(EvalError::Raised { class, reason, .. }) => {
                    assert_eq!(class.to_string(), "error");
                    assert_eq!(reason.as_atom(), Some(atom("boom")));
                }
                other => panic!("erlang:error/1 raises its reason, got {other:?}"),
            }

            // An OTP module nothing has loaded yet is autoloaded on first call.
            let loaded: bool = ctx
                .apply("erlang", "module_loaded", &[atom("queue")])
                .await
                .unwrap();
            assert!(!loaded, "queue starts unloaded");
            let queue = (vec![7_i64], Vec::<i64>::new());
            assert_eq!(
                ctx.apply::<i64>("queue", "head", &[queue]).await.unwrap(),
                7
            );

            // Truly undefined functions, in an unknown module and in `erlang`.
            for (module, function) in [("dream_no_such_module", "f"), ("erlang", "no_such_bif")] {
                let err = ctx
                    .apply_caught::<OwnedTerm>(module, function, &[1_i64])
                    .await
                    .expect_err("undefined function raises");
                assert!(is_undef(&err), "{module}:{function}/1 raised {err:?}");
            }
        }))
        .expect("borrowed process");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "tokio")]
fn an_uncaught_undef_exits_with_the_call_on_the_stack() {
    let vm = otp_vm();
    let node = vm.node().clone();
    let applier = node
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>().await;
            let _: Result<OwnedTerm, _> = ctx.apply("dream_no_such_module", "f", &[1_i64]).await;
            Ok(())
        }))
        .expect("applier starts");
    let target = applier.pid().clone();
    let reason = caller()
        .block_on(node.with_process(async |watcher| {
            watcher.monitor(&target).expect("monitor applier");
            watcher.send(&target, atom("go")).expect("send");
            match watcher.recv_timeout::<OwnedTerm>(TIMEOUT).await {
                Ok(Delivery::Down {
                    object: DownObject::Pid(pid),
                    reason,
                    ..
                }) if pid == target => reason,
                other => panic!("expected the applier's DOWN, got {other:?}"),
            }
        }))
        .expect("watcher");
    // OTP: `{undef, [{M, F, Args, []} | _]}`.
    let (tag, stack) = reason
        .decode::<(Atom, Vec<OwnedTerm>)>()
        .expect("{undef, Stack}");
    assert_eq!(tag, atom("undef"));
    let (module, function, args, location) = stack
        .first()
        .expect("a stack frame")
        .decode::<(Atom, Atom, Vec<i64>, Vec<OwnedTerm>)>()
        .expect("{M, F, Args, Location}");
    assert_eq!(
        (module, function, args),
        (atom("dream_no_such_module"), atom("f"), vec![1])
    );
    assert!(location.is_empty());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "fiber")]
fn fiber_apply_resolves_bifs_unloaded_modules_and_undef() {
    let vm = otp_vm();
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let abs = fiber.apply::<i64>("erlang", "abs", &[-5_i64]);
            let boom = fiber.apply_caught::<OwnedTerm>("erlang", "error", &[atom("boom")]);
            let queue = fiber.apply::<Vec<i64>>("queue", "to_list", &[(vec![2_i64], vec![1_i64])]);
            let undef = fiber.apply_caught::<OwnedTerm>("dream_no_such_module", "f", &[1_i64]);
            let _ = tx.send((abs, boom, queue, undef));
            Ok(())
        }))
        .expect("fiber starts");
    let (abs, boom, queue, undef) = rx.recv_timeout(TIMEOUT).expect("fiber reports");
    assert_eq!(abs.unwrap(), 5);
    match boom {
        Err(FiberApplyError::Caught { class, reason, .. }) => {
            assert_eq!(class.to_string(), "error");
            assert_eq!(reason.as_atom(), Some(atom("boom")));
        }
        other => panic!("erlang:error/1 raises its reason, got {other:?}"),
    }
    assert_eq!(queue.unwrap(), vec![1, 2]);
    assert!(
        matches!(&undef, Err(FiberApplyError::Undef { module, function, arity: 1 })
            if module == "dream_no_such_module" && function == "f")
            || matches!(&undef, Err(FiberApplyError::Caught { reason, .. })
                if reason.as_atom() == Some(atom("undef"))),
        "undefined function raises undef, got {undef:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
