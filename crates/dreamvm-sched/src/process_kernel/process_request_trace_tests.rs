use super::*;
use crate::host_attachment::{PendingSelectedRustHostSend, PendingSelectedRustHostSendState};
use crate::task::{PendingResidentOrdinarySendTrace as Trace, PendingResidentSend};

/// Exercise the real host send owner with a process trace followed by an
/// accepted routed Port frame. The peer receipt deliberately holds the suffix;
/// this control qualifies custody and once-only publication, not Port output.
#[test]
fn accepted_request_trace_prefix_finishes_before_cancel_or_timeout_cleanup() {
    struct Host;
    impl dreamvm_rust_process::RustProcess for Host {
        fn handle_message_owned(&mut self, _: OwnedTerm) {}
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
        scheduler.kernel.apply_host_op(HostOp::RequestInProcess {
            pid: caller.clone(),
            request: ProcessRequest {
                generation: 1,
                reference: reference.clone(),
                destination: SendDest::LocalPid(server.clone()),
                source,
                deadline: None,
                control: Arc::clone(&control),
                ack,
            },
        });
        let (directory, key) = scheduler
            .kernel
            .host_attachments
            .active_identity(&caller)
            .unwrap();

        // Keep the actual request payload and its original send holder. Only
        // install the trace cohort whose accepted suffix the test controls.
        let (purpose, mut prepared) = loop {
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
                break (purpose, pending);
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
        };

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
        assert!(matches!(
            event.advance(4096),
            crate::task::SelectedPortTraceAdvance::Ready { .. }
        ));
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
        assert!(matches!(
            scheduler.kernel.drive_rust_host_selected_send(
                Some(&mut scheduler.io.port_table),
                &caller,
                directory,
                key,
            ),
            RustHostSelectedSendDrive::Retry
        ));
        let HostOp::SelectedPortTraceFrame(frame) = receive.try_recv().unwrap() else {
            panic!("the exact suffix frame has entered its original peer route");
        };
        scheduler.kernel.drain_native_process_signals(&tracer);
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
        for _ in 0..16 {
            scheduler.kernel.service_process_request(&caller);
            if control.is_idle() {
                break;
            }
        }
        assert!(control.is_idle());
        let result = response.try_recv().unwrap();
        if timeout {
            assert!(matches!(result, Err(ProcessCallError::Timeout)));
        } else {
            assert!(matches!(result, Err(ProcessCallError::Closed)));
        }
        scheduler.kernel.drain_native_process_signals(&server);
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
