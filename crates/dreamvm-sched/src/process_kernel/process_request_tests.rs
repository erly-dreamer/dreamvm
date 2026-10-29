use super::*;
use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, selected_normal_completion};

fn fixture() -> (ProcessKernel, DreamPid, DreamPid) {
    let mut kernel = ProcessKernel::new();
    kernel.claim_resident_home().unwrap();
    let future = FiberFuture::from_body(
        FiberBuild {
            label: "request-owner-control".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        |_fiber| selected_normal_completion(),
    )
    .unwrap();
    let caller = kernel.spawn_fiber(future, SpawnOpts::default());
    let server = kernel.spawn_resident(SpawnOpts::default());
    (kernel, caller, server)
}

fn start(kernel: &mut ProcessKernel, caller: &DreamPid, servers: Vec<DreamPid>, multiple: bool) {
    let request = dreamvm_nif::EncodeRecipe::try_from_owned(7_i64)
        .unwrap_or_else(|_| panic!("the original scalar request encodes"));
    kernel
        .start_fiber_requests(
            caller,
            servers
                .into_iter()
                .map(dreamvm_messaging::Dest::Pid)
                .collect(),
            request,
            None,
            multiple,
        )
        .unwrap();
}

fn finish_send(kernel: &mut ProcessKernel) {
    for _ in 0..128 {
        if kernel.pending_selected_off_vm_send.is_none() {
            return;
        }
        kernel.drive_selected_off_vm_send();
    }
    panic!("the admitted scalar send must finish its existing source phases");
}

fn drain(kernel: &mut ProcessKernel, pid: &DreamPid) {
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(pid, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false,
        }
    ));
    kernel.drain_native_process_signals(pid);
}

fn finish(kernel: &mut ProcessKernel, caller: &DreamPid) -> dreamvm_fiber::channel::Resume {
    for _ in 0..256 {
        kernel.drain_host_ops();
        drain(kernel, caller);
        if let FiberRequestDrive::Ready { resume, .. } = kernel.drive_fiber_requests(caller) {
            return resume;
        }
    }
    panic!("the retained request must reach its real cleanup completion");
}

fn references(kernel: &mut ProcessKernel, caller: &DreamPid) -> Vec<DreamRef> {
    let group = kernel.take_fiber_requests(caller).unwrap();
    let references = group[0].references.clone();
    kernel.restore_fiber_requests(caller, group);
    references
}

fn envelope(kernel: &ProcessKernel, reference: DreamRef, value: i64, malformed: bool) -> OwnedTerm {
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
        let reference = builder.reference(reference)?;
        let value = builder.small(value)?;
        let message = if malformed {
            let tag = builder.atom(erly_symbols::Atom::known("malformed"))?;
            builder.tuple(&[tag, reference, value])?
        } else {
            let alias = builder.atom(erly_symbols::Atom::known("alias"))?;
            let tag = builder.cons(alias, reference)?;
            builder.tuple(&[tag, value])?
        };
        builder.select_result(message)
    })
    .unwrap();
    let (message, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
        kernel.state.term_domain_lease(),
        Vec::new(),
        plan,
        |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
    )
    .unwrap_or_else(|_| panic!("the canonical reply plan builds"));
    assert!(!incident);
    message
}

fn send_reply(
    kernel: &mut ProcessKernel,
    server: &DreamPid,
    caller: &DreamPid,
    reference: DreamRef,
    value: i64,
    malformed: bool,
    through_alias: bool,
) {
    let message = envelope(kernel, reference.clone(), value, malformed);
    let recipe = dreamvm_nif::EncodeRecipe::try_from_owned(message)
        .unwrap_or_else(|_| panic!("the exact owned reply encodes"));
    kernel.apply_host_op(HostOp::OffVmSendSource {
        from: server.clone(),
        dest: if through_alias {
            SendDest::LocalAliasRef {
                alias_ref: reference,
            }
        } else {
            SendDest::LocalPid(caller.clone())
        },
        source: SelectedHostSendSource::from_recipe_transfer(Box::new([recipe.into_transfer()])),
    });
    finish_send(kernel);
    drain(kernel, caller);
}

