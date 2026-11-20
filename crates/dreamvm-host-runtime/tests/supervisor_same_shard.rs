//! A supervisor waits for each child's init without blocking its scheduler,
//! so children placed on its own shard still start, as OTP's supervisor awaits
//! `proc_lib`'s init ack.

use std::time::Duration;

use dreamvm_host_runtime::{
    Child, FiberExit, ProcessSpec, ShutdownOutcome, SpawnError, SpecError,
    SupervisorChildStartError, SupervisorSpec, Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;

/// One scheduler puts every child on the supervisor's own shard.
fn one_scheduler_vm() -> Vm {
    Vm::start_blocking(VmConfig::new().schedulers(1)).expect("VM boots")
}

fn ready_worker(id: &str) -> Child {
    Child::process(atom(id), || {
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {}
            Ok(())
        })
    })
}

#[test]
fn children_on_the_supervisors_shard_start() {
    let vm = one_scheduler_vm();
    let sup = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .child(ready_worker("a"))
                .child(ready_worker("b"))
                .child(ready_worker("c"))
                .child(Child::supervisor(
                    atom("nested"),
                    SupervisorSpec::new().child(ready_worker("d")),
                )),
        )
        .expect("every child reports ready");
    let counts = sup.count_children_blocking().expect("supervisor answers");
    assert_eq!(counts.active, 4);
    drop(sup);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_failing_init_is_reported_as_init_failed_not_a_timeout() {
    let vm = one_scheduler_vm();
    let failing = Child::process(atom("bad"), || {
        ProcessSpec::async_task(|_ctx| async move { Err(FiberExit::stop("no_config")) })
    });
    let error = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .child(ready_worker("ok"))
                .child(failing),
        )
        .err()
        .expect("the second child fails its init");
    let SpecError::InitialChild {
        id,
        source:
            SupervisorChildStartError::Spawn {
                source: SpawnError::InitFailed { reason },
            },
    } = &error
    else {
        panic!("expected InitFailed for the failing child, got {error:?}");
    };
    assert_eq!(id, &atom("bad"));
    assert_eq!(reason.as_atom(), Some(atom("no_config")));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn readiness_waits_are_bounded_by_the_init_timeout() {
    let vm = one_scheduler_vm();
    let stuck = Child::process(atom("stuck"), || {
        // Never reports ready: receiving would count as ready.
        ProcessSpec::async_task(|_ctx| std::future::pending::<Result<(), FiberExit>>())
            .init_timeout(Duration::from_millis(100))
    });
    let error = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new().child(stuck))
        .err()
        .expect("the child never reports ready");
    assert!(
        matches!(
            &error,
            SpecError::InitialChild {
                source: SupervisorChildStartError::Spawn {
                    source: SpawnError::InitTimeout { .. }
                },
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
