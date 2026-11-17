//! How often an effect leaves the dispatcher, as laws on real bytecode.
//!
//! Each probe from `inline_effect_probes` runs a loop of one effect shape on a
//! single scheduler. Two runs of different length are measured and the
//! difference is divided by the extra rounds, so the one-off cost of spawning
//! the probe cancels. The measured quantities are the ones ADR 0061 moves:
//!
//! - **dispatcher runs**: one per slot entry and one per re-entry after a
//!   stop the scheduler settles;
//! - **settlement stops**: `*Requested`, `*SettlementReady` and `*Ready`
//!   stops, each an effect handed to the scheduler;
//! - **mallocs**: allocations made on the scheduler thread.
//!
//! The bounds below are today's measured values with a small margin. They are
//! upper bounds: a change that makes an effect cheaper tightens them in the
//! same commit, and a change that loosens one is a regression.

#![cfg(all(feature = "beam", feature = "test-observability"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet, effect_counters};
use dreamvm_term::OwnedTerm;

#[global_allocator]
static GLOBAL: dreamvm_alloc::Allocator<std::alloc::System> = dreamvm_alloc::Allocator::system();

/// What one probe run did on this thread.
#[derive(Clone, Debug, Default)]
struct Run {
    counts: effect_counters::EffectCounts,
    mallocs: u64,
    receive_timer_cancellations: u64,
    scoped_relationship_calls: u64,
    packed_alias_sends: u64,
    scoped_external_sends: u64,
    packed_process_call_continuations: u64,
    reductions: u64,
}

fn run_probe(entry: &str, args: &[i64]) -> Run {
    run_checked_probe(
        "inline_effect_probes",
        entry,
        args,
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
    )
}

fn run_probe_on_scheduler_stack(entry: &'static str) -> Run {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || run_probe(entry, &[]))
        .expect("start the scheduler thread")
        .join()
        .expect("the probe thread finishes")
}

fn run_checked_probe(
    module_name: &str,
    entry: &str,
    args: &[i64],
    expected: erly_etf::Term,
) -> Run {
    run_checked_probe_with_fault(module_name, entry, args, expected, RelationshipFault::None)
}

#[derive(Clone, Copy)]
enum RelationshipFault {
    None,
    Refuse,
    Panic,
}

fn run_checked_probe_with_fault(
    module_name: &str,
    entry: &str,
    args: &[i64],
    expected: erly_etf::Term,
    fault: RelationshipFault,
) -> Run {
    run_checked_probe_on_homes(module_name, entry, args, expected, fault, 1, 0)
}

