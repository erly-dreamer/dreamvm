//! Interpreter-based same-pid apply from an async Rust home.
#![cfg(feature = "beam")]
#![recursion_limit = "256"]
mod common;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime};
use erly_symbols::Atom;
use std::{sync::Arc, time::Duration};

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).unwrap()
}

fn runtime() -> SchedulerRuntime {
    let mut scheduler = common::scheduler_on_node(
        AtomTable::default(),
        BifTable::new(),
        Some("async-apply@host"),
    );
    for name in [
        "convergence_apply_identity",
        "convergence_apply_mailbox",
        "convergence_apply_pdict",
        "convergence_apply_exception",
    ] {
        let parsed =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
        let module = dreamvm_ir::lower(&parsed, &BifTable::new()).unwrap();
        let activated = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        scheduler.register_module(activated);
    }
    SchedulerRuntime::spawn(scheduler).unwrap()
}

#[test]
fn async_apply_uses_the_original_pid_and_returns_to_its_rust_body() {
    let runtime = runtime();
    let (done, received) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let result = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            let result = dreamvm_etf::owned_to_etf(result).unwrap();
            assert_eq!(result, erly_etf::Term::Pid(context.self_pid().to_erly()));
            context.send(context.self_pid(), 17_u64).unwrap();
            assert!(matches!(
                context.recv::<u64>().await,
                Some(dreamvm_messaging::Delivery::Info(17))
            ));
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received
        .recv_timeout(Duration::from_secs(5))
        .expect("same-pid apply returns to its original body");
    let _ = process;
}
