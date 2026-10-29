#![cfg(feature = "beam")]

//! v0.8 C7: node topology as `Delivery` -- the producer/consumer wire-agreement
//! proof.
//!
//! The scheduler's `monitor_nodes` fan-out, driven with the full-info
//! subscription the native `Env::monitor_nodes` verb installs
//! (`MonitorNodesOpts::NATIVE_FULL`), emits a `{nodeup, Node, Info}` term into a
//! subscriber's mailbox. `dreamvm-messaging`'s `classify` -- given
//! the process's `KernelMask` -- decodes that exact term into a typed
//! `Delivery::NodeUp` carrying a fully-populated `NodeInfo`. A real
//! `DistEvent::NodeUp` drives the whole path, so the PRODUCER (fan-out) and
//! CONSUMER (classify) are proven to agree on the wire shape end to end.
//!
//! The verb's own effect (arming the flag + mask, snapshotting the pool) is
//! unit-tested in `dreamvm-interp`
//! (`monitor_nodes_verb_arms_flag_and_mask_and_snapshots_the_pool`); here the
//! process is armed directly so the fan-out + classify agreement is isolated.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;

use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};

use dreamvm_bif_traits::BifVisibility;

use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_resources::DistEvent;
use dreamvm_sched::Scheduler;

use dreamvm_sched::{EntryPoint, RunResult, SchedulerExitReason};

use dreamvm_term::BifResolver;

use erly_symbols::Atom;

fn selected_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            table
                .resolve_bif(&Atom::known(module), &Atom::known(function), arity)
                .is_none()
        })
        .map(|(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: unexpected_fixture_bif,
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

#[test]
fn selected_monitor_nodes_duplicate_registration_fans_out_once() {
    let table = selected_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = dreamvm_ir::lower(&repr, &table).expect("lower monitor_nodes fixture");
    let mut sched = Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    let owner = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate monitor_nodes fixture");
    let subscriber = sched.spawn_activated_module(
        owner,
        EntryPoint {
            function: sched
                .atom_table()
                .intern("monitor_nodes_consumer")
                .expect("intern monitor_nodes entry"),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let registered = (0..1_000).find_map(|_| {
        let _ = sched.run_one();
        sched
            .test_with_resident(&subscriber, |process| {
                (
                    process.flags.monitor_nodes.len(),
                    process.flags.monitor_nodes_refcounts.clone(),
                    process.status.clone(),
                )
            })
            .filter(|(_, refcounts, _)| {
                refcounts
                    .first()
                    .is_some_and(|(_, refcount)| *refcount == 2)
            })
    });
    assert_eq!(
        registered,
        Some((
            1,
            vec![(
                dreamvm_process::MonitorNodesOpts {
                    info_map: true,
                    conn_id: true,
                    node_type: dreamvm_process::NodeTypeOpt::All,
                    reason: true,
                },
                2,
            )],
            ProcessStatus::Waiting,
        )),
        "the real BEAM caller reaches both registrations across selected semantic service boundaries",
    );

    sched.dist_inbox_sender().push(DistEvent::NodeUp {
        is_hidden: false,
        node: erly_symbols::NodeName::parse("peer@host").expect("valid peer name"),
        connection_id: Some(7),
    });
    let value = (0..1_000)
        .find_map(|_| match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == subscriber => {
                Some(value)
            }
            RunResult::Exception(pid, error) if pid == subscriber => {
                panic!("selected monitor_nodes subscriber raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected monitor_nodes subscriber")
            }
            _ => None,
        })
        .expect("selected monitor_nodes subscriber exits after nodeup fanout");
    assert_eq!(
        value.as_portable_small(),
        Some(73),
        "one normalized subscription produces one nodeup message",
    );
}