fn run_checked_probe_on_homes(
    module_name: &str,
    entry: &str,
    args: &[i64],
    expected: erly_etf::Term,
    fault: RelationshipFault,
    scheduler_count: usize,
    entry_home: usize,
) -> Run {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let primary = Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    // Use the production scheduler-set routes and shared alias/name registries.
    let mut schedulers = SchedulerSet::build(primary, scheduler_count).into_schedulers();
    let scheduler = &mut schedulers[entry_home];
    let table = scheduler.arc_environment().bifs.bif_table.clone();
    if matches!(
        entry,
        "gen_calls_sibling" | "gen_calls_sibling_flush" | "otp_gen_calls_sibling"
    ) {
        let names: &[&str] = if entry == "otp_gen_calls_sibling" {
            &[
                "otp/erlang",
                "otp/lists",
                "otp/maps",
                "otp/proc_lib",
                "otp/gen",
                "otp/gen_server",
                "otp/sys",
                "r2_sys_gen_server",
            ]
        } else {
            &["otp/erlang"]
        };
        for name in names {
            let repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
            scheduler
                .activate_portable_module(Arc::new(lower(&repr, table.as_ref()).unwrap()))
                .unwrap();
        }
    }
    if module_name == "eep76_priority_msg_test"
        || matches!(
            entry,
            "self_heap_gc" | "self_offheap_gc" | "minor_gc_rounds"
        )
    {
        {
            let repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                    .unwrap();
            let lowered = lower(&repr, table.as_ref()).unwrap();
            scheduler
                .activate_portable_module(Arc::new(lowered))
                .unwrap();
        }
    }
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(module_name))
        .expect("parse the effect probes");
    let module = lower(&repr, table.as_ref()).expect("lower the effect probes");
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate the effect probes");
    let function = scheduler.atom_table().intern(entry).expect("probe entry");
    let args_count_for_gc = args.first().copied().unwrap_or(0).saturating_sub(8);
    let args = args
        .iter()
        .map(|n| OwnedTerm::portable_small(*n).expect("a small integer argument"))
        .collect();
    drop(effect_counters::take());
    let dispatch_before = dreamvm_interp::dispatch_observation::snapshot();
    let before = dreamvm_alloc::thread_allocations();
    match fault {
        RelationshipFault::None => {}
        RelationshipFault::Refuse => effect_counters::refuse_next_fitting_relationship_commit(),
        RelationshipFault::Panic => effect_counters::panic_next_fitting_relationship_commit(),
    }
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint { function, args },
        SpawnOpts {
            // The sibling fixture collects before its measured loop to
            // materialize a fitting tail, as the send-burst control does.
            min_heap_size: (scheduler_count > 1).then_some(4096),
            ..SpawnOpts::default()
        },
    );
    let mut finished = false;
    let mut trail = Vec::new();
    let mut drained = 0_u32;
    let mut sibling_active = false;
    let mut gc_census = scheduler.running_process_gc_root_observation();
    let mut warmed_gc_checks = 0;
    let turn_limit = if entry == "etf_old_reserve" {
        10_000
    } else {
        2_000_000
    };
    for turn in 0..turn_limit {
        let home = turn % scheduler_count;
        let step = schedulers[home].run_one();
        if entry == "minor_gc_rounds" {
            let next = schedulers[home].running_process_gc_root_observation();
            let completed =
                next.running_process_collections() - gc_census.running_process_collections();
            if completed != 0 && gc_census.running_process_collections() >= 8 {
                assert_eq!(
                    next.collection_allocation_requests()
                        - gc_census.collection_allocation_requests(),
                    0,
                    "warmed complete scheduler collection allocates"
                );
                warmed_gc_checks += completed;
            }
            gc_census = next;
        }
        sibling_active |= home != entry_home && !matches!(&step, RunResult::Drained);
        if trail.len() < 12 {
            trail.push(format!("{step:?}").chars().take(160).collect::<String>());
        }
        match step {
            RunResult::Exited(exited, reason, value) if exited == pid => {
                if !matches!(fault, RelationshipFault::None) {
                    let dreamvm_sched::SchedulerExitReason::Abnormal(reason) = reason else {
                        panic!("a post-terminal fault must terminate the original caller");
                    };
                    assert_eq!(
                        reason.as_portable_atom(),
                        Some(&erly_symbols::Atom::known("system_limit"))
                    );
                } else {
                    let value = dreamvm_etf::owned_to_etf(value).expect("probe result exports");
                    assert_eq!(value, expected);
                }
                finished = true;
                break;
            }
            RunResult::Exception(
                exited,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if exited == pid => {
                let (_, _, reason, stack) = exception.into_parts();
                panic!(
                    "{entry} raised {:?} at {:?}",
                    dreamvm_etf::owned_to_etf(reason),
                    dreamvm_etf::owned_to_etf(stack)
                )
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("{entry} failed: {error:?}")
            }
            RunResult::Drained => {
                if entry == "timer_receive" {
                    schedulers[home].park_for_io_public(1);
                }
                drained += 1;
                if drained > 1000 {
                    break;
                }
            }
            _ => drained = 0,
        }
    }
    assert!(
        finished,
        "{entry} did not finish; first results: {trail:#?}"
    );
    assert!(
        scheduler_count == 1 || sibling_active,
        "the real child executes on a sibling"
    );
    if entry == "minor_gc_rounds" {
        assert!(warmed_gc_checks >= u64::try_from(args_count_for_gc).unwrap_or(0));
    }
    Run {
        reductions: schedulers[entry_home]
            .vm_registries()
            .runtime_metrics
            .reductions_total(),
        scoped_relationship_calls: dreamvm_interp::dispatch_observation::snapshot()
            .scoped_relationship_calls
            - dispatch_before.scoped_relationship_calls,
        packed_alias_sends: dreamvm_interp::dispatch_observation::snapshot().packed_alias_sends
            - dispatch_before.packed_alias_sends,
        scoped_external_sends: dreamvm_interp::dispatch_observation::snapshot()
            .scoped_external_sends
            - dispatch_before.scoped_external_sends,
        packed_process_call_continuations: dreamvm_interp::dispatch_observation::snapshot()
            .packed_process_call_continuations
            - dispatch_before.packed_process_call_continuations,
        mallocs: dreamvm_alloc::thread_allocations() - before,
        counts: effect_counters::take(),
        receive_timer_cancellations: schedulers
            .iter()
            .map(|scheduler| {
                scheduler
                    .message_observation()
                    .receive_timer_cancellations()
            })
            .sum(),
    }
}

