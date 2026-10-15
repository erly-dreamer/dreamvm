//! Actual compiled self/0 with original lowering hints and only those hints
//! removed. Both execute the complete original self-send/receive protocol.
#![cfg(unix)]
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::Instruction;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term;
use erly_symbols::Atom;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn pinned_result() -> Term {
    let otp = OtpInstallation::discover().expect("pinned OTP is installed");
    otp.require_pinned_version().unwrap();
    otp.require_canonical_beam().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    std::fs::write(
        scratch.path().join("wait_timeout_test.beam"),
        dreamvm_test_fixtures::fixture_bytes("wait_timeout_test"),
    )
    .unwrap();
    let output = Command::new("timeout")
        .args(["--kill-after=5s", "20s"])
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2:2", "-noshell", "-pz"])
        .arg(scratch.path())
        .args([
            "-eval",
            "io:format(\"BIF0_RESULT=~p~n\",[wait_timeout_test:poll()]),halt().",
        ])
        .current_dir(scratch.path())
        .output()
        .expect("bounded real C BEAM poll");
    assert!(
        output.status.success(),
        "OTP: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.lines().any(|line| line == "BIF0_RESULT=got_hello"),
        "{output}"
    );
    Term::Atom(Atom::known("got_hello"))
}

#[test]
fn real_bif0_self_send_keeps_result_with_original_or_removed_table_hint() {
    let expected = pinned_result();
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            for hinted in [true, false] {
                let mut bifs = BifTable::new();
                bifs.extend_process_bif_resolver();
                let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                    "wait_timeout_test",
                ))
                .unwrap();
                let mut portable = dreamvm_ir::lower(&parsed, &bifs).unwrap();
                let entry = portable.resolve_function(&Atom::known("poll"), 0).unwrap();
                let poll = portable.instructions[entry..]
                    .iter()
                    .take_while(|instruction| !matches!(instruction, Instruction::Return));
                let original = poll
                    .filter_map(|instruction| match instruction {
                        Instruction::Bif0 { dest, .. } => Some(dest),
                        _ => None,
                    })
                    .find(|dest| {
                        portable
                            .atom(dest.function)
                            .is_some_and(|name| name.as_str() == "self")
                    })
                    .expect("the actual committed poll bytecode contains self/0 Bif0");
                assert_eq!(portable.atom(original.module).unwrap().as_str(), "erlang");
                assert_eq!(original.arity, 0);
                assert!(original.bif_ref().is_none());
                assert!(original.process_bif_index().is_some());
                if !hinted {
                    for instruction in &mut portable.instructions {
                        if let Instruction::Bif0 { dest, .. } = instruction {
                            // Only cached resolution metadata changes. The loaded
                            // opcode, MFA, destination and control flow stay original.
                            *dest =
                                dreamvm_ir::ExtFunc::new(dest.module, dest.function, dest.arity);
                        }
                    }
                }
                let mut scheduler = Scheduler::new(AtomTable::default(), bifs).unwrap();
                let module = scheduler
                    .activate_portable_module(Arc::new(portable))
                    .unwrap();
                let entry = scheduler
                    .prepare_selected_direct_entry(
                        scheduler.atom_table().intern("poll").unwrap(),
                        &[],
                    )
                    .unwrap();
                let pid = scheduler
                    .try_spawn_activated_module(module, entry, SpawnOpts::default())
                    .unwrap();
                loop {
                    assert!(
                        Instant::now() < deadline,
                        "real hinted={hinted} self-send absolute deadline"
                    );
                    match scheduler.run_one() {
                        RunResult::Exited(actual, SchedulerExitReason::Normal, result) => {
                            assert_eq!(actual, pid);
                            assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), expected);
                            break;
                        }
                        RunResult::Exception(..)
                        | RunResult::Exited(..)
                        | RunResult::NodeTerminated(_)
                        | RunResult::HaltRequested(_) => {
                            panic!("real self-send failed with hinted={hinted}")
                        }
                        RunResult::Drained => scheduler.park_for_io_public(1),
                        _ => {}
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
