//! Reference node identity across BIF, monitor, and timer minting.
//!
//! Refs minted before distribution use `nonode@nohost`. A VM constructed with
//! a node name uses that identity for refs minted by its process table.
//!
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::{NodeIdentityReservation, NodeName, OwnedTerm, VmIdentityDomain};
use dreamvm_timer::{DeliveryKind, TimerWheel};
use erly_etf::Term;

fn invoke_make_ref(scheduler: &mut Scheduler, bifs: &BifTable) -> OwnedTerm {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fun_call_test"))
        .expect("parse real apply fixture");
    let module = lower(&repr, bifs).expect("lower apply fixture");
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    let function = scheduler
        .atom_table()
        .intern("apply_local")
        .expect("wrapper atom");
    let entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[
                Term::Export(erly_etf::Export {
                    module: "erlang".parse().unwrap(),
                    function: "make_ref".parse().unwrap(),
                    arity: 0,
                }),
                Term::Nil,
            ],
        )
        .expect("prepare selected reference call");
    let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    for _ in 0..256 {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if exited == pid => return value,
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("make_ref failed: {error:?}")
            }
            _ => {}
        }
    }
    panic!("selected make_ref did not complete");
}

// ---------------------------------------------------------------------------
// make_ref/0 -- uses the process table's exact VM identity domain
// ---------------------------------------------------------------------------

/// After distribution activation, `make_ref/0` carries the live node atom.
///
/// The pre-seed path (nonode@nohost) is covered by `time_bifs.rs` which never
/// seeds the live node atom.
#[test]
fn make_ref_carries_live_node_after_dist_up() {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs.clone()).expect("qualified test VM clock");
    let domain = scheduler.vm_identity_domain().clone();
    let owner = domain
        .begin_distribution_incarnation()
        .expect("begin test node incarnation");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse("testnode@127.0.0.1").unwrap(), 1)
            .expect("reserve test node identity");
    domain
        .activate_distribution(&owner, &mut reservation)
        .expect("activate test node identity");
    let term = invoke_make_ref(&mut scheduler, &bifs);
    let Term::Reference(ref reference) =
        dreamvm_etf::owned_to_etf(term).expect("project minted reference")
    else {
        panic!("make_ref returned non-reference");
    };
    assert_eq!(
        reference.node().as_str(),
        "testnode@127.0.0.1",
        "make_ref/0 after dist-up must carry the live node atom"
    );
}

// ---------------------------------------------------------------------------
// TimerWheel -- per-instance node atom (no global state involved)
// ---------------------------------------------------------------------------

/// A timer wheel bound to a non-distributed VM mints `nonode@nohost` refs.
#[test]
fn timer_ref_default_node_is_nonode() {
    let domain = VmIdentityDomain::new();
    let resident = domain.mint_pid(1, 0).expect("resident timer target");
    let mut w = TimerWheel::new_in_domain(domain);
    let r = w.start_selected_resident_deadline(1000, resident, DeliveryKind::ReceiveTimeout);
    assert_eq!(
        r.node_atom().as_str(),
        "nonode@nohost",
        "a non-distributed VM domain must mint refs with nonode@nohost"
    );
}

/// A timer wheel shares the live identity published through its VM domain.
#[test]
fn timer_ref_in_distributed_domain_carries_live_atom() {
    let domain = VmIdentityDomain::new();
    let token = domain
        .begin_distribution_incarnation()
        .expect("begin timer test incarnation");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse("timernode@host").unwrap(), 1)
            .expect("reserve timer test identity");
    domain
        .activate_distribution(&token, &mut reservation)
        .expect("activate timer test identity");
    let resident = domain.mint_pid(1, 0).expect("resident timer target");
    let mut w = TimerWheel::new_in_domain(domain);
    let r = w.start_selected_resident_deadline(1000, resident, DeliveryKind::ReceiveTimeout);
    assert_eq!(
        r.node_atom().as_str(),
        "timernode@host",
        "a timer wheel must mint refs through its VM's live identity"
    );
}

/// `ProcessTable::new_in_domain` shares its live VM identity with the
/// `TimerWheel` it creates, so a distributed scheduler's timer refs carry the
/// current node atom.
#[test]
fn process_table_domain_seeds_timer_wheel_node() {
    let domain = VmIdentityDomain::new();
    let owner = domain
        .begin_distribution_incarnation()
        .expect("fresh scheduler test domain");
    let mut reservation = NodeIdentityReservation::exact(NodeName::parse("sched@host").unwrap(), 1)
        .expect("reserve scheduler test identity");
    domain
        .activate_distribution(&owner, &mut reservation)
        .expect("activate scheduler test identity");
    let resident = domain.mint_pid(1, 0).expect("resident timer target");
    let mut table = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain);

    let timer_ref = table.timers_mut().start_selected_resident_deadline(
        1000,
        resident,
        DeliveryKind::ReceiveTimeout,
    );
    assert_eq!(
        timer_ref.node_atom().as_str(),
        "sched@host",
        "ProcessTable's VM domain must seed the timer wheel with the live node atom"
    );
}
