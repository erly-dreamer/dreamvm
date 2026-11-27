//! A group restart never restarts a temporary sibling: supervisor.erl's
//! `terminate_children/2` removes terminated temporary children.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{
    Child, ProcessSpec, RestartType, ShutdownOutcome, SupervisorSpec, SupervisorStrategy, Vm,
    VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;

/// A child that counts its starts and exits on a `crash` message.
fn counted(id: &str, starts: &Arc<AtomicUsize>) -> Child {
    let starts = Arc::clone(starts);
    let name = atom(id);
    Child::process(atom(id), move || {
        starts.fetch_add(1, Ordering::SeqCst);
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            while let Some(delivery) = ctx.recv::<OwnedTerm>().await {
                if matches!(delivery, dreamvm_host_runtime::Delivery::Info(ref t)
                    if t.as_atom() == Some(atom("crash")))
                {
                    return Err(dreamvm_host_runtime::ProcessExit::stop("crashed"));
                }
            }
            Ok(())
        })
        .registered(name.clone())
    })
}

fn wait_for(counter: &AtomicUsize, value: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while counter.load(Ordering::SeqCst) < value {
        assert!(Instant::now() < deadline, "child restarts");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn group_restarts_skip_terminated_temporary_siblings() {
    for strategy in [
        SupervisorStrategy::OneForAll,
        SupervisorStrategy::RestForOne,
    ] {
        let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
        let (first, temporary, last) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let _sup = vm
            .node()
            .spawn_supervisor_blocking(
                SupervisorSpec::new()
                    .strategy(strategy)
                    .intensity(5, Duration::from_secs(60))
                    .child(counted("group_first", &first))
                    .child(counted("group_temporary", &temporary).restart(RestartType::Temporary))
                    .child(counted("group_last", &last)),
            )
            .expect("supervisor starts");
        vm.node()
            .send_blocking("group_first", atom("crash"))
            .expect("crash the first child");
        wait_for(&first, 2);
        wait_for(&last, 2);
        assert_eq!(temporary.load(Ordering::SeqCst), 1, "{strategy:?}");
        assert!(
            vm.node().whereis("group_temporary").is_none(),
            "{strategy:?}"
        );
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}
