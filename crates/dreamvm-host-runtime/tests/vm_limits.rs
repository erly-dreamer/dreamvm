//! `VmConfig` process and atom limits behave like `erl +P` and `+t`.

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_host_runtime::{
    AtomInternError, AtomLimit, LimitError, ProcessLimit, ProcessSpec, ShutdownOutcome, SpawnError,
    Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;

const TIMEOUT: Duration = Duration::from_secs(10);

fn system_info(vm: &Vm, item: &str) -> i64 {
    vm.node()
        .eval_blocking("erlang", "system_info", &[atom(item)], TIMEOUT)
        .expect("system_info answers")
}

/// A native process that idles until killed.
fn idle() -> ProcessSpec<dreamvm_host_runtime::home::AsyncTask> {
    ProcessSpec::async_task(|mut ctx| async move {
        ctx.ready();
        while ctx.recv::<OwnedTerm>().await.is_some() {}
        Ok(())
    })
}

#[test]
fn native_spawns_count_against_the_process_limit() {
    let limit = ProcessLimit::new(1_024).expect("erl accepts +P 1024");
    let vm = Vm::start_blocking(VmConfig::new().process_limit(limit)).expect("VM boots");
    let node = vm.node();
    assert_eq!(system_info(&vm, "process_limit"), 1_024);

    let mut spawned = Vec::new();
    let refusal = loop {
        match node.spawn_process_blocking(idle()) {
            Ok(handle) => spawned.push(handle),
            Err(error) => break error,
        }
        assert!(
            spawned.len() <= 1_024,
            "the limit admits at most 1024 processes"
        );
    };
    assert!(
        matches!(refusal, SpawnError::ProcessLimitReached),
        "{refusal:?}"
    );

    // Free one slot for the eval runner; the count then fills the table again.
    let last = spawned.pop().expect("at least one native process");
    assert!(last.exit("kill"));
    while last.is_alive() {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(system_info(&vm, "process_count"), 1_024);

    for handle in &spawned {
        handle.exit("kill");
    }
    drop((spawned, last));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn limits_take_erl_ranges_and_rounding() {
    assert_eq!(
        ProcessLimit::new(100_000).map(ProcessLimit::get),
        Ok(131_072)
    );
    assert_eq!(
        ProcessLimit::new(1_023),
        Err(LimitError {
            requested: 1_023,
            min: 1_024,
            max: (1 << 27) - 1,
        })
    );
    assert!(AtomLimit::new(8_191).is_err());
    assert!(AtomLimit::new(1 << 31).is_err());

    let limit = AtomLimit::new(8_192).expect("erl accepts +t 8192");
    let vm = Vm::start_blocking(VmConfig::new().atom_limit(limit)).expect("VM boots");
    assert_eq!(system_info(&vm, "atom_limit"), i64::from(limit.get()));
    let node = vm.node();
    let full = (0..20_000)
        .map(|n| node.intern_atom(&format!("limit_probe_{n}")))
        .find_map(Result::err);
    assert!(
        matches!(full, Some(AtomInternError::TableFull { .. })),
        "{full:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
