//! A registered process's name exists before its body runs, as OTP's `gen`
//! registers before `init`, so a process that reports itself started can be
//! reached by name at once.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{
    Child, ProcessSpec, RestartType, ShutdownOutcome, SupervisorSpec, Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Pid;

const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn each_home_is_registered_before_its_body_reports() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let (tx, rx) = mpsc::channel::<Pid>();

    let thread_tx = tx.clone();
    node.spawn_process_blocking(
        ProcessSpec::thread(move |mut ctx| {
            let _ = thread_tx.send(ctx.self_pid());
            ctx.ready();
            while ctx.recv::<OwnedTerm>().is_some() {}
            Ok(())
        })
        .registered(atom("early_thread")),
    )
    .expect("thread starts");
    let first = rx.recv_timeout(TIMEOUT).expect("thread reports");
    assert_eq!(
        node.whereis("early_thread").map(|h| h.pid().clone()),
        Some(first)
    );

    let async_tx = tx.clone();
    node.spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            let _ = async_tx.send(ctx.self_pid());
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {}
            Ok(())
        })
        .registered(atom("early_async")),
    )
    .expect("async task starts");
    let first = rx.recv_timeout(TIMEOUT).expect("async task reports");
    assert_eq!(
        node.whereis("early_async").map(|h| h.pid().clone()),
        Some(first)
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_restarted_registered_child_is_reachable_by_name_when_it_reports() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let (tx, rx) = mpsc::channel::<Pid>();
    let child = Child::process(atom("worker"), move || {
        let tx = tx.clone();
        ProcessSpec::thread(move |mut ctx| {
            let _ = tx.send(ctx.self_pid());
            ctx.ready();
            match ctx.recv::<OwnedTerm>() {
                Some(dreamvm_host_runtime::Delivery::Info(msg))
                    if msg.as_atom() == Some(atom("crash")) =>
                {
                    Err(dreamvm_host_runtime::FiberExit::stop("crashed"))
                }
                _ => Ok(()),
            }
        })
        .registered(atom("named_worker"))
    })
    .restart(RestartType::Permanent);
    let _sup = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(100, Duration::from_secs(60))
                .child(child),
        )
        .expect("supervisor starts");

    for _ in 0..10 {
        let reported = rx.recv_timeout(TIMEOUT).expect("worker reports");
        let named = node.whereis("named_worker").map(|h| h.pid().clone());
        assert_eq!(named, Some(reported), "registered before it reported");
        node.send_blocking("named_worker", atom("crash"))
            .expect("the registered name resolves");
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
