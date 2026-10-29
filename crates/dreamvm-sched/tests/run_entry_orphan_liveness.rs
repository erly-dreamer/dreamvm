#![cfg(feature = "beam")]

//! `Scheduler::run_entry` must hand back the entry process's value the moment
//! that process exits, whatever the rest of the node is still doing.
//!
//! ## What went wrong
//!
//! `run_entry` used to capture the entry's value and then keep driving until
//! the run queue emptied, returning the captured value only from its `Drained`
//! arm. Any process that never stops being runnable therefore withheld an
//! answer that had already been computed, with no bound at all: the run queue
//! stayed non-empty, `Drained` never arrived, and the scheduler thread sat at
//! 100% CPU for as long as the caller was willing to wait. A quieter version of
//! the same hostage rode the timer wheel, because that `Drained` arm consulted
//! `park_until_next_timer` before it considered returning, so an orphan parked
//! in a long `receive ... after T` pushed the return out toward `T`.
//!
//! Neither shape is hypothetical. A persistent TLS or TCP acceptor that loops
//! `transport_accept` is the first one exactly: once its listen socket closes,
//! every further accept answers `{error, closed}` immediately, so the acceptor
//! becomes a tight loop. `ranch_acceptor:loop/4` guards against precisely this
//! with its own `{error, closed} -> exit(closed)` clause, but nothing in the VM
//! required an acceptor to be that careful, and
//! `dreamvm/tests/tls_acceptor_failed_handshake_liveness.rs` wedged on it for
//! its full 120 second cap after the TLS handshakes it was actually testing had
//! all already completed.
//!
//! ## What OTP does
//!
//! OTP ends an equivalent run at the entry's exit and not one instruction
//! later. `escript:run/2` (`lib/stdlib/src/escript.erl`) is
//! `Module:main(Args), my_halt(0)`, so the entry function returning halts the
//! node and takes every process it left behind with it. DREAM's own production
//! driver already agreed -- `BootExecutor::drive_until_exit` returns
//! `DriveOutcome::Returned(value)` straight off the target's normal exit --
//! and `run_entry` was the one driver that did not.
//!
//! ## Shape
//!
//! The orphan is spawned FIRST so it is already in the run queue when the entry
//! runs, then `run_entry` must still return the entry's value well inside a
//! wall-clock cap. The cap runs on its own thread and is never joined on
//! failure, because the pre-fix behaviour is a non-terminating drive rather
//! than a wrong answer: without that, a regression hangs the suite instead of
//! failing it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};
use dreamvm_term::OwnedTerm;

/// Generous enough that ordinary scheduling jitter or a loaded host never trips
/// it, while the defect it pins is unbounded and trips it every time.
const CAP: Duration = Duration::from_secs(30);

fn lower_fixture(name: &str) -> DreamModule {
    let bytes = dreamvm_test_fixtures::fixture_bytes(name);
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{name}.beam: parse failed: {e:?}"));
    lower(&repr, &BifTable::new()).unwrap_or_else(|e| panic!("{name}.beam: lower failed: {e:?}"))
}

/// A process that never stops being runnable must not hold up the entry's
/// value.
///
/// `fairness_balanced:spin/1` is a tight self-recursive countdown: it yields at
/// each reduction-budget boundary and immediately re-enqueues, so it is
/// runnable at every slot boundary. Seeded with a countdown far larger than the
/// cap can reach, it is the deterministic stand-in for an acceptor looping on
/// `{error, closed}`.
#[test]
fn run_entry_returns_while_a_spinning_orphan_is_still_runnable() {
    // Observe the scalar terminal on the owning driver before handing the
    // result back to the deadline observer.
    let (tx, rx) = std::sync::mpsc::channel::<i64>();

    std::thread::Builder::new()
        .name("run-entry-orphan-driver".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let mut sched = Scheduler::new(AtomTable::default(), BifTable::new())
                .expect("qualified test VM clock");

            let spinner = lower_fixture("fairness_balanced");
            let spinner = sched
                .activate_portable_module(Arc::new(spinner))
                .expect("activate exact spinner owner");
            let spin = sched
                .atom_table()
                .intern("spin")
                .expect("intern spin/1 name");
            // Larger than the number of reductions this test can burn through
            // inside its cap, so the orphan is still counting down when the
            // assertion runs.
            sched.spawn_activated_module(
                spinner,
                EntryPoint {
                    function: spin,
                    args: vec![OwnedTerm::portable_small(1_000_000_000).expect("small countdown")],
                },
                SpawnOpts::default(),
            );

            let arith = lower_fixture("arith");
            let arith = sched
                .activate_portable_module(Arc::new(arith))
                .expect("activate exact arithmetic owner");
            let add = sched.atom_table().intern("add").expect("intern add/2 name");
            let entry = sched.spawn_activated_module(
                arith,
                EntryPoint {
                    function: add,
                    args: vec![
                        OwnedTerm::portable_small(2).expect("small input"),
                        OwnedTerm::portable_small(3).expect("small input"),
                    ],
                },
                SpawnOpts::default(),
            );

            let value = sched.run_entry(&entry).expect("arith:add/2 must not raise");
            let n = value
                .as_portable_small()
                .expect("arith:add/2 must answer a small integer");
            let _ = tx.send(n);
        })
        .expect("spawn production-sized orphan driver");

    let deadline = Instant::now() + CAP;
    let value = loop {
        match rx.try_recv() {
            Ok(value) => break value,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                // Leak the driving thread rather than joining it: the failure
                // being pinned is a `run_entry` that never returns at all.
                assert!(
                    Instant::now() < deadline,
                    "run_entry did not return within {CAP:?} while a spinning orphan \
                     process stayed runnable. The entry process's value was already \
                     computed; a process that outlives the entry must not be able to \
                     withhold it. OTP ends the run at the entry's exit \
                     (escript:run/2 -> Module:main(Args), my_halt(0))."
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("the run_entry thread died without producing a value")
            }
        }
    };

    assert_eq!(
        value, 5,
        "run_entry must return the entry process's own value"
    );
}
