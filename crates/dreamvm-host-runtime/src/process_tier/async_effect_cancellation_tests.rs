use super::*;
use dreamvm_resources::ResourceOwnerRegistry;
use std::task::{Context, Poll, Waker};

#[test]
fn select_cancellation_before_owner_service_preserves_the_intent_boundary() {
    #[cfg(feature = "beam")]
    let scheduler_stack_size = dreamvm_sched::BEAM_INTERP_STACK_SIZE;
    #[cfg(not(feature = "beam"))]
    let scheduler_stack_size = dreamvm_sched::NATIVE_SCHEDULER_STACK_SIZE;
    std::thread::Builder::new()
        .stack_size(scheduler_stack_size)
        .spawn(|| {
            #[cfg(feature = "beam")]
            let mut scheduler = dreamvm_sched::Scheduler::new(
                dreamvm_atom_table::AtomTable::default(),
                dreamvm_bif_erlang::BifTable::new(),
            )
            .expect("test scheduler");
            #[cfg(not(feature = "beam"))]
            let mut scheduler = dreamvm_sched::Scheduler::new();
            let mailbox = Arc::new(NativeMailbox::default());
            let pid = scheduler
                .admit_root_rust_host(
                    TaskBridge::new(Arc::clone(&mailbox)),
                    dreamvm_sched::RootRustHostConfig::new(SpawnOpts::default(), "async-cancel"),
                )
                .expect("admit the real mailbox owner");
            let effects = RuntimeHostEffects::resident(
                dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
                    scheduler.host_op_sender(),
                    pid,
                )
                .expect("bind the original resident generation"),
            );
            let mut context = Context::from_waker(Waker::noop());
            let mut receive = Box::pin(mailbox.receive(&effects, None, false));
            assert!(receive.as_mut().poll(&mut context).is_pending());
            assert!(mailbox.state.lock().unwrap().request.is_some());
            let generation = mailbox.state.lock().unwrap().generation;

            drop(receive);
            {
                let state = mailbox.state.lock().unwrap();
                assert!(state.request.is_some());
                assert_eq!(state.generation, generation);
            }

            scheduler.run_one();
            assert!(mailbox.state.lock().unwrap().request.is_none());

            let mut replacement = Box::pin(mailbox.receive(&effects, None, false));
            assert!(replacement.as_mut().poll(&mut context).is_pending());
            assert!(mailbox.state.lock().unwrap().request.is_some());
            let replacement_generation = mailbox.state.lock().unwrap().generation;
            assert!(replacement_generation > generation);

            drop(replacement);
            {
                let state = mailbox.state.lock().unwrap();
                assert!(state.request.is_some());
                assert_eq!(state.generation, replacement_generation);
            }
            scheduler.run_one();
            assert!(mailbox.state.lock().unwrap().request.is_none());
        })
        .expect("spawn canonical scheduler stack")
        .join()
        .unwrap();
}

#[tokio::test]
async fn select_cancellation_after_commit_retires_one_delivery() {
    let mut test = test_context("async-commit@host");
    let mailbox = Arc::clone(&test.ctx.mailbox);
    let mut receive = Box::pin(test.ctx.recv::<u64>());
    let mut context = Context::from_waker(Waker::noop());
    assert!(receive.as_mut().poll(&mut context).is_pending());
    let generation = mailbox.state.lock().unwrap().generation;
    let mut bridge = TaskBridge {
        mailbox: Arc::clone(&mailbox),
        selected: Some((
            generation,
            dreamvm_process::ResidentNativeMessageKind::Message,
        )),
        preparing: None,
    };
    // Ordinary owner dispatch publishes only after receive-trace settlement.
    bridge.handle_message_owned(OwnedTerm::portable_small(7).unwrap());
    assert!(
        mailbox
            .state
            .lock()
            .unwrap()
            .request
            .as_ref()
            .unwrap()
            .result
            .is_some()
    );
    tokio::select! {
        biased;
        () = std::future::ready(()) => {}
        _ = &mut receive => panic!("the control branch wins"),
    }
    drop(receive);
    assert!(mailbox.state.lock().unwrap().request.is_none());
    assert!(bridge.selected.is_none());
    // The completion is gone, never requeued, and close is independent of
    // a user's future being polled again.
    let mut next = Box::pin(test.ctx.recv::<u64>());
    assert!(next.as_mut().poll(&mut context).is_pending());
    drop(bridge);
    assert!(matches!(
        next.as_mut().poll(&mut context),
        Poll::Ready(None)
    ));
}

