//! `VmConfig` process and atom limits behave like `erl +P` and `+t`.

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
    #[cfg(feature = "fiber")]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        node.spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::fiber(move |fiber| {
            let new_atom = fiber.register("a_name_no_atom_is_left_for");
            let known_atom = fiber.register("limit_probe_0");
            let _ = tx.send((new_atom, known_atom));
            Ok(())
        }))
        .expect("fiber starts");
        let (new_atom, known_atom) = rx.recv_timeout(TIMEOUT).expect("fiber reports");
        assert!(new_atom.is_err_and(|err| err.contains("atom table is full")));
        assert_eq!(known_atom, Ok(()));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

const ETS_COUNT_PROBE: &str = r#"-module(hosted_ets_count).
-export([delta/0]).

delta() ->
    Before = erlang:system_info(ets_count),
    Table = ets:new(hosted_count, []),
    During = erlang:system_info(ets_count),
    true = ets:delete(Table),
    After = erlang:system_info(ets_count),
    {During - Before, After - Before}.
"#;

/// `system_info(ets_count)` counts the tables of the VM's own ETS registry,
/// as pinned OTP's `{1, 0}` for one create and delete.
#[test]
fn ets_count_follows_table_create_and_delete() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let dir = tempfile::tempdir().expect("scratch code directory");
    let source = dir.path().join("hosted_ets_count.erl");
    std::fs::write(&source, ETS_COUNT_PROBE).expect("write the probe");
    let status = std::process::Command::new(otp.executable("erlc").expect("pinned erlc"))
        .arg("-o")
        .arg(dir.path())
        .arg(&source)
        .stdin(std::process::Stdio::null())
        .status()
        .expect("run erlc");
    assert!(status.success(), "erlc failed");
    let beam = std::fs::read(dir.path().join("hosted_ets_count.beam")).expect("read beam");
    let vm = Vm::start_blocking(VmConfig::new().with_beam_bytes(beam)).expect("VM boots");
    let delta: (i64, i64) = vm
        .node()
        .eval_blocking("hosted_ets_count", "delta", &[] as &[i64], TIMEOUT)
        .expect("delta/0");
    assert_eq!(delta, (1, 0));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
