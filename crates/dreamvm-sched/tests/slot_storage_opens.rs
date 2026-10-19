//! A slot reads and builds process storage through bounded qualification work.
//!
//! Every operand read once reopened the process's B5 storage, upgraded the
//! owner's term-domain edge and read the VM wire identity; construction
//! went through a request that admitted each operand word as a root. These laws count that work per
//! operation on real fixtures, as the difference between a short and a long
//! run of one workload so spawn, exit and activation cancel.
#![cfg(feature = "test-observability")]

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::storage_access_observation::{self as access, StorageAccessCounts};
use erly_etf::Term;
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
struct Cost {
    access: StorageAccessCounts,
    instructions: u64,
    construction_requests: u64,
}

fn measure(function: &str, n: i32) -> Cost {
    let function = function.to_owned();
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = Scheduler::new(AtomTable::default(), bifs).unwrap();
            let mut module = None;
            for name in ["otp/erlang", "otp/lists", "slot_storage_probe"] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                        .unwrap();
                let activated = scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
                if name == "slot_storage_probe" {
                    module = Some(activated);
                }
            }
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler.atom_table().intern(&function).unwrap(),
                    &[Term::Integer(n)],
                )
                .unwrap();
            access::reset();
            dreamvm_interp::dispatch_observation::reset();
            let pid = scheduler.spawn_activated_module(
                Arc::clone(&module.unwrap()),
                entry,
                SpawnOpts::default(),
            );
            for _ in 0..(100 * n as usize + 10_000) {
                match scheduler.run_one() {
                    RunResult::Exited(exited, _, _) if exited == pid => {
                        let dispatched = dreamvm_interp::dispatch_observation::snapshot();
                        return Cost {
                            access: access::snapshot(),
                            instructions: dispatched.instructions,
                            construction_requests: dispatched.construction_requests,
                        };
                    }
                    RunResult::Exception(exited, error) if exited == pid => {
                        panic!("{function}({n}) raised {error:?}")
                    }
                    _ => {}
                }
            }
            panic!("{function}({n}) did not finish");
        })
        .unwrap()
        .join()
        .unwrap()
}

/// Per-unit cost: the difference of a long and a short run over the extra units.
fn per_unit(function: &str, short: i32, long: i32) -> [f64; 5] {
    let (a, b) = (measure(function, short), measure(function, long));
    let units = f64::from(long - short);
    let diff = |long: u64, short: u64| (long as f64 - short as f64) / units;
    [
        diff(b.access.source_openings, a.access.source_openings),
        diff(b.access.domain_upgrades, a.access.domain_upgrades),
        diff(b.access.wire_identity_reads, a.access.wire_identity_reads),
        diff(b.construction_requests, a.construction_requests),
        diff(b.instructions, a.instructions),
    ]
}

/// Ceilings per unit: `[openings, upgrades, wire reads, construction requests]`.
/// They are the cost the series has reached, rounded up; each commit that
/// removes work tightens its row.
fn assert_within(function: &str, cost: [f64; 5], ceilings: [f64; 4]) {
    eprintln!(
        "{function}: per unit {cost:?} (openings, upgrades, wire, construction requests, instructions)"
    );
    let names = [
        "source openings",
        "domain upgrades",
        "wire identity reads",
        "construction requests",
    ];
    for ((name, got), ceiling) in names.iter().zip(cost).zip(ceilings) {
        assert!(
            got <= ceiling,
            "{function}: {got} {name} per unit exceeds {ceiling}"
        );
    }
}

#[test]
fn a_ring_hop_stays_within_its_storage_bounds() {
    assert_within("hop", per_unit("hop", 50, 150), [46.0, 2.0, 2.0, 0.0]);
}

#[test]
fn a_call_round_trip_stays_within_its_storage_bounds() {
    assert_within("call", per_unit("call", 50, 150), [46.0, 2.0, 2.0, 0.0]);
}

/// The receive side of a selective receive: the cost of `selp` over the cost
/// of sending the same junk messages, per skipped message.
#[test]
fn a_skipped_message_stays_within_its_storage_bounds() {
    let received = per_unit("selp", 100, 300);
    let sent = per_unit("junk", 100, 300);
    let mut skipped = [0.0; 5];
    for (slot, (received, sent)) in skipped.iter_mut().zip(received.into_iter().zip(sent)) {
        *slot = received - sent;
    }
    assert_within("selp - junk", skipped, [0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn a_cons_cell_stays_within_its_storage_bounds() {
    assert_within("cons", per_unit("cons", 1000, 3000), [1.1, 0.0, 0.0, 0.01]);
}
