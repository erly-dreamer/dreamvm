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
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_etf::Term as EtfTerm;

/// Load a `.beam` fixture, optionally arm the mailbox cap, spawn `Module:run/0`,
/// drive to completion, and return the result term. `cap == 0` leaves the cap
/// OFF (the default); `cap > 0` arms it.
fn run_fixture_with_cap(fixture_name: &str, cap: u64) -> EtfTerm {
    run_fixture_with_policy_change(fixture_name, cap, None)
}

fn run_fixture_with_policy_change(fixture_name: &str, cap: u64, next_cap: Option<u64>) -> EtfTerm {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture_name);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");

    let atom_table = AtomTable::default();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");

    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    for name in ["otp/erlang", "otp/lists"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse pinned wrapper");
        let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned wrapper");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate exact wrapper owner");
    }
    if cap > 0 {
        sched.set_max_message_queue_len(cap).unwrap();
        assert_eq!(sched.max_message_queue_len(), cap, "cap wired through");
    } else {
        assert_eq!(sched.max_message_queue_len(), 0, "cap defaults OFF");
    }
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let sibling = next_cap.map(|_| sched.new_sibling(dreamvm_sched::SchedulerId(2)));
    let mut next_cap = next_cap;
    let mut consecutive_drains = 0;
    for _ in 0..10_000 {
        let outcome = sched.run_one();
        if let Some(cap) = next_cap.take() {
            sibling
                .as_ref()
                .unwrap()
                .set_max_message_queue_len(cap)
                .unwrap();
        }
        match outcome {
            RunResult::Exited(pid, _, value) if pid == entry_pid => {
                return dreamvm_etf::owned_to_etf(value).expect("project owned fixture result");
            }
            RunResult::Exception(pid, err) if pid == entry_pid => match err {
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stack) = exception.into_parts();
                    let stack = format!("{:?}", dreamvm_etf::owned_to_etf(stack));
                    panic!(
                        "fixture {fixture_name}: entry pid raised {class:?}: {:?}; stack={}",
                        dreamvm_etf::owned_to_etf(reason),
                        stack.chars().take(1200).collect::<String>()
                    );
                }
                other => panic!("fixture {fixture_name}: entry pid fault: {other:?}"),
            },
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
fn expect_tagged_int(result: &EtfTerm) -> (String, i64) {
    let EtfTerm::Tuple(tuple) = result else {
        panic!("expected 2-tuple result, got {result:?}");
    };
    assert_eq!(tuple.len(), 2);
    let EtfTerm::Atom(tag) = &tuple[0] else {
        panic!("expected atom tag, got {:?}", tuple[0]);
    };
    let n = match &tuple[1] {
        EtfTerm::SmallInteger(n) => i64::from(*n),
        EtfTerm::Integer(n) => i64::from(*n),
        other => panic!("expected int, got {other:?}"),
    };
    (tag.to_string(), n)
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
    match &result {
        EtfTerm::Atom(a) if a.as_str() == "pass" => {}
        other => panic!("expected `pass` (FIFO + selective receive intact), got {other:?}"),
    }
}

#[test]
fn sibling_mailbox_policy_changes_apply_after_a_running_slot() {
    let tightened = run_fixture_with_policy_change("mailbox_cap_overflow", 0, Some(10));
    assert_eq!(expect_tagged_int(&tightened), ("killed".to_owned(), 10));
    let relaxed = run_fixture_with_policy_change("mailbox_cap_overflow", 10, Some(0));
    assert_eq!(expect_tagged_int(&relaxed), ("survived".to_owned(), 40));
}