#[test]
fn canceled_traced_completion_cannot_satisfy_a_new_receive() {
    let mut test = test_context("async-generation@host");
    let mailbox = Arc::clone(&test.ctx.mailbox);
    let mut context = Context::from_waker(Waker::noop());
    let mut first = Box::pin(test.ctx.recv::<u64>());
    assert!(first.as_mut().poll(&mut context).is_pending());
    let generation = mailbox.state.lock().unwrap().generation;
    drop(first);
    let mut next = Box::pin(test.ctx.recv::<u64>());
    assert!(next.as_mut().poll(&mut context).is_pending());
    let mut bridge = TaskBridge {
        mailbox: Arc::clone(&mailbox),
        selected: Some((
            generation,
            dreamvm_process::ResidentNativeMessageKind::Message,
        )),
        preparing: None,
    };
    bridge.handle_message_owned(OwnedTerm::portable_small(7).unwrap());
    assert!(next.as_mut().poll(&mut context).is_pending());
    assert!(bridge.selected.is_none());
}

#[cfg(feature = "beam")]
#[test]
fn resident_service_polls_initial_and_arrival_work_but_not_idle_hosts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Host {
        polls: Arc<AtomicUsize>,
        messages: Arc<AtomicUsize>,
    }
    impl RustProcess for Host {
        fn take_message_owned(
            &mut self,
            residents: &mut dreamvm_process::ResidentOps<'_, '_>,
            pid: &DreamPid,
        ) -> dreamvm_process::ResidentNativeMailboxTakeOutcome<
            Option<(OwnedTerm, Option<dreamvm_process::OwnedSeqTraceToken>)>,
        > {
            self.polls.fetch_add(1, Ordering::SeqCst);
            dreamvm_rust_process::take_native_message_with_residents(residents, pid)
        }
        fn handle_message_owned(&mut self, message: OwnedTerm) {
            assert_eq!(message.as_portable_small(), Some(19));
            self.messages.fetch_add(1, Ordering::SeqCst);
        }
    }
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let mut scheduler = dreamvm_sched::Scheduler::new(
                dreamvm_atom_table::AtomTable::default(),
                dreamvm_bif_erlang::BifTable::new(),
            )
            .unwrap();
            let polls = Arc::new(AtomicUsize::new(0));
            let messages = Arc::new(AtomicUsize::new(0));
            let pid = scheduler
                .admit_root_rust_host(
                    Host {
                        polls: Arc::clone(&polls),
                        messages: Arc::clone(&messages),
                    },
                    dreamvm_sched::RootRustHostConfig::new(SpawnOpts::default(), "owner-service"),
                )
                .unwrap();
            assert!(matches!(scheduler.run(), dreamvm_sched::RunResult::Drained));
            assert_eq!(polls.load(Ordering::SeqCst), 1);
            for _ in 0..32 {
                scheduler.run_one();
            }
            assert_eq!(polls.load(Ordering::SeqCst), 1);
            assert!(
                scheduler.test_deliver_owned_message(&pid, OwnedTerm::portable_small(19).unwrap())
            );
            assert!(matches!(scheduler.run(), dreamvm_sched::RunResult::Drained));
            assert_eq!(messages.load(Ordering::SeqCst), 1);
            assert_eq!(
                scheduler.test_with_resident(&pid, |process| process.pending_message_len()),
                Some(0)
            );
            let settled = polls.load(Ordering::SeqCst);
            assert!(settled > 1);
            for _ in 0..32 {
                scheduler.run_one();
            }
            assert_eq!(polls.load(Ordering::SeqCst), settled);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "beam")]
