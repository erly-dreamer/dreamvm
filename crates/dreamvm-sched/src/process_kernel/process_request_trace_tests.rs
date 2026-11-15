use super::*;
use crate::host_attachment::{PendingSelectedRustHostSend, PendingSelectedRustHostSendState};
use crate::task::{PendingResidentOrdinarySendTrace as Trace, PendingResidentSend};

fn drain_trace_recipient(kernel: &mut ProcessKernel, pid: &DreamPid) {
    for _ in 0..16 {
        match kernel.drain_selected_resident_staging(pid, None) {
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
            | ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false,
            }
            | ResidentStagedDrainOutcome::Parked => {}
            _ => panic!("the original trace or request arrival retains its valid owner"),
        }
        // MONITOR and deferred-message fronts stop intake at the original
        // signal boundary. Fold that prefix before retrying its arrival suffix.
        kernel.drain_native_process_signals(pid);
        if !kernel.resident_has_staged_ingress(pid)
            && kernel.with_resident(pid, |process| {
                !process.has_pending_signals()
                    && process.resident_signal_fold_request().is_none()
                    && !process.has_deferred_message_builders()
            }) == Some(true)
        {
            return;
        }
    }
    panic!("the scalar trace and request finish their bounded arrival phases");
}

#[test]
fn request_wake_rounds_the_absolute_selected_clock_deadline() {
    assert_eq!(
        request_wake_deadline_ms(900_000, std::time::Duration::from_micros(200)),
        2,
        "rounding each millisecond operand separately can wake before 1.1ms"
    );
    assert_eq!(
        request_wake_deadline_ms(1_000_000, std::time::Duration::from_nanos(1)),
        2,
        "a submillisecond request remains pending until its next wheel tick"
    );
}

#[test]
fn early_fiber_request_wake_rearms_the_retained_deadline() {
    #[derive(dreamvm_nif::Encode)]
    #[term(tuple)]
    struct Request;
    impl dreamvm_messaging::Request for Request {
        type Reply = u32;
    }

    let mut scheduler =
        crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new()).unwrap();
    let server = scheduler.kernel.spawn_resident(SpawnOpts::default());
    let future = dreamvm_fiber::FiberFuture::from_body(
        dreamvm_fiber::FiberBuild {
            label: "request-early-wake".to_owned(),
            stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            let _ = fiber.call(server, Request, std::time::Duration::from_secs(1));
            dreamvm_fiber::selected_normal_completion()
        },
    )
    .unwrap();
    let caller = crate::fiber::spawn_fiber(&mut scheduler, future);
    let mut waiting = false;
    for _ in 0..128 {
        scheduler.run_one();
        waiting = scheduler
            .kernel
            .with_beam_task(&caller, |task| {
                task.pending_process_requests.as_ref().is_some_and(|group| {
                    group[0].members[0]
                        .as_ref()
                        .is_some_and(|member| member.phase == RequestPhase::Waiting)
                })
            })
            .unwrap_or(false);
        if waiting {
            break;
        }
    }
    assert!(waiting, "the real Fiber request has published its payload");
    let deadline = scheduler
        .kernel
        .with_beam_task(&caller, |task| {
            task.pending_process_requests.as_ref().unwrap()[0]
                .deadline
                .unwrap()
        })
        .unwrap();
    assert!(std::time::Instant::now() < deadline);
    let original = scheduler
        .kernel
        .with_resident(&caller, |process| process.fiber_wake_timer().cloned())
        .flatten()
        .unwrap();
    // Timer delivery consumes this exact wake seat before prompting the Fiber.
    // Model that early delivery without advancing the authoritative Instant.
    scheduler.kernel.clear_fiber_wake(&caller);
    assert!(matches!(
        scheduler.kernel.drive_fiber_requests(&caller),
        FiberRequestDrive::Waiting { .. }
    ));
    let rearmed = scheduler
        .kernel
        .with_resident(&caller, |process| process.fiber_wake_timer().cloned())
        .flatten()
        .expect("a pending request cannot lose its deadline prompt");
    assert_ne!(rearmed, original);
    assert_eq!(
        scheduler.kernel.with_beam_task(&caller, |task| {
            task.pending_process_requests.as_ref().unwrap()[0]
                .deadline
                .unwrap()
        }),
        Some(deadline),
        "an early prompt never renews the request deadline"
    );
}

