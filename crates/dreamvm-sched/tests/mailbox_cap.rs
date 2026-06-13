//! M3 integration tests for the additive `max_message_queue_len` mailbox cap.
//!
//! # What these tests cover
//!
//! The DREAM-only hard mailbox cap (`[resilience] max_message_queue_len`). OTP
//! has NO mailbox cap of any kind, so there is no differential oracle for the
//! cap-ARMED behaviour -- it is a DREAM extension. The *additive* guarantee is
//! proven by the cap-OFF path: with the default (cap off) the exact same
//! fixture behaves byte-for-byte like C BEAM (unbounded mailbox, same FIFO
//! ordering, no kill).
//!
//! - **Cap armed -> typed kill** (`mailbox_cap_overflow`, cap on): a producer
//!   floods a consumer parked in a non-matching selective receive past the cap.
//!   The consumer is terminated with `{message_queue_overflow, N}`; a LINKED
//!   observer receives the propagated reason. No message is dropped or
//!   reordered -- the cap kills the process, never discards a message.
//!
//! - **Cap off == C BEAM** (`mailbox_cap_overflow`, cap off, the additive
//!   proof): the same flood does NOT kill the consumer; it drains the whole
//!   mailbox in FIFO order and acks. This is exactly C BEAM behaviour
//!   (verified differentially against OTP 29.0.1: the unbounded mailbox grows
//!   and drains in order, no kill).
//!
//! - **Below-cap semantics untouched** (`mailbox_cap_fifo_intact`, cap on but
//!   not breached): with the cap armed at 50 and the mailbox kept under it,
//!   FIFO + selective-receive semantics are byte-for-byte normal -- the cap is
//!   a process-kill backstop, not a mailbox mutation.
//!
//! # Why a custom harness
//!
//! The cap is a VM-wide config knob (`Scheduler::set_max_message_queue_len`),
//! not settable from inside a `.beam`. These tests build a scheduler, arm (or
//! leave off) the cap, then drive the fixture -- the only way to exercise both
//! the armed and off paths against the SAME fixture.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Load a `.beam` fixture, optionally arm the mailbox cap, spawn `Module:run/0`,
/// drive to completion, and return the result term. `cap == 0` leaves the cap
/// OFF (the default); `cap > 0` arms it.
fn run_fixture_with_cap(fixture_name: &str, cap: u64) -> Term {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture_name);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");

    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");

    let mut sched = Scheduler::new(atom_table, bif_table);
    if cap > 0 {
        sched.set_max_message_queue_len(cap);
        assert_eq!(sched.max_message_queue_len(), cap, "cap wired through");
    } else {
        assert_eq!(sched.max_message_queue_len(), 0, "cap defaults OFF");
    }
    let arc_mod = Arc::new(module.clone());
    sched.register_module(Arc::clone(&arc_mod));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut consecutive_drains = 0;
    for _ in 0..10_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry_pid => return value,
            RunResult::Exception(pid, err) if pid == entry_pid => {
                panic!("fixture {fixture_name}: entry pid raised: {err:?}")
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains >= 50 {
                    panic!(
                        "fixture {fixture_name}: scheduler drained 50 times consecutively without forward progress"
                    )
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            RunResult::NodeTerminated(r) => panic!("node terminated: {r:?}"),
            _ => {
                consecutive_drains = 0;
            }
        }
    }
    panic!("fixture {fixture_name}: entry pid did not exit within 10_000 slots")
}

/// Assert the result is a 2-tuple `{Atom, Int}` and return `(atom_name, int)`.
fn expect_tagged_int(result: &Term) -> (String, i64) {
    match result.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let tag = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                other => panic!("expected atom tag, got {other:?}"),
            };
            let n = match elems[1].view() {
                ReprView::Int(n) => n,
                other => panic!("expected int, got {other:?}"),
            };
            (tag, n)
        }
        other => panic!("expected 2-tuple result, got {other:?}"),
    }
}

/// Cap ARMED: the flooded consumer is terminated with
/// `{message_queue_overflow, N}` and the linked observer (run/0) receives the
/// propagated reason. The fixture floods 40 messages; the cap is armed at 10,
/// so the queue crosses it and the kill fires. run/0 returns `{killed, 10}`.
#[test]
fn mailbox_cap_breach_kills_with_typed_reason() {
    let result = run_fixture_with_cap("mailbox_cap_overflow", 10);
    let (tag, n) = expect_tagged_int(&result);
    assert_eq!(tag, "killed", "consumer must die with the overflow reason");
    assert_eq!(n, 10, "the reason tuple carries the configured cap N");
}

/// Cap OFF (the additive proof, differential vs C BEAM): the SAME flood does
/// not kill the consumer; it drains all 40 messages in FIFO order and acks.
/// This is byte-for-byte C BEAM behaviour -- the cap is invisible to a program
/// that never enabled it. run/0 returns `{survived, 40}`.
#[test]
fn mailbox_cap_off_is_byte_for_byte_c_beam() {
    let result = run_fixture_with_cap("mailbox_cap_overflow", 0);
    let (tag, n) = expect_tagged_int(&result);
    assert_eq!(
        tag, "survived",
        "with the cap off the consumer must NOT be killed (matches C BEAM)"
    );
    assert_eq!(
        n, 40,
        "all 40 flood messages drained in FIFO order -- no drop, no reorder"
    );
}

/// Cap ARMED but mailbox kept under it: FIFO + selective-receive semantics are
/// untouched. The cap is armed at 50; the fixture queues 11 messages (well
/// under) and asserts a selective receive pulls the priority message out of
/// order while the {flood, _} prefix stays in strict FIFO order behind it.
/// Proves the cap does not perturb below-threshold mailbox semantics.
#[test]
fn mailbox_cap_below_threshold_preserves_fifo_and_selective_receive() {
    let result = run_fixture_with_cap("mailbox_cap_fifo_intact", 50);
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!("expected `pass` (FIFO + selective receive intact), got {other:?}"),
    }
}