#[test]
fn unpublished_fanout_failure_keeps_decided_encoding_error() {
    for timeout in [false, true] {
        let (mut kernel, caller, server) = fixture();
        start(&mut kernel, &caller, vec![server.clone(), server], true);
        let mut group = kernel.take_fiber_requests(&caller).unwrap();
        for _ in 0..8 {
            if group[0].submitted {
                break;
            }
            assert!(kernel.prepare_fiber_request_submissions(&caller, &mut group[0]));
        }
        assert_eq!(group[0].submissions.len(), 2);
        assert_eq!(group[0].responses.len(), 2);
        // Both real completion routes exist, but neither request has entered
        // the FIFO. Exercise the same failure tail as a later envelope refusal.
        if timeout {
            group[0].submitted = false;
            group[0].deadline = Some(std::time::Instant::now());
            assert!(kernel.prepare_fiber_request_submissions(&caller, &mut group[0]));
        } else {
            kernel.fail_fiber_request_preparation(
                &mut group[0],
                Some(dreamvm_nif::EncodeRejection::RoleArity),
            );
        }
        kernel.restore_fiber_requests(&caller, group);
        let FiberRequestDrive::Ready {
            resume: dreamvm_fiber::channel::Resume::ProcessRequests(outcomes),
            ..
        } = kernel.drive_fiber_requests(&caller)
        else {
            panic!(
                "the original prepublication outcomes complete without closed-channel substitution"
            );
        };
        assert_eq!(outcomes.len(), 2);
        for (_, result) in outcomes {
            if timeout {
                assert!(matches!(result, Err(ProcessCallError::Timeout)));
            } else {
                assert!(matches!(
                    result,
                    Err(ProcessCallError::EncodeRejected(
                        dreamvm_nif::EncodeRejection::RoleArity
                    ))
                ));
            }
        }
        assert!(kernel.take_one_trusted_host_op().is_none());
        assert!(
            kernel
                .with_resident(&caller, |process| process.rare_opt().is_none_or(
                    |rare| rare.monitors_out.is_empty() && rare.alias_monitors_out.is_empty()
                ))
                .unwrap()
        );
    }
}

#[test]
fn cancellation_withdraws_retained_send_before_source_build_and_caller_reuse() {
    let (mut kernel, caller, server) = fixture();
    start(&mut kernel, &caller, vec![server.clone()], false);
    assert!(matches!(
        kernel.drive_fiber_requests(&caller),
        FiberRequestDrive::Retry { .. }
    ));
    let op = kernel
        .take_one_trusted_host_op()
        .expect("the exact FIFO request");
    kernel.apply_host_op(op);
    assert!(kernel.pending_selected_off_vm_send.is_some());
    let group = kernel.take_fiber_requests(&caller).unwrap();
    assert!(matches!(
        group[0].members[0].as_ref().unwrap().phase,
        RequestPhase::Sending
    ));
    group[0].controls[0].cancel();
    kernel.restore_fiber_requests(&caller, group);
    let FiberRequestDrive::Ready {
        resume: dreamvm_fiber::channel::Resume::ProcessRequest(Err(ProcessCallError::Closed)),
        ..
    } = kernel.drive_fiber_requests(&caller)
    else {
        panic!("the owner withdraws the original unstarted send and acknowledges cleanup");
    };
    assert!(kernel.pending_selected_off_vm_send.is_none());
    assert!(!kernel.resident_has_staged_ingress(&server));
    assert!(
        kernel
            .with_resident(&server, |process| process.inbox.message_len() == 0
                && process
                    .rare_opt()
                    .is_none_or(|rare| rare.monitors_in.is_empty()))
            .unwrap()
    );
    start(&mut kernel, &caller, vec![caller.clone()], false);
    assert!(matches!(
        finish(&mut kernel, &caller),
        dreamvm_fiber::channel::Resume::ProcessRequest(Err(ProcessCallError::CallingSelf))
    ));
    assert!(kernel.resident_is_alive(&caller));
}

