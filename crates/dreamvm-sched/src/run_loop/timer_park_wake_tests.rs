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

    #[derive(Clone, Copy)]
    enum Publication {
        Host,
        TraceLifecycle,
        Distribution,
        TicktimeReply,
    }

    fn exited(scheduler: &mut Scheduler, target: &dreamvm_term::Pid) -> Term {
        for _ in 0..10_000 {
            match scheduler.run_one() {
                crate::RunResult::Exited(pid, _, value) if &pid == target => {
                    return dreamvm_etf::owned_to_etf(value).unwrap();
                }
                crate::RunResult::Exception(pid, error) if &pid == target => {
                    panic!("original receiver failed: {error:?}");
                }
                _ => {}
            }
        }
        panic!("original receiver did not exit within its slot bound");
    }

    fn late_publication(publication: Publication) {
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
                    let timer_module = timer_module.unwrap();
                    let timer_owner = scheduler.spawn_activated_module(
                        Arc::clone(&timer_module),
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
                    let mut target = None;
                    let mut tick_reply = None;
                    match publication {
                        Publication::Distribution => {
                            let function = scheduler.atom_table().intern("target").unwrap();
                            let entry = scheduler.prepare_selected_direct_entry(function, &[]).unwrap();
                            let pid = scheduler.spawn_activated_module(
                                timer_module, entry, dreamvm_process::SpawnOpts::default(),
                            );
                            let mut waiting = false;
                            for _ in 0..10_000 {
                                if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref p) if p == &pid) {
                                    waiting = true;
                                    break;
                                }
                            }
                            assert!(waiting, "the original receiver reaches its real receive");
                            target = Some(pid);
                        }
                        Publication::TicktimeReply => {
                            let (module, _) = scheduler.env.native_entry(
                                &Atom::known("dreamvm_internal"),
                                &Atom::known("set_net_ticktime"), 2,
                            ).expect("the actual registered native entry exists");
                            let function = scheduler.atom_table().intern("set_net_ticktime").unwrap();
                            let entry = scheduler.prepare_selected_direct_entry(
                                function, &[Term::Integer(6_000), Term::SmallInteger(0)],
                            ).unwrap();
                            let pid = scheduler.spawn_activated_module(
                                module, entry, dreamvm_process::SpawnOpts::default(),
                            );
                            let state = scheduler.net_ticktime_state();
                            for _ in 0..10_000 {
                                let _ = scheduler.run_one();
                                let mut requests = state.drain();
                                if let Some(request) = requests.pop() {
                                    assert!(requests.is_empty());
                                    assert_eq!(request.milliseconds, 6_000);
                                    assert_eq!(request.transition_period_ms, 0);
                                    tick_reply = Some(request.reply);
                                    break;
                                }
                            }
                            assert!(tick_reply.is_some(), "the actual BIF publishes its original request");
                            assert_eq!(scheduler.kernel.with_resident(&pid, |process| {
                                process.status == dreamvm_process::ProcessStatus::TrapWaiting
                                    && process.pending_trap.is_some()
                            }), Some(true));
                            target = Some(pid);
                        }
                        Publication::Host | Publication::TraceLifecycle => {}
                    }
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
                        &scheduler.io.dist_inbox_notify,
                    ] {
                        while std::pin::pin!(notify.notified())
                            .poll(&mut context)
                            .is_ready()
                        {}
                    }

                    let lifecycle = Arc::clone(&scheduler.env.trace_lifecycle);
                    let producer_lifecycle = Arc::clone(&lifecycle);
                    let dist_sender = scheduler.dist_inbox_sender();
                    let dist_notify = scheduler.dist_inbox_notify();
                    let dist_target = target.clone();
                    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
                    let (published_tx, published_rx) = std::sync::mpsc::channel();
                    ENTRY.with_borrow_mut(|entry| *entry = Some((entered_tx, published_rx)));
                    let producer = std::thread::spawn(move || {
                        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                        let (callback, reservation) = match publication {
                            Publication::TraceLifecycle => {
                                let reservation = producer_lifecycle.try_reserve().unwrap();
                                producer_lifecycle.flush_wake_after_restore();
                                (None, Some(reservation))
                            }
                            Publication::Host => {
                                let callback = handle.request(
                                    Atom::known("arith"), Atom::known("add"),
                                    vec![Term::SmallInteger(1), Term::SmallInteger(2)],
                                ).unwrap();
                                (Some(callback), None)
                            }
                            Publication::Distribution => {
                                dist_sender.try_push_one(dreamvm_resources::DistEvent::Send {
                                    to: dist_target.unwrap(),
                                    message: dreamvm_resources::OwnedMessageEnvelope::new(
                                        dreamvm_term::OwnedTerm::portable_atom(Atom::known("stop")),
                                        dreamvm_resources::StagedToken::Reset,
                                        false,
                                        dreamvm_resources::SelectedMessageFrom::Atom(Atom::known("undefined")),
                                    ),
                                }).unwrap_or_else(|_| panic!("original distribution queue admits its message"));
                                dist_notify.notify_one();
                                (None, None)
                            }
                            Publication::TicktimeReply => {
                                tick_reply.unwrap().send(
                                    dreamvm_resources::net_ticktime::NetTicktimeReply::Unchanged,
                                ).unwrap();
                                (None, None)
                            }
                        };
                        published_tx.send(()).unwrap();
                        (callback, reservation)
                    });
                    let started = Instant::now();
                    assert!(scheduler.park_until_next_timer());
                    let elapsed = started.elapsed();
                    let (callback, reservation) = producer.join().unwrap();
                    match publication {
                        Publication::Host => {
                            assert!(matches!(receive(&mut scheduler, callback.unwrap()), Term::SmallInteger(3)));
                        }
                        Publication::TraceLifecycle => {
                            assert!(lifecycle.request().is_some());
                            drop(reservation);
                            lifecycle.flush_wake_after_restore();
                            assert!(lifecycle.request().is_none());
                        }
                        Publication::Distribution | Publication::TicktimeReply => {
                            let value = exited(&mut scheduler, target.as_ref().unwrap());
                            let expected = match publication {
                                Publication::Distribution => "ok",
                                Publication::TicktimeReply => "unchanged",
                                _ => unreachable!(),
                            };
                            assert!(matches!(value, Term::Atom(ref atom) if atom.as_str() == expected));
                        }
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
    fn serviced_ingress_consumes_its_old_wake_without_touching_lifecycle() {
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                use futures_util::FutureExt;
                let mut scheduler = Scheduler::new(
                    dreamvm_atom_table::AtomTable::default(),
                    dreamvm_bif_erlang::BifTable::new(),
                ).unwrap();
                let target = scheduler.test_admit_resident(dreamvm_process::SpawnOpts::default());
                let timer_ref = scheduler.kernel.state.mint_ref();
                // This real control has no matching receive deadline. Its queue
                // publication is still a complete external ingress transaction.
                scheduler.io.sched_inbox_tx.send(
                    dreamvm_resources::CrossSchedSignal::SelectedReceiveTimeout { target, timer_ref }
                );
                scheduler.io.sched_inbox_notify.notify_one();
                scheduler.env.trace_lifecycle.wake().notify_one();
                assert!(scheduler.io.doorbell.has_pending());
                let _ = scheduler.run_one();
                assert!(scheduler.io.sched_inbox_rx.is_empty());
                assert!(
                    scheduler.io.sched_inbox_notify.notified().now_or_never().is_none(),
                    "serviced ingress must not leave an old permit for an empty turn"
                );
                assert!(scheduler.env.trace_lifecycle.wake().notified().now_or_never().is_some(),
                    "lifecycle wake is independent of ordinary ingress");
            }).unwrap().join().unwrap();
    }

    #[test]
    fn timer_park_wakes_for_late_host_ingress() {
        late_publication(Publication::Host);
    }

    #[test]
    fn timer_park_wakes_for_late_trace_lifecycle() {
        late_publication(Publication::TraceLifecycle);
    }
    #[test]
    fn timer_park_wakes_for_late_distribution_message() {
        late_publication(Publication::Distribution);
    }

    #[test]
    fn timer_park_wakes_for_late_ticktime_reply() {
        late_publication(Publication::TicktimeReply);
    }
}
