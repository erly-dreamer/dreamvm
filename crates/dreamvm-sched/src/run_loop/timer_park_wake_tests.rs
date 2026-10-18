//! Late publications must interrupt the actual timer park, without waiting for
//! an unrelated timer. Coordination exists only in this owning test module.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

thread_local! {
    static ENTRY: RefCell<Option<(Sender<()>, Receiver<()>)>> = const { RefCell::new(None) };
}

pub(super) async fn observe_entry(sleep: tokio::time::Sleep, wait_ms: u64) {
    // The select has constructed all its futures before polling this arm.
    // Its publisher runs only after that point and acknowledges publication
    // before this arm returns Pending, so no sleep-based ordering is inferred.
    if let Some((entered, published)) = ENTRY.with_borrow_mut(Option::take) {
        assert!(
            wait_ms >= 1_000,
            "original timer park only waits {wait_ms}ms"
        );
        entered
            .send(())
            .expect("publisher observes actual park entry");
        published
            .recv_timeout(Duration::from_secs(2))
            .expect("publisher commits its original source after park entry");
    }
    sleep.await;
}

#[cfg(feature = "beam")]
mod tests {
    use super::*;
    use crate::{NativeCallbackReceiver, NativeCallbackTryRecvError, Scheduler};
    use erly_etf::Term;
    use erly_symbols::Atom;
    use std::future::Future;
    use std::sync::Arc;
    use std::task::Context;
    use std::time::Instant;

    fn receive(scheduler: &mut Scheduler, mut receiver: NativeCallbackReceiver) -> Term {
        for _ in 0..10_000 {
            let _ = scheduler.run_one();
            match receiver.try_recv() {
                Ok(value) => return value,
                Err(NativeCallbackTryRecvError::Empty) => {}
                Err(error) => panic!("original callback result failed: {error:?}"),
            }
        }
        panic!("original callback did not finish within its slot bound");
    }

    fn late_publication(trace_lifecycle: bool) {
        std::thread::Builder::new()
            .name("timer-park-owner".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async move {
                    let mut bifs = dreamvm_bif_erlang::BifTable::new();
                    bifs.extend_process_bif_resolver();
                    let mut scheduler =
                        Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
                    let mut timer_module = None;
                    for fixture in ["arith", "selected_inbox_timer_authority"] {
                        let beam = dreamvm_loader::parse_beam(
                            dreamvm_test_fixtures::fixture_bytes(fixture),
                        )
                        .unwrap();
                        let module = dreamvm_ir::lower(
                            &beam,
                            scheduler.arc_environment().bifs.bif_table.as_ref(),
                        )
                        .unwrap();
                        let module = scheduler
                            .activate_portable_module(Arc::new(module))
                            .unwrap();
                        if fixture == "selected_inbox_timer_authority" {
                            timer_module = Some(module);
                        }
                    }
                    let function = scheduler.atom_table().intern("arm").unwrap();
                    let entry = scheduler
                        .prepare_selected_direct_entry(function, &[Term::Integer(2_000)])
                        .unwrap();
                    let timer_owner = scheduler.spawn_activated_module(
                        timer_module.unwrap(),
                        entry,
                        dreamvm_process::SpawnOpts::default(),
                    );
                    let mut timer = None;
                    for _ in 0..10_000 {
                        match scheduler.run_one() {
                            crate::RunResult::Exited(pid, _, value) if pid == timer_owner => {
                                timer = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                                break;
                            }
                            crate::RunResult::Exception(pid, error) if pid == timer_owner => {
                                panic!("actual timer arming process failed: {error:?}");
                            }
                            _ => {}
                        }
                    }
                    assert!(matches!(timer, Some(Term::Reference(_))));
                    let handle = scheduler.native_callback_handle();
                    assert!(scheduler.kernel.next_scheduler_deadline().is_some());
                    for _ in 0..10_000 {
                        if matches!(scheduler.run_one(), crate::RunResult::Drained) {
                            break;
                        }
                    }
                    assert!(!scheduler.kernel.has_beam_tasks());
                    assert!(scheduler.time_until_next_timer().unwrap() > Duration::from_secs(1));
                    // Setup exercised ingress and trap completion. Consume only its
                    // notification debt; all setup work has already settled.
                    let mut context = Context::from_waker(std::task::Waker::noop());
                    let port_notify = scheduler.io.port_table.data_notify();
                    for notify in [
                        port_notify,
                        &scheduler.io.sched_inbox_notify,
                        &scheduler.io.socket_delivery_notify,
                        scheduler.kernel.external_ingress_notify(),
                    ] {
                        while std::pin::pin!(notify.notified())
                            .poll(&mut context)
                            .is_ready()
                        {}
                    }

                    let lifecycle = Arc::clone(&scheduler.env.trace_lifecycle);
                    let producer_lifecycle = Arc::clone(&lifecycle);
                    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
                    let (published_tx, published_rx) = std::sync::mpsc::channel();
                    ENTRY.with_borrow_mut(|entry| *entry = Some((entered_tx, published_rx)));
                    let producer = std::thread::spawn(move || {
                        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                        let (callback, reservation) = if trace_lifecycle {
                            let reservation = producer_lifecycle.try_reserve().unwrap();
                            producer_lifecycle.flush_wake_after_restore();
                            (None, Some(reservation))
                        } else {
                            let callback = handle
                                .request(
                                    Atom::known("arith"),
                                    Atom::known("add"),
                                    vec![Term::SmallInteger(1), Term::SmallInteger(2)],
                                )
                                .unwrap();
                            (Some(callback), None)
                        };
                        published_tx.send(()).unwrap();
                        (callback, reservation)
                    });
                    let started = Instant::now();
                    assert!(scheduler.park_until_next_timer());
                    let elapsed = started.elapsed();
                    let (callback, reservation) = producer.join().unwrap();
                    if let Some(callback) = callback {
                        assert!(matches!(
                            receive(&mut scheduler, callback),
                            Term::SmallInteger(3)
                        ));
                    } else {
                        assert!(lifecycle.request().is_some());
                        drop(reservation);
                        lifecycle.flush_wake_after_restore();
                        assert!(lifecycle.request().is_none());
                    }
                    assert!(
                        elapsed < Duration::from_millis(1_000),
                        "late publication waited for unrelated timer: {elapsed:?}"
                    );
                });
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn timer_park_wakes_for_late_host_ingress() {
        late_publication(false);
    }

    #[test]
    fn timer_park_wakes_for_late_trace_lifecycle() {
        late_publication(true);
    }
}
