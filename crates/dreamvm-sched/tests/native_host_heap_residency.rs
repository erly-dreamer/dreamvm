//! A native process's BEAM-side heap must not grow with message traffic.
//!
//! # The leak this pins closed
//!
//! DREAM's only garbage-collection point is the interpreter's slot boundary in
//! `Scheduler::run_one`. A native process runs no bytecode, so it never reaches
//! it: `drive_rust_hosts` flushes the mailbox through `RustProcess::handle_message`
//! and never sweeps anything.
//!
//! That was survivable only if nothing accumulated on a native process's heap --
//! and something did. Under the default `on_heap` message-queue residency,
//! `Process::copy_message_home` copies EVERY inbound message into the receiver's
//! young region. The native host then consumed the message and dropped it, and
//! the cells stayed. Forever. The heap of every native pid on the node grew
//! strictly linearly with the traffic through it, and the worst victims were the
//! long-lived system hosts (net_kernel, file_server, io_server, code_server,
//! global, erpc), which are exactly the pids a busy node routes the most
//! messages through.
//!
//! The fix is OTP's own answer, forced at the single mint point for native
//! processes (`spawn_rust_process`): `message_queue_data = off_heap`
//! (`erlang.erl:8176` -- "*All* messages in the message queue will be stored
//! outside the process heap ... *no* messages in the message queue will be part
//! of a garbage collection of the process"). A native process has no heap worth
//! collecting, so its messages must not land there. It also makes the term the
//! host hands to its tokio drive task heap-independent, which that cross-thread
//! hand-off always needed.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::Term;

/// A native process that consumes every message and keeps nothing -- the shape
/// of every host in `dreamvm-host-runtime` (they forward the term onward and
/// hold no BEAM state).
struct Sink;

impl RustProcess for Sink {
    fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
        Vec::new()
    }
}

/// A message with real structure: a 40-cell list. An immediate (a small int)
/// would allocate nothing and hide the leak.
fn structured_message(n: i64) -> Term {
    (0..40).fold(Term::nil(), |acc, i| Term::cons(Term::from(n + i), acc))
}

/// Ten rounds of 500 structured messages, each round fully consumed. The heap
/// must be flat, not linear.
///
/// Before the `off_heap` residency this read 20_000 cells after round 0 and
/// 200_000 after round 9 -- 40 cells per message, retained for the life of the
/// process, with an empty mailbox to show for it.
#[test]
fn a_native_hosts_heap_does_not_grow_with_message_traffic() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let pid = sched
        .admit_root_rust_host(
            Sink,
            RootRustHostConfig::new(SpawnOpts::default(), "gen_server"),
        )
        .expect("test process capacity");

    let mut heap_per_round = Vec::new();
    for _round in 0..10 {
        for i in 0..500i64 {
            sched.test_with_resident_ops(|residents| {
                residents.send(&pid, structured_message(i));
            });
        }
        sched.run_one();
        let (message_len, heap_cells) = sched
            .test_with_resident(&pid, |process| {
                (
                    process.inbox.message_len(),
                    process.heap.young_len() + process.heap.old_len(),
                )
            })
            .expect("the native host is alive");
        assert_eq!(
            message_len, 0,
            "the drive pass must consume the whole mailbox"
        );
        heap_per_round.push(heap_cells);
    }

    assert!(
        heap_per_round.iter().all(|&cells| cells == 0),
        "a native process's messages are off-heap, so its heap stays empty no \
         matter how much traffic it consumes; got per-round cell counts {heap_per_round:?} \
         (a rising series is the un-collectable message-copy leak: nothing in the \
         scheduler ever GCs a native pid)"
    );
}

/// The residency is forced at the mint point, not left to the caller's
/// `SpawnOpts` -- a native host spawned with a plain `SpawnOpts::default()`
/// (which is `on_heap`) still comes up `off_heap`.
#[test]
fn spawn_rust_process_forces_off_heap_message_residency() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let pid = sched
        .admit_root_rust_host(
            Sink,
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
