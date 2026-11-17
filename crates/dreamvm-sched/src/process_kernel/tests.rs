#[cfg(not(feature = "beam"))]
use dreamvm_bif_traits::Sig;
use dreamvm_fiber::selected_normal_completion;
#[cfg(not(feature = "beam"))]
use dreamvm_fiber::{CallError, Timeout};
use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild};
#[cfg(not(feature = "beam"))]
use dreamvm_messaging::ProcessEffectError;
#[cfg(not(feature = "beam"))]
use dreamvm_messaging::Request;
#[cfg(not(feature = "beam"))]
use dreamvm_nif::{Decode, Encode};
use dreamvm_node_substrate::ProcessEffectAck;
#[cfg(not(feature = "beam"))]
use dreamvm_node_substrate::ResidentHostOp;
use dreamvm_process::SpawnOpts;
use dreamvm_process::signal_queue::MonitorObject;
use dreamvm_term::{ErasedResource, ResourceRef};
use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[cfg(all(feature = "beam", feature = "test-observability"))]
use super::send::try_dispatcher_owner_local_effect;
use super::*;

#[cfg(not(feature = "beam"))]
use super::owner_exit::PreparedResidentTerminal;

#[cfg(feature = "beam")]
fn drive_original_terminal(scheduler: &mut crate::Scheduler) {
    if let Some(due) = scheduler.kernel.pending_owner_exit_retry_deadline() {
        match scheduler.kernel.drive_due_pending_owner_exit(due) {
            Some(
                PendingSelectedOwnerExitDrive::Prepared(terminal)
                | PendingSelectedOwnerExitDrive::Contained(terminal),
            ) => {
                let _ = scheduler.finish_prepared_selected_process_immediately(terminal);
            }
            Some(
                PendingSelectedOwnerExitDrive::Deferred | PendingSelectedOwnerExitDrive::Reparked,
            )
            | None => {}
        }
    }
}

#[cfg(feature = "beam")]
fn drive_original_kernel_terminal(kernel: &mut ProcessKernel) {
    if let Some(due) = kernel.pending_owner_exit_retry_deadline() {
        match kernel.drive_due_pending_owner_exit(due) {
            Some(
                PendingSelectedOwnerExitDrive::Prepared(terminal)
                | PendingSelectedOwnerExitDrive::Contained(terminal),
            ) => kernel.finish_prepared_selected_resident_terminal(terminal),
            Some(
                PendingSelectedOwnerExitDrive::Deferred | PendingSelectedOwnerExitDrive::Reparked,
            )
            | None => {}
        }
    }
}

#[cfg(feature = "beam")]
fn assert_pending_messages_overflow_reason(reason: &OwnedTerm, limit: i64) {
    use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor};

    #[derive(Default)]
    struct ReasonVisitor {
        tuple_arity: Option<usize>,
        atom: Option<erly_symbols::Atom>,
        limit: Option<i64>,
    }

    impl OwnedTermVisitor for ReasonVisitor {
        type Error = ();

        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
            match event {
                OwnedTermVisitEvent::BeginTuple { arity } => self.tuple_arity = Some(arity),
                OwnedTermVisitEvent::Atom(atom) => self.atom = Some(atom),
                OwnedTermVisitEvent::Small(limit) => self.limit = Some(limit),
                OwnedTermVisitEvent::End => {}
                _ => return Err(()),
            }
            Ok(())
        }
    }

    let mut visitor = ReasonVisitor::default();
    reason
        .clone()
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("the built overflow reason has a closed semantic projection"));
    assert_eq!(visitor.tuple_arity, Some(2));
    assert_eq!(
        visitor.atom.as_ref().map(erly_symbols::Atom::as_str),
        Some("message_queue_overflow")
    );
    assert_eq!(visitor.limit, Some(limit));
}

#[cfg(feature = "beam")]
fn drive_frozen_pending_messages_overflow_to_dead(
    kernel: &mut ProcessKernel,
    pid: &DreamPid,
    queue: &dreamvm_process::RuntimeLiteralReleaseQueue,
) {
    let mut prepared = false;
    // Admission reparks once; Prepare folds the terminal prefix and builds
    // the retained overflow reason under the exact resident roots.
    for _ in 0..2 {
        if !kernel.resident_has_pending_owner_exit(pid) {
            break;
        }
        let Some(due) = kernel.pending_owner_exit_retry_deadline() else {
            break;
        };
        match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                assert_pending_messages_overflow_reason(terminal.reason(), 17);
                // The prepared terminal owns the withdrawn body. Its accepted
                // release receipt is pending, so driving the queue must retain
                // the source while that body is still held.
                assert!(kernel.drive_persistent_literal_releases());
                assert!(
                    queue.has_releases(),
                    "the source remains queued while the terminal body is held"
                );
                kernel.finish_prepared_selected_resident_terminal(terminal);
                prepared = true;
                break;
            }
            Some(PendingSelectedOwnerExitDrive::Contained(_)) => {
                panic!("a valid frozen-root overflow reason does not require containment")
            }
            Some(PendingSelectedOwnerExitDrive::Reparked) => {}
            Some(PendingSelectedOwnerExitDrive::Deferred) | None => {
                panic!("the selected overflow reason finishes within its terminal phases")
            }
        }
    }
    assert!(
        prepared,
        "the exact overflow terminal reaches close preparation"
    );
    assert!(!kernel.resident_is_alive(pid));
    assert!(!kernel.resident_has_pending_owner_exit(pid));
    assert!(
        queue.has_releases(),
        "source retirement can observe Dead only after close drops the heap"
    );
}

/// This is a custody control: the peer owns actual routed frames but does
/// not execute a driver. The CLI oracle separately executes file output.
#[cfg(feature = "beam")]
#[test]
fn committed_name_trace_suffix_survives_original_caller_exit() {
    use crate::task::{
        PendingResidentMaterialization as Purpose, PendingResidentNameRegistry as Name,
        PendingResidentNameRegistryTrace as Event,
    };
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .unwrap();
    let module =
        dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let owner = scheduler.spawn_activated_module(
        module,
        crate::EntryPoint {
            function: scheduler.atom_table().intern("receive_two").unwrap(),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let mut waiting = false;
    for _ in 0..32 {
        if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &owner) {
            waiting = true;
            break;
        }
    }
    assert!(
        waiting,
        "the original caller parks before terminal custody is installed"
    );
    let tracer = scheduler.kernel.spawn_resident(SpawnOpts::default());
    let port = scheduler
        .io
        .port_table
        .register_ram_file(true, tracer)
        .unwrap();
    let name = scheduler
        .atom_table()
        .intern("committed_name_trace_suffix")
        .unwrap();
    scheduler
        .register_name(name.clone(), owner.clone())
        .unwrap();
    let result = scheduler.atom_table().intern("true").unwrap();
    let domain = scheduler.vm_identity_domain().clone();
    let (send, receive) = std::sync::mpsc::channel();
    let sender = dreamvm_node_substrate::HostOpSender::without_wake_in_domain(send, domain.clone());
    let mut routes = Vec::new();
    for _ in 0..2 {
        let recipe = dreamvm_process::ResidentCallTraceRecipe::name_event(
            owner.clone(),
            name.atom().clone(),
            true,
            dreamvm_trace::message::TraceTimestampSnapshot::None,
        );
        let mut event = crate::task::PendingSelectedPortTrace::new(
            port.clone(),
            recipe.into_selected_port_parts(),
        );
        assert!(matches!(
            event.advance(4096),
            crate::task::SelectedPortTraceAdvance::Ready { .. }
        ));
        let (completion, receiver) = std::sync::mpsc::channel();
        routes.push(crate::task::PendingRoutedPortTrace {
            sender: sender.clone(),
            frame: Some(
                dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame {
                    port: port.clone(),
                    domain: domain.clone(),
                    payload: event.ready.take(),
                    encoded: [event.first.take(), event.second.take(), event.third.take()],
                    parts: Some(event.parts),
                    completion: Some(completion),
                },
            ),
            completion: receiver,
            disposition: None,
        });
    }
    assert!(!routes[0].advance(&scheduler.io.port_table));
    let HostOp::SelectedPortTraceFrame(first) = receive.try_recv().unwrap() else {
        panic!("first original frame");
    };
    let expected = first.payload.clone();
    scheduler
        .kernel
        .with_beam_task_mut(&owner, |task| {
            task.pending_resident_materialization.try_admit().unwrap();
            task.pending_resident_materialization
                .set(Some(Purpose::NameRegistry(Name {
                    operation: None,
                    port_home: None,
                    expected_target: None,
                    documents_ready: true,
                    call: None,
                    failure: None,
                    retired_routes: Vec::new(),
                    result,
                    events: routes
                        .into_iter()
                        .map(|route| Some(Event::RoutedPort(route)))
                        .collect(),
                    next: 0,
                    port_batch: None,
                })));
        })
        .unwrap();
    scheduler.terminate_process_immediately(&owner, ExitReason::Killed);
    first.retire(true).unwrap();
    let mut second = None;
    for _ in 0..64 {
        drive_original_terminal(&mut scheduler);
        if let Ok(HostOp::SelectedPortTraceFrame(frame)) = receive.try_recv() {
            second = Some(frame);
            break;
        }
    }
    let second = second.expect("the committed suffix leaves the original terminal owner");
    assert_eq!(second.port, port);
    assert_eq!(
        second.payload, expected,
        "the routed suffix retains its exact name payload"
    );
    second.retire(true).unwrap();
    for _ in 0..64 {
        drive_original_terminal(&mut scheduler);
        if !scheduler.kernel.contains_resident(&owner) {
            break;
        }
    }
    assert!(!scheduler.kernel.contains_resident(&owner));
    assert!(
        receive.try_recv().is_err(),
        "no completed prefix is replayed"
    );
}

#[cfg(feature = "beam")]
#[test]
fn prepared_send_trace_cursor_type_layout() {
    use crate::task::{
        PendingResidentMaterialization, PendingResidentMaterializationFlight, PendingResidentSend,
        PendingResidentSendFlight, PreparedResidentSendTraces, ResidentMaterializationSeat,
        ResidentMaterializationSeatFlight,
    };

    let layouts = [
        (
            "PreparedResidentSendTraces",
            std::mem::size_of::<PreparedResidentSendTraces>(),
            std::mem::align_of::<PreparedResidentSendTraces>(),
        ),
        (
            "PendingResidentSend",
            std::mem::size_of::<PendingResidentSend>(),
            std::mem::align_of::<PendingResidentSend>(),
        ),
        (
            "PendingResidentSendFlight",
            std::mem::size_of::<PendingResidentSendFlight>(),
            std::mem::align_of::<PendingResidentSendFlight>(),
        ),
        (
            "PendingResidentMaterialization",
            std::mem::size_of::<PendingResidentMaterialization>(),
            std::mem::align_of::<PendingResidentMaterialization>(),
        ),
        (
            "Option<PendingResidentMaterialization>",
            std::mem::size_of::<Option<PendingResidentMaterialization>>(),
            std::mem::align_of::<Option<PendingResidentMaterialization>>(),
        ),
        (
            "PendingResidentMaterializationFlight",
            std::mem::size_of::<PendingResidentMaterializationFlight>(),
            std::mem::align_of::<PendingResidentMaterializationFlight>(),
        ),
        (
            "Option<PendingResidentMaterializationFlight>",
            std::mem::size_of::<Option<PendingResidentMaterializationFlight>>(),
            std::mem::align_of::<Option<PendingResidentMaterializationFlight>>(),
        ),
        (
            "ResidentMaterializationSeat",
            std::mem::size_of::<ResidentMaterializationSeat>(),
            std::mem::align_of::<ResidentMaterializationSeat>(),
        ),
        (
            "ResidentMaterializationSeatFlight",
            std::mem::size_of::<ResidentMaterializationSeatFlight>(),
            std::mem::align_of::<ResidentMaterializationSeatFlight>(),
        ),
    ];

    println!(
        "schema=dreamvm-private-type-layout-v1 composition=unit-test types=9 claim=listed-types-only excludes=Task,ProcessImpl,RSS"
    );
    for (name, size, align) in layouts {
        println!("type={name} size={size} align={align}");
    }
}

#[cfg(feature = "beam")]
#[test]
fn prepared_send_trace_cursor_survives_later_port_retry_and_owner_transfer() {
    use crate::task::{
        PendingResidentMaterialization as Purpose, PendingResidentOrdinarySendTrace as Trace,
        PendingResidentSend, PendingResidentSendCompletion, PendingResidentSendPayload,
    };

    fn spawn_waiting(
        scheduler: &mut crate::Scheduler,
        module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    ) -> DreamPid {
        let pid = scheduler.spawn_activated_module(
            Arc::clone(module),
            crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_two").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        for _ in 0..32 {
            if matches!(
                scheduler.run_one(),
                crate::RunResult::Waiting(ref parked) if parked == &pid
            ) {
                return pid;
            }
        }
        panic!("the real fixture receiver reaches its waiting state");
    }

    fn settle(
        scheduler: &mut crate::Scheduler,
        vm: &dreamvm_bif_erlang::VmRegistries,
        sender: &DreamPid,
        pending: PendingResidentSend,
    ) -> RustHostResidentSendSettlement {
        scheduler.kernel.with_resident_owner(|context| {
            ActiveBeamKernelResidentScope::settle_rust_host_selected_send_in(
                context,
                Some(&mut scheduler.io.port_table),
                Some(vm),
                sender,
                crate::host_attachment::RustHostEffectPurpose::Live,
                pending,
                None,
            )
        })
    }

    fn transfer_and_restore_under_owner_lease(
        scheduler: &mut crate::Scheduler,
        pid: &DreamPid,
        pending: PendingResidentSend,
    ) -> PendingResidentSend {
        let term_lease = scheduler.kernel.state.term_domain_lease();
        let mut lease = scheduler
            .kernel
            .residents
            .lease_pid(pid)
            .unwrap()
            .expect("the original fixture task retains its resident");
        let restored = lease
            .with_active_beam(|scope| {
                let (task, mut heap_scope, _roots, _resident) = scope.into_parts();
                assert!(task.pending_resident_materialization.is_none());
                task.pending_resident_materialization.try_admit().unwrap();
                task.pending_resident_materialization
                    .set(Some(Purpose::Send(pending)));

                let forward = task
                    .pending_resident_materialization
                    .prepare_owner_transfer_storage(&mut heap_scope, term_lease)
                    .unwrap_or_else(|_| panic!("the admitted send has transfer storage"));
                let seat = task.pending_resident_materialization.withdraw();
                let (flight, inverse) = seat.into_prepared_owner_transfer(forward);
                let restore = flight
                    .prepare_owner_restore_storage(&mut heap_scope, term_lease)
                    .unwrap_or_else(|_| panic!("the prepared send has restore storage"));
                task.pending_resident_materialization = flight.into_prepared_owner_restore(restore);
                drop(inverse);

                match task.pending_resident_materialization.take() {
                    Some(Purpose::Send(pending)) => pending,
                    _ => panic!("the restored task retains the same prepared send"),
                }
            })
            .unwrap_or_else(|_| panic!("the fixture owner is a live BEAM task"));
        lease
            .restore_origin()
            .expect("the exact owner membership is restored after the heap lease");
        restored
    }

    fn cursor(pending: &PendingResidentSend) -> usize {
        let PendingResidentSend::Prepared { ordinary, .. } = pending else {
            panic!("the retry retains its prepared-send owner")
        };
        ordinary.next_to_advance()
    }

    fn flatten_bytes(trace: &Trace) -> Option<usize> {
        let event = match trace {
            Trace::Port(event) | Trace::PortBatched(event) => event,
            Trace::PortBatch { event, .. } => event,
            _ => return None,
        };
        event.flatten.as_ref().map(|flatten| flatten.output.len())
    }

    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .unwrap();
    let module =
        dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let owner = spawn_waiting(&mut scheduler, &module);
    let tracer = spawn_waiting(&mut scheduler, &module);
    let port = scheduler
        .io
        .port_table
        .register_ram_file(true, tracer.clone())
        .unwrap();

    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
        let message = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![
            0x5a;
            64 * 1024
        ]))?;
        builder.select_result(message)
    })
    .expect("the test message has a valid detached binary plan");
    let (large_message, retirement_incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        scheduler.kernel.state.term_domain_lease(),
        plan,
        |atom: erly_symbols::Atom| scheduler.atom_table().intern(atom.as_str()),
    )
    .expect("the large trace message is owned by this VM");
    assert!(!retirement_incident);

    let first = dreamvm_process::ResidentSendTraceRecipe::new(
        dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("trace_message")),
        owner.clone(),
        dreamvm_process::ResidentSendTraceTarget::Pid(tracer.clone()),
        dreamvm_process::ResidentSendTraceOperation::Send,
        dreamvm_trace::message::TraceTimestampSnapshot::None,
    );
    let port_parts = dreamvm_process::ResidentSendTraceRecipe::new(
        large_message,
        owner.clone(),
        dreamvm_process::ResidentSendTraceTarget::Pid(tracer.clone()),
        dreamvm_process::ResidentSendTraceOperation::Send,
        dreamvm_trace::message::TraceTimestampSnapshot::None,
    )
    .into_selected_port_parts();
    let pending = PendingResidentSend::Prepared {
        admission: None,
        completion: PendingResidentSendCompletion::RustHost(None, None, None),
        ordinary: vec![
            Trace::Recipe {
                tracer: dreamvm_trace::registry::SelectedTraceDestination::Process(tracer.clone()),
                recipe: first,
                flags: 0,
            },
            Trace::Port(crate::task::PendingSelectedPortTrace::new(port, port_parts)),
        ]
        .into(),
        seq_trace: None,
        payload: PendingResidentSendPayload::Dropped,
    };
    let vm = scheduler.vm_registries();
    let pending = match settle(&mut scheduler, &vm, &owner, pending) {
        RustHostResidentSendSettlement::Retry(pending) => pending,
        _ => panic!("the later large Port trace suspends the real send driver"),
    };
    assert_eq!(cursor(&pending), 1, "the process trace became Ready first");
    let PendingResidentSend::Prepared { ordinary, .. } = &pending else {
        unreachable!()
    };
    assert!(matches!(&ordinary[0], Trace::Ready(_)));
    let Trace::Port(event) = &ordinary[1] else {
        panic!("the large Port trace retains its unfinished source")
    };
    assert!(
        event.encoding.is_some(),
        "the Port encoder retains its cursor"
    );
    assert!(
        event.role(0).is_some(),
        "the original trace message stays rooted"
    );

    let mut pending = transfer_and_restore_under_owner_lease(&mut scheduler, &owner, pending);
    assert_eq!(
        cursor(&pending),
        1,
        "owner transfer preserves the retry index"
    );
    let PendingResidentSend::Prepared { ordinary, .. } = &pending else {
        unreachable!()
    };
    assert!(matches!(&ordinary[0], Trace::Ready(_)));
    assert!(matches!(&ordinary[1], Trace::Port(event) if event.encoding.is_some()));

    let mut retries = 0;
    let mut largest_flattened_prefix = 0;
    let mut suffix_reached_batch = false;
    for _ in 0..32 {
        let RustHostResidentSendSettlement::Retry(next) =
            settle(&mut scheduler, &vm, &owner, pending)
        else {
            panic!("the prepared owner remains on the existing retry path");
        };
        retries += 1;
        let PendingResidentSend::Prepared { ordinary, .. } = &next else {
            unreachable!()
        };
        assert!(matches!(&ordinary[0], Trace::Ready(_)));
        largest_flattened_prefix = largest_flattened_prefix
            .max(ordinary.get(1).and_then(flatten_bytes).unwrap_or_default());
        if ordinary.next_to_advance() == 2 {
            assert!(matches!(&ordinary[1], Trace::PortBatch { .. }));
            suffix_reached_batch = true;
            break;
        }
        assert_eq!(ordinary.next_to_advance(), 1);
        pending = next;
    }
    assert!(
        suffix_reached_batch,
        "the retained suffix finishes its bounded encoding"
    );
    assert!(
        retries >= 4,
        "the large Port event spans bounded retry turns"
    );
    assert!(
        largest_flattened_prefix > 4_096,
        "the resumed Port source advances through multiple output slices"
    );
}

macro_rules! test_fiber_normal_completion {
    () => {{ selected_normal_completion() }};
}
#[cfg(feature = "beam")]
use dreamvm_interp::ProcessImpl as InterpreterProcess;
fn claimed_kernel() -> ProcessKernel {
    let mut kernel = ProcessKernel::new();
    kernel
        .claim_resident_home()
        .expect("the unit fixture starts on its final owner thread");
    kernel
}

#[cfg(feature = "beam")]
#[test]
fn queued_host_work_probe_preserves_fifo_and_shutdown_custody() {
    use dreamvm_node_substrate::{QuiescenceAck, QuiescenceWaitOutcome};
    let mut kernel = claimed_kernel();
    let first = QuiescenceAck::new();
    let second = QuiescenceAck::new();
    for ack in [&first, &second] {
        kernel
            .host_op_tx
            .send(HostOp::QuiescenceFence { ack: ack.clone() })
            .unwrap_or_else(|_| panic!("live host ingress"));
    }
    assert!(kernel.has_queued_host_work(true));
    assert!(kernel.has_queued_host_work(true));
    drop(
        kernel
            .take_one_trusted_host_op()
            .expect("the probed head remains queued"),
    );
    assert_eq!(
        first.wait_timeout(Duration::ZERO),
        QuiescenceWaitOutcome::ParticipantDropped
    );
    assert_eq!(
        second.wait_timeout(Duration::ZERO),
        QuiescenceWaitOutcome::TimedOut
    );
    assert!(kernel.has_queued_host_work(true));
    kernel.retire_selected_shutdown_ingress();
    assert_eq!(
        second.wait_timeout(Duration::ZERO),
        QuiescenceWaitOutcome::ParticipantDropped
    );
    assert!(!kernel.has_queued_host_work(true));
}

#[cfg(feature = "beam")]
fn runtime_persistent_term_table(
    kernel: &mut ProcessKernel,
    publication: dreamvm_term::FragmentVmDomain,
) -> (
    Arc<dreamvm_process::RuntimeLiteralReleaseQueue>,
    dreamvm_persistent_term::PersistentTermTable,
) {
    let queue = dreamvm_process::RuntimeLiteralReleaseQueue::new();
    kernel.set_literal_release_queue(Arc::clone(&queue));
    let table = dreamvm_persistent_term::PersistentTermTable::new_runtime_in_domain(
        publication,
        Arc::clone(&queue),
    );
    (queue, table)
}

#[cfg(feature = "beam")]
fn withdraw_runtime_persistent_term_binding(
    table: &dreamvm_persistent_term::PersistentTermTable,
    key: OwnedTerm,
) -> dreamvm_term::ResidentPersistentTermRelease {
    let version = table.snapshot_version();
    let (_, source) = version.erase(key.clone()).unwrap().into_parts();
    let source = source.expect("the published key retains its original release source");
    assert!(
        source.area().is_some(),
        "the fixture selects a literal area"
    );
    assert!(source.is_published());
    assert!(table.erase(key).unwrap());
    assert!(
        !source.is_published(),
        "the actual table withdrawal closes new literal admissions"
    );
    source
}

#[cfg(feature = "beam")]
fn drive_literal_release_to_target(
    kernel: &mut ProcessKernel,
    queue: &dreamvm_process::RuntimeLiteralReleaseQueue,
    desired: &DreamPid,
    targets: &[&DreamPid],
) {
    let mut desired_boundary_seen = false;
    for _ in 0..targets.len().saturating_mul(4).saturating_add(8) {
        assert!(queue.has_releases(), "the published source is queued");
        kernel.drive_persistent_literal_releases();
        for target in targets {
            let outcome = kernel.drain_selected_resident_staging(target, None);
            if *target == desired {
                desired_boundary_seen |=
                    matches!(outcome, ResidentStagedDrainOutcome::SignalBoundary { .. });
            }
        }
        let Some(service) = kernel.pending_resident_service_due(u64::MAX) else {
            continue;
        };
        let service_pid = service.pid().clone();
        assert!(
            targets.iter().any(|target| **target == service_pid),
            "literal release service belongs to one captured target"
        );
        if &service_pid == desired && desired_boundary_seen {
            let release_service_pending = kernel.with_resident(desired, |process| {
                matches!(
                    process.inbox.signal_iter().next(),
                    Some(Signal::LiteralRelease { .. })
                ) || process.has_pending_persistent_literal_release()
            });
            if release_service_pending == Some(true) {
                return;
            }
        }
        kernel.drain_native_process_signals_with_service(&service_pid, true, None, None, None);
        assert!(kernel.complete_pending_resident_service(&service).unwrap());
        assert_eq!(
            kernel.with_resident(&service_pid, |process| {
                process.has_pending_persistent_literal_release()
            }),
            Some(false),
            "the serviced target has no pending literal-release task"
        );
    }
    panic!("the selected captured target receives its queued release");
}

#[cfg(feature = "beam")]
fn finish_literal_release_fanout(
    kernel: &mut ProcessKernel,
    queue: &dreamvm_process::RuntimeLiteralReleaseQueue,
    targets: &[&DreamPid],
) {
    for _ in 0..targets.len().saturating_mul(4).saturating_add(8) {
        if !queue.has_releases() {
            return;
        }
        kernel.drive_persistent_literal_releases();
        for target in targets {
            let _ = kernel.drain_selected_resident_staging(target, None);
        }
        let Some(service) = kernel.pending_resident_service_due(u64::MAX) else {
            continue;
        };
        let service_pid = service.pid().clone();
        assert!(
            targets.iter().any(|target| **target == service_pid),
            "literal release service belongs to one captured target"
        );
        kernel.drain_native_process_signals_with_service(&service_pid, true, None, None, None);
        assert!(kernel.complete_pending_resident_service(&service).unwrap());
        assert_eq!(
            kernel.with_resident(&service_pid, |process| {
                process.has_pending_persistent_literal_release()
            }),
            Some(false),
            "the serviced target completes its release task"
        );
    }
    assert!(
        !queue.has_releases(),
        "completed target receipts allow the original source to retire"
    );
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[test]
fn owner_local_direct_inbox_keeps_empty_frontier_and_older_arrival_order() {
    for (older_arrival, trace_receive, priority) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (false, false, true),
        (true, false, true),
    ] {
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .unwrap();
        let portable =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(portable))
            .unwrap();
        let receiver = scheduler.spawn_activated_module(
            Arc::clone(&module),
            crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_two").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut waiting = false;
        for _ in 0..32 {
            if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &receiver)
            {
                waiting = true;
                break;
            }
        }
        assert!(waiting, "the original BEAM receiver parks before arrival");
        let tracer = if !trace_receive {
            None
        } else {
            use dreamvm_trace::flags::TRACE_RECEIVE;
            use dreamvm_trace::registry::{
                SESSION_DEFAULT, SelectedTraceDestination, SelectedTraceeAssociation,
            };

            let tracer = scheduler.kernel.spawn_resident(SpawnOpts::default());
            let vm = scheduler.vm_registries();
            let mut sessions = vm.trace_write();
            let reservation = sessions
                .reserve_selected_tracee(SESSION_DEFAULT, 1)
                .expect("test receive membership reserves");
            sessions
                .publish_selected_tracee(
                    &reservation,
                    receiver.clone(),
                    dreamvm_trace::registry::SelectedTraceePublication::Set {
                        flags: TRACE_RECEIVE,
                        association: SelectedTraceeAssociation::Direct(
                            SelectedTraceDestination::Process(tracer.clone()),
                        ),
                    },
                )
                .expect("test receive membership publishes");
            Some(tracer)
        };
        if older_arrival {
            assert!(scheduler.kernel.test_deliver_owned_message(
                &receiver,
                OwnedTerm::portable_atom(erly_symbols::Atom::known("older_arrival")),
            ));
            assert_eq!(
                scheduler
                    .kernel
                    .with_resident(&receiver, |process| process.inbox.message_len()),
                Some(0),
                "the older accepted FIFO row is not yet a mailbox message",
            );
        }
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("bang_wait").unwrap(),
                &[erly_etf::Term::Pid(receiver.to_erly()), erly_etf::Term::Nil],
            )
            .unwrap();
        let sender = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
        let address = scheduler
            .kernel
            .residents
            .observe(&sender)
            .unwrap()
            .unwrap();
        let limit = std::sync::atomic::AtomicU64::new(0);
        let driven = scheduler
            .kernel
            .drive_selected_beam(
                None,
                usize::MAX,
                Some((&sender, address)),
                false,
                &Cell::new(true),
                &limit,
                None,
                |scope| {
                    let (_task, mut source, mut resident, _) = scope.into_parts();
                    assert_eq!(&resident.process().pid, &sender);
                    let route = resident
                        .context
                        .state
                        .prepare_resident_delivery_route(&receiver)
                        .unwrap()
                        .unwrap();
                    let mut containment = resident
                        .prepare_running_process_bif_postpublication_containment()
                        .unwrap();
                    let message = source.nil();
                    let mut copy_debit = None;
                    let receiver_reductions = resident
                        .context
                        .residents
                        .with_stopped_peer_terms(&receiver, |process, _, _, _| process.reductions)
                        .unwrap()
                        .unwrap();
                    assert!(
                        resident
                            .try_running_same_owner_send_copy(
                                &mut containment,
                                &mut source,
                                route,
                                priority,
                                message,
                                &mut copy_debit,
                            )
                            .is_err(),
                        "the original owner accepts this copied arrival exactly once"
                    );
                    assert!(containment.terminal.holder_drop_panic.is_none());
                    // Inspect before the outer Action fold. The original peer
                    // loan is complete and restored, with no receiver opcode.
                    resident
                        .context
                        .residents
                        .with_stopped_peer_terms(&receiver, |process, _, _, _| {
                            assert_eq!(process.inbox.message_len(), usize::from(!older_arrival));
                            let mut roots = 0;
                            process
                                .inbox
                                .visit_roots_mut(|kind, word| {
                                    assert_eq!(kind, dreamvm_process::InboxRootKind::Message);
                                    assert_eq!(*word, message);
                                    roots += 1;
                                })
                                .retain();
                            assert_eq!(roots, 1, "the original Inbox retains the accepted root");
                            assert_eq!(process.has_staged_arrival(), older_arrival);
                            assert_eq!(
                                process.has_selected_receive_trace_holder(),
                                tracer.is_some(),
                                "direct publication installs its preadmitted receive trace"
                            );
                            if tracer.is_some() {
                                let trace = process
                                    .selected_receive_trace_holder()
                                    .expect("direct message retains its receive event");
                                assert_eq!(
                                    trace.from,
                                    dreamvm_resources::SelectedMessageFrom::Process(sender.clone())
                                );
                                assert_eq!(trace.routes.len(), 1);
                            }
                            if priority && !older_arrival {
                                if tracer.is_some() {
                                    let charge = process
                                        .take_signal_count_reductions()
                                        .expect("pending receive tracing retains its raw receipt");
                                    assert_eq!(charge.visible_reductions, 1);
                                    assert_eq!(process.reductions, receiver_reductions);
                                } else {
                                    assert_eq!(process.take_signal_count_reductions(), None);
                                    assert_eq!(
                                        process.reductions, receiver_reductions + 1,
                                        "completed direct priority insertion settles its single base unit"
                                    );
                                }
                            }
                        })
                        .unwrap()
                        .unwrap();
                },
                |_, _, _| {},
            )
            .unwrap()
            .unwrap();
        assert!(driven.prepared_terminal.is_none());
        assert_eq!(
            scheduler.kernel.test_resident_has_pending_action(&receiver),
            older_arrival || trace_receive,
            "older work or a pending receive trace retains the original Action"
        );
        if let Some(tracer) = &tracer {
            assert!(matches!(
                scheduler
                    .kernel
                    .service_selected_receive_trace(&receiver, None, None, None),
                SelectedReceiveTraceService::Completed
            ));
            assert!(matches!(
                scheduler
                    .kernel
                    .drain_selected_resident_staging(tracer, None),
                ResidentStagedDrainOutcome::Drained {
                    retirement_incident: false
                }
            ));
            assert_eq!(
                scheduler
                    .kernel
                    .with_resident(tracer, |process| process.inbox.message_len()),
                Some(1),
                "direct receive tracing publishes one event to its original tracer"
            );
        }
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging(&receiver, None),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false
            }
        ));
        if priority && older_arrival {
            scheduler
                .kernel
                .with_resident_mut(&receiver, |process| {
                    let charge = process
                        .take_signal_count_reductions()
                        .expect("staged priority insertion records its OTP work");
                    assert_eq!(
                        charge.visible_reductions, 1,
                        "the unmatched staged priority insertion pays its base unit"
                    );
                })
                .unwrap();
        }
        assert_eq!(
            scheduler.kernel.with_resident(&receiver, |process| {
                (process.inbox.message_len(), process.has_staged_arrival())
            }),
            Some((1 + usize::from(older_arrival), false))
        );
        assert!(
            !scheduler.kernel.test_resident_has_pending_action(&receiver),
            "trace service and arrival drain complete the retained Action"
        );
    }
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[test]
fn bound_receive_hands_pending_unlink_exit_to_service() {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let mut scheduler =
                crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                    .unwrap();
            let env = scheduler.arc_environment();
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "selected_send_destinations",
            ))
            .unwrap();
            let portable = dreamvm_ir::lower(&beam, env.bifs.bif_table.as_ref()).unwrap();
            let module = scheduler
                .activate_portable_module(Arc::new(portable))
                .unwrap();
            let pid = scheduler.spawn_activated_module(
                module,
                crate::EntryPoint {
                    function: scheduler.atom_table().intern("receive_one").unwrap(),
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            );
            let address = scheduler.kernel.residents.observe(&pid).unwrap().unwrap();
            let limit = std::sync::atomic::AtomicU64::new(0);
            scheduler
                .kernel
                .drive_selected_beam(
                    None,
                    usize::MAX,
                    Some((&pid, address)),
                    false,
                    &Cell::new(true),
                    &limit,
                    None,
                    |scope| {
                        let (task, _heap, mut resident, _) = scope.into_parts();
                        let module = task.module.module();
                        let entry = module
                            .resolve_function(&erly_symbols::Atom::known("receive_one"), 0)
                            .expect("the spawned receive function is in the fixture");
                        let receive_ip = module.instructions[entry..]
                            .iter()
                            .position(|instruction| {
                                matches!(instruction, dreamvm_ir::Instruction::LoopRec { .. })
                            })
                            .map(|offset| entry + offset)
                            .expect("the real fixture contains a receive entry");
                        assert_eq!(
                            module.function_at_ip(receive_ip).unwrap().entry,
                            module.function_at_ip(entry).unwrap().entry,
                            "the receive entry belongs to the spawned function"
                        );
                        task.interp.ip = receive_ip;
                        task.interp.seed_activated_dispatch_module(&task.module);
                        let peer = resident
                            .context
                            .state
                            .identity_domain()
                            .mint_pid(42, 0)
                            .unwrap();
                        let process = resident.process_mut();
                        process.rare_mut().links.insert(peer.clone());
                        process.rare_mut().links_unlinking.insert(peer.clone(), 1);
                        process.push_signal(Signal::Exit {
                            from: peer.clone(),
                            reason: dreamvm_process::ExitReason::Kill,
                            origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                            link_exit: true,
                            normal_kills: false,
                            trace_token: None,
                            priority: false,
                        });
                        let key =
                            LocalPidKey::validated(resident.context.state.identity_domain(), &pid)
                                .unwrap();
                        let services = resident.services();
                        let (state, process, metadata, disposition, pending) =
                            resident.context.split_current();
                        let lender = CurrentResident::new(
                            &pid,
                            &key,
                            state.identity_domain(),
                            &mut *process,
                        );
                        let mut split = ResidentCallbackContext {
                            state,
                            residents: ResidentAccess::CurrentMetadata { metadata },
                            current_disposition: disposition,
                            pending_selected_timer_delivery: pending,
                        };
                        {
                            let mut backend = dreamvm_process::ResidentCallbackBackend::new(
                                &mut split,
                                &ResidentCallbackContext::CALLBACKS,
                            );
                            let ops = ResidentOps::bind_callbacks(&mut backend, Some(lender));
                            let mut context = dreamvm_interp::ProcessBifCtx {
                                resident_ops: ops,
                                term_context: None,
                                lexical_semantics: None,
                                services: services.into(),
                                vm_registries: None,
                                current_process: Some(dreamvm_interp::CurrentProcessSlot {
                                    pid: &pid,
                                    key: &key,
                                }),
                                running_slot: None,
                                process_bif_table: &env.bifs.process_bif_table,
                                native_entry_lookup: None,
                                atom_table: &env.atom_table,
                                prepared_code: &env.vm_registries.prepared_code,
                                native_local_entry_probe: None,
                                code_load_epoch: &env.code_load_epoch,
                                resident_ets_registry: None,
                                port_table: None,
                                module_table: None,
                                code_server: None,
                                code_path: None,
                                code_service: None,
                                init_args: None,
                                init_started_gate: &env.init_started_gate,
                                halt_request: None,
                                halt_caller: false,
                                persistent_term_table: None,
                                scheduler_info: None,
                            };
                            let result = dreamvm_interp::run(
                                &mut task.interp,
                                &task.module,
                                &env.bifs.bif_table,
                                Some(&mut context),
                            );
                            assert!(matches!(
                                result,
                                Err(dreamvm_interp::InterpError::ResidentSignalServiceBoundary)
                            ));
                        }
                        assert_eq!(task.interp.ip, receive_ip);
                        assert_ne!(process.pending_signal_len(), 0);
                        let rare = process.rare_opt().unwrap();
                        assert!(rare.links.contains(&peer));
                        assert!(rare.links_unlinking.contains_key(&peer));
                        assert_eq!(process.inbox.message_len(), 0);
                    },
                    |_, _, _| {},
                )
                .unwrap()
                .unwrap();
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[test]
fn current_stateless_result_refreshes_allocation_occupancy_without_erasing_debt() {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let mut scheduler =
                crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                    .unwrap();
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "selected_send_destinations",
            ))
            .unwrap();
            let portable =
                dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .unwrap();
            let module = scheduler
                .activate_portable_module(Arc::new(portable))
                .unwrap();
            let pid = scheduler.spawn_activated_module(
                module,
                crate::EntryPoint {
                    function: scheduler.atom_table().intern("receive_two").unwrap(),
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            );
            let address = scheduler.kernel.residents.observe(&pid).unwrap().unwrap();
            let limit = std::sync::atomic::AtomicU64::new(0);
            scheduler
                .kernel
                .drive_selected_beam(
                    None,
                    usize::MAX,
                    Some((&pid, address)),
                    false,
                    &Cell::new(true),
                    &limit,
                    None,
                    |scope| {
                        let (task, mut heap, mut resident, _) = scope.into_parts();
                        let (capacity, occupied) = heap.young_allocation_pressure_base();
                        dreamvm_gc::arm_alloc_pressure_cap(capacity, occupied);
                        dreamvm_gc::set_stack_words(7);
                        for fields in [2, 4096] {
                            if fields == 4096 {
                                assert!(!dreamvm_gc::request_young_capacity(capacity + 1));
                            }
                            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                                let value = builder.small(1)?;
                                let tuple = builder.tuple(&vec![value; fields])?;
                                builder.select_result(tuple)
                            })
                            .unwrap();
                            let built = resident
                                .build_running_resident_stateless_term(
                                    task,
                                    &mut heap,
                                    plan,
                                    Vec::new(),
                                )
                                .unwrap();
                            let mut root = heap.nil();
                            built.built.publish_into(&mut root);
                            heap.with_term_ref(root, |_| ()).unwrap();
                            let snapshot = dreamvm_term::snapshot_young_capacity(0).unwrap();
                            let (after_capacity, after_occupied) =
                                heap.young_allocation_pressure_base();
                            assert_eq!(snapshot.occupied_words(), after_occupied);
                            assert_eq!(snapshot.cap_words(), after_capacity);
                            assert_eq!(after_capacity, capacity);
                            assert_eq!(snapshot.base_stack_words(), 7);
                            if fields == 4096 {
                                assert!(snapshot.pressure());
                                let request = dreamvm_gc::take_young_capacity_request().unwrap();
                                assert_eq!(request.additional_words(), capacity + 1);
                                assert_eq!(request.reserved_words(), capacity + 12);
                            }
                        }
                        dreamvm_gc::clear_alloc_pressure_cap();
                    },
                    |_, _, _| {},
                )
                .unwrap()
                .unwrap();
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[test]
fn quiet_monitor_message_copy_is_atomic_and_preserves_misses() {
    let outcome = std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(quiet_monitor_message_copy_is_atomic_and_preserves_misses_on_stack)
        .unwrap()
        .join();
    if let Err(incident) = outcome {
        std::panic::resume_unwind(incident);
    }
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
fn quiet_monitor_message_copy_is_atomic_and_preserves_misses_on_stack() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        Pid,
        Name,
        Unrelated,
        OlderArrival,
        CopyCapacity,
        AliasMatching,
        AliasUnrelated,
    }
    for case in [
        Case::Pid,
        Case::Name,
        Case::Unrelated,
        Case::OlderArrival,
        Case::CopyCapacity,
        Case::AliasMatching,
        Case::AliasUnrelated,
    ] {
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .unwrap();
        let module =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        let receiver = scheduler.spawn_activated_module(
            Arc::clone(&module),
            crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_two").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut waiting = false;
        for _ in 0..32 {
            if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &receiver)
            {
                waiting = true;
                break;
            }
        }
        assert!(waiting);
        if matches!(case, Case::OlderArrival) {
            assert!(scheduler.kernel.test_deliver_owned_message(
                &receiver,
                OwnedTerm::portable_atom(erly_symbols::Atom::known("older_arrival"))
            ));
        }
        let original_message = if matches!(case, Case::CopyCapacity) {
            // Import the tuple through actual spawn admission. min_heap_size
            // alone does not materialize vacant capacity for a later build.
            erly_etf::Term::Tuple(vec![erly_etf::Term::Nil; 1024])
        } else {
            erly_etf::Term::Nil
        };
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("bang_wait").unwrap(),
                &[erly_etf::Term::Pid(receiver.to_erly()), original_message],
            )
            .unwrap();
        let sender = scheduler.spawn_activated_module(
            module,
            entry,
            SpawnOpts {
                min_heap_size: Some(4096),
                ..SpawnOpts::default()
            },
        );
        let alias = scheduler.kernel.state.mint_ref();
        assert!(
            scheduler
                .kernel
                .state
                .insert_alias(alias.clone(), receiver.clone())
        );
        let reference = scheduler.kernel.state.mint_ref();
        let name = scheduler
            .atom_table()
            .intern("quiet_copy_monitor_name")
            .unwrap();
        let node = scheduler
            .atom_table()
            .intern(receiver.node_atom().as_str())
            .unwrap();
        let unrelated = scheduler
            .kernel
            .state
            .identity_domain()
            .mint_pid(99999, 0)
            .unwrap();
        let address = scheduler
            .kernel
            .residents
            .observe(&sender)
            .unwrap()
            .unwrap();
        let limit = std::sync::atomic::AtomicU64::new(0);
        let driven = scheduler
            .kernel
            .drive_selected_beam(
                None,
                usize::MAX,
                Some((&sender, address)),
                false,
                &Cell::new(true),
                &limit,
                None,
                |scope| {
                    let (task, mut source, mut resident, _) = scope.into_parts();
                    let process = resident.process_mut();
                    process
                        .try_reserve_selected_process_monitor_origin()
                        .unwrap();
                    if matches!(case, Case::Name) {
                        process.commit_selected_local_name_monitor_origin(
                            reference.clone(),
                            name.clone(),
                            node.clone(),
                            receiver.clone(),
                        );
                    } else {
                        process.commit_selected_process_monitor_origin(
                            reference.clone(),
                            if matches!(case, Case::Unrelated | Case::AliasUnrelated) {
                                unrelated.clone()
                            } else {
                                receiver.clone()
                            },
                        );
                    }
                    process.rare_mut().pending_local_monitor = Some(reference.clone());
                    // This is the original fresh bang_wait entry's x[1],
                    // admitted by spawn and still rooted by its interpreter.
                    let message = task
                        .interp
                        .with_selected_spawn_argument_slots(2, |slots| slots[1])
                        .unwrap();
                    let route = resident
                        .context
                        .state
                        .prepare_resident_delivery_route(&receiver)
                        .unwrap()
                        .unwrap();
                    let mut containment = resident
                        .prepare_running_process_bif_postpublication_containment()
                        .unwrap();
                    let is_alias = matches!(case, Case::AliasMatching | Case::AliasUnrelated);
                    let unrelated_monitor = matches!(case, Case::Unrelated | Case::AliasUnrelated);
                    let mut copy_debit = None;
                    let receiver_reductions = resident
                        .context
                        .residents
                        .with_stopped_peer_terms(&receiver, |process, _, _, _| process.reductions)
                        .unwrap()
                        .unwrap();
                    let accepted = if is_alias {
                        // Exercise the owning LocalAlias fallback directly,
                        // bypassing Dispatcher classification altogether.
                        resident.try_running_same_owner_alias_copy(
                            &mut containment,
                            &mut source,
                            route,
                            &alias,
                            false,
                            message,
                            task.interp.stack_words,
                            usize::MAX,
                            &mut 0,
                            &mut copy_debit,
                        )
                    } else {
                        resident.try_running_same_owner_send_copy(
                            &mut containment,
                            &mut source,
                            route,
                            false,
                            message,
                            &mut copy_debit,
                        )
                    }
                    .is_err();
                    let expected = !matches!(
                        case,
                        Case::OlderArrival | Case::CopyCapacity | Case::AliasMatching
                    );
                    assert_eq!(accepted, expected, "{case:?}");
                    assert!(containment.terminal.holder_drop_panic.is_none());
                    source.with_term_ref(message, |_| ()).unwrap();
                    assert_eq!(
                        resident
                            .process()
                            .rare_opt()
                            .unwrap()
                            .pending_local_monitor
                            .as_ref(),
                        if expected && !unrelated_monitor {
                            None
                        } else {
                            Some(&reference)
                        },
                        "the original marker follows complete acceptance: {case:?}"
                    );
                    resident
                        .context
                        .residents
                        .with_stopped_peer_terms(&receiver, |process, _, _, _| {
                            assert_eq!(
                                process.inbox.message_len(),
                                usize::from(expected),
                                "{case:?}"
                            );
                            let installed = process
                                .rare_opt()
                                .and_then(|rare| rare.monitors_in.get(&reference));
                            assert_eq!(
                                installed,
                                (expected && !unrelated_monitor).then_some(&sender),
                                "a refused copy cannot publish its MONITOR: {case:?}"
                            );
                            let installed_name = process
                                .rare_opt()
                                .and_then(|rare| rare.name_monitors_in.get(&reference));
                            assert_eq!(installed_name, matches!(case, Case::Name).then_some(&name));
                            assert!(
                                !process.has_pending_signals(),
                                "quiet copies publish directly, while matching alias misses retain their source: {case:?}"
                            );
                            assert_eq!(
                                process.has_staged_arrival(),
                                matches!(case, Case::OlderArrival),
                                "a matching miss cannot stage an unprefixed message: {case:?}"
                            );
                            if matches!(case, Case::AliasUnrelated) {
                                assert_eq!(
                                    process.reductions,
                                    receiver_reductions + 1,
                                    "direct alias conversion settles its receiver fold charge"
                                );
                                assert_eq!(
                                    process.take_signal_count_reductions(),
                                    None,
                                    "a quiescent receiver retains no uncharged alias work"
                                );
                            }
                        })
                        .unwrap()
                        .unwrap();
                },
                |_, _, _| {},
            )
            .unwrap()
            .unwrap();
        assert!(driven.prepared_terminal.is_none());
    }
}

#[cfg(feature = "beam")]
#[test]
fn accepted_stopped_send_panic_keeps_one_message_and_wakes_receiver() {
    for is_alias in [false, true] {
        std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "selected_send_destinations",
            ))
            .unwrap();
            let module = dreamvm_ir::lower(
                &beam,
                scheduler.arc_environment().bifs.bif_table.as_ref(),
            )
            .unwrap();
            let module = scheduler.activate_portable_module(Arc::new(module)).unwrap();
            let entry = crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_one").unwrap(),
                args: Vec::new(),
            };
            let receiver = scheduler.spawn_activated_module(
                Arc::clone(&module),
                entry,
                SpawnOpts::default(),
            );
            let mut waiting = false;
            for _ in 0..32 {
                if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &receiver)
                {
                    waiting = true;
                    break;
                }
            }
            assert!(waiting, "the receiver must be parked before publication");
            let sender = scheduler.spawn_activated_module(
                module,
                crate::EntryPoint {
                    function: scheduler.atom_table().intern("receive_one").unwrap(),
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            );
            let alias = scheduler.kernel.state.mint_ref();
            if is_alias {
                assert!(scheduler.kernel.state.insert_alias(alias.clone(), receiver.clone()));
            }
            let address = scheduler.kernel.residents.observe(&sender).unwrap().unwrap();
            let limit = std::sync::atomic::AtomicU64::new(0);
            let driven = scheduler
                .kernel
                .drive_selected_beam(
                    None,
                    usize::MAX,
                    Some((&sender, address)),
                    false,
                    &Cell::new(true),
                    &limit,
                    None,
                    |scope| {
                        let (_, mut source, mut resident, _) = scope.into_parts();
                        let message = source.nil();
                        let route = resident
                            .context
                            .state
                            .prepare_resident_delivery_route(&receiver)
                            .unwrap()
                            .unwrap();
                        let mut containment = resident
                            .prepare_running_process_bif_postpublication_containment()
                            .unwrap();
                        let mut debit = None;
                        super::send::panic_after_next_direct_send_publication();
                        let outcome = if is_alias {
                            resident.try_running_same_owner_alias_copy(
                                &mut containment, &mut source, route, &alias, false,
                                message, 0, usize::MAX, &mut 0, &mut debit,
                            )
                        } else {
                            resident.try_running_same_owner_send_copy(
                                &mut containment, &mut source, route, false,
                                message, &mut debit,
                            )
                        };
                        assert!(outcome.is_err(), "accepted send cannot return for replay");
                        if is_alias {
                            assert_eq!(resident.context.state.resolve_alias(&alias), Some(receiver.clone()),
                                "an explicit alias remains active after its accepted message");
                        }
                        assert!(containment.terminal.holder_drop_panic.is_some());
                        assert!(debit.is_some());
                        resident
                            .context
                            .residents
                            .with_stopped_peer_terms(&receiver, |process, _, _, _| {
                                assert_eq!(process.inbox.message_len(), 1);
                            })
                            .unwrap()
                            .unwrap();
                    },
                    |_, _, _| {},
                )
                .unwrap()
                .unwrap();
            assert!(driven.prepared_terminal.is_none());
            assert!(
                scheduler
                    .kernel
                    .residents
                    .has_pending(PendingResidentKind::Action)
            );
            #[cfg(feature = "test-observability")]
            {
                let before = scheduler.kernel.with_resident(&receiver, |p| p.reductions).unwrap();
                let metrics = Arc::clone(&scheduler.env.vm_registries.runtime_metrics);
                let total = metrics.reductions_total();
                // Drive the actual retained Action, without creating a Service
                // or running a receiver opcode to hide its missing receipt.
                for _ in 0..2 {
                    scheduler.test_drain_resident_actions_and_services();
                    let expected = u64::from(is_alias);
                    assert_eq!(metrics.reductions_total(), total + expected);
                    scheduler.kernel.with_resident_mut(&receiver, |process| {
                        assert_eq!(process.reductions, before + expected);
                        assert_eq!(process.take_signal_count_reductions(), None);
                    }).unwrap();
                }
            }
            let mut received = false;
            for _ in 0..128 {
                match scheduler.run_one() {
                    crate::RunResult::Exited(pid, _, value) if pid == receiver => {
                        assert_eq!(dreamvm_etf::owned_to_etf(value).unwrap(), erly_etf::Term::Nil);
                        received = true;
                        break;
                    }
                    crate::RunResult::Exception(pid, error) if pid == receiver => {
                        panic!("receiver failed: {error:?}");
                    }
                    _ => {}
                }
            }
            assert!(received, "the original Action wakes the parked receiver");
        })
        .unwrap()
        .join()
        .unwrap();
    }
}

#[cfg(feature = "beam")]
#[test]
fn decided_spawn_quota_refusal_survives_storage_retry_and_quota_release() {
    let Some(erlc) = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()
        .and_then(|otp| otp.executable("erlc").ok())
    else {
        eprintln!("skipping: pinned OTP erlc not installed");
        return;
    };
    let directory = std::env::temp_dir().join(format!(
        "dreamvm-spawn-quota-retry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let source = directory.join("spawn_quota_retry.erl");
    std::fs::write(&source, "-module(spawn_quota_retry).\n-export([run/0, child/0]).\nrun() -> try spawn(?MODULE, child, []) of _ -> wrongly_spawned catch error:system_limit -> system_limit end.\nchild() -> receive stop -> ok end.\n").unwrap();
    assert!(
        std::process::Command::new(erlc)
            .arg("-o")
            .arg(&directory)
            .arg(&source)
            .status()
            .unwrap()
            .success()
    );
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    {
        let beam =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang")).unwrap();
        let module =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
    }
    let bytes = std::fs::read(directory.join("spawn_quota_retry.beam")).unwrap();
    let beam = dreamvm_loader::parse_beam(&bytes).unwrap();
    let module =
        dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(scheduler.atom_table().intern("run").unwrap(), &[])
        .unwrap();
    let baseline = scheduler.test_resident_count();
    let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    let full = scheduler.test_resident_count();
    assert_eq!(full, baseline + 1);
    scheduler.set_max_processes(full as u32);
    REJECT_NEXT_SPAWN_LIMIT_ARGUMENT_STORAGE.with(|reject| reject.set(true));
    let mut refused = None;
    for _ in 0..400 {
        match scheduler.run_one() {
            crate::RunResult::Exception(target, failure) if target == pid => {
                panic!("quota refusal must remain catchable: {failure:?}")
            }
            crate::RunResult::Exited(target, _, _) if target == pid => {
                panic!("exception storage must refuse before completion")
            }
            _ => {}
        }
        refused = scheduler
            .kernel
            .with_beam_task(&pid, |task| {
                match task.pending_resident_materialization.as_ref() {
                    Some(crate::task::PendingResidentMaterialization::LocalSpawn(pending))
                        if matches!(
                            pending.phase,
                            crate::task::PendingResidentLocalSpawnPhase::QuotaRefused
                        ) =>
                    {
                        Some((
                            task.interp.ip,
                            pending
                                .call
                                .as_ref()
                                .expect("original call retained through allocation refusal")
                                .bif()
                                .slot(),
                        ))
                    }
                    _ => None,
                }
            })
            .flatten();
        if refused.is_some() {
            break;
        }
    }
    assert!(
        refused.is_some(),
        "real quota decision must retain its refused exception builder"
    );
    assert!(
        !REJECT_NEXT_SPAWN_LIMIT_ARGUMENT_STORAGE.with(Cell::get),
        "actual exception argument reservation consumed its storage refusal"
    );
    assert_eq!(scheduler.test_resident_count(), full);
    assert!(scheduler.kernel.resident_pid(&pid).is_some());
    // Reopening quota must not turn this original decided refusal into birth.
    scheduler.set_max_processes(full as u32 + 1);
    let mut result = None;
    for _ in 0..400 {
        assert!(
            scheduler.test_resident_count() <= full,
            "decided refusal never admits a child after quota release"
        );
        match scheduler.run_one() {
            crate::RunResult::Exited(target, _, value) if target == pid => {
                result = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                break;
            }
            crate::RunResult::Exception(target, failure) if target == pid => {
                panic!("retained refusal must reach real catch handler: {failure:?}")
            }
            _ => {}
        }
    }
    assert!(
        matches!(result, Some(erly_etf::Term::Atom(ref atom)) if atom.as_str() == "system_limit")
    );
    assert_eq!(scheduler.test_resident_count(), baseline);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(feature = "beam")]
#[test]
fn real_beam_body_flight_crosses_thread_and_preserves_pending_source_rollback() {
    fn assert_request_group(
        task: &crate::Task,
        retained_kind: u8,
        original_pointer: Option<usize>,
    ) {
        if retained_kind == 0 {
            return;
        }
        let group = task
            .pending_process_requests
            .as_ref()
            .expect("the original request source remains in its home");
        if let Some(original_pointer) = original_pointer {
            assert_eq!(
                group.as_ptr() as usize,
                original_pointer,
                "owner transfer moves the original lazy holder without rebuilding its source"
            );
        }
    }
    for (target_accepts, refuse_heap, retained_kind) in [
        (false, false, 0_u8),
        (true, false, 0),
        (true, true, 0),
        (false, false, 1),
        (true, false, 1),
        (true, true, 1),
    ] {
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        scheduler.kernel.claim_resident_home().unwrap();
        // The real worker transfer uses scheduler-set routes, whereas this
        // standalone constructor leaves sibling routing disabled.
        let routes = scheduler
            .kernel
            .state
            .pid_directory_handle()
            .enable_inbox_routes();
        scheduler.kernel.state.install_inbox_directory(routes);
        scheduler.publish_initial_resident_routes(0);
        let environment = scheduler.arc_environment();
        let target_lease = environment.acquire_scheduler_term_lease().unwrap();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "fairness_spawn_burst",
        ))
        .unwrap();
        let portable = dreamvm_ir::lower(&beam, environment.bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(portable))
            .unwrap();
        let entry = scheduler
            .prepare_selected_direct_entry(scheduler.atom_table().intern("child").unwrap(), &[])
            .unwrap();
        let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
        let kernel = &mut scheduler.kernel;
        let directory = kernel.state.pid_directory_handle();
        let route = directory.resolve_route(&pid).unwrap();
        let retry = kernel
            .residents
            .prepare_pending_pid(&pid, crate::resident_store::PendingResidentKind::OwnerExit)
            .unwrap();
        let original_address = retry.address();
        if retained_kind != 0 {
            let request = dreamvm_nif::EncodeRecipe::try_from_owned(31_i64)
                .unwrap_or_else(|_| panic!("the original request recipe"));
            kernel
                .start_fiber_requests(
                    &pid,
                    vec![
                        dreamvm_messaging::Dest::Pid(pid.clone()),
                        dreamvm_messaging::Dest::Pid(pid.clone()),
                    ],
                    request,
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(60)),
                    true,
                )
                .unwrap();
        }
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        let (original_ip, original_servers) = lease
            .with_active_beam(|scope| {
                let (task, _, _, resident) = scope.into_parts();
                let ip = task.interp.ip;
                task.pending_resident_materialization.try_admit().unwrap();
                if retained_kind == 0 {
                    let terminal = prepare_active_resident_terminal(
                        &resident,
                        &kernel.host_attachments,
                        &kernel.fibers,
                    )
                    .unwrap();
                    let ip = task.interp.ip;
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::PortHome(
                            crate::port_home_operation::PendingResidentPortHome {
                                port: kernel.state.identity_domain().mint_port(1).unwrap(),
                                home: 0,
                                request: None,
                                bang: Some(crate::port_home_operation::PortHomeBangCaller {
                                    request: None,
                                    containment: Some(PreparedRunningProcessBifContainment {
                                        retry,
                                        terminal,
                                    }),
                                    sources: [None, None],
                                    resume_ip: ip,
                                }),
                                phase: crate::port_home_operation::PortHomePhase::Withdrawn,
                                link_trace: None,
                                link: None,
                                demonitor_ack: None,
                            },
                        ),
                    ));

                    (ip, None)
                } else {
                    let group = task
                        .pending_process_requests
                        .as_ref()
                        .expect("the complete source was admitted before transfer");
                    (ip, Some(group.as_ptr() as usize))
                }
            })
            .unwrap();
        lease.finish_parked();
        let storage = kernel
            .residents
            .prepare_migration_body_owner_storage(&pid, kernel.state.term_domain_lease())
            .unwrap_or_else(|error| panic!("source preadmission: {error:?}"));
        let fence = route
            .open_arrival_ingress()
            .unwrap()
            .prepare_owner_transfer(None)
            .unwrap();
        let (source, body) = kernel.residents.withdraw_migration(&pid).unwrap();
        let origin = kernel
            .residents
            .prepare_migration_pending_origin(&source)
            .unwrap();
        let membership = source.membership();
        let (mut flight, inverse) = kernel
            .residents
            .prepare_migration_body_owner_transfer(
                &source,
                body,
                storage,
                kernel.state.term_domain_lease(),
                |parts, admission| {
                    admit_beam_owner_transfer_inventory(
                        &kernel.state,
                        &kernel.host_attachments,
                        &kernel.fibers,
                        parts,
                        admission,
                    )
                },
            )
            .unwrap_or_else(|(error, _, _)| panic!("canonical whole inventory: {error:?}"));
        let migration = directory
            .begin_owner_migration(flight.generation_claim_mut(), &pid, 1, fence)
            .unwrap_or_else(|_| panic!("exact original ingress fence"));
        let domain = kernel.state.identity_domain().clone();
        let target_pid = pid.clone();
        let (result_tx, result_rx) = std::sync::mpsc::sync_channel(1);
        let (finish_tx, finish_rx) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let mut target =
                ResidentStore::new(domain, directory, if target_accepts { 1 } else { 2 });
            target.claim_current_thread().unwrap();
            let mut migration = migration;
            let activation = migration.prepare_activation().unwrap();
            let mut seat =
                match target.prepare_migration_flight_seat(&activation, &flight, membership) {
                    Ok(seat) => seat,
                    Err(error) => {
                        assert!(matches!(error, ResidentSeatError::AdmissionMismatch));
                        drop(activation);
                        result_tx
                            .send(Err((flight, migration)))
                            .unwrap_or_else(|_| panic!("source retains refusal"));
                        return;
                    }
                };
            if refuse_heap {
                // A real foreign runtime lease refuses after target seating
                // and pending-ticket preflight, preserving the whole flight.
                let foreign = claimed_kernel();
                let (error, custody) = match flight.restore_owner_transfer(
                    foreign.state.term_domain_lease(),
                    &mut seat,
                    &origin,
                ) {
                    Ok(_) => panic!("a foreign runtime cannot install the original heap"),
                    Err(refusal) => refusal,
                };
                assert!(matches!(
                    error,
                    crate::resident_store::ResidentBodyOwnerRestoreError::Heap(
                        dreamvm_gc::ProcessHeapOwnerTransferFailure::TermDomain(_)
                    )
                ));
                let flight = custody
                    .into_original_transfer(&target_lease)
                    .unwrap_or_else(|(error, _)| {
                        panic!("restore refusal retains original custody: {error:?}")
                    });
                drop(seat);
                drop(activation);
                result_tx
                    .send(Err((flight, migration)))
                    .unwrap_or_else(|_| panic!("source receives original restore refusal"));
                return;
            }
            let body = flight
                .restore_owner_transfer(&target_lease, &mut seat, &origin)
                .unwrap_or_else(|(error, _)| panic!("all target holders admitted: {error:?}"));
            let ack = seat
                .publish(body, activation)
                .unwrap_or_else(|_| panic!("actual target body installation"));
            let address = ack.address();
            target
                .finish_installed_arrival_claim(address, &mut migration)
                .unwrap();
            let mut lease = target.lease_pid(&target_pid).unwrap().unwrap();
            lease
                .with_active_beam(|scope| {
                    let (task, _, _, _) = scope.into_parts();
                    assert_eq!(task.pid, target_pid);
                    assert_eq!(task.interp.ip, original_ip);
                    let mut tickets = Vec::new();
                    task.apply_pending_reservations(&mut |ticket| tickets.push(ticket.address()));
                    if retained_kind == 0 {
                        assert_eq!(tickets, vec![address]);
                        assert_ne!(address, original_address);
                    } else {
                        assert!(tickets.is_empty());
                    }
                    assert_request_group(task, retained_kind, original_servers);
                })
                .unwrap();
            lease.finish_parked();
            result_tx
                .send(Ok((ack, migration)))
                .unwrap_or_else(|_| panic!("original source receives ACK"));
            finish_rx.recv().unwrap();
        });
        match result_rx.recv().unwrap() {
            Ok((ack, _migration)) => {
                assert!(target_accepts);
                kernel
                    .residents
                    .commit_migration(source, ack)
                    .unwrap_or_else(|_| panic!("exact source ACK"));
                drop(inverse);
                finish_tx.send(()).unwrap();
            }
            Err((flight, mut migration)) => {
                assert!(!target_accepts || refuse_heap);
                let restoration = migration.prepare_source_restoration().unwrap();
                let body = flight
                    .restore_owner_transfer_to_source(kernel.state.term_domain_lease(), inverse)
                    .unwrap_or_else(|(error, _, _)| {
                        panic!("original source inverse needs no allocation: {error:?}")
                    });
                let address = kernel
                    .residents
                    .restore_migration(source, body, &restoration)
                    .unwrap_or_else(|_| panic!("original source slot"));
                restoration.publish();
                kernel
                    .residents
                    .finish_installed_arrival_claim(address, &mut migration)
                    .unwrap();
                let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
                lease
                    .with_active_beam(|scope| {
                        let (task, _, _, _) = scope.into_parts();
                        assert_eq!(task.interp.ip, original_ip);
                        let mut tickets = Vec::new();
                        task.apply_pending_reservations(&mut |ticket| {
                            tickets.push(ticket.address())
                        });
                        if retained_kind == 0 {
                            assert_eq!(tickets, vec![original_address]);
                        } else {
                            assert!(tickets.is_empty());
                        }
                        assert_request_group(task, retained_kind, original_servers);
                    })
                    .unwrap();
                lease.finish_parked();
            }
        }
        worker.join().unwrap();
    }
}

#[cfg(feature = "beam")]
#[test]
fn selected_pending_work_overflow_retries_inventory_then_closes_with_exact_reason() {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let limit = dreamvm_process::PendingWorkLimit::new(17).expect("positive limit");
    assert!(matches!(
        kernel.select_pending_work_overflow_exit(
            &pid,
            dreamvm_process::PendingWorkKind::PendingMessages,
            limit,
        ),
        Ok(ResidentTerminalStart::Deferred)
    ));
    assert_eq!(kernel.pending_owner_exit_retry_len(), 1);

    FAIL_NEXT_PENDING_WORK_OVERFLOW_INVENTORY.with(|fail| fail.set(true));
    let first_due = kernel
        .pending_owner_exit_retry_deadline()
        .expect("the overflow exit retains one due entry");
    assert!(matches!(
        kernel.drive_due_pending_owner_exit(first_due),
        Some(PendingSelectedOwnerExitDrive::Reparked)
    ));
    assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
    assert!(kernel.resident_has_pending_owner_exit(&pid));

    let retry_due = kernel
        .pending_owner_exit_retry_deadline()
        .expect("inventory refusal preserves the exact retry");
    let prepared = match kernel.drive_due_pending_owner_exit(retry_due) {
        Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => prepared,
        Some(PendingSelectedOwnerExitDrive::Contained(_)) => {
            panic!("a successful rootless build does not require containment")
        }
        Some(PendingSelectedOwnerExitDrive::Deferred)
        | Some(PendingSelectedOwnerExitDrive::Reparked)
        | None => panic!("the released overflow reason becomes terminal-ready"),
    };
    assert_pending_messages_overflow_reason(prepared.reason(), 17);
    kernel.finish_prepared_selected_resident_terminal(prepared);
    assert!(!kernel.contains_resident(&pid));
    assert_eq!(kernel.pending_owner_exit_retry_len(), 0);
}

#[cfg(feature = "beam")]
#[test]
fn selected_self_exit_ack_reports_only_fatal_canonical_reasons() {
    fn settle(reason: OwnedTerm, trap_exit: bool) -> bool {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        kernel
            .with_resident_mut(&pid, |process| process.flags.trap_exit = trap_exit)
            .expect("the selected self-exit target remains resident");
        let generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the selected self-exit source has one generation");
        let (ack, reply) = ProcessEffectAck::channel();

        assert!(kernel.settle_selected_host_exit(pid.clone(), generation, pid, reason, Some(ack),));
        match reply
            .blocking_recv()
            .expect("the self-exit acknowledgement is delivered")
            .expect("the self-exit publication succeeds")
        {
            ProcessEffectOutcome::ExitAccepted { fatal_self } => fatal_self,
            other => panic!("expected an exit acknowledgement, got {other:?}"),
        }
    }

    assert!(
        settle(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("kill")),
            true,
        ),
        "kill is fatal even while trapping exits"
    );

    assert!(
        settle(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
            false,
        ),
        "a non-trapping self normal is terminal"
    );

    assert!(
        !settle(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown")),
            true,
        ),
        "a trapped self abnormal exit is delivered without unwinding its host"
    );
}

#[cfg(feature = "beam")]
struct TraceBlockedSelectedHost {
    pid: DreamPid,
    pending_message: Option<OwnedTerm>,
    callbacks: Arc<AtomicUsize>,
    exits: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
    retired_messages: Arc<AtomicUsize>,
}

#[cfg(feature = "beam")]
impl Drop for TraceBlockedSelectedHost {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        if self.pending_message.take().is_some() {
            self.retired_messages.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[cfg(feature = "beam")]
impl dreamvm_rust_process::DriveRustProcess for TraceBlockedSelectedHost {
    fn pid(&self) -> &DreamPid {
        &self.pid
    }

    fn type_name(&self) -> &'static str {
        "trace-blocked-selected-host"
    }

    fn drive(
        &mut self,
        _residents: &mut dreamvm_process::ResidentOps<'_, '_>,
    ) -> dreamvm_rust_process::DriveOutcome {
        self.callbacks.fetch_add(1, Ordering::SeqCst);
        let message = self
            .pending_message
            .take()
            .expect("the selected callback owns one retained message");
        drop(message);
        dreamvm_rust_process::DriveOutcome {
            messages: 1,
            detach_work_performed: 0,
            receive_trace: None,
            stop: dreamvm_rust_process::SelectedRustProcessDriveStop::MessageDispatched,
        }
    }

    fn has_pending_selected_message(&self) -> bool {
        self.pending_message.is_some()
    }

    fn exit_owned(&mut self, _reason: OwnedTerm) -> dreamvm_rust_process::ExitDisposition {
        self.exits.fetch_add(1, Ordering::SeqCst);
        dreamvm_rust_process::ExitDisposition::Immediate
    }

    fn is_closed(&self) -> bool {
        false
    }
}

#[cfg(feature = "beam")]
#[test]
fn accepted_owner_transfer_rings_exact_offer_and_reply_homes() {
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    let mut schedulers = crate::SchedulerSet::build_with_online(primary, 2, 2).into_schedulers();
    let source_bell = schedulers[1].scheduler_doorbell();
    let destination_bell = schedulers[0].scheduler_doorbell();
    schedulers[0].kernel.claim_resident_home().unwrap();
    let source = &mut schedulers[1];
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .unwrap();
    let portable =
        dreamvm_ir::lower(&beam, source.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = source.activate_portable_module(Arc::new(portable)).unwrap();
    let receiver = source.spawn_activated_module(
        module,
        crate::EntryPoint {
            function: source.atom_table().intern("receive_two").unwrap(),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    assert!(
        (0..32).any(
            |_| matches!(source.run_one(), crate::RunResult::Waiting(ref pid) if pid == &receiver)
        ),
        "the real BEAM receiver parks before movement"
    );
    source
        .kernel
        .with_resident_mut(&receiver, |process| process.set_scheduler_binding(1))
        .expect("the source still owns its seated receiver");
    assert_eq!(
        source
            .kernel
            .residents
            .binding_migration_destination(&receiver)
            .unwrap(),
        Some(0)
    );
    source
        .kernel
        .migration_home
        .as_mut()
        .expect("the source has its original migration home")
        .binding_nominations
        .push_back(receiver.clone());
    let _ = source_bell.take();
    let _ = destination_bell.take();
    let environment = source.arc_environment();
    source
        .kernel
        .service_offline_owner_transfers(true, &environment.halt_cell);
    assert!(
        destination_bell.has_pending(),
        "accepted offer rings its destination"
    );
    assert!(!source_bell.has_pending(), "offer does not ring its source");
    assert!(
        !schedulers[0]
            .kernel
            .migration_home
            .as_ref()
            .expect("destination keeps original transport")
            .receiver
            .is_empty(),
        "the destination queue owns the accepted offer"
    );

    let _ = destination_bell.take();
    let destination = &mut schedulers[0];
    let environment = destination.arc_environment();
    destination
        .kernel
        .service_offline_owner_transfers(false, &environment.halt_cell);
    assert!(source_bell.has_pending(), "accepted reply rings its source");
    assert!(
        !destination_bell.has_pending(),
        "reply does not ring its destination"
    );
    assert!(destination.kernel.contains_resident(&receiver));

    let _ = source_bell.take();
    let source = &mut schedulers[1];
    let environment = source.arc_environment();
    source
        .kernel
        .service_offline_owner_transfers(false, &environment.halt_cell);
    assert!(!source.kernel.contains_resident(&receiver));
    assert!(schedulers[0].kernel.contains_resident(&receiver));
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[test]
fn exhausted_owner_route_selects_terminal_before_withdrawal() {
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    let mut schedulers = crate::SchedulerSet::build_with_online(primary, 2, 2).into_schedulers();
    let destination_bell = schedulers[0].scheduler_doorbell();
    let scheduler = &mut schedulers[1];
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .unwrap();
    let portable =
        dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(portable))
        .unwrap();
    let pid = scheduler.spawn_activated_module(
        module,
        crate::EntryPoint {
            function: scheduler.atom_table().intern("receive_two").unwrap(),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    assert!(
        (0..32).any(
            |_| matches!(scheduler.run_one(), crate::RunResult::Waiting(ref seen) if seen == &pid)
        ),
        "the real BEAM receiver parks before its bound transfer"
    );
    let peer = scheduler.kernel.spawn_resident(SpawnOpts::default());
    assert!(
        scheduler
            .kernel
            .with_resident_ops(|ops| ops.link(&pid, &peer))
    );
    let directory = scheduler.kernel.state.pid_directory_handle();
    let admitted = directory.lifecycle_observation().admitted_processes();
    scheduler
        .kernel
        .residents
        .exhaust_route_epoch_for_test(&pid);
    scheduler
        .kernel
        .with_resident_mut(&pid, |process| process.set_scheduler_binding(1))
        .expect("the receiver remains resident");
    assert_eq!(
        scheduler
            .kernel
            .residents
            .binding_migration_destination(&pid)
            .unwrap(),
        Some(0)
    );
    scheduler
        .kernel
        .migration_home
        .as_mut()
        .expect("a scheduler set installs owner-transfer custody")
        .binding_nominations
        .push_back(pid.clone());
    let _ = destination_bell.take();
    let environment = scheduler.arc_environment();
    scheduler
        .kernel
        .service_offline_owner_transfers(true, &environment.halt_cell);
    assert!(
        !destination_bell.has_pending(),
        "pre-withdrawal refusal cannot announce an unpublished offer"
    );
    assert!(
        scheduler
            .kernel
            .migration_home
            .as_ref()
            .unwrap()
            .source
            .is_none(),
        "exhaustion cannot withdraw a body into a migration placeholder"
    );
    for _ in 0..64 {
        if !scheduler.kernel.contains_resident(&pid) {
            break;
        }
        drive_original_terminal(scheduler);
    }
    assert!(!scheduler.kernel.contains_resident(&pid));
    assert_eq!(
        directory.lifecycle_observation().admitted_processes(),
        admitted - 1,
        "the original terminal releases the exact +P admission"
    );
    assert!(directory.resolve_route(&pid).is_err());
    assert!(scheduler.kernel.contains_resident(&peer));
}

#[cfg(feature = "beam")]
#[test]
fn receive_trace_batch_settles_before_bound_owner_migration() {
    use dreamvm_trace::flags::TRACE_RECEIVE;
    use dreamvm_trace::registry::{
        SESSION_DEFAULT, SelectedTraceDestination, SelectedTraceeAssociation,
    };

    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    let mut schedulers = crate::SchedulerSet::build_with_online(primary, 2, 2).into_schedulers();
    let scheduler = &mut schedulers[1];
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .unwrap();
    let portable =
        dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(portable))
        .unwrap();
    let receiver = scheduler.spawn_activated_module(
        module,
        crate::EntryPoint {
            function: scheduler.atom_table().intern("receive_two").unwrap(),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let mut waiting = false;
    for _ in 0..32 {
        if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &receiver) {
            waiting = true;
            break;
        }
    }
    assert!(
        waiting,
        "the real BEAM receiver activates and parks before arrival"
    );
    let tracer = scheduler.kernel.spawn_resident(SpawnOpts::default());
    {
        let vm = scheduler.vm_registries();
        let mut sessions = vm.trace_write();
        let reservation = sessions
            .reserve_selected_tracee(SESSION_DEFAULT, 1)
            .unwrap();
        sessions
            .publish_selected_tracee(
                &reservation,
                receiver.clone(),
                dreamvm_trace::registry::SelectedTraceePublication::Set {
                    flags: TRACE_RECEIVE,
                    association: SelectedTraceeAssociation::Direct(
                        SelectedTraceDestination::Process(tracer.clone()),
                    ),
                },
            )
            .unwrap();
    }
    let kernel = &mut scheduler.kernel;
    kernel
        .publish_selected_mailbox_payload(
            &receiver,
            SelectedMailboxPayload::Owned(OwnedTerm::portable_small(73).unwrap()),
            dreamvm_process::InboxMessageTokenPurpose::Preserve,
            false,
            true,
            Some(dreamvm_resources::SelectedMessageFrom::Process(tracer)),
            None,
        )
        .unwrap()
        .unwrap();

    // Prepare the actual batch without publishing its trace destinations.
    // The original resident holder must retain this kernel-local cursor.
    let term_lease = kernel.state.term_domain_lease();
    let mut lease = kernel.residents.lease_pid(&receiver).unwrap().unwrap();
    let mut detach_retirement = None;
    let batch = lease
        .with_active_beam(|scope| {
            let (_, mut heap_scope, _, mut resident) = scope.into_parts();
            prepare_selected_receive_trace_batch(
                &kernel.state,
                resident.process_mut(),
                &mut heap_scope,
                term_lease,
                None,
                None,
                None,
                &mut detach_retirement,
            )
        })
        .unwrap();
    let SelectedReceiveTracePreparation::Ready(batch) = batch else {
        panic!("the actual receive batch is prepared before migration");
    };
    lease.restore_origin().unwrap();
    if let Some(cancellation) = detach_retirement {
        assert!(cancellation.retire().is_ok());
    }
    assert!(
        kernel
            .pending_selected_receive_traces
            .insert(receiver.clone(), batch)
            .is_none()
    );
    assert!(kernel.residents.migration_candidate().is_err());
    kernel.with_resident_mut(&receiver, |process| process.set_scheduler_binding(1));
    assert!(
        kernel
            .residents
            .binding_migration_destination(&receiver)
            .is_err()
    );
    assert!(kernel.residents.withdraw_migration(&receiver).is_err());

    // Evacuation must retain the original local service frontier even
    // after its physical home stops admitting ordinary BEAM slices.
    kernel.with_resident_mut(&receiver, |process| process.set_scheduler_binding(0));
    let transitions = Arc::clone(kernel.online_transitions.as_ref().unwrap());
    let (request, mut completion) = transitions.prepare(1, &kernel.state, &receiver).unwrap();
    request.publish();
    let environment = scheduler.arc_environment();
    scheduler
        .kernel
        .service_offline_owner_transfers(true, &environment.halt_cell);
    assert!(
        transitions.home_request(1).is_some(),
        "the old home cannot acknowledge its retained receive transaction"
    );
    assert!(completion.poll().unwrap().is_none());
    scheduler
        .kernel
        .residents
        .nominate_pending_service(&receiver, 0, 0)
        .unwrap();
    assert!(!scheduler.is_online());
    // Observe settlement before the full driver can advance evacuation.
    scheduler.drive_context().drive_rust_hosts_for_bench();
    let kernel = &mut scheduler.kernel;
    kernel.with_resident_mut(&receiver, |process| process.set_scheduler_binding(1));
    assert!(
        !kernel
            .pending_selected_receive_traces
            .contains_key(&receiver)
    );
    assert_eq!(
        kernel.with_resident(&receiver, |process| process
            .has_selected_receive_trace_holder()),
        Some(false)
    );
    assert_eq!(
        kernel
            .residents
            .binding_migration_destination(&receiver)
            .unwrap(),
        Some(0)
    );
    let (source, body) = kernel.residents.withdraw_migration(&receiver).unwrap();
    kernel
        .residents
        .abort_prepared_migration(source, body)
        .unwrap_or_else(|_| panic!("the exact original body restores after qualification"));
}

#[cfg(feature = "beam")]
#[test]
fn rust_host_small_dispatch_does_not_collect_an_unpressured_heap() {
    for binary_pressure in [false, true] {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .unwrap();
        let callbacks = Arc::new(AtomicUsize::new(0));
        let ignored = Arc::new(AtomicUsize::new(0));
        let prepared = kernel
            .host_attachments
            .prepare_active(
                Box::new(TraceBlockedSelectedHost {
                    pid: pid.clone(),
                    pending_message: Some(OwnedTerm::portable_small(42).unwrap()),
                    callbacks: callbacks.clone(),
                    exits: ignored.clone(),
                    drops: ignored.clone(),
                    retired_messages: ignored,
                }),
                directory,
            )
            .unwrap();
        let key = kernel.host_attachments.install_prepared_active(prepared);
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        if binary_pressure {
            let term_lease = kernel.state.term_domain_lease();
            lease.with_exact_resident(|resident, mut heap| {
                assert_eq!(resident.process().execution_root_counts().total(), 0);
                let plan =
                    PreparedTermBuildPlan::build(0, |builder, _| {
                        let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(
                            vec![0x5a; 512 * 1024],
                        ))?;
                        builder.select_result(binary)
                    })
                    .unwrap();
                let (unrooted, _, _, incident) = heap
                    .prepare_term_build(
                        term_lease,
                        plan,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .unwrap(),
                        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                            unreachable!()
                        },
                        |_| {
                            Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(
                                0,
                            ))
                        },
                    )
                    .unwrap()
                    .build()
                    .unwrap()
                    .into_parts();
                assert!(!incident);
                drop(unrooted);
                assert!(heap.is_bin_vheap_full());
                assert!(!heap.collect_live_binary_process_info().is_empty());
            });
        }
        lease.finish_parked();
        let before = kernel.gc_accounting.totals();
        let (progressed, exits, _) = kernel.drive_rust_host_with(&pid, |_, _, _| {});
        assert!(progressed);
        assert!(exits.is_empty());
        assert_eq!(callbacks.load(Ordering::SeqCst), 1);
        if binary_pressure {
            assert_eq!(
                kernel.gc_accounting.totals().0,
                before.0 + 1,
                "dead binary credit requests collection after dispatch"
            );
            let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
            lease.with_exact_resident(|_, heap| {
                assert_eq!(heap.observation().bin_vheap, 0);
                assert!(heap.collect_live_binary_process_info().is_empty());
            });
            lease.restore_origin().unwrap();
        } else {
            assert_eq!(
                kernel.gc_accounting.totals(),
                before,
                "a dispatched inline message does not require a full collection"
            );
        }
        assert_eq!(
            kernel.with_resident(&pid, |process| process.flags.gc_request),
            Some(None)
        );
    }
}

#[cfg(feature = "beam")]
#[test]
fn selected_native_receive_trace_settles_before_next_arrival() {
    use dreamvm_trace::flags::TRACE_RECEIVE;
    use dreamvm_trace::registry::{
        SESSION_DEFAULT, SelectedTraceDestination, SelectedTraceeAssociation,
    };

    let spawn_defaults = Arc::new(SpawnDefaultsStore::new());
    let atom_table = Arc::new(AtomTable::default());
    let state = ProcessState::new_with_runtime_limits(
        Arc::clone(&atom_table),
        Arc::clone(&spawn_defaults),
        Arc::new(PendingWorkDefaultsStore::with_limits(
            PendingWorkLimits::new(),
        )),
        ProcessLimit::default(),
    );
    let mut kernel = ProcessKernel::from_state(atom_table, state, 0);
    kernel
        .claim_resident_home()
        .expect("the test owns its final Home");
    let taskless = kernel.spawn_resident(SpawnOpts::default());
    let host = kernel.spawn_resident(SpawnOpts::default());
    let tracer = kernel.spawn_resident(SpawnOpts::default());
    let directory = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&host)
        .expect("the host keeps its exact directory generation");
    let count = Arc::new(AtomicUsize::new(0));
    let prepared = kernel
        .host_attachments
        .prepare_active(
            Box::new(TraceBlockedSelectedHost {
                pid: host.clone(),
                pending_message: None,
                callbacks: Arc::clone(&count),
                exits: Arc::clone(&count),
                drops: Arc::clone(&count),
                retired_messages: Arc::clone(&count),
            }),
            directory,
        )
        .expect("the test host attachment reserves");
    let key = kernel.host_attachments.install_prepared_active(prepared);
    let mut lease = kernel
        .residents
        .lease_pid(&host)
        .expect("the test Store remains coherent")
        .expect("the host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();

    let vm = Arc::new(
        dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
            spawn_defaults,
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            kernel.state.identity_domain().clone(),
        )
        .expect("qualified original test VM clock"),
    );
    {
        let mut sessions = vm.trace_write();
        for target in [&taskless, &host] {
            let reservation = sessions
                .reserve_selected_tracee(SESSION_DEFAULT, 1)
                .expect("test membership reserves");
            sessions
                .publish_selected_tracee(
                    &reservation,
                    target.clone(),
                    dreamvm_trace::registry::SelectedTraceePublication::Set {
                        flags: TRACE_RECEIVE,
                        association: SelectedTraceeAssociation::Direct(
                            SelectedTraceDestination::Process(tracer.clone()),
                        ),
                    },
                )
                .expect("test membership publishes");
        }
    }
    kernel.set_vm_registries(vm);

    for (target, value) in [(&taskless, 73), (&host, 74)] {
        kernel
            .publish_selected_mailbox_payload(
                target,
                SelectedMailboxPayload::Owned(OwnedTerm::portable_small(value).unwrap()),
                dreamvm_process::InboxMessageTokenPurpose::Preserve,
                false,
                true,
                Some(dreamvm_resources::SelectedMessageFrom::Process(
                    tracer.clone(),
                )),
                None,
            )
            .expect("native destination publishes the source message")
            .expect("native destination remains live");
        assert_eq!(
            kernel.with_resident(target, |process| process.inbox.message_len()),
            Some(1),
            "a receive event starts after its source is visible"
        );
        assert_eq!(
            kernel.with_resident(target, |process| process
                .has_selected_receive_trace_holder()),
            Some(true),
        );
        assert!(matches!(
            kernel.service_selected_receive_trace(target, None, None, None),
            SelectedReceiveTraceService::Completed
        ));
        assert_eq!(
            kernel.with_resident(target, |process| process
                .has_selected_receive_trace_holder()),
            Some(false),
        );
    }
    assert_eq!(
        kernel.with_resident(&tracer, |process| process.inbox.message_len()),
        Some(0),
        "trace events remain staged until their destination owner drains"
    );
    assert!(matches!(
        kernel.drain_selected_resident_staging(&tracer, None),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    assert_eq!(
        kernel.with_resident(&tracer, |process| process.inbox.message_len()),
        Some(2),
        "taskless and RustHost arrivals each publish one receive event"
    );
}

#[cfg(feature = "beam")]
#[test]
fn exact_slot_restoration_finishes_before_offline_binding_suspends() {
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs)
        .expect("qualified test VM clock");
    let mut schedulers = crate::SchedulerSet::build_with_online(primary, 2, 2).into_schedulers();
    let scheduler = &mut schedulers[1];
    let environment = scheduler.arc_environment();
    let beam =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fairness_spawn_burst"))
            .expect("parse committed spin fixture");
    let module =
        dreamvm_ir::lower(&beam, environment.bifs.bif_table.as_ref()).expect("lower spin fixture");
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate spin fixture");
    let function = scheduler.atom_table().intern("child").unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(function, &[])
        .expect("prepare bound spin entry");
    let pid = scheduler.spawn_activated_module(
        module,
        entry,
        SpawnOpts {
            scheduler_binding: core::num::NonZeroUsize::new(2),
            ..SpawnOpts::default()
        },
    );
    scheduler
        .kernel
        .drive_next_beam_slot(
            2,
            &Cell::new(true),
            &environment.dist_buf_busy_limit,
            None,
            |_scope| (),
            |_, _, _| {},
        )
        .expect("withdraw the original slot for cleanup")
        .expect("the online bound resident is eligible");
    let address = scheduler.kernel.residents.observe(&pid).unwrap().unwrap();
    let restored = scheduler
        .kernel
        .drive_same_beam_slot(
            1,
            &pid,
            address,
            &Cell::new(true),
            &environment.dist_buf_busy_limit,
            None,
            |_scope| true,
            |_, _, _| {},
        )
        .expect("restore exact open slot")
        .expect("offline binding cannot erase open settlement");
    assert!(restored.value);
    let next = scheduler
        .kernel
        .drive_next_beam_slot(
            1,
            &Cell::new(false),
            &environment.dist_buf_busy_limit,
            None,
            |_scope| panic!("an offline binding cannot start another slot"),
            |_, _, _| {},
        )
        .expect("retain suspended bound queue membership");
    assert!(next.is_none());
    environment
        .vm_registries
        .online_schedulers
        .store(1, Ordering::Relaxed);
    assert!(!scheduler.has_runnable_work());
    assert!(matches!(scheduler.run_one(), crate::RunResult::Drained));
}

#[cfg(feature = "beam")]
#[test]
fn selected_active_halt_scope_panic_closes_before_resuming_original_incident() {
    let outcome = std::thread::Builder::new()
        .name("active-halt-unwind".into())
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
            ).expect("qualified test VM clock");
            let environment = scheduler.arc_environment();
            let beam = dreamvm_loader::parse_beam(
                dreamvm_test_fixtures::fixture_bytes("arith"),
            ).expect("parse committed arithmetic fixture");
            let module = dreamvm_ir::lower(&beam, environment.bifs.bif_table.as_ref())
                .expect("lower arithmetic fixture");
            let module = scheduler.activate_portable_module(Arc::new(module))
                .expect("activate arithmetic fixture");
            let function = scheduler.atom_table().intern("add").unwrap();
            let entry = scheduler.prepare_selected_direct_entry(
                function,
                &[erly_etf::Term::SmallInteger(1), erly_etf::Term::SmallInteger(2)],
            ).expect("prepare selected arithmetic arguments");
            let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
            // Activate the genuine Task without executing its entry producer.
            reject_next_terminal_cleanup_allocation_for_test();
            assert!(matches!(scheduler.run_one(), crate::RunResult::Yielded(ref target) if target == &pid));
            let directory = scheduler.kernel.state.pid_directory_handle();
            assert!(directory.directory_generation(&pid).is_some());
            let cleaned = Cell::new(false);
            let original = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = scheduler.kernel.drive_next_beam_slot(
                    usize::MAX,
                    &Cell::new(false),
                    &environment.dist_buf_busy_limit,
                    None,
                    |scope| {
                        let (_task, _heap, mut active, _) = scope.into_parts();
                        active.remove_halted().expect("select transient Halt");
                        std::panic::panic_any("active Halt scope incident");
                    },
                    |kernel, target, _halt| {
                        assert_eq!(target, &pid);
                        assert!(!cleaned.replace(true), "halt cleanup runs once");
                        let lease = kernel.residents.lease_pid(target).unwrap().expect(
                            "cleanup borrows the restored seat before physical close",
                        );
                        assert_eq!(lease.address().directory_generation(), directory.directory_generation(target).unwrap());
                        lease.finish_parked();
                        std::panic::panic_any("postlease Halt cleanup incident");
                    },
                );
            })).expect_err("selected Halt resumes the original scope incident");
            assert_eq!(original.downcast_ref::<&str>(), Some(&"active Halt scope incident"));
            assert!(cleaned.get());
            assert!(directory.directory_generation(&pid).is_none());
            assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
            assert!(scheduler.kernel.resident_pid(&pid).is_none());
        })
        .expect("spawn canonical interpreter stack")
        .join();
    if let Err(incident) = outcome {
        std::panic::resume_unwind(incident);
    }
}

#[cfg(feature = "beam")]
#[test]
fn terminal_cleanup_refusal_retains_inputs_until_once_only_close() {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts {
        pending_work_limits: dreamvm_process::PendingWorkLimits::new()
            .with_pending_messages(dreamvm_process::PendingWorkLimit::new(1).unwrap()),
        ..SpawnOpts::default()
    });
    assert_eq!(kernel.pending_work_limited_pids(), vec![pid.clone()]);
    let directory = kernel.state().pid_directory_handle();
    let generation = directory.directory_generation(&pid).unwrap();
    let callbacks = Arc::new(AtomicUsize::new(0));
    let exits = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let attachment = kernel
        .host_attachments
        .prepare_active(
            Box::new(TraceBlockedSelectedHost {
                pid: pid.clone(),
                pending_message: None,
                callbacks: Arc::clone(&callbacks),
                exits: Arc::clone(&exits),
                drops: Arc::clone(&drops),
                retired_messages: Arc::new(AtomicUsize::new(0)),
            }),
            generation,
        )
        .unwrap();
    let key = kernel.host_attachments.install_prepared_active(attachment);
    let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();

    REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.set(true));
    assert!(matches!(
        kernel.select_resident_exit(&pid, ExitReason::Normal),
        Ok(ResidentTerminalStart::Deferred)
    ));
    assert!(kernel.residents.pending_owner_exit_is_admission(&pid));
    assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert_eq!(directory.directory_generation(&pid), Some(generation));

    REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.set(true));
    let due = kernel.pending_owner_exit_retry_deadline().unwrap();
    assert!(matches!(
        kernel.drive_due_pending_owner_exit(due),
        Some(PendingSelectedOwnerExitDrive::Reparked)
    ));
    assert!(kernel.residents.pending_owner_exit_is_admission(&pid));
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert_eq!(kernel.pending_owner_exit_retry_len(), 1);

    let mut prepared = None;
    for _ in 0..8 {
        let due = kernel.pending_owner_exit_retry_deadline().unwrap();
        match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                prepared = Some(terminal);
                break;
            }
            Some(PendingSelectedOwnerExitDrive::Reparked) => {}
            _ => panic!("the retained normal terminal must complete normally"),
        }
    }
    let prepared = prepared.expect("bounded terminal admission and fanout complete");
    assert_eq!(exits.load(Ordering::SeqCst), 1);
    assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    let retry_due = dreamvm_timer::now_ms();
    kernel.park_prepared_selected_owner_exit_retry(prepared, 0, retry_due);
    assert!(
        !kernel.resident_pids().contains(&pid),
        "a qualified retained closing seat is absent from live idle enumeration"
    );
    assert!(
        kernel.pending_work_limited_pids().is_empty(),
        "a retained close is absent from pending-work limit enforcement"
    );
    kernel.residents.visit_any_process(&pid, &mut |process| {
        assert!(
            process.is_none(),
            "closing authority does not grant an idle live read"
        );
    });
    assert!(
        kernel
            .residents
            .process_heap_observation(&pid)
            .unwrap()
            .is_none()
    );
    assert!(
        kernel
            .residents
            .with_resident(&pid, |_| ())
            .unwrap()
            .is_none()
    );
    assert!(
        kernel
            .residents
            .resident_pid_if_alive(&pid, false)
            .unwrap()
            .is_none()
    );
    kernel.with_resident_ops(|residents| {
        assert!(residents.process_summary(&pid).is_none());
        assert!(!residents.is_alive(&pid));
    });
    assert_eq!(kernel.pending_owner_exit_retry_deadline(), Some(retry_due));
    let prepared = match kernel.drive_due_pending_owner_exit(retry_due) {
        Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => prepared,
        _ => panic!("the exact closing purpose remains driveable after live enumeration"),
    };
    assert_eq!(
        exits.load(Ordering::SeqCst),
        1,
        "retry never repeats the accepted host exit"
    );
    kernel.finish_prepared_selected_resident_terminal(prepared);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(directory.directory_generation(&pid).is_none());
    assert_eq!(kernel.pending_owner_exit_retry_len(), 0);

    // A committed halt must close even while ordinary cold allocation refuses.
    let halted = kernel.spawn_resident(SpawnOpts::default());
    REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.set(true));
    let selected = match kernel.select_resident_halt(&halted).unwrap() {
        ResidentHaltStart::Ready(selected) => selected,
        _ => panic!("halt selects an allocation-free close"),
    };
    assert!(REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.replace(false)));
    kernel.finish_selected_halt_terminal(selected);
    assert!(directory.directory_generation(&halted).is_none());

    struct HaltReasonProbe {
        directory: Arc<dreamvm_process::PidDirectory>,
        pid: DreamPid,
        drops: Arc<AtomicUsize>,
        closed_at_drop: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Drop for HaltReasonProbe {
        fn drop(&mut self) {
            self.closed_at_drop.store(
                self.directory.directory_generation(&self.pid).is_none(),
                Ordering::SeqCst,
            );
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl ErasedResource for HaltReasonProbe {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    let panic_pid = kernel.spawn_resident(SpawnOpts::default());
    let reason_drops = Arc::new(AtomicUsize::new(0));
    let closed_at_drop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let resource = ResourceRef::from_erased(
        Arc::new(HaltReasonProbe {
            directory: Arc::clone(&directory),
            pid: panic_pid.clone(),
            drops: Arc::clone(&reason_drops),
            closed_at_drop: Arc::clone(&closed_at_drop),
        }),
        "halted_live_panic_reason",
    );
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let value = builder.resource(resource)?;
        builder.select_result(value)
    })
    .unwrap();
    let (reason, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        kernel.state.term_domain_lease(),
        plan,
        |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    let selected = match kernel
        .select_resident_exit(&panic_pid, ExitReason::Normal)
        .unwrap()
    {
        ResidentTerminalStart::Ready(selected) => selected,
        _ => panic!("taskless panic seed selects its existing retry owner"),
    };
    kernel.park_live_panic_owner_exit_retry(
        selected,
        LivePanicOwnerExitPayload::Owned {
            reason: Some(reason),
            containment: false,
        },
        0,
        0,
    );
    assert_eq!(reason_drops.load(Ordering::SeqCst), 0);
    REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.set(true));
    let selected = match kernel.select_resident_halt(&panic_pid).unwrap() {
        ResidentHaltStart::Ready(selected) => selected,
        _ => panic!("halt reuses the admitted live-panic cleanup owner"),
    };
    assert!(REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.replace(false)));
    assert_eq!(reason_drops.load(Ordering::SeqCst), 0);
    assert!(directory.directory_generation(&panic_pid).is_some());
    kernel.finish_selected_halt_terminal(selected);
    assert_eq!(reason_drops.load(Ordering::SeqCst), 1);
    assert!(closed_at_drop.load(Ordering::SeqCst));
    assert!(directory.directory_generation(&panic_pid).is_none());
}

#[cfg(feature = "beam")]
#[test]
fn owner_exit_invariant_with_detach_cancellation_retries_from_fresh_claim() {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());

    // A valid first root followed by a non-value exercises failure after the
    // bounded cohort session starts and leaves its cancellation in custody.
    let term_lease = kernel.state.term_domain_lease();
    let mut source_heap = dreamvm_gc::ProcessHeap::new_in_term_domain(term_lease).unwrap();
    let proof = dreamvm_term::execution_word_proof();
    let roots = [proof.small(19).unwrap(), proof.non_value()];
    let mut cancellation = None;
    let failed = source_heap.with_term_scope(|mut scope| {
        scope.detach_owned_term_cohort(term_lease, &roots, &mut cancellation)
    });
    assert!(failed.result.is_err());
    let cancellation = cancellation.expect("partial cohort preparation retains custody");

    let mut selected = match kernel
        .select_resident_exit(&pid, ExitReason::Normal)
        .unwrap()
    {
        ResidentTerminalStart::Ready(selected) => selected,
        _ => panic!("the resident selects one retryable terminal"),
    };
    let retry = selected
        .retry
        .take()
        .expect("the selected terminal retains its retry reservation");
    let lease = kernel
        .residents
        .lease_pid(&pid)
        .unwrap()
        .expect("the selected owner remains leaseable before close preparation");
    let mut claim = PendingSelectedOwnerExitClaim {
        lease: Some(lease),
        pending: None,
        reason: None,
        work: Some(ClaimedSelectedOwnerExitWork::LivePanic {
            selected: Some(selected),
            payload: LivePanicOwnerExitPayload::Owned {
                reason: Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "panic_reason",
                ))),
                containment: false,
            },
            attempt: 0,
            retry_not_before_ms: 0,
        }),
        retry: Some(retry),
        post_close: None,
        post_prepared: None,
        detach_retirement: Some(cancellation),
        native_apply_ack: None,
    };

    assert!(!arm_claimed_owner_exit_containment_retry(
        &mut claim,
        SelectedOwnerExitPrepareDisposition::Invariant,
    ));
    assert!(matches!(
        claim.work.as_ref(),
        Some(ClaimedSelectedOwnerExitWork::LivePanic {
            payload: LivePanicOwnerExitPayload::Owned {
                containment: true,
                ..
            },
            ..
        })
    ));
    assert!(claim.detach_retirement.is_some());

    claim.repark_selected(1, 0);
    drop(claim);
    drop(source_heap);
    assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
    assert!(kernel.resident_is_alive(&pid));

    let due = kernel.pending_owner_exit_retry_deadline().unwrap();
    let prepared = match kernel.drive_due_pending_owner_exit(due) {
        Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
        | Some(PendingSelectedOwnerExitDrive::Contained(prepared)) => prepared,
        _ => panic!("the fresh claim advances retained containment without reusing its sink"),
    };
    kernel.finish_prepared_selected_resident_terminal(prepared);
    assert!(!kernel.resident_is_alive(&pid));
    assert_eq!(kernel.pending_owner_exit_retry_len(), 0);
}

#[cfg(feature = "beam")]
#[test]
fn selected_receive_trace_settles_before_first_terminal_and_retires_callback() {
    use dreamvm_process::ResidentSeqTraceReceiveRecipe;
    use dreamvm_trace::message::TraceTimestampSnapshot;

    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let tracer = kernel.spawn_resident(SpawnOpts::default());
    let directory = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&pid)
        .expect("the selected host has one directory generation");
    let callbacks = Arc::new(AtomicUsize::new(0));
    let exits = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let retired_messages = Arc::new(AtomicUsize::new(0));
    let prepared = kernel
        .host_attachments
        .prepare_active(
            Box::new(TraceBlockedSelectedHost {
                pid: pid.clone(),
                pending_message: Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "callback_message",
                ))),
                callbacks: Arc::clone(&callbacks),
                exits: Arc::clone(&exits),
                drops: Arc::clone(&drops),
                retired_messages: Arc::clone(&retired_messages),
            }),
            directory,
        )
        .expect("the selected host attachment reserves");
    let key = kernel.host_attachments.install_prepared_active(prepared);
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the fixture Store remains coherent")
        .expect("the selected host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();
    kernel
        .host_attachments
        .install_pending_receive_recipe_for_test(
            &pid,
            tracer,
            ResidentSeqTraceReceiveRecipe::new(
                OwnedTerm::portable_atom(erly_symbols::Atom::known("trace_message")),
                OwnedTerm::portable_atom(erly_symbols::Atom::known("trace_label")),
                9,
                10,
                None,
                pid.clone(),
                TraceTimestampSnapshot::None,
            ),
        );

    assert!(matches!(
        kernel.select_resident_exit(&pid, ExitReason::SystemLimit),
        Ok(ResidentTerminalStart::Deferred)
    ));
    assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
    assert!(kernel.resident_has_pending_owner_exit(&pid));
    assert!(matches!(
        kernel.select_resident_exit(&pid, ExitReason::Kill),
        Ok(ResidentTerminalStart::Deferred)
    ));
    assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
    assert_eq!(callbacks.load(Ordering::SeqCst), 0);

    let first_due = kernel
        .pending_owner_exit_retry_deadline()
        .expect("the trace-blocked exit has one deadline");
    assert!(matches!(
        kernel.drive_due_pending_owner_exit(first_due),
        Some(PendingSelectedOwnerExitDrive::Reparked)
    ));
    assert_eq!(callbacks.load(Ordering::SeqCst), 0);

    // Live enumeration excludes this exiting resident; its selected
    // service still settles the receive event before terminal delivery.
    let (progressed, returned_exits, retry) = kernel.drive_rust_host_with(&pid, |_, _, _| {});
    assert!(progressed);
    assert!(returned_exits.is_empty());
    assert!(!retry);
    assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    assert!(!kernel.host_attachments.receive_trace_pending(&pid));

    let released_due = kernel
        .pending_owner_exit_retry_deadline()
        .expect("trace settlement releases the exact owner exit");
    let prepared = match kernel.drive_due_pending_owner_exit(released_due) {
        Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
        | Some(PendingSelectedOwnerExitDrive::Contained(prepared)) => prepared,
        Some(PendingSelectedOwnerExitDrive::Deferred) => {
            panic!("the immediate fixture host cannot defer its terminal")
        }
        Some(PendingSelectedOwnerExitDrive::Reparked) | None => {
            panic!("the released owner exit must become terminal-ready")
        }
    };
    kernel.finish_prepared_selected_resident_terminal(prepared);
    assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    assert_eq!(exits.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(retired_messages.load(Ordering::SeqCst), 1);
    assert!(kernel.resident_pid(&pid).is_none());
}

#[cfg(feature = "beam")]
#[test]
fn selected_host_reply_fatal_closes_before_callback_and_releases_cutoff() {
    fn quiet_has_retained_work(kernel: &mut ProcessKernel) -> bool {
        let mut retained = None;
        let mut cleanup_spare = None;
        let retirement = std::cell::RefCell::new(None);
        let effects = SelectedFittingEffects::new(
            &mut kernel.host_attachments,
            &mut kernel.fibers,
            None,
            &mut cleanup_spare,
            &mut retained,
            &retirement,
            Some(NativeSelectedPendingWork {
                relationship: Some(&kernel.pending_selected_host_relationship),
                off_vm_call: &kernel.pending_selected_off_vm_call,
                off_vm_send: &kernel.pending_selected_off_vm_send,
                off_vm_eval: &kernel.pending_selected_off_vm_eval,
                retained_spawn_child: &kernel.retained_spawn_child_request,
                online_transitions: kernel.online_transitions.as_deref(),
                migration_home: kernel.migration_home.as_deref(),
            }),
        );
        let callback: &dyn dreamvm_process::FittingOwnerLocalEffects<ResidentCallbackContext<'_, '_>> =
            &effects;
        callback.native_quiet_has_pending()
    }

    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let directory = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&pid)
        .expect("the selected host has one directory generation");
    let callbacks = Arc::new(AtomicUsize::new(0));
    let exits = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let retired_messages = Arc::new(AtomicUsize::new(0));
    let prepared = kernel
        .host_attachments
        .prepare_active(
            Box::new(TraceBlockedSelectedHost {
                pid: pid.clone(),
                pending_message: Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "retained_callback_message",
                ))),
                callbacks: Arc::clone(&callbacks),
                exits: Arc::clone(&exits),
                drops: Arc::clone(&drops),
                retired_messages: Arc::clone(&retired_messages),
            }),
            directory,
        )
        .expect("the selected host attachment reserves");
    let key = kernel.host_attachments.install_prepared_active(prepared);
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the fixture Store remains coherent")
        .expect("the selected host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();

    let reply = dreamvm_messaging::ReplyTo::from_selected_parts(
        pid.clone(),
        kernel.state().mint_ref(),
        OwnedTerm::portable_atom(erly_symbols::Atom::known("reply_tag")),
        false,
    );
    let (target, source) = reply
        .into_unscoped_node_reply_source(29_i64)
        .unwrap_or_else(|_| panic!("the unscoped reply retains one semantic source"));
    kernel.accept_selected_rust_host_reply_source(pid.clone(), directory, target, source);
    assert!(kernel.selected_host_op_cutoff_active());
    assert!(quiet_has_retained_work(&mut kernel));

    // No VM registry authority makes destination preflight terminal. The
    // send source retires, owner exit wins, and the retained callback
    // argument is destroyed with the attachment without being dispatched.
    let (progressed, legacy_exits) = kernel.drive_rust_hosts_with(None, |_, _, _| {});
    assert!(progressed);
    assert!(legacy_exits.is_empty());
    assert!(!kernel.selected_host_op_cutoff_active());
    assert!(!quiet_has_retained_work(&mut kernel));
    assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    // The original selected terminal may need complete-root preparation.
    // Advance that same owner-exit purpose, as the scheduler service does.
    for _ in 0..64 {
        if kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .is_none()
        {
            break;
        }
        let due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("a retained fatal host owns its terminal retry");
        match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                kernel.finish_prepared_selected_resident_terminal(terminal);
            }
            Some(PendingSelectedOwnerExitDrive::Reparked) => {}
            _ => panic!("the original fatal owner terminal must remain driveable"),
        }
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    }
    assert_eq!(exits.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(retired_messages.load(Ordering::SeqCst), 1);
    assert!(kernel.resident_pid(&pid).is_none());
}

#[cfg(feature = "beam")]
#[test]
fn retain_first_panic_contains_later_destructor_and_attempts_suffix() {
    struct HostilePayload(std::sync::Arc<AtomicUsize>);

    impl Drop for HostilePayload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
            panic!("hostile caught-panic payload destructor");
        }
    }

    let attempts = AtomicUsize::new(0);
    let hostile_drops = std::sync::Arc::new(AtomicUsize::new(0));
    let mut first = None;

    attempts.fetch_add(1, Ordering::SeqCst);
    retain_first_panic(
        Err(Box::new("chronological first") as crate::host_attachment::HostPanic),
        &mut first,
    );
    attempts.fetch_add(1, Ordering::SeqCst);
    retain_first_panic(
        Err(
            Box::new(HostilePayload(std::sync::Arc::clone(&hostile_drops)))
                as crate::host_attachment::HostPanic,
        ),
        &mut first,
    );
    attempts.fetch_add(1, Ordering::SeqCst);
    retain_first_panic(Ok(()), &mut first);

    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(hostile_drops.load(Ordering::SeqCst), 1);
    crate::host_attachment::retire_panic_contained(
        first.expect("the chronological first incident stays retained"),
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_routed_ready_link_drains_through_taskless_arrival_claim() {
    use dreamvm_resources::cross_sched::Channel;

    let mut kernel = claimed_kernel();
    // This proof exercises routed publication. Standalone kernels leave
    // sibling routing disabled; join its canonical facade before birth.
    let directory = kernel.state().pid_directory_handle().enable_inbox_routes();
    kernel.state_mut().install_inbox_directory(directory);
    let parent = kernel.spawn_resident(SpawnOpts::default());
    let child = kernel.spawn_resident(SpawnOpts::default());
    let route = kernel
        .state()
        .pid_directory_handle()
        .resolve_route(&parent)
        .expect("the published parent retains one exact active route");
    let (raw_sender, _raw_receiver) = Channel::<CrossSchedSignal>::new();
    kernel
        .state_mut()
        .install_cross_sched_outbox(0, vec![raw_sender], Box::new(|_| 0));
    let (arrival_sender, arrival_receiver) = Channel::<dreamvm_process::ArrivalWakeNotice>::new();
    kernel
        .state_mut()
        .install_arrival_cross_sched_outbox(vec![arrival_sender]);

    assert!(
        kernel
            .with_resident_mut(&child, |process| process.try_reserve_ready_link().is_ok())
            .unwrap_or(false)
    );
    assert_eq!(
        kernel.state().stage_exact_ready_link(&child, route),
        Some(parent.clone())
    );
    kernel
        .with_resident_mut(&child, |process| {
            process.rare_mut().links.insert(parent.clone());
        })
        .expect("the child retains its reserved ready-link half");
    let notice = arrival_receiver
        .take_front()
        .expect("the first accepted arrival publishes one exact notice");
    assert!(arrival_receiver.is_empty());
    assert_eq!(notice.route().key().pid(), &parent);
    let claim = notice
        .into_owner_claim()
        .expect("the exact posted notice becomes one resident owner claim");
    kernel.with_resident_owner(|owner| {
        dreamvm_process::ResidentOwner::commit_arrival_owner_claim(owner, claim)
    });
    assert!(
        kernel
            .residents
            .resident_has_pending_action(&parent)
            .expect("the parent retains its reserved Action seat")
    );
    assert!(kernel.resident_has_staged_ingress(&parent));
    assert!(matches!(
        kernel.drain_selected_resident_staging(&parent, None),
        ResidentStagedDrainOutcome::SignalBoundary {
            retirement_incident: false,
        }
    ));
    assert!(kernel.drain_native_process_signals(&parent));
    assert!(matches!(
        kernel.drain_selected_resident_staging(&parent, None),
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false,
        }
    ));
    assert!(!kernel.resident_has_staged_ingress(&parent));

    assert!(
        kernel
            .with_resident(&parent, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&child))
            })
            .unwrap_or(false)
    );
}

#[cfg(feature = "beam")]
fn stage_taskless_test_gc(
    kernel: &mut ProcessKernel,
    requester: &DreamPid,
    target: &DreamPid,
    id: i64,
) {
    let route = kernel
        .state
        .prepare_resident_delivery_route(target)
        .unwrap()
        .unwrap();
    // Request IDs are arbitrary terms. A boxed tuple forces this existing
    // full-GC proof to carry a collector-rewritten resident root, unlike
    // the previous nonmoving Small identifier.
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let tag = builder.atom(erly_symbols::Atom::known("gc_request"))?;
        let value = builder.small(id)?;
        let tuple = builder.tuple(&[tag, value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let (id, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        kernel.state.term_domain_lease(),
        plan,
        |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    let mut roles = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1).unwrap();
    roles.push(id);
    let roles = dreamvm_term::OwnedTermCohort::from_preallocated(roles).unwrap();
    let delivery = route
        .prepare_system_task(
            roles,
            requester.clone(),
            SystemTaskKind::GarbageCollect {
                mode: dreamvm_process::GcRequest::Major,
            },
            None,
        )
        .unwrap();
    assert!(
        kernel
            .with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            })
            .unwrap()
    );
    assert!(matches!(
        kernel.drain_selected_resident_staging(target, None),
        ResidentStagedDrainOutcome::SignalBoundary {
            retirement_incident: false
        }
    ));
    assert!(kernel.resident_has_pending_service(target));
    assert!(!kernel.resident_has_staged_ingress(target));
    assert!(!kernel.resident_has_staged_ingress(requester));
    assert!(kernel.drain_native_process_signals_without_service(target));
    assert!(
        kernel
            .with_resident(target, dreamvm_process::Process::has_pending_system_gc)
            .unwrap()
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_owner_exit_retires_folded_and_queued_introspection_once() {
    use dreamvm_resources::{
        IntrospectItems, ResidentIntrospectReplyAck, ResidentIntrospectResult,
    };
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let mut kernel = claimed_kernel();
    let requester = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    kernel
        .with_resident_mut(&target, |process| {
            process.status = ProcessStatus::Runnable;
        })
        .unwrap();
    let mut waits = Vec::new();
    for ordinal in 0..2 {
        let (ack, wait) = ResidentIntrospectReplyAck::channel();
        waits.push(wait);
        let reply = kernel
            .state
            .prepare_resident_delivery_route(&requester)
            .unwrap()
            .unwrap()
            .prepare_introspect_reply(ack)
            .unwrap();
        let request = kernel
            .state
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap()
            .prepare_introspect_request(IntrospectItems::CurrentFunction, reply, false)
            .unwrap();
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, request)
                })
                .unwrap()
        );
        if ordinal == 0 {
            assert!(matches!(
                kernel.drain_selected_resident_staging(&target, None),
                ResidentStagedDrainOutcome::SignalBoundary { .. }
            ));
        }
    }
    assert_eq!(
        kernel.with_resident(&target, |process| process.status.clone()),
        Some(ProcessStatus::Runnable)
    );
    kernel.exit_process(&target, ExitReason::Kill);
    if kernel.contains_resident(&target) {
        let due = kernel.pending_owner_exit_retry_deadline().unwrap();
        let prepared = match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => prepared,
            _ => panic!("the exact owner exit completes its sealed prefix"),
        };
        kernel.finish_prepared_selected_resident_terminal(prepared);
    }
    assert!(!kernel.contains_resident(&target));
    // Each original terminal reply reaches the same signal-service
    // boundary before intake can publish its later producer suffix.
    for _ in &waits {
        assert!(matches!(
            kernel.drain_selected_resident_staging(&requester, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        assert!(kernel.drain_native_process_signals_without_service(&requester));
    }
    assert!(matches!(
        kernel.drain_selected_resident_staging(&requester, None),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    let mut context = Context::from_waker(Waker::noop());
    for wait in &mut waits {
        assert!(matches!(
            std::pin::Pin::new(wait).poll(&mut context),
            Poll::Ready(ResidentIntrospectResult::Undefined)
        ));
    }
    assert!(!kernel.resident_has_staged_ingress(&requester));
    assert!(!kernel.drain_native_process_signals_without_service(&requester));
}

#[cfg(feature = "beam")]
#[test]
fn taskless_system_gc_enforces_original_max_heap_limit() {
    let mut kernel = claimed_kernel();
    let requester = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    kernel
        .with_resident_mut(&target, |process| {
            process.flags.max_heap_size = Some(dreamvm_gc::INITIAL_HEAP_SIZE);
            process.flags.max_heap_size_kill = true;
            process.flags.max_heap_size_error_logger = false;
        })
        .expect("the original taskless target is present");
    stage_taskless_test_gc(&mut kernel, &requester, &target, 70);
    assert!(matches!(
        kernel.complete_taskless_selected_system_tasks(&target),
        SelectedSystemTaskService::Completed
    ));
    if kernel.contains_resident(&target) {
        let due = kernel.pending_owner_exit_retry_deadline().unwrap();
        let prepared = match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => prepared,
            _ => panic!("the max-heap terminal completes its sealed prefix"),
        };
        kernel.finish_prepared_selected_resident_terminal(prepared);
    }
    assert!(
        !kernel.contains_resident(&target),
        "the max-heap terminal retires the original target"
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_service_retry_redrives_taskless_reply_exactly_once() {
    let mut kernel = claimed_kernel();
    let requester = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    stage_taskless_test_gc(&mut kernel, &requester, &target, 71);
    kernel
        .nominate_pending_resident_service(&target, 0, 10)
        .expect("resident admission pre-reserved Service capacity");

    let first = kernel
        .pending_resident_service_due(10)
        .expect("the first Service observation is due");
    kernel
        .renew_pending_resident_service(&first, 1, 20)
        .expect("a retry preserves the exact indexed resident");
    assert_eq!(kernel.pending_resident_service_len(), 1);
    assert!(
        kernel
            .with_resident(&target, dreamvm_process::Process::has_pending_system_gc)
            .unwrap_or(false)
    );
    assert!(kernel.pending_resident_service_due(19).is_none());

    // An unrelated wake may still fold native signals, but the retained
    // marker is the sole authority allowed to consume the accepted task.
    assert!(!kernel.drain_native_process_signals_without_service(&target));
    assert!(
        kernel
            .with_resident(&target, dreamvm_process::Process::has_pending_system_gc)
            .unwrap_or(false)
    );
    assert_eq!(kernel.pending_resident_service_len(), 1);

    let due = kernel
        .pending_resident_service_due(20)
        .expect("the renewed Service observation becomes due");
    let reductions_before = kernel
        .with_resident(&target, |process| process.reductions)
        .unwrap();
    assert!(matches!(
        kernel.complete_taskless_selected_system_tasks(&target),
        SelectedSystemTaskService::Completed
    ));
    let gc_cost = (dreamvm_interp::LatencyPolicy::COST_MULTIPLIER_NUMERATOR as u64)
        / dreamvm_interp::LatencyPolicy::COST_MULTIPLIER_DENOMINATOR as u64;
    assert_eq!(
        kernel.with_resident(&target, |process| process.reductions),
        Some(reductions_before + gc_cost)
    );
    assert!(matches!(
        kernel.complete_pending_resident_service(&due),
        Ok(true)
    ));
    assert!(
        !kernel
            .with_resident(&target, dreamvm_process::Process::has_pending_system_gc)
            .unwrap_or(true)
    );
    assert_eq!(kernel.pending_resident_service_len(), 0);
    assert!(kernel.resident_has_staged_ingress(&requester));
    assert!(matches!(
        kernel.drain_selected_resident_staging(&requester, None),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    assert_eq!(
        kernel.with_resident(&requester, dreamvm_process::Process::pending_message_len),
        Some(1)
    );

    assert!(matches!(
        kernel.complete_taskless_selected_system_tasks(&target),
        SelectedSystemTaskService::Completed
    ));
    assert_eq!(
        kernel.with_resident(&target, |process| process.reductions),
        Some(reductions_before + gc_cost)
    );
    assert!(!kernel.resident_has_staged_ingress(&requester));
    assert_eq!(
        kernel.with_resident(&requester, dreamvm_process::Process::pending_message_len),
        Some(1),
        "one retained request produces one reply"
    );
    let reply = kernel
        .test_take_mailbox_message(&requester)
        .unwrap()
        .expect("the executed collection retains its boxed request ID");
    assert_eq!(
        dreamvm_etf::owned_to_etf(reply).unwrap(),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("garbage_collect")),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("gc_request")),
                erly_etf::Term::SmallInteger(71),
            ]),
            erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
        ]),
        "the detached original ID survives the target's moving collection"
    );
    assert!(
        kernel
            .test_take_mailbox_message(&requester)
            .unwrap()
            .is_none()
    );
    assert!(kernel.residents.dequeue().unwrap().is_none());
}

#[cfg(feature = "beam")]
#[test]
fn selected_taskless_kill_cancels_service_before_success() {
    let mut kernel = claimed_kernel();
    let requester = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    stage_taskless_test_gc(&mut kernel, &requester, &target, 72);
    kernel
        .with_resident_mut(&target, |process| {
            process.push_signal(Signal::Exit {
                from: requester.clone(),
                origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("the taskless target is live");
    kernel
        .nominate_pending_resident_service(&target, 0, 10)
        .expect("resident admission pre-reserved Service capacity");

    assert!(kernel.drain_native_process_signals_without_service(&target));
    assert_eq!(kernel.pending_resident_service_len(), 0);
    assert!(kernel.pending_resident_service_due(u64::MAX).is_none());
    assert!(
        !kernel.resident_is_alive(&target) || kernel.pending_owner_exit_retry_len() == 1,
        "the fatal signal owns retirement before a retained task can reply true"
    );
    // Fatal selection removes Service eligibility immediately, but the
    // original owner-exit purpose still drives its sealed prefix and
    // admits the boxed request's false reply before physical retirement.
    for _ in 0..64 {
        if !kernel.contains_resident(&target) {
            break;
        }
        let due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("the selected fatal exit retains its original retry");
        match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                kernel.finish_prepared_selected_resident_terminal(terminal);
            }
            Some(PendingSelectedOwnerExitDrive::Reparked) => {}
            _ => panic!("the original fatal terminal remains driveable"),
        }
    }
    assert!(
        !kernel.contains_resident(&target),
        "the original fatal terminal settles"
    );
    assert!(
        !kernel
            .with_resident(&target, dreamvm_process::Process::has_pending_system_gc)
            .unwrap_or(false),
        "owner exit consumes the accepted request into its false-reply batch"
    );
    assert!(kernel.resident_has_staged_ingress(&requester));
    assert!(matches!(
        kernel.drain_selected_resident_staging(&requester, None),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    let reply = kernel
        .test_take_mailbox_message(&requester)
        .unwrap()
        .expect("the cancelled collection publishes its original false reply");
    assert_eq!(
        dreamvm_etf::owned_to_etf(reply).unwrap(),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("garbage_collect")),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("gc_request")),
                erly_etf::Term::SmallInteger(72),
            ]),
            erly_etf::Term::Atom(erly_symbols::Atom::known("false")),
        ])
    );
    assert!(
        kernel
            .test_take_mailbox_message(&requester)
            .unwrap()
            .is_none()
    );
}

#[cfg(feature = "beam")]
fn install_selected_relationship_test_task(
    lease: &mut crate::resident_store::RunLease<'_>,
    state: &ProcessState,
) {
    let pid = lease.process().pid.clone();
    let module = crate::activate_test_module_for_state(
        state,
        crate::portable_return_test_module("selected_relationship_scope"),
    );
    let interp = lease
        .with_taskless_gc_scope(|_, heap, _| {
            InterpreterProcess::new_in_term_scope(pid.clone(), heap)
        })
        .expect("the relationship fixture initializes under its resident heap");
    lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
        crate::resident_store::ActiveExecution::Beam(crate::resident_store::BeamTaskOwner::new(
            crate::Task::new(pid, interp, module),
        )),
    ));
}

#[cfg(feature = "beam")]
#[test]
fn selected_self_demonitor_cleans_current_and_unleased_relationships() {
    for current in [false, true] {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let reference = kernel.state.mint_ref();
        let exercise = |context: &mut ResidentCallbackContext<'_, '_>| {
            assert!(
                context
                    .monitor(&pid, &pid, reference.clone(), None)
                    .is_some()
            );
            context.mark_monitor_priority(&pid, &reference);
            context.state.insert_alias(reference.clone(), pid.clone());
            context.write_process(&pid, |process| {
                let process = process.unwrap();
                process.try_reserve_selected_monitor_tag().unwrap();
                let rare = process.rare_mut();
                rare.alias_monitors_out.insert(
                    reference.clone(),
                    dreamvm_process::AliasMonitorMode::Demonitor,
                );
                rare.selected_monitor_tags.insert(
                    reference.clone(),
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("mine")),
                );
            });
            let route = context
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap();
            let mut roots = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1).unwrap();
            roots.push(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                "noproc",
            )));
            let roots = dreamvm_term::OwnedTermCohort::from_preallocated(roots).unwrap();
            let recipe = dreamvm_process::ResidentSignalPublicationRecipe::down(
                reference.clone(),
                MonitorObject::Pid(pid.clone()),
                roots,
            )
            .unwrap();
            let delivery = route
                .prepare_signal_recipe_recover(recipe)
                .unwrap_or_else(|_| panic!("the self DOWN is admitted"));
            assert!(
                dreamvm_process::commit_prepared_resident_signal_delivery(context, delivery)
                    .unwrap()
            );
            context.read_process(&pid, |process| {
                assert!(
                    process.unwrap().has_staged_arrival(),
                    "the exact DOWN is pending before demonitor"
                );
            });
            let (flush, mut retirement) = context
                .prepare_selected_process_demonitor_flush(&pid, &reference)
                .unwrap()
                .unwrap();
            assert!(
                !retirement.has_reserved_capacity(),
                "this control holds an original queued DOWN, not a deferred builder"
            );
            assert!(context.commit_prepared_selected_process_demonitor(
                &pid,
                Some(&pid),
                &reference,
                flush,
                &mut retirement,
            ));
            retirement.retire().unwrap();
            assert!(context.state.resolve_alias(&reference).is_none());
            context.read_process(&pid, |process| {
                let process = process.unwrap();
                let rare = process.rare_opt().unwrap();
                assert!(!rare.monitors_out.contains_key(&reference));
                assert!(!rare.monitors_in.contains_key(&reference));
                assert!(!rare.priority_monitors_out.contains(&reference));
                assert!(!rare.alias_monitors_out.contains_key(&reference));
                assert!(!rare.selected_monitor_tags.contains_key(&reference));
                assert_eq!(process.inbox.signal_len(), 0);
                assert_eq!(process.inbox.message_len(), 0);
            });
        };
        if current {
            let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
            install_selected_relationship_test_task(&mut lease, &kernel.state);
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, resident) = scope.into_parts();
                    let mut context = ResidentCallbackContext {
                        state: &mut kernel.state,
                        residents: ResidentAccess::Current(resident),
                        current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                        pending_selected_timer_delivery: None,
                    };
                    exercise(&mut context);
                })
                .unwrap();
            lease.finish_parked();
        } else {
            let mut context = ResidentCallbackContext {
                state: &mut kernel.state,
                residents: ResidentAccess::Unleased(&mut kernel.residents),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            exercise(&mut context);
        }
        kernel.drain_native_process_signals(&pid);
        assert_eq!(
            kernel.with_resident(&pid, |process| process.inbox.message_len()),
            Some(0),
            "the cancelled in-flight DOWN cannot reappear after owner draining"
        );
    }
}

#[cfg(feature = "beam")]
#[test]
fn selected_monitor_projects_two_noncurrent_peer_endpoints() {
    let mut kernel = claimed_kernel();
    let current = kernel.spawn_resident(SpawnOpts::default());
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    let reference = kernel.state.mint_ref();
    let mut lease = kernel.residents.lease_pid(&current).unwrap().unwrap();
    install_selected_relationship_test_task(&mut lease, &kernel.state);
    lease
        .with_active_beam(|scope| {
            let (_, _, _, resident) = scope.into_parts();
            let mut context = ResidentCallbackContext {
                state: &mut kernel.state,
                residents: ResidentAccess::Current(resident),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            assert!(
                context
                    .monitor(&observer, &target, reference.clone(), None)
                    .is_some()
            );
            context.read_process(&observer, |process| {
                assert_eq!(
                    process
                        .unwrap()
                        .rare_opt()
                        .unwrap()
                        .monitors_out
                        .get(&reference),
                    Some(&dreamvm_process::OutgoingMonitorTarget::Pid(target.clone()))
                );
            });
            context.read_process(&target, |process| {
                assert_eq!(
                    process
                        .unwrap()
                        .rare_opt()
                        .unwrap()
                        .monitors_in
                        .get(&reference),
                    Some(&observer)
                );
            });
            let (flush, mut retirement) = context
                .prepare_selected_process_demonitor_flush(&observer, &reference)
                .unwrap()
                .unwrap();
            assert!(
                !retirement.has_reserved_capacity(),
                "the peer control contains no converted message source"
            );
            assert!(context.commit_prepared_selected_process_demonitor(
                &observer,
                Some(&target),
                &reference,
                flush,
                &mut retirement,
            ));
            retirement.retire().unwrap();
            context.read_process(&observer, |process| {
                assert!(
                    !process
                        .unwrap()
                        .rare_opt()
                        .unwrap()
                        .monitors_out
                        .contains_key(&reference)
                );
            });
            context.read_process(&target, |process| {
                assert!(
                    !process
                        .unwrap()
                        .rare_opt()
                        .unwrap()
                        .monitors_in
                        .contains_key(&reference)
                );
            });
        })
        .unwrap();
    lease.finish_parked();
    assert!(kernel.contains_resident(&current));
    assert!(kernel.contains_resident(&observer));
    assert!(kernel.contains_resident(&target));
}

#[cfg(feature = "beam")]
#[test]
fn selected_peer_down_consumes_custom_tag_once() {
    let mut kernel = claimed_kernel();
    let target = kernel.spawn_resident(SpawnOpts::default());
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let reference = kernel.state.mint_ref();
    kernel
        .with_resident_mut(&observer, |process| {
            process.try_reserve_selected_monitor_tag().unwrap();
            process.rare_mut().selected_monitor_tags.insert(
                reference.clone(),
                OwnedTerm::portable_atom(erly_symbols::Atom::known("mine")),
            );
        })
        .unwrap();
    for tag in ["mine", "DOWN"] {
        assert!(matches!(
            kernel.publish_selected_immediate_monitor_down(
                &observer,
                &reference,
                dreamvm_process::signal_queue::MonitorObject::Pid(target.clone()),
                erly_symbols::Atom::known("noproc")
            ),
            SelectedInboundMonitorExitPublication::Settled { incident: None, .. }
        ));
        // Publication first stages the original signal arrival. Fold only
        // after its exact resident Action has installed that prefix.
        assert!(matches!(
            kernel.drain_selected_resident_staging(&observer, None),
            ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false
            }
        ));
        for _ in 0..64 {
            if kernel
                .with_resident(&observer, |process| {
                    process.inbox.signal_len() == 0
                        && process.resident_signal_fold_request().is_none()
                })
                .unwrap()
            {
                break;
            }
            kernel.drain_native_process_signals(&observer);
        }
        assert!(
            kernel
                .with_resident(&observer, |process| {
                    process.inbox.signal_len() == 0
                        && process.resident_signal_fold_request().is_none()
                })
                .unwrap(),
            "the original DOWN fold settles"
        );
        assert!(matches!(
            kernel.drain_selected_resident_staging(&observer, None),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        ));
        assert!(!kernel.resident_has_staged_ingress(&observer));
        let message = kernel
            .test_take_mailbox_message(&observer)
            .unwrap()
            .expect("the observer receives its DOWN");
        let erly_etf::Term::Tuple(ref fields) = dreamvm_etf::owned_to_etf(message).unwrap() else {
            panic!("DOWN is a tuple");
        };
        assert_eq!(fields.len(), 5);
        assert_eq!(
            fields[0],
            erly_etf::Term::Atom(erly_symbols::Atom::known(tag))
        );
        assert_eq!(
            fields[4],
            erly_etf::Term::Atom(erly_symbols::Atom::known("noproc"))
        );
        kernel
            .with_resident(&observer, |process| {
                let rare = process.rare_opt().unwrap();
                assert!(!rare.selected_monitor_tags.contains_key(&reference));
                assert!(!rare.monitors_out.contains_key(&reference));
            })
            .unwrap();
        assert!(
            kernel
                .test_take_mailbox_message(&observer)
                .unwrap()
                .is_none()
        );
    }
}

/// A fatal containment of a live resident retires the staged arrivals behind
/// the failing front. A monitor among them still owes its observer a DOWN:
/// OTP answers every signal queued at exit with `noproc`.
#[cfg(feature = "beam")]
#[test]
fn fatal_containment_answers_a_staged_monitor_with_noproc() {
    let mut kernel = claimed_kernel();
    let target = kernel.spawn_resident(SpawnOpts::default());
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let reference = kernel.state.mint_ref();
    kernel
        .with_resident_mut(&observer, |process| {
            process.rare_mut().monitors_out.insert(
                reference.clone(),
                OutgoingMonitorTarget::Pid(target.clone()),
            );
        })
        .unwrap();
    let entry = StagedEntry::identity_signal(Signal::Monitor {
        ref_id: reference.clone(),
        by: observer.clone(),
        registered_name: None,
    });
    let mut containment = contain_failed_resident_staged_front(&target, vec![entry], None);
    kernel
        .with_resident_owner(|owner| commit_contained_staged_failures(owner, &mut containment))
        .expect("the containment commits without an incident");

    assert!(matches!(
        kernel.drain_selected_resident_staging(&observer, None),
        ResidentStagedDrainOutcome::SignalBoundary {
            retirement_incident: false
        }
    ));
    for _ in 0..64 {
        if kernel
            .with_resident(&observer, |process| {
                process.inbox.signal_len() == 0 && process.resident_signal_fold_request().is_none()
            })
            .unwrap()
        {
            break;
        }
        kernel.drain_native_process_signals(&observer);
    }
    kernel.drain_selected_resident_staging(&observer, None);
    let message = kernel
        .test_take_mailbox_message(&observer)
        .unwrap()
        .expect("the observer receives its DOWN");
    let erly_etf::Term::Tuple(ref fields) = dreamvm_etf::owned_to_etf(message).unwrap() else {
        panic!("DOWN is a tuple");
    };
    assert_eq!(
        fields[4],
        erly_etf::Term::Atom(erly_symbols::Atom::known("noproc"))
    );
}

/// Exercise the original exit-release and direct signal consumer together.
/// This constructed owner boundary complements the paired real BEAM laws.
#[cfg(feature = "beam")]
#[test]
fn final_suspender_exit_rearms_before_direct_timer_arm_and_preserves_kill() {
    fn finish_exit(kernel: &mut ProcessKernel, pid: &DreamPid) {
        for _ in 0..64 {
            if !kernel.contains_resident(pid) {
                return;
            }
            let due = kernel.pending_owner_exit_retry_deadline().unwrap();
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                _ => panic!("the original terminal remains driveable"),
            }
        }
        panic!("the original terminal did not finish");
    }
    for (fatal, restored_trap) in [(false, false), (false, true), (true, false)] {
        let mut kernel = claimed_kernel();
        let suspender = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        kernel
            .with_resident_mut(&suspender, |process| {
                let receipt = process
                    .prepare_selected_suspend_origin(target.clone(), false, false)
                    .unwrap()
                    .unwrap();
                process.commit_selected_suspend_origin(receipt);
                process.activate_selected_suspend_origin(&target);
            })
            .unwrap();
        kernel
            .with_rescheduled_resident_mut(&target, |process| {
                let hold = process
                    .prepare_selected_suspend_hold(suspender.clone())
                    .unwrap();
                process.commit_selected_suspend_hold(hold);
                process.status = ProcessStatus::Suspended;
                process.prepare_recipient_bif_timer().unwrap();
            })
            .unwrap();
        let old = kernel.state.reserve_selected_timer_ref();
        kernel.state.reserve_selected_timer_insertion().unwrap();
        kernel
            .state
            .commit_selected_timer(
                old.clone(),
                u64::MAX - 1,
                dreamvm_timer::SelectedTimerDestination::Pid(target.clone()),
                OwnedTerm::portable_small(41).unwrap(),
                dreamvm_timer::DeliveryKind::Bare,
            )
            .unwrap();
        let timer = kernel
            .state
            .timers_mut()
            .take_selected_for_pause(&old, &target, dreamvm_timer::now_ms())
            .unwrap();
        kernel
            .with_resident_mut(&target, |process| {
                process.commit_recipient_bif_timer(
                    old.clone(),
                    dreamvm_process::ResidentBifTimer::Paused(timer),
                );
            })
            .unwrap();

        kernel.exit_process(&suspender, ExitReason::Normal);
        finish_exit(&mut kernel, &suspender);
        if restored_trap {
            // A separate original trap owner can restore its parked status
            // before the admitted timer Service runs. Custody still gates it.
            kernel.with_resident_owner(|owner| {
                assert!(owner.install_pending_trap(&target, Box::pin(std::future::pending())));
            });
        }
        kernel
            .with_resident(&target, |process| {
                assert_eq!(process.suspend_count(), 0);
                assert_eq!(
                    process.status,
                    if restored_trap {
                        ProcessStatus::TrapWaiting
                    } else {
                        ProcessStatus::Suspended
                    }
                );
                assert_eq!(process.recipient_paused_timer_count(), 1);
            })
            .unwrap();
        assert!(kernel.resident_has_pending_service(&target));

        let (ack, _wait) = dreamvm_resources::SelectedTimerArmAck::channel(kernel.state.mint_ref());
        let delivery = kernel
            .state
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap()
            .prepare_recipient_timer_arm(
                u64::MAX - 1,
                OwnedTerm::portable_small(42).unwrap(),
                dreamvm_timer::DeliveryKind::Bare,
                ack,
            )
            .unwrap();
        kernel
            .with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            })
            .unwrap();
        assert!(matches!(
            kernel.drain_selected_resident_staging(&target, None),
            ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false
            }
        ));
        if fatal {
            kernel
                .with_resident_mut(&target, |process| {
                    process.push_signal(Signal::Exit {
                        from: suspender.clone(),
                        origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                        reason: ExitReason::Kill,
                        link_exit: false,
                        normal_kills: false,
                        trace_token: None,
                        priority: false,
                    });
                })
                .unwrap();
        }
        // Deliberately call the direct canonical consumer, without the
        // scheduler wake callback that also owns normal Service progress.
        kernel.drain_native_process_signals_without_service(&target);
        if fatal {
            finish_exit(&mut kernel, &target);
            assert!(!kernel.contains_resident(&target));
            assert!(kernel.state.timers().is_empty());
        } else {
            kernel
                .with_resident(&target, |process| {
                    assert_eq!(
                        process.status,
                        if restored_trap {
                            assert!(process.pending_trap.is_some());
                            ProcessStatus::TrapWaiting
                        } else {
                            ProcessStatus::Runnable
                        }
                    );
                    assert_eq!(process.recipient_paused_timer_count(), 0);
                    let active = process.prepare_recipient_active_timer_snapshot().unwrap();
                    assert_eq!(active.len(), 2);
                    for (reference, _) in active {
                        assert_ne!(reference, old);
                        assert!(
                            kernel
                                .state
                                .timers()
                                .read(&reference, dreamvm_timer::now_ms())
                                .is_some()
                        );
                    }
                })
                .unwrap();
        }
    }
}

#[cfg(feature = "beam")]
#[test]
fn selected_exit_releases_both_suspend_directions_and_preserves_named_down_fifo() {
    let mut kernel = claimed_kernel();
    let dying = kernel.spawn_resident(SpawnOpts::default());
    let peer = kernel.spawn_resident(SpawnOpts::default());
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let reference = kernel.state.mint_ref();
    let name = kernel.atom_table.intern("dying").unwrap();
    {
        let mut context = ResidentCallbackContext {
            state: &mut kernel.state,
            residents: ResidentAccess::Unleased(&mut kernel.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        context.register_name(name.clone(), dying.clone()).unwrap();
        assert!(
            context
                .monitor(&observer, &dying, reference.clone(), Some(name.clone()))
                .is_some()
        );
    }
    for (origin, target) in [(&dying, &peer), (&peer, &dying)] {
        kernel
            .with_resident_mut(origin, |process| {
                let receipt = process
                    .prepare_selected_suspend_origin(target.clone(), false, false)
                    .unwrap()
                    .unwrap();
                process.commit_selected_suspend_origin(receipt);
                process.activate_selected_suspend_origin(target);
            })
            .unwrap();
        kernel
            .with_rescheduled_resident_mut(target, |process| {
                let receipt = process
                    .prepare_selected_suspend_hold(origin.clone())
                    .unwrap();
                process.commit_selected_suspend_hold(receipt);
                process.status = ProcessStatus::Suspended;
            })
            .unwrap();
    }
    let earlier = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(71)?;
        builder.select_result(value)
    })
    .unwrap();
    assert!(
        kernel
            .publish_selected_message_build_plan(&observer, earlier, false)
            .unwrap()
            .is_some()
    );
    kernel.exit_process(&dying, ExitReason::Normal);

    // Normal exit retains the original sealed owner-exit purpose on BEAM.
    #[cfg(feature = "beam")]
    for _ in 0..64 {
        if !kernel.contains_resident(&dying) {
            break;
        }
        let due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("the original terminal retains its indexed retry");
        match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                kernel.finish_prepared_selected_resident_terminal(terminal);
            }
            Some(PendingSelectedOwnerExitDrive::Reparked) => {}
            _ => panic!("the original owner terminal remains driveable"),
        }
    }
    assert!(!kernel.contains_resident(&dying));
    kernel
        .with_resident(&peer, |process| {
            assert_eq!(process.suspend_count(), 0);
            assert_eq!(process.selected_suspend_origin_count(&dying), 0);
            assert_ne!(process.status, ProcessStatus::Suspended);
        })
        .unwrap();
    // The original DOWN remains a signal until its bounded selected
    // fold publishes the mailbox message. Preserve FIFO while driving
    // the same retained fold through its admission retries.
    for _ in 0..64 {
        if kernel.resident_has_staged_ingress(&observer) {
            assert!(matches!(
                kernel.drain_selected_resident_staging(&observer, None),
                ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident: false
                } | ResidentStagedDrainOutcome::Drained {
                    retirement_incident: false
                }
            ));
        }
        if kernel
            .with_resident(&observer, |process| {
                process.inbox.signal_len() == 0 && process.resident_signal_fold_request().is_none()
            })
            .unwrap()
            && !kernel.resident_has_staged_ingress(&observer)
        {
            break;
        }
        kernel.drain_native_process_signals(&observer);
    }
    assert!(matches!(
        kernel.drain_selected_resident_staging(&observer, None),
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false,
        }
    ));
    assert!(!kernel.resident_has_staged_ingress(&observer));
    assert!(
        kernel
            .with_resident(&observer, |process| {
                process.inbox.signal_len() == 0 && process.resident_signal_fold_request().is_none()
            })
            .unwrap(),
        "the original named DOWN fold settles"
    );
    assert_eq!(
        kernel
            .test_take_mailbox_message(&observer)
            .unwrap()
            .expect("the earlier message remains first")
            .as_portable_small(),
        Some(71)
    );
    let down = kernel
        .test_take_mailbox_message(&observer)
        .unwrap()
        .expect("named monitor receives terminal DOWN");
    let erly_etf::Term::Tuple(ref fields) = dreamvm_etf::owned_to_etf(down).unwrap() else {
        panic!("DOWN is a tuple");
    };
    assert_eq!(fields.len(), 5);
    assert_eq!(
        fields[0],
        erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN"))
    );
    let erly_etf::Term::Tuple(object) = &fields[3] else {
        panic!("named DOWN retains name and node");
    };
    assert_eq!(object.len(), 2);
    assert_eq!(
        object[0],
        erly_etf::Term::Atom(erly_symbols::Atom::known("dying"))
    );
    assert_eq!(
        fields[4],
        erly_etf::Term::Atom(erly_symbols::Atom::known("normal"))
    );
    assert!(
        kernel
            .test_take_mailbox_message(&observer)
            .unwrap()
            .is_none()
    );
}

/// A fiber attachment key names one exact installation, not a pid.
///
/// The composite resident close detaches the payload by key after its
/// directory close claim. A stale key - a reinstalled fiber at the same
/// wire-equal pid - must not authorize that detach, or a close would
/// destroy a live successor's coroutine.
#[test]
fn a_stale_fiber_attachment_key_cannot_detach_a_reinstalled_fiber() {
    fn stub_fiber(label: &str) -> FiberFuture {
        FiberFuture::from_body(
            FiberBuild {
                label: label.to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            |_fiber| test_fiber_normal_completion!(),
        )
        .expect("fiber stack allocation")
    }

    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_fiber(stub_fiber("first"), SpawnOpts::default());
    let first = kernel
        .fibers
        .exact_key(&pid)
        .expect("the installed fiber has one exact key");
    let directory = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&pid)
        .expect("the fiber resident holds one directory generation");
    assert!(kernel.fibers.exact_terminal_matches(&pid, directory, first));

    // Reinstall at the same pid: the entry is replaced and the attachment
    // generation advances, so the retained key is stale.
    let replaced = kernel.fibers.insert(
        pid.clone(),
        directory,
        NativeFiber {
            future: stub_fiber("second"),
            resume: Resume::Start,
            park: NativeFiberPark::Ready,
            requests: None,
            #[cfg(not(feature = "beam"))]
            completed_without_live_roots: false,
            terminal_drop_probe: None,
        },
    );
    assert!(replaced.is_some(), "the fixture replaced the first fiber");
    let second = kernel
        .fibers
        .exact_key(&pid)
        .expect("the reinstalled fiber has one exact key");
    assert_ne!(first, second);

    assert!(!kernel.fibers.exact_terminal_matches(&pid, directory, first));
    assert!(kernel.fibers.take_exact(&pid, directory, first).is_none());
    assert!(
        kernel
            .fibers
            .exact_terminal_matches(&pid, directory, second)
    );
    let detached = kernel
        .fibers
        .take_exact(&pid, directory, second)
        .expect("the current exact key detaches its own fiber");
    assert!(kernel.fibers.exact_key(&pid).is_none());

    // The stale-key assertion deliberately exercised the registry below
    // the composite join. Restore a coherent attachment-free resident
    // before fixture destruction so Drop does not mistake that synthetic
    // mismatch for a production terminal state.
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the fixture Store remains coherent")
        .expect("the fiber resident remains live");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Taskless));
    lease.finish_parked();
    drop(detached);
}

#[cfg(not(feature = "beam"))]
#[test]
fn completed_native_fiber_stays_installed_until_composite_close() {
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(1).expect("the fixture process limit is valid"),
        PendingWorkLimits::new(),
    );
    kernel
        .claim_resident_home()
        .expect("the native fiber fixture starts on its Store home");
    let fiber = FiberFuture::from_body(
        FiberBuild {
            label: "exact-close".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        |_fiber| test_fiber_normal_completion!(),
    )
    .expect("the fixture allocates a fiber stack");
    let pid = kernel.spawn_fiber(fiber, SpawnOpts::default());
    let (status, is_fiber, off_heap) = kernel
        .with_resident(&pid, |process| {
            (
                process.status.clone(),
                process.flags.is_fiber,
                process.message_queue_data_off_heap(),
            )
        })
        .expect("the root native fiber is resident after publication");
    assert_eq!(status, ProcessStatus::TrapWaiting);
    assert!(is_fiber, "Store admission marks the native execution kind");
    assert!(
        off_heap,
        "root native fibers retain their required mailbox policy"
    );
    let directory = kernel.state().pid_directory_handle();
    let generation = directory
        .directory_generation(&pid)
        .expect("the native fiber resident is live");
    let key = kernel
        .fibers
        .exact_key(&pid)
        .expect("the native fiber has one exact attachment");
    let exited = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    kernel
        .fibers
        .get_mut(&pid)
        .expect("the native fiber remains installed before its poll")
        .install_terminal_drop_probe(Arc::clone(&exited), Arc::clone(&dropped), None);
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the native fiber Store remains coherent")
        .expect("the native fiber remains seated before its poll");
    lease
        .body_mut()
        .install_terminal_status_drop_probe(Arc::clone(&exited));
    lease.finish_parked();
    assert!(kernel.fibers.exact_terminal_matches(&pid, generation, key));

    assert_eq!(kernel.run_one(), RunResult::Progress);

    assert!(exited.load(Ordering::Acquire));
    assert!(dropped.load(Ordering::Acquire));
    assert!(!kernel.fibers.exact_terminal_matches(&pid, generation, key));
    assert!(directory.directory_generation(&pid).is_none());
    let replacement = kernel
        .try_spawn_resident(SpawnOpts::default())
        .expect("the native fiber composite close releases its +P seat");
    assert!(directory.directory_generation(&replacement).is_some());
}

#[cfg(not(feature = "beam"))]
#[test]
fn completed_native_fiber_waits_for_staged_arrival_before_owner_exit_retry() {
    let mut kernel = claimed_kernel();
    let entered = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&entered);
    let fiber = FiberFuture::from_body(
        FiberBuild {
            label: "staged-close".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |_fiber| {
            observed.fetch_add(1, Ordering::SeqCst);
            test_fiber_normal_completion!()
        },
    )
    .expect("the fixture allocates a fiber stack");
    let pid = kernel.spawn_fiber(fiber, SpawnOpts::default());
    let directory = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&pid)
        .expect("the native Fiber retains its directory generation");
    let key = kernel
        .fibers
        .exact_key(&pid)
        .expect("the native Fiber retains one attachment");

    let route = kernel
        .state()
        .prepare_resident_delivery_route(&pid)
        .unwrap()
        .expect("the live Fiber has one resident route");
    let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
        OwnedTerm::portable_small(17).unwrap(),
    )
    .into_local_message(
        false,
        dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
    );
    let delivery = route
        .prepare_user_message_recover(message)
        .unwrap_or_else(|_| panic!("the staged arrival is admitted"));
    assert!(
        kernel
            .with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            })
            .unwrap()
    );
    assert!(kernel.with_resident(&pid, |process| process.has_staged_arrival()) == Some(true));

    // Drive the Fiber directly so its selected terminal sees the accepted
    // arrival before the ordinary native turn drains that ingress prefix.
    assert!(kernel.drive_fibers());
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
    assert!(kernel.resident_has_pending_owner_exit(&pid));
    assert!(kernel.fibers.exact_terminal_matches(&pid, directory, key));
    assert!(
        kernel
            .fibers
            .get(&pid)
            .expect("the retained terminal still owns the completed Fiber")
            .completed_without_live_roots
    );

    // The next native turn services ingress and the retained terminal. It
    // must never poll the completed coroutine while its close is parked.
    kernel.run_one();
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    for _ in 0..32 {
        if !kernel.contains_resident(&pid) {
            break;
        }
        let due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("the original selected terminal retains its retry");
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
            None => panic!("the original owner exit remains driveable"),
        }
    }
    assert!(!kernel.contains_resident(&pid));
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    assert!(!kernel.fibers.exact_terminal_matches(&pid, directory, key));
}

/// Seat one taskless runtime resident in `store` and return its pid.
fn seat_runtime_resident(
    state: &mut dreamvm_process::ProcessState,
    store: &mut crate::resident_store::ResidentStore,
) -> DreamPid {
    let reserved = state
        .reserve_direct_process(SpawnOpts::default(), store.home())
        .expect("the fixture reserves a private active process");
    let (candidate, mut publication) = reserved
        .into_runtime_admission()
        .expect("a direct reservation carries a runtime admission");
    let pid = candidate.pid().clone();
    let seat = store
        .prepare_runtime_seat(
            candidate,
            &publication,
            crate::resident_store::ResidentExecution::Active(
                crate::resident_store::ActiveExecution::Taskless,
            ),
            crate::resident_store::InitialMembership::Parked,
        )
        .expect("the matching runtime seat preflights");
    let resident = seat.install();
    assert!(resident.try_publish(&mut publication));
    pid
}

struct CompositeTerminalFixture {
    state: dreamvm_process::ProcessState,
    store: crate::resident_store::ResidentStore,
    hosts: HostAttachmentStore,
    fibers: NativeFiberRegistry,
    directory: Arc<dreamvm_process::PidDirectory>,
}

impl CompositeTerminalFixture {
    fn new(limit: u32) -> Self {
        let state = dreamvm_process::ProcessState::new_with_runtime_limits(
            Arc::new(AtomTable::default()),
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            ProcessLimit::new(limit).expect("the fixture process limit is valid"),
        );
        let directory = state.pid_directory_handle();
        let identity_domain = state.identity_domain().clone();
        let mut store = crate::resident_store::ResidentStore::new(
            identity_domain.clone(),
            Arc::clone(&directory),
            0,
        );
        store
            .claim_current_thread()
            .expect("the terminal fixture stays on its owner thread");
        Self {
            state,
            store,
            hosts: HostAttachmentStore::new(identity_domain.clone()),
            fibers: NativeFiberRegistry::new(identity_domain),
            directory,
        }
    }

    fn seat_taskless(&mut self) -> DreamPid {
        seat_runtime_resident(&mut self.state, &mut self.store)
    }

    fn install_host(
        &mut self,
        pid: &DreamPid,
        host: Box<dyn dreamvm_rust_process::DriveRustProcess>,
    ) -> HostAttachmentKey {
        let directory = self
            .directory
            .directory_generation(pid)
            .expect("the fixture host resident is live");
        let prepared = self
            .hosts
            .prepare_active(host, directory)
            .expect("the fixture reserves host capacity");
        let key = self.hosts.install_prepared_active(prepared);
        let mut lease = self
            .store
            .lease_pid(pid)
            .expect("the fixture store remains coherent")
            .expect("the fixture host resident is seated");
        lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::RustHost(key),
        ));
        lease.finish_parked();
        key
    }

    fn install_fiber(&mut self, pid: &DreamPid, fiber: NativeFiber) -> FiberAttachmentKey {
        let directory = self
            .directory
            .directory_generation(pid)
            .expect("the fixture fiber resident is live");
        let prepared = self
            .fibers
            .prepare(pid.clone(), directory, fiber)
            .expect("the fixture reserves fiber capacity");
        let key = prepared.key();
        let installed = self.fibers.install_private(prepared);
        assert_eq!(installed.commit(), key);
        let mut lease = self
            .store
            .lease_pid(pid)
            .expect("the fixture store remains coherent")
            .expect("the fixture fiber resident is seated");
        lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::Fiber(key),
        ));
        lease.finish_parked();
        key
    }
}

struct CompositeTerminalHost {
    pid: DreamPid,
    disposition: dreamvm_rust_process::ExitDisposition,
    callback_panic: Option<&'static str>,
    drop_panic: Option<&'static str>,
    closed: bool,
    exited: Option<Arc<AtomicBool>>,
    exits: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
    reasons: Arc<std::sync::Mutex<Vec<OwnedTerm>>>,
    order: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl Drop for CompositeTerminalHost {
    fn drop(&mut self) {
        if let Some(exited) = &self.exited {
            assert!(
                exited.load(Ordering::Acquire),
                "the resident reaches Exited before its host is destroyed"
            );
        }
        self.drops.fetch_add(1, Ordering::SeqCst);
        self.order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push("host");
        if let Some(label) = self.drop_panic {
            panic!("{label}");
        }
    }
}

impl dreamvm_rust_process::DriveRustProcess for CompositeTerminalHost {
    fn pid(&self) -> &DreamPid {
        &self.pid
    }

    fn type_name(&self) -> &'static str {
        "CompositeTerminalHost"
    }

    fn drive(
        &mut self,
        _residents: &mut ResidentOps<'_, '_>,
    ) -> dreamvm_rust_process::DriveOutcome {
        unreachable!("a terminal fixture never drives its host")
    }

    fn has_pending_selected_message(&self) -> bool {
        false
    }

    fn exit_owned(&mut self, reason: OwnedTerm) -> dreamvm_rust_process::ExitDisposition {
        self.exits.fetch_add(1, Ordering::SeqCst);
        self.reasons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(reason);
        self.order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push("callback");
        if let Some(label) = self.callback_panic {
            panic!("{label}");
        }
        self.disposition
    }

    fn is_closed(&self) -> bool {
        self.closed
    }
}

struct CompositeHostProbe {
    exits: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
    reasons: Arc<std::sync::Mutex<Vec<OwnedTerm>>>,
    order: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

fn composite_host(
    pid: DreamPid,
    disposition: dreamvm_rust_process::ExitDisposition,
    callback_panic: Option<&'static str>,
    drop_panic: Option<&'static str>,
    exited: Option<Arc<AtomicBool>>,
) -> (
    Box<dyn dreamvm_rust_process::DriveRustProcess>,
    CompositeHostProbe,
) {
    composite_host_with_closed(pid, disposition, callback_panic, drop_panic, false, exited)
}

fn composite_host_with_closed(
    pid: DreamPid,
    disposition: dreamvm_rust_process::ExitDisposition,
    callback_panic: Option<&'static str>,
    drop_panic: Option<&'static str>,
    closed: bool,
    exited: Option<Arc<AtomicBool>>,
) -> (
    Box<dyn dreamvm_rust_process::DriveRustProcess>,
    CompositeHostProbe,
) {
    let exits = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let reasons = Arc::new(std::sync::Mutex::new(Vec::new()));
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    (
        Box::new(CompositeTerminalHost {
            pid,
            disposition,
            callback_panic,
            drop_panic,
            closed,
            exited,
            exits: Arc::clone(&exits),
            drops: Arc::clone(&drops),
            reasons: Arc::clone(&reasons),
            order: Arc::clone(&order),
        }),
        CompositeHostProbe {
            exits,
            drops,
            reasons,
            order,
        },
    )
}

fn panic_label(result: std::thread::Result<()>) -> String {
    let payload = result.expect_err("the fixture injects one contained panic");
    if let Some(label) = payload.downcast_ref::<&'static str>() {
        (*label).to_owned()
    } else if let Some(label) = payload.downcast_ref::<String>() {
        label.clone()
    } else {
        "non-string panic".to_owned()
    }
}

// These contained-close fixtures select detached holder roles directly;
// the kernel fixtures exercise the complete owner-exit fanout separately.
fn select_composite_owned_host_exit(
    prepared: &mut PreparedResidentTerminal,
    lease: &mut RunLease<'_>,
    hosts: &mut HostAttachmentStore,
    reason: OwnedTerm,
    kill: bool,
) -> Result<ResidentTerminalSelection, ResidentTerminalPrepareError> {
    let is_normal = reason
        .as_portable_atom()
        .is_some_and(|atom| atom.as_str() == "normal");
    if lease.body().startup_cleanup.is_some()
        && !lease.select_owned_startup_terminal(
            dreamvm_process::SelectedStartupCloseReason::from_owned(reason.clone()),
        )
    {
        return Err(ResidentTerminalPrepareError::StartupTerminalChanged);
    }
    prepared.startup_selected = true;
    let PreparedTerminalAttachment::RustHost(host) = &prepared.attachment else {
        return Err(ResidentTerminalPrepareError::HostTerminalNotRustHost);
    };
    hosts
        .select_terminal_exit_owned(
            host,
            dreamvm_process::SelectedRustHostCallbackReason::from_owned(reason.clone()),
            dreamvm_process::SelectedRustHostAttachmentReason::from_owned(reason),
            kill,
            if kill {
                crate::host_attachment::HostTerminalExitPolicy::UntrappableKill
            } else {
                crate::host_attachment::HostTerminalExitPolicy::Orderly
            },
            || {
                lease
                    .process_mut()
                    .transition_to_exiting(ExitStatusReason { is_normal })
            },
        )
        .map(|selection| match selection {
            HostTerminalSelection::Immediate => ResidentTerminalSelection::Continue,
            HostTerminalSelection::Deferred => ResidentTerminalSelection::Deferred,
        })
        .map_err(|()| ResidentTerminalPrepareError::HostTerminalChanged)
}

fn stub_native_fiber(label: &str) -> NativeFiber {
    NativeFiber {
        future: FiberFuture::from_body(
            FiberBuild {
                label: label.to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            |_fiber| test_fiber_normal_completion!(),
        )
        .expect("the fixture allocates a fiber stack"),
        resume: Resume::Start,
        park: NativeFiberPark::Ready,
        requests: None,
        #[cfg(not(feature = "beam"))]
        completed_without_live_roots: false,
        terminal_drop_probe: None,
    }
}

#[test]
fn composite_immediate_terminal_runs_callback_once_then_releases_capacity() {
    let mut fixture = CompositeTerminalFixture::new(1);
    let pid = fixture.seat_taskless();
    let exited = Arc::new(AtomicBool::new(false));
    let (host, probe) = composite_host(
        pid.clone(),
        dreamvm_rust_process::ExitDisposition::Immediate,
        None,
        None,
        Some(Arc::clone(&exited)),
    );
    fixture.install_host(&pid, host);
    let directory = Arc::clone(&fixture.directory);

    let CompositeTerminalFixture {
        store,
        hosts,
        fibers,
        ..
    } = &mut fixture;
    let mut lease = store
        .lease_pid(&pid)
        .expect("the fixture store remains coherent")
        .expect("the immediate host resident is seated");
    lease
        .body_mut()
        .install_terminal_status_drop_probe(Arc::clone(&exited));
    let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
        .expect("the complete terminal join prevalidates");
    assert_eq!(
        select_composite_owned_host_exit(
            &mut prepared,
            &mut lease,
            hosts,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
            false
        )
        .expect("the host terminal phase remains exact"),
        ResidentTerminalSelection::Continue
    );
    assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
    assert!(!hosts.contains(&pid));
    assert!(hosts.pids().all(|candidate| candidate != &pid));
    let (progressed, fatal) = hosts.drive_selected_with(
        |_, _| panic!("a terminal-pending host is not drivable"),
        |_, _, _| {},
    );
    assert!(!progressed);
    assert!(fatal.is_empty());
    assert!(
        finish_prepared_resident_terminal_with_test_claim(
            lease, prepared, hosts, fibers, &directory, false,
        )
        .is_ok()
    );

    assert!(exited.load(Ordering::Acquire));
    assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        *probe
            .order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec!["callback", "host"]
    );
    assert!(directory.directory_generation(&pid).is_none());
    let replacement = fixture.seat_taskless();
    assert!(directory.directory_generation(&replacement).is_some());
}

#[test]
fn closed_host_remains_exact_until_composite_close_releases_capacity() {
    let mut fixture = CompositeTerminalFixture::new(1);
    let pid = fixture.seat_taskless();
    let exited = Arc::new(AtomicBool::new(false));
    let (host, probe) = composite_host_with_closed(
        pid.clone(),
        dreamvm_rust_process::ExitDisposition::Immediate,
        None,
        None,
        true,
        Some(Arc::clone(&exited)),
    );
    let key = fixture.install_host(&pid, host);
    let generation = fixture
        .directory
        .directory_generation(&pid)
        .expect("the closed host resident is still live");
    let (progressed, fatal) = fixture.hosts.drive_selected_with(
        |_, _| {
            crate::host_attachment::SelectedHostServiceOutcome::Drive(Some(
                dreamvm_rust_process::DriveOutcome {
                    messages: 0,
                    detach_work_performed: 0,
                    receive_trace: None,
                    stop: dreamvm_rust_process::SelectedRustProcessDriveStop::Fatal(
                        dreamvm_rust_process::RustHostFatalExit::Closed,
                    ),
                },
            ))
        },
        |_, _, _| {},
    );
    assert!(!progressed);
    assert!(
        matches!(fatal.as_slice(), [(target, crate::host_attachment::SelectedHostDriveExit::RustFatal(dreamvm_rust_process::RustHostFatalExit::Closed))] if target == &pid)
    );
    assert!(fixture.hosts.exact_terminal_matches(&pid, generation, key));

    {
        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            directory,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the Store remains coherent")
            .expect("the closed host remains resident through terminal selection");
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the closed host still has its exact attachment");
        assert_eq!(
            select_composite_owned_host_exit(
                &mut prepared,
                &mut lease,
                hosts,
                OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                false
            )
            .expect("the exact host terminal remains installed"),
            ResidentTerminalSelection::Continue
        );
        assert!(
            finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, directory, false,
            )
            .is_ok()
        );
    }

    assert!(exited.load(Ordering::Acquire));
    assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    assert!(!fixture.hosts.exact_terminal_matches(&pid, generation, key));
    assert!(fixture.directory.directory_generation(&pid).is_none());
    let replacement = fixture.seat_taskless();
    assert!(
        fixture
            .directory
            .directory_generation(&replacement)
            .is_some()
    );
}

fn install_shutdown_fault_fixture(
    kernel: &mut ProcessKernel,
    host_panic: Option<&'static str>,
    startup_panic: Option<&'static str>,
    body_panic: bool,
) -> (
    DreamPid,
    Arc<dreamvm_process::PidDirectory>,
    Arc<crate::spawn_child::StartupCloseTicket>,
    Arc<AtomicBool>,
    CompositeHostProbe,
) {
    kernel
        .residents
        .claim_current_thread()
        .expect("the shutdown fixture starts on its Store home");
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let directory = kernel.state().pid_directory_handle();
    let generation = directory
        .directory_generation(&pid)
        .expect("the shutdown fixture resident is live");
    let exited = Arc::new(AtomicBool::new(false));
    let (host, probe) = composite_host(
        pid.clone(),
        dreamvm_rust_process::ExitDisposition::Deferred,
        None,
        host_panic,
        Some(Arc::clone(&exited)),
    );
    let prepared = kernel
        .host_attachments
        .prepare_active(host, generation)
        .expect("the shutdown fixture reserves its host attachment");
    let key = kernel.host_attachments.install_prepared_active(prepared);
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the shutdown fixture Store remains coherent")
        .expect("the shutdown fixture resident remains seated");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease
        .body_mut()
        .install_terminal_status_drop_probe(Arc::clone(&exited));
    if body_panic {
        lease.body_mut().install_terminal_body_drop_panic();
    }
    let mut cleanup = crate::spawn_child::ExactChildCleanup::new(
        pid.clone(),
        generation,
        crate::spawn_child::ChildExecutionKind::RustHost(key),
    );
    let ticket = cleanup.completion_ticket();
    if let Some(label) = startup_panic {
        cleanup.install_runtime_drop_panic(label);
    }
    lease.body_mut().startup_cleanup = Some(cleanup);
    lease.finish_parked();
    (pid, directory, ticket, exited, probe)
}

#[test]
fn shutdown_settles_recovery_and_every_resident_before_resuming_first_panic() {
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(2).expect("the fixture process limit is valid"),
        PendingWorkLimits::new(),
    );
    let (faulted, directory, ticket, faulted_exited, probe) = install_shutdown_fault_fixture(
        &mut kernel,
        Some("shutdown-host"),
        Some("shutdown-startup"),
        true,
    );
    let sibling = kernel.spawn_resident(SpawnOpts::default());
    let sibling_exited = Arc::new(AtomicBool::new(false));
    let mut sibling_lease = kernel
        .residents
        .lease_pid(&sibling)
        .expect("the shutdown sibling Store remains coherent")
        .expect("the shutdown sibling remains seated");
    sibling_lease
        .body_mut()
        .install_terminal_status_drop_probe(Arc::clone(&sibling_exited));
    sibling_lease.finish_parked();

    let abandoned = kernel
        .residents
        .lease_pid(&faulted)
        .expect("the shutdown fixture can arm one exact lease")
        .expect("the faulted resident remains seated");
    drop(abandoned);

    assert_eq!(
        panic_label(kernel.shutdown_residents_contained()),
        "shutdown-host"
    );
    assert!(faulted_exited.load(Ordering::Acquire));
    assert!(sibling_exited.load(Ordering::Acquire));
    assert!(ticket.is_completed());
    assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    assert!(directory.directory_generation(&faulted).is_none());
    assert!(directory.directory_generation(&sibling).is_none());

    let first_replacement = kernel
        .try_spawn_resident(SpawnOpts::default())
        .expect("the first shutdown close releases its +P seat");
    let second_replacement = kernel
        .try_spawn_resident(SpawnOpts::default())
        .expect("the second shutdown close releases its +P seat");
    assert!(directory.directory_generation(&first_replacement).is_some());
    assert!(
        directory
            .directory_generation(&second_replacement)
            .is_some()
    );
}

#[test]
fn kernel_drop_during_existing_panic_suppresses_sweep_panics() {
    let mut directory = None;
    let mut pid = None;
    let mut ticket = None;
    let mut exited = None;
    let mut probe = None;
    let original = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).expect("the fixture process limit is valid"),
            PendingWorkLimits::new(),
        );
        let (resident, resident_directory, startup, observed, host_probe) =
            install_shutdown_fault_fixture(
                &mut kernel,
                Some("suppressed-host"),
                Some("suppressed-startup"),
                true,
            );
        directory = Some(resident_directory);
        pid = Some(resident.clone());
        ticket = Some(startup);
        exited = Some(observed);
        probe = Some(host_probe);
        let _abandoned = kernel
            .residents
            .lease_pid(&resident)
            .expect("the unwind fixture can arm one exact lease")
            .expect("the unwind fixture resident remains seated");
        panic!("original-slot-panic");
    }));

    assert_eq!(panic_label(original), "original-slot-panic");
    let directory = directory.expect("the unwind fixture exports its directory");
    let pid = pid.expect("the unwind fixture exports its resident");
    assert!(directory.directory_generation(&pid).is_none());
    assert!(
        ticket
            .expect("the unwind fixture exports its startup ticket")
            .is_completed()
    );
    assert!(
        exited
            .expect("the unwind fixture exports its status probe")
            .load(Ordering::Acquire)
    );
    let probe = probe.expect("the unwind fixture exports its host probe");
    assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
}

#[test]
fn composite_deferred_terminal_retains_reason_without_repeating_callback() {
    let mut fixture = CompositeTerminalFixture::new(1);
    let pid = fixture.seat_taskless();
    let (host, probe) = composite_host(
        pid.clone(),
        dreamvm_rust_process::ExitDisposition::Deferred,
        None,
        Some("deferred-host"),
        None,
    );
    fixture.install_host(&pid, host);
    let directory = Arc::clone(&fixture.directory);

    {
        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the deferred host resident is seated");
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the live host terminal prevalidates");
        assert_eq!(
            select_composite_owned_host_exit(
                &mut prepared,
                &mut lease,
                hosts,
                OwnedTerm::portable_small(77).unwrap(),
                false
            )
            .expect("the host terminal phase remains exact"),
            ResidentTerminalSelection::Deferred
        );
        assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
        assert!(!hosts.contains(&pid));
        assert!(hosts.pids().all(|candidate| candidate != &pid));
        lease.finish_parked();
    }
    assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);

    let CompositeTerminalFixture {
        store,
        hosts,
        fibers,
        ..
    } = &mut fixture;
    let mut lease = store
        .lease_pid(&pid)
        .expect("the fixture store remains coherent")
        .expect("the deferred host resident remains seated");
    let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
        .expect("the exact deferred tombstone prevalidates");
    let PreparedTerminalAttachment::RustHost(host) = &prepared.attachment else {
        panic!("completion retains the exact host tombstone");
    };
    assert!(host.is_deferred());
    assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
    assert!(lease.retire_completed_startup_terminal());
    prepared.startup_selected = true;
    let reason = probe
        .reasons
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pop()
        .expect("one callback retains its detached reason");
    assert_eq!(
        dreamvm_etf::owned_to_etf(reason).unwrap(),
        erly_etf::Term::SmallInteger(77)
    );
    assert_eq!(
        panic_label(finish_prepared_resident_terminal_with_test_claim(
            lease, prepared, hosts, fibers, &directory, false,
        )),
        "deferred-host"
    );
    assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        *probe
            .order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec!["callback", "host"]
    );
    assert!(directory.directory_generation(&pid).is_none());
    let replacement = fixture.seat_taskless();
    assert!(directory.directory_generation(&replacement).is_some());
}

#[test]
fn startup_close_forces_deferred_registered_host_through_composite_completion() {
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(1).expect("the fixture process limit is valid"),
        PendingWorkLimits::new(),
    );
    kernel
        .claim_resident_home()
        .expect("the fixture starts on its Store home");
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let directory = kernel.state().pid_directory_handle();
    let generation = directory
        .directory_generation(&pid)
        .expect("the startup host resident is live");
    let exited = Arc::new(AtomicBool::new(false));
    let (host, probe) = composite_host(
        pid.clone(),
        dreamvm_rust_process::ExitDisposition::Deferred,
        None,
        None,
        None,
    );
    let prepared_host = kernel
        .host_attachments
        .prepare_active(host, generation)
        .expect("the startup fixture reserves its host attachment");
    let key = kernel
        .host_attachments
        .install_prepared_active(prepared_host);
    let kind = crate::spawn_child::ChildExecutionKind::RustHost(key);
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the startup fixture Store remains coherent")
        .expect("the startup host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease
        .body_mut()
        .install_terminal_status_drop_probe(Arc::clone(&exited));
    let cleanup = crate::spawn_child::ExactChildCleanup::new(pid.clone(), generation, kind);
    let ticket = cleanup.completion_ticket();
    lease.body_mut().startup_cleanup = Some(cleanup);
    lease.finish_parked();

    let name = kernel
        .atom_table
        .intern("deferred_startup_close")
        .expect("atom capacity");
    kernel
        .register_child_name(name.clone(), pid.clone())
        .expect("the startup host registers its exact name");

    // A request with the same resident identity but a different ticket has
    // no terminal authority. Its own waiter completes while the installed
    // cleanup and resident remain untouched.
    let stale_cleanup = crate::spawn_child::ExactChildCleanup::new(pid.clone(), generation, kind);
    let stale_ticket = stale_cleanup.completion_ticket();
    assert!(
        kernel
            .select_startup_close_request(
                &pid,
                generation,
                kind,
                ExitReason::SystemLimit,
                &stale_ticket,
            )
            .expect("a stale startup request is rejected without mutation")
            .is_none()
    );
    assert!(stale_ticket.is_completed());
    assert!(!ticket.is_completed());
    assert_eq!(
        kernel.state().whereis_name(&name),
        Some(RegName::Pid(pid.clone()))
    );
    assert!(
        kernel
            .host_attachments
            .exact_terminal_matches(&pid, generation, key)
    );

    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let tag = builder.atom(erly_symbols::Atom::known("init_failed"))?;
        let detail = builder.small(73)?;
        let reason = builder.tuple(&[tag, detail])?;
        builder.select_result(reason)
    })
    .expect("the startup reason plan is valid");
    let (init_reason, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        kernel.state.term_domain_lease(),
        plan,
        |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
    )
    .unwrap_or_else(|_| panic!("the startup reason builds in its actual term domain"));
    assert!(!incident);
    let selected = kernel
        .select_owned_startup_close_request(
            &pid,
            generation,
            kind,
            dreamvm_process::SelectedStartupCloseReason::from_owned(init_reason),
            &ticket,
        )
        .expect("the exact startup close prevalidates");
    let selected = match selected {
        ResidentTerminalStart::Prepared(selected) => selected,
        #[cfg(feature = "beam")]
        ResidentTerminalStart::Deferred => {
            assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
            assert!(!ticket.is_completed());
            let due = kernel
                .pending_owner_exit_retry_deadline()
                .expect("the selected startup reason retains its indexed owner-exit purpose");
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(selected)) => selected,
                _ => panic!("the startup purpose prepares its exact owned terminal fanout"),
            }
        }
        _ => panic!("the exact startup close retains its owned terminal fanout"),
    };

    assert!(!ticket.is_completed());
    assert_eq!(kernel.state().whereis_name(&name), None);
    assert_eq!(directory.directory_generation(&pid), None);
    assert!(
        kernel
            .host_attachments
            .exact_terminal_matches(&pid, generation, key),
        "immediate host payload remains attached until physical close"
    );
    assert!(
        !exited.load(Ordering::Acquire),
        "the prepared resident still awaits physical close"
    );
    assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 0);
    let mut reasons = probe
        .reasons
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(reasons.len(), 1);
    let reason = reasons.pop().expect("one startup callback owns its reason");
    assert_eq!(
        dreamvm_etf::owned_to_etf(reason).unwrap(),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("init_failed")),
            erly_etf::Term::SmallInteger(73),
        ])
    );
    drop(reasons);

    kernel.finish_prepared_selected_resident_terminal(selected);

    assert!(ticket.is_completed());
    assert_eq!(kernel.state().whereis_name(&name), None);
    assert!(directory.directory_generation(&pid).is_none());
    assert!(kernel.host_attachments.is_empty());
    assert_eq!(kernel.resident_count(), 0);
    assert!(exited.load(Ordering::Acquire));
    assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);

    let replacement = kernel
        .try_spawn_resident(SpawnOpts::default())
        .expect("the composite startup close returns the sole +P seat");
    assert!(directory.directory_generation(&replacement).is_some());

    // A late request for the retired generation completes only its stale
    // ticket and cannot close the replacement resident.
    let late_cleanup = crate::spawn_child::ExactChildCleanup::new(pid.clone(), generation, kind);
    let late_ticket = late_cleanup.completion_ticket();
    assert!(
        kernel
            .select_startup_close_request(&pid, generation, kind, ExitReason::Kill, &late_ticket,)
            .expect("the retired generation is a stale close")
            .is_none()
    );
    assert!(late_ticket.is_completed());
    assert!(kernel.resident_pid(&replacement).is_some());
    kernel.exit_process(&replacement, ExitReason::Kill);
}

#[test]
fn composite_halt_closes_multiple_hosts_without_callbacks() {
    let mut fixture = CompositeTerminalFixture::new(3);
    let mut residents = Vec::new();
    for _ in 0..3 {
        let pid = fixture.seat_taskless();
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            None,
            None,
        );
        fixture.install_host(&pid, host);
        residents.push((pid, probe));
    }
    let directory = Arc::clone(&fixture.directory);

    for (pid, probe) in &residents {
        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(pid)
            .expect("the fixture store remains coherent")
            .expect("the halted host resident is seated");
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the halted host terminal prevalidates");
        assert!(
            lease.retire_completed_startup_terminal()
                || lease.select_owned_startup_terminal(
                    dreamvm_process::SelectedStartupCloseReason::from_owned(
                        OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                    ),
                )
        );
        prepared.startup_selected = true;
        assert!(
            finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, &directory, true,
            )
            .is_ok()
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert!(directory.directory_generation(pid).is_none());
    }
    assert!(fixture.store.resident_pids().unwrap().is_empty());
}

fn run_composite_host_fault_case(
    callback_panic: Option<&'static str>,
    host_panic: Option<&'static str>,
    startup_panic: Option<&'static str>,
    body_panic: Option<&'static str>,
) -> String {
    let mut fixture = CompositeTerminalFixture::new(1);
    let pid = fixture.seat_taskless();
    let exited = Arc::new(AtomicBool::new(false));
    let (host, _probe) = composite_host(
        pid.clone(),
        dreamvm_rust_process::ExitDisposition::Immediate,
        callback_panic,
        host_panic,
        Some(Arc::clone(&exited)),
    );
    let key = fixture.install_host(&pid, host);
    let directory = Arc::clone(&fixture.directory);
    let generation = directory
        .directory_generation(&pid)
        .expect("the faulted resident starts live");

    let CompositeTerminalFixture {
        store,
        hosts,
        fibers,
        ..
    } = &mut fixture;
    let mut lease = store
        .lease_pid(&pid)
        .expect("the fixture store remains coherent")
        .expect("the faulted host resident is seated");
    lease
        .body_mut()
        .install_terminal_status_drop_probe(Arc::clone(&exited));
    if body_panic.is_some() {
        lease.body_mut().install_terminal_body_drop_panic();
    }
    let ticket = startup_panic.map(|label| {
        let mut cleanup = crate::spawn_child::ExactChildCleanup::new(
            pid.clone(),
            generation,
            crate::spawn_child::ChildExecutionKind::RustHost(key),
        );
        let ticket = cleanup.completion_ticket();
        cleanup.install_runtime_drop_panic(label);
        lease.body_mut().startup_cleanup = Some(cleanup);
        ticket
    });
    let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
        .expect("the faulted terminal join still prevalidates");
    assert_eq!(
        select_composite_owned_host_exit(
            &mut prepared,
            &mut lease,
            hosts,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
            false
        )
        .expect("callback panic is retained instead of escaping selection"),
        ResidentTerminalSelection::Continue
    );
    let label = panic_label(finish_prepared_resident_terminal_with_test_claim(
        lease, prepared, hosts, fibers, &directory, false,
    ));
    assert!(exited.load(Ordering::Acquire));
    assert!(directory.directory_generation(&pid).is_none());
    if let Some(ticket) = ticket {
        assert!(
            ticket.is_completed(),
            "a faulted terminal cannot strand its startup waiter"
        );
    }
    let replacement = fixture.seat_taskless();
    assert!(directory.directory_generation(&replacement).is_some());
    label
}

#[test]
fn composite_terminal_faults_resume_the_chronologically_first_panic_last() {
    let cases = [
        (Some("callback"), None, None, None, "callback"),
        (None, None, Some("startup"), None, "startup"),
        (
            None,
            None,
            None,
            Some("body"),
            "injected resident-body destructor panic",
        ),
        (
            Some("callback"),
            Some("host"),
            Some("startup"),
            Some("body"),
            "callback",
        ),
    ];
    for (callback, host, startup, body, expected) in cases {
        assert_eq!(
            run_composite_host_fault_case(callback, host, startup, body),
            expected
        );
    }
}

#[test]
fn composite_kill_forces_a_deferred_host_into_immediate_close() {
    let mut fixture = CompositeTerminalFixture::new(1);
    let pid = fixture.seat_taskless();
    let (host, probe) = composite_host(
        pid.clone(),
        dreamvm_rust_process::ExitDisposition::Deferred,
        None,
        None,
        None,
    );
    fixture.install_host(&pid, host);
    let directory = Arc::clone(&fixture.directory);
    let CompositeTerminalFixture {
        store,
        hosts,
        fibers,
        ..
    } = &mut fixture;
    let mut lease = store
        .lease_pid(&pid)
        .expect("the fixture store remains coherent")
        .expect("the killed host resident is seated");
    let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
        .expect("the killed host terminal prevalidates");
    assert_eq!(
        select_composite_owned_host_exit(
            &mut prepared,
            &mut lease,
            hosts,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("killed")),
            true
        )
        .expect("kill retains the exact host terminal"),
        ResidentTerminalSelection::Continue
    );
    assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 0);
    assert!(
        finish_prepared_resident_terminal_with_test_claim(
            lease, prepared, hosts, fibers, &directory, false,
        )
        .is_ok()
    );
    assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
}

fn faulting_native_fiber(
    exited: Arc<AtomicBool>,
    observed: Arc<AtomicBool>,
    panic: Option<&'static str>,
) -> NativeFiber {
    let mut fiber = NativeFiber {
        future: FiberFuture::from_body(
            FiberBuild {
                label: "terminal-fiber".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            |_fiber| test_fiber_normal_completion!(),
        )
        .expect("the fixture allocates a fiber stack"),
        resume: Resume::Start,
        park: NativeFiberPark::Ready,
        requests: None,
        #[cfg(not(feature = "beam"))]
        completed_without_live_roots: false,
        terminal_drop_probe: None,
    };
    fiber.install_terminal_drop_probe(exited, observed, panic);
    fiber
}

#[test]
fn composite_fiber_terminal_stays_on_home_and_precedes_body_destruction() {
    let mut fixture = CompositeTerminalFixture::new(1);
    let pid = fixture.seat_taskless();
    let exited = Arc::new(AtomicBool::new(false));
    let fiber_dropped = Arc::new(AtomicBool::new(false));
    let fiber = faulting_native_fiber(
        Arc::clone(&exited),
        Arc::clone(&fiber_dropped),
        Some("fiber"),
    );
    fixture.install_fiber(&pid, fiber);
    let directory = Arc::clone(&fixture.directory);
    let CompositeTerminalFixture {
        store,
        hosts,
        fibers,
        ..
    } = &mut fixture;
    let mut lease = store
        .lease_pid(&pid)
        .expect("the fixture store remains coherent")
        .expect("the fiber resident is seated");
    lease
        .body_mut()
        .install_terminal_status_drop_probe(Arc::clone(&exited));
    lease.body_mut().install_terminal_body_drop_panic();
    let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
        .expect("the exact fiber terminal prevalidates");
    assert!(matches!(
        prepared.select_exit_selected(&mut lease, ExitReason::Normal),
        Ok(ExitReason::Normal)
    ));
    assert_eq!(
        panic_label(finish_prepared_resident_terminal_with_test_claim(
            lease, prepared, hosts, fibers, &directory, false,
        )),
        "fiber"
    );
    assert!(fiber_dropped.load(Ordering::Acquire));
    assert!(directory.directory_generation(&pid).is_none());
    let replacement = fixture.seat_taskless();
    assert!(directory.directory_generation(&replacement).is_some());
}

#[test]
fn composite_fiber_preflight_rejects_a_stale_registry_directory_without_mutation() {
    let mut fixture = CompositeTerminalFixture::new(2);
    let pid = fixture.seat_taskless();
    let sibling = fixture.seat_taskless();
    let directory = fixture
        .directory
        .directory_generation(&pid)
        .expect("the fiber resident is live");
    let stale_directory = fixture
        .directory
        .directory_generation(&sibling)
        .expect("the sibling supplies a distinct directory generation");
    assert_ne!(directory, stale_directory);

    let stale = fixture
        .fibers
        .prepare(
            pid.clone(),
            stale_directory,
            stub_native_fiber("stale-directory"),
        )
        .expect("the registry can represent the corrupted stale join");
    let stale_key = stale.key();
    let installed = fixture.fibers.install_private(stale);
    assert_eq!(installed.commit(), stale_key);
    let current_key = FiberAttachmentKey::validated(
        fixture.state.identity_domain(),
        &pid,
        directory,
        stale_key.attachment_generation(),
    )
    .expect("the test cleanup can restore the current directory join");

    let CompositeTerminalFixture {
        store,
        hosts,
        fibers,
        directory: pid_directory,
        ..
    } = &mut fixture;
    let mut lease = store
        .lease_pid(&pid)
        .expect("the fixture store remains coherent")
        .expect("the stale-directory resident is seated");
    lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
        crate::resident_store::ActiveExecution::Fiber(stale_key),
    ));
    #[cfg(not(feature = "beam"))]
    {
        lease.body_mut().startup_cleanup = Some(crate::spawn_child::ExactChildCleanup::new(
            pid.clone(),
            directory,
            crate::spawn_child::ChildExecutionKind::NativeFiber,
        ));
    }
    let startup_ticket = lease
        .body()
        .startup_cleanup
        .as_ref()
        .map(crate::spawn_child::ExactChildCleanup::completion_ticket);

    assert!(matches!(
        prepare_resident_terminal(&lease, hosts, fibers),
        Err(ResidentTerminalPrepareError::Resident(
            ResidentSeatError::StaleDirectory
        ))
    ));
    assert_eq!(lease.process().pid, pid);
    assert!(matches!(lease.process().status, ProcessStatus::Runnable));
    assert_eq!(lease.address().directory_generation(), directory);
    assert_eq!(
        lease.terminal_attachment_for_test(),
        crate::resident_store::ResidentTerminalAttachment::Fiber(stale_key),
        "preflight cannot repair the resident-side stale token"
    );
    assert_eq!(
        pid_directory.directory_generation(&pid),
        Some(directory),
        "preflight cannot claim the PID directory"
    );
    assert!(
        fibers.exact_terminal_matches(&pid, stale_directory, stale_key),
        "the former key-derived condition would admit the stale join"
    );
    assert!(
        !fibers.exact_terminal_matches(&pid, directory, stale_key),
        "the current lease directory rejects that otherwise exact stale join"
    );
    match (
        startup_ticket.as_ref(),
        lease.body().startup_cleanup.as_ref(),
    ) {
        (Some(before), Some(after)) => {
            assert!(Arc::ptr_eq(before, &after.completion_ticket()));
            assert!(!before.is_completed());
        }
        (None, None) => {}
        _ => panic!("preflight cannot change startup cleanup ownership"),
    }
    // Repair only the deliberately corrupted resident fixture so its lease
    // can return through the ordinary invariant-checked path.
    lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
        crate::resident_store::ActiveExecution::Fiber(current_key),
    ));
    lease.finish_parked();
    assert!(
        store
            .resident_pids()
            .expect("the rejected store remains coherent")
            .contains(&pid),
        "the rejected terminal leaves the resident published"
    );
}

#[test]
fn composite_preflight_rejects_mismatched_joins_without_claiming_or_detaching() {
    // A missing host attachment is rejected while both lease and directory
    // remain live.
    let mut missing = CompositeTerminalFixture::new(2);
    let missing_pid = missing.seat_taskless();
    let other_pid = missing.seat_taskless();
    let missing_generation = missing
        .directory
        .directory_generation(&missing_pid)
        .expect("the missing-host fixture is live");
    let missing_key = HostAttachmentKey::validated(
        missing.state.identity_domain(),
        &missing_pid,
        missing_generation,
    )
    .expect("the missing-host key is locally shaped");
    let mut missing_lease = missing
        .store
        .lease_pid(&missing_pid)
        .expect("the fixture store remains coherent")
        .expect("the missing-host resident is seated");
    missing_lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
        crate::resident_store::ActiveExecution::RustHost(missing_key),
    ));
    assert!(matches!(
        prepare_resident_terminal(&missing_lease, &missing.hosts, &missing.fibers),
        Err(ResidentTerminalPrepareError::MissingHostAttachment)
    ));
    let stale_generation = missing
        .directory
        .directory_generation(&other_pid)
        .expect("the sibling fixture supplies a distinct generation");
    assert_ne!(missing_generation, stale_generation);
    let stale_key = HostAttachmentKey::validated(
        missing.state.identity_domain(),
        &missing_pid,
        stale_generation,
    )
    .expect("the stale key retains local PID shape");
    missing_lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
        crate::resident_store::ActiveExecution::RustHost(stale_key),
    ));
    assert!(matches!(
        prepare_resident_terminal(&missing_lease, &missing.hosts, &missing.fibers),
        Err(ResidentTerminalPrepareError::Resident(
            ResidentSeatError::StaleDirectory
        ))
    ));
    missing_lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
        crate::resident_store::ActiveExecution::RustHost(missing_key),
    ));
    let cleanup = crate::spawn_child::ExactChildCleanup::new(
        missing_pid.clone(),
        missing_generation,
        crate::spawn_child::ChildExecutionKind::RustHost(stale_key),
    );
    missing_lease.body_mut().startup_cleanup = Some(cleanup);
    assert!(matches!(
        prepare_resident_terminal(&missing_lease, &missing.hosts, &missing.fibers),
        Err(ResidentTerminalPrepareError::StartupCleanupMismatch)
    ));
    assert_eq!(
        missing.directory.directory_generation(&missing_pid),
        Some(missing_generation)
    );
    assert!(matches!(
        missing_lease.process().status,
        ProcessStatus::Runnable
    ));
    missing_lease.finish_parked();

    // An opposite-kind entry cannot coexist with a host resident.
    let mut opposite = CompositeTerminalFixture::new(1);
    let opposite_pid = opposite.seat_taskless();
    let (host, _probe) = composite_host(
        opposite_pid.clone(),
        dreamvm_rust_process::ExitDisposition::Immediate,
        None,
        None,
        None,
    );
    let host_key = opposite.install_host(&opposite_pid, host);
    let generation = opposite
        .directory
        .directory_generation(&opposite_pid)
        .expect("the opposite-kind fixture is live");
    let _ = opposite.fibers.insert(
        opposite_pid.clone(),
        generation,
        stub_native_fiber("opposite"),
    );
    let opposite_fiber_key = opposite
        .fibers
        .exact_key(&opposite_pid)
        .expect("the opposite fiber is installed");
    let opposite_lease = opposite
        .store
        .lease_pid(&opposite_pid)
        .expect("the fixture store remains coherent")
        .expect("the opposite-kind resident is seated");
    assert!(matches!(
        prepare_resident_terminal(&opposite_lease, &opposite.hosts, &opposite.fibers),
        Err(ResidentTerminalPrepareError::UnexpectedFiberAttachment)
    ));
    assert!(
        opposite
            .hosts
            .exact_terminal_matches(&opposite_pid, generation, host_key)
    );
    assert!(
        opposite
            .fibers
            .exact_terminal_matches(&opposite_pid, generation, opposite_fiber_key)
    );
    assert!(matches!(
        opposite_lease.process().status,
        ProcessStatus::Runnable
    ));
    opposite_lease.finish_parked();

    // Replacing a fiber advances its attachment generation. The retained
    // resident key cannot detach the successor.
    let mut successor = CompositeTerminalFixture::new(1);
    let successor_pid = successor.seat_taskless();
    let old_key = successor.install_fiber(&successor_pid, stub_native_fiber("old"));
    let generation = successor
        .directory
        .directory_generation(&successor_pid)
        .expect("the successor fixture is live");
    assert!(
        successor
            .fibers
            .insert(
                successor_pid.clone(),
                generation,
                stub_native_fiber("successor")
            )
            .is_some()
    );
    let successor_key = successor
        .fibers
        .exact_key(&successor_pid)
        .expect("the successor fiber has a fresh key");
    assert_ne!(old_key, successor_key);
    let successor_lease = successor
        .store
        .lease_pid(&successor_pid)
        .expect("the fixture store remains coherent")
        .expect("the stale-key resident is seated");
    assert!(matches!(
        prepare_resident_terminal(&successor_lease, &successor.hosts, &successor.fibers),
        Err(ResidentTerminalPrepareError::MissingFiberAttachment)
    ));
    assert!(
        successor
            .fibers
            .exact_terminal_matches(&successor_pid, generation, successor_key),
        "preflight cannot detach the live successor"
    );
    assert_eq!(
        successor.directory.directory_generation(&successor_pid),
        Some(generation)
    );
    successor_lease.finish_parked();

    // An attachment-free resident rejects any registry payload.
    let mut none = CompositeTerminalFixture::new(1);
    let none_pid = none.seat_taskless();
    let generation = none
        .directory
        .directory_generation(&none_pid)
        .expect("the attachment-free fixture is live");
    let (host, _probe) = composite_host(
        none_pid.clone(),
        dreamvm_rust_process::ExitDisposition::Immediate,
        None,
        None,
        None,
    );
    let prepared_host = none
        .hosts
        .prepare_active(host, generation)
        .expect("the stray host reserves capacity");
    let stray_key = none.hosts.install_prepared_active(prepared_host);
    let none_lease = none
        .store
        .lease_pid(&none_pid)
        .expect("the fixture store remains coherent")
        .expect("the attachment-free resident is seated");
    assert!(matches!(
        prepare_resident_terminal(&none_lease, &none.hosts, &none.fibers),
        Err(ResidentTerminalPrepareError::UnexpectedHostAttachment)
    ));
    assert!(
        none.hosts
            .exact_terminal_matches(&none_pid, generation, stray_key)
    );
    assert_eq!(
        none.directory.directory_generation(&none_pid),
        Some(generation)
    );
    none_lease.finish_parked();
}

#[cfg(feature = "beam")]
fn install_test_beam_execution(
    lease: &mut crate::resident_store::RunLease<'_>,
    state: &dreamvm_process::ProcessState,
) {
    let pid = lease.process().pid.clone();
    let module = crate::portable_return_test_module("lease_projection_test");
    let activated = crate::activate_test_module_for_state(state, module);
    let interp = lease.with_exact_resident(|_resident, heap| {
        InterpreterProcess::new_in_term_scope(pid.clone(), heap)
    });
    lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
        crate::resident_store::ActiveExecution::Beam(crate::resident_store::BeamTaskOwner::new(
            crate::Task::new(pid, interp, activated),
        )),
    ));
}

#[cfg(feature = "beam")]
fn selected_parked_trap_kernel() -> (ProcessKernel, DreamPid) {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the trap fixture Store remains coherent")
        .expect("the trap fixture resident remains seated");
    install_test_beam_execution(&mut lease, &kernel.state);
    lease.process_mut().status = ProcessStatus::TrapWaiting;
    lease.finish_parked();
    (kernel, pid)
}

#[cfg(feature = "beam")]
fn selected_trap_resident_snapshot(
    kernel: &mut ProcessKernel,
    pid: &DreamPid,
) -> (ProcessStatus, bool, usize, Option<i64>) {
    let mut lease = kernel
        .residents
        .lease_pid(pid)
        .expect("the trap snapshot Store remains coherent")
        .expect("the trap snapshot resident remains seated");
    let snapshot = lease
        .with_active_beam(|scope| {
            let (task, mut heap_scope, _store, resident) = scope.into_parts();
            let mut x0 = None;
            task.interp.visit_execution_roots_mut(
                dreamvm_interp::InterpreterExecutionRootLifecycle::Running {
                    x_extent: 1,
                    y_extent: 0,
                },
                |role, word| {
                    if role == dreamvm_interp::InterpreterExecutionRootRole::XRegister {
                        x0 = Some(*word);
                    }
                },
                |_, _, _, _, _| {},
                |_, _, _, _| {},
                |_, _, _, _| {},
                |_, _, _, _, _| {},
                |_, _, _, _, _, _| {},
            );
            let x0 = x0.expect("the parked trap retains X0 in its interpreter inventory");
            let value = if heap_scope
                .is_non_value(x0)
                .expect("X0 remains in the exact resident owner")
            {
                None
            } else {
                heap_scope
                    .with_term_ref(x0, |value| value.as_small())
                    .expect("X0 remains an exact resident value")
            };
            (
                resident.process().status.clone(),
                resident.process().pending_trap.is_some(),
                task.interp.resident_exception_root_count(),
                value,
            )
        })
        .expect("the trap snapshot names a BEAM resident");
    lease
        .restore_origin()
        .expect("the trap snapshot restores exact resident membership");
    snapshot
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
struct SelectedListDirTestReturn;

#[cfg(all(feature = "beam", feature = "test-observability"))]
impl dreamvm_error::RootlessReturnPlan for SelectedListDirTestReturn {
    fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let value = builder.small(73)?;
            builder.select_result(value)
        })
    }
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
struct SelectedListDirTestDestination<'a> {
    kernel: &'a mut ProcessKernel,
    pid: &'a DreamPid,
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
impl dreamvm_error::ResumeDestination for SelectedListDirTestDestination<'_> {
    fn install_return_term(
        &mut self,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        self.kernel.install_parked_trap_return(self.pid, plan)
    }

    fn install_prim_file_list_dir_return(
        &mut self,
        request: dreamvm_error::PrimFileListDirResumeRequest,
    ) -> Result<(), dreamvm_error::PrimFileListDirResumeRejection> {
        self.kernel
            .install_parked_prim_file_list_dir_return(self.pid, request)
    }

    fn install_raise_term(
        &mut self,
        _class: dreamvm_error::Class,
        _plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        Err(dreamvm_error::ResumeFailure::new(
            dreamvm_error::ResumeFailureKind::Install,
            false,
        ))
    }

    fn install_raise_owned_exception(
        &mut self,
        _exception: dreamvm_error::OwnedException,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        Err(dreamvm_error::ResumeFailure::new(
            dreamvm_error::ResumeFailureKind::Install,
            false,
        ))
    }
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[test]
fn selected_list_dir_refusal_retries_without_warning_or_return_publication() {
    use dreamvm_error::{ResumeContext, ResumeContextTerminal};

    let (mut kernel, pid) = selected_parked_trap_kernel();
    let logger = kernel.spawn_resident(SpawnOpts::default());
    let logger_name = AtomIndex::pack(erly_symbols::Atom::known("logger"), 0, 0);
    kernel
        .with_resident_ops(|residents| residents.register_name(logger_name, logger.clone()))
        .expect("the fixture registers its logger");
    ProcessKernel::test_force_next_prim_file_list_dir_prepublication_refusal();
    assert_eq!(
        ProcessKernel::test_take_prim_file_list_dir_resume_observation(),
        (0, 0)
    );

    let warning = dreamvm_error::FilenameWarning::new(
        pid.clone(),
        b"bad_\xff_name".to_vec().into_boxed_slice(),
    );
    let disposition = {
        let mut destination = SelectedListDirTestDestination {
            kernel: &mut kernel,
            pid: &pid,
        };
        let mut context = ResumeContext::new(&mut destination);
        let disposition = context
            .return_prim_file_list_dir(vec![warning], Box::new(SelectedListDirTestReturn))
            .expect("the first destination attempt retains its request");
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
        disposition
    };
    assert!(disposition.retrying());
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid),
        (ProcessStatus::TrapWaiting, false, 0, None)
    );
    assert_eq!(
        kernel
            .with_resident(&logger, |process| process.inbox.message_len())
            .expect("the logger remains live"),
        0
    );
    assert_eq!(
        ProcessKernel::test_take_prim_file_list_dir_resume_observation(),
        (1, 0)
    );

    let recipe = disposition.into_retry().expect("the retry owns its recipe");
    let disposition = {
        let mut destination = SelectedListDirTestDestination {
            kernel: &mut kernel,
            pid: &pid,
        };
        let mut context = ResumeContext::new(&mut destination);
        let disposition = recipe
            .resume(&mut context)
            .expect("the retry reaches one terminal");
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        disposition
    };
    assert!(disposition.returned());
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid),
        (ProcessStatus::TrapWaiting, false, 0, Some(73))
    );
    assert!(
        kernel.resident_has_staged_ingress(&logger),
        "the accepted warning remains in the logger's original ingress"
    );
    assert!(
        matches!(
            kernel.drain_selected_resident_staging(&logger, None),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false
            }
        ),
        "the original logger consumer installs the warning once"
    );
    assert_eq!(
        kernel
            .with_resident(&logger, |process| process.inbox.message_len())
            .expect("the logger remains live"),
        1
    );
    assert_eq!(
        ProcessKernel::test_take_prim_file_list_dir_resume_observation(),
        (1, 1)
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_trap_return_publishes_before_one_runnable_terminal() {
    let (mut kernel, pid) = selected_parked_trap_kernel();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        debug_assert!(roots.is_empty());
        let result = builder.small(73)?;
        builder.select_result(result)
    })
    .expect("the rootless return plan is valid");

    kernel
        .install_parked_trap_return(&pid, plan)
        .expect("the exact trap destination accepts its return");
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid),
        (ProcessStatus::TrapWaiting, false, 0, Some(73)),
        "destination publication does not expose a runnable resident"
    );
    assert!(kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Returned));
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid).0,
        ProcessStatus::Runnable
    );
    assert!(
        !kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Returned),
        "a consumed latch cannot queue the resident or advance its body twice"
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_trap_rejection_preserves_the_unpublished_destination() {
    let (mut kernel, pid) = selected_parked_trap_kernel();
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the fixture Store remains coherent")
        .expect("the fixture resident remains live");
    lease.process_mut().status = ProcessStatus::Waiting;
    lease.finish_parked();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        debug_assert!(roots.is_empty());
        let result = builder.small(91)?;
        builder.select_result(result)
    })
    .expect("the rejected rootless plan is valid");

    let failure = kernel
        .install_parked_trap_return(&pid, plan)
        .expect_err("a non-trap resident rejects the destination");
    assert_eq!(
        failure.kind(),
        dreamvm_error::ResumeFailureKind::DestinationUnavailable
    );
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid),
        (ProcessStatus::Waiting, false, 0, None),
        "prepublication rejection preserves status, roots, and X0"
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_owned_role_raise_joins_complete_inventory_before_publication() {
    let (mut kernel, pid) = selected_parked_trap_kernel();
    let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let tag = builder.existing(
            roots
                .first()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let detail = builder.existing(
            roots
                .get(1)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let reason = builder.tuple(&[tag, detail])?;
        builder.select_result(reason)
    })
    .expect("the two-role exit reason plan is valid");

    kernel
        .install_parked_trap_owned_fresh_exception(
            &pid,
            dreamvm_error::Class::Exit,
            vec![
                OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown")),
                OwnedTerm::portable_small(73).unwrap(),
            ],
            plan,
        )
        .expect("the exact parked resident accepts the owned-role raise");
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid),
        (ProcessStatus::TrapWaiting, false, 1, None),
        "the complete exception publishes while the resident remains parked"
    );
    assert!(kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Raised));
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid).0,
        ProcessStatus::Runnable
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_owned_role_raise_rejection_publishes_no_partial_exception() {
    let (mut kernel, pid) = selected_parked_trap_kernel();
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the fixture Store remains coherent")
        .expect("the fixture resident remains live");
    lease.process_mut().status = ProcessStatus::Waiting;
    lease.finish_parked();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let reason = builder.existing(
            roots
                .first()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        builder.select_result(reason)
    })
    .expect("the rejected exit reason plan is valid");

    let failure = kernel
        .install_parked_trap_owned_fresh_exception(
            &pid,
            dreamvm_error::Class::Exit,
            vec![OwnedTerm::portable_atom(erly_symbols::Atom::known(
                "shutdown",
            ))],
            plan,
        )
        .expect_err("a non-trap resident rejects the owned-role raise");
    assert_eq!(
        failure.kind(),
        dreamvm_error::ResumeFailureKind::DestinationUnavailable
    );
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid),
        (ProcessStatus::Waiting, false, 0, None),
        "prepublication rejection preserves status, exception roots, and X0"
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_trap_exception_cohorts_retain_one_exact_resident_owner() {
    use dreamvm_error::{
        Class, ExceptionFlags, OwnedException, OwnedExceptionTermLayout, StackTrace,
    };
    use dreamvm_term::OwnedTermCohort;

    let (mut kernel, pid) = selected_parked_trap_kernel();
    let layout = OwnedExceptionTermLayout::default();
    let exception = OwnedException::from_term_cohort(
        Class::Throw,
        ExceptionFlags::new(),
        StackTrace::empty(),
        false,
        layout,
        OwnedTermCohort::new(vec![OwnedTerm::portable_small(29).unwrap()])
            .expect("one owned value forms one cohort"),
    )
    .expect("the owned exception matches its scalar layout");

    kernel
        .install_parked_trap_exception(&pid, exception)
        .expect("the same-VM exception cohort installs atomically");
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid),
        (ProcessStatus::TrapWaiting, false, 1, None),
        "the parked interpreter is the sole published exception owner"
    );
    assert!(kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Raised));
    assert_eq!(
        selected_trap_resident_snapshot(&mut kernel, &pid).0,
        ProcessStatus::Runnable
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_failed_trap_receives_one_owner_minted_exception_terminal() {
    let (mut kernel, pid) = selected_parked_trap_kernel();
    assert!(kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Failed));
    let snapshot = selected_trap_resident_snapshot(&mut kernel, &pid);
    assert_eq!(snapshot.0, ProcessStatus::Runnable);
    assert_eq!(snapshot.2, 1);
    assert!(
        !kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Failed),
        "failure settlement remains body-once"
    );
}

#[test]
fn store_name_monitor_reassignment_demonitors_the_exact_original_ref() {
    let atoms = Arc::new(AtomTable::new(0));
    let mut state = dreamvm_process::ProcessState::new_with_runtime_limits(
        Arc::clone(&atoms),
        Arc::new(SpawnDefaultsStore::new()),
        Arc::new(PendingWorkDefaultsStore::new()),
        ProcessLimit::new(64).expect("the fixture process limit is valid"),
    );
    let mut store = crate::resident_store::ResidentStore::new(
        state.identity_domain().clone(),
        state.pid_directory_handle(),
        0,
    );
    store
        .claim_current_thread()
        .expect("the fixture starts on its final thread");
    let observer = seat_runtime_resident(&mut state, &mut store);
    let original = seat_runtime_resident(&mut state, &mut store);
    let replacement = seat_runtime_resident(&mut state, &mut store);
    let name = AtomIndex::pack(
        erly_symbols::Atom::known("store_reassigned_monitor_target"),
        0,
        0,
    );
    let node = AtomIndex::pack(state.local_node(), 0, 0);
    let original_ref = state.mint_ref();
    let replacement_ref = state.mint_ref();
    let replacement_self_ref = state.mint_ref();
    let mut context = ResidentCallbackContext {
        state: &mut state,
        residents: ResidentAccess::Unleased(&mut store),
        current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
        pending_selected_timer_delivery: None,
    };

    context
        .register_name(name.clone(), original.clone())
        .expect("register the original target");
    assert!(context.monitor_by_name(&observer, &name, original_ref.clone()));
    let original_target = dreamvm_process::OutgoingMonitorTarget::Name {
        name: name.clone(),
        node: node.clone(),
        resolved_local_pid: Some(original.clone()),
    };
    context.read_process(&observer, |process| {
        assert_eq!(
            process
                .and_then(dreamvm_process::Process::rare_opt)
                .and_then(|rare| rare.monitors_out.get(&original_ref)),
            Some(&original_target),
            "the Store owner publishes the complete creation-time name target"
        );
    });

    assert!(context.unregister_name(&name));
    context
        .register_name(name.clone(), replacement.clone())
        .expect("reassign the name");
    assert!(context.monitor_by_name(&observer, &name, replacement_ref.clone()));
    let replacement_target = dreamvm_process::OutgoingMonitorTarget::Name {
        name: name.clone(),
        node,
        resolved_local_pid: Some(replacement.clone()),
    };
    context.read_process(&observer, |process| {
        assert_eq!(
            process
                .and_then(dreamvm_process::Process::rare_opt)
                .and_then(|rare| rare.monitors_out.get(&replacement_ref)),
            Some(&replacement_target),
            "the later ref captures the replacement without rewriting the first"
        );
    });
    assert!(context.monitor_by_name(&replacement, &name, replacement_self_ref.clone()));
    context.read_process(&replacement, |process| {
        assert_eq!(
            process
                .and_then(dreamvm_process::Process::rare_opt)
                .and_then(|rare| rare.monitors_out.get(&replacement_self_ref)),
            Some(&replacement_target),
            "the Store self-monitor route publishes the complete name target"
        );
    });

    assert!(ResidentCallbackContext::commit_selected_process_demonitor(
        &mut context,
        &observer,
        Some(&original),
        &original_ref
    ));
    context.read_process(&observer, |process| {
        let rare = process
            .and_then(dreamvm_process::Process::rare_opt)
            .expect("the observer retains its second monitor");
        assert!(!rare.monitors_out.contains_key(&original_ref));
        assert_eq!(
            rare.monitors_out.get(&replacement_ref),
            Some(&replacement_target),
            "the Store demonitor follows the exact ref and original pid"
        );
    });
    context.read_process(&original, |process| {
        assert!(
            process
                .and_then(dreamvm_process::Process::rare_opt)
                .is_some_and(|rare| !rare.monitors_in.contains_key(&original_ref))
        );
    });
    context.read_process(&replacement, |process| {
        assert!(
            process
                .and_then(dreamvm_process::Process::rare_opt)
                .is_some_and(|rare| rare.monitors_in.contains_key(&replacement_ref))
        );
    });
    assert!(
        atoms.is_empty(),
        "the Store owner cannot admit VM-owned node identity"
    );
}

/// The production lease-backed callback context answers the same
/// process-aware operations as the standalone `ProcessTable` reference.
///
/// The same `ResidentOps` calls, run against a real Store lease, must
/// observe the same current resident, reach a real peer, and leave both
/// bodies where the Store expects them.
#[cfg(feature = "beam")]
#[test]
fn the_lease_callback_context_answers_process_aware_operations() {
    let atoms = Arc::new(AtomTable::default());
    let domain = dreamvm_term::VmIdentityDomain::new();
    let runtime_owner = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (term_owner, term_lease) = runtime_owner.claim_term_domain_owner().unwrap();
    let mut state = dreamvm_process::ProcessState::new_with_runtime_limits_in_term_domain(
        atoms,
        Arc::new(SpawnDefaultsStore::new()),
        Arc::new(PendingWorkDefaultsStore::new()),
        ProcessLimit::new(64).expect("the fixture process limit is valid"),
        domain,
        term_lease,
    );
    let mut store = crate::resident_store::ResidentStore::new(
        state.identity_domain().clone(),
        state.pid_directory_handle(),
        0,
    );
    store
        .claim_current_thread()
        .expect("the fixture starts on its final thread");
    let current = seat_runtime_resident(&mut state, &mut store);
    let peer = seat_runtime_resident(&mut state, &mut store);
    let current_key = dreamvm_process::LocalPidKey::validated(state.identity_domain(), &current)
        .expect("the fixture pid belongs to the state domain");

    let mut lease = store
        .lease_pid(&current)
        .expect("the store observes its own resident")
        .expect("the current resident is seated");
    install_test_beam_execution(&mut lease, &state);
    lease
        .with_active_beam(|scope| {
            let (task, _heap, _roots, residents) = scope.into_parts();
            assert_eq!(task.pid, current);
            task.interp.stack_words = 17;
            let mut context = ResidentCallbackContext {
                state: &mut state,
                residents: ResidentAccess::Current(residents),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };

            assert!(
                dreamvm_process::ResidentOwner::with_resident_and_state_mut(
                    &mut context,
                    &peer,
                    |_, _| {
                        panic!("a peer cannot obtain the current resident's generation claim")
                    },
                )
                .is_none()
            );
            let current_matches = dreamvm_process::ResidentOwner::with_resident_and_state_mut(
                &mut context,
                &current,
                |state, process| {
                    process.pid.local_parts(state.identity_domain())
                        == current.local_parts(state.identity_domain())
                },
            );
            assert_eq!(current_matches, Some(true));

            let mut other_table =
                dreamvm_process::ProcessTable::new_with_runtime_limits_in_term_domain(
                    context.state.arc_atom_table(),
                    Arc::new(SpawnDefaultsStore::new()),
                    Arc::new(PendingWorkDefaultsStore::new()),
                    ProcessLimit::new(64).unwrap(),
                    context.state.identity_domain().clone(),
                    term_owner.acquire_scheduler_lease().unwrap(),
                );
            let other_pid = other_table
                .reserve_direct_process(SpawnOpts::default())
                .expect("reserve a distinct reference process")
                .publish(&mut other_table);
            assert_eq!(
                other_pid, current,
                "both fresh owners issue the same first PID"
            );
            let other_process = other_table
                .get_mut(&other_pid)
                .expect("reference process is seated");
            let monitor_ref = context
                .state
                .identity_domain()
                .mint_ref([910, 0, 0])
                .unwrap();
            let mut foreign_state = dreamvm_process::ProcessState::new_with_runtime_limits(
                Arc::new(AtomTable::default()),
                Arc::new(SpawnDefaultsStore::new()),
                Arc::new(PendingWorkDefaultsStore::new()),
                ProcessLimit::new(64).unwrap(),
            );
            let (state, process, metadata, disposition, pending) = context.split_current();
            let identity_domain = state.identity_domain().clone();
            let other_lender = CurrentResident::new(
                &current,
                &current_key,
                state.identity_domain(),
                other_process,
            );
            let mut wrong_vm = ResidentCallbackContext {
                state: &mut foreign_state,
                residents: ResidentAccess::CurrentMetadata { metadata },
                current_disposition: disposition,
                pending_selected_timer_delivery: pending,
            };
            let mismatch = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ResidentOps::with_callbacks(
                    &mut wrong_vm,
                    &ResidentCallbackContext::CALLBACKS,
                    Some(CurrentResident::new(
                        &current,
                        &current_key,
                        &identity_domain,
                        &mut *process,
                    )),
                    |_| panic!("a foreign backend cannot enter the callback"),
                );
            }));
            let panic = mismatch.expect_err("a foreign backend VM is rejected at binding");
            let message = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .expect("the binding assertion carries a diagnostic");
            assert!(message.contains("current lender belongs to the resident backend VM"));
            let ResidentAccess::CurrentMetadata { metadata } = wrong_vm.residents else {
                unreachable!("the wrong-VM probe retains its original metadata");
            };
            let mut split = ResidentCallbackContext {
                state,
                residents: ResidentAccess::CurrentMetadata { metadata },
                current_disposition: disposition,
                pending_selected_timer_delivery: pending,
            };
            let wrong = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ResidentOps::with_callbacks(
                    &mut split,
                    &ResidentCallbackContext::CALLBACKS,
                    Some(other_lender),
                    |_| panic!("a foreign lender cannot enter the callback"),
                );
            }));
            let panic = wrong.expect_err("a same-PID different lender is rejected at binding");
            let message = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .expect("the binding assertion carries a diagnostic");
            assert!(message.contains("current lender belongs to this resident backend"));
            ResidentOps::with_callbacks(
                &mut split,
                &ResidentCallbackContext::CALLBACKS,
                Some(CurrentResident::new(
                    &current,
                    &current_key,
                    &identity_domain,
                    &mut *process,
                )),
                |ops| {
                    assert_eq!(ops.process_limit(), 64);
                    assert!(ops.is_alive(&current));
                    assert!(ops.is_alive(&peer), "a peer is reachable through the lease");
                    assert!(!ops.is_waiting(&peer));
                    {
                        let process = dreamvm_process::ProcessBifContext::from_resident_ops(ops);
                        assert_eq!(process.current_group_leader(), Some(current.clone()));
                    }
                    assert!(ops.set_group_leader(&current, peer.clone()));
                    assert_eq!(ops.group_leader(&current), Some(peer.clone()));
                    assert!(ops.monitor(&current, &peer, monitor_ref.clone()).is_some());
                    {
                        let process = dreamvm_process::ProcessBifContext::from_resident_ops(ops);
                        assert_eq!(process.current_group_leader(), Some(peer.clone()));
                        assert!(process.monitor_active(&monitor_ref));
                    }
                    assert_eq!(
                        ops.set_trap_exit(&peer, true),
                        Some(false),
                        "a mutating callback withdraws and restores the exact peer"
                    );
                    assert_eq!(ops.resident_count(), 2);
                    let mut pids = ops.resident_pids();
                    pids.sort();
                    let mut expected = vec![current.clone(), peer.clone()];
                    expected.sort();
                    assert_eq!(pids, expected);
                    let snapshots = ops.process_snapshots();
                    assert_eq!(snapshots.len(), 2);
                    assert!(
                        snapshots
                            .iter()
                            .any(|snapshot| snapshot.pid == current.to_erly().to_string())
                    );
                    assert!(
                        snapshots
                            .iter()
                            .any(|snapshot| snapshot.pid == peer.to_erly().to_string())
                    );
                },
            );
            let snapshots = split.process_snapshots_with_current(Some(process), Some(137));
            let current_snapshot = snapshots
                .iter()
                .find(|snapshot| snapshot.pid == current.to_erly().to_string())
                .expect("the split view contains its current resident");
            assert_eq!(current_snapshot.stack_heap_words, 137);
            assert_eq!(task.pid, current);
            assert_eq!(task.interp.stack_words, 17);
            task.interp.stack_words = 23;
        })
        .expect("the callback fixture installs active BEAM execution");
    assert_eq!(lease.process().pid, current);
    lease.finish_parked();
    let mut context = ResidentCallbackContext {
        state: &mut state,
        residents: ResidentAccess::Unleased(&mut store),
        current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
        pending_selected_timer_delivery: None,
    };
    assert!(
        dreamvm_process::ResidentOwner::with_resident_and_state_mut(
            &mut context,
            &current,
            |_, _| { panic!("an unleased resident cannot lend terminal generation authority") },
        )
        .is_none()
    );

    let peer_lease = store
        .lease_pid(&peer)
        .expect("the store observes its restored peer")
        .expect("the peer returned to its slot");
    assert!(peer_lease.process().flags.trap_exit);
    peer_lease.finish_parked();
}

struct EffectDropProbe(Arc<AtomicUsize>);

struct RootAdmissionProbe {
    tracker: dreamvm_process::PendingMessageTracker,
    exits: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
    panic_on_exit: bool,
    panic_on_drop: bool,
}

impl Drop for RootAdmissionProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        assert!(!self.panic_on_drop, "injected root-host drop panic");
    }
}

impl dreamvm_rust_process::RustProcess for RootAdmissionProbe {
    fn pending_message_tracker(&self) -> Option<dreamvm_process::PendingMessageTracker> {
        Some(self.tracker.clone())
    }

    fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {}

    fn handle_exit_owned(
        &mut self,
        _reason: dreamvm_term::OwnedTerm,
    ) -> dreamvm_rust_process::ExitDisposition {
        self.exits.fetch_add(1, Ordering::SeqCst);
        assert!(!self.panic_on_exit, "unstarted exit callback must not run");
        dreamvm_rust_process::ExitDisposition::Immediate
    }
}

fn root_admission_probe(
    panic_on_exit: bool,
) -> (
    RootAdmissionProbe,
    dreamvm_process::PendingMessageTracker,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let tracker = dreamvm_process::PendingMessageTracker::new();
    let exits = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    (
        RootAdmissionProbe {
            tracker: tracker.clone(),
            exits: Arc::clone(&exits),
            drops: Arc::clone(&drops),
            panic_on_exit,
            panic_on_drop: false,
        },
        tracker,
        exits,
        drops,
    )
}

#[cfg(feature = "beam")]
fn install_nondefault_static_placement(kernel: &mut ProcessKernel) -> Arc<MigrationOverride> {
    let placement = Arc::new(MigrationOverride::new(
        kernel.state().identity_domain().clone(),
    ));
    let resolver = Arc::clone(&placement);
    let (sender, _receiver) = dreamvm_resources::cross_sched::Channel::<
        dreamvm_resources::cross_sched::CrossSchedSignal,
    >::new();
    kernel.state_mut().install_cross_sched_outbox(
        0,
        vec![sender],
        Box::new(move |pid| resolver.get(pid).unwrap_or(1)),
    );
    placement
}

impl Drop for EffectDropProbe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl ErasedResource for EffectDropProbe {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(feature = "beam")]
#[test]
fn encoded_apply_validates_proper_list_arity_in_original_heap() {
    let mut kernel = claimed_kernel();
    let (probe, _, exits, drops) = root_admission_probe(false);
    let pid = kernel
        .admit_root_rust_host(
            probe,
            RootRustHostConfig::new(SpawnOpts::default(), "encoded_argument_shape"),
        )
        .unwrap();
    for (arity, source) in [
        (2, dreamvm_nif::EncodeSource::from_owned(vec![11_i64])),
        (1, dreamvm_nif::EncodeSource::from_owned(vec![11_i64, 22])),
        (1, dreamvm_nif::EncodeSource::from_owned(11_i64)),
        (2, dreamvm_nif::EncodeSource::from_owned((11_i64, 22_i64))),
    ] {
        assert!(matches!(
            kernel.prepare_process_encoded_apply_interp(&pid, arity, source, None),
            Err(ProcessApplyAdmissionFailure::Arguments)
        ));
        assert!(kernel.host_attachments.contains(&pid));
    }
    for bridge in [
        None,
        Some((
            erly_symbols::Atom::known("gen_server"),
            erly_symbols::Atom::known("call"),
        )),
    ] {
        let (mut interp, literal_area_admissions) = kernel
            .prepare_process_encoded_apply_interp(
                &pid,
                2,
                dreamvm_nif::EncodeSource::from_owned(vec![11_i64, 22]),
                bridge.clone(),
            )
            .unwrap();
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease.with_exact_resident(|_, mut scope| {
            interp
                .with_selected_spawn_argument_slots(if bridge.is_some() { 3 } else { 2 }, |slots| {
                    if bridge.is_some() {
                        let mut list = slots[2];
                        let mut head = scope.nil();
                        for expected in [11, 22] {
                            assert_eq!(
                                scope.project_list_cell_into(&mut list, &mut head).unwrap(),
                                dreamvm_term::RegionSetResidentListCell::Cons
                            );
                            assert_eq!(scope.owner_lexical_small(head).unwrap(), Some(expected));
                        }
                        assert_eq!(
                            scope.project_list_cell_into(&mut list, &mut head).unwrap(),
                            dreamvm_term::RegionSetResidentListCell::Nil
                        );
                    } else {
                        assert_eq!(scope.owner_lexical_small(slots[0]).unwrap(), Some(11));
                        assert_eq!(scope.owner_lexical_small(slots[1]).unwrap(), Some(22));
                    }
                })
                .unwrap();
        });
        lease.finish_parked();
        drop(literal_area_admissions);
    }
    assert!(
        kernel
            .prepare_process_encoded_apply_interp(
                &pid,
                0,
                dreamvm_nif::EncodeSource::from_owned(Vec::<i64>::new()),
                None,
            )
            .is_ok()
    );
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
}

#[cfg(feature = "beam")]
#[test]
fn prepared_apply_validates_original_heap_list_arity_and_retains_owner() {
    let mut kernel = claimed_kernel();
    let (probe, _, exits, drops) = root_admission_probe(false);
    let pid = kernel
        .admit_root_rust_host(
            probe,
            RootRustHostConfig::new(SpawnOpts::default(), "prepared_argument_shape"),
        )
        .unwrap();
    for (arity, values, accepted) in [
        (2, vec![11_i64], false),
        (1, vec![11_i64, 22], false),
        (0, vec![], true),
        (2, vec![11_i64, 22], true),
    ] {
        let recipe = dreamvm_nif::EncodeRecipe::try_from_borrowed_in(
            &values,
            kernel.state.identity_domain(),
        )
        .unwrap_or_else(|_| panic!("valid caller-sealed argument recipe"))
        .into_transfer();
        let result = kernel.prepare_process_prepared_apply_interp(&pid, arity, recipe, None);
        if accepted {
            assert!(result.is_ok());
        } else {
            assert!(matches!(
                result,
                Err(ProcessApplyAdmissionFailure::Arguments)
            ));
        }
        assert!(kernel.host_attachments.contains(&pid));
    }
    let recipe = dreamvm_nif::EncodeRecipe::try_from_borrowed_in(
        &(11_i64, 22_i64),
        kernel.state.identity_domain(),
    )
    .unwrap_or_else(|_| panic!("valid caller-sealed argument recipe"))
    .into_transfer();
    assert!(matches!(
        kernel.prepare_process_prepared_apply_interp(&pid, 2, recipe, None),
        Err(ProcessApplyAdmissionFailure::Arguments)
    ));
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
}

#[cfg(feature = "beam")]
#[test]
fn encoded_apply_retires_source_and_formed_recipe_independently() {
    struct FormedResource {
        drops: Arc<AtomicUsize>,
        dropped_while_panicking: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Drop for FormedResource {
        fn drop(&mut self) {
            self.dropped_while_panicking
                .store(std::thread::panicking(), Ordering::SeqCst);
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    struct Source {
        resource: dreamvm_nif::Resource<FormedResource>,
        drops: Arc<AtomicUsize>,
    }
    impl dreamvm_nif::Encode for Source {
        fn encode<'build>(
            &self,
            context: &mut dreamvm_nif::EncodeContext<'build, '_>,
        ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
        {
            dreamvm_nif::Encode::encode(&self.resource, context)
        }
    }
    impl Drop for Source {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            panic!("original encoded source retirement");
        }
    }
    let mut kernel = claimed_kernel();
    let (probe, _, exits, drops) = root_admission_probe(false);
    let pid = kernel
        .admit_root_rust_host(
            probe,
            RootRustHostConfig::new(SpawnOpts::default(), "encoded_source_retirement"),
        )
        .unwrap();
    let source_drops = Arc::new(AtomicUsize::new(0));
    let resource_drops = Arc::new(AtomicUsize::new(0));
    let dropped_while_panicking = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let source = dreamvm_nif::EncodeSource::from_owned(Source {
        resource: dreamvm_nif::Resource::new_unregistered(FormedResource {
            drops: Arc::clone(&resource_drops),
            dropped_while_panicking: Arc::clone(&dropped_while_panicking),
        }),
        drops: Arc::clone(&source_drops),
    });
    let incident = match kernel.prepare_process_encoded_apply_interp(&pid, 1, source, None) {
        Err(ProcessApplyAdmissionFailure::Incident(Some(incident))) => incident,
        _ => panic!("the original source retirement is the admission failure"),
    };
    assert_eq!(
        incident.downcast_ref::<&str>(),
        Some(&"original encoded source retirement")
    );
    assert_eq!(source_drops.load(Ordering::SeqCst), 1);
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert!(
        !dropped_while_panicking.load(Ordering::SeqCst),
        "formed recipe retires after the source panic is caught"
    );
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert!(
        kernel.host_attachments.contains(&pid),
        "no child is seated before original source retirement"
    );
    let (ack, mut completion) = dreamvm_node_substrate::ProcessApplyAck::channel();
    let selected = match kernel
        .select_process_apply_admission_incident(&pid, ack, Some(incident))
        .unwrap()
    {
        ResidentTerminalStart::Ready(selected) => selected,
        _ => panic!("the original source incident owns one admitted terminal"),
    };
    if let Some(prepared) = kernel
        .prepare_selected_resident_terminal(selected)
        .unwrap_or_else(|_| panic!("the original incident remains admitted"))
    {
        kernel.finish_prepared_selected_resident_terminal(prepared);
    }
    for _ in 0..64 {
        if !kernel.contains_resident(&pid) {
            break;
        }
        let due = kernel.pending_owner_exit_retry_deadline().unwrap();
        match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(terminal))
            | Some(PendingSelectedOwnerExitDrive::Contained(terminal)) => {
                kernel.finish_prepared_selected_resident_terminal(terminal);
            }
            Some(PendingSelectedOwnerExitDrive::Reparked) => {}
            _ => panic!("the exact source incident retains its terminal retry"),
        }
    }
    assert!(matches!(
        completion.try_recv().unwrap(),
        Err(dreamvm_node_substrate::ProcessApplyError::Closed)
    ));
    assert_eq!(exits.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[cfg(feature = "beam")]
#[test]
fn pre_seating_apply_incident_settles_original_producer_after_owner_exit() {
    struct DeferredProbe {
        owner: RootAdmissionProbe,
        kills: Arc<AtomicUsize>,
    }
    impl dreamvm_rust_process::RustProcess for DeferredProbe {
        fn handle_message_owned(&mut self, _message: OwnedTerm) {}

        fn handle_kill(&mut self) {
            self.kills.fetch_add(1, Ordering::SeqCst);
        }

        fn handle_exit_owned(
            &mut self,
            reason: OwnedTerm,
        ) -> dreamvm_rust_process::ExitDisposition {
            assert_eq!(
                reason.as_portable_atom(),
                Some(&erly_symbols::Atom::known("system_limit"))
            );
            self.owner.exits.fetch_add(1, Ordering::SeqCst);
            dreamvm_rust_process::ExitDisposition::Deferred
        }
    }
    for (refuse_cleanup, actual_incident) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut kernel = claimed_kernel();
        let (probe, _, exits, drops) = root_admission_probe(false);
        let kills = Arc::new(AtomicUsize::new(0));
        let pid = kernel
            .admit_root_rust_host(
                DeferredProbe {
                    owner: probe,
                    kills: Arc::clone(&kills),
                },
                RootRustHostConfig::new(SpawnOpts::default(), "apply_admission_incident"),
            )
            .unwrap();
        let (ack, mut completion) = dreamvm_node_substrate::ProcessApplyAck::channel();
        if refuse_cleanup {
            reject_next_terminal_cleanup_allocation_for_test();
        }
        let incident = actual_incident.then(|| {
            std::panic::catch_unwind(|| panic!("original pre-seating encoder incident"))
                .unwrap_err()
        });
        match kernel
            .select_process_apply_admission_incident(&pid, ack, incident)
            .unwrap()
        {
            ResidentTerminalStart::Ready(selected) => {
                assert!(!refuse_cleanup);
                assert_eq!(exits.load(Ordering::SeqCst), 0);
                assert!(matches!(
                    completion.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                ));
                if let Some(prepared) = kernel
                    .prepare_selected_resident_terminal(selected)
                    .unwrap_or_else(|_| panic!("the original terminal remains admitted"))
                {
                    kernel.finish_prepared_selected_resident_terminal(prepared);
                }
            }
            ResidentTerminalStart::Deferred => {
                assert!(refuse_cleanup);
                assert_eq!(exits.load(Ordering::SeqCst), 0);
                assert_eq!(drops.load(Ordering::SeqCst), 0);
                assert!(matches!(
                    completion.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                ));
            }
            _ => panic!("the original host retains its terminal purpose"),
        }
        for _ in 0..64 {
            if exits.load(Ordering::SeqCst) != 0 {
                break;
            }
            let due = kernel.pending_owner_exit_retry_deadline().unwrap();
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal))
                | Some(PendingSelectedOwnerExitDrive::Contained(terminal)) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked)
                | Some(PendingSelectedOwnerExitDrive::Deferred) => {}
                _ => panic!("original incident remains driveable"),
            }
        }
        assert!(matches!(
            completion.try_recv().unwrap(),
            Err(dreamvm_node_substrate::ProcessApplyError::Closed)
        ));
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(kills.load(Ordering::SeqCst), 0);
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "original host attachment retires after its deferred notification"
        );
        assert!(
            kernel.contains_resident(&pid),
            "the original deferred completion fence remains resident"
        );
        match kernel.select_hosted_exit_owned_completion(&pid).unwrap() {
            ResidentTerminalStart::Prepared(terminal) => {
                kernel.finish_prepared_selected_resident_terminal(terminal);
            }
            _ => panic!("the original deferred cleanup completes without reselection"),
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[cfg(feature = "beam")]
#[test]
fn parked_rust_terminal_restore_refusal_keeps_original_owner_and_cause() {
    for (uncaught, force_immediate, report_wait, diagnostic_child) in [
        (true, false, false, false),
        (false, false, false, false),
        (true, true, false, false),
        (true, false, true, false),
        (true, false, true, true),
    ] {
        let mut scheduler =
            crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                .unwrap();
        scheduler.kernel.claim_resident_home().unwrap();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "fairness_spawn_burst",
        ))
        .unwrap();
        let portable =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(portable))
            .unwrap();
        let kernel = &mut scheduler.kernel;
        let (probe, _, exits, drops) = root_admission_probe(false);
        let pid = kernel
            .admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "apply_terminal_retry"),
            )
            .unwrap();
        assert!(kernel.host_attachments.begin_process_apply(&pid, 1));
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .process_mut()
            .prepare_native_process_dictionary()
            .unwrap();
        let interp = lease.with_exact_resident(|_, heap| {
            InterpreterProcess::new_in_term_scope(pid.clone(), heap)
        });
        lease.finish_parked();
        let mut task = crate::Task::new(pid.clone(), interp, module.clone());
        task.try_prepare_terminal_cleanup().unwrap();
        let (ack, mut completion) = dreamvm_node_substrate::ProcessApplyAck::channel();
        kernel.enter_rust_apply(&pid, task, 1, false, ack).unwrap();
        let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known(if force_immediate {
            "killed"
        } else {
            "boom"
        }));
        let (report_ack, report_reply) = dreamvm_resources::ResidentIntrospectReplyAck::channel();
        if uncaught {
            kernel
                .residents
                .with_beam_task_mut(&pid, |task| {
                    let mut terminal =
                        crate::run_loop::PendingActiveBeamCompletion::port_signal_exit(
                            pid.clone(),
                            reason.clone(),
                        );
                    if report_wait {
                        terminal.retain_unanswered_native_report_for_test(report_reply);
                    }
                    task.process_apply_parent.as_mut().unwrap()[0].result =
                        Some(crate::task::ProcessApplySettlement::Terminal {
                            force_immediate,
                            containment_retirement: None,
                            reason: reason.clone(),
                            completion: terminal,
                            incident: None,
                        });
                })
                .unwrap()
                .unwrap();
        }
        if report_wait {
            kernel
                .nominate_pending_resident_service(&pid, 0, 0)
                .unwrap();
            assert!(kernel.resident_has_pending_service(&pid));
        }
        if diagnostic_child {
            // This pins child ancestry custody, independently of the real
            // visible-peer query control. Keep the original reply pending.
            let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
            let interp = lease.with_exact_resident(|_, heap| {
                InterpreterProcess::new_in_term_scope(pid.clone(), heap)
            });
            lease.finish_parked();
            let mut child = crate::Task::new(pid.clone(), interp, module);
            child.try_prepare_terminal_cleanup().unwrap();
            assert!(
                kernel
                    .enter_process_apply_child(
                        &pid,
                        child,
                        crate::task::ProcessApplyResume::DiagnosticQuery
                    )
                    .is_ok()
            );
        }
        kernel.host_attachments.reject_next_apply_restore_for_test();
        if uncaught && !force_immediate && !report_wait {
            assert!(!kernel.restore_process_apply_parent(&pid));
        } else {
            assert!(matches!(
                kernel.select_resident_exit(
                    &pid,
                    if force_immediate {
                        ExitReason::Normal
                    } else {
                        ExitReason::Kill
                    }
                ),
                Ok(ResidentTerminalStart::Deferred)
            ));
        }
        assert!(matches!(
            completion.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert!(!kernel.host_attachments.contains(&pid));
        assert_eq!(
            kernel
                .residents
                .with_beam_task(&pid, |task| {
                    let parent = task.original_rust_apply_parent().unwrap();
                    assert!(matches!(
                        parent.home,
                        crate::task::ProcessApplyHome::Rust { generation: 1, .. }
                    ));
                    match &parent.result {
                        Some(crate::task::ProcessApplySettlement::Terminal {
                            reason: retained,
                            completion,
                            ..
                        }) => {
                            assert_eq!(retained.as_portable_atom(), reason.as_portable_atom());
                            assert_eq!(completion.native_crash_report.is_some(), report_wait);
                            true
                        }
                        None => false,
                        _ => panic!("the original terminal purpose cannot become a return"),
                    }
                })
                .unwrap()
                .unwrap(),
            uncaught
        );
        if uncaught && !force_immediate && !report_wait {
            assert!(kernel.restore_process_apply_parent(&pid));
        }
        for _ in 0..64 {
            if !kernel.contains_resident(&pid) {
                break;
            }
            let due = kernel.pending_owner_exit_retry_deadline().unwrap();
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal))
                | Some(PendingSelectedOwnerExitDrive::Contained(terminal)) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                _ => panic!("the same terminal remains driveable after refusal"),
            }
        }
        assert!(!kernel.contains_resident(&pid));
        assert!(matches!(
            completion.try_recv().unwrap(),
            Err(dreamvm_node_substrate::ProcessApplyError::Closed)
        ));
        assert_eq!(
            exits.load(Ordering::SeqCst),
            usize::from(uncaught && !force_immediate && !report_wait)
        );
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        // Keep the query producer unresolved through complete physical
        // close. Neither its absence nor restore refusal may hold the
        // original host/capture retirement hostage to diagnostics.
        assert_eq!(kernel.pending_resident_service_len(), 0);
        drop(report_ack);
    }
}

#[cfg(feature = "beam")]
#[test]
fn postpublication_parent_retires_trap_after_lease_and_keeps_first_incident() {
    struct TrapDrop {
        active: Arc<AtomicBool>,
        observed_active: Arc<AtomicBool>,
        drops: Arc<AtomicUsize>,
        thread: std::thread::ThreadId,
    }
    impl Drop for TrapDrop {
        fn drop(&mut self) {
            self.observed_active
                .store(self.active.load(Ordering::SeqCst), Ordering::SeqCst);
            self.drops.fetch_add(1, Ordering::SeqCst);
            assert_eq!(std::thread::current().id(), self.thread);
            panic!("later trap destruction");
        }
    }
    let mut scheduler =
        crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new()).unwrap();
    scheduler.kernel.claim_resident_home().unwrap();
    let beam =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fairness_spawn_burst"))
            .unwrap();
    let portable =
        dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(portable))
        .unwrap();
    let kernel = &mut scheduler.kernel;
    let (probe, _, exits, drops) = root_admission_probe(false);
    let pid = kernel
        .admit_root_rust_host(
            probe,
            RootRustHostConfig::new(SpawnOpts::default(), "apply_terminal_retry"),
        )
        .unwrap();
    assert!(kernel.host_attachments.begin_process_apply(&pid, 1));
    let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
    lease
        .process_mut()
        .prepare_native_process_dictionary()
        .unwrap();
    let interp = lease
        .with_exact_resident(|_, heap| InterpreterProcess::new_in_term_scope(pid.clone(), heap));
    lease.finish_parked();
    let mut task = crate::Task::new(pid.clone(), interp, module);
    task.try_prepare_terminal_cleanup().unwrap();
    let (ack, mut completion) = dreamvm_node_substrate::ProcessApplyAck::channel();
    kernel.enter_rust_apply(&pid, task, 1, false, ack).unwrap();
    let active = Arc::new(AtomicBool::new(false));
    let observed_active = Arc::new(AtomicBool::new(false));
    let trap_drops = Arc::new(AtomicUsize::new(0));
    let trap = TrapDrop {
        active: active.clone(),
        observed_active: observed_active.clone(),
        drops: trap_drops.clone(),
        thread: std::thread::current().id(),
    };
    active.store(true, Ordering::SeqCst);
    kernel
        .drive_next_beam(1, &std::sync::atomic::AtomicU64::new(0), |scope| {
            let (task, mut heap, mut owner, _) = scope.into_parts();
            let mut containment = owner
                .prepare_running_process_bif_postpublication_containment()
                .unwrap();
            containment.terminal.holder_drop_panic = Some(Box::new("first publication incident"));
            owner.process_mut().pending_trap = Some(Box::pin(async move {
                let _trap = trap;
                std::future::pending().await
            }));
            let completion = crate::run_loop::PendingActiveBeamCompletion::port_signal_exit(
                pid.clone(),
                OwnedTerm::portable_atom(erly_symbols::Atom::known("system_limit")),
            );
            owner.contain_running_process_bif_postpublication(
                task,
                &mut heap,
                containment,
                completion,
            );
            assert_eq!(trap_drops.load(Ordering::SeqCst), 0);
        })
        .unwrap()
        .unwrap();
    active.store(false, Ordering::SeqCst);
    kernel.host_attachments.reject_next_apply_restore_for_test();
    assert!(!kernel.restore_process_apply_parent(&pid));
    assert_eq!(trap_drops.load(Ordering::SeqCst), 0);
    let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        kernel.restore_process_apply_parent(&pid);
        for _ in 0..64 {
            if !kernel.contains_resident(&pid) {
                break;
            }
            let due = kernel.pending_owner_exit_retry_deadline().unwrap();
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal))
                | Some(PendingSelectedOwnerExitDrive::Contained(terminal)) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                _ => panic!("the original publication terminal remains driveable"),
            }
        }
    }))
    .expect_err("the original first incident survives complete owner retirement");
    assert_eq!(
        incident.downcast_ref::<&str>(),
        Some(&"first publication incident")
    );
    assert_eq!(trap_drops.load(Ordering::SeqCst), 1);
    assert!(!observed_active.load(Ordering::SeqCst));
    assert_eq!(exits.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(!kernel.contains_resident(&pid));
    assert!(matches!(
        completion.try_recv().unwrap(),
        Err(dreamvm_node_substrate::ProcessApplyError::Closed)
    ));
}

#[test]
fn configured_runtime_limits_exist_before_kernel_publication() {
    let pending_limits = PendingWorkLimits::new()
        .with_pending_messages(dreamvm_process::PendingWorkLimit::new(11).unwrap())
        .with_pending_signals(dreamvm_process::PendingWorkLimit::new(13).unwrap());
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(1).unwrap(),
        pending_limits,
    );

    assert!(kernel.has_no_residents());
    assert_eq!(kernel.state().max_processes(), 1);
    assert_eq!(kernel.state().pending_work_defaults().get(), pending_limits);
    kernel
        .try_spawn_resident(SpawnOpts::default())
        .expect("the configured first slot is available");
    assert!(kernel.try_spawn_resident(SpawnOpts::default()).is_err());
}

#[test]
fn root_host_capacity_failure_restores_private_process_and_host() {
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(1).unwrap(),
        PendingWorkLimits::new(),
    );
    kernel.host_attachments.fail_next_active_prepare();
    let (probe, tracker, exits, drops) = root_admission_probe(true);
    let limits = PendingWorkLimits::new()
        .with_pending_messages(dreamvm_process::PendingWorkLimit::new(1).expect("positive limit"));

    assert_eq!(
        kernel.admit_root_rust_host(
            probe,
            RootRustHostConfig::new(
                SpawnOpts {
                    pending_work_limits: limits,
                    ..SpawnOpts::default()
                },
                "capacity_probe",
            ),
        ),
        Err(RootRustHostAdmissionError::AttachmentCapacity)
    );
    assert!(kernel.has_no_residents());
    assert!(kernel.host_attachments.is_empty());
    assert!(!kernel.has_pending_work_limited_residents());
    assert!(tracker.is_empty());
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let (replacement, _, _, _) = root_admission_probe(false);
    assert!(
        kernel
            .admit_root_rust_host(
                replacement,
                RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
            )
            .is_ok(),
        "the failed attachment preflight returns the sole +P slot"
    );
    assert!(kernel.try_spawn_resident(SpawnOpts::default()).is_err());
}

#[test]
fn root_host_prepublication_unwind_drops_every_private_claim() {
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(1).unwrap(),
        PendingWorkLimits::new(),
    );
    #[cfg(feature = "beam")]
    let placement = install_nondefault_static_placement(&mut kernel);
    let name = kernel
        .atom_table
        .intern("unwind_root")
        .expect("atom capacity");
    let (probe, tracker, exits, drops) = root_admission_probe(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = kernel.admit_root_rust_host_with(
            probe,
            RootRustHostConfig::new(SpawnOpts::default(), "unwind_probe").registered(name.clone()),
            #[cfg(feature = "beam")]
            Some(&placement),
            #[cfg(not(feature = "beam"))]
            None,
            || panic!("injected root-host preparation unwind"),
        );
    }));

    assert!(result.is_err());
    assert!(kernel.has_no_residents());
    assert!(kernel.host_attachments.is_empty());
    assert!(!kernel.has_pending_work_limited_residents());
    assert_eq!(kernel.state().whereis_name(&name), None);
    assert!(tracker.is_empty());
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    #[cfg(feature = "beam")]
    assert!(
        placement.is_empty(),
        "unwinding after static-home preparation publishes no route"
    );
    assert!(
        kernel
            .admit_root_rust_host(
                root_admission_probe(false).0,
                RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
            )
            .is_ok(),
        "the unwind returns the sole +P slot"
    );
}

#[test]
fn root_host_name_collision_aborts_without_running_exit_callback() {
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(2).unwrap(),
        PendingWorkLimits::new(),
    );
    kernel
        .claim_resident_home()
        .expect("the fixture starts on its final thread");
    let holder = kernel.spawn_resident(SpawnOpts::default());
    let name = kernel
        .atom_table
        .intern("occupied_root")
        .expect("atom capacity");
    kernel
        .with_resident_ops(|residents| residents.register_name(name.clone(), holder.clone()))
        .expect("first holder registers");
    #[cfg(feature = "beam")]
    let placement = install_nondefault_static_placement(&mut kernel);
    let (probe, tracker, exits, drops) = root_admission_probe(true);
    let limits = PendingWorkLimits::new()
        .with_pending_messages(dreamvm_process::PendingWorkLimit::new(1).expect("positive limit"));

    assert_eq!(
        kernel.admit_root_rust_host_with(
            probe,
            RootRustHostConfig::new(
                SpawnOpts {
                    pending_work_limits: limits,
                    ..SpawnOpts::default()
                },
                "collision_probe",
            )
            .registered(name.clone()),
            #[cfg(feature = "beam")]
            Some(&placement),
            #[cfg(not(feature = "beam"))]
            None,
            || {},
        ),
        Err(RootRustHostAdmissionError::Name {
            reason: NameRegError::NameAlreadyRegistered,
            existing: Some(RegName::Pid(holder.clone())),
        })
    );
    assert_eq!(kernel.resident_count(), 1);
    assert_eq!(
        kernel.state().whereis_name(&name),
        Some(RegName::Pid(holder))
    );
    assert!(kernel.host_attachments.is_empty());
    assert!(!kernel.has_pending_work_limited_residents());
    assert!(tracker.is_empty());
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    #[cfg(feature = "beam")]
    assert!(
        placement.is_empty(),
        "name rollback removes the candidate's published fixed home"
    );

    assert!(
        kernel
            .admit_root_rust_host_with(
                root_admission_probe(false).0,
                RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                #[cfg(feature = "beam")]
                Some(&placement),
                #[cfg(not(feature = "beam"))]
                None,
                || {},
            )
            .is_ok(),
        "collision rollback returns the candidate's +P slot"
    );
    assert!(kernel.try_spawn_resident(SpawnOpts::default()).is_err());
}

#[cfg(feature = "beam")]
#[test]
fn failed_host_reap_preserves_placement_until_terminal_prevalidation_succeeds() {
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(1).unwrap(),
        PendingWorkLimits::new(),
    );
    kernel
        .claim_resident_home()
        .expect("the fixture starts on its final thread");
    let placement = install_nondefault_static_placement(&mut kernel);
    let (probe, _, exits, drops) = root_admission_probe(true);
    let pid = kernel
        .admit_root_rust_host_with_static_placement(
            probe,
            RootRustHostConfig::new(SpawnOpts::default(), "prevalidation_probe"),
            &placement,
        )
        .expect("root host admission");
    let directory = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&pid)
        .expect("the resident has one directory generation");
    let key = HostAttachmentKey::validated(kernel.state().identity_domain(), &pid, directory)
        .expect("the admitted host has a local attachment key");
    assert!(
        kernel
            .host_attachments
            .exact_key_matches(&pid, directory, key)
    );
    assert_eq!(placement.get(&pid), Some(0));

    // Break only the Store/attachment kind join. Terminal preparation must
    // reject without changing the resident, exact attachment, placement,
    // callback count, or +P ownership.
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the Store remains coherent")
        .expect("the host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Taskless));
    lease.finish_parked();
    let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        kernel.reap_failed_hosted_service_start_with_placement(&pid, Some(&placement));
    }));
    assert!(rejected.is_err(), "the mismatched terminal fails closed");
    assert!(kernel.resident_pid(&pid).is_some());
    assert!(
        kernel
            .host_attachments
            .exact_key_matches(&pid, directory, key)
    );
    assert_eq!(placement.get(&pid), Some(0));
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);

    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the rejected Store remains coherent")
        .expect("the rejected host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();
    kernel.reap_failed_hosted_service_start_with_placement(&pid, Some(&placement));
    assert!(kernel.resident_pid(&pid).is_none());
    assert_eq!(placement.get(&pid), None);
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    // A repeated rollback is a no-op and cannot disturb unrelated routing.
    kernel.reap_failed_hosted_service_start_with_placement(&pid, Some(&placement));
    assert!(placement.is_empty());
}

#[test]
fn typed_resident_exit_selection_errors_settle_the_lease_before_retry() {
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(1).unwrap(),
        PendingWorkLimits::new(),
    );
    kernel
        .claim_resident_home()
        .expect("the fixture starts on its final thread");
    let (probe, _, exits, drops) = root_admission_probe(false);
    let pid = kernel
        .admit_root_rust_host(
            probe,
            RootRustHostConfig::new(SpawnOpts::default(), "selector_retry_probe"),
        )
        .expect("root host admission");
    let directory = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&pid)
        .expect("the resident has one directory generation");
    let key = HostAttachmentKey::validated(kernel.state().identity_domain(), &pid, directory)
        .expect("the admitted host has a local attachment key");

    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the Store remains coherent")
        .expect("the host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Taskless));
    lease.finish_parked();
    assert!(matches!(
        kernel.select_resident_exit(&pid, ExitReason::Normal),
        Err(ResidentTerminalPrepareError::UnexpectedHostAttachment)
    ));
    let mut lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("a typed exit error settles Store recovery")
        .expect("a typed exit error preserves the resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();

    let selected = match kernel
        .select_resident_exit(&pid, ExitReason::Normal)
        .expect("the repaired exact join retries")
    {
        ResidentTerminalStart::Ready(selected) => selected,
        ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {
            panic!("the immediate host selects one terminal")
        }

        ResidentTerminalStart::Prepared(_) => {
            panic!("ordinary host selection cannot already be prepared")
        }
    };
    kernel.finish_selected_resident_terminal(selected);
    // Normal exit retains the original sealed owner-exit purpose on BEAM.
    #[cfg(feature = "beam")]
    for _ in 0..64 {
        if !kernel.contains_resident(&pid) {
            break;
        }
        let due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("the original terminal retains its indexed retry");
        match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                kernel.finish_prepared_selected_resident_terminal(terminal);
            }
            Some(PendingSelectedOwnerExitDrive::Reparked) => {}
            _ => panic!("the original owner terminal remains driveable"),
        }
    }

    assert!(kernel.resident_pid(&pid).is_none());
    assert_eq!(exits.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn supervised_host_stop_rejects_non_host_and_settles_the_exact_lease() {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    assert!(matches!(
        kernel.select_supervised_host_task_stopped(
            &pid,
            SupervisedHostTaskRole::TerminalProducer,
            SupervisedHostTaskOutcome::Cancelled,
        ),
        Err(ResidentTerminalPrepareError::HostTerminalNotRustHost)
    ));
    let lease = kernel
        .residents
        .lease_pid(&pid)
        .expect("the typed supervised-host rejection settles Store recovery")
        .expect("the rejected taskless resident remains present");
    lease.finish_parked();
}

#[test]
fn root_host_name_collision_cleans_authority_before_panicking_drop() {
    let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(2).unwrap(),
        PendingWorkLimits::new(),
    );
    kernel
        .claim_resident_home()
        .expect("the fixture starts on its final thread");
    let holder = kernel.spawn_resident(SpawnOpts::default());
    let name = kernel
        .atom_table
        .intern("occupied_drop_root")
        .expect("atom capacity");
    kernel
        .with_resident_ops(|residents| residents.register_name(name.clone(), holder.clone()))
        .expect("first holder registers");
    let (mut probe, tracker, exits, drops) = root_admission_probe(true);
    probe.panic_on_drop = true;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        kernel.admit_root_rust_host(
            probe,
            RootRustHostConfig::new(SpawnOpts::default(), "drop_panic_probe")
                .registered(name.clone()),
        )
    }));

    assert!(
        matches!(
            result,
            Ok(Err(RootRustHostAdmissionError::Name {
                reason: NameRegError::NameAlreadyRegistered,
                existing: Some(RegName::Pid(existing)),
            })) if existing == holder
        ),
        "the resource boundary contains the user destructor panic"
    );
    assert_eq!(kernel.resident_count(), 1);
    assert_eq!(
        kernel.state().whereis_name(&name),
        Some(RegName::Pid(holder))
    );
    assert!(kernel.host_attachments.is_empty());
    assert!(!kernel.has_pending_work_limited_residents());
    assert!(tracker.is_empty());
    assert_eq!(exits.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(
        kernel
            .admit_root_rust_host(
                root_admission_probe(false).0,
                RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
            )
            .is_ok(),
        "a panicking user drop cannot strand the candidate's +P slot"
    );
}

#[test]
fn root_host_first_visibility_has_exact_native_fields_and_attachment() {
    let mut kernel = claimed_kernel();
    let name = kernel
        .atom_table
        .intern("visible_root")
        .expect("atom capacity");
    let (probe, tracker, _, _) = root_admission_probe(false);
    let pid = kernel
        .admit_root_rust_host(
            probe,
            RootRustHostConfig::new(SpawnOpts::default(), "visible_probe")
                .trap_exit(true)
                .registered(name.clone()),
        )
        .expect("root admission succeeds");

    assert!(kernel.host_attachments.contains(&pid));
    assert_eq!(
        kernel.state().whereis_name(&name),
        Some(RegName::Pid(pid.clone()))
    );
    kernel
        .with_resident(&pid, |process| {
            assert!(process.message_queue_data_off_heap());
            assert!(process.flags.trap_exit);
            let (module, function, arity) = process
                .initial_call
                .as_ref()
                .expect("native initial call is stamped privately");
            assert_eq!(module.atom().as_str(), "dreamvm_native");
            assert_eq!(function.atom().as_str(), "visible_probe");
            assert_eq!(*arity, 0);
        })
        .expect("published root process");

    let pending = tracker.track(());
    assert_eq!(
        kernel
            .with_resident(&pid, |process| process.pending_message_len())
            .expect("published root process"),
        1,
        "the exact host tracker is installed before first visibility"
    );
    drop(pending);
    assert_eq!(
        kernel
            .with_resident(&pid, |process| process.pending_message_len())
            .expect("published root process"),
        0
    );
}

#[cfg(feature = "beam")]
fn deferred_builder_root_count(process: &dreamvm_process::Process) -> usize {
    process.rare_opt().map_or(0, |rare| {
        rare.deferred_message_builders
            .values()
            .map(|builder| builder.term_root_count())
            .sum()
    })
}

#[cfg(feature = "beam")]
#[test]
fn taskless_collection_requires_absent_native_owners() {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let (state, residents, absence) = kernel.split_resident_gc_owner(&pid).unwrap();
    let mut lease = residents.lease_pid(&pid).unwrap().unwrap();
    let stats = lease
        .with_taskless_gc_scope(|process, mut heap_scope, store| {
            let min_heap_size = process.flags.min_heap_size;
            let plan = RootCountPlan::taskless(process);
            let scope = RootScope::split_taskless(
                process,
                TasklessResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store,
                },
                TasklessNativeOwnerAuthority { absence },
            );
            let inventory = RunningRootInventory::new(scope, plan);
            let mut retained_zero_roots = None;
            let commit = heap_scope
                .collect_with_region_root_inventory_and_max_heap_semantics(
                    state.term_domain_lease(),
                    dreamvm_term::RegionSetCollectionKind::Minor,
                    min_heap_size,
                    dreamvm_gc::ProcessRegionCollectionCapacity::default(),
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero_roots, refresh) =
                            inventory.into_process_region_collection_parts();
                        retained_zero_roots = Some(zero_roots);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                            roots, refresh, None,
                        ))
                    },
                )
                .unwrap();
            drop(retained_zero_roots);
            assert!(!commit.retirement_incident);
            commit.stats
        })
        .unwrap();
    lease.finish_parked();
    assert_eq!(stats.total_dropped(), 0);
}

#[cfg(feature = "beam")]
#[test]
fn message_trace_banks_compare_independently_before_and_after_collection() {
    use dreamvm_process::selected_message_trace_roots::{
        SelectedMessageTraceKind, SelectedMessageTraceRoots,
    };

    fn compare(
        bank: &mut SelectedMessageTraceRoots,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
    ) {
        let mut invoked = false;
        let mut calls = 100;
        let invocation = dreamvm_interp::invoke_selected_trace_primitive(
            dreamvm_ets::SelectedTraceCallOpcode::ExactEqual,
            &bank.arguments,
            &mut invoked,
            &mut calls,
            scope,
            table,
        )
        .unwrap()
        .unwrap();
        let dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
            terminal: dreamvm_interp::ResidentStatelessBifStagedTerminal::ReturnAtom(result),
            retained_pins,
        } = invocation
        else {
            panic!("canonical equality completes under the original immutable loan");
        };
        assert_eq!(result.as_str(), "true");
        assert!(retained_pins.is_empty());
        assert!(invoked);
        assert_eq!(calls, 99, "only the ordinary primitive entry is charged");
        assert!(bank.yielding.is_none());
        assert!(bank.semantic_pair.semantic_roots.is_empty());
        assert!(
            dreamvm_interp::invoke_selected_trace_primitive(
                dreamvm_ets::SelectedTraceCallOpcode::ExactEqual,
                &bank.arguments,
                &mut invoked,
                &mut calls,
                scope,
                table,
            )
            .unwrap()
            .is_none(),
            "the completed primitive cannot be invoked twice"
        );
        assert_eq!(calls, 99);
    }

    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let table = dreamvm_bif_erlang::BifTable::new();
    let (state, residents, absence) = kernel.split_resident_gc_owner(&pid).unwrap();
    let mut resident = residents.lease_pid(&pid).unwrap().unwrap();
    let (send, receive) = resident
        .with_taskless_gc_scope(|process, mut heap_scope, store| {
            let nil = heap_scope.nil();
            let send = process
                .prepare_selected_message_trace_roots(SelectedMessageTraceKind::Send, 2, nil)
                .unwrap();
            let receive = process
                .prepare_selected_message_trace_roots(SelectedMessageTraceKind::Receive, 2, nil)
                .unwrap();
            let graph = PreparedTermBuildPlan::build(0, |builder, _| {
                let mut values = Vec::new();
                for _ in 0..4 {
                    let one = builder.small(1)?;
                    let two = builder.small(2)?;
                    let leaf = builder.tuple(&[one, two])?;
                    let eight = builder.small(8)?;
                    let child = builder.tuple(&[leaf, eight])?;
                    let seven = builder.small(7)?;
                    // Distinct graphs share their own descendants. Equality
                    // must finish without retaining a comparison continuation.
                    let mut shared = builder.tuple(&[child, seven])?;
                    for _ in 0..13 {
                        shared = builder.tuple(&[shared, shared])?;
                    }
                    values.push(shared);
                }
                let all = builder.tuple(&values)?;
                builder.select_result(all)
            })
            .unwrap();
            let plan = RootCountPlan::taskless(process);
            let scope = RootScope::split_taskless(
                process,
                TasklessResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store,
                },
                TasklessNativeOwnerAuthority {
                    absence: absence.reborrow(),
                },
            );
            let inventory = RunningRootInventory::new(scope, plan);
            let mut retained = None;
            let commit = heap_scope
                .prepare_term_build(
                    state.term_domain_lease(),
                    graph,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                        unreachable!()
                    },
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero) = inventory.into_process_region_install_parts();
                        retained = Some(zero);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                    },
                )
                .unwrap()
                .build()
                .unwrap();
            drop(retained);
            let (built, _, _, incident) = commit.into_parts();
            assert!(!incident);
            built.publish_into(
                &mut process
                    .selected_message_trace_roots_mut(&send)
                    .unwrap()
                    .result,
            );
            let container = process
                .selected_message_trace_roots_mut(&send)
                .unwrap()
                .result;
            for (offset, request) in [(0, &send), (2, &receive)] {
                let bank = process.selected_message_trace_roots_mut(request).unwrap();
                for index in 0..2 {
                    assert!(
                        heap_scope
                            .project_tuple_element_into(
                                container,
                                offset + index,
                                &mut bank.arguments[index]
                            )
                            .unwrap()
                    );
                }
            }
            process
                .selected_message_trace_roots_mut(&send)
                .unwrap()
                .result = nil;
            for request in [&send, &receive] {
                let bank = process.selected_message_trace_roots_mut(request).unwrap();
                compare(bank, &mut heap_scope, &table);
            }
            (send, receive)
        })
        .unwrap();

    resident
        .with_taskless_gc_scope(|process, mut heap_scope, store| {
            let before = [&send, &receive].map(|request| {
                let bank = process.selected_message_trace_roots_mut(request).unwrap();
                bank.arguments
                    .iter()
                    .map(|word| dreamvm_term::execution_word_proof().execution_bits(*word))
                    .collect::<Vec<_>>()
            });
            let min_heap_size = process.flags.min_heap_size;
            let plan = RootCountPlan::taskless(process);
            let scope = RootScope::split_taskless(
                process,
                TasklessResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store,
                },
                TasklessNativeOwnerAuthority {
                    absence: absence.reborrow(),
                },
            );
            let inventory = RunningRootInventory::new(scope, plan);
            let mut retained = None;
            let commit = heap_scope
                .collect_with_region_root_inventory_and_max_heap_semantics(
                    state.term_domain_lease(),
                    dreamvm_term::RegionSetCollectionKind::Full,
                    min_heap_size,
                    dreamvm_gc::ProcessRegionCollectionCapacity::default(),
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero, refresh) =
                            inventory.into_process_region_collection_parts();
                        retained = Some(zero);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                            roots, refresh, None,
                        ))
                    },
                )
                .unwrap();
            drop(retained);
            assert!(!commit.retirement_incident);
            for (request, before) in [&send, &receive].into_iter().zip(before) {
                let bank = process.selected_message_trace_roots_mut(request).unwrap();
                for (word, before) in bank.arguments.iter().zip(before) {
                    let after = dreamvm_term::execution_word_proof().execution_bits(*word);
                    assert_ne!(
                        before, after,
                        "full collection relocates each bank argument"
                    );
                }
                compare(bank, &mut heap_scope, &table);
            }
            drop(process.finish_selected_message_trace_roots(&send).unwrap());
            assert!(process.selected_message_trace_roots_mut(&send).is_err());
            assert!(process.selected_message_trace_roots_mut(&receive).is_ok());
            drop(
                process
                    .finish_selected_message_trace_roots(&receive)
                    .unwrap(),
            );
        })
        .unwrap();
    resident.finish_parked();
}

#[cfg(feature = "beam")]
#[test]
fn taskless_collection_refuses_native_owner_fiber() {
    let mut kernel = claimed_kernel();
    let future = FiberFuture::from_body(
        FiberBuild {
            label: "taskless-gc-owner".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        |_fiber| test_fiber_normal_completion!(),
    )
    .expect("fiber stack allocation");
    let pid = kernel.spawn_fiber(future, SpawnOpts::default());

    assert!(matches!(
        kernel.split_resident_gc_owner(&pid),
        Err(TasklessGcBlock::NativeFiber)
    ));
}

#[cfg(feature = "beam")]
#[test]
fn taskless_collection_refuses_native_owner_rust_host() {
    struct OpaqueHost;

    impl dreamvm_rust_process::RustProcess for OpaqueHost {
        fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {}
    }

    let mut kernel = claimed_kernel();
    let pid = kernel
        .admit_root_rust_host(
            OpaqueHost,
            RootRustHostConfig::new(SpawnOpts::default(), "gc_owner_test"),
        )
        .expect("test process capacity");

    assert!(matches!(
        kernel.split_resident_gc_owner(&pid),
        Err(TasklessGcBlock::RustHost)
    ));
}

#[cfg(feature = "beam")]
#[test]
fn native_literal_release_without_references_finishes_without_collection() {
    struct Host;
    impl dreamvm_rust_process::RustProcess for Host {
        fn handle_message_owned(&mut self, _: OwnedTerm) {}
    }

    let mut kernel = claimed_kernel();
    let taskless = kernel.spawn_resident(SpawnOpts::default());
    let host = kernel
        .admit_root_rust_host(
            Host,
            RootRustHostConfig::new(SpawnOpts::default(), "literal-release"),
        )
        .unwrap();
    let initial = kernel.pending_resident_service_due(u64::MAX).unwrap();
    assert_eq!(initial.pid(), &host);
    assert!(kernel.complete_pending_resident_service(&initial).unwrap());
    // Prepare one real retained table value independently of either target.
    let term_lease = kernel.state.term_domain_lease();
    let mut source_heap = dreamvm_gc::ProcessHeap::new_in_term_domain(term_lease).unwrap();
    let mut detach_retirement = None;
    let detached_value = source_heap.with_term_scope(|mut scope| {
        let graph = PreparedTermBuildPlan::build(0, |builder, _| {
            let seven = builder.small(7)?;
            let tuple = builder.tuple(&[seven])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let mut root = scope.nil();
        let (built, _, _, incident) = scope
            .prepare_term_build(
                term_lease,
                graph,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts();
        assert!(!incident);
        built.publish_into(&mut root);
        scope.detach_owned_term(term_lease, root, &mut detach_retirement)
    });
    if let Some(cancellation) = detach_retirement {
        cancellation
            .retire()
            .expect("literal-release source detach cancellation retires");
    }
    let value = detached_value
        .result
        .expect("literal-release source value detaches");
    let key = || OwnedTerm::portable_small(1).unwrap();
    let publication = term_lease.fragment_publication_domain();
    let (queue, table) = runtime_persistent_term_table(&mut kernel, publication);
    table.put(key(), value).unwrap();
    let version = table.snapshot_version();
    let source = withdraw_runtime_persistent_term_binding(&table, key());
    assert!(queue.has_releases());
    drop((version, source_heap));
    let before = kernel.gc_accounting.totals();

    finish_literal_release_fanout(&mut kernel, &queue, &[&taskless, &host]);
    for target in [&taskless, &host] {
        assert_eq!(
            kernel.with_resident(target, |process| process
                .has_pending_selected_system_tasks()),
            Some(false),
            "the actual accepted source has no remaining native task"
        );
        assert_eq!(kernel.gc_accounting.totals(), before);
    }
    drop(source);
}

#[cfg(feature = "beam")]
#[test]
fn native_literal_release_keeps_major_progress_and_complete_dictionary_roots() {
    use crate::root_inventory::{RootCountPlan, RootScope, RustHostRootInventory};
    use dreamvm_process::PersistentLiteralReleaseNativePhase as Phase;

    struct Host(Arc<AtomicUsize>);
    impl dreamvm_rust_process::RustProcess for Host {
        fn handle_message_owned(&mut self, _: OwnedTerm) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    enum Finish {
        Copy,
        MaxHeapKill,
        DirectKill,
        PendingMessagesOverflow,
    }
    for finish in [
        Finish::Copy,
        Finish::MaxHeapKill,
        Finish::DirectKill,
        Finish::PendingMessagesOverflow,
    ] {
        let mut kernel = claimed_kernel();
        let callbacks = Arc::new(AtomicUsize::new(0));
        let pid = kernel
            .admit_root_rust_host(
                Host(callbacks.clone()),
                RootRustHostConfig::new(SpawnOpts::default(), "literal-dictionary"),
            )
            .unwrap();
        let initial = kernel.pending_resident_service_due(u64::MAX).unwrap();
        assert!(kernel.complete_pending_resident_service(&initial).unwrap());
        let publication = kernel
            .state
            .term_domain_lease()
            .fragment_publication_domain();
        let (queue, table) = runtime_persistent_term_table(&mut kernel, publication);
        let term_lease = kernel.state.term_domain_lease();
        let mut source_heap = dreamvm_gc::ProcessHeap::new_in_term_domain(term_lease).unwrap();
        let mut detach_retirement = None;
        let detached_value = source_heap.with_term_scope(|mut scope| {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(7)?;
                let tuple = builder.tuple(&[value])?;
                builder.select_result(tuple)
            })
            .unwrap();
            let mut root = scope.nil();
            let (built, _, _, incident) = scope
                .prepare_term_build(
                    term_lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts();
            assert!(!incident);
            built.publish_into(&mut root);
            scope.detach_owned_term(term_lease, root, &mut detach_retirement)
        });
        if let Some(cancellation) = detach_retirement {
            cancellation
                .retire()
                .expect("literal-dictionary source detach cancellation retires");
        }
        let value = detached_value
            .result
            .expect("literal-dictionary source value detaches");
        let key = || OwnedTerm::portable_small(1).unwrap();
        table.put(key(), value).unwrap();
        let version = table.snapshot_version();
        let value = version.lookup(key()).unwrap().unwrap();
        let (directory, attachment) = kernel.host_attachments.active_identity(&pid).unwrap();
        let (state, residents, native) = kernel
            .split_rust_host_gc_owner(
                &pid,
                directory,
                crate::host_attachment::RustHostEffectPurpose::Live,
            )
            .unwrap();
        let mut lease = residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_rust_host_gc_scope(attachment, |process, mut heap, mut store| {
                process.prepare_native_process_dictionary().unwrap();
                const DICTIONARY_SLOTS: usize = 8;
                let keys = [heap.small(1).unwrap(), heap.small(2).unwrap()];
                let buckets = keys.map(|key| {
                    let hash = heap.process_dictionary_key_hash(key).unwrap();
                    dreamvm_term::ResidentProcessDictionary::index_for_slots(DICTIONARY_SLOTS, hash)
                        .unwrap()
                });
                let mut changed_buckets = Vec::new();
                changed_buckets.try_reserve_exact(2).unwrap();
                if buckets[0] == buckets[1] {
                    changed_buckets.push(buckets[0]);
                } else if buckets[0] < buckets[1] {
                    changed_buckets.extend([buckets[0], buckets[1]]);
                } else {
                    changed_buckets.extend([buckets[1], buckets[0]]);
                }
                let mut candidate = process
                    .native_process_dictionary_mut()
                    .unwrap()
                    .prepare_candidate(heap.nil(), DICTIONARY_SLOTS, 2, &changed_buckets)
                    .unwrap();
                let plan = dreamvm_term::PreparedTermBuildCohortPlan::build(1, |builder, roots| {
                    let value = builder.existing(roots.first().unwrap())?;
                    let first_key = builder.small(1)?;
                    let second_key = builder.small(2)?;
                    let first = builder.tuple(&[first_key, value])?;
                    let second = builder.tuple(&[second_key, value])?;
                    let mut outputs = Vec::new();
                    outputs
                        .try_reserve_exact(changed_buckets.len())
                        .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
                    if buckets[0] == buckets[1] {
                        let nil = builder.nil()?;
                        let tail = builder.cons(second, nil)?;
                        outputs.push(builder.cons(first, tail)?);
                    } else if buckets[0] < buckets[1] {
                        outputs.extend([first, second]);
                    } else {
                        outputs.extend([second, first]);
                    }
                    builder.select_cohort_results(&outputs)
                })
                .unwrap()
                .into_transaction_plan();
                let mut imported_value = heap.nil();
                let mut zero = None;
                // Import the table value as one ordinary heap root, then pin
                // that root for the dictionary's existing-root cohort build.
                // The pin keeps both dictionary entries on the same literal
                // value while the complete process inventory remains intact.
                let imported = heap
                    .prepare_same_vm_owned_term_import_batch_install(
                        state.term_domain_lease(),
                        vec![value],
                        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        std::slice::from_mut(&mut imported_value),
                        |admission| {
                            let counts = RootCountPlan::rust_host(process);
                            let scope = RootScope::split_rust_host(
                                process,
                                RustHostResidentRootAuthorities {
                                    state: state.gc_root_authorities(),
                                    store: store.reborrow(),
                                },
                                native.reborrow(),
                            );
                            let inventory = RustHostRootInventory::new(scope, counts);
                            let inventory = inventory.admit(admission)?;
                            let (roots, retained) = inventory.into_process_region_install_parts();
                            zero = Some(retained);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    )
                    .unwrap()
                    .install_import_batch()
                    .unwrap();
                assert!(!imported.retirement_incident);
                let literal_area_admissions =
                    dreamvm_gc::ProcessLiteralAreaAdmissionCustody::from_owned(
                        imported.literal_area_admissions,
                    );
                assert!(
                    !literal_area_admissions.is_empty(),
                    "the dictionary value imports from its live persistent literal area"
                );
                drop(zero);
                let pin = heap
                    .with_term_ref(imported_value, |value| value.pin().unwrap())
                    .unwrap();
                let counts = RootCountPlan::rust_host(process);
                let scope = RootScope::split_rust_host(
                    process,
                    RustHostResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store: store.reborrow(),
                    },
                    native.reborrow(),
                );
                let inventory = RustHostRootInventory::new(scope, counts);
                let mut zero = None;
                let prepared = heap
                    .prepare_term_build_with_pins(
                        state.term_domain_lease(),
                        plan,
                        vec![pin],
                        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, retained) = inventory.into_process_region_install_parts();
                            zero = Some(retained);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    )
                    .unwrap();
                let (built, _, _, incident) = prepared.build().unwrap().into_parts();
                assert!(!incident);
                drop(zero);
                assert_eq!(built.cohort_len(), Some(changed_buckets.len()));
                let mut outputs = built.into_cohort().unwrap().into_values();
                for ordinal in 0..candidate.changed_bucket_count() {
                    let mut root = heap.nil();
                    let output = outputs.next().unwrap();
                    output.publish_into(&mut root);
                    candidate.publish_changed_root(ordinal, root).unwrap();
                }
                assert!(outputs.next().is_none());
                let dictionary = process.native_process_dictionary_mut().unwrap();
                candidate.ready_for(dictionary).unwrap();
                candidate.commit(dictionary).unwrap();
                drop(literal_area_admissions);
                // Literal release must dominate an already queued Minor request.
                process.request_gc(dreamvm_process::GcRequest::Minor);
            })
            .unwrap();
        lease.restore_origin().unwrap();
        // Install a real borrowed unread value while its table binding is
        // still published. Release must copy this Message before considering
        // the separate resident dictionary reference for Major.
        kernel
            .publish_selected_mailbox_payload(
                &pid,
                SelectedMailboxPayload::Owned(version.lookup(key()).unwrap().unwrap()),
                dreamvm_process::InboxMessageTokenPurpose::Preserve,
                false,
                true,
                Some(dreamvm_resources::SelectedMessageFrom::Process(pid.clone())),
                None,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            kernel.with_resident(&pid, |process| process.inbox.message_len()),
            Some(1)
        );
        let source = withdraw_runtime_persistent_term_binding(&table, key());
        assert!(queue.has_releases());
        drop((version, source_heap));
        // A selected receive must settle before marking, while the queued
        // message must not start a host callback during the later copy retry.
        let tracer = kernel.spawn_resident(SpawnOpts::default());
        let vm = Arc::new(
            dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
                Arc::new(SpawnDefaultsStore::new()),
                Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
                kernel.state.identity_domain().clone(),
            )
            .unwrap(),
        );
        {
            use dreamvm_trace::registry::{
                SESSION_DEFAULT, SelectedTraceDestination, SelectedTraceeAssociation,
            };
            let mut sessions = vm.trace_write();
            let reservation = sessions
                .reserve_selected_tracee(SESSION_DEFAULT, 1)
                .unwrap();
            sessions
                .publish_selected_tracee(
                    &reservation,
                    pid.clone(),
                    dreamvm_trace::registry::SelectedTraceePublication::Set {
                        flags: dreamvm_trace::flags::TRACE_RECEIVE,
                        association: SelectedTraceeAssociation::Direct(
                            SelectedTraceDestination::Process(tracer.clone()),
                        ),
                    },
                )
                .unwrap();
        }
        kernel.set_vm_registries(vm);
        kernel
            .publish_selected_mailbox_payload(
                &pid,
                SelectedMailboxPayload::Owned(OwnedTerm::portable_small(11).unwrap()),
                dreamvm_process::InboxMessageTokenPurpose::Preserve,
                false,
                true,
                Some(dreamvm_resources::SelectedMessageFrom::Process(pid.clone())),
                None,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            kernel.with_resident(&pid, |process| process.has_selected_receive_trace_holder()),
            Some(true)
        );
        drive_literal_release_to_target(&mut kernel, &queue, &pid, &[&pid, &tracer]);
        assert!(matches!(
            kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        kernel
            .host_attachments
            .install_pending_receive_recipe_for_test(
                &pid,
                tracer.clone(),
                dreamvm_process::ResidentSeqTraceReceiveRecipe::new(
                    OwnedTerm::portable_small(11).unwrap(),
                    OwnedTerm::portable_small(1).unwrap(),
                    9,
                    10,
                    None,
                    pid.clone(),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ),
            );
        let before = kernel.gc_accounting.totals();
        kernel.drain_native_process_signals_with_service(&pid, true, None, None, None);
        assert_eq!(kernel.gc_accounting.totals(), before);
        assert!(kernel.host_attachments.receive_trace_pending(&pid));
        assert_eq!(
            kernel.with_resident(&pid, |process| process
                .persistent_literal_release_native_phase()),
            Some(None),
            "an in-flight native receive retains the original signal before admission"
        );
        let (_, exits, _) = kernel.drive_rust_host_with(&pid, |_, _, _| {});
        assert!(exits.is_empty());
        assert!(!kernel.host_attachments.receive_trace_pending(&pid));
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        assert_eq!(kernel.gc_accounting.totals(), before);
        kernel.drain_native_process_signals_with_service(&pid, true, None, None, None);
        assert_eq!(
            kernel.with_resident(&pid, |process| process.has_selected_receive_trace_holder()),
            Some(false),
            "the original receive settlement precedes the release Major"
        );
        assert!(matches!(
            kernel.drain_selected_resident_staging(&tracer, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert_eq!(
            kernel.with_resident(&tracer, |process| process.inbox.message_len()),
            Some(2)
        );
        assert_eq!(kernel.gc_accounting.totals().0, before.0 + 1);
        assert!(kernel.gc_source_is_frozen(&pid));
        assert_eq!(
            kernel.with_resident(&pid, |process| process
                .persistent_literal_release_native_phase()),
            Some(Some(Phase::Copy {
                max_heap_reported: false
            }))
        );
        assert_eq!(
            kernel
                .residents
                .process_heap_observation(&pid)
                .unwrap()
                .unwrap()
                .minor_gcs,
            0
        );
        // A subsequent drained-GC pass cannot repeat the completed Major.
        kernel.collect_drained_rust_host_heaps();
        assert_eq!(kernel.gc_accounting.totals().0, before.0 + 1);
        // The ordinary native scope cannot mutate the completed Major heap.
        let (directory, attachment) = kernel.host_attachments.active_identity(&pid).unwrap();
        let (state, residents, native) = kernel
            .split_rust_host_gc_owner(
                &pid,
                directory,
                crate::host_attachment::RustHostEffectPurpose::Live,
            )
            .unwrap();
        let mut lease = residents.lease_pid(&pid).unwrap().unwrap();
        assert_eq!(
            lease.with_rust_host_gc_scope(attachment, |_, _, _| panic!("frozen ordinary body")),
            Err::<(), _>(crate::resident_store::ResidentRootAuthorityBlock::LiteralRelease)
        );
        lease
            .with_rust_host_literal_release_scope(attachment, |process, mut heap, mut store| {
                let before = heap.observation();
                assert_eq!(before.old_len, 0);
                assert!(before.young_contiguous_len > 0);
                assert_eq!(before.young_survivor_len, before.young_contiguous_len);
                assert!(before.young_contiguous_len < before.young_len);
                let unread_fragment_words = before.young_len - before.young_contiguous_len;
                assert!(process.message_queue_data_off_heap());
                assert_eq!(
                    process.literal_area_fragment_span_counts(),
                    (1, 0),
                    "literal release attaches one fragment to the unread mailbox message"
                );
                let plan = RootCountPlan::rust_host(process);
                let scope = RootScope::split_rust_host(
                    process,
                    RustHostResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store: store.reborrow(),
                    },
                    native.reborrow(),
                );
                let inventory = RustHostRootInventory::new(scope, plan);
                let mut zero = None;
                let observed = heap
                    .observe_heap_with_root_inventory(state.term_domain_lease(), |admission| {
                        let inventory = inventory.admit(admission)?;
                        let excluded = inventory.selected_mailbox_root_range();
                        let (roots, retained, post) =
                            inventory.into_process_region_collection_parts();
                        zero = Some(retained);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                            roots,
                            post,
                            Some((excluded, true)),
                        ))
                    })
                    .unwrap();
                drop(zero);
                assert!(before.young_len > 0);
                assert_eq!(
                    observed.young_len, before.young_contiguous_len,
                    "off-heap unread fragments are excluded while resident survivors remain visible"
                );
                assert_eq!(observed.young_survivor_len, before.young_survivor_len);
                assert_eq!(observed.fragment_words, unread_fragment_words);
                assert_eq!(observed.young_limit, before.young_limit);
                assert_eq!(observed.old_limit, before.old_limit);
                assert_eq!(heap.observation(), before);
                let roots = process
                    .native_process_dictionary()
                    .map(|dictionary| {
                        (0..dictionary.used_slots())
                            .map(|slot| dictionary.bucket_root(slot).unwrap())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let allocation = heap
                    .prepare_retired_persistent_literal_allocation(
                        &source,
                        dreamvm_gc::ProcessRegionMaxHeapPolicy {
                            limit: None,
                            kill: false,
                            include_shared_binaries: false,
                            off_heap_mailbox: true,
                            check_minor_before_full: false,
                        },
                    )
                    .unwrap()
                    .unwrap();
                let refused = heap.copy_retired_persistent_literals(
                    state.term_domain_lease(),
                    &source,
                    allocation,
                    |_| {
                        Err::<_, crate::root_inventory::RootInventoryAdmissionError>(
                            crate::root_inventory::RootInventoryAdmissionError::Allocation,
                        )
                    },
                );
                assert!(matches!(
                    refused,
                    Err(dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                        crate::root_inventory::RootInventoryAdmissionError::Allocation
                    ))
                ));
                assert_eq!(heap.observation(), before);
                let current_roots = process
                    .native_process_dictionary()
                    .map(|dictionary| {
                        (0..dictionary.used_slots())
                            .map(|slot| dictionary.bucket_root(slot).unwrap())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                assert_eq!(current_roots, roots);
                assert!(process.persistent_literal_release_freezes_source());
            })
            .unwrap();
        lease.restore_origin().unwrap();
        match finish {
            Finish::MaxHeapKill => {
                kernel.with_resident_mut(&pid, |process| {
                    process.flags.max_heap_size = Some(1);
                    process.flags.max_heap_size_kill = true;
                    process.flags.max_heap_size_error_logger = false;
                });
                assert!(
                    kernel
                        .complete_rust_host_persistent_literal_release(&pid)
                        .is_err()
                );
                assert!(
                    !kernel.resident_is_alive(&pid) || kernel.resident_has_pending_owner_exit(&pid)
                );
                drive_original_kernel_terminal(&mut kernel);
            }
            Finish::Copy => {
                let (progressed, exits, _) = kernel.drive_rust_host_with(&pid, |_, _, _| {});
                assert!(progressed);
                assert!(exits.is_empty());

                assert!(!kernel.gc_source_is_frozen(&pid));
                assert_eq!(
                    kernel.with_resident(&pid, |process| process
                        .has_pending_persistent_literal_release()),
                    Some(false)
                );
                let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
                lease
                    .with_rust_host_gc_scope(attachment, |process, mut heap, _| {
                        let dictionary = process
                            .native_process_dictionary()
                            .expect("the copied dictionary keeps its owner");
                        assert_eq!(dictionary.len(), 2);
                        let mut pairs = Vec::new();
                        pairs.try_reserve_exact(dictionary.len()).unwrap();
                        heap.visit_process_dictionary_pairs(dictionary, |_, key, value| {
                            pairs.push((key, value));
                            Ok::<_, core::convert::Infallible>(())
                        })
                        .unwrap();
                        assert_eq!(pairs[0].1, pairs[1].1);
                        heap.with_term_ref(pairs[0].1, |value| {
                            assert_eq!(value.tuple_arity().unwrap(), Some(1));
                            assert_eq!(
                                value.with_tuple_element(0, |item| item.as_small()).unwrap(),
                                Some(Some(7))
                            );
                        })
                        .unwrap();
                        // This law installs only the selected persistent source.
                        // Its completed resident copy removes every such origin.
                        assert!(!heap.has_persistent_literal_origins());
                        assert!(heap.observation().old_len > 0);
                    })
                    .unwrap();
                lease.restore_origin().unwrap();
            }
            Finish::DirectKill => {
                kernel.exit_process(&pid, ExitReason::Killed);
                assert!(
                    !kernel.resident_is_alive(&pid) || kernel.resident_has_pending_owner_exit(&pid)
                );
                drive_original_kernel_terminal(&mut kernel);
            }
            Finish::PendingMessagesOverflow => {
                assert!(queue.has_releases());
                assert!(matches!(
                    kernel.select_pending_work_overflow_exit(
                        &pid,
                        dreamvm_process::PendingWorkKind::PendingMessages,
                        dreamvm_process::PendingWorkLimit::new(17).expect("positive limit"),
                    ),
                    Ok(ResidentTerminalStart::Deferred)
                ));
                assert!(kernel.resident_has_pending_owner_exit(&pid));
                assert!(queue.has_releases());
                assert!(kernel.gc_source_is_frozen(&pid));
                drive_frozen_pending_messages_overflow_to_dead(&mut kernel, &pid, &queue);
            }
        }
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        assert_eq!(kernel.gc_accounting.totals().0, before.0 + 1);
        finish_literal_release_fanout(&mut kernel, &queue, &[&pid, &tracer]);
        drop(source);
    }
}

#[cfg(feature = "beam")]
#[test]
fn native_host_service_retains_accepted_cold_introspection() {
    struct Host;
    impl dreamvm_rust_process::RustProcess for Host {
        fn handle_message_owned(&mut self, _: OwnedTerm) {}
    }
    let mut kernel = claimed_kernel();
    let pid = kernel
        .admit_root_rust_host(
            Host,
            RootRustHostConfig::new(SpawnOpts::default(), "signal-cohort"),
        )
        .unwrap();
    let initial = kernel.pending_resident_service_due(u64::MAX).unwrap();
    assert_eq!(initial.pid(), &pid);
    kernel.complete_pending_resident_service(&initial).unwrap();
    assert!(!kernel.resident_has_pending_service(&pid));

    for items in [
        dreamvm_resources::IntrospectItems::CurrentFunction,
        dreamvm_resources::IntrospectItems::GcInfo,
        dreamvm_resources::IntrospectItems::OwnerRead(OwnedTerm::portable_atom(
            erly_symbols::Atom::known("memory"),
        )),
    ] {
        // Actual host introspection remains selected after its arrival has
        // moved into the accepted cold request, with no Inbox signal left.
        let requester = kernel.spawn_resident(SpawnOpts::default());
        let (ack, _wait) = dreamvm_resources::ResidentIntrospectReplyAck::channel();
        let reply = kernel
            .state
            .prepare_resident_delivery_route(&requester)
            .unwrap()
            .unwrap()
            .prepare_introspect_reply(ack)
            .unwrap();
        let request = kernel
            .state
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap()
            .prepare_introspect_request(items, reply, false)
            .unwrap();
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, request)
                })
                .unwrap()
        );
        assert!(matches!(
            kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        // The staging boundary installs the boxed signal. Its selected
        // system-service pass admits that signal into the cold request.
        assert!(kernel.drain_native_process_signals_with_service(&pid, true, None, None, None));
        assert!(
            !kernel
                .with_resident(&pid, dreamvm_process::Process::has_pending_signals)
                .unwrap()
        );
        assert!(kernel.resident_has_pending_service(&pid));
        assert!(matches!(
            kernel.complete_rust_host_selected_introspect(&pid, None),
            Ok(true)
        ));
        let service = kernel.pending_resident_service_due(u64::MAX).unwrap();
        assert_eq!(service.pid(), &pid);
        kernel.complete_pending_resident_service(&service).unwrap();
        assert!(!kernel.resident_has_pending_service(&pid));
    }
}

#[test]
fn native_kernel_drives_rust_host_through_resident_operations() {
    struct RecordingHost(Arc<AtomicUsize>);

    impl dreamvm_rust_process::RustProcess for RecordingHost {
        fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let mut kernel = claimed_kernel();
    let seen = Arc::new(AtomicUsize::new(0));
    let pid = kernel
        .admit_root_rust_host(
            RecordingHost(Arc::clone(&seen)),
            RootRustHostConfig::new(SpawnOpts::default(), "resident-ops-drive-test"),
        )
        .expect("test process capacity");
    let route = kernel
        .state()
        .prepare_resident_delivery_route(&pid)
        .unwrap()
        .unwrap();
    let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
        OwnedTerm::portable_small(1).unwrap(),
    )
    .into_local_message(
        false,
        dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
    );
    let delivery = route
        .prepare_user_message_recover(message)
        .unwrap_or_else(|_| panic!("the admitted host retains its exact route"));
    assert!(
        kernel
            .with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            })
            .unwrap()
    );
    #[cfg(feature = "beam")]
    assert!(matches!(
        kernel.drain_selected_resident_staging(&pid, None),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    #[cfg(not(feature = "beam"))]
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&pid, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    for _ in 0..4 {
        let _ = kernel.drive_hosts();
        if seen.load(Ordering::SeqCst) == 1 {
            break;
        }
    }
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[test]
fn native_host_collection_applies_max_heap_policy_to_drained_owner() {
    struct RecordingHost(Arc<AtomicUsize>);

    impl dreamvm_rust_process::RustProcess for RecordingHost {
        fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    for kill in [false, true] {
        let mut kernel = claimed_kernel();
        let seen = Arc::new(AtomicUsize::new(0));
        let pid = kernel
            .admit_root_rust_host(
                RecordingHost(Arc::clone(&seen)),
                RootRustHostConfig::new(SpawnOpts::default(), "resident-ops-drive-test"),
            )
            .expect("test process capacity");
        let route = kernel
            .state()
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap();
        let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
            OwnedTerm::portable_small(1).unwrap(),
        )
        .into_local_message(
            false,
            dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
        );
        let delivery = route
            .prepare_user_message_recover(message)
            .unwrap_or_else(|_| panic!("the admitted host retains its exact route"));
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        #[cfg(feature = "beam")]
        assert!(matches!(
            kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        #[cfg(not(feature = "beam"))]
        assert!(matches!(
            kernel.drain_native_selected_resident_staging(&pid, ResidentStagedDrainIntent::Service),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        for _ in 0..4 {
            let _ = kernel.drive_hosts();
            if seen.load(Ordering::SeqCst) == 1 {
                break;
            }
        }
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        // Exercise the collector policy after actual callback consumption.
        // A tiny limit during message detachment would test admission instead.
        {
            let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
            let process = lease.process_mut();
            process.flags.max_heap_size = Some(1);
            process.flags.max_heap_size_kill = kill;
            process.flags.max_heap_size_error_logger = false;
            process.request_gc(dreamvm_process::GcRequest::Major);
            lease.restore_origin().unwrap();
        }
        kernel.collect_drained_rust_host_heaps();
        assert_eq!(
            seen.load(Ordering::SeqCst),
            1,
            "collection and terminal settlement must not replay the callback"
        );
        if kill {
            for _ in 0..4 {
                let Some(due) = kernel.pending_owner_exit_retry_deadline() else {
                    break;
                };
                #[cfg(feature = "beam")]
                let exit = kernel.drive_due_pending_owner_exit(due);
                #[cfg(not(feature = "beam"))]
                let exit = kernel.drive_due_native_owner_exit(due);
                match exit {
                    Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
                    | Some(PendingSelectedOwnerExitDrive::Contained(prepared)) => {
                        kernel.finish_prepared_selected_resident_terminal(prepared);
                    }
                    Some(PendingSelectedOwnerExitDrive::Reparked) => {
                        let _ = kernel.drive_hosts();
                    }
                    Some(PendingSelectedOwnerExitDrive::Deferred) | None => {}
                }
            }
            assert_eq!(seen.load(Ordering::SeqCst), 1);
        }
        let observation = kernel.residents.process_heap_observation(&pid).unwrap();
        if kill {
            assert!(
                observation.is_none(),
                "max heap kill closes the actual host owner"
            );
            assert!(kernel.host_attachments.active_identity(&pid).is_none());
        } else {
            assert_eq!(
                observation.unwrap().live_words,
                0,
                "a nonkilling limit still completes canonical collection"
            );
            let lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
            assert!(lease.process().flags.gc_request.is_none());
            lease.restore_origin().unwrap();
        }
    }
}

#[cfg(feature = "beam")]
#[test]
fn rust_host_source_detach_charges_retry_and_ready_to_process_and_vm() {
    struct OpaqueHost;
    impl dreamvm_rust_process::RustProcess for OpaqueHost {
        fn handle_message_owned(&mut self, _: OwnedTerm) {}
    }

    let spawn_defaults = Arc::new(SpawnDefaultsStore::new());
    let atom_table = Arc::new(AtomTable::default());
    let state = ProcessState::new_with_runtime_limits(
        Arc::clone(&atom_table),
        Arc::clone(&spawn_defaults),
        Arc::new(PendingWorkDefaultsStore::with_limits(
            PendingWorkLimits::new(),
        )),
        ProcessLimit::default(),
    );
    let mut kernel = ProcessKernel::from_state(atom_table, state, 0);
    kernel
        .claim_resident_home()
        .expect("the test owns its final Home");
    let vm = Arc::new(
        dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
            spawn_defaults,
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            kernel.state.identity_domain().clone(),
        )
        .expect("qualified original test VM clock"),
    );
    kernel.set_vm_registries(Arc::clone(&vm));
    let pid = kernel
        .admit_root_rust_host(
            OpaqueHost,
            RootRustHostConfig::new(SpawnOpts::default(), "detach-accounting"),
        )
        .expect("test host admission");
    let (directory, key) = kernel.host_attachments.active_identity(&pid).unwrap();
    let preflight = match kernel.prepare_rust_host_selected_send_preflight_for(
        &pid,
        crate::task::PendingResidentSendTarget::Pid(pid.clone()),
        crate::host_attachment::RustHostEffectPurpose::Live,
    ) {
        RustHostResidentSendPreflightOutcome::Ready(preflight) => preflight,
        _ => panic!("the live host accepts its own stable route"),
    };
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        // Canonical staging admits the full conservative comparison work:
        // 32 scalar keys, five merge levels, then adjacent duplicate checks.
        let comparisons = 32 * 5 + 31;
        let semantic_work = comparisons * 32 * 32 + 32 + 32 * 6;
        let pairs = (0..32)
            .map(|key| Ok((builder.small(key)?, builder.small(key + 100)?)))
            .collect::<Result<Vec<_>, RegionSetTermBuildRejection>>()?;
        let map = builder.canonical_map(
            &pairs,
            dreamvm_term::CanonicalMapBuildBudget::new(32, comparisons, semantic_work, 65536),
        )?;
        let key = builder.small(32)?;
        let value = builder.small(999)?;
        let operands = builder.tuple(&[map, key, value])?;
        builder.select_result(operands)
    })
    .unwrap();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "apply_intercept_dispatch_test",
    ))
    .unwrap();
    let module = Arc::new(dreamvm_ir::lower(&repr, &dreamvm_bif_erlang::BifTable::new()).unwrap());
    let mut server = dreamvm_code_server::CodeServer::new(
        kernel.state.identity_domain().clone(),
        Arc::clone(&kernel.atom_table),
    );
    let info = module.loaded_info();
    let mut claim = server
        .reserve_module_activation(module, info, None)
        .unwrap();
    claim
        .prepare_activation(kernel.state.term_domain_lease())
        .unwrap();
    let activated = server
        .complete_activated_direct(claim.into_prepared().unwrap())
        .unwrap();
    let capability = activated.lexical_semantic_capability();
    // Already-owned payloads do not require resident graph traversal.
    // The real resident sequential-trace label supplies the detach work.
    let atoms = Arc::clone(&kernel.atom_table);
    let (state, residents, native_owner) = kernel
        .split_rust_host_gc_owner(
            &pid,
            directory,
            crate::host_attachment::RustHostEffectPurpose::Live,
        )
        .unwrap();
    let mut lease = residents.lease_pid(&pid).unwrap().unwrap();
    lease
        .with_rust_host_gc_scope(key, |process, mut heap_scope, mut store| {
            let mut metadata = process.prepare_selected_seq_trace_default().unwrap();
            metadata.selected_replace_flag(dreamvm_process::SeqTraceFlag::Send, true);
            let root_plan = RootCountPlan::rust_host(process);
            let root_map = root_plan.terminal_term_build_root_map().unwrap();
            let authorities = RustHostResidentRootAuthorities {
                state: state.gc_root_authorities(),
                store: store.reborrow(),
            };
            let scope = RootScope::split_rust_host(process, authorities, native_owner.reborrow());
            let inventory = RustHostRootInventory::new(scope, root_plan);
            let mut zero_roots = None;
            let prepared = heap_scope
                .prepare_term_build(
                    state.term_domain_lease(),
                    plan,
                    root_map,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |admission| {
                        let (roots, retained) = inventory
                            .admit(admission)?
                            .into_process_region_install_parts();
                        zero_roots = Some(retained);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                    },
                )
                .unwrap();
            let (operands, _, _, incident) = prepared.build().unwrap().into_parts();
            assert!(!incident);
            drop(zero_roots);
            let mut words = [heap_scope.nil(); 3];
            let _literal_area_admissions = heap_scope
                .unpack_built_tuple_into(operands, &mut words)
                .unwrap();

            // Hash the actual keys through the same lexical semantic engine
            // used by the point producer, then promote the 32-pair map.
            let mut hashes = Vec::new();
            for key in 0..=32 {
                let key_word = heap_scope.small(key).unwrap();
                let mut workspace = dreamvm_term::PreparedLexicalSemanticWorkspace::new();
                let mut completed = None;
                for _ in 0..64 {
                    match heap_scope
                        .start_or_resume_lexical_semantic_hash(
                            &mut workspace,
                            &capability,
                            dreamvm_term::PreparedLexicalSemanticOperandRef::Resident(key_word),
                            64,
                        )
                        .unwrap()
                    {
                        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress::Pending {
                            ..
                        } => {}
                        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                            ..
                        } => {
                            workspace.try_reserve_pending_hash_capacity().unwrap();
                        }
                        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress::Ready {
                            result: dreamvm_term::PreparedLexicalSemanticResult::Hash(hash),
                            ..
                        } => {
                            completed = Some(hash);
                            break;
                        }
                        _ => panic!("an integer key completes an exact semantic hash"),
                    }
                }
                hashes.push(completed.expect("a scalar key finishes within its bounded work"));
            }
            let incoming_hash = hashes.pop().unwrap();
            let promotion =
                dreamvm_term::PreparedMapUpdateFlatPromotion::new(hashes, (0..33).collect(), 32)
                    .unwrap();
            let key = words[1];
            let value = words[2];
            let attempt = heap_scope
                .try_install_nonmoving_map_update_point(
                    state.term_domain_lease(),
                    1,
                    &mut words[0],
                    key,
                    value,
                    incoming_hash,
                    dreamvm_term::PreparedMapUpdatePointRoute::FlatPromote {
                        insertion: 32,
                        pair_count: 32,
                    },
                    Some(promotion),
                )
                .unwrap();
            let commit = match attempt {
                dreamvm_gc::ProcessRegionMapUpdatePointAttempt::Committed(commit) => commit,
                dreamvm_gc::ProcessRegionMapUpdatePointAttempt::NeedsInventory(pending) => {
                    let root_plan = RootCountPlan::rust_host(process);
                    let authorities = RustHostResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store: store.reborrow(),
                    };
                    let scope =
                        RootScope::split_rust_host(process, authorities, native_owner.reborrow());
                    let inventory = RustHostRootInventory::new(scope, root_plan);
                    let (retained, commit) = heap_scope
                        .install_prepared_map_update_point(
                            state.term_domain_lease(),
                            pending,
                            |admission| {
                                for word in words {
                                    admission.admit(word).unwrap();
                                }
                                let (mut roots, retained) = inventory
                                    .admit(admission)
                                    .unwrap()
                                    .into_process_region_install_parts();
                                let first = roots.len();
                                roots.extend(words.iter_mut());
                                Ok::<_, core::convert::Infallible>((
                                    roots,
                                    retained,
                                    first,
                                    first + 1,
                                    first + 2,
                                ))
                            },
                        )
                        .unwrap();
                    drop(retained);
                    commit
                }
            };
            assert!(commit.changed);
            assert!(!commit.retirement_incident);

            // Publish the promoted value through the ordinary selected
            // result builder before attaching its real process token.
            let root_plan = RootCountPlan::rust_host(process);
            let first = root_plan.capacity();
            let root_map = dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                first + 3,
                Box::new([first]),
            )
            .unwrap();
            let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                let root = roots
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let map = builder.existing(root)?;
                builder.select_result(map)
            })
            .unwrap();
            let authorities = RustHostResidentRootAuthorities {
                state: state.gc_root_authorities(),
                store: store.reborrow(),
            };
            let scope = RootScope::split_rust_host(process, authorities, native_owner.reborrow());
            let inventory = RustHostRootInventory::new(scope, root_plan);
            let mut zero_roots = None;
            let prepared = heap_scope
                .prepare_term_build(
                    state.term_domain_lease(),
                    plan,
                    root_map,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |admission| {
                        for word in words {
                            admission.admit(word).unwrap();
                        }
                        let (mut roots, retained) = inventory
                            .admit(admission)
                            .unwrap()
                            .into_process_region_install_parts();
                        assert_eq!(roots.len(), first);
                        roots.extend(words.iter_mut());
                        zero_roots = Some(retained);
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .unwrap();
            let (label, _, _, incident) = prepared.build().unwrap().into_parts();
            assert!(!incident);
            drop(zero_roots);
            process.commit_selected_seq_trace_token(label, metadata, heap_scope.nil(), false);
        })
        .unwrap();
    lease.finish_parked();
    let source = OwnedTerm::portable_small(73).unwrap();
    let mut pending = crate::host_attachment::PendingSelectedRustHostSend::from_state_for(
        crate::host_attachment::RustHostEffectPurpose::Live,
        crate::host_attachment::PendingSelectedRustHostSendState::Owned {
            preflight,
            source,
            retirement_incident: false,
        },
    );
    let mut charged_retry = false;
    // Each Hybrid map entry advances through bounded detach phases.
    for _ in 0..4096 {
        let before = kernel.with_resident(&pid, |p| p.reductions).unwrap();
        let vm_before = vm.runtime_metrics.reductions_total();
        let outcome = kernel.prepare_rust_host_selected_send_source(&pid, directory, key, pending);
        let charged = kernel.with_resident(&pid, |p| p.reductions).unwrap() - before;
        assert_eq!(vm.runtime_metrics.reductions_total() - vm_before, charged);
        match outcome {
            RustHostSendSourceSettlement::Retry(restored)
            | RustHostSendSourceSettlement::PhaseAdvanced(restored) => {
                charged_retry |= charged > 0;
                pending = restored;
            }
            RustHostSendSourceSettlement::Ready(prepared) => {
                assert!(
                    charged_retry,
                    "the resident trace label requires charged detach retries"
                );
                drop(prepared);
                return;
            }
            _ => panic!("the admitted same-VM source remains recoverable"),
        }
    }
    panic!("the bounded source detach did not finish");
}

#[cfg(not(feature = "beam"))]
#[derive(Encode)]
#[term(tuple)]
struct MultiPing(u32);

#[cfg(not(feature = "beam"))]
#[derive(Decode, Encode)]
#[term(tuple)]
struct MultiPong(u32);

#[cfg(not(feature = "beam"))]
impl Request for MultiPing {
    type Reply = MultiPong;
}

#[test]
fn existing_eval_handles_observe_complete_live_identity_assignment() {
    let kernel = claimed_kernel();
    let before = kernel.eval_handle();
    let assigned = erly_symbols::NodeName::parse("embedded@host").unwrap();
    let creation = 17;

    assert!(kernel.reply_scope().belongs_to(before.vm_identity_domain()));
    let incarnation = kernel
        .state()
        .identity_domain()
        .begin_distribution_incarnation()
        .unwrap();
    let mut reservation =
        dreamvm_term::NodeIdentityReservation::exact(assigned.clone(), creation).unwrap();
    kernel
        .state()
        .identity_domain()
        .activate_distribution(&incarnation, &mut reservation)
        .unwrap();
    let after = kernel.eval_handle();

    assert!(
        before
            .vm_identity_domain()
            .same_vm(after.vm_identity_domain())
    );
    assert_eq!(before.live_node(), assigned);
    assert_eq!(after.live_node(), assigned);
    assert_eq!(
        after.vm_identity_domain().wire_identity().creation(),
        creation
    );
    assert_eq!(
        before.vm_identity_domain().wire_identity(),
        after.vm_identity_domain().wire_identity(),
        "a handle created before activation observes the same complete snapshot"
    );
    assert_eq!(before.node().as_str(), assigned.as_str());
    assert_eq!(
        before
            .mint_alias()
            .expect("mint live eval alias")
            .node_atom()
            .as_str(),
        assigned.as_str()
    );
}

/// EEP-76 priority delivery in the task-less drain: a `[priority]` link's
/// trapped `{'EXIT', ...}` and a `[priority]` monitor's `{'DOWN', ...}` go
/// into the priority prefix, ahead of ordinary mailbox traffic.
///
/// A Rust host or fiber runs no bytecode, so nothing drives its signal
/// queue except this drain. It read neither priority source: not the
/// receiver's own `priority_links` (which it also never removed alongside
/// the link, leaving the set a superset of `links`), and not the
/// alias-exit flag on the signal, which it discarded with `..`. Both
/// messages therefore landed at the mailbox tail, behind whatever ordinary
/// traffic was already queued. OTP reads both in
/// `erts_proc_sig_handle_exit` and delivers to the priority prefix; the
/// interpreter's own drain has done the same all along.
#[test]
fn taskless_drain_delivers_priority_exit_and_down_to_the_prefix() {
    let mut kernel = claimed_kernel();
    let host = kernel.spawn_resident(SpawnOpts::default());
    let peer = kernel.spawn_resident(SpawnOpts::default());
    kernel
        .with_resident_mut(&host, |host| host.flags.trap_exit = true)
        .expect("host");

    // An ordinary message is already queued, so a tail enqueue is visibly
    // wrong: the priority entries must land in front of it.
    let route = kernel
        .state()
        .prepare_resident_delivery_route(&host)
        .unwrap()
        .unwrap();
    let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
        OwnedTerm::portable_small(1).unwrap(),
    )
    .into_local_message(
        false,
        dreamvm_resources::SelectedMessageFrom::Process(peer.clone()),
    );
    let delivery = route
        .prepare_user_message_recover(message)
        .unwrap_or_else(|_| panic!("the ordinary message enters its exact route"));
    assert!(
        kernel
            .with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            })
            .unwrap()
    );
    #[cfg(feature = "beam")]
    assert!(matches!(
        kernel.drain_selected_resident_staging(&host, None),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    #[cfg(not(feature = "beam"))]
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&host, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained { .. }
    ));

    // A `[priority]` link and a `[priority]` monitor, both marked on the
    // receiver's own half exactly as `link/2` and `monitor/3` do.
    assert!(kernel.with_resident_ops(|residents| residents.link(&host, &peer)));
    kernel.with_resident_ops(|residents| residents.mark_link_priority(&host, &peer));
    let mref = kernel.services.mint_ref();
    kernel
        .with_resident_ops(|residents| residents.monitor(&host, &peer, mref.clone()))
        .expect("monitor the peer");
    kernel.with_resident_ops(|residents| residents.mark_monitor_priority(&host, &mref));

    let peer_snapshot = kernel
        .with_resident(&peer, |peer| peer.pid.clone())
        .expect("peer");
    let exit = dreamvm_process::ResidentSignalPublicationRecipe::selected_local_exit(
        peer_snapshot.clone(),
        dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal,
        vec![OwnedTerm::portable_small(7).unwrap()],
        None,
        true,
    )
    .unwrap();
    let down = dreamvm_process::ResidentSignalPublicationRecipe::down(
        mref.clone(),
        dreamvm_process::MonitorObject::Pid(peer_snapshot),
        dreamvm_term::OwnedTermCohort::new(vec![OwnedTerm::portable_small(8).unwrap()]).unwrap(),
    )
    .unwrap();
    for recipe in [exit, down] {
        let route = kernel
            .state()
            .prepare_resident_delivery_route(&host)
            .unwrap()
            .unwrap();
        let delivery = route
            .prepare_signal_recipe(recipe)
            .unwrap_or_else(|_| panic!("the priority signal enters its exact route"));
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
    }
    #[cfg(feature = "beam")]
    assert!(matches!(
        kernel.drain_selected_resident_staging(&host, None),
        ResidentStagedDrainOutcome::SignalBoundary {
            retirement_incident: false
        }
    ));
    #[cfg(not(feature = "beam"))]
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&host, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained { .. }
    ));

    assert!(kernel.drain_native_process_signals(&host));
    for _ in 0..64 {
        #[cfg(feature = "beam")]
        if kernel.resident_has_staged_ingress(&host) {
            assert!(matches!(
                kernel.drain_selected_resident_staging(&host, None),
                ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident: false
                } | ResidentStagedDrainOutcome::Drained {
                    retirement_incident: false
                }
            ));
        }
        if kernel
            .with_resident(&host, |process| {
                process.inbox.signal_len() == 0 && process.resident_signal_fold_request().is_none()
            })
            .unwrap()
            && !kernel.resident_has_staged_ingress(&host)
        {
            break;
        }
        kernel.drain_native_process_signals(&host);
    }
    #[cfg(feature = "beam")]
    assert!(matches!(
        kernel.drain_selected_resident_staging(&host, None),
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false,
        }
    ));
    assert!(!kernel.resident_has_staged_ingress(&host));
    assert!(
        kernel
            .with_resident(&host, |process| {
                process.inbox.signal_len() == 0 && process.resident_signal_fold_request().is_none()
            })
            .unwrap(),
        "both original priority signal folds settle"
    );

    let take_message = |kernel: &mut ProcessKernel| {
        // A native take retains its original candidate across bounded
        // detach admission. Each retry restores the same resident lease.
        let mut work_performed = 0;
        for attempt in 0..64 {
            let key = LocalPidKey::validated(kernel.state.identity_domain(), &host).unwrap();
            let state = &mut kernel.state;
            let mut lease = kernel.residents.lease_pid(&host).unwrap().unwrap();
            let mut detach_retirement = None;
            let taken = lease.with_exact_resident(|resident, mut heap_scope| {
                let (process, metadata) = resident.split();
                let lender = CurrentResident::new(&host, &key, state.identity_domain(), process);
                let terms = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
                let mut context = ResidentCallbackContext {
                    state,
                    residents: ResidentAccess::CurrentMetadata { metadata },
                    current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                    pending_selected_timer_delivery: None,
                };
                ResidentOps::with_callbacks_with_current_heap_and_native_mailbox_detach_retirement(
                    &mut context,
                    &ResidentCallbackContext::CALLBACKS,
                    lender,
                    &terms,
                    &mut detach_retirement,
                    |ops| ops.take_native_mailbox_message_owned(&host),
                )
            });
            lease.finish_parked();
            if let Some(retirement) = detach_retirement {
                retirement.retire().unwrap();
            }
            work_performed += taken.work_performed;
            match taken.result {
                Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending) if attempt < 63 => {
                }
                result => {
                    if result.as_ref().is_ok_and(Option::is_some) {
                        assert!(work_performed > 0, "native detach work reaches its caller");
                    }
                    return result.unwrap().map(|(message, token)| {
                        drop(token);
                        message
                    });
                }
            }
        }
        unreachable!("the final bounded take returns its original outcome")
    };
    for (tag, reason_field, reason) in [("EXIT", 2, 7), ("DOWN", 4, 8)] {
        let message = take_message(&mut kernel).expect("priority delivery arrives first");
        let root = dreamvm_term::OwnedTermRolePath::root();
        let roles = message
            .select_same_backing_roles(
                vec![
                    root.tuple_field(0).unwrap(),
                    root.tuple_field(reason_field).unwrap(),
                ]
                .into_boxed_slice(),
            )
            .unwrap()
            .into_roles();
        assert_eq!(
            roles[0].as_portable_atom().map(|atom| atom.as_str()),
            Some(tag)
        );
        assert_eq!(roles[1].as_portable_small(), Some(reason));
    }
    assert_eq!(
        take_message(&mut kernel).unwrap().as_portable_small(),
        Some(1),
        "ordinary traffic follows both priority messages"
    );
    assert!(take_message(&mut kernel).is_none());

    // The marks leave with their relationships, keeping `priority_links` a
    // subset of `links` and `priority_monitors_out` of `monitors_out`.
    kernel
        .with_resident(&host, |host| {
            let rare = host.rare_opt().expect("host has rare state");
            assert!(rare.priority_links.is_empty());
            assert!(!rare.priority_monitors_out.contains(&mref));
        })
        .expect("host");
}

/// A link-propagated exit arriving after this process called `unlink` and
/// while it awaits the ack is ignored and destroyed, not applied.
///
/// OTP's `erts_proc_sig_handle_exit` treats a present-but-`unlinking` link
/// as no longer active, which is the unlink-before-kill invariant: without
/// it a `kill` walking back over the severed link kills the unlinker and
/// cascades onto every other process it is still linked to. The
/// interpreter's drain has always honoured it; the task-less drain checked
/// only whether the link was present.
#[test]
fn taskless_drain_ignores_a_link_exit_from_a_peer_being_unlinked() {
    let mut kernel = claimed_kernel();
    let host = kernel.spawn_resident(SpawnOpts::default());
    let peer = kernel.spawn_resident(SpawnOpts::default());
    assert!(kernel.with_resident_ops(|residents| residents.link(&host, &peer)));

    let peer_snapshot = kernel
        .with_resident(&peer, |peer| peer.pid.clone())
        .expect("peer");
    kernel
        .with_resident_mut(&host, |host_proc| {
            // `unlink/1` severs the caller's half from its own view
            // immediately and records the in-flight ack.
            host_proc
                .rare_mut()
                .links_unlinking
                .insert(peer_snapshot.clone(), 1);
            host_proc.push_signal(dreamvm_process::Signal::Exit {
                from: peer_snapshot,
                origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                reason: ExitReason::Kill,
                link_exit: true,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("host");

    assert!(kernel.drain_native_process_signals(&host));

    kernel
        .with_resident(&host, |host_proc| {
            assert_eq!(host_proc.inbox.message_len(), 0, "no EXIT message either");
            let rare = host_proc.rare_opt().expect("host has rare state");
            assert!(
                rare.links_unlinking.is_empty(),
                "the peer is dead, so the pending unlink ack can never arrive"
            );
            assert!(rare.links.is_empty());
        })
        .expect("the unlinker must survive");
}

#[cfg(feature = "beam")]
#[test]
fn selected_deferred_message_retains_mode_and_placement() {
    for (compound, force_fragment) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(7)?;
            let value = if compound {
                builder.tuple(&[value])?
            } else {
                value
            };
            builder.select_result(value)
        })
        .unwrap();
        let (payload, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            kernel.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        let message = dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
            payload,
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
        )
        .unwrap();
        let route = kernel
            .state
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap();
        let delivery = route.prepare_user_message(message).ok().unwrap();
        let mut accepted = None;
        kernel.with_resident_owner(|owner| {
            assert!(matches!(
                dreamvm_process::commit_selected_resident_message_delivery_with(
                    owner,
                    delivery,
                    force_fragment,
                    || Some(()),
                    &mut accepted,
                ),
                Ok(Ok(true))
            ));
        });
        assert_eq!(
            accepted,
            Some(dreamvm_process::InboxMessageDataMode::OnHeap)
        );
        kernel
            .with_resident_mut(&pid, |process| {
                let owner = process.take_arrival_owner_claim().unwrap();
                let mut drain =
                    dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
                let front = drain.claim_front().unwrap();
                process
                    .admit_fenced_staged_message(front, Vec::new())
                    .unwrap_or_else(|_| {
                        panic!("the original selected source enters its placeholder")
                    });
                process.restore_arrival_owner_claim(drain.into_owner_claim());
                process.set_message_queue_data_requested(true);
            })
            .unwrap();
        assert!(matches!(
            kernel.drive_selected_deferred_message(&pid),
            DeferredMessageSliceOutcome::Installed { .. }
        ));
        kernel
            .with_resident(&pid, |process| {
                assert_eq!(process.inbox.message_len(), 1);
                assert_eq!(
                    process.inbox.literal_area_fragment_span_counts().0,
                    usize::from(compound && force_fragment)
                );
            })
            .unwrap();
        let message = (0..64)
            .find_map(|_| match kernel.test_take_mailbox_message(&pid) {
                Ok(message) => message,
                Err(SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) => None,
                Err(error) => panic!("mailbox observation refused: {error:?}"),
            })
            .expect("the original deferred message is received");
        let expected = if compound {
            erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(7)])
        } else {
            erly_etf::Term::SmallInteger(7)
        };
        assert_eq!(dreamvm_etf::owned_to_etf(message).unwrap(), expected);
    }
}

#[cfg(feature = "beam")]
#[test]
fn taskless_signal_drain_builds_deferred_message_in_bounded_turns() {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let take_message = |kernel: &mut ProcessKernel| {
        // Detachment retains its exact candidate on the first turn. Drive
        // that same owner without advancing the deferred-message builder.
        for _ in 0..64 {
            match kernel.test_take_mailbox_message(&pid) {
                Ok(message) => return message,
                Err(SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) => {}
                Err(failure) => panic!("mailbox observation refused: {failure:?}"),
            }
        }
        panic!("the retained mailbox observation did not finish in 64 turns")
    };
    let publish_scalar = |kernel: &mut ProcessKernel, value| {
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.small(value)?;
            builder.select_result(value)
        })
        .unwrap();
        assert!(
            kernel
                .publish_selected_message_build_plan(&pid, plan, false)
                .expect("ordinary delivery installs")
                .is_some()
        );
    };
    publish_scalar(&mut kernel, 1);
    let drops = Arc::new(AtomicUsize::new(0));
    assert!(matches!(
        kernel.install_selected_http_delivery(
            &pid,
            dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
            ResourceRef::from_erased(
                Arc::new(EffectDropProbe(Arc::clone(&drops))),
                "http_fifo_probe"
            )
            .into(),
            dreamvm_resources::socket_delivery::SocketKind::Tcp,
            true,
        ),
        SelectedSocketDataAdmission::Installed
    ));
    publish_scalar(&mut kernel, 2);
    assert!(matches!(
        kernel.drive_selected_deferred_message(&pid),
        DeferredMessageSliceOutcome::Yielded {
            retirement_incident: false
        }
    ));
    kernel
        .with_resident(&pid, |process| {
            assert!(process.has_deferred_message_builders());
            assert_eq!(process.reductions, 256);
        })
        .expect("live process");
    assert_eq!(
        take_message(&mut kernel).unwrap().as_portable_small(),
        Some(1)
    );
    assert!(
        take_message(&mut kernel).is_none(),
        "later traffic cannot overtake the unfinished placeholder"
    );
    assert!(matches!(
        kernel.drive_selected_deferred_message(&pid),
        DeferredMessageSliceOutcome::Installed {
            retirement_incident: false,
            ..
        }
    ));
    kernel
        .with_resident(&pid, |process| {
            assert!(!process.has_deferred_message_builders());
            assert_eq!(process.reductions, 300);
        })
        .expect("live process");
    for expected in ["http", "tcp_passive"] {
        let message = take_message(&mut kernel).unwrap();
        let path = dreamvm_term::OwnedTermRolePath::root()
            .tuple_field(0)
            .unwrap();
        let mut roles = message
            .select_same_backing_roles(vec![path].into_boxed_slice())
            .expect("the delivered message retains its tuple tag")
            .into_roles();
        assert_eq!(
            roles
                .pop()
                .unwrap()
                .as_portable_atom()
                .map(|atom| atom.as_str()),
            Some(expected)
        );
    }
    assert_eq!(
        take_message(&mut kernel).unwrap().as_portable_small(),
        Some(2)
    );
    assert!(take_message(&mut kernel).is_none());
    kernel
        .with_resident(&pid, |process| {
            assert!(!process.has_deferred_message_builders());
            assert_eq!(process.inbox.message_len(), 0);
        })
        .expect("the drained resident remains installed");
    // Mailbox removal leaves resident resource descriptors in the selected
    // heap until collection or physical close retires that heap owner.
    kernel.terminate_process(&pid, ExitReason::Kill);
    for _ in 0..4 {
        if kernel.resident_pid(&pid).is_none() {
            break;
        }
        let due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("the retained resident has an exact pending close");
        match kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
            | Some(PendingSelectedOwnerExitDrive::Contained(prepared)) => {
                kernel.finish_prepared_selected_resident_terminal(prepared);
            }
            Some(PendingSelectedOwnerExitDrive::Reparked) => {
                let _ = kernel.drive_hosts();
            }
            Some(PendingSelectedOwnerExitDrive::Deferred) => {}
            None => panic!("the due close retains its canonical owner-exit claim"),
        }
    }
    assert!(kernel.resident_pid(&pid).is_none());
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "physical close retires the final socket resource owner"
    );
    kernel.terminate_process(&pid, ExitReason::Kill);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "an already closed resident cannot retire the resource twice"
    );
}

#[cfg(feature = "beam")]
#[test]
fn taskless_http_delivery_roots_partial_charlist_in_both_queue_modes() {
    for off_heap in [false, true] {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts {
            message_queue_data_off_heap: Some(off_heap),
            ..SpawnOpts::default()
        });
        let drops = Arc::new(AtomicUsize::new(0));
        let socket = ResourceRef::from_erased(
            Arc::new(EffectDropProbe(Arc::clone(&drops))),
            "http_socket_probe",
        );
        assert!(matches!(
            kernel.install_selected_http_delivery(
                &pid,
                dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                socket.into(),
                dreamvm_resources::socket_delivery::SocketKind::Tcp,
                true,
            ),
            SelectedSocketDataAdmission::Installed
        ));
        assert!(matches!(
            kernel.drive_selected_deferred_message(&pid),
            DeferredMessageSliceOutcome::Yielded {
                retirement_incident: false
            }
        ));
        kernel
            .with_resident(&pid, |process| {
                assert!(process.has_deferred_message_builders());
                assert_eq!(deferred_builder_root_count(process), 1);
                assert_eq!(process.reductions, 256);
                assert_eq!(process.inbox.message_len(), 0);
            })
            .expect("partial HTTP source retains its receiver");
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert!(matches!(
            kernel.drive_selected_deferred_message(&pid),
            DeferredMessageSliceOutcome::Installed {
                retirement_incident: false,
                ..
            }
        ));
        kernel
            .with_resident(&pid, |process| {
                assert!(!process.has_deferred_message_builders());
                assert_eq!(process.reductions, 300);
                assert_eq!(process.inbox.message_len(), 2);
            })
            .expect("HTTP and PASSIVE publish together");
        assert!(matches!(
            kernel.drive_selected_deferred_message(&pid),
            DeferredMessageSliceOutcome::Absent
        ));
        kernel
            .shutdown_residents_contained()
            .expect("retire delivered HTTP owners");
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[cfg(feature = "beam")]
#[test]
fn taskless_http_partial_delivery_shutdown_retires_socket_once() {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let drops = Arc::new(AtomicUsize::new(0));
    assert!(matches!(
        kernel.install_selected_http_delivery(
            &pid,
            dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
            ResourceRef::from_erased(
                Arc::new(EffectDropProbe(Arc::clone(&drops))),
                "http_cancel_socket_probe",
            )
            .into(),
            dreamvm_resources::socket_delivery::SocketKind::Tcp,
            true,
        ),
        SelectedSocketDataAdmission::Installed
    ));
    assert!(matches!(
        kernel.drive_selected_deferred_message(&pid),
        DeferredMessageSliceOutcome::Yielded {
            retirement_incident: false
        }
    ));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    kernel
        .shutdown_residents_contained()
        .expect("cancel the retained HTTP source");
    assert!(!kernel.contains_resident(&pid));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_fiber_multi_call_reports_remote_pid_as_unroutable() {
    let mut kernel = claimed_kernel();
    let remote = DreamPid::external(ErlPid::new(erly_symbols::Atom::known("peer@host"), 1, 0, 1));
    let expected = remote.clone();
    let completed = Arc::new(AtomicBool::new(false));
    let completed_in_body = Arc::clone(&completed);
    let future = FiberFuture::from_body(
        FiberBuild {
            label: "native-multi-remote".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            let outcomes = fiber.multi_call(
                std::slice::from_ref(&expected),
                MultiPing(7),
                Timeout::infinity(),
            );
            let (server, result) = outcomes
                .into_iter()
                .next()
                .expect("remote input slot")
                .into_parts();
            assert_eq!(server, expected);
            assert!(matches!(result, Err(CallError::Unroutable(_))));
            completed_in_body.store(true, Ordering::SeqCst);
            test_fiber_normal_completion!()
        },
    )
    .expect("fiber stack allocation");
    let pid = kernel.spawn_fiber(future, SpawnOpts::default());

    for _ in 0..100 {
        let _ = kernel.run_one();
        if !kernel.resident_is_alive(&pid) {
            assert!(
                completed.load(Ordering::SeqCst),
                "the fiber exited before its outcome assertions completed"
            );
            return;
        }
    }
    panic!("native multi-call fiber did not complete");
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_child_startup_wait_releases_once_for_the_exact_generation() {
    let mut kernel = claimed_kernel();
    let completed = Arc::new(AtomicBool::new(false));
    let completed_in_body = Arc::clone(&completed);
    let future = FiberFuture::from_body(
        FiberBuild {
            label: "native-child-startup-wait".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            assert!(fiber.park_startup_terminal());
            completed_in_body.store(true, Ordering::SeqCst);
            test_fiber_normal_completion!()
        },
    )
    .expect("fiber stack allocation");
    let pid = kernel.spawn_fiber(future, SpawnOpts::default());
    let generation = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&pid)
        .expect("the native fiber has one directory generation");
    let other = kernel.spawn_resident(SpawnOpts::default());
    let stale_generation = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&other)
        .expect("the sibling has another generation");

    assert!(matches!(kernel.run_one(), RunResult::Progress));
    assert!(matches!(
        kernel.fibers.get_mut(&pid).map(|fiber| &fiber.park),
        Some(NativeFiberPark::StartupWaiting)
    ));
    assert!(!kernel.release_child_startup_wait(&pid, stale_generation));
    assert!(matches!(
        kernel.fibers.get_mut(&pid).map(|fiber| &fiber.park),
        Some(NativeFiberPark::StartupWaiting)
    ));
    assert!(kernel.release_child_startup_wait(&pid, generation));
    assert!(!kernel.release_child_startup_wait(&pid, generation));
    assert!(matches!(kernel.run_one(), RunResult::Progress));
    assert!(completed.load(Ordering::SeqCst));
    assert!(!kernel.resident_is_alive(&pid));
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_fiber_reports_signal_delivery_as_unavailable() {
    let mut kernel = claimed_kernel();
    let completed = Arc::new(AtomicBool::new(false));
    let completed_in_body = Arc::clone(&completed);
    let future = FiberFuture::from_body(
        FiberBuild {
            label: "native-signal".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            assert_eq!(
                fiber.trap_signal(Sig::Winch),
                Err(ProcessEffectError::SignalUnsupported)
            );
            completed_in_body.store(true, Ordering::SeqCst);
            test_fiber_normal_completion!()
        },
    )
    .expect("fiber stack allocation");
    let pid = kernel.spawn_fiber(future, SpawnOpts::default());

    for _ in 0..100 {
        let _ = kernel.run_one();
        if !kernel.resident_is_alive(&pid) {
            assert!(completed.load(Ordering::SeqCst));
            return;
        }
    }
    panic!("native signal fiber did not complete");
}

#[test]
fn ownership_graph_survives_exclusive_thread_move() {
    let mut kernel = ProcessKernel::new();
    let pid = kernel.spawn_resident(SpawnOpts::default());

    let (kernel, pid) = std::thread::spawn(move || {
        let mut kernel = kernel;
        kernel
            .claim_resident_home()
            .expect("the destination thread claims the unclaimed graph once");
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let tag = builder.atom(erly_symbols::Atom::known("message"))?;
            let value = builder.small(42)?;
            let tuple = builder.tuple(&[tag, value])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let (message, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            kernel.state().term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        let route = kernel
            .state()
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap();
        let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message)
            .into_local_message(
                false,
                dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
            );
        let delivery = route
            .prepare_user_message_recover(message)
            .unwrap_or_else(|_| panic!("the moved owner admits its complete tuple"));
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        #[cfg(feature = "beam")]
        assert!(matches!(
            kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        #[cfg(not(feature = "beam"))]
        assert!(matches!(
            kernel.drain_native_selected_resident_staging(&pid, ResidentStagedDrainIntent::Service),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert_eq!(
            kernel
                .with_resident(&pid, |process| process.inbox.message_len())
                .expect("process moves with the kernel"),
            1,
        );
        kernel
            .shutdown_residents_contained()
            .expect("the claimed owner drains the graph before move-back");
        (kernel, pid)
    })
    .join()
    .expect("kernel thread must not panic");

    assert!(!kernel.contains_resident(&pid));
}

#[test]
fn demonitor_discards_a_down_signal_already_waiting_to_be_folded() {
    let mut kernel = claimed_kernel();
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    let monitor_ref = kernel
        .state()
        .identity_domain()
        .mint_ref([1, 0, 0])
        .expect("valid local monitor reference");
    let monitor = kernel
        .with_resident_ops(|residents| residents.monitor(&observer, &target, monitor_ref.clone()))
        .expect("both processes are alive");
    let target_pid = kernel
        .resident_pid(&target)
        .expect("target remains resident");

    assert!(kernel.with_resident_owner(|owner| {
        ResidentCallbackContext::commit_selected_process_demonitor(
            owner,
            &observer,
            Some(&target),
            &monitor.0,
        )
    }));
    let recipe = dreamvm_process::ResidentSignalPublicationRecipe::down(
        monitor_ref,
        MonitorObject::Pid(target_pid),
        dreamvm_term::OwnedTermCohort::new(vec![OwnedTerm::portable_atom(
            erly_symbols::Atom::known("normal"),
        )])
        .unwrap(),
    )
    .unwrap();
    let route = kernel
        .state()
        .prepare_resident_delivery_route(&observer)
        .unwrap()
        .unwrap();
    let delivery = route
        .prepare_signal_recipe(recipe)
        .unwrap_or_else(|_| panic!("the late DOWN retains its exact observer route"));
    assert!(
        kernel
            .with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            })
            .unwrap()
    );
    #[cfg(feature = "beam")]
    assert!(matches!(
        kernel.drain_selected_resident_staging(&observer, None),
        ResidentStagedDrainOutcome::SignalBoundary {
            retirement_incident: false
        }
    ));
    #[cfg(not(feature = "beam"))]
    assert!(matches!(
        kernel
            .drain_native_selected_resident_staging(&observer, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained { .. }
    ));

    assert!(kernel.drain_native_process_signals(&observer));
    #[cfg(feature = "beam")]
    assert!(matches!(
        kernel.drain_selected_resident_staging(&observer, None),
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false,
        }
    ));
    assert!(!kernel.resident_has_staged_ingress(&observer));
    assert_eq!(
        kernel
            .with_resident(&observer, |observer| observer.inbox.message_len())
            .expect("observer remains alive"),
        0,
        "a cancelled monitor must not deliver a stale DOWN"
    );
    #[cfg(feature = "beam")]
    {
        // A Port DOWN already built into this same inbox must retain the
        // private reference identity used by the real demonitor flush.
        let reference = kernel.services.mint_ref();
        let wrong_reference = kernel.services.mint_ref();
        let port = kernel.state.identity_domain().mint_port(77).unwrap();
        let down = dreamvm_port::PortMonitorDown {
            owner_exit_receipt: None,
            observer: observer.clone(),
            mref: reference.clone(),
            object: dreamvm_port::PortDownObject::Handle(port),
            reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
        };
        let (plan, owned) = dreamvm_port::prepare_selected_port_monitor_down_plan(
            &down,
            &kernel.state.local_node(),
        )
        .unwrap();
        kernel
            .publish_selected_port_monitor_down_plan(&observer, reference.clone(), plan, owned)
            .unwrap()
            .expect("the original Port DOWN publishes once");
        let key = LocalPidKey::validated(kernel.state.identity_domain(), &observer).unwrap();
        let state = &mut kernel.state;
        let mut lease = kernel.residents.lease_pid(&observer).unwrap().unwrap();
        lease.with_exact_resident(|resident, _heap| {
            let (process, metadata) = resident.split();
            let lender = CurrentResident::new(&observer, &key, state.identity_domain(), process);
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::CurrentMetadata { metadata },
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            ResidentOps::with_callbacks(
                &mut context,
                &ResidentCallbackContext::CALLBACKS,
                Some(lender),
                |ops| {
                    assert!(ops.has_exact_current_delivered_monitor_down(&reference));
                    assert!(!ops.remove_exact_current_delivered_monitor_down(&wrong_reference));
                    assert!(ops.remove_exact_current_delivered_monitor_down(&reference));
                    assert!(!ops.remove_exact_current_delivered_monitor_down(&reference));
                },
            );
        });
        lease.finish_parked();
        assert_eq!(
            kernel.with_resident(&observer, |process| process.inbox.message_len()),
            Some(0)
        );
    }
}

#[cfg(not(feature = "beam"))]
#[test]
fn host_name_monitor_demonitors_the_creation_time_target_after_reassignment() {
    let mut kernel = ProcessKernel::with_atom_table(AtomTable::new(0));
    kernel
        .claim_resident_home()
        .expect("the fixture starts on its final thread");
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let original = kernel.spawn_resident(SpawnOpts::default());
    let replacement = kernel.spawn_resident(SpawnOpts::default());
    let observer_pid = kernel.resident_pid(&observer).expect("live observer");
    let original_pid = kernel
        .resident_pid(&original)
        .expect("live original target");
    let replacement_pid = kernel
        .resident_pid(&replacement)
        .expect("live replacement target");
    let name_atom = erly_symbols::Atom::known("host_reassigned_monitor_target");
    let name = AtomIndex::pack(name_atom.clone(), 0, 0);
    let node = AtomIndex::pack(kernel.local_node(), 0, 0);
    let original_ref = kernel.state().mint_ref();
    let replacement_ref = kernel.state().mint_ref();
    kernel
        .with_resident_ops(|residents| residents.register_name(name.clone(), original_pid.clone()))
        .expect("register the original target");

    let (original_ack, original_rx) = ProcessEffectAck::channel();
    kernel.apply_host_op(HostOp::Monitor {
        from: observer_pid.clone(),
        target: HostMonitorTarget::Name(name_atom.clone()),
        ref_: original_ref.clone(),
        deferred: false,
        ack: Some(original_ack),
    });
    assert!(matches!(
        original_rx
            .blocking_recv()
            .expect("monitor acknowledgement"),
        Ok(ProcessEffectOutcome::Done)
    ));
    let original_target = dreamvm_process::OutgoingMonitorTarget::Name {
        name: name.clone(),
        node: node.clone(),
        resolved_local_pid: Some(original_pid.clone()),
    };
    kernel
        .with_resident(&observer, |process| {
            assert_eq!(
                process
                    .rare_opt()
                    .and_then(|rare| rare.monitors_out.get(&original_ref)),
                Some(&original_target)
            );
        })
        .expect("observer remains live");

    assert!(kernel.with_resident_ops(|residents| residents.unregister_name(&name)));
    kernel
        .with_resident_ops(|residents| {
            residents.register_name(name.clone(), replacement_pid.clone())
        })
        .expect("reassign the name");
    let (replacement_ack, replacement_rx) = ProcessEffectAck::channel();
    kernel.apply_host_op(HostOp::Monitor {
        from: observer_pid.clone(),
        target: HostMonitorTarget::Name(name_atom),
        ref_: replacement_ref.clone(),
        deferred: false,
        ack: Some(replacement_ack),
    });
    assert!(matches!(
        replacement_rx
            .blocking_recv()
            .expect("replacement monitor acknowledgement"),
        Ok(ProcessEffectOutcome::Done)
    ));
    let replacement_target = dreamvm_process::OutgoingMonitorTarget::Name {
        name,
        node,
        resolved_local_pid: Some(replacement_pid),
    };

    let (demonitor_ack, demonitor_rx) = ProcessEffectAck::channel();
    kernel.apply_host_op(HostOp::Demonitor {
        from: observer_pid,
        ref_: original_ref.clone(),
        ack: Some(demonitor_ack),
    });
    assert!(matches!(
        demonitor_rx
            .blocking_recv()
            .expect("demonitor acknowledgement"),
        Ok(ProcessEffectOutcome::Demonitored(true))
    ));
    kernel
        .with_resident(&observer, |process| {
            let rare = process
                .rare_opt()
                .expect("the observer retains its replacement monitor");
            assert!(!rare.monitors_out.contains_key(&original_ref));
            assert_eq!(
                rare.monitors_out.get(&replacement_ref),
                Some(&replacement_target),
                "HostOp demonitor follows the original ref, not the live name"
            );
        })
        .expect("observer remains live");
    assert!(
        kernel
            .with_resident(&original, |process| process
                .rare_opt()
                .is_some_and(|rare| !rare.monitors_in.contains_key(&original_ref)))
            .expect("original target remains live")
    );
    assert!(
        kernel.state().atom_table().is_empty(),
        "HostOp name monitoring cannot admit VM-owned node identity"
    );
}

#[cfg(not(feature = "beam"))]
#[test]
fn deferred_dead_monitor_has_no_down_until_commit() {
    let mut kernel = claimed_kernel();
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let observer_pid = kernel.resident_pid(&observer).expect("live observer");
    let dead_target = kernel
        .state()
        .identity_domain()
        .mint_pid(99, 0)
        .expect("valid absent local pid");
    let monitor_ref = kernel
        .state()
        .identity_domain()
        .mint_ref([3, 0, 0])
        .expect("valid local monitor reference");
    let (ack, ack_rx) = ProcessEffectAck::channel();

    kernel.apply_host_op(HostOp::Monitor {
        from: observer_pid.clone(),
        target: HostMonitorTarget::Pid(dead_target.clone()),
        ref_: monitor_ref.clone(),
        deferred: true,
        ack: Some(ack),
    });
    assert!(matches!(
        ack_rx.blocking_recv().expect("monitor prepare ack"),
        Ok(ProcessEffectOutcome::Done)
    ));
    kernel
        .with_resident(&observer, |observer_process| {
            assert!(observer_process.inbox.message_is_empty());
            assert!(
                observer_process
                    .rare_opt()
                    .is_none_or(|rare| !rare.monitors_out.contains_key(&monitor_ref)),
                "preparation does not publish an unreachable monitor"
            );
        })
        .expect("observer remains alive");

    kernel.apply_host_op(HostOp::CommitMonitor {
        from: observer_pid,
        target: HostMonitorTarget::Pid(dead_target),
        ref_: monitor_ref,
    });
    assert_eq!(
        kernel
            .with_resident(&observer, |observer| observer.inbox.message_len())
            .expect("observer remains alive"),
        1,
        "native HostOp acknowledgement follows immediate noproc DOWN publication"
    );
}

#[cfg(any(not(feature = "beam"), feature = "test-observability"))]
fn take_native_fixture_message(kernel: &mut ProcessKernel, pid: &DreamPid) -> Option<OwnedTerm> {
    let key = LocalPidKey::validated(kernel.state.identity_domain(), pid).unwrap();
    let mut work_performed = 0;
    for attempt in 0..64 {
        let state = &mut kernel.state;
        let mut lease = kernel.residents.lease_pid(pid).unwrap().unwrap();
        let mut detach_retirement = None;
        let taken = lease.with_exact_resident(|resident, mut heap_scope| {
            let (process, metadata) = resident.split();
            let lender = CurrentResident::new(pid, &key, state.identity_domain(), process);
            let terms = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::CurrentMetadata { metadata },
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            ResidentOps::with_callbacks_with_current_heap_and_native_mailbox_detach_retirement(
                &mut context,
                &ResidentCallbackContext::CALLBACKS,
                lender,
                &terms,
                &mut detach_retirement,
                |ops| ops.take_native_mailbox_message_owned(pid),
            )
        });
        lease.finish_parked();
        if let Some(retirement) = detach_retirement {
            retirement.retire().unwrap();
        }
        work_performed += taken.work_performed;
        match taken.result {
            Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending) if attempt < 63 => {}
            result => {
                let message = result.unwrap().map(|(message, token)| {
                    drop(token);
                    message
                });
                if message.is_some() {
                    assert!(work_performed > 0, "native detach work reaches its caller");
                }
                return message;
            }
        }
    }
    unreachable!("the final bounded native take returns its original outcome")
}

#[cfg(not(feature = "beam"))]
fn assert_native_pending_link_noproc(
    kernel: &mut ProcessKernel,
    source: &DreamPid,
    target: &DreamPid,
) {
    let mut lease = kernel.residents.lease_pid(source).unwrap().unwrap();
    lease.with_exact_resident(|mut resident, mut heap| {
        assert!(matches!(resident.process().inbox.signal_iter().next(),
            Some(Signal::Exit { from, link_exit: true, .. }) if from == target));
        let mut reasons = 0;
        resident
            .process_mut()
            .visit_execution_roots_mut(|kind, word| {
                if kind == dreamvm_process::ProcessExecutionRootKind::InboxSignalExitReason {
                    assert!(
                        heap.with_term_ref(*word, |term| term
                            .as_atom()
                            .unwrap()
                            .is_some_and(|atom| atom.as_str() == "noproc"))
                            .unwrap()
                    );
                    reasons += 1;
                }
            });
        assert_eq!(reasons, 1);
    });
    lease.finish_parked();
}

#[cfg(not(feature = "beam"))]
#[test]
fn stale_resident_effects_are_inert_and_complete_owned_terminals() {
    let mut kernel = claimed_kernel();
    let retired = kernel.spawn_resident(SpawnOpts::default());
    let retired_generation = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&retired)
        .expect("the retired process has one directory generation");
    kernel.terminate_process(&retired, ExitReason::Kill);

    let replacement = kernel.spawn_resident(SpawnOpts::default());
    let replacement_generation = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&replacement)
        .expect("the replacement has one directory generation");
    assert_ne!(retired_generation, replacement_generation);
    let peer = kernel.spawn_resident(SpawnOpts::default());
    let monitor_ref = kernel
        .state()
        .identity_domain()
        .mint_ref([91, 0, 0])
        .expect("valid local monitor reference");
    let (link_ack, link_result) = ProcessEffectAck::channel();
    let (monitor_ack, monitor_result) = ProcessEffectAck::channel();
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = ResourceRef::from_erased(
        Arc::new(EffectDropProbe(Arc::clone(&drops))),
        "stale_resident_effect",
    );
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let value = builder.resource(resource)?;
        builder.select_result(value)
    })
    .unwrap();
    let (payload, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        kernel.state.term_domain_lease(),
        plan,
        |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    let sender = kernel.host_op_sender();

    for op in [
        ResidentHostOp::BeginHostedExitSource {
            source: dreamvm_node_substrate::SelectedHostedExitSource::from_owned(
                OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
            ),
            ack: None,
        },
        ResidentHostOp::SupervisedHostTaskStopped {
            role: SupervisedHostTaskRole::TerminalProducer,
            outcome: SupervisedHostTaskOutcome::Cancelled,
        },
        ResidentHostOp::Link {
            to: peer.clone(),
            deferred: false,
            ack: Some(link_ack),
        },
        ResidentHostOp::Monitor {
            target: HostMonitorTarget::Pid(peer.clone()),
            ref_: monitor_ref.clone(),
            deferred: false,
            ack: Some(monitor_ack),
        },
        ResidentHostOp::SendSource {
            dest: SendDest::LocalPid(peer.clone()),
            source: SelectedHostSendSource::from_typed(payload),
        },
    ] {
        sender
            .send(HostOp::Resident {
                subject: replacement.clone(),
                generation: retired_generation,
                op: Box::new(op),
            })
            .expect("the stale envelope reaches owner validation");
    }

    assert!(kernel.drain_host_ops());
    assert!(matches!(
        link_result
            .blocking_recv()
            .expect("link rejection completes"),
        Err(ProcessEffectError::ProcessGone)
    ));
    assert!(matches!(
        monitor_result
            .blocking_recv()
            .expect("monitor rejection completes"),
        Err(ProcessEffectError::ProcessGone)
    ));
    assert!(
        kernel.resident_is_alive(&replacement),
        "a stale lifecycle effect cannot terminate the current resident"
    );
    kernel
        .with_resident(&replacement, |replacement_process| {
            assert!(replacement_process.rare_opt().is_none_or(|rare| {
                !rare.links.contains(&peer) && !rare.monitors_out.contains_key(&monitor_ref)
            }));
        })
        .expect("the replacement remains resident");
    kernel
        .with_resident(&peer, |peer_process| {
            assert!(
                peer_process
                    .rare_opt()
                    .is_none_or(|rare| !rare.links.contains(&replacement))
            );
            assert!(peer_process.inbox.message_is_empty());
        })
        .expect("the peer remains live");
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "rejection drops the queued payload exactly once"
    );
}

#[cfg(not(feature = "beam"))]
#[test]
fn deferred_link_validates_without_publishing_and_commits_target_loss_as_noproc() {
    let mut kernel = claimed_kernel();
    let source = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    let source_pid = kernel.resident_pid(&source).expect("live source");
    let target_pid = kernel.resident_pid(&target).expect("live target");
    let (ack, rx) = ProcessEffectAck::channel();

    kernel.apply_host_op(HostOp::Link {
        from: source_pid.clone(),
        to: target_pid.clone(),
        deferred: true,
        ack: Some(ack),
    });
    assert!(matches!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Ok(ProcessEffectOutcome::LinkPrepared { commit: true })
    ));
    assert!(
        kernel
            .with_resident(&source, |process| {
                process
                    .rare_opt()
                    .is_none_or(|rare| !rare.links.contains(&target))
            })
            .unwrap_or(true),
        "prepare must not publish the source half"
    );

    kernel.exit_process_owned(
        &target,
        Some(OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"))),
    );
    kernel.apply_host_op(HostOp::CommitLink {
        from: source_pid,
        to: target_pid,
    });
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&source, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained { .. }
    ));

    kernel
        .with_resident(&source, |source_process| {
            assert!(
                source_process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&target))
            );
        })
        .expect("source remains alive");
    assert_native_pending_link_noproc(&mut kernel, &source, &target);
}

#[cfg(not(feature = "beam"))]
#[test]
fn deferred_link_commit_does_not_overtake_an_older_fatal_exit() {
    let mut kernel = claimed_kernel();
    let source = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    let source_pid = kernel.resident_pid(&source).expect("live source");
    let target_pid = kernel.resident_pid(&target).expect("live target");
    let (ack, rx) = ProcessEffectAck::channel();

    kernel.apply_host_op(HostOp::Link {
        from: source_pid.clone(),
        to: target_pid.clone(),
        deferred: true,
        ack: Some(ack),
    });
    assert!(matches!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Ok(ProcessEffectOutcome::LinkPrepared { commit: true })
    ));
    kernel.apply_host_op(HostOp::Resident {
        subject: source_pid.clone(),
        generation: kernel
            .state
            .pid_directory_handle()
            .directory_generation(&source_pid)
            .unwrap(),
        op: Box::new(ResidentHostOp::ExitSource {
            to: target_pid.clone(),
            source: SelectedHostSendSource::from_typed(erly_symbols::Atom::known("boom")),
            ack: None,
        }),
    });
    assert!(kernel.drain_host_ops());
    for _ in 0..4 {
        if kernel.pending_selected_off_vm_send.is_none() {
            break;
        }
        assert!(kernel.drive_selected_off_vm_send());
    }
    assert!(kernel.pending_selected_off_vm_send.is_none());
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&target, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    assert!(
        kernel.contains_resident(&target),
        "target record is still resident"
    );
    assert!(!kernel.resident_is_alive_observed(&target));

    kernel.apply_host_op(HostOp::CommitLink {
        from: source_pid,
        to: target_pid,
    });

    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&source, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    assert_native_pending_link_noproc(&mut kernel, &source, &target);
    assert!(
        kernel
            .with_resident(&target, |process| {
                process
                    .rare_opt()
                    .is_none_or(|rare| !rare.links.contains(&source))
            })
            .unwrap_or(true),
        "commit must not install a target half behind the fatal exit"
    );
}

#[cfg(not(feature = "beam"))]
#[test]
fn deferred_link_rejects_a_target_dead_at_prepare() {
    let mut kernel = claimed_kernel();
    let source = kernel.spawn_resident(SpawnOpts::default());
    let source_pid = kernel.resident_pid(&source).expect("live source");
    let target = kernel
        .state()
        .identity_domain()
        .mint_pid(99, 0)
        .expect("valid absent local pid");
    let (ack, rx) = ProcessEffectAck::channel();

    kernel.apply_host_op(HostOp::Link {
        from: source_pid,
        to: target,
        deferred: true,
        ack: Some(ack),
    });
    assert!(matches!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Err(ProcessEffectError::NoProcess)
    ));
}

#[cfg(not(feature = "beam"))]
#[test]
fn deferred_link_rejects_a_pending_fatal_exit_at_prepare() {
    let mut kernel = claimed_kernel();
    let source = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    let source_pid = kernel.resident_pid(&source).expect("live source");
    let target_pid = kernel.resident_pid(&target).expect("live target");

    kernel.apply_host_op(HostOp::Resident {
        subject: source_pid.clone(),
        generation: kernel
            .state
            .pid_directory_handle()
            .directory_generation(&source_pid)
            .unwrap(),
        op: Box::new(ResidentHostOp::ExitSource {
            to: target_pid.clone(),
            source: SelectedHostSendSource::from_typed(erly_symbols::Atom::known("boom")),
            ack: None,
        }),
    });
    assert!(kernel.drain_host_ops());
    for _ in 0..4 {
        if kernel.pending_selected_off_vm_send.is_none() {
            break;
        }
        assert!(kernel.drive_selected_off_vm_send());
    }
    assert!(kernel.pending_selected_off_vm_send.is_none());
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&target, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    assert!(
        kernel.contains_resident(&target),
        "target record is still resident"
    );
    assert!(!kernel.resident_is_alive_observed(&target));

    let (ack, rx) = ProcessEffectAck::channel();
    kernel.apply_host_op(HostOp::Link {
        from: source_pid,
        to: target_pid,
        deferred: true,
        ack: Some(ack),
    });
    assert!(matches!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Err(ProcessEffectError::NoProcess)
    ));
}

#[cfg(not(feature = "beam"))]
#[test]
fn fire_and_forget_exit_remains_available_during_source_termination() {
    let mut kernel = claimed_kernel();
    let source = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    let source_pid = kernel.resident_pid(&source).expect("live source");
    let target_pid = kernel.resident_pid(&target).expect("live target");
    let generation = kernel
        .state
        .pid_directory_handle()
        .directory_generation(&source)
        .unwrap();
    let (host, probe) = composite_host(
        source.clone(),
        dreamvm_rust_process::ExitDisposition::Deferred,
        None,
        None,
        None,
    );
    let prepared = kernel
        .host_attachments
        .prepare_active(host, generation)
        .unwrap();
    let key = kernel.host_attachments.install_prepared_active(prepared);
    let mut lease = kernel.residents.lease_pid(&source).unwrap().unwrap();
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();
    kernel.exit_process_owned(
        &source,
        Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(
            "shutdown",
        ))),
    );
    assert!(!kernel.resident_is_alive(&source));
    assert_eq!(
        kernel
            .state
            .pid_directory_handle()
            .directory_generation(&source),
        None
    );
    assert!(
        kernel.hosted_terminal_effect_matches(&source, generation, false),
        "the exact retained host close authorizes its callback effect"
    );
    assert_eq!(probe.exits.load(Ordering::SeqCst), 1);

    kernel.apply_host_op(HostOp::Resident {
        subject: source_pid,
        generation,
        op: Box::new(ResidentHostOp::ExitSource {
            to: target_pid,
            source: SelectedHostSendSource::from_typed(erly_symbols::Atom::known("cleanup")),
            ack: None,
        }),
    });
    assert!(kernel.drain_host_ops());
    for _ in 0..64 {
        if kernel.pending_selected_off_vm_send.is_none() {
            break;
        }
        assert!(
            kernel.drive_selected_off_vm_send(),
            "the retained callback exit advances its publication purpose"
        );
    }
    assert!(
        kernel.pending_selected_off_vm_send.is_none(),
        "the bounded scalar callback exit publishes exactly once"
    );
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&target, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    assert!(kernel.drain_native_process_signals(&target));

    assert!(
        !kernel.resident_is_alive_observed(&target),
        "terminate callbacks retain their existing fire-and-forget exit capability"
    );
    let completed = kernel
        .select_hosted_exit_owned_completion(&source)
        .expect("the same retained close authorizes completion");
    let ResidentTerminalStart::Prepared(completed) = completed else {
        panic!("the retained source close prepares its completion");
    };
    kernel.finish_prepared_selected_resident_terminal(completed);
    assert!(
        !kernel.hosted_terminal_effect_matches(&source, generation, true),
        "physical retirement removes the callback authority"
    );
    let (ack, reply) = ProcessEffectAck::channel();
    kernel.accept_selected_host_exit_source(
        source.clone(),
        generation,
        target.clone(),
        SelectedHostSendSource::from_typed(erly_symbols::Atom::known("late_cleanup")),
        Some(ack),
    );
    assert!(matches!(
        reply.blocking_recv().expect("retired source rejection"),
        Err(ProcessEffectError::ProcessGone)
    ));
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_signal_limit_uses_typed_overflow_reason() {
    let mut kernel = claimed_kernel();
    kernel.set_max_signal_queue_len(1).unwrap();
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    let queued_link_source = kernel.spawn_resident(SpawnOpts::default());
    let monitor_ref = kernel
        .state()
        .identity_domain()
        .mint_ref([2, 0, 0])
        .expect("valid local monitor reference");
    kernel
        .with_resident_ops(|residents| residents.monitor(&observer, &target, monitor_ref))
        .expect("both processes are alive");
    let queued_link_source_pid = kernel
        .resident_pid(&queued_link_source)
        .expect("queued link source remains resident");
    kernel
        .with_resident_mut(&target, |target| {
            target.push_signal(Signal::link(
                // Keep the backlog producer distinct from the monitor
                // observer. Exit cleanup resolves this not-yet-established
                // link with an earlier `noproc` signal to its source; the
                // observer should receive only the overflow `DOWN` this
                // test is asserting.
                queued_link_source_pid,
            ));
        })
        .expect("target remains alive");

    assert!(kernel.enforce_pending_limits());
    assert!(!kernel.resident_is_alive(&target));
    assert!(
        kernel.contains_resident(&target),
        "overflow selects logical exit before the native owner physically retires"
    );
    for _ in 0..64 {
        if !kernel.contains_resident(&target) {
            break;
        }
        let due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("the selected overflow exit retains its retry deadline");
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
            None => panic!("the advertised overflow exit remains driveable"),
        }
    }
    assert!(
        !kernel.contains_resident(&target),
        "driving the selected native owner exit physically retires the target"
    );
    assert!(matches!(
        kernel
            .drain_native_selected_resident_staging(&observer, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false,
        }
    ));
    assert!(kernel.drain_native_process_signals(&observer));
    assert!(!kernel.resident_has_staged_ingress(&observer));
    let message =
        take_native_fixture_message(&mut kernel, &observer).expect("monitor receives DOWN");
    let message = dreamvm_etf::owned_to_etf(message).unwrap();
    let erly_etf::Term::Tuple(fields) = &message else {
        panic!("monitor DOWN is a tuple");
    };
    assert_eq!(fields.len(), 5);
    assert_eq!(
        fields[0],
        erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN"))
    );
    assert_eq!(
        fields[4],
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("signal_queue_overflow")),
            erly_etf::Term::SmallInteger(1),
        ])
    );
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_pending_scan_observes_live_default_changes() {
    let mut kernel = claimed_kernel();
    let target = kernel.spawn_resident(SpawnOpts::default());
    let sender = kernel.spawn_resident(SpawnOpts::default());
    let sender = kernel
        .resident_pid(&sender)
        .expect("sender remains resident");
    kernel.set_max_signal_queue_len(2).unwrap();
    kernel
        .with_resident_mut(&target, |process| process.push_signal(Signal::link(sender)))
        .expect("target remains resident");
    assert!(!kernel.enforce_pending_limits());
    kernel.set_max_signal_queue_len(0).unwrap();
    assert!(!kernel.enforce_pending_limits());
    assert!(kernel.resident_is_alive(&target));
    kernel.set_max_signal_queue_len(1).unwrap();
    assert!(kernel.enforce_pending_limits());
    assert!(!kernel.resident_is_alive(&target));
}

#[cfg(not(feature = "beam"))]
#[test]
fn unbounded_queue_policy_keeps_native_scan_fast_path_disarmed() {
    let mut kernel = claimed_kernel();
    assert!(kernel.state().pending_work_defaults().get().is_empty());
    assert!(!kernel.has_pending_work_limited_residents());
    assert!(!kernel.enforce_pending_limits());
}

#[test]
fn invalid_legacy_queue_cap_is_typed_and_does_not_mutate_policy() {
    let kernel = claimed_kernel();
    let rejected = dreamvm_process::PendingWorkLimit::MAX + 1;
    let error = kernel.set_max_message_queue_len(rejected).unwrap_err();
    assert_eq!(error.value(), rejected);
    assert_eq!(kernel.max_message_queue_len(), 0);
    assert!(kernel.state().pending_work_defaults().get().is_empty());
}

#[cfg(not(feature = "beam"))]
#[test]
fn per_process_limit_is_enforced_under_unbounded_vm_default() {
    let mut kernel = claimed_kernel();
    for _ in 0..100 {
        kernel.spawn_resident(SpawnOpts::default());
    }
    let pid = kernel
        .try_spawn_resident(SpawnOpts {
            pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                .with_pending_messages(dreamvm_process::PendingWorkLimit::new(1).unwrap()),
            ..SpawnOpts::default()
        })
        .unwrap();
    assert_eq!(
        kernel.pending_work_limited_pids(),
        vec![pid.clone()],
        "unbounded VM defaults inspect only the explicitly limited process"
    );
    kernel.apply_host_op(HostOp::OffVmSendSource {
        from: pid.clone(),
        dest: SendDest::LocalPid(pid.clone()),
        source: SelectedHostSendSource::from_typed(1_i64),
    });
    assert!(kernel.drain_host_ops());
    for _ in 0..4 {
        if kernel.pending_selected_off_vm_send.is_none() {
            break;
        }
        assert!(kernel.drive_selected_off_vm_send());
    }
    assert!(kernel.pending_selected_off_vm_send.is_none());
    assert!(kernel.enforce_pending_limits());
    assert!(!kernel.resident_is_alive(&pid));
}

#[test]
fn native_signal_drain_completes_the_unlink_id_handshake() {
    let mut kernel = claimed_kernel();
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    assert!(kernel.with_resident_ops(|residents| residents.link(&observer, &target)));
    let unlink_id = kernel
        .with_resident(&observer, |observer| observer.next_unlink_id())
        .expect("observer is alive");
    kernel
        .with_resident_mut(&observer, |observer| {
            observer
                .rare_mut()
                .links_unlinking
                .insert(target.clone(), unlink_id);
        })
        .expect("observer is alive");
    let observer_pid = kernel
        .resident_pid(&observer)
        .expect("observer remains resident");
    kernel
        .with_resident_mut(&target, |target| {
            target.push_signal(Signal::Unlink {
                from: observer_pid,
                id: unlink_id,
            });
        })
        .expect("target is alive");

    assert!(kernel.drain_native_process_signals(&target));
    assert!(
        !kernel
            .with_resident(&target, |target| {
                target
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&observer))
            })
            .expect("target is alive"),
        "the target removes its link before acknowledging the unlink"
    );
    // The acknowledgement owns its accepted arrival until the ordinary
    // staging service installs it at the observer's inbox position.
    #[cfg(feature = "beam")]
    let drained = kernel.drain_selected_resident_staging(&observer, None);
    #[cfg(not(feature = "beam"))]
    let drained = kernel
        .drain_native_selected_resident_staging(&observer, ResidentStagedDrainIntent::Service);
    #[cfg(feature = "beam")]
    assert!(matches!(
        drained,
        ResidentStagedDrainOutcome::SignalBoundary {
            retirement_incident: false,
        }
    ));
    #[cfg(not(feature = "beam"))]
    assert!(matches!(
        drained,
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false,
        }
    ));
    assert!(kernel.drain_native_process_signals(&observer));
    #[cfg(feature = "beam")]
    assert!(matches!(
        kernel.drain_selected_resident_staging(&observer, None),
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false,
        }
    ));
    assert!(!kernel.resident_has_staged_ingress(&observer));
    kernel
        .with_resident(&observer, |observer| {
            assert!(
                !observer
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&target))
            );
            assert!(
                !observer
                    .rare_opt()
                    .is_some_and(|rare| rare.links_unlinking.contains_key(&target))
            );
        })
        .expect("observer is alive");

    // A linked kill queued after unlink began is no longer an active
    // linked exit. The real owner service discards it and cleans up both
    // relationship seats without killing the non-trapping receiver.
    let receiver = kernel.spawn_resident(SpawnOpts::default());
    let peer = kernel.spawn_resident(SpawnOpts::default());
    assert!(kernel.with_resident_ops(|residents| residents.link(&receiver, &peer)));
    kernel
        .with_resident_mut(&receiver, |process| {
            assert!(!process.flags.trap_exit);
            process.rare_mut().links_unlinking.insert(peer.clone(), 1);
            process.push_signal(Signal::Exit {
                from: peer.clone(),
                reason: dreamvm_process::ExitReason::Kill,
                origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                link_exit: true,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("the receiver is alive before owner service");
    assert!(kernel.drain_native_process_signals(&receiver));
    kernel
        .with_resident(&receiver, |process| {
            let rare = process
                .rare_opt()
                .expect("the link held relationship state");
            assert!(!rare.links.contains(&peer));
            assert!(!rare.links_unlinking.contains_key(&peer));
            assert_eq!(process.inbox.message_len(), 0);
        })
        .expect("a severed-link kill leaves the receiver alive");
}

#[test]
fn native_signal_drain_retains_and_removes_external_monitor_authority_in_order() {
    let mut kernel = claimed_kernel();
    let target = kernel.spawn_resident(SpawnOpts::default());
    let remote_node = erly_symbols::Atom::known("peer@host");
    let watcher = DreamPid::external(ErlPid::new(remote_node.clone(), 42, 0, 7));
    let monitor_ref = DreamRef::external(
        erly_symbols::Ref::new(remote_node, 7, &[91]).expect("valid remote monitor ref"),
    );
    assert!(
        watcher
            .local_parts(kernel.state().identity_domain())
            .is_none(),
        "the remote watcher must not acquire local VM authority"
    );
    assert!(
        monitor_ref
            .local_parts(kernel.state().identity_domain())
            .is_none(),
        "the remote monitor ref must not acquire local VM authority"
    );

    kernel
        .with_resident_mut(&target, |target| {
            target.push_signal(Signal::Monitor {
                ref_id: monitor_ref.clone(),
                by: watcher.clone(),
                registered_name: None,
            });
        })
        .expect("target is alive");
    assert!(kernel.drain_native_process_signals(&target));
    assert_eq!(
        kernel
            .with_resident(&target, |process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.monitors_in.get(&monitor_ref))
                    .cloned()
            })
            .flatten(),
        Some(watcher.clone()),
        "the hosted target retains the exact external watcher"
    );

    kernel
        .with_resident_mut(&target, |target| {
            target.push_signal(Signal::Demonitor {
                ref_id: monitor_ref.clone(),
            });
        })
        .expect("target remains alive");
    assert!(kernel.drain_native_process_signals(&target));
    assert!(
        !kernel
            .with_resident(&target, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_in.contains_key(&monitor_ref))
            })
            .unwrap_or(false),
        "the later exact demonitor removes the external relationship"
    );
}

#[test]
fn native_signal_drain_applies_external_link_unlink_and_ack_in_order() {
    let mut kernel = claimed_kernel();
    let target = kernel.spawn_resident(SpawnOpts::default());
    let remote = DreamPid::external(ErlPid::new(
        erly_symbols::Atom::known("peer@host"),
        43,
        0,
        8,
    ));
    assert!(
        remote
            .local_parts(kernel.state().identity_domain())
            .is_none(),
        "the remote linker must not acquire local VM authority"
    );

    kernel
        .with_resident_mut(&target, |target| {
            target.push_signal(Signal::link(remote.clone()));
        })
        .expect("target is alive");
    assert!(kernel.drain_native_process_signals(&target));
    assert!(
        kernel
            .with_resident(&target, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&remote))
            })
            .unwrap_or(false),
        "the hosted target retains the exact external linker"
    );

    kernel
        .with_resident_mut(&target, |target| {
            target.push_signal(Signal::Unlink {
                from: remote.clone(),
                id: 71,
            });
        })
        .expect("target remains alive");
    assert!(kernel.drain_native_process_signals(&target));
    assert!(
        !kernel
            .with_resident(&target, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&remote))
            })
            .unwrap_or(false),
        "the later external unlink removes the relationship"
    );

    kernel
        .with_resident_mut(&target, |process| {
            let rare = process.rare_mut();
            rare.links.insert(remote.clone());
            rare.links_unlinking.insert(remote.clone(), 72);
            process.push_signal(Signal::UnlinkAck {
                from: remote.clone(),
                id: 72,
            });
        })
        .expect("target remains alive");
    assert!(kernel.drain_native_process_signals(&target));
    kernel
        .with_resident(&target, |process| {
            let rare = process
                .rare_opt()
                .expect("relationship state remains materialized");
            assert!(!rare.links.contains(&remote));
            assert!(!rare.links_unlinking.contains_key(&remote));
        })
        .expect("target remains alive");
}

#[test]
#[cfg(not(feature = "beam"))]
fn local_name_on_node_call_resolves_in_the_native_process_kernel() {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let resident = kernel
        .with_resident(&pid, |worker| worker.pid.clone())
        .expect("spawned worker must remain resident");
    let name = erly_symbols::Atom::known("worker");
    kernel
        .with_resident_ops(|residents| {
            residents.register_name(AtomIndex::pack(name.clone(), 17, 0), resident.clone())
        })
        .expect("register worker");
    let caller = kernel.spawn_fiber(
        stub_native_fiber("local-name-call").future,
        SpawnOpts::default(),
    );
    let destination = dreamvm_messaging::Dest::NameOnNode(
        name,
        erly_symbols::NodeName::parse(kernel.local_node().as_str()).unwrap(),
    );
    let request = dreamvm_nif::EncodeRecipe::try_from_owned(1_i64)
        .unwrap_or_else(|_| panic!("the call request encodes its scalar"));
    kernel
        .start_fiber_requests(&caller, vec![destination], request, None, false)
        .unwrap();
    assert!(!matches!(
        kernel.drive_fiber_requests(&caller),
        FiberRequestDrive::Ready { .. }
    ));
    assert!(kernel.drain_host_ops());
    assert!(
        matches!(
            kernel.pending_selected_off_vm_send.as_ref().map(|pending| &pending.purpose),
            Some(PendingSelectedHostPublicationPurpose::NativeSend { dest: SendDest::LocalPid(target), .. }) if target == &resident
        ),
        "the admitted monitor freezes the actual local-name send target"
    );
    assert!(
        kernel
            .with_resident(&caller, |process| process.rare_opt().is_some_and(|rare| {
                rare.monitors_out
                    .values()
                    .any(|target| target.process_pid() == Some(&resident))
            }))
            .unwrap()
    );
}

#[test]
#[cfg(not(feature = "beam"))]
fn remote_name_on_node_is_unroutable_in_the_native_process_kernel() {
    let mut kernel = claimed_kernel();
    let caller = kernel.spawn_fiber(
        stub_native_fiber("remote-name-call").future,
        SpawnOpts::default(),
    );
    let destination = dreamvm_messaging::Dest::NameOnNode(
        erly_symbols::Atom::known("worker"),
        erly_symbols::NodeName::parse("peer@host").unwrap(),
    );
    let request = dreamvm_nif::EncodeRecipe::try_from_owned(1_i64)
        .unwrap_or_else(|_| panic!("the call request encodes its scalar"));
    kernel
        .start_fiber_requests(&caller, vec![destination], request, None, false)
        .unwrap();
    assert!(!matches!(
        kernel.drive_fiber_requests(&caller),
        FiberRequestDrive::Ready { .. }
    ));
    assert!(kernel.drain_host_ops());
    assert!(matches!(
        kernel.drive_fiber_requests(&caller),
        FiberRequestDrive::Ready {
            resume: Resume::ProcessRequest(
                Err(dreamvm_messaging::ProcessCallError::Unroutable(_),)
            ),
            ..
        }
    ));
    assert!(kernel.resident_is_alive(&caller));
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_process_kernel_rejects_remote_lifecycle_effects() {
    let mut kernel = claimed_kernel();
    let from = kernel.spawn_resident(SpawnOpts::default());
    let from_pid = kernel
        .with_resident(&from, |from| from.pid.clone())
        .expect("live source");
    let remote = DreamPid::external(ErlPid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));

    let (monitor_ack, monitor_rx) = ProcessEffectAck::channel();
    let monitor_ref = kernel
        .state()
        .identity_domain()
        .mint_ref([1, 0, 0])
        .expect("valid monitor ref");
    kernel.apply_host_op(HostOp::Monitor {
        from: from_pid.clone(),
        target: HostMonitorTarget::Pid(remote.clone()),
        ref_: monitor_ref,
        deferred: false,
        ack: Some(monitor_ack),
    });
    assert!(matches!(
        monitor_rx.blocking_recv().expect("monitor ack"),
        Err(ProcessEffectError::RemoteUnsupported)
    ));

    let (link_ack, link_rx) = ProcessEffectAck::channel();
    kernel.apply_host_op(HostOp::Link {
        from: from_pid,
        to: remote,
        deferred: false,
        ack: Some(link_ack),
    });
    assert!(matches!(
        link_rx.blocking_recv().expect("link ack"),
        Err(ProcessEffectError::RemoteUnsupported)
    ));
}

#[cfg(not(feature = "beam"))]
#[test]
fn ackless_remote_monitor_without_distribution_delivers_noconnection_down() {
    let mut kernel = claimed_kernel();
    let from = kernel.spawn_resident(SpawnOpts::default());
    let from_pid = kernel
        .with_resident(&from, |from| from.pid.clone())
        .expect("live source");
    let remote = DreamPid::external(ErlPid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let monitor_ref = kernel
        .state()
        .identity_domain()
        .mint_ref([2, 0, 0])
        .expect("valid monitor ref");

    kernel.apply_host_op(HostOp::Monitor {
        from: from_pid,
        target: HostMonitorTarget::Pid(remote.clone()),
        ref_: monitor_ref.clone(),
        deferred: false,
        ack: None,
    });

    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&from, ResidentStagedDrainIntent::Service),
        ResidentStagedDrainOutcome::Drained {
            retirement_incident: false,
        }
    ));
    kernel.drain_native_process_signals(&from);
    assert!(!kernel.resident_has_staged_ingress(&from));
    let messages: Vec<_> = std::iter::from_fn(|| take_native_fixture_message(&mut kernel, &from))
        .map(|message| dreamvm_etf::owned_to_etf(message).unwrap())
        .collect();
    assert_eq!(messages.len(), 1, "push-only monitor must resolve locally");
    let erly_etf::Term::Tuple(elements) = &messages[0] else {
        panic!("DOWN must be a tuple, got {:?}", messages[0]);
    };
    assert_eq!(elements.len(), 5);
    assert!(matches!(&elements[0], erly_etf::Term::Atom(atom) if atom.as_str() == "DOWN"));
    assert_eq!(
        elements[1],
        erly_etf::Term::Reference(monitor_ref.to_erly())
    );
    assert!(matches!(&elements[2], erly_etf::Term::Atom(atom) if atom.as_str() == "process"));
    assert_eq!(elements[3], erly_etf::Term::Pid(remote.to_erly()));
    assert!(matches!(&elements[4], erly_etf::Term::Atom(atom) if atom.as_str() == "noconnection"));
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_liveness_query_preserves_local_and_nonlocal_terminals() {
    let mut kernel = claimed_kernel();
    let live = kernel.spawn_resident(SpawnOpts::default());
    let stale = kernel
        .state()
        .identity_domain()
        .mint_pid(live.id(), live.serial().wrapping_add(1))
        .expect("a stale serial remains a valid local pid identity");
    let remote = DreamPid::external(ErlPid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let query_tx = kernel.substrate_query_sender();

    let (live_tx, live_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: live.clone(),
            reply: live_tx,
        })
        .expect("query lane remains open");
    let (stale_tx, stale_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: stale,
            reply: stale_tx,
        })
        .expect("query lane remains open");
    let (remote_tx, remote_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: remote,
            reply: remote_tx,
        })
        .expect("query lane remains open");
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    drop(dropped_rx);
    query_tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: live.clone(),
            reply: dropped_tx,
        })
        .expect("query lane remains open");

    assert!(kernel.drain_queries());
    assert!(live_rx.recv().expect("the live query replies"));
    assert!(!stale_rx.recv().expect("the stale query replies"));
    assert!(
        !remote_rx.recv().expect("the remote query replies"),
        "the native-only kernel cannot claim remote liveness"
    );

    kernel.exit_process(&live, ExitReason::Kill);
    let (dead_tx, dead_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: live,
            reply: dead_tx,
        })
        .expect("query lane remains open");
    assert!(kernel.drain_queries());
    assert!(!dead_rx.recv().expect("the dead query replies"));
}

#[cfg(not(feature = "beam"))]
#[test]
fn query_authority_rejects_foreign_domain_pid_with_matching_wire_fields() {
    let mut kernel = claimed_kernel();
    let local_key = kernel.spawn_resident(SpawnOpts::default());
    let local_pid = kernel
        .with_resident(&local_key, |process| process.pid.clone())
        .expect("spawned process remains resident");
    let foreign_domain = dreamvm_term::VmIdentityDomain::new();
    let foreign_pid = foreign_domain
        .mint_pid(local_pid.id(), local_pid.serial())
        .expect("matching visible pid fields remain valid in a foreign domain");
    assert!(
        foreign_pid
            .local_parts(kernel.state().identity_domain())
            .is_none(),
        "matching wire fields do not confer this kernel's authority"
    );

    let query_tx = kernel.substrate_query_sender();
    let (canonical_tx, canonical_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::CanonicalLocalPid {
            pid: foreign_pid.clone(),
            reply: canonical_tx,
        })
        .expect("query lane remains open");
    let (alive_tx, alive_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: foreign_pid.clone(),
            reply: alive_tx,
        })
        .expect("query lane remains open");
    let (kill_tx, kill_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::KillProcess {
            pid: foreign_pid,
            reply: kill_tx,
        })
        .expect("query lane remains open");

    assert!(kernel.drain_queries());
    assert_eq!(
        canonical_rx.recv().expect("canonical query replies"),
        None,
        "a foreign-domain wrapper cannot be canonicalized as local"
    );
    assert!(
        !alive_rx.recv().expect("liveness query replies"),
        "a foreign-domain wrapper cannot observe the matching local process"
    );
    assert!(
        !kill_rx.recv().expect("kill query replies"),
        "a foreign-domain wrapper cannot kill the matching local process"
    );
    assert!(
        kernel.resident_is_alive(&local_key),
        "the local process survives the rejected foreign-domain query"
    );
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_process_summary_query_preserves_owned_fields_and_terminal_none() {
    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let name = kernel.atom_table.intern("native_summary").unwrap();
    let module = kernel.atom_table.intern("summary_module").unwrap();
    let function = kernel.atom_table.intern("summary_function").unwrap();
    kernel
        .with_resident_ops(|residents| residents.register_name(name.clone(), pid.clone()))
        .expect("the summary fixture name is available");
    kernel
        .with_rescheduled_resident_mut(&pid, |process| {
            process.status = ProcessStatus::Waiting;
            process.reductions = 41;
            process.initial_call = Some((module.clone(), function.clone(), 2));
            process.flags.trap_exit = true;
        })
        .expect("live summary target");
    let heap_words = kernel
        .residents
        .process_heap_observation(&pid)
        .expect("the summary target belongs to this resident owner")
        .expect("the summary target remains parked")
        .live_words;
    let stale_pid = kernel
        .state()
        .identity_domain()
        .mint_pid(pid.id(), pid.serial().wrapping_add(1))
        .expect("a stale serial remains a valid local pid identity");

    let query_tx = kernel.substrate_query_sender();
    let (summary_tx, summary_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::ProcessSummary {
            pid: pid.clone(),
            reply: summary_tx.into(),
        })
        .expect("query lane remains open");
    let (stale_tx, stale_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::ProcessSummary {
            pid: stale_pid,
            reply: stale_tx.into(),
        })
        .expect("query lane remains open");
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    drop(dropped_rx);
    query_tx
        .send(SubstrateQuery::ProcessSummary {
            pid: pid.clone(),
            reply: dropped_tx.into(),
        })
        .expect("query lane remains open");

    assert!(kernel.drain_queries());
    let summary = summary_rx
        .recv()
        .expect("the live summary query replies")
        .expect("the exact resident remains live");
    assert_eq!(summary.pid, pid.to_erly());
    assert_eq!(summary.registered_name, Some(name.atom().clone()));
    assert_eq!(summary.status, "waiting");
    assert_eq!(summary.message_queue_len, 0);
    assert_eq!(summary.pending_message_count, 0);
    assert_eq!(summary.pending_signal_count, 0);
    assert_eq!(summary.pending_message_limit, None);
    assert_eq!(summary.pending_signal_limit, None);
    assert_eq!(summary.heap_words, heap_words);
    assert_eq!(summary.reductions, 41);
    assert_eq!(
        summary.initial_call,
        Some((module.atom().clone(), function.atom().clone(), 2))
    );
    assert!(summary.trap_exit);
    assert!(
        stale_rx
            .recv()
            .expect("the stale summary query replies")
            .is_none(),
        "a wire-shaped pid with the wrong serial cannot name the resident"
    );

    kernel.exit_process(&pid, ExitReason::Kill);
    let (absent_tx, absent_rx) = std::sync::mpsc::channel();
    query_tx
        .send(SubstrateQuery::ProcessSummary {
            pid,
            reply: absent_tx.into(),
        })
        .expect("query lane remains open");
    assert!(kernel.drain_queries());
    assert!(
        absent_rx
            .recv()
            .expect("the absent summary query replies")
            .is_none(),
        "a retired exact pid has no summary"
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_receive_timeout_compares_original_ref_and_settles_once() {
    let mut kernel = claimed_kernel();
    let owner = kernel.spawn_resident(SpawnOpts::default());
    kernel.arm_receive_timer(&owner, dreamvm_timer::now_ms() + 1000, 17);
    let timer_ref = kernel
        .with_resident(&owner, |process| process.receive_timer.clone())
        .flatten()
        .unwrap();
    let foreign_ref = kernel.state().timers().reserve_selected_ref();
    assert!(kernel.settle_selected_receive_timeout(&owner, &foreign_ref));
    assert_eq!(
        kernel
            .with_resident(&owner, |process| process.receive_timer.clone())
            .flatten(),
        Some(timer_ref.clone())
    );
    assert!(kernel.settle_selected_receive_timeout(&owner, &timer_ref));
    assert_eq!(kernel.take_receive_timeout_resume_ip(&owner), Some(17));
    assert!(kernel.settle_selected_receive_timeout(&owner, &timer_ref));
    assert_eq!(kernel.take_receive_timeout_resume_ip(&owner), None);
}

#[cfg(feature = "beam")]
#[test]
fn selected_fiber_wake_compares_original_ref_and_settles_once() {
    let mut kernel = claimed_kernel();
    let owner = kernel.spawn_resident(SpawnOpts::default());
    let timer_ref = kernel
        .arm_fiber_wake(&owner, dreamvm_timer::now_ms() + 1000)
        .unwrap();
    let stale_ref = kernel.state().timers().reserve_selected_ref();
    assert!(kernel.settle_selected_fiber_wake(&owner, &stale_ref));
    assert_eq!(
        kernel
            .with_resident(&owner, |process| process.fiber_wake_timer().cloned())
            .flatten(),
        Some(timer_ref.clone())
    );
    assert!(kernel.settle_selected_fiber_wake(&owner, &timer_ref));
    assert!(
        kernel
            .with_resident(&owner, |process| process.fiber_wake_timer().is_none())
            .unwrap()
    );
    assert!(kernel.settle_selected_fiber_wake(&owner, &timer_ref));
}

#[cfg(feature = "beam")]
fn drive_selected_native_timer_source(kernel: &mut ProcessKernel) {
    for _ in 0..4 {
        if kernel.pending_selected_off_vm_send.is_none() {
            return;
        }
        assert!(kernel.drive_selected_off_vm_send());
    }
    assert!(
        kernel.pending_selected_off_vm_send.is_none(),
        "the scalar fixture reaches its timer terminal within three bounded transitions"
    );
}

/// Real deadlines must not retire unrelated, already published native
/// message timers. This is a custody/result law, not a scan-count test.
#[cfg(feature = "beam")]
#[test]
fn resident_deadline_expiry_preserves_populated_native_timer_owners() {
    std::thread::Builder::new()
        .name("mixed-resident-native-timers".into())
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            use erly_etf::Term;
            use std::time::{Duration, Instant};

            fn activate(
                scheduler: &mut crate::Scheduler,
                name: &str,
            ) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
                let repr =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
                        .unwrap();
                scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap()
            }
            fn spawn(
                scheduler: &mut crate::Scheduler,
                module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
                name: &str,
                arguments: &[Term],
            ) -> DreamPid {
                let name = scheduler.atom_table().intern(name).unwrap();
                let entry = scheduler
                    .prepare_selected_direct_entry(name, arguments)
                    .unwrap();
                scheduler.spawn_activated_module(Arc::clone(module), entry, SpawnOpts::default())
            }
            fn step(scheduler: &mut crate::Scheduler) {
                assert!(
                    matches!(
                        scheduler.run_one(),
                        crate::RunResult::Waiting(_)
                            | crate::RunResult::Yielded(_)
                            | crate::RunResult::Drained
                            | crate::RunResult::ResidentActionWait(_)
                    ),
                    "setup cannot complete or lose a deadline owner"
                );
            }
            fn owners(kernel: &ProcessKernel) -> Vec<(DreamPid, DirectoryGeneration, DreamRef)> {
                kernel
                    .selected_native_timer_owners
                    .iter()
                    .map(|entry| {
                        (
                            entry.owner.clone(),
                            entry.generation,
                            entry.timer_ref.clone(),
                        )
                    })
                    .collect()
            }

            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
            let clock = scheduler.enable_virtual_clock();
            clock.freeze();
            let mut scheduler = scheduler.drive_context();
            let waiting = activate(&mut scheduler, "waiting_suspend");
            let awaiting = activate(&mut scheduler, "dreamvm_native_get_state_mailbox");
            let receive = activate(&mut scheduler, "wait_timeout_test");
            let sink = spawn(&mut scheduler, &waiting, "watched", &[]);
            let target = spawn(&mut scheduler, &waiting, "watched", &[]);
            let generation = scheduler
                .kernel
                .state()
                .pid_directory_handle()
                .directory_generation(&sink)
                .unwrap();
            let observed_at = dreamvm_timer::now_ms();
            let mut native = Vec::new();
            for index in 0_i64..16 {
                let timer_ref = scheduler.kernel.state().reserve_selected_timer_ref();
                scheduler.kernel.accept_selected_native_timer_source(
                    sink.clone(),
                    generation,
                    timer_ref.clone(),
                    SelectedNativeTimerDestination::Pid(sink.clone()),
                    3_600_000,
                    SelectedHostSendSource::from_typed(index),
                    index % 2 != 0,
                    false,
                    None,
                );
                for _ in 0..32 {
                    if scheduler.kernel.pending_selected_off_vm_send.is_none() {
                        break;
                    }
                    assert!(scheduler.kernel.drive_selected_off_vm_send());
                }
                assert!(scheduler.kernel.pending_selected_off_vm_send.is_none());
                native.push(timer_ref);
            }
            let retained = owners(&scheduler.kernel);
            assert_eq!(retained.len(), native.len());
            let deadlines: Vec<_> = native
                .iter()
                .map(|timer_ref| {
                    scheduler
                        .kernel
                        .state()
                        .timers()
                        .read(timer_ref, observed_at)
                        .unwrap()
                })
                .collect();
            let caller = spawn(
                &mut scheduler,
                &awaiting,
                "tail2",
                &[Term::Pid(target.to_erly()), Term::Integer(60_000)],
            );
            let fiber = crate::fiber::spawn_fiber(
                &mut scheduler,
                dreamvm_fiber::FiberFuture::from_body(
                    FiberBuild {
                        label: "mixed-timer-sleeper".into(),
                        stack_bytes: DEFAULT_STACK_BYTES,
                        on_init_ack: None,
                        on_pre_ack_fault: None,
                    },
                    |fiber| {
                        fiber.sleep(Duration::from_secs(60));
                        selected_normal_completion()
                    },
                )
                .unwrap(),
            );
            let setup_end = Instant::now() + Duration::from_secs(10);
            let (await_generation, cleanup, fiber_ref) = loop {
                let admission = scheduler
                    .kernel
                    .with_resident(&caller, |process| {
                        let (generation, phase) = process.selected_mailbox_await_status()?;
                        assert_eq!(phase, dreamvm_process::SelectedMailboxAwaitPhase::Scanning);
                        Some((
                            generation,
                            process
                                .selected_mailbox_await_cleanup_snapshot(generation)
                                .unwrap(),
                        ))
                    })
                    .flatten();
                let wake = scheduler
                    .kernel
                    .with_resident(&fiber, |process| process.fiber_wake_timer().cloned())
                    .flatten();
                let request_published = scheduler
                    .kernel
                    .with_beam_task(&caller, |task| {
                        task.pending_resident_materialization.is_none()
                    })
                    .unwrap_or(false);
                if let (Some((generation, cleanup)), Some(wake)) = (admission, wake)
                    && request_published
                {
                    break (generation, cleanup, wake);
                }
                assert!(Instant::now() < setup_end, "genuine await/fiber admission");
                step(&mut scheduler);
            };
            scheduler
                .kernel
                .with_beam_task(&caller, |task| {
                    assert!(
                        task.interp.fcalls > 0,
                        "the committed mailbox wait retains unused reductions"
                    );
                    assert!(
                        !task.reduction_accounting.open,
                        "accepted request publication closes the actual mailbox wait's allowance"
                    );
                })
                .unwrap();
            let await_ref = cleanup.timeout_ref.as_ref().unwrap();
            let receiver = spawn(&mut scheduler, &receive, "block", &[]);
            let receive_ref = loop {
                if let Some(timer_ref) = scheduler
                    .kernel
                    .with_resident(&receiver, |process| process.receive_timer.clone())
                    .flatten()
                {
                    break timer_ref;
                }
                assert!(
                    Instant::now() < setup_end,
                    "genuine receive deadline admission"
                );
                step(&mut scheduler);
            };
            assert_ne!(receive_ref, fiber_ref);
            assert_ne!(&receive_ref, await_ref);
            assert_ne!(&fiber_ref, await_ref);
            for timer_ref in [&receive_ref, &fiber_ref, await_ref] {
                assert!(!native.contains(timer_ref));
            }
            // Use the existing VM clock and drive scope: the real fiber
            // resume also checks its original sleep deadline against now.
            clock.advance(Duration::from_millis(60_001));
            let fire_at = dreamvm_timer::now_ms();
            for _ in 0..64 {
                if scheduler.kernel.expire_timers(fire_at) == 0 {
                    break;
                }
            }
            assert!(!scheduler.kernel.has_pending_selected_timer_delivery());
            assert_eq!(scheduler.kernel.expire_timers(fire_at), 0);
            for timer_ref in [&receive_ref, &fiber_ref, await_ref] {
                assert!(
                    scheduler
                        .kernel
                        .state()
                        .timers()
                        .read(timer_ref, fire_at)
                        .is_none()
                );
            }
            assert_eq!(
                scheduler.kernel.with_resident(&receiver, |process| {
                    process.receive_timer.is_none() && process.receive_timed_out.is_some()
                }),
                Some(true)
            );
            assert_eq!(
                scheduler
                    .kernel
                    .with_resident(&fiber, |process| { process.fiber_wake_timer().is_none() }),
                Some(true)
            );
            assert_eq!(
                scheduler.kernel.with_resident(&caller, |process| {
                    process
                        .selected_mailbox_await_scan_snapshot(await_generation)
                        .map(|(_, _, timed_out)| timed_out)
                }),
                Some(Some(true))
            );
            assert_eq!(owners(&scheduler.kernel), retained);
            for (timer_ref, deadline) in native.iter().zip(&deadlines) {
                assert_eq!(
                    scheduler
                        .kernel
                        .state()
                        .timers()
                        .read(timer_ref, observed_at),
                    Some(*deadline)
                );
            }
            let mut completed: Vec<(DreamPid, Term)> = Vec::new();
            let finish_end = Instant::now() + Duration::from_secs(10);
            while completed.len() != 3 {
                assert!(
                    Instant::now() < finish_end,
                    "ordinary deadline result settlement"
                );
                match scheduler.run_one() {
                    crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                        assert!([&caller, &receiver, &fiber].contains(&&pid));
                        assert!(completed.iter().all(|(done, _)| done != &pid));
                        completed.push((pid, dreamvm_etf::owned_to_etf(value).unwrap()));
                    }
                    crate::RunResult::Exception(pid, error) => panic!("{pid:?}: {error:?}"),
                    crate::RunResult::Exited(pid, reason, _) => panic!("{pid:?}: {reason:?}"),
                    crate::RunResult::HaltRequested(_) | crate::RunResult::NodeTerminated(_) => {
                        panic!("unexpected VM terminal")
                    }
                    _ => {}
                }
            }
            for (pid, expected) in [
                (&caller, "$busy"),
                (&receiver, "timed_out"),
                (&fiber, "normal"),
            ] {
                assert_eq!(
                    completed
                        .iter()
                        .find(|(done, _)| done == pid)
                        .map(|(_, value)| value),
                    Some(&Term::Atom(erly_symbols::Atom::known(expected)))
                );
                assert!(!scheduler.kernel.contains_resident(pid));
                let mut retained_body = false;
                scheduler.kernel.residents.visit_residents(|process| {
                    retained_body |= &process.pid == pid;
                });
                assert!(
                    !retained_body,
                    "the completed owner has no retained Store body"
                );
                assert!(!scheduler.kernel.state().live_set_handle().contains(pid));
            }
            assert!(
                scheduler
                    .kernel
                    .state()
                    .resolve_alias(&cleanup.reply_alias)
                    .is_none()
            );
            assert_eq!(
                scheduler.kernel.with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.monitors_in.contains_key(&cleanup.monitor))
                }),
                Some(true)
            );
            assert_eq!(owners(&scheduler.kernel), retained);
            scheduler.kernel.access_selected_native_timer(
                sink.clone(),
                generation,
                native[0].clone(),
                true,
                None,
            );
            assert!(
                scheduler
                    .kernel
                    .state()
                    .timers()
                    .read(&native[0], observed_at)
                    .is_none()
            );
            clock.advance(Duration::from_secs(3_600));
            let message_time = dreamvm_timer::now_ms();
            for _ in 0..256 {
                if scheduler.kernel.expire_timers(message_time) == 0 {
                    break;
                }
            }
            assert!(!scheduler.kernel.has_pending_selected_timer_delivery());
            assert!(scheduler.kernel.selected_native_timer_owners.is_empty());
            assert_eq!(scheduler.kernel.expire_timers(message_time), 0);
            let delivery_end = Instant::now() + Duration::from_secs(10);
            while scheduler
                .kernel
                .with_resident(&sink, |process| process.inbox.message_len())
                != Some(native.len() - 1)
            {
                assert!(
                    Instant::now() < delivery_end,
                    "original timer arrivals become visible"
                );
                step(&mut scheduler);
            }
            for (index, timer_ref) in native.iter().enumerate().skip(1) {
                let message = scheduler
                    .kernel
                    .test_take_mailbox_message(&sink)
                    .unwrap()
                    .unwrap();
                let expected = if index % 2 == 0 {
                    Term::SmallInteger(u8::try_from(index).unwrap())
                } else {
                    Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("timeout")),
                        Term::Reference(timer_ref.to_erly()),
                        Term::SmallInteger(u8::try_from(index).unwrap()),
                    ])
                };
                assert_eq!(dreamvm_etf::owned_to_etf(message).unwrap(), expected);
                assert!(
                    scheduler
                        .kernel
                        .state()
                        .timers()
                        .read(timer_ref, message_time)
                        .is_none()
                );
            }
            assert!(
                scheduler
                    .kernel
                    .test_take_mailbox_message(&sink)
                    .unwrap()
                    .is_none()
            );
            scheduler
                .kernel
                .test_shutdown_residents_contained()
                .unwrap();
            assert!(!scheduler.kernel.has_beam_tasks());
            assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
            assert_eq!(scheduler.kernel.pending_resident_service_len(), 0);
            assert_eq!(scheduler.kernel.pending_resident_action_len(), 0);
        })
        .unwrap()
        .join()
        .expect("mixed deadline owner law thread");
}

#[cfg(feature = "beam")]
#[test]
fn selected_native_timer_deferred_commit_and_cancel_are_one_shot() {
    let mut kernel = claimed_kernel();
    let owner = kernel.spawn_resident(SpawnOpts::default());
    let generation = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&owner)
        .expect("the timer owner has one live generation");
    let timer_ref = kernel.state().reserve_selected_timer_ref();
    let (ack, reply) = ProcessEffectAck::channel();

    kernel.accept_selected_native_timer_source(
        owner.clone(),
        generation,
        timer_ref.clone(),
        SelectedNativeTimerDestination::Pid(owner.clone()),
        60_000,
        SelectedHostSendSource::from_typed(41_i64),
        false,
        true,
        Some(ack),
    );
    drive_selected_native_timer_source(&mut kernel);
    assert!(matches!(
        reply
            .blocking_recv()
            .expect("timer preparation acknowledgement"),
        Ok(ProcessEffectOutcome::Done)
    ));
    assert_eq!(kernel.prepared_selected_native_timers.len(), 1);
    assert!(
        kernel
            .state
            .access_native_timer(&timer_ref, false)
            .is_none()
    );

    kernel.commit_selected_native_timer(owner.clone(), generation, timer_ref.clone());
    assert!(kernel.prepared_selected_native_timers.is_empty());
    kernel.commit_selected_native_timer(owner.clone(), generation, timer_ref.clone());
    drive_selected_native_timer_source(&mut kernel);
    assert_eq!(kernel.selected_native_timer_owners.len(), 1);
    assert!(
        kernel
            .state
            .access_native_timer(&timer_ref, false)
            .is_some()
    );

    kernel.access_selected_native_timer(owner, generation, timer_ref.clone(), true, None);
    assert!(kernel.selected_native_timer_owners.is_empty());
    assert!(
        kernel
            .state
            .access_native_timer(&timer_ref, false)
            .is_none()
    );
}

#[cfg(feature = "beam")]
#[test]
fn selected_native_timer_owner_exit_retires_prepared_and_published_payloads() {
    let mut kernel = claimed_kernel();
    let owner = kernel.spawn_resident(SpawnOpts::default());
    let generation = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&owner)
        .expect("the timer owner has one live generation");
    let published_ref = kernel.state().reserve_selected_timer_ref();
    let prepared_ref = kernel.state().reserve_selected_timer_ref();

    kernel.accept_selected_native_timer_source(
        owner.clone(),
        generation,
        published_ref.clone(),
        SelectedNativeTimerDestination::Pid(owner.clone()),
        60_000,
        SelectedHostSendSource::from_typed(42_i64),
        false,
        true,
        None,
    );
    drive_selected_native_timer_source(&mut kernel);
    kernel.commit_selected_native_timer(owner.clone(), generation, published_ref.clone());
    drive_selected_native_timer_source(&mut kernel);

    kernel.accept_selected_native_timer_source(
        owner.clone(),
        generation,
        prepared_ref.clone(),
        SelectedNativeTimerDestination::Pid(owner.clone()),
        60_000,
        SelectedHostSendSource::from_typed(43_i64),
        false,
        true,
        None,
    );
    drive_selected_native_timer_source(&mut kernel);
    assert_eq!(kernel.selected_native_timer_owners.len(), 1);
    assert_eq!(kernel.prepared_selected_native_timers.len(), 1);

    kernel.exit_process(&owner, ExitReason::Kill);
    // Kill settles its exact terminal immediately, including both timer
    // ownership phases; no synthetic retry is needed after physical close.

    assert!(!kernel.contains_resident(&owner));
    assert!(kernel.selected_native_timer_owners.is_empty());
    assert!(kernel.prepared_selected_native_timers.is_empty());
    assert!(
        kernel
            .state
            .access_native_timer(&published_ref, false)
            .is_none()
    );
    assert!(
        kernel
            .state
            .access_native_timer(&prepared_ref, false)
            .is_none()
    );
}

#[cfg(feature = "beam")]
#[test]
fn taskless_runtime_mailbox_literal_release_retains_major_and_copy() {
    use dreamvm_process::PersistentLiteralReleaseNativePhase as Phase;
    #[derive(Clone, Copy)]
    enum Finish {
        Copy,
        DirectKill,
        PendingMessagesOverflow,
    }
    for finish in [
        Finish::Copy,
        Finish::DirectKill,
        Finish::PendingMessagesOverflow,
    ] {
        let mut kernel = claimed_kernel();
        let reservation = kernel.state.pid_directory_handle().reserve_fresh().unwrap();
        let pid = reservation.pid().clone();
        assert!(
            kernel
                .residents
                .publish_runtime_mailbox(&mut kernel.state, &pid, reservation)
        );
        assert_eq!(
            kernel.with_resident(&pid, |process| process.message_queue_data_off_heap()),
            Some(false)
        );
        let publication = kernel
            .state
            .term_domain_lease()
            .fragment_publication_domain();
        let (queue, table) = runtime_persistent_term_table(&mut kernel, publication);
        let term_lease = kernel.state.term_domain_lease();
        let mut source_heap = dreamvm_gc::ProcessHeap::new_in_term_domain(term_lease).unwrap();
        let mut detach_retirement = None;
        let detached_value = source_heap.with_term_scope(|mut scope| {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(7)?;
                let tuple = builder.tuple(&[value])?;
                builder.select_result(tuple)
            })
            .unwrap();
            let mut root = scope.nil();
            let (built, _, _, incident) = scope
                .prepare_term_build(
                    term_lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts();
            assert!(!incident);
            built.publish_into(&mut root);
            scope.detach_owned_term(term_lease, root, &mut detach_retirement)
        });
        if let Some(cancellation) = detach_retirement {
            cancellation
                .retire()
                .expect("literal-mailbox source detach cancellation retires");
        }
        let value = detached_value
            .result
            .expect("literal-mailbox source value detaches");
        let key = || OwnedTerm::portable_small(1).unwrap();
        table.put(key(), value).unwrap();
        let version = table.snapshot_version();

        // Keep an actual taskless resident dictionary edge into the same
        // persistent literal area. The unread message below exercises copy
        // semantics, while this independently rooted entry makes the GC need
        // scan retain the source through the completed Major.
        let (state, residents, absence) = kernel.split_resident_gc_owner(&pid).unwrap();
        let mut resident = residents.lease_pid(&pid).unwrap().unwrap();
        let dictionary_admissions = resident
            .with_taskless_gc_scope(|process, mut heap, store| {
                process.prepare_native_process_dictionary().unwrap();
                const DICTIONARY_SLOTS: usize = 8;
                let dictionary_key = heap.small(2).unwrap();
                let hash = heap.process_dictionary_key_hash(dictionary_key).unwrap();
                let bucket = dreamvm_term::ResidentProcessDictionary::index_for_slots(
                    DICTIONARY_SLOTS,
                    hash,
                )
                .unwrap();
                let mut candidate = process
                    .native_process_dictionary_mut()
                    .unwrap()
                    .prepare_candidate(heap.nil(), DICTIONARY_SLOTS, 1, &[bucket])
                    .unwrap();
                let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                    let value = builder.existing(roots.first().unwrap())?;
                    let key = builder.small(2)?;
                    let entry = builder.tuple(&[key, value])?;
                    builder.select_result(entry)
                })
                .unwrap();
                let mut zero_roots = None;
                let (mut built, _, _, incident) = heap
                    .prepare_same_vm_owned_term_term_build(
                        state.term_domain_lease(),
                        vec![version.lookup(key()).unwrap().unwrap()],
                        plan,
                        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        |admission| {
                            let plan = crate::root_inventory::RootCountPlan::taskless(process);
                            let scope = crate::root_inventory::RootScope::split_taskless(
                                process,
                                crate::process_kernel::TasklessResidentRootAuthorities {
                                    state: state.gc_root_authorities(),
                                    store,
                                },
                                crate::process_kernel::TasklessNativeOwnerAuthority {
                                    absence: absence.reborrow(),
                                },
                            );
                            let inventory =
                                crate::root_inventory::RunningRootInventory::new(scope, plan);
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero) = inventory.into_process_region_install_parts();
                            zero_roots = Some(zero);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    )
                    .unwrap()
                    .install()
                    .unwrap()
                    .into_parts();
                assert!(!incident);
                drop(zero_roots);
                let admissions = built.take_literal_area_admission_custody();
                let mut root = heap.nil();
                built.publish_into(&mut root);
                candidate.publish_changed_root(0, root).unwrap();
                let dictionary = process.native_process_dictionary_mut().unwrap();
                candidate.ready_for(dictionary).unwrap();
                candidate.commit(dictionary).unwrap();
                assert_eq!(dictionary.len(), 1);
                admissions
            })
            .unwrap();
        resident.restore_origin().unwrap();
        drop(dictionary_admissions);

        let term_lease = kernel.state.term_domain_lease();
        let mut literal_area_admissions = dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default();
        let mut detach_retirement = None;
        let detached_shell = source_heap.with_term_scope(|mut heap| {
            let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                let child = builder.existing(roots.first().unwrap())?;
                let tuple = builder.tuple(&[child])?;
                builder.select_result(tuple)
            })
            .unwrap();
            let prepared = heap
                .prepare_same_vm_owned_term_term_build(
                    term_lease,
                    vec![version.lookup(key()).unwrap().unwrap()],
                    plan,
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap();
            let (mut built, _, _, incident) = prepared.install().unwrap().into_parts();
            assert!(!incident);
            literal_area_admissions = built.take_literal_area_admission_custody();
            let mut word = heap.nil();
            built.publish_into(&mut word);
            heap.detach_owned_term(term_lease, word, &mut detach_retirement)
        });
        if let Some(cancellation) = detach_retirement {
            cancellation
                .retire()
                .expect("literal-mailbox shell detach cancellation retires");
        }
        let shell = detached_shell
            .result
            .expect("literal-mailbox shell detaches");
        kernel
            .publish_selected_mailbox_payload(
                &pid,
                SelectedMailboxPayload::Owned(shell),
                dreamvm_process::InboxMessageTokenPurpose::Preserve,
                false,
                true,
                None,
                None,
            )
            .unwrap()
            .unwrap();
        // The mailbox append now owns the detached value's publication. The
        // earlier heap import can release its admission after that append.
        drop(literal_area_admissions);
        let source = withdraw_runtime_persistent_term_binding(&table, key());
        assert!(queue.has_releases());
        drop((version, source_heap));
        drive_literal_release_to_target(&mut kernel, &queue, &pid, &[&pid]);
        assert!(matches!(
            kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        let before = kernel.gc_accounting.totals();
        kernel.drain_native_process_signals_with_service(&pid, true, None, None, None);
        assert_eq!(
            kernel.with_resident(&pid, |process| process
                .persistent_literal_release_native_phase()),
            Some(Some(Phase::Copy {
                max_heap_reported: false
            }))
        );
        assert_eq!(kernel.gc_accounting.totals().0, before.0 + 1);
        assert!(kernel.gc_source_is_frozen(&pid));
        let (state, residents, _) = kernel.split_resident_gc_owner(&pid).unwrap();
        let mut lease = residents.lease_pid(&pid).unwrap().unwrap();
        assert_eq!(
            lease.with_taskless_gc_scope(|_, _, _| panic!("frozen ordinary scope")),
            Err::<(), _>(crate::resident_store::ResidentRootAuthorityBlock::LiteralRelease)
        );
        assert_eq!(
            lease.with_taskless_action_gc_scope(|_, _, _, _| {
                panic!("frozen ordinary action scope")
            }),
            Err::<(), _>(crate::resident_store::ResidentRootAuthorityBlock::LiteralRelease)
        );
        lease
            .with_taskless_literal_release_scope(|process, mut heap, _| {
                let before = heap.observation();
                let dictionary = process
                    .native_process_dictionary()
                    .expect("the taskless dictionary retains its imported source root");
                assert_eq!(dictionary.len(), 1);
                let roots = (0..dictionary.used_slots())
                    .map(|slot| dictionary.bucket_root(slot).unwrap())
                    .collect::<Vec<_>>();
                let allocation = heap
                    .prepare_retired_persistent_literal_allocation(
                        &source,
                        dreamvm_gc::ProcessRegionMaxHeapPolicy {
                            limit: None,
                            kill: false,
                            include_shared_binaries: false,
                            off_heap_mailbox: false,
                            check_minor_before_full: false,
                        },
                    )
                    .unwrap()
                    .unwrap();
                let refused = heap.copy_retired_persistent_literals(
                    state.term_domain_lease(),
                    &source,
                    allocation,
                    |_| {
                        Err::<_, crate::root_inventory::RootInventoryAdmissionError>(
                            crate::root_inventory::RootInventoryAdmissionError::Allocation,
                        )
                    },
                );
                assert!(matches!(
                    refused,
                    Err(dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                        crate::root_inventory::RootInventoryAdmissionError::Allocation
                    ))
                ));
                assert_eq!(heap.observation(), before);
                let current_roots = process
                    .native_process_dictionary()
                    .map(|dictionary| {
                        (0..dictionary.used_slots())
                            .map(|slot| dictionary.bucket_root(slot).unwrap())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                assert_eq!(current_roots, roots);
                assert!(process.persistent_literal_release_freezes_source());
            })
            .unwrap();
        lease.restore_origin().unwrap();
        if matches!(finish, Finish::DirectKill) {
            assert!(
                queue.has_releases(),
                "the source waits for this resident's receipt or exact Dead route"
            );
            kernel.exit_process(&pid, ExitReason::Killed);
            assert!(
                !kernel.resident_is_alive(&pid) || kernel.resident_has_pending_owner_exit(&pid)
            );
            // The selected exit may need its admission and prepare handoffs.
            // Its terminal prefix must finish within those finite phases.
            for _ in 0..2 {
                if !kernel.resident_has_pending_owner_exit(&pid) {
                    break;
                }
                let Some(due) = kernel.pending_owner_exit_retry_deadline() else {
                    break;
                };
                match kernel.drive_due_pending_owner_exit(due) {
                    Some(
                        PendingSelectedOwnerExitDrive::Prepared(terminal)
                        | PendingSelectedOwnerExitDrive::Contained(terminal),
                    ) => {
                        assert!(
                            queue.has_releases(),
                            "the release waits until close drops the heap and publishes Dead"
                        );
                        kernel.finish_prepared_selected_resident_terminal(terminal);
                        break;
                    }
                    Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                    Some(PendingSelectedOwnerExitDrive::Deferred) | None => break,
                }
            }
            assert!(!kernel.resident_is_alive(&pid));
            assert!(!kernel.resident_has_pending_owner_exit(&pid));
            assert!(
                queue.has_releases(),
                "the dead route now permits source retirement"
            );
        } else if matches!(finish, Finish::PendingMessagesOverflow) {
            assert!(
                queue.has_releases(),
                "the source waits for this resident's receipt or exact Dead route"
            );
            assert!(matches!(
                kernel.select_pending_work_overflow_exit(
                    &pid,
                    dreamvm_process::PendingWorkKind::PendingMessages,
                    dreamvm_process::PendingWorkLimit::new(17).expect("positive limit"),
                ),
                Ok(ResidentTerminalStart::Deferred)
            ));
            assert!(kernel.resident_has_pending_owner_exit(&pid));
            assert!(queue.has_releases());
            assert!(kernel.gc_source_is_frozen(&pid));
            drive_frozen_pending_messages_overflow_to_dead(&mut kernel, &pid, &queue);
        } else {
            assert_eq!(
                kernel.complete_native_persistent_literal_release(&pid),
                Ok(true)
            );
            assert!(!kernel.gc_source_is_frozen(&pid));
            assert_eq!(
                kernel.with_resident(&pid, |process| process
                    .has_pending_persistent_literal_release()),
                Some(false)
            );
            let (state, residents, absence) = kernel.split_resident_gc_owner(&pid).unwrap();
            let mut lease = residents.lease_pid(&pid).unwrap().unwrap();
            lease
                .with_taskless_gc_scope(|process, mut heap, store| {
                    assert_eq!(process.inbox.message_len(), 1);
                    let dictionary = process
                        .native_process_dictionary()
                        .expect("the copied resident dictionary remains installed");
                    assert_eq!(dictionary.len(), 1);
                    let mut pairs = Vec::new();
                    pairs.try_reserve_exact(dictionary.len()).unwrap();
                    heap.visit_process_dictionary_pairs(dictionary, |_, key, value| {
                        pairs.push((key, value));
                        Ok::<_, core::convert::Infallible>(())
                    })
                    .unwrap();
                    assert_eq!(pairs.len(), 1);
                    assert_eq!(
                        heap.with_term_ref(pairs[0].0, |key| key.as_small())
                            .unwrap(),
                        Some(2)
                    );
                    heap.with_term_ref(pairs[0].1, |value| {
                        assert_eq!(value.tuple_arity().unwrap(), Some(1));
                        assert_eq!(
                            value.with_tuple_element(0, |item| item.as_small()).unwrap(),
                            Some(Some(7))
                        );
                    })
                    .unwrap();
                    let mut payload = None;
                    {
                        let _authority = process.inbox.visit_roots_mut(|kind, word| {
                            if matches!(kind, dreamvm_process::InboxRootKind::Message) {
                                assert!(payload.replace(*word).is_none());
                            }
                        });
                    }
                    heap.with_term_ref(payload.unwrap(), |outer| {
                        assert_eq!(outer.tuple_arity().unwrap(), Some(1));
                        outer
                            .with_tuple_element(0, |inner| {
                                assert_eq!(inner.tuple_arity().unwrap(), Some(1));
                                assert_eq!(
                                    inner
                                        .with_tuple_element(0, |value| value.as_small())
                                        .unwrap(),
                                    Some(Some(7))
                                );
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap();
                    let plan = crate::root_inventory::RootCountPlan::taskless(process);
                    let scope = crate::root_inventory::RootScope::split_taskless(
                        process,
                        crate::process_kernel::TasklessResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store,
                        },
                        crate::process_kernel::TasklessNativeOwnerAuthority {
                            absence: absence.reborrow(),
                        },
                    );
                    let inventory = crate::root_inventory::RunningRootInventory::new(scope, plan);
                    let need = heap
                        .inspect_retired_literal_area_gc_need(
                            state.term_domain_lease(),
                            source.area().unwrap(),
                            |admission| inventory.admit(admission),
                        )
                        .unwrap();
                    assert!(
                        !need.needs_gc,
                        "the copied message and dictionary no longer reference the retired area"
                    );
                    assert!(heap.observation().old_len > 0);
                    assert!(!heap.has_persistent_literal_origins());
                })
                .unwrap();
            lease.restore_origin().unwrap();
        }
        assert_eq!(kernel.gc_accounting.totals().0, before.0 + 1);
        finish_literal_release_fanout(&mut kernel, &queue, &[&pid]);
        drop(source);
    }
}

#[test]
fn retire_panic_contained_catches_unwind_and_drop_panic() {
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("panic during drop");
        }
    }
    let payload: Box<dyn std::any::Any + Send + 'static> = Box::new(PanicOnDrop);
    // retire_panic_contained must not panic even if payload drop panics
    crate::host_attachment::retire_panic_contained(payload);
}

#[cfg(feature = "beam")]
#[test]
fn owner_route_is_moving_and_host_relationship_retention() {
    let mut kernel = claimed_kernel();
    let from = kernel.spawn_resident(SpawnOpts::default());
    let to = kernel.spawn_resident(SpawnOpts::default());

    assert!(!kernel.owner_route_is_moving(&to));

    // Retaining host unlink or link populates pending_selected_host_relationship
    kernel.retain_pending_host_unlink(from.clone(), to.clone(), None);
    let op = kernel.take_pending_host_relationship();
    assert!(matches!(op, Some(HostOp::Unlink { .. })));
    assert!(kernel.take_pending_host_relationship().is_none());

    kernel.retain_pending_host_link(from.clone(), to.clone());
    let op = kernel.take_pending_host_relationship();
    assert!(matches!(op, Some(HostOp::CommitLink { .. })));
    assert!(kernel.take_pending_host_relationship().is_none());
}

#[cfg(feature = "test-observability")]
#[test]
fn empty_fiber_membership_skips_pid_projection_and_populated_checks_provenance() {
    use dreamvm_term::storage_access_observation::snapshot;

    let mut kernel = claimed_kernel();
    let pid = kernel.spawn_resident(SpawnOpts::default());
    let foreign = dreamvm_term::VmIdentityDomain::new()
        .mint_pid(pid.id(), pid.serial())
        .unwrap();
    let before = snapshot().pid_local_parts_calls;
    for query in [&pid, &foreign] {
        assert!(!kernel.fibers.contains(query));
        assert!(!kernel.fibers.has_terminal_entry(query));
    }
    assert_eq!(snapshot().pid_local_parts_calls, before);
    let directory = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&pid)
        .unwrap();
    assert!(
        kernel
            .fibers
            .insert(pid.clone(), directory, stub_native_fiber("membership"))
            .is_none()
    );
    let before = snapshot().pid_local_parts_calls;
    assert!(kernel.fibers.contains(&pid));
    assert!(kernel.fibers.has_terminal_entry(&pid));
    assert!(!kernel.fibers.contains(&foreign));
    assert!(!kernel.fibers.has_terminal_entry(&foreign));
    assert_eq!(snapshot().pid_local_parts_calls - before, 4);

    // This test exercises registry membership without joining a Fiber home.
    // Retire that synthetic entry before the taskless resident closes.
    let key = kernel.fibers.exact_key(&pid).unwrap();
    let fiber = kernel.fibers.take_exact(&pid, directory, key).unwrap();
    drop(fiber);
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[test]
fn tagged_demonitor_declines_before_result_and_retires_resource_after_source_loan() {
    struct TagResource {
        source_lent: Arc<AtomicBool>,
        drops: Arc<AtomicUsize>,
    }
    impl Drop for TagResource {
        fn drop(&mut self) {
            assert!(
                !self.source_lent.load(Ordering::SeqCst),
                "the last custom-tag owner must retire after the source loan"
            );
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl ErasedResource for TagResource {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    let mut kernel = claimed_kernel();
    let observer = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    let reference = kernel.state.mint_ref();
    let source_lent = Arc::new(AtomicBool::new(false));
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = ResourceRef::from_erased(
        Arc::new(TagResource {
            source_lent: Arc::clone(&source_lent),
            drops: Arc::clone(&drops),
        }),
        "selected_monitor_tag_retirement",
    );
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let tag = builder.resource(resource)?;
        builder.select_result(tag)
    })
    .unwrap();
    let (tag, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        kernel.state.term_domain_lease(),
        plan,
        |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    kernel
        .with_resident_mut(&observer, |process| {
            process
                .try_reserve_selected_process_monitor_origin()
                .unwrap();
            process.commit_selected_process_monitor_origin(reference.clone(), target.clone());
            process.try_reserve_selected_monitor_tag().unwrap();
            process
                .rare_mut()
                .selected_monitor_tags
                .insert(reference.clone(), tag);
        })
        .expect("the original observer owns its tag");

    let mut lease = kernel.residents.lease_pid(&observer).unwrap().unwrap();
    install_selected_relationship_test_task(&mut lease, &kernel.state);
    lease
        .with_active_beam(|scope| {
            let (_, mut source, _, resident) = scope.into_parts();
            let mut context = ResidentCallbackContext {
                state: &mut kernel.state,
                residents: ResidentAccess::Current(resident),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            let effect = dreamvm_process::SelectedProcessBifEffect::Demonitor {
                reference: Some(reference.clone()),
                flush: false,
                info: false,
            };
            let mut install = |_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
                               _lease: &dreamvm_term::SchedulerTermLease|
             -> bool {
                panic!("a tagged demonitor must retain its original result for owning settlement");
            };
            let mut receipt = None;
            let mut cleanup_spare = None;
            source_lent.store(true, Ordering::SeqCst);
            let outcome = try_dispatcher_owner_local_effect(
                &mut context,
                &mut source,
                &observer,
                dreamvm_process::FittingOwnerLocalEffect::Relationship {
                    effect: &effect,
                    install: &mut install,
                },
                &mut kernel.host_attachments,
                &mut kernel.fibers,
                None,
                &mut cleanup_spare,
                &mut receipt,
                &std::cell::RefCell::new(None),
            );
            assert_eq!(
                outcome,
                dreamvm_process::FittingOwnerLocalEffectResult::Miss
            );
            assert!(receipt.is_none(), "refusal precedes terminal preparation");
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert!(
                context
                    .residents
                    .current_process()
                    .unwrap()
                    .rare_opt()
                    .unwrap()
                    .selected_monitor_tags
                    .contains_key(&reference)
            );
        })
        .unwrap();
    lease.finish_parked();
    source_lent.store(false, Ordering::SeqCst);
    // Exercise the owning consumer after the active heap lender has returned,
    // including last-owner arbitrary-resource retirement.
    kernel.with_resident_owner(|context| {
        assert!(context.commit_selected_process_demonitor(&observer, Some(&target), &reference));
    });
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    kernel
        .with_resident(&observer, |process| {
            assert!(
                !process
                    .rare_opt()
                    .unwrap()
                    .selected_monitor_tags
                    .contains_key(&reference)
            );
        })
        .unwrap();
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[test]
fn ordinary_and_absent_origin_demonitor_flush_run_the_original_actor_and_erts_loop() {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            use erly_etf::Term;
            fn activate(
                scheduler: &mut crate::Scheduler,
                name: &str,
            ) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
                let beam =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let module =
                    dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref())
                        .unwrap();
                scheduler
                    .activate_portable_module(Arc::new(module))
                    .unwrap()
            }
            fn reply(scheduler: &mut crate::Scheduler, observer: &DreamPid) -> Term {
                for _ in 0..128 {
                    scheduler.kernel.drain_native_process_signals(observer);
                    if let Some(message) =
                        take_native_fixture_message(&mut scheduler.kernel, observer)
                    {
                        return dreamvm_etf::owned_to_etf(message).unwrap();
                    }
                    match scheduler.run_one() {
                        crate::RunResult::Exception(pid, failure) => panic!("{pid:?}: {failure:?}"),
                        crate::RunResult::Exited(pid, reason, _) => {
                            panic!("unexpected {pid:?} exit: {reason:?}")
                        }
                        _ => {}
                    }
                }
                panic!("the original actor must publish its bounded reply");
            }
            for active in [false, true] {
                let mut bifs = dreamvm_bif_erlang::BifTable::new();
                bifs.extend_process_bif_resolver();
                let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
                activate(&mut scheduler, "otp/erlang");
                let module = activate(&mut scheduler, "selected_mesh_monitor");
                let observer = scheduler.kernel.spawn_resident(SpawnOpts::default());
                let target = scheduler.kernel.spawn_resident(SpawnOpts::default());
                let function = scheduler.atom_table().intern("run").unwrap();
                let entry = scheduler
                    .prepare_selected_direct_entry(function, &[Term::Pid(observer.to_erly())])
                    .unwrap();
                let actor = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
                assert_eq!(
                    reply(&mut scheduler, &observer),
                    Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("ready")),
                        Term::Pid(actor.to_erly())
                    ])
                );
                let reference = scheduler.kernel.state.mint_ref();
                if active {
                    assert!(
                        scheduler
                            .kernel
                            .with_resident_owner(|owner| {
                                owner.monitor(&actor, &target, reference.clone(), None)
                            })
                            .is_some()
                    );
                }
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let cancel = builder.atom(erly_symbols::Atom::known("cancel"))?;
                    let reference = builder.reference(reference.clone())?;
                    let flush = builder.atom(erly_symbols::Atom::known("true"))?;
                    let command = builder.tuple(&[cancel, reference, flush])?;
                    builder.select_result(command)
                })
                .unwrap();
                let (command, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                    scheduler.kernel.state.term_domain_lease(),
                    plan,
                    |atom: erly_symbols::Atom| scheduler.kernel.atom_table.intern(atom.as_str()),
                )
                .unwrap();
                assert!(!incident);
                scheduler
                    .kernel
                    .publish_selected_mailbox_payload(
                        &actor,
                        SelectedMailboxPayload::Owned(command),
                        dreamvm_process::InboxMessageTokenPurpose::Reset,
                        false,
                        true,
                        None,
                        None,
                    )
                    .unwrap()
                    .expect("the original actor mailbox accepts its command");
                if !active {
                    // Retain an original DOWN after the already admitted command.
                    // This constructed protocol input exercises the real actor's BIF,
                    // relationship selection, and loaded OTP flush continuation.
                    let route = scheduler
                        .kernel
                        .state
                        .prepare_resident_delivery_route(&actor)
                        .unwrap()
                        .unwrap();
                    let recipe = dreamvm_process::ResidentSignalPublicationRecipe::down(
                        reference.clone(),
                        MonitorObject::Pid(target.clone()),
                        dreamvm_term::OwnedTermCohort::new(vec![OwnedTerm::portable_atom(
                            erly_symbols::Atom::known("normal"),
                        )])
                        .unwrap(),
                    )
                    .unwrap();
                    let delivery = route
                        .prepare_signal_recipe_recover(recipe)
                        .unwrap_or_else(|_| panic!("original DOWN admission"));
                    scheduler.kernel.with_resident_owner(|owner| {
                        assert!(
                            dreamvm_process::commit_prepared_resident_signal_delivery(
                                owner, delivery
                            )
                            .unwrap()
                        );
                    });
                    scheduler
                        .kernel
                        .with_resident_mut(&actor, |process| {
                            let owner = process
                                .take_arrival_owner_claim()
                                .expect("the original signal ingress is retained");
                            let mut drain =
                                dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(
                                    owner,
                                );
                            let front = drain
                                .claim_front()
                                .expect("the original DOWN is at ingress front");
                            process
                                .admit_fenced_staged_signal_fold(front)
                                .unwrap_or_else(|_| panic!("owned fold admission"));
                            let dreamvm_process::ResidentSignalFoldAdmission::Accepted(request) =
                                process.admit_next_resident_signal_fold(true)
                            else {
                                panic!("the ordered fold keeps its original coordinate");
                            };
                            process
                                .defer_resident_signal_fold_message(
                                    request,
                                    false,
                                    Some(reference.clone()),
                                )
                                .unwrap();
                            assert!(process.has_deferred_monitor_down(&reference));
                        })
                        .unwrap();
                }
                assert_eq!(
                    scheduler.kernel.with_resident(&actor, |process| {
                        process
                            .rare_opt()
                            .is_some_and(|rare| rare.monitors_out.contains_key(&reference))
                    }),
                    Some(active),
                    "the live control retains its origin; the delivered DOWN does not"
                );
                assert_eq!(
                    reply(&mut scheduler, &observer),
                    Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("cancelled")),
                        Term::Pid(actor.to_erly()),
                        Term::Reference(reference.to_erly()),
                        Term::Atom(erly_symbols::Atom::known(if active {
                            "true"
                        } else {
                            "false"
                        })),
                    ])
                );
                assert_eq!(
                    scheduler.kernel.with_resident(&actor, |process| {
                        (
                            process.has_deferred_monitor_down(&reference),
                            process
                                .rare_opt()
                                .is_some_and(|rare| rare.monitors_out.contains_key(&reference)),
                        )
                    }),
                    Some((false, false)),
                    "the exact original deferred source and origin both retire"
                );
                assert!(scheduler.kernel.test_deliver_owned_message(
                    &actor,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("take_down"))
                ));
                assert_eq!(
                    reply(&mut scheduler, &observer),
                    Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("taken")),
                        Term::Pid(actor.to_erly()),
                        Term::Atom(erly_symbols::Atom::known("none")),
                    ])
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[test]
fn selected_spawn_abandon_retries_original_completion_and_retires_source() {
    use erly_etf::Term;
    use std::sync::atomic::AtomicU64;

    struct SourceDrop {
        drops: Arc<AtomicUsize>,
        accounting: Arc<dreamvm_gc::GcAccounting>,
        collections_at_drop: Arc<AtomicU64>,
    }
    impl Drop for SourceDrop {
        fn drop(&mut self) {
            self.collections_at_drop
                .store(self.accounting.totals().0, Ordering::SeqCst);
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl ErasedResource for SourceDrop {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }
    fn reply(scheduler: &mut crate::Scheduler, observer: &DreamPid) -> Term {
        for _ in 0..128 {
            scheduler.kernel.drain_native_process_signals(observer);
            if let Some(message) = take_native_fixture_message(&mut scheduler.kernel, observer) {
                return dreamvm_etf::owned_to_etf(message).unwrap();
            }
            if let crate::RunResult::Exception(pid, failure) = scheduler.run_one() {
                panic!("actor {pid:?} failed: {failure:?}");
            }
        }
        panic!("the original actor did not publish its result");
    }

    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            for function_name in ["abandon", "abandon_apply"] {
                for active in [false, true] {
                    let mut bifs = dreamvm_bif_erlang::BifTable::new();
                    bifs.extend_process_bif_resolver();
                    let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
                    for fixture in ["otp/erlang", "process_bifs_selected"] {
                        let beam = dreamvm_loader::parse_beam(
                            dreamvm_test_fixtures::fixture_bytes(fixture),
                        )
                        .unwrap();
                        let module = dreamvm_ir::lower(
                            &beam,
                            scheduler.arc_environment().bifs.bif_table.as_ref(),
                        )
                        .unwrap();
                        let activated = scheduler
                            .activate_portable_module(Arc::new(module))
                            .unwrap();
                        if fixture == "process_bifs_selected" {
                            let observer = scheduler.kernel.spawn_resident(SpawnOpts::default());
                            let function = scheduler.atom_table().intern(function_name).unwrap();
                            let entry = scheduler
                                .prepare_selected_direct_entry(
                                    function,
                                    &[Term::Pid(observer.to_erly())],
                                )
                                .unwrap();
                            let actor = scheduler.spawn_activated_module(
                                activated,
                                entry,
                                SpawnOpts::default(),
                            );
                            assert_eq!(
                                reply(&mut scheduler, &observer),
                                Term::Tuple(vec![
                                    Term::Atom(erly_symbols::Atom::known("ready")),
                                    Term::Pid(actor.to_erly()),
                                ])
                            );
                            let reference = scheduler.kernel.state.mint_ref();
                            let drops = Arc::new(AtomicUsize::new(0));
                            let collections_at_drop = Arc::new(AtomicU64::new(u64::MAX));
                            if active {
                                let resource = ResourceRef::from_erased(
                                    Arc::new(SourceDrop {
                                        drops: Arc::clone(&drops),
                                        accounting: Arc::clone(&scheduler.kernel.gc_accounting),
                                        collections_at_drop: Arc::clone(&collections_at_drop),
                                    }),
                                    "abandon_scheduler_source",
                                );
                                let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
                                    let value = builder.resource(resource)?;
                                    builder.select_result(value)
                                })
                                .unwrap();
                                let (tag, incident) =
                                    dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                                        scheduler.kernel.state.term_domain_lease(),
                                        plan,
                                        |atom: erly_symbols::Atom| {
                                            scheduler.kernel.atom_table.intern(atom.as_str())
                                        },
                                    )
                                    .unwrap();
                                assert!(!incident);
                                let peer = erly_symbols::NodeName::parse("peer@host").unwrap();
                                scheduler
                                    .kernel
                                    .with_resident_mut(&actor, |process| {
                                        process.rare_mut().dist_spawn_reply_state.insert(
                                            reference.clone(),
                                            dreamvm_process::DistSpawnReplyState {
                                                peer_node: peer.clone(),
                                                connection_epoch: None,
                                                reply_tag: tag,
                                                no_smsg: false,
                                                no_emsg: false,
                                                link: false,
                                                monitor: false,
                                                monitor_tag: None,
                                            },
                                        );
                                    })
                                    .unwrap();
                                scheduler.kernel.state.queue_dist_spawn_request(
                                    dreamvm_process::PendingDistSpawnRequest {
                                        target_node: peer,
                                        connection_epoch: None,
                                        from: actor.clone(),
                                        group_leader: actor.clone(),
                                        module: erly_symbols::Atom::known("erlang"),
                                        function: erly_symbols::Atom::known("apply"),
                                        arity: 0,
                                        args: OwnedTerm::portable_nil(),
                                        request_ref: reference.clone(),
                                        options: OwnedTerm::portable_nil(),
                                        trace_token: None,
                                    },
                                );
                            }
                            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                                let request = builder.atom(erly_symbols::Atom::known("request"))?;
                                let reference = builder.reference(reference.clone())?;
                                let command = builder.tuple(&[request, reference])?;
                                builder.select_result(command)
                            })
                            .unwrap();
                            let (command, incident) =
                                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                                    scheduler.kernel.state.term_domain_lease(),
                                    plan,
                                    |atom: erly_symbols::Atom| {
                                        scheduler.kernel.atom_table.intern(atom.as_str())
                                    },
                                )
                                .unwrap();
                            assert!(!incident);
                            scheduler
                                .kernel
                                .publish_selected_mailbox_payload(
                                    &actor,
                                    SelectedMailboxPayload::Owned(command),
                                    dreamvm_process::InboxMessageTokenPurpose::Reset,
                                    false,
                                    true,
                                    None,
                                    None,
                                )
                                .unwrap()
                                .expect("the original actor accepts its request");
                            if active {
                                ProcessState::reject_next_dist_spawn_abandon_admission();
                                let mut retained = false;
                                for _ in 0..64 {
                                    if let crate::RunResult::Exception(pid, failure) =
                                        scheduler.run_one()
                                    {
                                        panic!("actor {pid:?} failed: {failure:?}");
                                    }
                                    retained = scheduler
                                        .kernel
                                        .with_beam_task_mut(&actor, |task| {
                                            task.interp.test_has_process_bif_completion()
                                        })
                                        .unwrap_or(false);
                                    if retained {
                                        break;
                                    }
                                }
                                assert!(
                                    retained,
                                    "refusal retains the original completed invocation"
                                );
                                assert_eq!(drops.load(Ordering::SeqCst), 0);
                                assert_eq!(
                                    scheduler.kernel.with_resident(&actor, |process| process
                                        .rare_opt()
                                        .unwrap()
                                        .dist_spawn_reply_state
                                        .contains_key(&reference)),
                                    Some(true)
                                );
                                // Arm the actual desired-GC predicate after the first
                                // settlement refused, while the original completed BIF
                                // remains seated. The next successful settlement must
                                // retain post-dispatch GC before the BEAM reply runs.
                                scheduler
                                    .kernel
                                    .with_resident_mut(&actor, |process| {
                                        process.request_gc(dreamvm_process::GcRequest::Minor);
                                    })
                                    .unwrap();
                                assert_eq!(
                                    scheduler
                                        .kernel
                                        .with_resident(&actor, |process| process.flags.gc_request),
                                    Some(Some(dreamvm_process::GcRequest::Minor)),
                                    "the actual process GC request is armed",
                                );
                                let collections_before = scheduler.kernel.gc_accounting.totals().0;
                                let mut committed = false;
                                for _ in 0..64 {
                                    if let crate::RunResult::Exception(pid, failure) =
                                        scheduler.run_one()
                                    {
                                        panic!("actor {pid:?} failed: {failure:?}");
                                    }
                                    committed = scheduler
                                        .kernel
                                        .with_resident(&actor, |process| {
                                            !process
                                                .rare_opt()
                                                .unwrap()
                                                .dist_spawn_reply_state
                                                .contains_key(&reference)
                                        })
                                        .unwrap_or(false);
                                    if committed {
                                        break;
                                    }
                                }
                                assert!(committed, "the retained completion commits once");
                                assert_eq!(
                                    drops.load(Ordering::SeqCst),
                                    1,
                                    "the original source retires once",
                                );
                                assert_eq!(
                                    collections_at_drop.load(Ordering::SeqCst),
                                    collections_before,
                                    "the original source retires before collection",
                                );
                                assert_eq!(
                                    scheduler.kernel.gc_accounting.totals().0,
                                    collections_before + 1,
                                    "the retained post-call purpose runs one collection",
                                );
                                assert_eq!(
                                    scheduler
                                        .kernel
                                        .with_resident(&actor, |process| process.flags.gc_request),
                                    Some(None),
                                    "the original collection request is consumed",
                                );
                                assert!(!scheduler.kernel.has_pending_gc_purpose(&actor));
                                scheduler.kernel.drain_native_process_signals(&observer);
                                assert!(
                                    take_native_fixture_message(&mut scheduler.kernel, &observer)
                                        .is_none(),
                                    "the next BEAM reply cannot precede the requested collection",
                                );
                            }
                            assert_eq!(
                                reply(&mut scheduler, &observer),
                                Term::Tuple(vec![
                                    Term::Atom(erly_symbols::Atom::known("abandoned")),
                                    Term::Atom(erly_symbols::Atom::known(if active {
                                        "true"
                                    } else {
                                        "false"
                                    })),
                                ])
                            );
                            assert_eq!(drops.load(Ordering::SeqCst), usize::from(active));
                            if active {
                                assert_eq!(
                                    scheduler.kernel.with_resident(&actor, |process| process
                                        .rare_opt()
                                        .unwrap()
                                        .dist_spawn_reply_state
                                        .contains_key(&reference)),
                                    Some(false)
                                );
                            }
                            assert!(
                                take_native_fixture_message(&mut scheduler.kernel, &observer)
                                    .is_none()
                            );
                            assert!(scheduler.kernel.test_deliver_owned_message(
                                &actor,
                                OwnedTerm::portable_atom(erly_symbols::Atom::known("stop")),
                            ));
                            let mut exited = false;
                            for _ in 0..64 {
                                match scheduler.run_one() {
                                    crate::RunResult::Exited(pid, _, _) if pid == actor => {
                                        exited = true;
                                        break;
                                    }
                                    crate::RunResult::Exception(pid, failure) => {
                                        panic!("actor {pid:?} failed: {failure:?}")
                                    }
                                    _ => {}
                                }
                            }
                            assert!(exited, "the original actor resumes and exits");
                        }
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "beam")]
#[test]
fn rust_host_collection_retains_unread_message_without_waiting_for_an_empty_inbox() {
    for (mode, off_heap) in [
        (dreamvm_process::GcRequest::Minor, false),
        (dreamvm_process::GcRequest::Major, false),
        (dreamvm_process::GcRequest::Minor, true),
        (dreamvm_process::GcRequest::Major, true),
    ] {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts {
            message_queue_data_off_heap: Some(off_heap),
            ..SpawnOpts::default()
        });
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .unwrap();
        let ignored = Arc::new(AtomicUsize::new(0));
        let prepared = kernel
            .host_attachments
            .prepare_active(
                Box::new(TraceBlockedSelectedHost {
                    pid: pid.clone(),
                    pending_message: None,
                    callbacks: ignored.clone(),
                    exits: ignored.clone(),
                    drops: ignored.clone(),
                    retired_messages: ignored,
                }),
                directory,
            )
            .unwrap();
        let key = kernel.host_attachments.install_prepared_active(prepared);
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();
        kernel.with_resident_mut(&pid, |process| {
            process.request_gc(dreamvm_process::GcRequest::Major)
        });
        kernel.collect_drained_rust_host_heaps();
        // Keep the Minor control inside the logical young block. The larger
        // Full control also exercises off-heap max-heap exclusion.
        let arity = if mode == dreamvm_process::GcRequest::Minor {
            8
        } else {
            1024
        };
        let term_lease = kernel.state.term_domain_lease();
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease.with_exact_resident(|resident, mut heap| {
            let (process, _) = resident.split();
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(73)?;
                let tuple = builder.tuple(&vec![value; arity])?;
                builder.select_result(tuple)
            })
            .unwrap();
            let (root, _, _, incident) = heap
                .prepare_term_build(
                    term_lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                        unreachable!()
                    },
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts();
            assert!(!incident);
            let mut publication = process
                .inbox
                .prepare_owner_local_direct_message(
                    heap.nil(),
                    false,
                    if off_heap {
                        dreamvm_process::inbox::InboxMessageDataMode::OffHeap
                    } else {
                        dreamvm_process::inbox::InboxMessageDataMode::OnHeap
                    },
                )
                .unwrap();
            publication
                .install(root)
                .unwrap_or_else(|_| panic!("the build returns one root"));
            process
                .inbox
                .publish_owner_local_direct_message(publication);
            if off_heap {
                // The unread tuple exceeds this cap, but is exclusively
                // mailbox-owned and must be excluded by the same GC.
                process.flags.max_heap_size = Some(800);
                process.flags.max_heap_size_kill = true;
                process.flags.max_heap_size_error_logger = false;
            }
            process.request_gc(mode);
        });
        lease.restore_origin().unwrap();
        let observe = |kernel: &mut ProcessKernel| {
            let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
            let observation = lease.with_exact_resident(|_, heap| heap.observation());
            lease.restore_origin().unwrap();
            observation
        };
        let source_observation = observe(&mut kernel);
        if off_heap && mode == dreamvm_process::GcRequest::Major {
            assert!(
                source_observation.young_len > 800,
                "the unread payload alone exceeds the configured limit"
            );
        }
        let before = kernel.gc_accounting.totals();
        kernel.collect_drained_rust_host_heaps();
        assert_eq!(
            kernel.gc_accounting.totals().0,
            before.0 + 1,
            "an unread message must not starve an admitted native collection: mode={mode:?}, off_heap={off_heap}, source={source_observation:?}"
        );
        assert_eq!(
            kernel.with_resident(&pid, |process| process.inbox.message_len()),
            Some(1)
        );
        let observation = observe(&mut kernel);
        assert!(observation.has_collected);
        // The canonical sizing rule selects Full when both Old capacity and
        // the mature prefix are empty, including for an explicit Minor request.
        assert_eq!(source_observation.old_limit, 0);
        assert_eq!(source_observation.young_survivor_len, 0);
        assert_eq!(observation.minor_gcs, 0);
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease.with_exact_resident(|resident, mut heap| {
            let (process, _) = resident.split();
            let mut messages = 0;
            let census = process.visit_execution_roots_mut(|kind, word| {
                if kind == dreamvm_process::ProcessExecutionRootKind::InboxMessage {
                    messages += 1;
                    heap.with_term_ref(*word, |term| {
                        assert_eq!(term.tuple_arity().unwrap(), Some(arity));
                        for index in 0..arity {
                            assert_eq!(
                                term.with_tuple_element(index, |field| field.as_small())
                                    .unwrap(),
                                Some(Some(73))
                            );
                        }
                    })
                    .unwrap();
                }
            });
            census.retain_selected();
            assert_eq!(messages, 1);
        });
        lease.restore_origin().unwrap();
    }
}

#[cfg(feature = "beam")]
#[test]
fn rust_host_received_off_heap_binary_triggers_collection_after_consumption() {
    struct Host(Arc<AtomicUsize>);
    impl dreamvm_rust_process::RustProcess for Host {
        fn handle_message_owned(&mut self, message: OwnedTerm) {
            let (_, bytes) =
                dreamvm_nif::OwnedDecodeSession::<dreamvm_nif::Bytes>::drive(message, 256).unwrap();
            assert_eq!(bytes.as_slice(), vec![0x5a; 512 * 1024].as_slice());
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let mut kernel = claimed_kernel();
    let seen = Arc::new(AtomicUsize::new(0));
    let pid = kernel
        .admit_root_rust_host(
            Host(seen.clone()),
            RootRustHostConfig::new(
                SpawnOpts {
                    min_heap_size: Some(65536),
                    message_queue_data_off_heap: Some(true),
                    ..SpawnOpts::default()
                },
                "binary-credit-pressure",
            ),
        )
        .unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![
            0x5a;
            512 * 1024
        ]))?;
        builder.select_result(binary)
    })
    .unwrap();
    let (message, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        kernel.state.term_domain_lease(),
        plan,
        |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    let route = kernel
        .state
        .prepare_resident_delivery_route(&pid)
        .unwrap()
        .unwrap();
    let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message)
        .into_local_message(
            false,
            dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
        );
    let delivery = route
        .prepare_user_message_recover(message)
        .unwrap_or_else(|_| panic!("the binary arrival retains its owner"));
    assert!(
        kernel
            .with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            })
            .unwrap()
    );
    assert!(matches!(
        kernel.drain_selected_resident_staging(&pid, None),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    let before = kernel.gc_accounting.totals();
    for _ in 0..16 {
        let (_, exits, _) = kernel.drive_rust_host_with(&pid, |_, _, _| {});
        assert!(exits.is_empty());
        if seen.load(Ordering::SeqCst) == 1 {
            break;
        }
    }
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    assert_eq!(
        kernel.gc_accounting.totals().0,
        before.0 + 1,
        "consumed off-heap binary credit must trigger collection below the large young threshold"
    );
    let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
    lease.with_exact_resident(|process, heap| {
        assert_eq!(process.process().inbox.message_len(), 0);
        assert_eq!(heap.observation().bin_vheap, 0);
        assert!(heap.collect_live_binary_process_info().is_empty());
    });
    lease.restore_origin().unwrap();
}

#[cfg(feature = "beam")]
#[test]
fn rust_host_outbound_build_preserves_resident_heap_and_reuses_empty_scratch() {
    struct OpaqueHost;
    impl dreamvm_rust_process::RustProcess for OpaqueHost {
        fn handle_message_owned(&mut self, _: OwnedTerm) {}
    }

    let spawn_defaults = Arc::new(SpawnDefaultsStore::new());
    let atom_table = Arc::new(AtomTable::default());
    let state = ProcessState::new_with_runtime_limits(
        Arc::clone(&atom_table),
        Arc::clone(&spawn_defaults),
        Arc::new(PendingWorkDefaultsStore::with_limits(
            PendingWorkLimits::new(),
        )),
        ProcessLimit::default(),
    );
    let mut kernel = ProcessKernel::from_state(atom_table, state, 0);
    kernel
        .claim_resident_home()
        .expect("the test owns its final Home");
    let vm = Arc::new(
        dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
            spawn_defaults,
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            kernel.state.identity_domain().clone(),
        )
        .expect("qualified original test VM clock"),
    );
    kernel.set_vm_registries(Arc::clone(&vm));
    let pid = kernel
        .admit_root_rust_host(
            OpaqueHost,
            RootRustHostConfig::new(SpawnOpts::default(), "detach-accounting"),
        )
        .expect("test host admission");
    let (directory, key) = kernel.host_attachments.active_identity(&pid).unwrap();

    let heap_state = |obs: &dreamvm_process::ProcessHeapObservation| {
        (
            obs.allocated_backing_bytes,
            obs.heap_size,
            obs.total_heap_size,
            obs.live_words,
            obs.heap_bytes,
            obs.minor_gcs,
            obs.fullsweep_after,
            obs.min_bin_vheap_size,
        )
    };
    let before = kernel
        .residents
        .process_heap_observation(&pid)
        .unwrap()
        .unwrap();
    for value in 0..3 {
        let preflight = match kernel.prepare_rust_host_selected_send_preflight_for(
            &pid,
            crate::task::PendingResidentSendTarget::Pid(pid.clone()),
            crate::host_attachment::RustHostEffectPurpose::Live,
        ) {
            RustHostResidentSendPreflightOutcome::Ready(preflight) => preflight,
            _ => panic!("the admitted host retains its route"),
        };
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(value)?;
            let bytes = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![7; 2048]))?;
            let result = builder.tuple(&[value, bytes])?;
            builder.select_result(result)
        })
        .unwrap();
        let pending = crate::host_attachment::PendingSelectedRustHostSend::from_state_for(
            crate::host_attachment::RustHostEffectPurpose::Live,
            crate::host_attachment::PendingSelectedRustHostSendState::Build {
                preflight,
                owned: Vec::new(),
                plan,
                retirement_incident: false,
            },
        );
        let mut pending =
            match kernel.prepare_rust_host_selected_send_source(&pid, directory, key, pending) {
                RustHostSendSourceSettlement::PhaseAdvanced(pending) => pending,
                _ => panic!("the source-free build produces one owned phase"),
            };
        let mut ready = false;
        for _ in 0..128 {
            match kernel.prepare_rust_host_selected_send_source(&pid, directory, key, pending) {
                RustHostSendSourceSettlement::Ready(prepared) => {
                    // This control prepares without publishing. Cancel both
                    // the prepared source and its retained local-copy session
                    // before starting the next independent send.
                    let pending =
                        crate::host_attachment::PendingSelectedRustHostSend::from_state_for(
                            crate::host_attachment::RustHostEffectPurpose::Live,
                            crate::host_attachment::PendingSelectedRustHostSendState::Prepared(
                                prepared,
                            ),
                        );
                    let request = pending.detach_request();
                    assert!(pending.retire_with_incident().is_none());
                    if let Some(request) = request {
                        let session = kernel
                            .with_resident_mut(&pid, |process| {
                                process
                                    .take_resident_send_source_detach(request)
                                    .expect("the prepared local copy retains its exact session")
                            })
                            .unwrap();
                        assert!(retire_selected_send_values(session).is_none());
                    }
                    ready = true;
                    break;
                }
                RustHostSendSourceSettlement::PhaseAdvanced(restored)
                | RustHostSendSourceSettlement::Retry(restored) => pending = restored,
                _ => panic!("the admitted owned source finishes final send preparation"),
            }
        }
        assert!(
            ready,
            "outbound build iteration {value} does not finish source preparation"
        );
        assert_eq!(
            heap_state(
                &kernel
                    .residents
                    .process_heap_observation(&pid)
                    .unwrap()
                    .unwrap()
            ),
            heap_state(&before)
        );
        let scratch = kernel
            .scratch_build_heap
            .as_ref()
            .expect("bounded scratch remains cached")
            .observation();
        assert_eq!(
            (
                scratch.young_len,
                scratch.old_len,
                scratch.cold_allocation_words,
                scratch.bin_vheap
            ),
            (0, 0, 0, 0)
        );
    }
}