/// Per-round cost of one probe: two run lengths, difference over the extra
/// rounds. `shape` builds the probe's arguments from the round count.
fn per_round(entry: &str, shape: impl Fn(i64) -> Vec<i64> + Sync) -> Cost {
    const SHORT: i64 = 200;
    const LONG: i64 = 600;
    let (short, long) = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(scope, || {
                (
                    run_probe(entry, &shape(SHORT)),
                    run_probe(entry, &shape(LONG)),
                )
            })
            .expect("start the scheduler thread")
            .join()
            .expect("the probe thread finishes")
    });
    let rounds = (LONG - SHORT) as f64;
    let per = |long: u64, short: u64| (long as f64 - short as f64) / rounds;
    let mut stops = std::collections::BTreeMap::new();
    for kind in long.counts.stops.keys().chain(short.counts.stops.keys()) {
        stops.insert(
            *kind,
            per(long.counts.stops_of(kind), short.counts.stops_of(kind)),
        );
    }
    Cost {
        dispatcher_runs: per(long.counts.dispatcher_runs, short.counts.dispatcher_runs),
        settlement_stops: per(
            long.counts.settlement_stops(),
            short.counts.settlement_stops(),
        ),
        mallocs: per(long.mallocs, short.mallocs),
        stops,
    }
}

#[derive(Debug)]
struct Cost {
    dispatcher_runs: f64,
    settlement_stops: f64,
    mallocs: f64,
    stops: std::collections::BTreeMap<&'static str, f64>,
}

impl Cost {
    fn report(&self, label: &str) {
        eprintln!(
            "LAW {label}: dispatcher_runs={:.2} settlement_stops={:.2} mallocs={:.1} stops={:?}",
            self.dispatcher_runs,
            self.settlement_stops,
            self.mallocs,
            self.stops
                .iter()
                .filter(|(_, count)| **count > 0.01)
                .map(|(kind, count)| format!("{kind}={count:.2}"))
                .collect::<Vec<_>>(),
        );
    }
}

/// Upper bounds on one round of a probe, with the measured value they allow
/// for in the comment. A change that lowers a cost lowers its bound in the
/// same commit.
struct Bound {
    dispatcher_runs: f64,
    settlement_stops: f64,
    mallocs: f64,
}

fn law(label: &str, entry: &str, shape: impl Fn(i64) -> Vec<i64> + Sync, bound: Bound) -> Cost {
    let cost = per_round(entry, shape);
    cost.report(label);
    assert!(
        cost.dispatcher_runs <= bound.dispatcher_runs,
        "{label}: {:.2} dispatcher runs per round exceed {}",
        cost.dispatcher_runs,
        bound.dispatcher_runs
    );
    assert!(
        cost.settlement_stops <= bound.settlement_stops,
        "{label}: {:.2} settlement stops per round exceed {}",
        cost.settlement_stops,
        bound.settlement_stops
    );
    assert!(
        cost.mallocs <= bound.mallocs,
        "{label}: {:.1} mallocs per round exceed {}",
        cost.mallocs,
        bound.mallocs
    );
    cost
}

#[test]
fn a_ring_hop_stays_inside_one_dispatcher_run() {
    // A ring hop stays in the dispatcher and bounds message-copy allocations.
    law(
        "ring_hop",
        "ring_hops",
        |n| vec![8, n],
        Bound {
            dispatcher_runs: 1.1,
            settlement_stops: 0.1,
            mallocs: 2.5,
        },
    );
}