#[test]
fn canceled_bounded_detach_retires_before_a_new_receive_generation() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let mut scheduler = dreamvm_sched::Scheduler::new(
                dreamvm_atom_table::AtomTable::default(),
                dreamvm_bif_erlang::BifTable::new(),
            )
            .expect("test scheduler");
            let clock = scheduler.enable_virtual_clock();
            clock.freeze();
            let mailbox = Arc::new(NativeMailbox::default());
            let pid = scheduler
                .admit_root_rust_host(
                    TaskBridge {
                        mailbox: Arc::clone(&mailbox),
                        selected: None,
                        preparing: None,
                    },
                    dreamvm_sched::RootRustHostConfig::new(SpawnOpts::default(), "test-async"),
                )
                .expect("admit original async bridge");
            let effects = RuntimeHostEffects::Resident(
                dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
                    scheduler.host_op_sender(),
                    pid.clone(),
                )
                .expect("bind original resident generation"),
            );
            // Scalars now complete in their first owner pass. Use actual
            // compound work beyond that bounded slice so cancellation still
            // intersects a retained detach rather than an invented pause.
            const ELEMENTS: usize = 512;
            effects
                .send_selected_host_source(
                    pid.clone(),
                    dreamvm_node_substrate::SendDest::LocalPid(pid.clone()),
                    dreamvm_node_substrate::SelectedHostSendSource::from_typed(vec![
                        11_u64;
                        ELEMENTS
                    ]),
                )
                .unwrap_or_else(|_| panic!("the original source enters live resident ingress"));
            for _ in 0..100 {
                scheduler.run_one();
                if let Some(delay) = scheduler.time_until_next_timer() {
                    clock.advance(delay);
                }
                if scheduler.test_with_resident(&pid, |process| process.pending_message_len())
                    == Some(1)
                {
                    break;
                }
            }
            assert_eq!(
                scheduler.test_with_resident(&pid, |process| process.pending_message_len()),
                Some(1)
            );
            let mut context = Context::from_waker(Waker::noop());
            let mut first = Box::pin(mailbox.receive(&effects, None, false));
            assert!(first.as_mut().poll(&mut context).is_pending());
            let mut original = None;
            for _ in 0..100 {
                // One pass exposes the retained Pending generation. `run_one`
                // keeps servicing its due nomination until the receive ends.
                {
                    let mut drive = scheduler.drive_context();
                    drive.drain_host_ops_for_test();
                    if let Some(delay) = drive.time_until_next_timer() {
                        clock.advance(delay);
                    }
                    drive.drive_rust_hosts_for_bench();
                }
                original = scheduler
                    .test_with_resident(&pid, |process| {
                        process.resident_native_mailbox_detach_request()
                    })
                    .flatten();
                if original.is_some() {
                    break;
                }
                assert!(
                    mailbox
                        .state
                        .lock()
                        .unwrap()
                        .request
                        .as_ref()
                        .is_some_and(|request| request.result.is_none()),
                    "the first receive completes before its detach boundary is observable"
                );
            }
            let original = original.expect("original bounded detach retains its source");
            assert!(
                mailbox
                    .state
                    .lock()
                    .unwrap()
                    .request
                    .as_ref()
                    .is_some_and(|request| request.result.is_none()),
                "the retained detach has not completed the receive"
            );
            drop(first);
            let mut next = Box::pin(mailbox.receive(&effects, None, false));
            assert!(next.as_mut().poll(&mut context).is_pending());
            let mut current = Some(original);
            for _ in 0..100 {
                {
                    let mut drive = scheduler.drive_context();
                    drive.drain_host_ops_for_test();
                    if let Some(delay) = drive.time_until_next_timer() {
                        clock.advance(delay);
                    }
                    drive.drive_rust_hosts_for_bench();
                }
                current = scheduler
                    .test_with_resident(&pid, |process| {
                        process.resident_native_mailbox_detach_request()
                    })
                    .flatten();
                if current != Some(original) {
                    break;
                }
            }
            assert_ne!(
                current,
                Some(original),
                "new receive cannot inherit old candidate preparation"
            );
            assert_eq!(
                scheduler.test_with_resident(&pid, |process| process.pending_message_len()),
                Some(1)
            );
            let mut result = None;
            for _ in 0..100 {
                scheduler.run_one();
                if let Some(delay) = scheduler.time_until_next_timer() {
                    clock.advance(delay);
                }
                if let Poll::Ready(value) = next.as_mut().poll(&mut context) {
                    result = Some(value.expect("bounded receive succeeds"));
                    break;
                }
            }
            assert_eq!(
                dreamvm_etf::owned_to_etf(result.expect("bounded receive completes")).unwrap(),
                erly_etf::Term::List {
                    elements: vec![erly_etf::Term::SmallInteger(11); ELEMENTS],
                    tail: Box::new(erly_etf::Term::Nil),
                },
                "the new generation receives the complete unchanged original compound",
            );
            assert_eq!(
                scheduler.test_with_resident(&pid, |process| process.pending_message_len()),
                Some(0)
            );
        })
        .expect("spawn canonical scheduler stack")
        .join()
        .unwrap();
}

#[test]
fn timer_handle_retains_local_authority_across_distribution_activation() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let timer = fresh_process_ref(&domain);
    let token = domain
        .begin_distribution_incarnation()
        .expect("reserve distribution incarnation");
    let node = NodeName::parse("timer-authority@host").expect("node name");
    let mut reservation = dreamvm_term::NodeIdentityReservation::exact(node.clone(), 7)
        .expect("reserve wire identity");

    domain
        .activate_distribution(&token, &mut reservation)
        .expect("activate distribution");

    assert!(timer.local_parts(&domain).is_some());
    assert_eq!(timer.to_erly().node().as_str(), node.as_str());
    assert_eq!(timer.to_erly().creation(), 7);
    domain
        .finish_distribution_stop(token)
        .expect("finish distribution incarnation");
}

struct TestContext {
    ctx: AsyncCtx,
    // Keep receive open while exercising host effects without a mailbox producer.
    _mailbox: Arc<NativeMailbox>,
    host_ops: StdReceiver<HostOp>,
    _registry: Arc<ResourceOwnerRegistry>,
    // Retain the domain owner while selected effects resolve the published process.
    _table: dreamvm_process::ProcessTable,
}

