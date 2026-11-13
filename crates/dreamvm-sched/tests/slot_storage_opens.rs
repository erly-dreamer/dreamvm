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

#[derive(Clone, Debug)]
struct Cost {
    access: StorageAccessCounts,
    instructions: u64,
    construction_requests: u64,
    gate_checks: u64,
    packed_instructions: u64,
    outcome: String,
}

fn measure(function: &str, n: i32) -> Cost {
    measure_with(function, n, false)
}

fn measure_with(function: &str, n: i32, all_slow: bool) -> Cost {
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
            dreamvm_interp::dispatch_observation::force_all_slow(all_slow);
            access::reset();
            dreamvm_interp::dispatch_observation::reset();
            let pid = scheduler.spawn_activated_module(
                Arc::clone(&module.unwrap()),
                entry,
                SpawnOpts::default(),
            );
            for _ in 0..(100 * n as usize + 10_000) {
                match scheduler.run_one() {
                    RunResult::Exited(exited, reason, reductions) if exited == pid => {
                        let dispatched = dreamvm_interp::dispatch_observation::snapshot();
                        return Cost {
                            access: access::snapshot(),
                            instructions: dispatched.instructions,
                            construction_requests: dispatched.construction_requests,
                            gate_checks: dispatched.gate_checks,
                            packed_instructions: dispatched.packed_instructions,
                            outcome: format!("{reason:?} {reductions:?}"),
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
fn per_unit(function: &str, short: i32, long: i32) -> [f64; 6] {
    let (a, b) = (measure(function, short), measure(function, long));
    let units = f64::from(long - short);
    let diff = |long: u64, short: u64| (long as f64 - short as f64) / units;
    [
        diff(b.access.source_openings, a.access.source_openings),
        diff(b.access.domain_upgrades, a.access.domain_upgrades),
        diff(b.access.wire_identity_reads, a.access.wire_identity_reads),
        diff(b.construction_requests, a.construction_requests),
        diff(b.instructions, a.instructions),
        diff(b.gate_checks, a.gate_checks),
    ]
}

/// Ceilings per unit: `[openings, upgrades, wire reads, construction requests,
/// slow prologues]`.
/// They are the cost the series has reached, rounded up; each commit that
/// removes work tightens its row.
fn assert_within(function: &str, cost: [f64; 6], ceilings: [f64; 5]) {
    eprintln!(
        "{function}: per unit {cost:?} (openings, upgrades, wire, construction requests, instructions, slow prologues)"
    );
    let names = [
        "source openings",
        "domain upgrades",
        "wire identity reads",
        "construction requests",
        "slow prologues",
    ];
    let bounded = [cost[0], cost[1], cost[2], cost[3], cost[5]];
    for ((name, got), ceiling) in names.iter().zip(bounded).zip(ceilings) {
        assert!(
            got <= ceiling,
            "{function}: {got} {name} per unit exceeds {ceiling}"
        );
    }
}

#[test]
fn a_ring_hop_stays_within_its_storage_bounds() {
    assert_within("hop", per_unit("hop", 50, 150), [19.0, 4.0, 4.0, 0.0, 0.0]);
}

#[test]
fn a_call_round_trip_stays_within_its_storage_bounds() {
    assert_within(
        "call",
        per_unit("call", 50, 150),
        [18.0, 5.0, 5.0, 0.01, 2.04],
    );
}

/// The receive side of a selective receive: the cost of `selp` over the cost
/// of sending the same junk messages, per skipped message.
#[test]
fn a_skipped_message_stays_within_its_storage_bounds() {
    let received = per_unit("selp", 100, 300);
    let sent = per_unit("junk", 100, 300);
    let mut skipped = [0.0; 6];
    for (slot, (received, sent)) in skipped.iter_mut().zip(received.into_iter().zip(sent)) {
        *slot = received - sent;
    }
    assert_within("selp - junk", skipped, [0.0, 0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn a_cons_cell_stays_within_its_storage_bounds() {
    assert_within(
        "cons",
        per_unit("cons", 1000, 3000),
        [1.1, 0.0, 0.0, 0.01, 0.01],
    );
}

/// The gates only decide how much checking an instruction gets. With every
/// gate forced up, a workload runs the same instructions to the same exit and
/// reductions as it does on the fast path, and every instruction pays the
/// full checks.
#[test]
fn forcing_every_gate_up_changes_no_outcome() {
    for (function, n) in [("hop", 50), ("call", 50), ("selp", 100), ("cons", 1000)] {
        let fast = measure_with(function, n, false);
        let slow = measure_with(function, n, true);
        assert_eq!(
            fast.outcome, slow.outcome,
            "{function}: exit and reductions"
        );
        assert_eq!(
            fast.instructions, slow.instructions,
            "{function}: instructions"
        );
        assert!(
            fast.packed_instructions > 0,
            "{function}: compact execution is exercised"
        );
        assert_eq!(
            slow.packed_instructions, 0,
            "{function}: forced execution stays canonical"
        );
        assert_eq!(
            slow.gate_checks, slow.instructions,
            "{function}: every forced instruction takes the full checks"
        );
        assert!(
            fast.gate_checks * 10 < fast.instructions,
            "{function}: the fast path took {} full checks in {} instructions",
            fast.gate_checks,
            fast.instructions
        );
    }
}