#[test]
fn malformed_alias_payload_keeps_monitor_until_real_server_down() {
    let (mut kernel, caller, server) = fixture();
    start(&mut kernel, &caller, vec![server.clone()], false);
    let reference = references(&mut kernel, &caller).remove(0);
    assert!(matches!(
        kernel.drive_fiber_requests(&caller),
        FiberRequestDrive::Retry { .. }
    ));
    kernel.drain_host_ops();
    finish_send(&mut kernel);
    send_reply(
        &mut kernel,
        &server,
        &caller,
        reference.clone(),
        31,
        true,
        true,
    );
    for _ in 0..16 {
        assert!(!matches!(
            kernel.drive_fiber_requests(&caller),
            FiberRequestDrive::Ready { .. }
        ));
    }
    assert!(
        kernel
            .with_resident(&caller, |process| process
                .rare_opt()
                .is_some_and(|rare| rare.monitors_out.contains_key(&reference)))
            .unwrap()
    );
    kernel.terminate_process(&server, ExitReason::Normal);
    for _ in 0..64 {
        if !kernel.contains_resident(&server) {
            break;
        }
        let due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("the server retains its original indexed terminal service");
        match kernel.drive_due_native_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => {
                kernel.finish_prepared_selected_resident_terminal(prepared);
            }
            Some(PendingSelectedOwnerExitDrive::Contained(prepared)) => {
                kernel.finish_contained_prepared_selected_resident_terminal(prepared);
            }
            Some(
                PendingSelectedOwnerExitDrive::Deferred | PendingSelectedOwnerExitDrive::Reparked,
            ) => {}
            None => panic!("the original server terminal remains driveable"),
        }
    }
    assert!(!kernel.contains_resident(&server));
    let dreamvm_fiber::channel::Resume::ProcessRequest(Err(ProcessCallError::ServerDown(reason))) =
        finish(&mut kernel, &caller)
    else {
        panic!("malformed correlated mail cannot suppress the exact server DOWN");
    };
    assert_eq!(
        reason.as_portable_atom().map(|atom| atom.as_str()),
        Some("normal")
    );
    assert!(kernel.state.resolve_alias(&reference).is_none());
    assert_eq!(
        kernel.with_resident(&caller, |process| process.inbox.message_len()),
        Some(1)
    );
}

#[test]
fn partial_fanout_keeps_admitted_duplicate_siblings_and_input_order() {
    let (mut kernel, caller, server) = fixture();
    let missing = kernel.spawn_resident(SpawnOpts::default());
    let mut destinations = vec![server.clone(); 7];
    destinations[1] = missing.clone();
    start(&mut kernel, &caller, destinations.clone(), true);
    let refs = references(&mut kernel, &caller);
    for (index, reference) in refs.iter().enumerate() {
        for other in &refs[..index] {
            assert_ne!(reference, other);
        }
    }
    assert!(matches!(
        kernel.drive_fiber_requests(&caller),
        FiberRequestDrive::Retry { .. }
    ));
    let first = kernel.take_one_trusted_host_op().unwrap();
    kernel.apply_host_op(first);
    finish_send(&mut kernel);
    // This sibling disappears after the first send committed, before its own
    // FIFO admission. Its error cannot restart or discard the accepted prefix.
    kernel.terminate_process(&missing, ExitReason::Normal);
    for _ in 0..64 {
        kernel.drain_host_ops();
        assert!(!matches!(
            kernel.drive_fiber_requests(&caller),
            FiberRequestDrive::Ready { .. }
        ));
        if kernel.pending_selected_off_vm_send.is_none() && !kernel.selected_host_op_cutoff_active()
        {
            break;
        }
    }
    drain(&mut kernel, &server);
    assert_eq!(
        kernel.with_resident(&server, |process| process.inbox.message_len()),
        Some(6),
        "each admitted duplicate destination receives exactly one original request"
    );
    for (index, reference) in refs.into_iter().enumerate() {
        if index != 1 {
            send_reply(
                &mut kernel,
                &server,
                &caller,
                reference,
                index as i64 + 79,
                false,
                true,
            );
        }
    }
    let dreamvm_fiber::channel::Resume::ProcessRequests(outcomes) = finish(&mut kernel, &caller)
    else {
        panic!("the original fanout completes together");
    };
    assert_eq!(outcomes.len(), destinations.len());
    for (index, ((destination, result), expected)) in
        outcomes.into_iter().zip(destinations).enumerate()
    {
        assert_eq!(destination, expected);
        if index == 1 {
            let Err(ProcessCallError::ServerDown(reason)) = result else {
                panic!("the failed destination retains its exact server DOWN");
            };
            assert_eq!(
                reason.as_portable_atom().map(|atom| atom.as_str()),
                Some("noproc")
            );
        } else {
            let value = match dreamvm_etf::owned_to_etf(result.unwrap()).unwrap() {
                erly_etf::Term::SmallInteger(value) => i64::from(value),
                erly_etf::Term::Integer(value) => i64::from(value),
                other => panic!("the original scalar reply is retained: {other:?}"),
            };
            assert_eq!(value, index as i64 + 79);
        }
    }
    assert!(
        kernel
            .with_resident(&caller, |process| process.rare_opt().is_none_or(
                |rare| rare.monitors_out.is_empty() && rare.alias_monitors_out.is_empty()
            ))
            .unwrap()
    );
}

