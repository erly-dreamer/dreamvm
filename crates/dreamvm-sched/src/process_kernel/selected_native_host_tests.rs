use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_fiber::{FiberBuild, FiberFuture, selected_normal_completion};
use dreamvm_nif::{Encode, EncodeContext};
use dreamvm_process::{InboxLiteralMessageCarrier, ProcessExecutionRootKind, SpawnOpts};
use dreamvm_term::{
    BuiltTerm, OwnedTermVisitEvent, OwnedTermVisitor, PreparedTermBuildPlan, RegionSetListItem,
    RegionSetListVisit, RegionSetTermBuildRejection, TermBuildRootMap,
};

use super::*;

struct IdleHost(DreamPid);

impl dreamvm_rust_process::DriveRustProcess for IdleHost {
    fn pid(&self) -> &DreamPid {
        &self.0
    }

    fn type_name(&self) -> &'static str {
        "selected-native-host-send-test"
    }

    fn drive(
        &mut self,
        _: &mut dreamvm_process::ResidentOps<'_, '_>,
    ) -> dreamvm_rust_process::DriveOutcome {
        unreachable!("this test drives the host operation, not its callback")
    }

    fn has_pending_selected_message(&self) -> bool {
        false
    }

    fn exit_owned(&mut self, _: OwnedTerm) -> dreamvm_rust_process::ExitDisposition {
        dreamvm_rust_process::ExitDisposition::Immediate
    }

    fn is_closed(&self) -> bool {
        false
    }
}

struct RetryOnce {
    attempts: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
}

impl Encode for RetryOnce {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        context.signed(57)
    }
}

