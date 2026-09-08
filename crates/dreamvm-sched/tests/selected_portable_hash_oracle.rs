//! Real-BEAM differential and live-holder evidence for portable hash BIFs.
//!
//! The committed fixture is compiled by the OTP version pinned in `mise.toml`.
//! Its nested map is built by BEAM map updates, so the selected runtime hashes
//! the resident Hybrid representation rather than a constructed test double.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{ExitReason, GcRequest, Signal, SystemTaskKind};
use dreamvm_sched::{EntryPoint, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RunResult, SchedulerExitReason};
use dreamvm_term::Term;

const FIXTURE: &str = "portable_hash_sites";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 250_000;
#[cfg(feature = "term-heap-kernel-migration")]
const LARGE_PAIR_COUNT: i64 = 4_096;
#[cfg(feature = "term-heap-kernel-migration")]
const LARGE_HASH: i64 = 126_364_713;

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::known(name))
}

fn sample() -> Term {
    Term::map_from_pairs(vec![
        (atom("a"), Term::int(1)),
        (atom("b"), Term::tuple2(Term::int(2), Term::int(3))),
    ])
}

fn cases() -> Vec<(&'static str, Vec<Term>, Term)> {
    vec![
        ("hash2_default", vec![sample()], Term::int(125_287_988)),
        ("hash2_range", vec![sample(), Term::int(97)], Term::int(0)),
        (
            "hash2_range",
            vec![sample(), Term::int(1i64 << 32)],
            Term::int(1_333_247_540),
        ),
        ("legacy_range", vec![sample(), Term::int(97)], Term::int(96)),
        (
            "legacy_range",
            vec![sample(), Term::int(1i64 << 32)],
            Term::int(1_601_688_152),
        ),
        (
            "nested_hybrid",
            Vec::new(),
            Term::tuple(vec![Term::int(74_719_268), Term::int(15), Term::int(14)]),
        ),
        ("invalid_hash2_range", vec![Term::int(0)], atom("badarg")),
        (
            "invalid_hash2_range",
            vec![Term::int((1i64 << 32) + 1)],
            atom("badarg"),
        ),
        ("invalid_legacy_range", vec![Term::int(0)], atom("badarg")),
    ]
}

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse portable_hash_sites.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower portable hash fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact portable hash fixture owner");
    (scheduler, owner)
}