/// Exercise the real host send owner with a process trace followed by an
/// accepted routed Port frame. The peer receipt deliberately holds the suffix;
/// this control qualifies custody and once-only publication, not Port output.
#[test]
fn accepted_request_trace_prefix_finishes_before_cancel_or_timeout_cleanup() {
    struct Host;
    impl dreamvm_rust_process::RustProcess for Host {
        fn handle_message_owned(&mut self, _: OwnedTerm) {}
    }
    struct Socket;
    impl dreamvm_term::ErasedResource for Socket {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    for timeout in [false, true] {
        let mut scheduler =
            crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                .unwrap();
        let caller = scheduler
            .kernel
            .admit_root_rust_host(
                Host,
                RootRustHostConfig::new(SpawnOpts::default(), "request-trace-prefix"),
            )
            .unwrap();
        let server = scheduler.kernel.spawn_resident(SpawnOpts::default());
        let tracer = scheduler.kernel.spawn_resident(SpawnOpts::default());
        let reference = scheduler.kernel.state.mint_ref();
        let control = ProcessRequestControl::new(1);
        let (ack, mut response) = ProcessRequestAck::channel();
        let envelope = dreamvm_messaging::ProcessRequestEnvelope::new(&caller, &reference, &7_i64);
        let source = dreamvm_nif::EncodeRecipe::try_from_borrowed_in(
            &envelope,
            scheduler.kernel.state.identity_domain(),
        )
        .unwrap_or_else(|_| panic!("the original request envelope encodes"))
        .into_transfer();
        let mut request_storage = ProcessRequestStorage::try_new()
            .expect("one request storage is admitted before FIFO publication");
        request_storage.install(ProcessRequest {
            generation: 1,
            reference: reference.clone(),
            destination: SendDest::LocalPid(server.clone()),
            source,
            deadline: None,
            control: Arc::clone(&control),
            ack,
        });
        scheduler
            .kernel
            .host_op_tx
            .send(HostOp::RequestInProcess {
                pid: caller.clone(),
                request: request_storage,
            })
            .unwrap_or_else(|_| panic!("the original request enters the trusted FIFO"));
        scheduler.drive_context().drain_host_ops_for_test();
        assert!(scheduler.kernel.host_attachments.request_pending(&caller));
        assert!(
            scheduler
                .kernel
                .with_resident(&caller, |process| {
                    process.rare_opt().is_some_and(|rare| {
                        rare.monitors_out.contains_key(&reference)
                            && rare.alias_monitors_out.get(&reference)
                                == Some(&AliasMonitorMode::Demonitor)
                    })
                })
                .unwrap()
        );
        let (directory, key) = scheduler
            .kernel
            .host_attachments
            .active_identity(&caller)
            .unwrap();

        // Keep the actual request payload and its original send holder. Only
        // install the trace cohort whose accepted suffix the test controls.
        let mut prepared = None;
        for _ in 0..16 {
            let (pid, generation, attachment, pending) = scheduler
                .kernel
                .host_attachments
                .take_selected_send()
                .expect("the admitted request retains its send cutoff");
            let purpose = pending.purpose();
            let state = pending.into_state();
            if let PendingSelectedRustHostSendState::Prepared(pending) = state {
                let pending = ActiveBeamKernelResidentScope::prepare_rust_host_send_trace_sources(
                    &caller,
                    Some(&scheduler.vm_registries()),
                    pending,
                )
                .unwrap_or_else(|_| panic!("the canonical request payload normalizes"));
                prepared = Some((purpose, pending));
                break;
            }
            assert!(
                scheduler
                    .kernel
                    .host_attachments
                    .restore_selected_send(
                        &pid,
                        generation,
                        attachment,
                        PendingSelectedRustHostSend::from_state_for(purpose, state),
                    )
                    .is_ok()
            );
            assert!(matches!(
                scheduler.kernel.drive_rust_host_selected_send(
                    Some(&mut scheduler.io.port_table),
                    &caller,
                    directory,
                    key,
                ),
                RustHostSelectedSendDrive::PhaseAdvanced | RustHostSelectedSendDrive::Retry
            ));
        }
        let (purpose, mut prepared) = prepared.expect("the original source reaches prepared send");

        let port = scheduler
            .io
            .port_table
            .register_ram_file(true, tracer.clone())
            .unwrap();
        let trace_recipe = || {
            dreamvm_process::ResidentSendTraceRecipe::new(
                OwnedTerm::portable_atom(erly_symbols::Atom::known("request_trace")),
                caller.clone(),
                dreamvm_process::ResidentSendTraceTarget::Pid(server.clone()),
                dreamvm_process::ResidentSendTraceOperation::Send,
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            )
        };
        let mut event = crate::task::PendingSelectedPortTrace::new(
            port.clone(),
            trace_recipe().into_selected_port_parts(),
        );
        let mut encoded = false;
        for _ in 0..16 {
            match event.advance(4096) {
                crate::task::SelectedPortTraceAdvance::Ready { .. } => {
                    encoded = true;
                    break;
                }
                crate::task::SelectedPortTraceAdvance::Pending {
                    disposition: crate::task::SelectedPortTracePending::Work,
                    ..
                } => {}
                _ => panic!("the scalar Port trace retains its bounded encoder source"),
            }
        }
        assert!(encoded, "all detached roles and the frame have encoded");
        let domain = scheduler.vm_identity_domain().clone();
        let (send, receive) = std::sync::mpsc::channel();
        let sender =
            dreamvm_node_substrate::HostOpSender::without_wake_in_domain(send, domain.clone());
        let (completion, receiver) = std::sync::mpsc::channel();
        let PendingResidentSend::Prepared { ordinary, .. } = &mut prepared else {
            panic!("the original request has its prepared payload");
        };
        assert!(ordinary.is_empty());
        *ordinary = vec![
            Trace::Recipe {
                tracer: dreamvm_trace::registry::SelectedTraceDestination::Process(tracer.clone()),
                recipe: trace_recipe(),
                flags: 0,
            },
            Trace::RoutedPort(crate::task::PendingRoutedPortTrace {
                sender,
                frame: Some(
                    dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame {
                        port,
                        domain,
                        payload: event.ready.take(),
                        encoded: [event.first.take(), event.second.take(), event.third.take()],
                        parts: Some(event.parts),
                        completion: Some(completion),
                    },
                ),
                completion: receiver,
                disposition: None,
            }),
        ]
        .into();
        assert!(
            scheduler
                .kernel
                .host_attachments
                .restore_selected_send(
                    &caller,
                    directory,
                    key,
                    PendingSelectedRustHostSend::from_state_for(
                        purpose,
                        PendingSelectedRustHostSendState::Prepared(prepared),
                    ),
                )
                .is_ok()
        );
        let mut accepted = None;
        for _ in 0..16 {
            assert!(matches!(
                scheduler.kernel.drive_rust_host_selected_send(
                    Some(&mut scheduler.io.port_table),
                    &caller,
                    directory,
                    key,
                ),
                RustHostSelectedSendDrive::Retry | RustHostSelectedSendDrive::PhaseAdvanced
            ));
            if let Ok(HostOp::SelectedPortTraceFrame(frame)) = receive.try_recv() {
                accepted = Some(frame);
                break;
            }
        }
        let frame = accepted.expect("the exact suffix frame enters its original peer route");
        drain_trace_recipient(&mut scheduler.kernel, &tracer);
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&tracer, |process| process.inbox.message_len()),
            Some(1)
        );
        let mut request = scheduler
            .kernel
            .host_attachments
            .take_request(&caller)
            .unwrap();
        assert!(request[0].phase == RequestPhase::Publishing);
        if timeout {
            request[0].deadline = Some(std::time::Instant::now());
        } else {
            control.cancel();
        }
        assert!(
            scheduler
                .kernel
                .host_attachments
                .restore_request(&caller, request)
                .is_ok()
        );
        for _ in 0..3 {
            scheduler.kernel.service_process_request(&caller);
            assert!(!control.is_idle(), "accepted work still owns cleanup");
            assert!(matches!(
                scheduler.kernel.drive_rust_host_selected_send(
                    Some(&mut scheduler.io.port_table),
                    &caller,
                    directory,
                    key,
                ),
                RustHostSelectedSendDrive::Retry
            ));
        }
        assert!(
            receive.try_recv().is_err(),
            "the accepted frame is not replayed"
        );
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&server, |process| process.inbox.message_len()),
            Some(0)
        );

        // The real peer disposition releases the retained suffix. Cancellation
        // discards the eventual result but does not retract accepted work.
        frame.retire(true).unwrap();
        let mut installed = false;
        for _ in 0..16 {
            match scheduler.kernel.drive_rust_host_selected_send(
                Some(&mut scheduler.io.port_table),
                &caller,
                directory,
                key,
            ) {
                RustHostSelectedSendDrive::Installed => {
                    scheduler.kernel.finish_process_request_send(&caller);
                    installed = true;
                    break;
                }
                RustHostSelectedSendDrive::PhaseAdvanced | RustHostSelectedSendDrive::Retry => {}
                _ => panic!("the admitted suffix and payload retain their original route"),
            }
        }
        assert!(installed);
        // An already admitted deferred arrival belongs to the final receive
        // prefix. Hold its ordinary conversion to keep real cleanup pending
        // after the original send head has finished.
        assert!(matches!(
            scheduler.kernel.install_selected_http_delivery(
                &caller,
                dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                dreamvm_term::ResourceRef::from_erased(Arc::new(Socket), "request_cleanup_socket")
                    .into(),
                dreamvm_resources::socket_delivery::SocketKind::Tcp,
                false,
            ),
            SelectedSocketDataAdmission::Installed
        ));
        let (nodes_ack, mut nodes) = dreamvm_node_substrate::ProcessEffectAck::channel();
        let (signal_ack, mut signal) = dreamvm_node_substrate::ProcessEffectAck::channel();
        for op in [
            dreamvm_node_substrate::ResidentHostOp::MonitorNodes { ack: nodes_ack },
            dreamvm_node_substrate::ResidentHostOp::TrapSignal {
                signal: dreamvm_messaging::Sig::Winch,
                ack: signal_ack,
            },
        ] {
            scheduler
                .kernel
                .host_op_tx
                .send(HostOp::Resident {
                    subject: caller.clone(),
                    generation: directory,
                    op: Box::new(op),
                })
                .unwrap_or_else(|_| panic!("the subscription enters the existing FIFO"));
        }
        scheduler.drive_context().drain_host_ops_for_test();
        assert!(!control.is_idle());
        let request = scheduler
            .kernel
            .host_attachments
            .take_request(&caller)
            .unwrap();
        assert!(request[0].phase == RequestPhase::Cleanup);
        assert!(
            scheduler
                .kernel
                .host_attachments
                .restore_request(&caller, request)
                .is_ok()
        );
        assert!(scheduler.kernel.state.resolve_alias(&reference).is_none());
        assert!(matches!(
            nodes.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            signal.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&caller, |process| process.flags.kernel_mask),
            Some(dreamvm_process::KernelMask::EMPTY),
            "subscription state stays unchanged while the final receive is pending"
        );
        drain_trace_recipient(&mut scheduler.kernel, &caller);
        for _ in 0..16 {
            scheduler.drive_context().drain_host_ops_for_test();
            if control.is_idle() {
                break;
            }
        }
        assert!(control.is_idle());
        assert!(matches!(
            nodes.try_recv(),
            Ok(Ok(
                dreamvm_node_substrate::ProcessEffectOutcome::NodeSnapshot(_)
            ))
        ));
        assert!(matches!(
            signal.try_recv(),
            Ok(Ok(dreamvm_node_substrate::ProcessEffectOutcome::Done))
        ));
        assert!(matches!(
            nodes.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        assert!(matches!(
            signal.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&caller, |process| process.flags.kernel_mask),
            Some(
                dreamvm_process::KernelMask::EMPTY
                    .with(dreamvm_process::KernelMask::NODES)
                    .with(dreamvm_process::KernelMask::SIGNALS)
            )
        );
        let result = response.try_recv().unwrap();
        if timeout {
            assert!(matches!(result, Err(ProcessCallError::Timeout)));
        } else {
            assert!(matches!(result, Err(ProcessCallError::Closed)));
        }
        drain_trace_recipient(&mut scheduler.kernel, &server);
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&server, |process| process.inbox.message_len()),
            Some(1),
            "the original request payload publishes once after the accepted prefix"
        );
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&tracer, |process| process.inbox.message_len()),
            Some(1),
            "the process trace prefix publishes once"
        );
        assert!(receive.try_recv().is_err());
        assert!(scheduler.kernel.state.resolve_alias(&reference).is_none());
        assert!(
            scheduler
                .kernel
                .host_attachments
                .request_slot_available(&caller, directory)
        );
    }
}