fn test_context(node: &str) -> TestContext {
    let node_name = NodeName::parse(node).expect("valid node name");
    let mailbox = Arc::new(NativeMailbox::default());
    let (init_tx, _init_rx) = std::sync::mpsc::channel();
    let (host_op_tx, host_ops) = std::sync::mpsc::channel();
    let identity_domain = dreamvm_term::VmIdentityDomain::new();
    let incarnation = identity_domain
        .begin_distribution_incarnation()
        .expect("begin process-tier test incarnation");
    let mut reservation = dreamvm_term::NodeIdentityReservation::select(node_name, 0);
    identity_domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("activate process-tier test identity");
    drop(incarnation);
    let table = dreamvm_process::ProcessTable::new_in_domain(
        Arc::new(dreamvm_atom_table::AtomTable::default()),
        identity_domain.clone(),
    );
    let directory = table.pid_directory_handle();
    let (exact_pid, _generation) = directory
        .publish_observation_fixture()
        .expect("publish process-tier test process");
    let host_op_tx = HostOpSender::without_wake_in_domain(host_op_tx, identity_domain)
        .with_pid_directory(directory);
    let registry = Arc::new(ResourceOwnerRegistry::new(
        host_op_tx.identity_domain().clone(),
    ));
    let resource_owner = registry
        .capture_live_process(exact_pid.clone())
        .expect("test process is live");
    TestContext {
        ctx: AsyncCtx {
            pid: exact_pid,
            mailbox: Arc::clone(&mailbox),
            ack: AckLatch::new(init_tx),
            host_op_tx: RuntimeHostEffects::trusted(host_op_tx),
            kernel_mask: KernelMask::EMPTY,
            resource_owner,
        },
        _mailbox: mailbox,
        host_ops,
        _registry: registry,
        _table: table,
    }
}

#[test]
fn native_owner_prompt_coalesces_cancellation_and_rearm_until_service() {
    let test = test_context("coalesced-native-prompts@host");
    let RuntimeHostEffects::Trusted(sender) = &test.ctx.host_op_tx else {
        unreachable!("the unit fixture exposes its original effect channel")
    };
    let effects = RuntimeHostEffects::resident(
        dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
            sender.clone(),
            test.ctx.pid.clone(),
        )
        .unwrap(),
    );
    let mailbox = &test.ctx.mailbox;
    let mut context = Context::from_waker(Waker::noop());
    for _ in 0..1024 {
        let mut receive = Box::pin(mailbox.receive(&effects, None, false));
        assert!(receive.as_mut().poll(&mut context).is_pending());
        drop(receive);
    }
    let HostOp::Resident { subject, op, .. } =
        test.host_ops.try_recv().expect("one outstanding prompt")
    else {
        panic!("an endpoint prompt preserves its exact resident wrapper")
    };
    assert!(matches!(
        *op,
        dreamvm_node_substrate::ResidentHostOp::Service
    ));
    assert_eq!(subject, test.ctx.pid);
    assert!(test.host_ops.try_recv().is_err());

    // Nomination alone does not acknowledge the endpoint receipt. Model
    // the actual owner's mutex-protected entry, before it inspects intent.
    mailbox
        .state
        .lock()
        .unwrap()
        .owner_prompt
        .as_ref()
        .unwrap()
        .ack
        .complete(Ok(ProcessEffectOutcome::Done));
    let mut receive = Box::pin(mailbox.receive(&effects, None, false));
    assert!(receive.as_mut().poll(&mut context).is_pending());
    drop(receive);
    assert!(matches!(
        test.host_ops.try_recv(),
        Ok(HostOp::Resident { op, .. })
            if matches!(*op, dreamvm_node_substrate::ResidentHostOp::Service)
    ));
    assert!(test.host_ops.try_recv().is_err());
    mailbox.close();
}