#[test]
fn an_on_heap_self_send_stays_inside_the_dispatcher() {
    // The current PID return and on-heap send fit in the original dispatcher.
    let cost = law(
        "self_send",
        "self_sends",
        |n| vec![n],
        Bound {
            dispatcher_runs: 0.2,
            settlement_stops: 0.2,
            mallocs: 5.0,
        },
    );
    assert!(
        cost.stops
            .get("SelectedSendRequested")
            .copied()
            .unwrap_or(0.0)
            <= 0.1,
        "an admitted on-heap self-send never requests owning settlement: {:?}",
        cost.stops
    );
}

#[test]
fn a_hoisted_self_send_has_no_effect_settlement() {
    // Measured 0.01 runs, 0 settlement stops and 0.4 mallocs per round.
    law(
        "self_send_hoisted",
        "self_sends_hoisted",
        |n| vec![n],
        Bound {
            dispatcher_runs: 0.1,
            settlement_stops: 0.1,
            mallocs: 1.0,
        },
    );
}

#[test]
fn self_send_preserves_otp_word_identity_only_on_heap() {
    let on_heap = run_probe_on_scheduler_stack("self_heap_identity");
    assert_eq!(
        on_heap.counts.stops_of("SelectedSendRequested"),
        0,
        "the on-heap self-send preserves its original boxed word"
    );
    let off_heap = run_probe_on_scheduler_stack("self_offheap_identity");
    assert!(
        off_heap.counts.stops_of("SelectedSendRequested") >= 1,
        "the off-heap self-send retains copying settlement"
    );
}

#[test]
fn a_self_sent_heap_word_survives_collection_and_offheap_copies() {
    let on_heap = run_probe_on_scheduler_stack("self_heap_gc");
    assert_eq!(
        on_heap.counts.stops_of("SelectedSendRequested"),
        0,
        "the on-heap self-send publishes before collection"
    );
    let off_heap = run_probe_on_scheduler_stack("self_offheap_gc");
    assert!(
        off_heap.counts.stops_of("SelectedSendRequested") >= 2,
        "the off-heap self-send keeps its copying settlement"
    );
}

#[test]
fn a_self_alias_reply_keeps_one_send_settlement() {
    // Measured 2.01 runs, 1.00 settlement stop and 53.2 mallocs.
    // The original send settles once; the separate ordered signal boundary
    // contributes a dispatcher entry, not another owning settlement.
    law(
        "alias_reply",
        "alias_replies",
        |n| vec![n],
        Bound {
            dispatcher_runs: 2.1,
            settlement_stops: 1.1,
            mallocs: 56.0,
        },
    );
}

#[test]
fn canonical_relationship_calls_use_the_existing_packed_heap_loan() {
    let short = run_checked_probe(
        "inline_effect_probes",
        "monitor_cycles",
        &[16],
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
    );
    let long = run_checked_probe(
        "inline_effect_probes",
        "monitor_cycles",
        &[4096],
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
    );
    assert!(
        long.scoped_relationship_calls - short.scoped_relationship_calls >= 80,
        "the actual monitor loop must enter the scoped canonical call consumer"
    );
    dreamvm_interp::dispatch_observation::force_all_slow(true);
    let full = run_checked_probe(
        "inline_effect_probes",
        "monitor_cycles",
        &[4096],
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
    );
    dreamvm_interp::dispatch_observation::force_all_slow(false);
    assert_eq!(full.scoped_relationship_calls, 0);
    assert_eq!(
        long.counts.fitting_relationship_commits,
        full.counts.fitting_relationship_commits
    );
    // Cross ordinary call budgets and physical result-capacity boundaries.
    assert_eq!(long.reductions, full.reductions);
}

#[test]
fn local_monitor_and_demonitor_stay_inside_the_dispatcher() {
    // Measured 0.01 runs, 0.01 settlement stops and 13.1 mallocs.
    // Eligible local relationship effects share the original result terminal
    // and remain in the Dispatcher, apart from ordinary budget yields.
    law(
        "monitor_demonitor",
        "monitor_cycles",
        |n| vec![n],
        Bound {
            dispatcher_runs: 0.1,
            settlement_stops: 0.1,
            mallocs: 14.0,
        },
    );
    // The alias option adds a reservation, not a stop. Measured 0.01 runs,
    // 0.01 settlement stops and 15.1 mallocs.
    law(
        "monitor_alias_demonitor",
        "monitor_alias_cycles",
        |n| vec![n],
        Bound {
            dispatcher_runs: 0.1,
            settlement_stops: 0.1,
            mallocs: 16.0,
        },
    );
}