#[test]
fn finite_cleanup_receives_published_duplicate_but_preserves_later_direct_and_priority_mail() {
    let (mut kernel, caller, server) = fixture();
    start(&mut kernel, &caller, vec![server.clone()], false);
    let reference = references(&mut kernel, &caller).remove(0);
    assert!(matches!(
        kernel.drive_fiber_requests(&caller),
        FiberRequestDrive::Retry { .. }
    ));
    kernel.drain_host_ops();
    finish_send(&mut kernel);
    send_reply(
        &mut kernel,
        &server,
        &caller,
        reference.clone(),
        79,
        false,
        true,
    );
    send_reply(
        &mut kernel,
        &server,
        &caller,
        reference.clone(),
        80,
        false,
        true,
    );

    let mut group = kernel.take_fiber_requests(&caller).unwrap();
    let control = Arc::clone(&group[0].controls[0]);
    let member = group[0].members[0].as_mut().unwrap();
    let mut work_performed = 0;
    for _ in 0..128 {
        match kernel.step_process_request(&caller, member, true, &mut work_performed) {
            RequestStep::Advanced if member.phase == RequestPhase::Cleanup => break,
            RequestStep::Advanced => {}
            // Retry ends the bounded drive turn. The next turn receives a
            // fresh budget as service_process_request and drive_fiber_requests do.
            RequestStep::Retry => work_performed = 0,
            _ => {
                panic!("the first published reply must reach its actual alias-withdrawal boundary")
            }
        }
    }
    assert!(member.phase == RequestPhase::Cleanup);
    assert!(kernel.state.resolve_alias(&reference).is_none());
    assert!(
        !control.is_idle(),
        "a consumed result is retained until its finite cleanup completes"
    );

    // These sends occur after alias withdrawal and the original Inbox cutoff.
    // Only the direct-pid copy may enter the ordinary mailbox.
    send_reply(
        &mut kernel,
        &server,
        &caller,
        reference.clone(),
        81,
        false,
        false,
    );
    send_reply(&mut kernel, &server, &caller, reference, 82, false, true);
    let route = kernel
        .state
        .prepare_resident_delivery_route(&caller)
        .unwrap()
        .unwrap();
    let payload = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
        OwnedTerm::portable_small(97).unwrap(),
    );
    let message = payload.into_local_message_with_storage(
        true,
        dreamvm_resources::SelectedMessageFrom::Process(server),
        Vec::with_capacity(1),
    );
    let delivery = route
        .prepare_user_message_recover(message)
        .unwrap_or_else(|_| panic!("the actual priority mailbox entry is admitted"));
    kernel
        .with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        })
        .unwrap();
    drain(&mut kernel, &caller);

    let mut completed = false;
    for _ in 0..128 {
        match kernel.step_process_request(&caller, member, false, &mut work_performed) {
            RequestStep::Complete => {
                completed = true;
                break;
            }
            RequestStep::Advanced => {}
            RequestStep::Retry => work_performed = 0,
            RequestStep::Waiting => panic!("the frozen cleanup cannot wait for later tail mail"),
        }
    }
    assert!(completed);
    group[0].members[0].take().unwrap().complete();
    kernel.restore_fiber_requests(&caller, group);
    let FiberRequestDrive::Ready {
        resume: dreamvm_fiber::channel::Resume::ProcessRequest(Ok(reply)),
        ..
    } = kernel.drive_fiber_requests(&caller)
    else {
        panic!("only the first consumed reply completes the original wait");
    };
    assert!(matches!(
        dreamvm_etf::owned_to_etf(reply).unwrap(),
        erly_etf::Term::SmallInteger(79)
    ));
    assert!(control.is_idle());

    // Inspect original mailbox words under the receiver's actual heap loan.
    // process_info(messages) would only inspect copies.
    let mut lease = kernel.residents.lease_pid(&caller).unwrap().unwrap();
    let values = lease.with_exact_resident(|mut resident, mut scope| {
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let mut values = Vec::new();
        resident
            .process_mut()
            .inbox
            .visit_roots_mut(|kind, slot| {
                if matches!(kind, dreamvm_process::InboxRootKind::Message) {
                    terms
                        .with_term_ref(*slot, &mut |value| {
                            values.push(
                                value
                                    .as_small()
                                    .or_else(|| {
                                        value
                                            .with_tuple_element(1, |body| body.as_small())
                                            .unwrap()
                                            .flatten()
                                    })
                                    .unwrap(),
                            );
                        })
                        .unwrap();
                }
            })
            .retain();
        values
    });
    lease.finish_parked();
    assert_eq!(
        values,
        vec![97, 81],
        "cleanup excludes later direct and priority arrivals and discards inactive alias delivery"
    );
}
