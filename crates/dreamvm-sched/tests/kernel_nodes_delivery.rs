//! v0.8 C7: node topology as `Delivery` -- the producer/consumer wire-agreement
//! proof.
//!
//! The scheduler's `monitor_nodes` fan-out, driven with the full-info
//! subscription the native `Env::monitor_nodes` verb installs
//! (`MonitorNodesOpts::NATIVE_FULL`), emits a `{nodeup, Node, Info}` term into a
//! subscriber's mailbox. `dreamvm-messaging`'s `classify_with_kernel` -- given
//! the process's `KernelMask` -- decodes that exact term into a typed
//! `Delivery::NodeUp` carrying a fully-populated `NodeInfo`. A real
//! `DistEvent::NodeUp` drives the whole path, so the PRODUCER (fan-out) and
//! CONSUMER (classify) are proven to agree on the wire shape end to end.
//!
//! The verb's own effect (arming the flag + mask, snapshotting the pool) is
//! unit-tested in `dreamvm-interp`
//! (`monitor_nodes_verb_arms_flag_and_mask_and_snapshots_the_pool`); here the
//! process is armed directly so the fan-out + classify agreement is isolated.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_messaging::{Delivery, KernelMask, NodeType, classify_with_kernel};
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_process::{MonitorNodesOpts, SpawnOpts};
use dreamvm_resources::DistEvent;
use dreamvm_sched::Scheduler;

/// A stand-in protocol type: it exists only to give `classify_with_kernel` a
/// `T`. The NODES kernel arm fires before any `T` decode, so its shape is
/// irrelevant to the assertion -- it just proves the generic still resolves.
#[derive(Encode, Decode, PartialEq, Debug)]
#[term(tuple)]
struct Irrelevant {
    x: u32,
}

#[test]
fn nodeup_fanout_classifies_as_a_typed_nodeup() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let sub = sched.process_table_mut().spawn(SpawnOpts::default());

    // Arm the process exactly as `Env::monitor_nodes` does: the full-info
    // subscription the fan-out replays, plus the NODES classifier bit.
    {
        let p = sched.process_table_mut().get_mut(&sub).unwrap();
        p.flags.monitor_nodes.push(MonitorNodesOpts::NATIVE_FULL);
        p.flags.arm_kernel(KernelMask::NODES);
    }
    sched.process_table_mut().take_pending_wakeups();

    // A visible peer joins, carrying a connection id.
    sched.apply_dist_events(vec![DistEvent::NodeUp {
        is_hidden: false,
        node: erly_symbols::NodeName::parse("peer@host").unwrap(),
        connection_id: Some(7),
    }]);

    let proc = sched.process_table().get(&sub).unwrap();
    assert_eq!(
        proc.inbox.message_len(),
        1,
        "the armed subscriber must receive exactly one nodeup message"
    );
    let raw = proc.inbox.peek_all()[0].clone();
    let mask = proc.flags.kernel_mask;

    match classify_with_kernel::<Irrelevant>(OwnedTerm::from_raw(&raw), mask) {
        Delivery::NodeUp { node, info } => {
            assert_eq!(node.as_str(), "peer@host", "the node atom round-trips");
            assert_eq!(
                info.connection_id,
                Some(7),
                "the full-info fan-out carried the connection id into NodeInfo"
            );
            assert!(
                matches!(info.node_type, Some(NodeType::Visible)),
                "a visible peer reports node_type visible"
            );
            assert!(info.reason.is_none(), "a nodeup carries no nodedown reason");
        }
        _ => panic!("the fan-out nodeup must classify as Delivery::NodeUp under the NODES mask"),
    }
}
