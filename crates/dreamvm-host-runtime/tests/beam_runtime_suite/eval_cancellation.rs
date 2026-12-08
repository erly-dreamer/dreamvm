//! Dropping an isolated call retires its own processes and reply custody.

use std::time::Duration;

use dreamvm_host_runtime::{Delivery, EntryBudget, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::{OwnedTerm, beam_module};
use erly_symbols::{Atom, Pid};

const WAIT: Duration = Duration::from_secs(3);
const EVAL_TIMEOUT: Duration = Duration::from_secs(20);
const PROBE: &[u8] = include_bytes!("../../fixtures/eval_cancel_probe.beam");

#[beam_module("eval_cancel_probe")]
mod probe {
    #[import]
    pub fn wait_for_reply(watcher: Pid) -> i64;
}

fn config() -> VmConfig {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    VmConfig::new()
        .schedulers(2)
        .library_dir(otp.root().join("lib"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_running_eval_import_or_bounded_eval_kills_its_runner() {
    let vm = Vm::start(config().with_beam_bytes(PROBE))
        .await
        .expect("VM boots");
    let node = vm.node();
    for kind in ["eval", "import", "bounded", "racing"] {
        node.with_process(async |cx| {
            let pid = cx.pid();
            let mut evaluation: std::pin::Pin<Box<dyn Future<Output = ()> + Send>> = match kind {
                "import" => Box::pin(async move { let _ = probe::wait_for_reply(node, pid, EVAL_TIMEOUT).await; }),
                "bounded" => Box::pin(async move {
                    let _ = node.eval_bounded::<i64>("eval_cancel_probe", "wait_for_reply", (pid,), EntryBudget {
                        max_reductions: 100_000,
                        max_idle: EVAL_TIMEOUT,
                    }).await;
                }),
                _ => Box::pin(async move { let _ = node.eval::<i64>("eval_cancel_probe", "wait_for_reply", (pid,), EVAL_TIMEOUT).await; }),
            };
            let Delivery::Info((entered, runner)) = (tokio::select! {
                result = cx.recv_timeout::<(Atom, Pid)>(WAIT) => result.expect("runner announces itself"),
                () = &mut evaluation => panic!("runner finished before receiving its message"),
            }) else { panic!("expected a runner announcement") };
            assert_eq!(entered, atom("runner_entered"));
            let _monitor = cx.monitor(&runner).expect("monitor runner");
            if kind == "racing" {
                cx.send(&runner, atom("finish_eval")).expect("allow runner to complete");
            }
            drop(evaluation);
            let Delivery::Down { reason, .. } = cx.recv_timeout::<OwnedTerm>(WAIT).await.expect("runner exits") else {
                panic!("expected runner DOWN");
            };
            let reason = reason.as_atom().expect("atom exit reason");
            assert!(matches!(reason.as_str(), "killed" | "noproc") || kind == "racing" && reason == atom("normal"));
        }).await.expect("observer runs");
    }
    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_eval_during_autoload_kills_the_loader_before_the_target_runs() {
    let apps = tempfile::tempdir().expect("app directory");
    let ebin = apps.path().join("eval_cancel_probe-0/ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    std::fs::write(ebin.join("eval_cancel_probe.beam"), PROBE).unwrap();
    let vm = Vm::start(config().library_dir(apps.path()))
        .await
        .expect("VM boots");
    let node = vm.node();

    let unpolled = node.eval::<Atom>("eval_cancel_probe", "target", (), EVAL_TIMEOUT);
    drop(unpolled);
    assert!(
        !node
            .eval::<bool>(
                "erlang",
                "function_exported",
                (atom("eval_cancel_probe"), atom("target"), 0_i64),
                WAIT
            )
            .await
            .unwrap()
    );

    node.with_process(async |cx| {
        assert!(cx.apply::<bool>("erlang", "register", (atom("eval_cancel_watcher"), cx.pid())).await.unwrap());
        let mut evaluation = Box::pin(node.eval::<Atom>("eval_cancel_probe", "target", (), EVAL_TIMEOUT));
        let Delivery::Info((entered, on_load)) = (tokio::select! {
            result = cx.recv_timeout::<(Atom, Pid)>(WAIT) => result.expect("on_load announces itself"),
            result = &mut evaluation => panic!("autoload finished before release: {result:?}"),
        }) else { panic!("expected an autoload announcement") };
        assert_eq!(entered, atom("autoload_entered"));

        let pids = cx.apply::<Vec<Pid>>("erlang", "processes", ()).await.expect("process snapshot");
        let mut loader = None;
        for pid in pids {
            let info = cx.apply::<OwnedTerm>("erlang", "process_info", (&pid, atom("initial_call"))).await.expect("initial_call");
            if let Ok((_, (module, function, 3))) = info.decode::<(Atom, (Atom, Atom, i64))>()
                && module == atom("__dreamvm_host") && function == atom("ensure_exported")
            {
                loader = Some(pid);
                break;
            }
        }
        let _monitor = cx.monitor(&loader.expect("autoload helper is still waiting")).expect("monitor loader");
        drop(evaluation);
        let Delivery::Down { reason, .. } = cx.recv_timeout::<OwnedTerm>(WAIT).await.expect("loader exits") else {
            panic!("expected loader DOWN");
        };
        assert!(matches!(reason.as_atom().as_ref().map(Atom::as_str), Some("killed" | "noproc")));
        cx.send(on_load, atom("continue_autoload")).expect("allow on_load to finish");
        let loaded = node.eval::<(Atom, Atom)>("code", "ensure_loaded", (atom("eval_cancel_probe"),), WAIT).await.unwrap();
        assert_eq!(loaded, (atom("module"), atom("eval_cancel_probe")));
        assert!(cx.try_recv::<Atom>().is_err(), "cancelled target did not execute");
    }).await.expect("observer runs");
    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
}
