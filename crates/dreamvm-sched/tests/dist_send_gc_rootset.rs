#![cfg(feature = "beam")]

//! A detached remote-send envelope survives the sender's actual collection.
//!
//! The committed BEAM fixture sends `[42]`, then requests self collection.
//! Distribution consumes its complete owned envelope after the sender exits.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::Pid;
use erly_etf::Term;

/// A remote identity routes the send to the distribution outbox.
fn remote_pid() -> Pid {
    let node = erly_symbols::Atom::from_utf8(b"other@host").expect("valid node atom");
    Pid::external(erly_symbols::Pid::new(node, 7, 0, 1))
}

#[test]
fn parked_remote_send_survives_slot_boundary_gc() {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .expect("parse committed remote-send fixture");
    let module: DreamModule = lower(&repr, &bifs).expect("lower remote-send fixture");
    let mut sched =
        Scheduler::new(AtomTable::default(), bifs.clone()).expect("qualified test VM clock");
    {
        let repr = dreamvm_loader::parse_beam(
            dreamvm_test_fixtures::otp_fixture_bytes("erlang").expect("pinned wrapper fixture"),
        )
        .expect("parse pinned self-GC wrapper");
        let wrapper: DreamModule = lower(&repr, &bifs).expect("lower pinned self-GC wrapper");
        sched
            .activate_portable_module(std::sync::Arc::new(wrapper))
            .expect("activate pinned self-GC wrapper");
    }
    let remote = remote_pid();
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate distribution GC module");
    let function = sched
        .atom_table()
        .intern("remote_send_gc")
        .expect("entry atom");
    let entry = sched
        .prepare_selected_direct_entry(function, &[Term::Pid(remote.to_erly())])
        .expect("prepare selected remote PID argument");
    let pid = sched.spawn_activated_module(module, entry, SpawnOpts::default());
    let collections_before = sched.vm_registries().gc_accounting.totals().0;

    let mut exited = false;
    for _ in 0..200 {
        match sched.run_one() {
            RunResult::Exited(p, _, _) if p == pid => {
                exited = true;
                break;
            }
            RunResult::Exception(p, error) if p == pid => {
                if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = &error
                {
                    panic!(
                        "remote-send fixture raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                    );
                }
                panic!("remote-send fixture raised: {error:?}");
            }
            RunResult::Drained => {
                sched.park_for_io_public(1);
            }
            _ => {}
        }
    }
    if !exited {
        let state = sched.test_with_resident(&pid, |process| {
            (
                process.status.clone(),
                process.pending_trap.is_some(),
                process.trap_wants_mailbox,
                process.flags.gc_request,
                process.has_pending_system_gc(),
                process.has_pending_signals(),
                process.has_staged_arrival(),
            )
        });
        let pending_sends = sched.pending_dist_sends().len();
        let collections = sched.vm_registries().gc_accounting.totals().0;
        let snapshot = sched.render_process_snapshot();
        panic!(
            "remote_send_gc/1 did not complete: state(status,trap,mailbox_await,gc_request,system_gc,signals,staged)={state:?} pending_sends={pending_sends} collections_before={collections_before} collections={collections}\n{snapshot}"
        );
    }
    assert!(
        sched.vm_registries().gc_accounting.totals().0 > collections_before,
        "the retained distribution envelope crosses an actual sender collection"
    );

    let mut parked = sched.dist_outbox().take_sends();
    assert_eq!(parked.len(), 1, "exactly one remote send is retained");
    let (_target, from, payload) = parked.pop().expect("one remote send").into_parts();
    assert_eq!(
        from, pid,
        "the detached envelope retains its sender identity"
    );
    let (message, _token) = payload.into_owned_parts();
    let message = dreamvm_etf::owned_to_etf(message).expect("export retained remote message");
    assert_eq!(
        message,
        Term::List {
            elements: vec![Term::SmallInteger(42)],
            tail: Box::new(Term::Nil),
        },
        "the detached message remains the proper list [42] after collection"
    );
    assert!(
        !sched.test_contains_resident(&pid),
        "the sender has retired"
    );
}
