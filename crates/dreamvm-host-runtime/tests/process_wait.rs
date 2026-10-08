//! Public process lifecycle waits use monitor semantics, not liveness polling.

// Host bodies prove Send and Sync through the canonical Fragment and resident
// effect graph, matching the owning runtime crate's compiler recursion budget.
#![recursion_limit = "256"]

mod common;

use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime, WaitError};
use dreamvm_nif::{
    Decode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession, OwnedTerm,
};
use dreamvm_node_substrate::SelectedNativeExitSource;
#[cfg(not(feature = "beam"))]
use dreamvm_sched::Scheduler;
use erly_symbols::Atom;

fn decode_owned<T: Decode>(source: OwnedTerm) -> T {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        session = match session.resume(256) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve owned source cursor")),
            OwnedDecodeProgress::Ready { value, .. } => return value,
            _ => panic!("decode the exact owned exit reason"),
        };
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn runtime() -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let scheduler = common::scheduler_on_node(
        AtomTable::default(),
        BifTable::new(),
        Some("wait@127.0.0.1"),
    );
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new().expect("qualified test VM clock");
    SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts")
}

fn async_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
}

#[test]
fn async_wait_returns_exact_normal_and_structured_reasons() {
    let vm = runtime();
    let normal = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<Atom>().await;
            Ok(())
        }))
        .expect("spawn normal process");
    let abnormal = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<Atom>().await;
            Err(SelectedNativeExitSource::from_typed((
                atom("shutdown"),
                "finished".to_owned(),
            )))
        }))
        .expect("spawn abnormal process");

    async_runtime().block_on(async {
        let (normal_reason, abnormal_reason, _, _) = tokio::join!(
            normal.wait(),
            abnormal.wait(),
            normal.send(atom("go")),
            abnormal.send(atom("go")),
        );
        assert_eq!(
            decode_owned::<Atom>(normal_reason.expect("normal monitor completion")).as_str(),
            "normal"
        );
        let structured =
            decode_owned::<(Atom, String)>(abnormal_reason.expect("abnormal monitor completion"));
        assert_eq!(structured.0.as_str(), "shutdown");
        assert_eq!(structured.1, "finished");
    });
}

#[test]
fn already_dead_is_noproc_and_multiple_waiters_all_complete() {
    let vm = runtime();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<Atom>().await;
            Ok(())
        }))
        .expect("spawn process");

    async_runtime().block_on(async {
        let first = process.clone();
        let second = process.clone();
        let (one, two, _) = tokio::join!(first.wait(), second.wait(), process.send(atom("go")));
        for reason in [one, two] {
            assert_eq!(
                decode_owned::<Atom>(reason.expect("registered waiter")).as_str(),
                "normal"
            );
        }

        let replacement = vm
            .node()
            .spawn_process(ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                let _ = ctx.recv::<Atom>().await;
                Ok(())
            }))
            .await
            .expect("spawn replacement generation");
        assert_ne!(
            process.pid(),
            replacement.pid(),
            "a reclaimed slot must not revive the stale pid generation"
        );

        assert_eq!(
            decode_owned::<Atom>(process.wait().await.expect("already-dead completion")).as_str(),
            "noproc"
        );
        let (replacement_reason, _) =
            tokio::join!(replacement.wait(), replacement.send(atom("go")));
        assert_eq!(
            decode_owned::<Atom>(replacement_reason.expect("replacement completion")).as_str(),
            "normal"
        );
    });
}

#[test]
fn registration_exit_race_never_hangs() {
    let vm = runtime();
    let rt = async_runtime();
    for iteration in 0..64 {
        let process = vm
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                let _ = ctx.recv::<Atom>().await;
                Ok(())
            }))
            .expect("spawn raced process");
        rt.block_on(async {
            let reason = if iteration % 2 == 0 {
                tokio::time::timeout(Duration::from_secs(2), async {
                    let (reason, _) = tokio::join!(process.wait(), process.send(atom("go")));
                    reason
                })
                .await
                .expect("wait cannot hang")
            } else {
                tokio::time::timeout(Duration::from_secs(2), async {
                    let (_, reason) = tokio::join!(process.send(atom("go")), process.wait());
                    reason
                })
                .await
                .expect("wait cannot hang")
            };
            let reason = reason.expect("monitor completion");
            let reason = decode_owned::<Atom>(reason);
            assert!(matches!(reason.as_str(), "normal" | "noproc"));
        });
    }
}

#[test]
fn blocking_wait_returns_reason_and_obeys_runtime_context_guard() {
    let vm = runtime();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<Atom>().await;
            Ok(())
        }))
        .expect("spawn process");
    let release = process.clone();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        release.send_blocking(atom("go")).expect("release process");
    });
    assert_eq!(
        decode_owned::<Atom>(process.wait_blocking().expect("blocking wait")).as_str(),
        "normal"
    );
    thread.join().expect("release thread");

    let current_thread = async_runtime();
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        current_thread.block_on(async { process.wait_blocking() })
    }));
    assert!(
        panic.is_err(),
        "blocking wait must reject current-thread Tokio"
    );

    let multi_thread = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("multi-thread runtime");
    assert_eq!(
        decode_owned::<Atom>(
            multi_thread
                .block_on(async { process.wait_blocking() })
                .expect("blocking wait hands off a multi-thread worker")
        )
        .as_str(),
        "noproc"
    );
}

#[test]
fn blocking_wait_timeout_is_bounded_and_does_not_stop_the_process() {
    let vm = runtime();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<Atom>().await;
            Ok(())
        }))
        .expect("spawn parked process");

    assert!(matches!(
        process.wait_timeout_blocking(Duration::from_millis(20)),
        Err(WaitError::Timeout)
    ));
    assert!(
        process
            .summary_blocking()
            .expect("read process state after timeout")
            .is_some(),
        "timed-out wait must leave the process running"
    );

    let release = process.clone();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        release.send_blocking(atom("go")).expect("release process");
    });
    assert_eq!(
        decode_owned::<Atom>(
            process
                .wait_timeout_blocking(Duration::from_secs(2))
                .expect("later wait observes process exit")
        )
        .as_str(),
        "normal"
    );
    thread.join().expect("release thread");
}

#[test]
fn async_wait_timeout_is_bounded_and_does_not_stop_the_process() {
    let vm = runtime();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<Atom>().await;
            Ok(())
        }))
        .expect("spawn parked process");

    async_runtime().block_on(async {
        assert!(matches!(
            process.wait_timeout(Duration::from_millis(20)).await,
            Err(WaitError::Timeout)
        ));
        assert!(
            process
                .summary()
                .await
                .expect("read process state after timeout")
                .is_some(),
            "timed-out wait must leave the process running"
        );

        let (reason, _) = tokio::join!(
            process.wait_timeout(Duration::from_secs(2)),
            process.send(atom("go")),
        );
        assert_eq!(
            decode_owned::<Atom>(reason.expect("later wait observes process exit")).as_str(),
            "normal"
        );
    });
}

#[test]
fn vm_stop_closes_an_established_wait_and_rejects_later_ingress() {
    let vm = runtime();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<Atom>().await;
            Ok(())
        }))
        .expect("spawn parked process");
    let stale_handle = process.clone();
    let rt = async_runtime();
    let task = rt.spawn(async move { process.wait().await });
    rt.block_on(async { tokio::time::sleep(Duration::from_millis(20)).await });
    drop(vm);

    assert!(matches!(
        rt.block_on(task).expect("wait task joins"),
        Err(WaitError::VmStopped)
    ));
    assert!(matches!(
        rt.block_on(stale_handle.wait()),
        Err(WaitError::VmStopped)
    ));
}