#[cfg(feature = "beam")]
#[test]
fn lost_thread_apply_completion_refuses_effects_before_pid_teardown() {
    let TestContext {
        ctx,
        host_ops,
        _registry: registry,
        _table,
        ..
    } = test_context("thread-lost-apply@host");
    let pid = ctx.pid.clone();
    let caller = std::thread::spawn(move || {
        let mut ctx = ThreadCtx {
            pid: ctx.pid,
            mailbox: ctx.mailbox,
            ack: ctx.ack,
            host_op_tx: ctx.host_op_tx,
            kernel_mask: ctx.kernel_mask,
            resource_owner: ctx.resource_owner,
        };
        // This synthetic owner has no startup receipt. Exercise the
        // actual post-ready completion consumer; real spawning tests
        // separately qualify the public wrapper's ready fence.
        assert!(matches!(
            ctx.mailbox.apply_blocking(
                &ctx.host_op_tx,
                &ctx.pid,
                dreamvm_messaging::ProcessApplyTarget::Mfa {
                    module: Atom::known("erlang"),
                    function: Atom::known("self"),
                },
                dreamvm_node_substrate::ProcessApplyArguments::Owned(vec![]),
                false,
            ),
            Err(dreamvm_node_substrate::ProcessApplyError::Closed)
        ));
        assert_eq!(
            ctx.send(ctx.self_pid(), 1_u64),
            Err(ProcessEffectError::ProcessGone)
        );
        assert_eq!(
            ctx.link(ctx.self_pid()),
            Err(ProcessEffectError::ProcessGone)
        );
        assert_eq!(
            ctx.monitor(ctx.self_pid()),
            Err(ProcessEffectError::ProcessGone)
        );
        assert_eq!(
            ctx.send_after(ctx.self_pid(), Duration::ZERO, 1_u64),
            Err(ProcessEffectError::ProcessGone)
        );
        assert_eq!(
            ctx.trap_signal(Sig::Winch),
            Err(ProcessEffectError::ProcessGone)
        );
        assert!(matches!(ctx.probe::<u64>(), Err(TryRecvError::Closed)));
    });
    let HostOp::ApplyInProcess { request, .. } = host_ops
        .recv_timeout(Duration::from_secs(5))
        .expect("original apply dispatched")
    else {
        panic!("expected original apply request");
    };
    let generation = request.generation;
    drop(request.ack);
    caller.join().unwrap();
    // Cancellation is still queued. The original published PID remains
    // live, so these refusals cannot rely on eventual scheduler teardown.
    assert!(registry.capture_live_process(pid.clone()).is_ok());
    assert!(
        matches!(host_ops.recv_timeout(Duration::from_secs(5)).unwrap(),
        HostOp::CancelProcessApply { pid: canceled, generation: canceled_generation }
        if canceled == pid && canceled_generation == generation)
    );
    assert!(matches!(
        host_ops.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty | std::sync::mpsc::TryRecvError::Disconnected)
    ));
}

fn dead_target(ctx: &AsyncCtx) -> DreamPid {
    ctx.host_op_tx
        .identity_domain()
        .mint_pid(99, 0)
        .expect("valid absent local pid")
}