#[test]
fn a_gen_call_round_trip_bounds_owning_settlements() {
    // The complete loop includes monitor with alias, self(), request and reply
    // sends, demonitor, and both receives. Capacity misses remain eligible for
    // owning settlement and the original monitor stays ordered before send.
    law(
        "gen_call",
        "gen_calls",
        |n| vec![n],
        Bound {
            dispatcher_runs: 2.2,
            settlement_stops: 0.2,
            mallocs: 52.0,
        },
    );
}

#[test]
fn distinct_peer_gen_call_alias_replies_publish_in_dispatcher() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let short = run_probe("gen_calls", &[1]);
            let long = run_probe("gen_calls", &[40]);
            for (rounds, run) in [(1, &short), (40, &long)] {
                // Each round authors one PID request and one alias reply;
                // the final stop authors one additional PID send. The stop
                // counter includes both destinations, so use conservation.
                assert_eq!(
                    run.counts.stops_of("SelectedSendRequested")
                        + run.counts.fitting_sends_published,
                    2 * rounds + 1,
                    "every authored send has exactly one consumer: {:?}",
                    run.counts,
                );
            }
            // One call starts with a quiet reply frontier and must fit. The
            // longer loop also crosses construction and budget boundaries;
            // those may keep owning settlement without replaying a send.
            assert_eq!(short.counts.fitting_alias_sends_published, 1);
            assert!(
                long.counts.fitting_alias_sends_published
                    > short.counts.fitting_alias_sends_published,
                "repeated gen-call replies use the fitting consumer: short {:?}, long {:?}",
                short.counts,
                long.counts,
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn self_alias_replies_keep_owning_signal_order() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let run = run_probe("alias_replies", &[20]);
            assert_eq!(run.counts.fitting_alias_sends_published, 0);
            assert!(
                run.counts.stops_of("SelectedSendRequested") >= 20,
                "self aliases retain owning settlement: {:?}",
                run.counts
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn fitting_alias_signals_preserve_receiver_priority_and_fifo() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let expected = erly_etf::Term::List {
                elements: ["p1", "p2", "p3", "n1", "n2", "n3"]
                    .into_iter()
                    .map(|name| erly_etf::Term::Atom(erly_symbols::Atom::known(name)))
                    .collect(),
                tail: Box::new(erly_etf::Term::Nil),
            };
            let run = run_checked_probe("eep76_priority_msg_test", "across", &[], expected);
            // Each priority reply publishes directly into the quiet receiver,
            // leaving no AliasMsg frontier for the next authored send.
            assert_eq!(
                run.counts.fitting_alias_sends_published, 3,
                "{:?}",
                run.counts
            );
            assert_eq!(run.counts.fitting_sends_published, 9, "{:?}", run.counts);
            assert_eq!(
                run.counts.stops_of("SelectedSendRequested"),
                0,
                "{:?}",
                run.counts
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn local_monitor_relationships_commit_without_owning_settlement() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            for entry in ["monitor_cycles", "monitor_alias_cycles"] {
                let run = run_probe(entry, &[40]);
                assert!(
                    run.counts.fitting_monitor_commits > 0,
                    "{entry}: {:?}",
                    run.counts
                );
                assert_eq!(
                    run.counts.fitting_demonitor_commits, 40,
                    "each ordinary local demonitor fits its atom terminal: {:?}",
                    run.counts
                );
                assert_eq!(
                    run.counts.fitting_relationship_terminals,
                    run.counts.fitting_relationship_commits
                );
                assert!(
                    run.counts.stops_of("ProcessBifSettlementReady") < 80,
                    "fitting relationships do not reenter owning settlement: {:?}",
                    run.counts
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn typed_relationship_refusal_after_terminal_exits_without_replay() {
    assert_relationship_fault_does_not_replay(RelationshipFault::Refuse);
}

#[test]
fn relationship_panic_after_terminal_exits_without_replay() {
    assert_relationship_fault_does_not_replay(RelationshipFault::Panic);
}

fn assert_relationship_fault_does_not_replay(fault: RelationshipFault) {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let run = run_checked_probe_with_fault(
                "inline_effect_probes",
                "monitor_cycles",
                &[40],
                erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
                fault,
            );
            assert_eq!(
                run.counts.fitting_relationship_terminals, 1,
                "the original synchronous terminal installs once: {:?}",
                run.counts
            );
            assert_eq!(
                run.counts.fitting_relationship_commits, 0,
                "post-terminal fault cannot replay its provider or commit another relationship: {:?}",
                run.counts
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn fitting_demonitor_preserves_the_post_bif_gc_boundary() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let primary = Scheduler::new(AtomTable::default(), bifs).unwrap();
            let mut schedulers = SchedulerSet::build(primary, 1).into_schedulers();
            let scheduler = &mut schedulers[0];
            let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "inline_effect_probes",
            ))
            .unwrap();
            let lowered =
                lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
            let module = scheduler
                .activate_portable_module(Arc::new(lowered))
                .unwrap();
            let reference = scheduler.vm_identity_domain().mint_ref([91, 0, 0]).unwrap();
            let function = scheduler
                .atom_table()
                .intern("demonitor_gc_boundary")
                .unwrap();
            let entry = scheduler
                .prepare_selected_direct_entry(
                    function,
                    &[erly_etf::Term::Reference(reference.to_erly())],
                )
                .unwrap();
            let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
            scheduler
                .test_with_resident_mut_preserving_membership(&pid, |process| {
                    process.request_gc(dreamvm_process::GcRequest::Major);
                })
                .unwrap();
            let collections = scheduler.vm_registries().gc_accounting.totals().0;
            drop(effect_counters::take());
            let result = scheduler.run_one();
            let counts = effect_counters::take();
            assert_eq!(counts.fitting_monitor_commits, 0, "{counts:?}");
            assert_eq!(
                counts.fitting_demonitor_commits, 1,
                "the unknown ordinary reference uses the fitting atom terminal: {counts:?}"
            );
            assert!(
                matches!(result, RunResult::Yielded(ref ran) if ran == &pid),
                "{result:?}"
            );
            assert!(scheduler.test_with_resident(&pid, |_| ()).is_some());
            assert!(scheduler.vm_registries().gc_accounting.totals().0 > collections);
            for _ in 0..32 {
                match scheduler.run_one() {
                    RunResult::Exited(exited, _, value) if exited == pid => {
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(value).unwrap(),
                            erly_etf::Term::Atom(erly_symbols::Atom::known("reached"))
                        );
                        let resumed = effect_counters::take();
                        assert_eq!(resumed.fitting_monitor_commits, 0, "{resumed:?}");
                        assert_eq!(resumed.fitting_demonitor_commits, 0, "{resumed:?}");
                        return;
                    }
                    RunResult::Exception(exited, error) if exited == pid => panic!("{error:?}"),
                    _ => {}
                }
            }
            panic!("the original demonitor call resumes and returns once");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn sibling_gen_call_keeps_relationships_in_the_dispatcher() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            // The caller is on home 1 and the fixture pins its server to home 0.
            // Drive and assert activity on both actual owners.
            let run = run_checked_probe_on_homes(
                "inline_effect_probes",
                "gen_calls_sibling",
                &[20],
                erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
                RelationshipFault::None,
                2,
                1,
            );
            assert_eq!(run.counts.fitting_monitor_commits, 20, "{:?}", run.counts);
            assert_eq!(run.counts.fitting_demonitor_commits, 20, "{:?}", run.counts);
            assert_eq!(
                run.counts.fitting_alias_sends_published, 20,
                "{:?}",
                run.counts
            );
            assert_eq!(run.counts.fitting_sends_published, 41, "{:?}", run.counts);
            assert_eq!(
                run.counts.stops_of("SelectedSendRequested"),
                0,
                "{:?}",
                run.counts
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn sibling_gen_call_flush_keeps_active_demonitor_in_the_dispatcher() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let run = run_checked_probe_on_homes(
                "inline_effect_probes",
                "gen_calls_sibling_flush",
                &[20],
                erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
                RelationshipFault::None,
                2,
                1,
            );
            assert_eq!(run.counts.fitting_monitor_commits, 20, "{:?}", run.counts);
            assert_eq!(run.counts.fitting_demonitor_commits, 20, "{:?}", run.counts);
            assert_eq!(
                run.counts.fitting_alias_sends_published, 20,
                "{:?}",
                run.counts
            );
            assert_eq!(run.counts.fitting_sends_published, 41, "{:?}", run.counts);
            assert_eq!(
                run.counts.stops_of("SelectedSendRequested"),
                0,
                "{:?}",
                run.counts
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn pinned_otp_gen_server_calls_use_fitting_sibling_relationships() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let probe = |rounds| {
                run_checked_probe_on_homes(
                    "inline_effect_probes",
                    "otp_gen_calls_sibling",
                    &[rounds],
                    erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
                    RelationshipFault::None,
                    2,
                    1,
                )
            };
            let short = probe(1);
            let long = probe(20);
            #[cfg(not(feature = "fault-inject"))]
            assert!(long.counts.rootless_signal_publications - short.counts.rootless_signal_publications >= 19,
                "the real OTP caller must publish scalar relationships through the rootless transaction");
            assert_eq!(long.scoped_external_sends - short.scoped_external_sends, 19,
                "the pinned OTP caller must invoke the original send intercept under its packed loan");
            assert_eq!(
                long.packed_alias_sends - short.packed_alias_sends,
                19,
                "the pinned OTP server reply must use the packed alias consumer"
            );
            dreamvm_interp::dispatch_observation::force_all_slow(true);
            let full_short = probe(1);
            let full = probe(20);
            dreamvm_interp::dispatch_observation::force_all_slow(false);
            assert_eq!(full.packed_alias_sends, 0);
            assert_eq!(full.scoped_external_sends, 0);
            assert_eq!(full.packed_process_call_continuations, 0);
            assert!(long.packed_process_call_continuations - short.packed_process_call_continuations >= 19,
                "the real OTP caller must retain successful canonical calls inside its burst");
            assert_eq!(short.reductions, full_short.reductions);
            assert_eq!(long.reductions, full.reductions);
            assert!(
                long.scoped_relationship_calls - short.scoped_relationship_calls >= 19,
                "the pinned OTP gen_server caller must enter the scoped relationship consumer"
            );
            assert_eq!(
                long.counts.fitting_monitor_commits - short.counts.fitting_monitor_commits,
                19,
                "short {:?}, long {:?}",
                short.counts,
                long.counts
            );
            assert_eq!(
                long.counts.fitting_demonitor_commits - short.counts.fitting_demonitor_commits,
                19,
                "short {:?}, long {:?}",
                short.counts,
                long.counts
            );
            assert_eq!(
                long.counts.fitting_alias_sends_published
                    - short.counts.fitting_alias_sends_published,
                19,
                "short {:?}, long {:?}",
                short.counts,
                long.counts
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn warmed_fitting_minor_collections_do_not_allocate() {
    let _observation = GLOBAL.observe_global().expect("installed test provider");
    let before = dreamvm_alloc::thread_allocations();
    let control = std::hint::black_box(vec![0_u8; 128]);
    assert!(dreamvm_alloc::thread_allocations() > before);
    drop(control);
    let before = dreamvm_alloc::thread_allocations();
    let allocator = dreamvm_alloc::capture_allocator();
    let mut control = allocator_api2::vec::Vec::new_in(allocator);
    control
        .try_reserve_exact(128)
        .expect("positive direct allocation");
    control.push(1_u8);
    std::hint::black_box(&control);
    assert!(dreamvm_alloc::thread_allocations() > before);
    drop(control);
    let cost = per_round("minor_gc_rounds", |n| vec![n]);
    cost.report("fitting_minor");
    // The primitive's BIF invocation still constructs its atom result and
    // owns a retained completion. Each warmed collection itself is checked
    // above, from complete root counting through committed root writeback.
    assert!(
        cost.mallocs <= 2.0,
        "unexpected work outside collection: {cost:?}"
    );
}

#[test]
fn etf_decode_grows_physical_reserve_without_repeated_minor_collections() {
    run_probe_on_scheduler_stack("etf_old_reserve");
}

#[test]
fn measured_cursor_refusal_precedes_cold_reservation_and_callback() {
    use core::convert::Infallible;
    use dreamvm_gc::{ProcessHeap, ProcessRegionPostCollection, Rootset};
    use dreamvm_term::{
        AtomIndex, PreparedTermBuildPlan, RegionSetCollectionKind, TermBuildRootMap,
        VmIdentityDomain, VmIdentityRuntimeOwner,
    };

    let _observation = GLOBAL.observe_global().expect("installed test provider");
    let before = dreamvm_alloc::thread_allocations();
    let control = std::hint::black_box(vec![0_u8; 128]);
    assert!(dreamvm_alloc::thread_allocations() > before);
    drop(control);
    let mut control = allocator_api2::vec::Vec::<u8, _>::new_in(dreamvm_alloc::capture_allocator());
    let before = dreamvm_alloc::thread_allocations();
    control.try_reserve_exact(128).unwrap();
    assert!(dreamvm_alloc::thread_allocations() > before);
    drop(control);

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut root = heap.with_term_scope(|scope| scope.nil());
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(7)?;
        let root = builder.tuple(&[value])?;
        builder.select_result(root)
    })
    .unwrap();
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut root);
    });
    for (kind, minimum) in [
        (RegionSetCollectionKind::Full, 233),
        (RegionSetCollectionKind::Minor, 233),
        (RegionSetCollectionKind::Minor, 4185),
    ] {
        heap.with_term_scope(|mut scope| {
            scope
                .collect_with_region_root_inventory_and_min_heap_size(
                    &lease,
                    kind,
                    minimum,
                    |admission| {
                        admission.admit(root).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut root);
                        Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
                    },
                )
                .unwrap();
        });
    }
    heap.with_term_scope(|mut scope| {
        assert!(scope.observation().max_heap_young_limit >= 4185);
        let before = dreamvm_alloc::thread_allocations();
        let declined = scope
            .with_young_built_term(1024, 8, |_| {
                panic!("an impossible measured direct cohort must not start building")
            })
            .unwrap();
        assert!(declined.is_none());
        assert_eq!(dreamvm_alloc::thread_allocations() - before, 0);
        let fitted = scope
            .with_young_built_term(2, 0, |cursor| cursor.alloc_tuple_from_slice(&[root]))
            .unwrap();
        assert!(fitted.is_some());
        assert_eq!(
            scope
                .with_term_ref(root, |term| {
                    term.with_tuple_element(0, |value| value.as_small())
                        .unwrap()
                })
                .unwrap(),
            Some(Some(7))
        );
    });
}

#[test]
fn fitting_self_timers_do_not_escape_on_each_arm_or_cancel() {
    let short = run_probe("timer_start_cancel", &[16]);
    let long = run_probe("timer_start_cancel", &[96]);
    assert!(
        long.counts.fitting_timer_arms > short.counts.fitting_timer_arms,
        "{:?}",
        long.counts
    );
    assert_eq!(
        long.counts.fitting_timer_accesses - short.counts.fitting_timer_accesses,
        80
    );
    assert!(
        long.counts.settlement_stops() - short.counts.settlement_stops() < 4,
        "{:?}",
        long.counts
    );
}

#[test]
fn timed_tokenless_receive_removal_stays_in_dispatch() {
    let short = run_probe("timer_receive", &[16]);
    let long = run_probe("timer_receive", &[96]);
    assert!(
        long.counts.stops_of("WaitingForTimeout") > short.counts.stops_of("WaitingForTimeout") + 60,
        "the committed fixture really arms its receive deadlines: {:?}",
        long.counts
    );
    assert_eq!(
        long.receive_timer_cancellations - short.receive_timer_cancellations,
        80,
        "each fitting removal retains its original cancellation observation"
    );
    assert!(
        long.counts.stops_of("ResidentReceiveRemovalRequested")
            - short.counts.stops_of("ResidentReceiveRemovalRequested")
            < 4,
        "a timed removal does not need one owning settlement per message: {:?}",
        long.counts
    );
}
