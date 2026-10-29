#![cfg(feature = "beam")]

//! Unsettled local monitor publication agrees with the pinned OTP scheduler.

use std::sync::Arc;

fn run_dream(schedulers: usize) -> erly_etf::Term {
    use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
    let mut homes = SchedulerSet::build(primary, schedulers).into_schedulers();
    let mut entry_owner = None;
    for home in &mut homes {
        for fixture in ["otp/erlang", "otp/lists", "otp/maps", "monitor_publication"] {
            let repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture)).unwrap();
            let module =
                dreamvm_ir::lower(&repr, home.arc_environment().bifs.bif_table.as_ref()).unwrap();
            let owner = home.activate_portable_module(Arc::new(module)).unwrap();
            if entry_owner.is_none() && fixture == "monitor_publication" {
                entry_owner = Some(owner);
            }
        }
    }
    let run = homes[0].atom_table().intern("run").unwrap();
    let entry = homes[0].spawn_activated_module(
        entry_owner.unwrap(),
        EntryPoint {
            function: run,
            args: Vec::new(),
        },
        dreamvm_process::SpawnOpts::default(),
    );
    for _ in 0..50_000 {
        for home in &mut homes {
            match home.run_one() {
                RunResult::Exited(pid, _, result) if pid == entry => {
                    return dreamvm_etf::owned_to_etf(result).unwrap();
                }
                RunResult::Exception(pid, error) if pid == entry => match error {
                    dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                        let (class, _, reason, stack) = exception.into_parts();
                        panic!(
                            "monitor publication raised {class:?}: {:?}; stack={:?}",
                            dreamvm_etf::owned_to_etf(reason),
                            dreamvm_etf::owned_to_etf(stack)
                        );
                    }
                    error => panic!("monitor publication fault: {error:?}"),
                },
                RunResult::NodeTerminated(reason) => {
                    panic!("monitor fixture terminated node: {reason:?}")
                }
                _ => {}
            }
        }
    }
    panic!("monitor publication exceeded its bounded scheduler slots")
}

#[test]
fn local_monitor_publication_matches_otp() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP installation is available");
    otp.require_canonical_beam().expect("the oracle is C BEAM");
    let fixture = dreamvm_test_fixtures::fixture_path("monitor_publication");
    let directory = fixture.parent().unwrap();
    for schedulers in ["1:1", "2:2"] {
        let eval = format!(
            r#"{{module,monitor_publication}} = code:load_abs("{}/monitor_publication"), ok = monitor_publication:run(), io:format("MONITOR_PUBLICATION_PASS~n"), halt()."#,
            directory.display(),
        );
        let output = std::process::Command::new("timeout")
            .args(["--kill-after=5s", "30s"])
            .arg(otp.executable("erl").expect("pinned erl executable"))
            .args(["-noshell", "+S", schedulers, "-eval", &eval])
            .env_remove("ERL_AFLAGS")
            .env_remove("ERL_FLAGS")
            .env("ERL_CRASH_DUMP", "/dev/null")
            .output()
            .expect("run pinned monitor publication oracle");
        assert!(
            output.status.success(),
            "oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"MONITOR_PUBLICATION_PASS\n");
        let result = run_dream(if schedulers == "1:1" { 1 } else { 2 });
        assert_eq!(
            result,
            erly_etf::Term::Atom(erly_symbols::Atom::known("ok"))
        );
    }
}