#[test]
fn dropping_acknowledged_timer_arm_cancels_before_commit() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("cancel@localhost");
    let pid = ctx.pid.clone();

    let mut arm = Box::pin(ctx.send_after(pid, Duration::ZERO, 42_u64));
    let mut task_context = Context::from_waker(Waker::noop());
    assert!(matches!(
        arm.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    let (reference, ack) = match host_ops.recv().expect("queued timer prepare") {
        HostOp::Resident { op, .. } => match *op {
            dreamvm_node_substrate::ResidentHostOp::ArmNativeTimerSource {
                ref_,
                deferred: true,
                ack: Some(ack),
                ..
            } => (ref_, ack),
            other => panic!("expected timer prepare, got {other:?}"),
        },
        other => panic!("expected timer prepare, got {other:?}"),
    };
    ack.complete(Ok(ProcessEffectOutcome::Done));
    drop(arm);

    match host_ops.recv().expect("queued timer compensation") {
        HostOp::Resident { op, .. } => match *op {
            dreamvm_node_substrate::ResidentHostOp::CancelNativeTimer { ref_, ack: None } => {
                assert_eq!(ref_, reference)
            }
            other => panic!("expected timer cancellation, got {other:?}"),
        },
        other => panic!("expected timer cancellation, got {other:?}"),
    }
}

#[test]
fn completed_timer_arm_commits_without_compensation() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("commit@localhost");
    let pid = ctx.pid.clone();

    let mut arm = Box::pin(ctx.send_after(pid, Duration::ZERO, 42_u64));
    let mut task_context = Context::from_waker(Waker::noop());
    assert!(matches!(
        arm.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    let (reference, ack) = match host_ops.recv().expect("queued timer prepare") {
        HostOp::Resident { op, .. } => match *op {
            dreamvm_node_substrate::ResidentHostOp::ArmNativeTimerSource {
                ref_,
                deferred: true,
                ack: Some(ack),
                ..
            } => (ref_, ack),
            other => panic!("expected timer prepare, got {other:?}"),
        },
        other => panic!("expected timer prepare, got {other:?}"),
    };
    ack.complete(Ok(ProcessEffectOutcome::Done));

    assert!(matches!(
        arm.as_mut().poll(&mut task_context),
        Poll::Ready(Ok(ref_)) if ref_ == reference
    ));
    drop(arm);
    match host_ops.recv().expect("queued timer commit") {
        HostOp::Resident { op, .. } => match *op {
            dreamvm_node_substrate::ResidentHostOp::CommitNativeTimer { ref_ } => {
                assert_eq!(ref_, reference)
            }
            other => panic!("expected timer commit, got {other:?}"),
        },
        other => panic!("expected timer commit, got {other:?}"),
    }
    assert!(
        host_ops.try_recv().is_err(),
        "completed arms do not queue cancellation"
    );
}

#[test]
fn dropping_acknowledged_monitor_does_not_publish_it() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("monitor-cancel@localhost");
    let dead_target = dead_target(&ctx);

    let mut monitor = Box::pin(ctx.monitor(dead_target));
    let mut task_context = Context::from_waker(Waker::noop());
    assert!(matches!(
        monitor.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    let ack = match host_ops.recv().expect("queued monitor prepare") {
        HostOp::Monitor {
            deferred: true,
            ack: Some(ack),
            ..
        } => ack,
        other => panic!("expected monitor prepare, got {other:?}"),
    };
    ack.complete(Ok(ProcessEffectOutcome::Done));
    drop(monitor);

    assert!(
        host_ops.try_recv().is_err(),
        "an abandoned monitor preparation has no published state to clean up"
    );
}

#[test]
fn completed_monitor_queues_commit_before_returning_handle() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("monitor-commit@localhost");
    let pid = ctx.pid.clone();
    let dead_target = dead_target(&ctx);

    let mut monitor = Box::pin(ctx.monitor(dead_target.clone()));
    let mut task_context = Context::from_waker(Waker::noop());
    assert!(matches!(
        monitor.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    let (reference, ack) = match host_ops.recv().expect("queued monitor prepare") {
        HostOp::Monitor {
            ref_,
            deferred: true,
            ack: Some(ack),
            ..
        } => (ref_, ack),
        other => panic!("expected monitor prepare, got {other:?}"),
    };
    ack.complete(Ok(ProcessEffectOutcome::Done));

    assert!(matches!(
        monitor.as_mut().poll(&mut task_context),
        Poll::Ready(Ok(handle)) if handle.as_ref() == &reference
    ));
    match host_ops.recv().expect("queued monitor commit") {
        HostOp::CommitMonitor {
            from,
            target: HostMonitorTarget::Pid(target),
            ref_,
        } => {
            assert_eq!(from, pid);
            assert_eq!(target, dead_target);
            assert_eq!(ref_, reference);
        }
        other => panic!("expected monitor commit, got {other:?}"),
    }
}

#[test]
fn dropped_link_before_or_after_prepare_ack_never_queues_commit() {
    for acknowledge_before_drop in [false, true] {
        let TestContext {
            _table,
            mut ctx,
            host_ops,
            ..
        } = test_context("link-cancel@localhost");
        let target = dead_target(&ctx);
        let mut link = Box::pin(ctx.link(target));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            link.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let ack = match host_ops.recv().expect("queued link prepare") {
            HostOp::Link {
                deferred: true,
                ack: Some(ack),
                ..
            } => ack,
            other => panic!("expected link prepare, got {other:?}"),
        };
        if acknowledge_before_drop {
            ack.complete(Ok(ProcessEffectOutcome::LinkPrepared { commit: true }));
            drop(link);
        } else {
            drop(link);
            ack.complete(Ok(ProcessEffectOutcome::LinkPrepared { commit: true }));
        }
        assert!(
            host_ops.try_recv().is_err(),
            "an abandoned link preparation must not publish a link"
        );
    }
}

#[test]
fn completed_link_queues_commit_in_the_returning_poll() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("link-commit@localhost");
    let from = ctx.pid.clone();
    let target = dead_target(&ctx);
    let mut link = Box::pin(ctx.link(target.clone()));
    let mut task_context = Context::from_waker(Waker::noop());
    assert!(matches!(
        link.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    let ack = match host_ops.recv().expect("queued link prepare") {
        HostOp::Link {
            deferred: true,
            ack: Some(ack),
            ..
        } => ack,
        other => panic!("expected link prepare, got {other:?}"),
    };
    ack.complete(Ok(ProcessEffectOutcome::LinkPrepared { commit: true }));

    assert!(matches!(
        link.as_mut().poll(&mut task_context),
        Poll::Ready(Ok(()))
    ));
    match host_ops.recv().expect("queued link commit") {
        HostOp::CommitLink {
            from: committed_from,
            to: committed_to,
        } => {
            assert_eq!(committed_from, from);
            assert_eq!(committed_to, target);
        }
        other => panic!("expected link commit, got {other:?}"),
    }
}

#[test]
fn completed_preexisting_link_returns_without_a_commit() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("link-existing@localhost");
    let target = dead_target(&ctx);
    let mut link = Box::pin(ctx.link(target));
    let mut task_context = Context::from_waker(Waker::noop());
    assert!(matches!(
        link.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    let ack = match host_ops.recv().expect("queued link prepare") {
        HostOp::Link { ack: Some(ack), .. } => ack,
        other => panic!("expected link prepare, got {other:?}"),
    };
    ack.complete(Ok(ProcessEffectOutcome::LinkPrepared { commit: false }));

    assert!(matches!(
        link.as_mut().poll(&mut task_context),
        Poll::Ready(Ok(()))
    ));
    assert!(
        host_ops.try_recv().is_err(),
        "an existing link needs no publication or rollback"
    );
}

#[test]
fn monitor_prepare_reports_vm_stop_without_commit() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("monitor-stop@localhost");
    let dead_target = dead_target(&ctx);

    let mut monitor = Box::pin(ctx.monitor(dead_target));
    let mut task_context = Context::from_waker(Waker::noop());
    assert!(matches!(
        monitor.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    let ack = match host_ops.recv().expect("queued monitor prepare") {
        HostOp::Monitor { ack: Some(ack), .. } => ack,
        other => panic!("expected monitor prepare, got {other:?}"),
    };
    drop(host_ops);
    ack.complete(Ok(ProcessEffectOutcome::Done));

    assert!(matches!(
        monitor.as_mut().poll(&mut task_context),
        Poll::Ready(Err(ProcessEffectError::VmStopped))
    ));
}

#[test]
fn dropped_unlink_future_keeps_the_queued_removal() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("unlink-drop@localhost");
    let from = ctx.pid.clone();
    let target = dead_target(&ctx);
    let mut unlink = Box::pin(ctx.unlink(target.clone()));
    let mut task_context = Context::from_waker(Waker::noop());

    assert!(matches!(
        unlink.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    drop(unlink);

    match host_ops.recv().expect("queued unlink") {
        HostOp::Unlink {
            from: queued_from,
            to: queued_to,
            ack: Some(ack),
        } => {
            assert_eq!(queued_from, from);
            assert_eq!(queued_to, target);
            ack.complete(Ok(ProcessEffectOutcome::Done));
        }
        other => panic!("expected unlink, got {other:?}"),
    }
}

#[test]
fn dropped_demonitor_future_keeps_the_queued_removal() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("demonitor-drop@localhost");
    let from = ctx.pid.clone();
    let monitor = ProcessMonitor::new(fresh_process_ref(ctx.host_op_tx.identity_domain()));
    let mut demonitor = Box::pin(ctx.demonitor(&monitor));
    let mut task_context = Context::from_waker(Waker::noop());

    assert!(matches!(
        demonitor.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    drop(demonitor);

    match host_ops.recv().expect("queued demonitor") {
        HostOp::Demonitor {
            from: queued_from,
            ref_,
            ack: Some(ack),
        } => {
            assert_eq!(queued_from, from);
            assert_eq!(&ref_, monitor.as_ref());
            ack.complete(Ok(ProcessEffectOutcome::Demonitored(true)));
        }
        other => panic!("expected demonitor, got {other:?}"),
    }
}

#[test]
fn dropped_exit_future_keeps_the_queued_signal() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("exit-drop@localhost");
    let from = ctx.pid.clone();
    let target = dead_target(&ctx);
    let mut exit = Box::pin(ctx.exit(target.clone(), 42_i64));
    let mut task_context = Context::from_waker(Waker::noop());

    assert!(matches!(
        exit.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    drop(exit);

    match host_ops.recv().expect("queued exit signal") {
        HostOp::Resident {
            subject: queued_from,
            op,
            ..
        } => match *op {
            dreamvm_node_substrate::ResidentHostOp::ExitSource {
                to: queued_to,
                source: _source,
                ack: Some(ack),
            } => {
                assert_eq!(queued_from, from);
                assert_eq!(queued_to, target);
                ack.complete(Ok(ProcessEffectOutcome::Done));
            }
            other => panic!("expected exit signal, got {other:?}"),
        },
        other => panic!("expected exit signal, got {other:?}"),
    }
}

#[test]
fn dropped_cancel_timer_future_keeps_the_queued_cancellation() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("cancel-timer-drop@localhost");
    let timer = fresh_process_ref(ctx.host_op_tx.identity_domain());
    let mut cancel = Box::pin(ctx.cancel_timer(&timer));
    let mut task_context = Context::from_waker(Waker::noop());

    assert!(matches!(
        cancel.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    drop(cancel);

    match host_ops.recv().expect("queued timer cancellation") {
        HostOp::Resident { op, .. } => match *op {
            dreamvm_node_substrate::ResidentHostOp::CancelNativeTimer {
                ref_,
                ack: Some(ack),
            } => {
                assert_eq!(ref_, timer);
                ack.complete(Ok(ProcessEffectOutcome::TimerAccess(Some(10))));
            }
            other => panic!("expected timer cancellation, got {other:?}"),
        },
        other => panic!("expected timer cancellation, got {other:?}"),
    }
}

#[test]
fn dropped_read_timer_future_keeps_the_queued_query() {
    let TestContext {
        _table,
        mut ctx,
        host_ops,
        ..
    } = test_context("read-timer-drop@localhost");
    let timer = fresh_process_ref(ctx.host_op_tx.identity_domain());
    let mut read = Box::pin(ctx.read_timer(&timer));
    let mut task_context = Context::from_waker(Waker::noop());

    assert!(matches!(
        read.as_mut().poll(&mut task_context),
        Poll::Pending
    ));
    drop(read);

    match host_ops.recv().expect("queued timer read") {
        HostOp::Resident { op, .. } => match *op {
            dreamvm_node_substrate::ResidentHostOp::ReadNativeTimer { ref_, ack } => {
                assert_eq!(ref_, timer);
                ack.complete(Ok(ProcessEffectOutcome::TimerAccess(Some(10))));
            }
            other => panic!("expected timer read, got {other:?}"),
        },
        other => panic!("expected timer read, got {other:?}"),
    }
}

#[test]
fn failed_node_subscription_enqueue_or_ack_restores_decode_mask() {
    for queued in [false, true] {
        let TestContext {
            _table,
            mut ctx,
            host_ops,
            ..
        } = test_context("nodes-stop@localhost");
        let mut host_ops = Some(host_ops);
        if !queued {
            drop(host_ops.take());
        }
        let mut subscribe = Box::pin(ctx.monitor_nodes());
        let mut task_context = Context::from_waker(Waker::noop());
        if queued {
            assert!(subscribe.as_mut().poll(&mut task_context).is_pending());
            let HostOp::MonitorNodes { ack, .. } = host_ops.as_ref().unwrap().try_recv().unwrap()
            else {
                panic!("the original subscription was accepted before its ack closed");
            };
            drop(ack);
        }
        assert!(matches!(
            subscribe.as_mut().poll(&mut task_context),
            Poll::Ready(Err(ProcessEffectError::VmStopped))
        ));
        drop(subscribe);
        assert_eq!(ctx.kernel_mask, KernelMask::EMPTY);
    }
}

fn subscription_waits_for_abandoned_request(nodes: bool) {
    let mut test = test_context("subscription-owner-idle@localhost");
    let mailbox = Arc::clone(&test.ctx.mailbox);
    let effects = test.ctx.host_op_tx.clone();
    let pid = test.ctx.pid.clone();
    let reference = fresh_process_ref(effects.identity_domain());
    let (destination, _) = test
        ._table
        .pid_directory_handle()
        .publish_observation_fixture()
        .expect("the destination has its own live identity");
    let envelope = dreamvm_messaging::ProcessRequestEnvelope::new(&pid, &reference, &7_u32);
    let source =
        dreamvm_nif::EncodeRecipe::try_from_borrowed_in(&envelope, effects.identity_domain())
            .unwrap_or_else(|_| panic!("the original borrowed request source encodes"))
            .into_transfer();
    let mut call = Box::pin(mailbox.process_request(
        &effects,
        &pid,
        reference,
        dreamvm_node_substrate::SendDest::LocalPid(destination),
        source,
        None,
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(call.as_mut().poll(&mut context).is_pending());
    let HostOp::RequestInProcess { request, .. } = test.host_ops.try_recv().unwrap() else {
        panic!("the original request remains queued with its exact source");
    };
    drop(call);
    let control = Arc::clone(&request.request().control);
    assert!(request.request().control.is_cancelled());
    assert!(!request.request().control.is_idle());
    if nodes {
        let mut subscribe = Box::pin(test.ctx.monitor_nodes());
        assert!(subscribe.as_mut().poll(&mut context).is_pending());
    } else {
        let mut subscribe = Box::pin(test.ctx.trap_signal(Sig::Term));
        assert!(subscribe.as_mut().poll(&mut context).is_pending());
    }
    assert_eq!(test.ctx.kernel_mask, KernelMask::EMPTY);
    assert!(
        test.host_ops.try_recv().is_err(),
        "no subscription is queued before idle"
    );
    assert!(mailbox.state.lock().unwrap().request.is_some());
    drop(request);
    assert!(
        control.is_idle(),
        "dropping the retained source acknowledges idle"
    );
}

#[test]
fn node_subscription_waits_for_abandoned_request_before_changing_decode_mask() {
    subscription_waits_for_abandoned_request(true);
}

#[cfg(feature = "beam")]
#[test]
fn signal_subscription_waits_for_abandoned_request_before_changing_decode_mask() {
    subscription_waits_for_abandoned_request(false);
}

#[cfg(feature = "beam")]
#[test]
fn failed_signal_subscription_enqueue_or_ack_restores_decode_mask() {
    for queued in [false, true] {
        let TestContext {
            _table,
            mut ctx,
            host_ops,
            ..
        } = test_context("signal-stop@localhost");
        let mut host_ops = Some(host_ops);
        if !queued {
            drop(host_ops.take());
        }
        let mut subscribe = Box::pin(ctx.trap_signal(Sig::Term));
        let mut task_context = Context::from_waker(Waker::noop());
        if queued {
            assert!(subscribe.as_mut().poll(&mut task_context).is_pending());
            let HostOp::TrapSignal { ack, .. } = host_ops.as_ref().unwrap().try_recv().unwrap()
            else {
                panic!("the original subscription was accepted before its ack closed");
            };
            drop(ack);
        }
        assert!(matches!(
            subscribe.as_mut().poll(&mut task_context),
            Poll::Ready(Err(ProcessEffectError::VmStopped))
        ));
        drop(subscribe);
        assert_eq!(ctx.kernel_mask, KernelMask::EMPTY);
    }
}