impl Drop for RetryOnce {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn drive_host_source(kernel: &mut ProcessKernel) {
    for _ in 0..4 {
        if kernel.pending_selected_off_vm_send.is_none() {
            return;
        }
        assert!(kernel.drive_selected_off_vm_send());
    }
    assert!(
        kernel.pending_selected_off_vm_send.is_none(),
        "one bounded retry and three owner stages settle the host source"
    );
}

fn attach_idle_host(
    kernel: &mut ProcessKernel,
    pid: &DreamPid,
) -> dreamvm_process::DirectoryGeneration {
    let generation = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(pid)
        .expect("the host has a live directory generation");
    let prepared = kernel
        .host_attachments
        .prepare_active(Box::new(IdleHost(pid.clone())), generation)
        .expect("the host attachment has capacity");
    let key = kernel.host_attachments.install_prepared_active(prepared);
    let mut lease = kernel
        .residents
        .lease_pid(pid)
        .expect("the Store remains coherent")
        .expect("the host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();
    generation
}

fn attached_alias_signal_state(
    kernel: &mut ProcessKernel,
    pid: &DreamPid,
) -> (usize, usize, usize, usize, usize) {
    kernel
        .with_resident_mut(pid, |process| {
            let message_count = process.inbox.message_len();
            let signal_count = process.inbox.signal_len();
            let queued_carriers = process.literal_area_fragment_span_counts().0;
            let mbuf_words = process.inbox.effective_mbuf_words();
            let mut attached_words = None;
            let _ = process
                .visit_execution_roots_with_message_trace_pairs_and_literal_message_carriers_mut(
                    |_, _| {},
                    |_, _, _, _, _, _, _| {},
                    |carrier| {
                        if let InboxLiteralMessageCarrier::AliasSignal {
                            fragment_span,
                            fragment_words,
                            ..
                        } = carrier
                        {
                            assert!(fragment_span.is_some(), "the alias owns its original span");
                            assert!(attached_words.replace(*fragment_words as usize).is_none());
                        }
                    },
                );
            (
                message_count,
                signal_count,
                queued_carriers,
                mbuf_words,
                attached_words.expect("the alias signal retains a physical fragment"),
            )
        })
        .expect("the receiver remains resident")
}

fn native_host_heap_observation(
    kernel: &mut ProcessKernel,
    pid: &DreamPid,
) -> dreamvm_gc::ProcessHeapObservation {
    let mut lease = kernel.residents.lease_pid(pid).unwrap().unwrap();
    let observation =
        lease.with_native_selected_action_gc_scope(|_, heap, _, _| heap.observation());
    lease.restore_origin().unwrap();
    observation.expect("the native host retains its exact heap scope")
}

fn take_native_fiber_message_bounded(
    kernel: &mut ProcessKernel,
    pid: &DreamPid,
) -> dreamvm_process::ResidentNativeMailboxTakeOutcome<Option<OwnedTerm>> {
    let mut work_performed = 0;
    for attempt in 0..64 {
        let step = kernel.take_selected_native_fiber_message(pid);
        work_performed += step.work_performed;
        match step.result {
            Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending) if attempt < 63 => {}
            result => {
                return dreamvm_process::ResidentNativeMailboxTakeOutcome {
                    work_performed,
                    result,
                };
            }
        }
    }
    unreachable!("the final bounded take returns its original outcome")
}

#[derive(Default)]
struct ReplyShape(Vec<&'static str>);

impl OwnedTermVisitor for ReplyShape {
    type Error = ();

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let label = match event {
            OwnedTermVisitEvent::BeginTuple { arity: 2 } => "tuple",
            OwnedTermVisitEvent::Atom(atom) if atom.as_str() == "native_reply_tag" => "tag",
            OwnedTermVisitEvent::Small(83) => "value",
            OwnedTermVisitEvent::End => "end",
            _ => return Err(()),
        };
        self.0.push(label);
        Ok(())
    }
}

#[test]
fn selected_native_host_send_retries_then_reply_delivers_to_real_resident() {
    let mut kernel = ProcessKernel::new();
    kernel
        .claim_resident_home()
        .expect("the fixture owns its Store home");
    let sender = kernel.spawn_resident(SpawnOpts::default());
    let generation = kernel
        .state()
        .pid_directory_handle()
        .directory_generation(&sender)
        .expect("the host has a live generation");
    let prepared = kernel
        .host_attachments
        .prepare_active(Box::new(IdleHost(sender.clone())), generation)
        .expect("the host attachment has capacity");
    let key = kernel.host_attachments.install_prepared_active(prepared);
    let mut lease = kernel
        .residents
        .lease_pid(&sender)
        .expect("the Store stays coherent")
        .expect("the host remains resident");
    lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
    lease.finish_parked();

    let target_fiber = FiberFuture::from_body(
        FiberBuild {
            label: "selected-native-host-send-target".to_owned(),
            stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        |_| selected_normal_completion(),
    )
    .expect("the target fiber has a stack");
    let target = kernel.spawn_fiber(target_fiber, SpawnOpts::default());
    let attempts = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    kernel.apply_host_op(HostOp::Resident {
        subject: sender.clone(),
        generation,
        op: Box::new(dreamvm_node_substrate::ResidentHostOp::SendSource {
            dest: SendDest::LocalPid(target.clone()),
            source: SelectedHostSendSource::from_typed(RetryOnce {
                attempts: Arc::clone(&attempts),
                drops: Arc::clone(&drops),
            }),
        }),
    });
    assert!(kernel.drive_selected_off_vm_send());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 0, "retry retains the source");
    drive_host_source(&mut kernel);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "publication retires one source"
    );
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(
            &target,
            crate::process_kernel::ResidentStagedDrainIntent::Service,
        ),
        crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
    ));
    let sent_step = take_native_fiber_message_bounded(&mut kernel, &target);
    assert!(sent_step.work_performed > 0);
    let sent = sent_step
        .result
        .expect("the selected mailbox detaches")
        .expect("the host send reaches the target");
    assert_eq!(sent.as_portable_small(), Some(57));

    let capability = dreamvm_messaging::ReplyTo::from_selected_parts(
        target.clone(),
        kernel.state().mint_ref(),
        OwnedTerm::portable_atom(erly_symbols::Atom::known("native_reply_tag")),
        false,
    );
    let (target_route, source) = capability
        .into_unscoped_node_reply_source(83_i64)
        .unwrap_or_else(|_| panic!("a local reply retains its source"));
    kernel.apply_host_op(HostOp::Resident {
        subject: sender,
        generation,
        op: Box::new(dreamvm_node_substrate::ResidentHostOp::ReplySource {
            target: target_route,
            source,
        }),
    });
    drive_host_source(&mut kernel);
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(
            &target,
            crate::process_kernel::ResidentStagedDrainIntent::Service,
        ),
        crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
    ));
    let reply_step = take_native_fiber_message_bounded(&mut kernel, &target);
    assert!(reply_step.work_performed > 0);
    let reply = reply_step
        .result
        .expect("the reply mailbox detaches")
        .expect("the host reply reaches the target");
    let mut shape = ReplyShape::default();
    assert!(reply.visit_consuming(&mut shape).is_ok());
    assert_eq!(shape.0, ["tuple", "tag", "value", "end"]);
}

