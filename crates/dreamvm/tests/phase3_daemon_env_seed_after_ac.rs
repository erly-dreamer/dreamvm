//! Daemon env-seed-after-AC probe (Chain A keystone follow-on).
//!
//! Verifies the corrected daemon boot ordering: env tuples collected from
//! `sys.config` / `.app` files are emitted as `BootInstruction::Apply(ets:insert
//! (ac_tab, {{env, App, Key}, Val}))` directives placed **after** the
//! `kernelProcess(application_controller, ...)` instruction.
//!
//! ## What this proves
//!
//! With the old `seed_env_table` approach, DREAM called `ets:new(ac_tab, ...)`
//! before AC started. When the real OTP AC's `init/2` later called
//! `ets:new(ac_tab, ...)` it got `badarg` because the table already existed.
//!
//! This probe drives the corrected sequence directly:
//!
//! 1. `kernelProcess(application_controller, start, [PackedKernel])` -- AC
//!    starts, registers itself, and creates `ac_tab` (OTP
//!    `application_controller.erl:544`).
//! 2. `apply(ets, insert, [ac_tab, {{env, myapp, mykey}, myval}])` -- env-seed
//!    Apply after AC owns the table; `ac_tab` is public so the insert succeeds
//!    (OTP `application_controller.erl:927` -- `set_env_l/2` uses the same shape).
//! 3. Probe asserts that `ac_tab` contains the tuple via a direct ETS lookup.
//!
//! ## Relationship to `collect_daemon_env_tuples` / `run_start_apps`
//!
//! `daemon_cmd::collect_daemon_env_tuples` collects `(app, key, val)` triples
//! from `.app` and `sys.config` sources. `daemon_cmd::run_start_apps` emits them
//! as Apply directives in instruction order, after the kernelProcess directive.
//! This probe inlines that exact instruction sequence so the contract is
//! self-contained and does not depend on the daemon CLI entry point.
//!
//! ## Skipped when OTP is unavailable
//!
//! Set `DREAM_OTP_ROOT` or put `erl` on `PATH`. Without either, the test prints
//! a skip notice and exits cleanly.

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// Probe: env-seed Apply directives after kernelProcess(application_controller)
/// write into `ac_tab` and are observable via ETS lookup.
#[test]
fn phase3_daemon_env_seed_after_ac() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping daemon environment probe: no OTP installation available");
        return;
    };

    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    // The env tuple to seed: {{env, myapp, mykey}, 42}
    // Shape: {apply, {ets, insert, [ac_tab, {{env, myapp, mykey}, 42}]}}
    let env_object = EtfTerm::Tuple(vec![
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("env")),
            EtfTerm::Atom(atom("myapp")),
            EtfTerm::Atom(atom("mykey")),
        ]),
        EtfTerm::SmallInteger(42),
    ]);

    let script = BootScript {
        name: "phase3_daemon_env_seed_after_ac".into(),
        version: "1.0".into(),
        instructions: vec![
            // Step 1: start AC -- it creates ac_tab in init/2.
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            // Step 2: seed env via Apply(ets:insert) AFTER AC has created ac_tab.
            // This is the corrected ordering from collect_daemon_env_tuples /
            // run_start_apps (chain-a-keystone follow-on).
            BootInstruction::Apply(ApplyEntry {
                module: atom("ets"),
                function: atom("insert"),
                args: vec![EtfTerm::Atom(atom("ac_tab")), env_object],
            }),
        ],
    };

    let outcome = BootExecutor::new(&mut sched).run(&script);
    if let Err(e) = outcome {
        panic!("phase3_daemon_env_seed_after_ac: boot driver failed:\n  {e}");
    }

    // Assertion: ac_tab contains {{env, myapp, mykey}, 42} after AC started.
    //
    // We look up the seeded value via a direct ETS lookup on the named table.
    // The key in the set table is the first element of the tuple: {env, myapp, mykey}.
    use dreamvm_process::RegName;

    let atoms = sched.arc_atom_table();

    // Confirm AC is registered (sanity: AC started successfully).
    let ac_name = atoms.intern("application_controller").expect("atom");
    let ac_pid = match sched.test_with_resident_ops(|residents| residents.whereis_name(&ac_name)) {
        Some(RegName::Pid(p)) => p,
        other => {
            panic!("application_controller must be registered after kernelProcess; got {other:?}")
        }
    };

    let environment = sched.arc_environment();
    let mut query = environment
        .resident_ets_registry
        .begin_ac_tab_host_query(
            &ac_pid,
            dreamvm_ets::ResidentAcTabHostKey::Environment {
                application: atom("myapp"),
                key: atom("mykey"),
            },
        )
        .expect("ac_tab query admission")
        .expect("real application-controller table exists");
    let found_val = loop {
        match query.advance().expect("ac_tab lookup must succeed") {
            dreamvm_ets::ResidentAcTabHostQueryStep::Pending => {}
            dreamvm_ets::ResidentAcTabHostQueryStep::Found { value } => break value,
            dreamvm_ets::ResidentAcTabHostQueryStep::Missing => break None,
        }
    };
    assert_eq!(
        found_val
            .as_ref()
            .and_then(|value| value.as_portable_small()),
        Some(42),
        "env tuple seeded after AC must retain its exact value"
    );
}
