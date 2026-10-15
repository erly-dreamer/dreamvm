//! Cross-scheduler BIF-establishment routing (multi-scheduler K-A cluster sweep).
//!
//! # The bug class
//!
//! Same vein as chunk 5b (signal routing) / 5c (name registry) / 5e (alias table):
//! a BIF that resolves a pid and then touches the target through a bare
//! owner-local lookup. At N=1 every local pid is self-owned so that lookup hits;
//! at N>1 the target may be owned by a sibling scheduler and absent from the
//! caller's Store, so the touch silently misses.
//!
//! The real OTP `erlang:group_leader/2` wrapper falls back to an ordinary
//! reference-correlated request when the target owner is unavailable. The
//! target changes its leader before replying, and the original caller waits
//! through that acknowledgement. A real BEAM apply wrapper exercises this
//! selected requester and target boundary.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{Pid as DreamPid, VmIdentityDomain};

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

fn activate_fixture(
    sched: &mut Scheduler,
    name: &str,
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .expect("parse actual BEAM fixture");
    let module = dreamvm_ir::lower(&parsed, sched.arc_environment().bifs.bif_table.as_ref())
        .expect("lower actual BEAM fixture");
    sched
        .activate_portable_module(Arc::new(module))
        .expect("activate fixture")
}

fn spawn_parked_receiver(sched: &mut Scheduler, _suffix: &str) -> DreamPid {
    let module = activate_fixture(sched, "waiting_suspend");
    let function = sched.atom_table().intern("watched").expect("watcher entry");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    pid
}

/// Build a two-scheduler set with P fixed on scheduler 0 and Q fixed on
/// scheduler 1. Returns the schedulers plus P and Q.
fn two_scheds_with_pinned_pair() -> (Vec<Scheduler>, DreamPid, DreamPid) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut primary = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    for name in ["otp/erlang", "otp/erts_internal", "otp/lists"] {
        activate_fixture(&mut primary, name);
    }
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    let mut scheds = set.into_schedulers();

    let p = spawn_parked_receiver(&mut scheds[SCHED_P], "p");
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_P].vm_identity_domain()),
        SCHED_P,
    );
    let q = spawn_parked_receiver(&mut scheds[SCHED_Q], "q");
    placement.lock().unwrap().insert(
        local_pid_key(&q, scheds[SCHED_Q].vm_identity_domain()),
        SCHED_Q,
    );

    assert!(scheds[SCHED_P].test_contains_resident(&p));
    assert!(!scheds[SCHED_P].test_contains_resident(&q));
    assert!(scheds[SCHED_Q].test_contains_resident(&q));
    assert!(!scheds[SCHED_Q].test_contains_resident(&p));

    (scheds, p, q)
}

// ---------------------------------------------------------------------------
// group_leader/2 cross-scheduler
// ---------------------------------------------------------------------------

/// `group_leader(Leader, Q)` from a process on scheduler 0, where Q lives on
/// scheduler 1, must set Q's group leader. With the pre-fix bare `get_mut(Q)`
/// against scheduler 0's Store, Q is absent, so the BIF raised `badarg` and Q's
/// group leader was never changed.
#[test]
fn group_leader_2_waits_for_sibling_target_owner() {
    std::thread::Builder::new()
        .name("sibling-group-leader".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let (mut scheds, p, q) = two_scheds_with_pinned_pair();

            let module = activate_fixture(&mut scheds[SCHED_P], "fun_call_test");
            let function = scheds[SCHED_P]
                .atom_table()
                .intern("apply_local")
                .expect("apply wrapper");
            let entry = scheds[SCHED_P]
                .prepare_selected_direct_entry(
                    function,
                    &[
                        erly_etf::Term::Export(erly_etf::Export {
                            module: erly_symbols::Atom::known("erlang"),
                            function: erly_symbols::Atom::known("group_leader"),
                            arity: 2,
                        }),
                        erly_etf::Term::List {
                            elements: vec![
                                erly_etf::Term::Pid(p.to_erly()),
                                erly_etf::Term::Pid(q.to_erly()),
                            ],
                            tail: Box::new(erly_etf::Term::Nil),
                        },
                    ],
                )
                .expect("qualify actual group leader arguments");
            let caller =
                scheds[SCHED_P].spawn_activated_module(module, entry, SpawnOpts::default());
            let original = scheds[SCHED_Q]
                .test_with_resident(&q, |process| process.group_leader.clone())
                .expect("original target owner");
            assert_ne!(original.as_ref(), Some(&p));
            for _ in 0..8 {
                match scheds[SCHED_P].run_one() {
                    RunResult::Exited(pid, _, _) if pid == caller => {
                        panic!("group_leader returned before its target home ran")
                    }
                    RunResult::Exception(pid, error) if pid == caller => {
                        panic!("group_leader caller raised before target service: {error:?}")
                    }
                    _ => {}
                }
            }
            assert!(
                scheds[SCHED_P]
                    .test_with_resident(&caller, |process| {
                        matches!(process.status, dreamvm_process::ProcessStatus::Waiting)
                    })
                    .expect("the original caller remains alive awaiting acknowledgement")
            );
            // Adopt the accepted arrival claim without dispatching the target
            // or folding its request. The resident alone cannot count staging
            // until the original queued notice installs that claim.
            assert!(scheds[SCHED_Q].test_drain_scheduler_inbox());
            scheds[SCHED_Q]
                .test_with_resident(&q, |process| {
                    assert_eq!(process.group_leader, original);
                    assert!(
                        process.pending_signal_len() > 0,
                        "the original request was accepted by target ingress"
                    );
                })
                .expect("the undriven target still owns its original state");

            let mut result = None;
            for _ in 0..8 {
                for sched in &mut scheds {
                    match sched.run_one() {
                        RunResult::Exited(pid, _, value) if pid == caller => {
                            result =
                                Some(dreamvm_etf::owned_to_etf(value).expect("group leader result"))
                        }
                        RunResult::Exception(pid, error) if pid == caller => {
                            panic!("group_leader caller raised {error:?}")
                        }
                        _ => {}
                    }
                }
            }
            assert_eq!(
                result,
                Some(erly_etf::Term::Atom(erly_symbols::Atom::known("true")))
            );

            scheds[SCHED_Q]
                .test_with_resident(&q, |q_proc| {
                    assert_eq!(
                        q_proc.group_leader.as_ref(),
                        Some(&p),
                        "group_leader/2 from a sibling scheduler must set Q's group leader; \
                 the cross-scheduler routing dropped it"
                    );
                })
                .expect("Q still alive on its scheduler");
        })
        .expect("start production-stack group leader fixture")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}
