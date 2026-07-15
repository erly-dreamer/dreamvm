//! Integration coverage for the `max_message_queue_len` mailbox cap.
//!
//! OTP has no mailbox cap, so only the disabled path has an OTP oracle. These
//! tests cover the DREAM-specific configured behavior as well as the
//! compatibility boundary:
//!
//! - a breach terminates the owner with `{message_queue_overflow, N}`;
//! - disabling the cap preserves the pinned OTP result for the same flood;
//! - staying below the cap preserves FIFO and selective receive.
//!
//! # Why a custom harness
//!
//! The cap is VM-wide and cannot be set from inside a `.beam`, so the harness
//! configures the scheduler before driving the fixture.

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
        sched.set_max_message_queue_len(cap).unwrap();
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

/// A configured cap terminates the flooded consumer and propagates its reason
/// to the linked observer.
#[test]
fn mailbox_cap_breach_kills_with_typed_reason() {
    let result = run_fixture_with_cap("mailbox_cap_overflow", 10);
    let (tag, n) = expect_tagged_int(&result);
    assert_eq!(tag, "killed", "consumer must die with the overflow reason");
    assert_eq!(n, 10, "the reason tuple carries the configured cap N");
}

/// With the cap disabled, the same flood has the pinned OTP result: the
/// consumer drains all 40 messages in FIFO order.
#[test]
fn mailbox_cap_disabled_matches_otp() {
    let result = run_fixture_with_cap("mailbox_cap_overflow", 0);
    let (tag, n) = expect_tagged_int(&result);
    assert_eq!(
        tag, "survived",
        "with the cap off the consumer must survive, matching OTP"
    );
    assert_eq!(
        n, 40,
        "all 40 flood messages drained in FIFO order -- no drop, no reorder"
    );
}

/// Staying below a configured cap preserves FIFO and selective receive.
#[test]
fn mailbox_cap_below_threshold_preserves_fifo_and_selective_receive() {
    let result = run_fixture_with_cap("mailbox_cap_fifo_intact", 50);
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!("expected `pass` (FIFO + selective receive intact), got {other:?}"),
    }
}