fn run_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let stem = fixture.with_extension("");
    let eval = format!(
        "{{module,portable_hash_sites}} = code:load_abs(\"{}\"), \
         M = #{{a=>1,b=>{{2,3}}}}, \
         io:format(\"~0p~n\", [[ \
          portable_hash_sites:hash2_default(M), \
          portable_hash_sites:hash2_range(M,97), \
          portable_hash_sites:hash2_range(M,4294967296), \
          portable_hash_sites:legacy_range(M,97), \
          portable_hash_sites:legacy_range(M,4294967296), \
          portable_hash_sites:nested_hybrid(), \
          portable_hash_sites:invalid_hash2_range(0), \
          portable_hash_sites:invalid_hash2_range(4294967297), \
          portable_hash_sites:invalid_legacy_range(0)]]), halt().",
        stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP portable hash oracle");
    assert!(
        output.status.success(),
        "OTP portable hash oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn portable_hash_fixture_matches_pinned_otp() {
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; portable hash oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "[125287988,0,1333247540,96,1601688152,{74719268,15,14},badarg,badarg,badarg]\n",
    );
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_portable_hash_fixture_matches_pinned_results() {
    let (mut scheduler, owner) = scenario();
    for (function, args, expected) in cases() {
        let function_atom = scheduler
            .atom_table()
            .intern(function)
            .expect("intern portable hash function");
        let entry = scheduler.spawn_activated_module(
            Arc::clone(&owner),
            EntryPoint {
                function: function_atom,
                args,
            },
            SpawnOpts::default(),
        );
        let actual = scheduler
            .run_entry(&entry)
            .unwrap_or_else(|error| panic!("portable_hash_sites:{function} raised: {error:?}"));
        assert_eq!(actual, expected, "portable_hash_sites:{function}");
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn spawn_selected(
    scheduler: &mut Scheduler,
    owner: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
    args: Vec<Term>,
) -> dreamvm_term::Pid {
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern portable hash function");
    scheduler.spawn_activated_module(
        Arc::clone(owner),
        EntryPoint { function, args },
        SpawnOpts::default(),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_selected(
    scheduler: &mut Scheduler,
    owner: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
    args: Vec<Term>,
) -> dreamvm_term::OwnedTerm {
    let entry = spawn_selected(scheduler, owner, function, args);
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return value;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("portable hash fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("portable hash fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving portable hash fixture")
            }
            _ => {}
        }
    }
    panic!("portable hash fixture exceeded its scheduler budget")
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_portable_hash_fixture_matches_pinned_results() {
    let (mut scheduler, owner) = scenario();
    for (function, args, expected) in cases() {
        let actual = run_selected(&mut scheduler, &owner, function, args);
        assert_eq!(actual, expected, "portable_hash_sites:{function}");
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn stop_gc_requester(scheduler: &mut Scheduler, requester: &dreamvm_term::Pid) {
    assert!(
        scheduler.test_with_resident_ops(|residents| { residents.send(requester, atom("stop")) })
    );
    scheduler.wake_for_signal(requester.clone());
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, _) if &pid == requester => return,
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while stopping the GC requester")
            }
            _ => {}
        }
    }
    panic!("portable hash GC requester exceeded its cleanup budget")
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_portable_hash_survives_major_gc_while_holder_is_live() {
    let (mut scheduler, owner) = scenario();
    let requester = spawn_selected(&mut scheduler, &owner, "gc_requester", Vec::new());
    assert!(matches!(
        scheduler.run_one(),
        RunResult::Waiting(pid) if pid == requester
    ));
    let entry = spawn_selected(
        &mut scheduler,
        &owner,
        "large_hybrid",
        vec![Term::int(LARGE_PAIR_COUNT)],
    );
    let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
    let mut holder_observed = false;
    let mut requested = false;
    let mut exits = 0;
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Waiting(pid) | RunResult::Yielded(pid) if pid == entry => {
                let live = scheduler
                    .test_with_resident(&entry, |process| process.has_resident_yielding_bif())
                    .unwrap_or(false);
                holder_observed |= live;
                if live && !requested {
                    let reply_to = requester.clone();
                    scheduler
                        .test_with_resident_mut_preserving_membership(&entry, |process| {
                            process.push_signal(Signal::SystemTask {
                                request_id: Term::int(94_201),
                                requester: reply_to,
                                kind: SystemTaskKind::GarbageCollect {
                                    mode: GcRequest::Major,
                                },
                            });
                        })
                        .expect("portable hash owner remains resident");
                    requested = true;
                }
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                exits += 1;
                assert_eq!(value, Term::int(LARGE_HASH));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("portable hash owner exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("portable hash owner raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving the portable hash owner")
            }
            _ => {}
        }
    }
    assert!(
        holder_observed,
        "the hash holder becomes live before completion"
    );
    assert!(
        requested,
        "major GC is requested only while the holder is live"
    );
    assert_eq!(exits, 1, "Ready publishes exactly one terminal result");
    assert!(scheduler.vm_registries().gc_accounting.totals().0 > collections_before);
    stop_gc_requester(&mut scheduler, &requester);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn process_death_cancels_a_live_portable_hash_holder() {
    let (mut scheduler, owner) = scenario();
    let entry = spawn_selected(
        &mut scheduler,
        &owner,
        "large_hybrid",
        vec![Term::int(LARGE_PAIR_COUNT)],
    );
    let mut killed = false;
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Waiting(pid) | RunResult::Yielded(pid) if pid == entry && !killed => {
                let live = scheduler
                    .test_with_resident(&entry, |process| process.has_resident_yielding_bif())
                    .unwrap_or(false);
                if live {
                    scheduler
                        .test_with_resident_mut_preserving_membership(&entry, |process| {
                            process.push_signal(Signal::Exit {
                                from: entry.clone(),
                                reason: ExitReason::Kill,
                                link_exit: false,
                                normal_kills: false,
                                trace_token: None,
                                priority: false,
                            });
                        })
                        .expect("portable hash owner remains resident");
                    scheduler.wake_for_signal(entry.clone());
                    killed = true;
                }
            }
            RunResult::Exited(pid, _, _) if pid == entry => {
                assert!(
                    killed,
                    "the process exits only after the live holder is killed"
                );
                assert!(
                    scheduler
                        .test_with_resident(&entry, |process| process.has_resident_yielding_bif())
                        .is_none(),
                    "process death retires the holder and every owned root",
                );
                return;
            }
            RunResult::Exception(pid, _) if pid == entry => {
                assert!(killed, "the process fails only after the kill signal");
                return;
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while cancelling the portable hash owner")
            }
            _ => {}
        }
    }
    panic!("portable hash cancellation exceeded its scheduler budget")
}