#[test]
fn canceled_taskful_request_retires_its_bounded_send_source() {
    #[derive(dreamvm_nif::Encode)]
    #[term(tuple)]
    struct LargeRequest {
        payload: Vec<u32>,
    }
    impl dreamvm_messaging::Request for LargeRequest {
        type Reply = u32;
    }

    for paid_phase in [false, true] {
        let mut scheduler =
            crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                .unwrap();
        let server = scheduler.kernel.spawn_resident(SpawnOpts::default());
        let target = server.clone();
        let future = dreamvm_fiber::FiberFuture::from_body(
            dreamvm_fiber::FiberBuild {
                label: "request-source-cancel".to_owned(),
                stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                let result = fiber.call(
                    target.clone(),
                    LargeRequest {
                        payload: vec![7; 8192],
                    },
                    std::time::Duration::from_secs(30),
                );
                assert!(result.is_err(), "the canceled request returns an error");
                fiber
                    .send(target, 42_u32)
                    .expect("the original caller remains usable");
                dreamvm_fiber::selected_normal_completion()
            },
        )
        .unwrap();
        let caller = crate::fiber::spawn_fiber(&mut scheduler, future);
        let mut selected = None;
        for _ in 0..20_000 {
            let _ = scheduler.run_one();
            selected = scheduler
                .kernel
                .with_beam_task(&caller, |task| {
                    use crate::task::{
                        PendingResidentMaterialization as Materialization,
                        PendingResidentSend as Send,
                    };
                    match task.pending_resident_materialization.as_ref() {
                        Some(Materialization::Send(Send::NativeDetaching { preflight }))
                            if !paid_phase =>
                        {
                            preflight.completion.native_source_detach()
                        }
                        Some(Materialization::Send(Send::NativePaidProgress {
                            preflight, ..
                        })) if paid_phase => preflight.completion.native_source_detach(),
                        _ => None,
                    }
                })
                .flatten();
            if selected.is_some() {
                break;
            }
        }
        let request = selected.expect("the real request reaches its bounded source phase");
        scheduler
            .kernel
            .with_beam_task_mut(&caller, |task| {
                task.pending_process_requests
                    .as_mut()
                    .expect("request group remains owned")[0]
                    .controls[0]
                    .cancel();
            })
            .expect("the original task remains live");
        assert!(
            scheduler
                .kernel
                .cancel_unpublished_fiber_request_send(&caller)
        );
        assert_eq!(
            scheduler.kernel.with_resident(&caller, |process| process
                .resident_send_source_detach_installed(request)),
            Some(false)
        );
        let mut completed = false;
        for _ in 0..20_000 {
            match scheduler.run_one() {
                crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, _)
                    if pid == caller =>
                {
                    completed = true;
                    break;
                }
                crate::RunResult::Exception(pid, error) if pid == caller => {
                    panic!("the original caller raised: {error:?}")
                }
                _ => {}
            }
        }
        if !completed {
            let state = scheduler.kernel.with_resident(&caller, |process| {
                format!(
                    "status={:?} park={:?}",
                    process.status,
                    process.fiber_park()
                )
            });
            let task_state = scheduler.kernel.with_beam_task(&caller, |task| {
                let phase = match task.pending_resident_materialization.as_ref() {
                    Some(crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::NativeUnprepared { .. },
                    )) => "native-unprepared",
                    Some(crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::NativePreparing { .. },
                    )) => "native-preparing",
                    Some(crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::NativeDetaching { .. },
                    )) => "native-detaching",
                    Some(crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::NativePaidProgress { .. },
                    )) => "native-paid",
                    Some(crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::SourcesPrepared { .. },
                    )) => "sources-prepared",
                    Some(crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::Prepared { .. },
                    )) => "prepared",
                    Some(_) => "other",
                    None => "none",
                };
                format!(
                    "phase={phase} group={}",
                    task.pending_process_requests.is_some()
                )
            });
            let depth = scheduler.kernel.resident_run_queue_observer().len();
            panic!(
                "the canceled caller resumes and sends again: {state:?} {task_state:?} queue={depth}"
            );
        }
        let message = scheduler
            .kernel
            .test_take_mailbox_message(&server)
            .expect("mailbox take succeeds")
            .expect("the later send is delivered");
        assert_eq!(
            dreamvm_etf::owned_to_etf(message).unwrap(),
            erly_etf::Term::SmallInteger(42)
        );
        assert!(
            scheduler
                .kernel
                .test_take_mailbox_message(&server)
                .expect("mailbox take succeeds")
                .is_none(),
            "the canceled request is never delivered"
        );
    }
}

