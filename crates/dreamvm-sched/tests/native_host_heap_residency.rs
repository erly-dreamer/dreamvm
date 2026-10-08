//! Native Rust host traffic stays outside BEAM process heap residency.
//!
//! Compound semantic messages pass through selected owner ingress and the
//! actual owned callback. A Rust host runs no bytecode collection boundary;
//! consumed messages must leave its resident heap empty and unchanged. Native
//! admission also forces off-heap mailbox residency regardless of SpawnOpts.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::OwnedTerm;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Consume the actual owned callback message and retain only a scalar count.
struct Sink(Arc<AtomicUsize>);

impl RustProcess for Sink {
    fn handle_message_owned(&mut self, _msg: OwnedTerm) -> Vec<OwnedTerm> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Vec::new()
    }
}

/// A compound semantic input, so an immediate-only fixture cannot hide a leak.
fn structured_message(n: i64) -> Vec<i64> {
    (0..40).map(|i| n + i).collect()
}

#[test]
fn a_native_hosts_heap_does_not_grow_with_message_traffic() {
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let consumed = Arc::new(AtomicUsize::new(0));
    let pid = sched
        .admit_root_rust_host(
            Sink(Arc::clone(&consumed)),
            RootRustHostConfig::new(SpawnOpts::default(), "gen_server"),
        )
        .expect("test process capacity");
    let initial = sched
        .test_selected_process_heap_observation(&pid)
        .expect("the native resident has its canonical heap observation");
    assert_eq!(
        initial.live_words, 0,
        "native admission starts with no live heap cells"
    );

    for round in 0..10 {
        for i in 0..500_i64 {
            sched
                .host_op_sender()
                .send_selected_host_source(
                    pid.clone(),
                    dreamvm_node_substrate::SendDest::LocalPid(pid.clone()),
                    dreamvm_node_substrate::SelectedHostSendSource::from_typed(structured_message(
                        i,
                    )),
                )
                .unwrap_or_else(|_| panic!("live host admits exact structured source"));
        }
        let expected = (round + 1) * 500;
        // Selected ingress retains preparation, publication and callback phases;
        // a single legacy mailbox flush pass is not their completion boundary.
        for _ in 0..10_000 {
            if matches!(sched.run_one(), dreamvm_sched::RunResult::Drained) {
                sched.park_for_io_public(1);
            }
            if consumed.load(Ordering::Relaxed) == expected {
                break;
            }
        }
        assert_eq!(
            consumed.load(Ordering::Relaxed),
            expected,
            "each round must consume every structured message exactly once"
        );
        assert_eq!(
            sched.test_with_resident(&pid, |process| process.inbox.message_len()),
            Some(0),
            "the complete drive must consume the whole mailbox"
        );
        let heap = sched
            .test_selected_process_heap_observation(&pid)
            .expect("the native host remains resident");
        assert_eq!(
            heap.live_words, 0,
            "native message traffic must retain no heap cells"
        );
        assert_eq!(
            heap.total_heap_size, initial.total_heap_size,
            "native message traffic must not grow its heap backing"
        );
    }
}

/// The residency is forced at the mint point, not left to the caller's
/// `SpawnOpts` -- a native host spawned with a plain `SpawnOpts::default()`
/// (which is `on_heap`) still comes up `off_heap`.
#[test]
fn spawn_rust_process_forces_off_heap_message_residency() {
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let pid = sched
        .admit_root_rust_host(
            Sink(Arc::new(AtomicUsize::new(0))),
            RootRustHostConfig::new(SpawnOpts::default(), "gen_server"),
        )
        .expect("test process capacity");
    assert!(
        sched
            .test_with_resident(&pid, |process| {
                process.flags.message_queue_data_off_heap
            })
            .expect("alive"),
        "every native process is off_heap regardless of the SpawnOpts it was handed"
    );
}