#[test]
fn native_full_collection_retains_attached_alias_signal_without_mailbox_messages() {
    let mut kernel = ProcessKernel::new();
    kernel
        .claim_resident_home()
        .expect("the fixture owns its Store home");
    let pid = kernel.spawn_resident(SpawnOpts {
        min_heap_size: Some(16_384),
        message_queue_data_off_heap: Some(true),
        ..SpawnOpts::default()
    });
    attach_idle_host(&mut kernel, &pid);
    let alias = kernel.state().mint_ref();
    assert!(kernel.state_mut().insert_alias(alias.clone(), pid.clone()));
    let term_lease = kernel.state.term_domain_lease();
    {
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_native_selected_action_gc_scope(|process, mut heap, _, _| {
                assert_eq!(process.execution_root_counts().total(), 0);
                let filler = PreparedTermBuildPlan::build(0, |builder, _| {
                    let item = builder.small(99)?;
                    let mut list = builder.nil()?;
                    // Cross the 8,192-word backing boundary so this build
                    // materializes 16,384 words and leaves room for the
                    // later 4,096-word attached alias copy.
                    for _ in 0..4097 {
                        list = builder.cons(item, list)?;
                    }
                    builder.select_result(list)
                })
                .unwrap();
                let (unrooted, _, _, incident) = heap
                    .prepare_term_build(
                        term_lease,
                        filler,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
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
                assert!(heap.observation().young_len >= 8194);
            })
            .expect("the receiver retains its original native heap scope");
        lease.restore_origin().unwrap();
    }
    let mut source_heap = dreamvm_gc::ProcessHeap::new_in_term_domain(term_lease).unwrap();
    let payload = source_heap.with_term_scope(|mut source| {
        let graph = PreparedTermBuildPlan::build(0, |builder, _| {
            let mut list = builder.nil()?;
            for value in (0_i64..2048).rev() {
                let item = builder.small(value)?;
                list = builder.cons(item, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        let mut root = source.nil();
        source
            .prepare_term_build(
                term_lease,
                graph,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                    unreachable!()
                },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut root);
        root
    });
    source_heap.with_term_scope(|source| {
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_native_selected_action_gc_scope(|process, mut target, _, _| {
                let pending_fragment_spans = process.pending_signal_fold_fragment_span_count();
                let mut prepared = process
                    .inbox
                    .prepare_owner_local_alias_signal(
                        alias,
                        dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
                        false,
                        dreamvm_process::inbox::InboxMessageDataMode::OffHeap,
                        pending_fragment_spans,
                    )
                    .expect("the alias signal has an admitted Inbox seat");
                target
                    .with_prepared_resident_message_copy(
                        &source,
                        term_lease,
                        &[payload],
                        None,
                        |copy| {
                            let copy =
                                copy.expect("the original source graph fits the receiver tail");
                            let words = copy.fragment_words();
                            let built = copy
                                .commit_with_fragment_slot(|| {
                                    prepared
                                        .try_reserve_fragment_slot(words)
                                        .map_err(|_| RegionSetTermBuildRejection::Allocation)
                                })
                                .expect("the attached alias copy commits after reservation");
                            prepared.publish(built).unwrap_or_else(|_| {
                                panic!("the prepared alias publishes its single copied root")
                            });
                        },
                    )
                    .expect("one same-VM message copy prepares");
            })
            .expect("the alias copy retains its original receiver scope");
        lease.restore_origin().unwrap();
    });
    let before = attached_alias_signal_state(&mut kernel, &pid);
    assert_eq!(
        before.0, 0,
        "alias payloads remain signals until ordered fold"
    );
    assert_eq!(before.1, 1);
    assert_eq!(before.2, 1, "one attached alias carrier is live");
    assert_eq!(before.3, 0, "signals do not contribute to mbuf_size");
    assert!(before.4 > 0, "the alias retains physical fragment words");

    let heap_before = native_host_heap_observation(&mut kernel, &pid);
    assert!(
        !heap_before.has_collected,
        "the fixture begins before collection"
    );
    {
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .process_mut()
            .request_gc(dreamvm_process::GcRequest::Major);
        lease.restore_origin().unwrap();
    }
    let accounting_before = kernel.gc_accounting.totals();
    let reductions_before = kernel
        .with_resident(&pid, |process| process.reductions)
        .unwrap();
    kernel.collect_drained_rust_host_heaps();
    let accounting_after = kernel.gc_accounting.totals();
    let reductions_after = kernel
        .with_resident(&pid, |process| process.reductions)
        .unwrap();
    assert_eq!(accounting_after.0, accounting_before.0 + 1);
    assert!(
        accounting_after.1 > accounting_before.1,
        "dead filler is reclaimed"
    );
    assert!(
        reductions_after > reductions_before,
        "live carrier incurs GC work"
    );
    kernel.collect_drained_rust_host_heaps();
    assert_eq!(
        kernel.gc_accounting.totals(),
        accounting_after,
        "completion settles once"
    );
    assert_eq!(
        kernel.with_resident(&pid, |process| process.reductions),
        Some(reductions_after)
    );
    let heap_after = native_host_heap_observation(&mut kernel, &pid);
    assert!(
        heap_after.has_collected,
        "the requested Full collection committed"
    );
    assert_eq!(heap_after.minor_gcs, 0, "Full resets the minor count");
    let after = attached_alias_signal_state(&mut kernel, &pid);
    assert_eq!(after, before, "Full preserves the attached signal receipt");
    assert!(
        kernel.with_resident(&pid, |process| process.flags.gc_request.is_none()) == Some(true),
        "the collection request settled once"
    );

    kernel.drain_native_process_signals_with_service(&pid, true);
    assert_eq!(
        kernel.with_resident(&pid, |process| process.inbox.message_len()),
        Some(1),
        "the retained original alias signal folds into one message"
    );
    {
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_native_selected_action_gc_scope(|process, mut heap, _, _| {
                let mut message = None;
                let _ = process.visit_execution_roots_mut(|kind, slot| {
                    if kind == ProcessExecutionRootKind::InboxMessage {
                        assert!(message.replace(*slot).is_none());
                    }
                });
                heap.with_term_ref(
                    message.expect("folded message has an original root"),
                    |term| {
                        let mut expected = 0_i64;
                        let walk = term.visit_list(2049, |item| {
                            let RegionSetListItem::Element(value) = item else {
                                panic!("the original payload is a proper list");
                            };
                            assert_eq!(value.as_small(), Some(expected));
                            expected += 1;
                            true
                        });
                        assert_eq!(walk.unwrap(), RegionSetListVisit::Proper { elements: 2048 });
                        assert_eq!(expected, 2048);
                    },
                )
                .expect("the original folded root remains readable");
            })
            .expect("the folded message retains its exact receiver scope");
        lease.restore_origin().unwrap();
    }
    assert_eq!(
        kernel.with_resident(&pid, |process| process.literal_area_fragment_span_counts()),
        Some((1, 0)),
        "the folded message still owns the original fragment until retirement"
    );
    kernel.exit_process(&pid, ExitReason::Normal);
    assert!(
        kernel.with_resident(&pid, |_| ()).is_none(),
        "close retires the attached carrier"
    );
    assert!(
        kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .is_none(),
        "the retired owner has no directory generation"
    );
}

#[test]
fn native_collection_retains_unread_message_without_waiting_for_an_empty_inbox() {
    for (mode, off_heap) in [
        (dreamvm_process::GcRequest::Minor, false),
        (dreamvm_process::GcRequest::Major, false),
        (dreamvm_process::GcRequest::Minor, true),
        (dreamvm_process::GcRequest::Major, true),
    ] {
        let mut kernel = ProcessKernel::new();
        kernel.claim_resident_home().unwrap();
        let pid = kernel.spawn_resident(SpawnOpts {
            message_queue_data_off_heap: Some(off_heap),
            ..SpawnOpts::default()
        });
        attach_idle_host(&mut kernel, &pid);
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
        lease
            .with_native_selected_action_gc_scope(|process, mut heap, _, _| {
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
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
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
                if off_heap && mode == dreamvm_process::GcRequest::Major {
                    // The unread tuple exceeds this cap, but is exclusively
                    // mailbox-owned and must be excluded by the same GC.
                    process.flags.max_heap_size = Some(800);
                    process.flags.max_heap_size_kill = true;
                    process.flags.max_heap_size_error_logger = false;
                }
                process.request_gc(mode);
            })
            .unwrap();
        lease.restore_origin().unwrap();
        let source_observation = native_host_heap_observation(&mut kernel, &pid);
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
        let observation = native_host_heap_observation(&mut kernel, &pid);
        assert!(observation.has_collected);
        // The canonical sizing rule selects Full when both Old capacity and
        // the mature prefix are empty, including for an explicit Minor request.
        assert_eq!(source_observation.old_limit, 0);
        assert_eq!(source_observation.young_survivor_len, 0);
        assert_eq!(
            observation.minor_gcs, 0,
            "mode={mode:?} off_heap={off_heap} source={source_observation:?} after={observation:?}"
        );
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_native_selected_action_gc_scope(|process, mut heap, _, _| {
                let mut messages = 0;
                let census = process.visit_execution_roots_mut(|kind, word| {
                    if kind == ProcessExecutionRootKind::InboxMessage {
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
            })
            .unwrap();
        lease.restore_origin().unwrap();
    }
}

#[test]
fn native_deferred_collection_keeps_new_arrivals_outside_its_frozen_mailbox_range() {
    let mut kernel = ProcessKernel::new();
    kernel.claim_resident_home().unwrap();
    let pid = kernel.spawn_resident(SpawnOpts {
        message_queue_data_off_heap: Some(true),
        ..SpawnOpts::default()
    });
    attach_idle_host(&mut kernel, &pid);
    {
        let state = &kernel.state;
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        let holder = native_selected_holder_root_authority(
            ResidentExecutionKind::RustHost,
            &pid,
            lease.address().directory_generation(),
            &kernel.host_attachments,
            &kernel.fibers,
        )
        .unwrap();
        let deferred = lease
            .with_native_selected_action_gc_scope(|process, mut heap, mut store, _| {
                process.request_gc(dreamvm_process::GcRequest::Major);
                let request = dreamvm_gc::ProcessRegionCollectionRequest {
                    kind: dreamvm_term::RegionSetCollectionKind::Full,
                    min_heap_size: process.flags.min_heap_size,
                    capacity: dreamvm_gc::ProcessRegionCollectionCapacity::new(1, 1, 0),
                    max_heap: dreamvm_gc::ProcessRegionMaxHeapPolicy {
                        limit: Some(0),
                        kill: false,
                        include_shared_binaries: false,
                        off_heap_mailbox: true,
                        check_minor_before_full: false,
                    },
                };
                let mut zero_roots = None;
                let outcome = heap
                    .collect_region_roots_with_admission(
                        state.term_domain_lease(),
                        dreamvm_gc::ProcessRegionCollectionAdmission::Prepare(request),
                        |admission| {
                            let (roots, zero, refresh) = admit_native_selected_process_roots(
                                process,
                                state.gc_root_authorities(),
                                store.reborrow(),
                                holder,
                                admission,
                                NativeSelectedRootOrder::MailboxPrefix,
                            )?;
                            let excluded = Some(zero.selected_mailbox_root_range());
                            zero_roots = Some(zero);
                            Ok::<_, NativeSelectedRootAdmissionFailure>((roots, refresh, excluded))
                        },
                    )
                    .unwrap_or_else(|_| panic!("the source admits its original collection"));
                match outcome {
                    dreamvm_gc::ProcessRegionCollectionOutcome::Deferred(deferred) => deferred,
                    _ => panic!("the max-heap event gate retains original marks before resumption"),
                }
            })
            .unwrap();
        lease.body_mut().pending_gc = Some(Box::new([Some(
            dreamvm_gc::ProcessRegionCollectionAdmission::Resume(deferred),
        )]));
        lease.restore_origin().unwrap();
    }
    assert!(kernel.gc_source_is_frozen(&pid));
    let route = kernel
        .state
        .prepare_resident_delivery_route(&pid)
        .unwrap()
        .unwrap();
    let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
        OwnedTerm::portable_small(42).unwrap(),
    )
    .into_local_message(
        false,
        dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
    );
    let delivery = route
        .prepare_user_message_recover(message)
        .unwrap_or_else(|_| panic!("the arrival retains its independent owner"));
    assert!(
        kernel
            .with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            })
            .unwrap()
    );
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&pid, ResidentStagedDrainIntent::Service,),
        ResidentStagedDrainOutcome::Parked
    ));
    assert_eq!(
        kernel.with_resident(&pid, |process| process.inbox.message_len()),
        Some(0)
    );
    kernel.collect_drained_rust_host_heaps();
    assert!(!kernel.gc_source_is_frozen(&pid));
    assert!(matches!(
        kernel.drain_native_selected_resident_staging(&pid, ResidentStagedDrainIntent::Service,),
        ResidentStagedDrainOutcome::Drained { .. }
    ));
    assert_eq!(
        kernel.with_resident(&pid, |process| process.inbox.message_len()),
        Some(1)
    );
}