#[cfg(feature = "test-observability")]
#[test]
fn taskful_native_send_retries_refused_paid_source() {
    let mut scheduler =
        crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new()).unwrap();
    let server = scheduler.kernel.spawn_resident(SpawnOpts::default());
    let target = server.clone();
    let future = dreamvm_fiber::FiberFuture::from_body(
        dreamvm_fiber::FiberBuild {
            label: "paid-source-refusal".to_owned(),
            stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            fiber
                .send(target, vec![7_u32; 33])
                .expect("the send survives refusal");
            dreamvm_fiber::selected_normal_completion()
        },
    )
    .unwrap();
    let caller = crate::fiber::spawn_fiber(&mut scheduler, future);
    let mut observed = false;
    for _ in 0..20_000 {
        let _ = scheduler.run_one();
        observed = scheduler
            .kernel
            .with_beam_task(&caller, |task| {
                matches!(
                    task.pending_resident_materialization.as_ref(),
                    Some(crate::task::PendingResidentMaterialization::Send(
                        PendingResidentSend::NativePaidProgress { .. }
                    ))
                )
            })
            .unwrap_or(false);
        if observed {
            break;
        }
    }
    assert!(
        observed,
        "the actual send enters the bounded paid-source phase"
    );
    let _ = crate::effect_counters::take();
    dreamvm_term::storage_access_observation::refuse_next_detach_child_work_allocation();
    let mut completed = false;
    for _ in 0..20_000 {
        match scheduler.run_one() {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, _)
                if pid == caller =>
            {
                completed = true;
                break;
            }
            crate::RunResult::Exception(pid, error) if pid == caller => {
                panic!("the original Fiber raised: {error:?}")
            }
            _ => {}
        }
    }
    assert!(
        completed,
        "the original Fiber resumes after the paid-source refusal"
    );
    assert!(
        dreamvm_term::storage_access_observation::take_detach_child_work_refusal(),
        "the armed allocation refusal is reached in the paid-source phase"
    );
    let receipt = crate::effect_counters::take();
    assert_eq!(receipt.native_copy_receipts, 1);
    assert_eq!(receipt.native_copy_reductions, 1);
    let message = scheduler
        .kernel
        .test_take_mailbox_message(&server)
        .expect("mailbox take succeeds")
        .expect("the original message arrives");
    assert_eq!(
        dreamvm_etf::owned_to_etf(message).unwrap(),
        erly_etf::Term::List {
            elements: vec![erly_etf::Term::SmallInteger(7); 33],
            tail: Box::new(erly_etf::Term::Nil),
        }
    );
    assert!(
        scheduler
            .kernel
            .test_take_mailbox_message(&server)
            .expect("mailbox take succeeds")
            .is_none(),
        "the original send is not replayed"
    );
}
