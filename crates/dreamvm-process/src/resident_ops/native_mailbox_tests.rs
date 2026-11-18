use core::convert::Infallible;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::inbox::{InboxMessageTokenPurpose, ResidentSeqTraceToken};
use crate::process::ProcessRareStateBox;
use dreamvm_atom_table::AtomTable;
use dreamvm_gc::{ProcessHeap, Rootset};
use dreamvm_term::{PreparedTermBuildPlan, TermBuildRootMap};

struct NeverResume;

impl dreamvm_error::MailboxResumeRecipe for NeverResume {
    fn resume_message(
        self: Box<Self>,
        _context: &mut dreamvm_error::MailboxMessageResumeContext<'_>,
    ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
        panic!("the foundation test consumes but never invokes its recipe")
    }

    fn resume_timed_out(
        self: Box<Self>,
        _context: &mut dreamvm_error::MailboxResumeContext<'_>,
    ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
        panic!("the foundation test consumes but never invokes its recipe")
    }

    fn resume_interrupted(
        self: Box<Self>,
        _context: &mut dreamvm_error::MailboxResumeContext<'_>,
    ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
        panic!("the foundation test consumes but never invokes its recipe")
    }
}

struct DropCanaryRecipe(Arc<AtomicUsize>);

impl Drop for DropCanaryRecipe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl dreamvm_error::MailboxResumeRecipe for DropCanaryRecipe {
    fn resume_message(
        self: Box<Self>,
        _context: &mut dreamvm_error::MailboxMessageResumeContext<'_>,
    ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
        panic!("an admission refusal cannot invoke its retained recipe")
    }

    fn resume_timed_out(
        self: Box<Self>,
        _context: &mut dreamvm_error::MailboxResumeContext<'_>,
    ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
        panic!("an admission refusal cannot invoke its retained recipe")
    }

    fn resume_interrupted(
        self: Box<Self>,
        _context: &mut dreamvm_error::MailboxResumeContext<'_>,
    ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
        panic!("an admission refusal cannot invoke its retained recipe")
    }
}

struct ForwardAllInetSource {
    socket: dreamvm_term::ResourceRef,
    old_owner: Pid,
}

impl dreamvm_resources::inet_control::SelectedPausedInetControlSource for ForwardAllInetSource {
    fn socket(&self) -> &dreamvm_term::ResourceRef {
        &self.socket
    }

    fn protocol(&self) -> dreamvm_resources::inet_control::SelectedInetControlProtocol {
        dreamvm_resources::inet_control::SelectedInetControlProtocol::Tcp
    }

    fn old_owner(&self) -> &Pid {
        &self.old_owner
    }

    fn prior_active(&self) -> dreamvm_resources::socket_delivery::ActiveMode {
        dreamvm_resources::socket_delivery::ActiveMode::Passive
    }

    fn classify_message(
        &self,
        _message: &dreamvm_term::RegionSetTermRef<'_>,
    ) -> Result<
        dreamvm_resources::inet_control::SelectedInetMailboxDisposition,
        dreamvm_term::RegionSetTermProjectionRejection,
    > {
        Ok(dreamvm_resources::inet_control::SelectedInetMailboxDisposition::Forward)
    }

    fn retarget(
        self: Box<Self>,
        _new_owner: Pid,
    ) -> dreamvm_resources::inet_control::SelectedInetControlResult {
        dreamvm_resources::inet_control::SelectedInetControlResult::Ok
    }

    fn finish_passive(
        self: Box<Self>,
        result: dreamvm_resources::inet_control::SelectedInetControlResult,
    ) -> dreamvm_resources::inet_control::SelectedInetControlResult {
        result
    }
}

pub(super) fn fixture_process() -> (Process, ProcessHeap, ProcessTable) {
    let table = ProcessTable::new(Arc::new(AtomTable::default()));
    let identity_domain = table.identity_domain().clone();
    let pid = identity_domain.mint_pid(71, 0).expect("fixture pid");
    let admission = Process::new_in_term_domain(
        identity_domain,
        pid,
        SpawnOpts::default(),
        table.term_domain_lease(),
    )
    .expect("fixture process allocation");
    let (process, heap) = admission.into_parts();
    (process, heap, table)
}

#[test]
fn selected_mailbox_await_moves_one_exact_root_and_commits_its_placeholder() {
    let (mut process, mut heap, table) = fixture_process();
    let proof = dreamvm_term::execution_word_proof();
    let label = proof.small(84).expect("fixture trace label");
    let domain = table.identity_domain();
    let reply_alias = domain.mint_ref([81, 0, 0]).expect("fixture reply alias");
    let monitor = domain.mint_ref([82, 0, 0]).expect("fixture monitor");
    let target = domain.mint_pid(72, 0).expect("fixture target");
    let timeout_ref = domain.mint_ref([83, 0, 0]).expect("fixture timer");
    let admission = process
        .prepare_selected_mailbox_await(
            reply_alias.clone(),
            monitor.clone(),
            target.clone(),
            Some(timeout_ref.clone()),
            Box::new(NeverResume),
        )
        .expect("the fresh process reserves one mailbox await");
    let generation = process.commit_selected_mailbox_await(admission);
    let reply = install_fiber_reply(
        &mut heap,
        table.term_domain_lease(),
        reply_alias.clone(),
        true,
    );
    publish_message(
        &mut process,
        reply,
        Some(label),
        InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
            17, 19, true, true, false, false, false, false, None,
        )),
        false,
    );

    heap.with_term_scope(|mut scope| {
        let context = ProcessTermContext::new(&mut scope);
        let prepared = {
            let (prepared, timed_out) = context
                .prepare_next_selected_mailbox_await(&mut process, generation)
                .expect("the reply candidate projects");
            assert!(!timed_out);
            prepared
        };
        assert_eq!(
            prepared,
            ResidentMailboxAwaitPreparation::Matched { watched_index: 0 }
        );
        assert_eq!(
            process
                .execution_root_counts()
                .get(crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage),
            1
        );
        let arity = context
            .with_selected_mailbox_await_message(&process, generation, |message| {
                message.tuple_arity()
            })
            .expect("the matched root remains exact")
            .expect("the matched graph projects");
        assert_eq!(arity, Some(2));
    });
    collect_process_roots(&mut process, &mut heap, table.term_domain_lease());

    let foreign = ProcessTable::new(Arc::new(AtomTable::default()));
    let mut failed_trace_retirement = None;
    heap.with_term_scope(|mut scope| {
        let context = ProcessTermContext::new(&mut scope);
        let arity = context
            .with_selected_mailbox_await_message(&process, generation, |message| {
                message.tuple_arity()
            })
            .expect("the collected matched root remains exact")
            .expect("the collected matched graph projects");
        assert_eq!(arity, Some(2));
        assert!(matches!(
            context
                .prepare_selected_mailbox_await_receive_trace(
                    &mut process,
                    foreign.term_domain_lease(),
                    generation,
                    &mut failed_trace_retirement,
                )
                .result,
            Err(ResidentMailboxAwaitReceiveTracePreparationFailure::Detach(
                _
            ))
        ));
        assert_eq!(
            process.selected_mailbox_await_status(),
            Some((generation, crate::SelectedMailboxAwaitPhase::Matched))
        );
        assert!(
            process
                .take_selected_mailbox_await_recipe(
                    generation,
                    crate::SelectedMailboxAwaitResumeEvent::Message,
                )
                .is_none(),
            "terminal selection stays closed until receive-trace preparation succeeds"
        );
    });
    if let Some(cancellation) = failed_trace_retirement {
        cancellation
            .retire()
            .expect("failed trace retires after the heap scope");
    }
    let mut trace_retirement = None;
    let receive_trace = heap.with_term_scope(|mut scope| {
        let context = ProcessTermContext::new(&mut scope);
        context
            .prepare_selected_mailbox_await_receive_trace(
                &mut process,
                table.term_domain_lease(),
                generation,
                &mut trace_retirement,
            )
            .result
            .expect("the exact receive trace detaches once")
    });
    if let Some(cancellation) = trace_retirement {
        cancellation
            .retire()
            .expect("receive trace retires after the heap scope");
    }
    assert!(receive_trace.is_some());
    let mut terminal_retirement = None;
    heap.with_term_scope(|mut scope| {
        assert!(matches!(
            ProcessTermContext::new(&mut scope)
                .prepare_selected_mailbox_await_receive_trace(
                    &mut process,
                    table.term_domain_lease(),
                    generation,
                    &mut terminal_retirement,
                )
                .result,
            Err(ResidentMailboxAwaitReceiveTracePreparationFailure::Candidate(_))
        ));
    });
    if let Some(cancellation) = terminal_retirement {
        cancellation
            .retire()
            .expect("terminal trace retires after the heap scope");
    }
    let mut roles = Vec::new();
    process.visit_execution_roots_mut(|kind, _| roles.push(kind));
    assert_eq!(
        roles
            .into_iter()
            .filter(|kind| {
                *kind == crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage
            })
            .count(),
        1
    );
    let cleanup_snapshot = process
        .selected_mailbox_await_cleanup_snapshot(generation)
        .expect("terminal preflight observes rootless cleanup identities");
    assert_eq!(cleanup_snapshot.reply_alias, reply_alias);
    assert_eq!(cleanup_snapshot.monitor, monitor);
    assert_eq!(cleanup_snapshot.target, target);
    assert_eq!(cleanup_snapshot.timeout_ref, Some(timeout_ref.clone()));

    let recipe = process
        .take_selected_mailbox_await_recipe(
            generation,
            crate::SelectedMailboxAwaitResumeEvent::Message,
        )
        .expect("the message recipe is consumed once");
    drop(recipe);
    let (cleanup, token) = process
        .commit_selected_mailbox_await_terminal(generation)
        .expect("the selected terminal remains exact");
    let (token, live_token) = token.expect("a message terminal has one token");
    commit_selected_mailbox_await_token(&mut process, token, live_token, &cleanup.monitor);
    assert_eq!(cleanup.reply_alias, reply_alias);
    assert_eq!(cleanup.target, target);
    assert_eq!(cleanup.timeout_ref, Some(timeout_ref));
    assert_eq!(
        process
            .flags
            .seq_trace_token
            .as_ref()
            .expect("terminal commit applies the exact live token")
            .label,
        label
    );
    assert_eq!(
        process
            .execution_root_counts()
            .get(crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage),
        0
    );
    assert_eq!(process.inbox.pending_message_len(), 0);
}

#[test]
fn selected_mailbox_await_down_after_timeout_commits_exact_monitor_and_token() {
    let (mut process, mut heap, table) = fixture_process();
    let proof = dreamvm_term::execution_word_proof();
    let label = proof.small(184).expect("fixture trace label");
    let domain = table.identity_domain();
    let reply_alias = domain.mint_ref([181, 0, 0]).expect("fixture reply alias");
    let monitor = domain.mint_ref([182, 0, 0]).expect("fixture monitor");
    let target = domain.mint_pid(82, 0).expect("fixture target");
    let timeout_ref = domain.mint_ref([183, 0, 0]).expect("fixture timer");
    let admission = process
        .prepare_selected_mailbox_await(
            reply_alias.clone(),
            monitor.clone(),
            target.clone(),
            Some(timeout_ref.clone()),
            Box::new(NeverResume),
        )
        .expect("the fresh process reserves one mailbox await");
    let generation = process.commit_selected_mailbox_await(admission);
    assert!(process.mark_selected_mailbox_await_timed_out(generation, &timeout_ref));

    let down = install_fiber_down(
        &mut heap,
        table.term_domain_lease(),
        monitor.clone(),
        target.clone(),
    );
    publish_monitor_down_message(
        &mut process,
        monitor.clone(),
        down,
        Some(label),
        InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
            27, 29, true, true, false, false, false, false, None,
        )),
        false,
    );

    let mut trace_retirement = None;
    let receive_trace = heap.with_term_scope(|mut scope| {
        let context = ProcessTermContext::new(&mut scope);
        let prepared = {
            let (prepared, timed_out) = context
                .prepare_next_selected_mailbox_await(&mut process, generation)
                .expect("the DOWN candidate projects after timeout");
            assert!(timed_out);
            prepared
        };
        assert_eq!(
            prepared,
            ResidentMailboxAwaitPreparation::Matched { watched_index: 1 }
        );
        assert_eq!(
            process
                .execution_root_counts()
                .get(crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage),
            1
        );
        context
            .prepare_selected_mailbox_await_receive_trace(
                &mut process,
                table.term_domain_lease(),
                generation,
                &mut trace_retirement,
            )
            .result
            .expect("the exact DOWN trace detaches once")
    });
    if let Some(cancellation) = trace_retirement {
        cancellation
            .retire()
            .expect("DOWN trace retires after the heap scope");
    }
    assert!(receive_trace.is_some());

    let recipe = process
        .take_selected_mailbox_await_recipe(
            generation,
            crate::SelectedMailboxAwaitResumeEvent::Message,
        )
        .expect("the matched DOWN wins terminal selection");
    drop(recipe);
    let (cleanup, token) = process
        .commit_selected_mailbox_await_terminal(generation)
        .expect("the matched DOWN terminal remains exact");
    let (token, live_token) = token.expect("the DOWN terminal has one token");
    commit_selected_mailbox_await_token(&mut process, token, live_token, &cleanup.monitor);

    assert_eq!(cleanup.monitor, monitor);
    assert_eq!(cleanup.target, target);
    assert_eq!(cleanup.timeout_ref, Some(timeout_ref));
    assert_eq!(
        process
            .flags
            .seq_trace_token
            .as_ref()
            .expect("the DOWN commit applies the wrapped live token")
            .label,
        label
    );
    assert_eq!(
        process
            .execution_root_counts()
            .get(crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage),
        0
    );
    assert_eq!(process.inbox.pending_message_len(), 0);
    assert_eq!(process.selected_mailbox_await_status(), None);
}

#[test]
fn selected_mailbox_await_timeout_and_cleanup_are_generation_exact() {
    let (mut process, _heap, table) = fixture_process();
    let domain = table.identity_domain();
    let reply_alias = domain.mint_ref([91, 0, 0]).expect("fixture reply alias");
    let monitor = domain.mint_ref([92, 0, 0]).expect("fixture monitor");
    let target = domain.mint_pid(73, 0).expect("fixture target");
    let timeout_ref = domain.mint_ref([93, 0, 0]).expect("fixture timer");
    let wrong_timer = domain.mint_ref([94, 0, 0]).expect("stale fixture timer");
    let admission = process
        .prepare_selected_mailbox_await(
            reply_alias.clone(),
            monitor.clone(),
            target.clone(),
            Some(timeout_ref.clone()),
            Box::new(NeverResume),
        )
        .expect("the fresh process reserves one mailbox await");
    let generation = process.commit_selected_mailbox_await(admission);
    {
        assert_eq!(
            process.selected_mailbox_await_timeout_generation(&wrong_timer),
            None
        );
        assert_eq!(
            process.selected_mailbox_await_timeout_generation(&timeout_ref),
            Some(generation)
        );
    }
    assert!(!process.mark_selected_mailbox_await_timed_out(generation, &wrong_timer));
    assert!(process.mark_selected_mailbox_await_timed_out(generation, &timeout_ref));
    assert_eq!(
        process.selected_mailbox_await_timeout_generation(&timeout_ref),
        None
    );
    let recipe = process
        .take_selected_mailbox_await_recipe(
            generation,
            crate::SelectedMailboxAwaitResumeEvent::TimedOut,
        )
        .expect("the exact timeout consumes its recipe");
    drop(recipe);
    let cleanup = process
        .take_selected_mailbox_await_cleanup(generation)
        .expect("the exact rootless terminal releases cleanup identities");
    assert_eq!(cleanup.reply_alias, reply_alias);
    assert_eq!(cleanup.monitor, monitor);
    assert_eq!(cleanup.target, target);
    assert_eq!(cleanup.timeout_ref, Some(timeout_ref));
    assert_eq!(process.selected_mailbox_await_status(), None);
    assert_eq!(
        process.selected_mailbox_await_timeout_generation(cleanup.timeout_ref.as_ref().unwrap()),
        None
    );

    let next = process
        .prepare_selected_mailbox_await(
            domain.mint_ref([95, 0, 0]).expect("next alias"),
            domain.mint_ref([96, 0, 0]).expect("next monitor"),
            domain.mint_pid(74, 0).expect("next target"),
            None,
            Box::new(NeverResume),
        )
        .expect("the retired slot admits one later generation");
    let next_generation = process.commit_selected_mailbox_await(next);
    assert!(next_generation > generation);
    assert!(!process.mark_selected_mailbox_await_timed_out(generation, &wrong_timer));
    assert_eq!(
        process.selected_mailbox_await_timeout_generation(&wrong_timer),
        None
    );
}

#[test]
fn selected_mailbox_await_empty_scan_keeps_exact_generation_and_timeout() {
    let (mut process, mut heap, table) = fixture_process();
    let domain = table.identity_domain();
    let timeout = domain.mint_ref([301, 0, 0]).unwrap();
    let admission = process
        .prepare_selected_mailbox_await(
            domain.mint_ref([302, 0, 0]).unwrap(),
            domain.mint_ref([303, 0, 0]).unwrap(),
            domain.mint_pid(304, 0).unwrap(),
            Some(timeout.clone()),
            Box::new(NeverResume),
        )
        .unwrap();
    let generation = process.commit_selected_mailbox_await(admission);
    let stale = core::num::NonZeroU64::new(generation.get() + 1).unwrap();
    heap.with_term_scope(|mut scope| {
        let context = ProcessTermContext::new(&mut scope);
        assert!(matches!(
            context.prepare_next_selected_mailbox_await(&mut process, stale),
            Err(ResidentMailboxAwaitPreparationFailure::Candidate(
                crate::ResidentReceiveCandidateRejection::Stale,
            ))
        ));
        assert_eq!(
            context
                .prepare_next_selected_mailbox_await(&mut process, generation)
                .unwrap(),
            (ResidentMailboxAwaitPreparation::Empty, false),
        );
        assert!(process.mark_selected_mailbox_await_timed_out(generation, &timeout));
        assert_eq!(
            context
                .prepare_next_selected_mailbox_await(&mut process, generation)
                .unwrap(),
            (ResidentMailboxAwaitPreparation::Empty, true),
        );
        drop(
            process
                .take_selected_mailbox_await_recipe(
                    generation,
                    crate::SelectedMailboxAwaitResumeEvent::TimedOut,
                )
                .unwrap(),
        );
        assert!(matches!(
            context.prepare_next_selected_mailbox_await(&mut process, generation),
            Err(ResidentMailboxAwaitPreparationFailure::Candidate(
                crate::ResidentReceiveCandidateRejection::Stale,
            ))
        ));
    });
}

#[test]
fn selected_mailbox_await_admission_refusal_returns_the_exact_recipe() {
    let (mut process, _heap, table) = fixture_process();
    let domain = table.identity_domain();
    let admission = process
        .prepare_selected_mailbox_await(
            domain.mint_ref([101, 0, 0]).expect("installed alias"),
            domain.mint_ref([102, 0, 0]).expect("installed monitor"),
            domain.mint_pid(75, 0).expect("installed target"),
            None,
            Box::new(NeverResume),
        )
        .expect("the first mailbox await is admitted");
    let generation = process.commit_selected_mailbox_await(admission);

    let dropped = Arc::new(AtomicUsize::new(0));
    let failure = match process.prepare_selected_mailbox_await(
        domain.mint_ref([103, 0, 0]).expect("retry alias"),
        domain.mint_ref([104, 0, 0]).expect("retry monitor"),
        domain.mint_pid(76, 0).expect("retry target"),
        None,
        Box::new(DropCanaryRecipe(Arc::clone(&dropped))),
    ) {
        Ok(_) => panic!("the occupied slot cannot admit a second mailbox await"),
        Err(failure) => failure,
    };
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    let (reason, recipe) = failure.into_parts();
    assert!(matches!(
        reason,
        crate::SelectedMailboxAwaitAdmissionFailureReason::Busy
    ));
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    assert_eq!(
        process.selected_mailbox_await_status(),
        Some((generation, crate::SelectedMailboxAwaitPhase::Scanning))
    );
    drop(recipe);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn selected_exact_current_mailbox_observations_follow_the_binding() {
    let (mut process, _heap, mut table) = fixture_process();
    let current = process.pid.clone();
    let domain = table.identity_domain().clone();
    let peer = domain
        .mint_pid(current.id() + 1, current.serial())
        .expect("peer pid");
    let (mut peer_process, _peer_heap) = Process::new_in_term_domain(
        domain.clone(),
        peer.clone(),
        SpawnOpts::default(),
        table.term_domain_lease(),
    )
    .expect("peer process")
    .into_parts();
    let current_key = table.local_pid_key(&current).expect("current resident key");
    let payload = dreamvm_term::execution_word_proof()
        .small(17)
        .expect("fixture payload");
    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    process.push_signal(Signal::link(peer.clone()));

    let lender = CurrentResident::new(&current, &current_key, &domain, &mut process);
    let callbacks = super::tests::table_callbacks();
    super::tests::with_detached_lender(&mut table, &callbacks, lender, |ops| {
        assert!(ops.exact_current_has_pending_signal());
        assert!(ops.exact_current_has_unscanned_message());
    });
    let peer_key = table.local_pid_key(&peer).expect("peer resident key");
    let peer_lender = CurrentResident::new(&peer, &peer_key, &domain, &mut peer_process);
    super::tests::with_detached_lender(&mut table, &callbacks, peer_lender, |ops| {
        assert!(!ops.exact_current_has_pending_signal());
        assert!(!ops.exact_current_has_unscanned_message());
    });
    ResidentOps::with_callbacks(&mut table, &callbacks, None, |ops| {
        assert!(!ops.exact_current_has_pending_signal());
        assert!(!ops.exact_current_has_unscanned_message());
        let mut target = payload;
        assert!(matches!(
            ops.install_exact_current_receive_candidate(&mut target),
            Err(crate::ResidentReceiveCandidateRejection::Stale)
        ));
        assert!(ops.reserve_exact_current_recv_marker().is_none());
    });
}

fn install_plan(
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    plan: PreparedTermBuildPlan,
) -> ExecutionWord {
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                        .expect("empty fixture root map"),
                    |atom| {
                        Ok::<AtomIndex, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom))
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .expect("fixture build preparation")
                .build()
        })
        .expect("fixture build");
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

fn install_plan_with_process_roots(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    plan: PreparedTermBuildPlan,
) -> ExecutionWord {
    let root_count = process.execution_root_counts().total();
    let root_map = TermBuildRootMap::from_complete_inventory_ordinals(root_count, Box::new([]))
        .expect("complete fixture root map");
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    root_map,
                    |atom| {
                        Ok::<AtomIndex, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom))
                    },
                    |admission| {
                        let mut roots = Rootset::with_capacity(root_count);
                        let mut rejection = None;
                        let authority = process.visit_execution_roots_mut(|_, slot| {
                            if rejection.is_none() {
                                if let Err(error) = admission.admit(*slot) {
                                    rejection = Some(error);
                                } else {
                                    roots.push(slot);
                                }
                            }
                        });
                        authority.retain_selected();
                        if let Some(error) = rejection {
                            return Err(error);
                        }
                        Ok(roots)
                    },
                )
                .expect("fixture build preparation with complete process roots")
                .build()
        })
        .expect("fixture build with complete process roots");
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

fn install_repeated_value_dictionary(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    value: ExecutionWord,
    entries: usize,
) {
    const SLOTS: usize = 8;
    process
        .prepare_native_process_dictionary()
        .expect("native dictionary custody is preadmitted");
    let proof = dreamvm_term::execution_word_proof();
    let mut buckets_by_key = Vec::new();
    buckets_by_key
        .try_reserve_exact(entries)
        .expect("the fixture reserves its key routing scratch");
    let mut bucket_counts = [0usize; SLOTS];
    heap.with_term_scope(|mut scope| {
        for key in 0..entries {
            let key_word = proof.small(key as i64).expect("fixture key is immediate");
            let hash = scope
                .process_dictionary_key_hash(key_word)
                .expect("fixture key hashing");
            let bucket = dreamvm_term::ResidentProcessDictionary::index_for_slots(SLOTS, hash)
                .expect("fixture bucket extent");
            buckets_by_key.push(bucket);
            bucket_counts[bucket] += 1;
        }
    });
    let changed_buckets = (0..SLOTS).collect::<Vec<_>>();
    let mut candidate = process
        .native_process_dictionary_mut()
        .expect("native dictionary owner remains installed")
        .prepare_candidate(proof.nil(), SLOTS, entries, &changed_buckets)
        .expect("fixture bucket capacity");

    let mut source_ordinal = None;
    let mut ordinal = 0usize;
    process
        .visit_execution_roots_mut(|_, root| {
            if source_ordinal.is_none() && *root == value {
                source_ordinal = Some(ordinal);
            }
            ordinal += 1;
        })
        .retain_selected();
    let source_ordinal = source_ordinal.expect("the dictionary value is already a process root");
    let root_count = process.execution_root_counts().total();

    let plan = dreamvm_term::PreparedTermBuildCohortPlan::build(1, move |builder, roots| {
        let value = builder.existing(
            roots
                .get(0)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let mut entries_by_bucket = Vec::new();
        entries_by_bucket
            .try_reserve_exact(SLOTS)
            .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
        entries_by_bucket.resize_with(SLOTS, Vec::new);
        for (bucket, count) in entries_by_bucket.iter_mut().zip(bucket_counts) {
            bucket
                .try_reserve_exact(count)
                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
        }
        for (key, bucket) in buckets_by_key.into_iter().enumerate() {
            let key = builder.small(key as i64)?;
            let tuple = builder.tuple(&[key, value])?;
            entries_by_bucket[bucket].push(tuple);
        }
        let mut outputs = Vec::new();
        outputs
            .try_reserve_exact(SLOTS)
            .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
        for mut bucket in entries_by_bucket {
            let root = match bucket.len() {
                0 => builder.nil()?,
                1 => bucket.pop().expect("one fixture dictionary entry"),
                _ => {
                    let mut list = builder.nil()?;
                    while let Some(tuple) = bucket.pop() {
                        list = builder.cons(tuple, list)?;
                    }
                    list
                }
            };
            outputs.push(root);
        }
        builder.select_cohort_results(&outputs)
    })
    .expect("fixture cohort plan")
    .into_transaction_plan();
    let root_map =
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([source_ordinal]))
            .expect("fixture source maps to one complete process root");
    let commit = heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                lease,
                plan,
                root_map,
                |atom| Ok::<AtomIndex, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
                |admission| {
                    let mut roots = Rootset::with_capacity(root_count);
                    let mut rejection = None;
                    let census = process.visit_execution_roots_mut(|_, root| {
                        if rejection.is_none() {
                            if let Err(error) = admission.admit(*root) {
                                rejection = Some(error);
                            } else {
                                roots.push(root);
                            }
                        }
                    });
                    census.retain_selected();
                    if let Some(error) = rejection {
                        return Err(error);
                    }
                    Ok(roots)
                },
            )
            .expect("fixture term-build admission")
            .build()
            .expect("fixture dictionary graph build")
    });
    let (built, _, _, incident) = commit.into_parts();
    assert!(!incident);
    assert_eq!(built.cohort_len(), Some(SLOTS));
    heap.with_term_scope(|scope| {
        let mut outputs = built
            .into_cohort()
            .expect("fixture produces ordered bucket roots")
            .into_values();
        for bucket in 0..candidate.changed_bucket_count() {
            let mut root = scope.nil();
            outputs
                .next()
                .expect("fixture produces each bucket")
                .publish_into(&mut root);
            candidate
                .publish_changed_root(bucket, root)
                .expect("fixture bucket publication seat");
        }
        assert!(outputs.next().is_none());
        let dictionary = process
            .native_process_dictionary_mut()
            .expect("native dictionary owner remains installed");
        candidate
            .ready_for(dictionary)
            .expect("fixture owner is current");
        candidate.commit(dictionary).expect("fixture bucket commit");
    });
}

fn install_compound(heap: &mut ProcessHeap, lease: &SchedulerTermLease) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(73)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .expect("fixture build plan");
    install_plan(heap, lease, plan)
}

fn install_fiber_reply(
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    reference: DreamRef,
    alias_tag: bool,
) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let reference = builder.reference(reference)?;
        let tag = if alias_tag {
            let alias = builder.atom(erly_symbols::Atom::known("alias"))?;
            builder.cons(alias, reference)?
        } else {
            reference
        };
        let body = builder.small(79)?;
        let tuple = builder.tuple(&[tag, body])?;
        builder.select_result(tuple)
    })
    .expect("fiber reply plan");
    install_plan(heap, lease, plan)
}

fn install_fiber_reply_with_process_roots(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    reference: DreamRef,
    alias_tag: bool,
) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let reference = builder.reference(reference)?;
        let tag = if alias_tag {
            let alias = builder.atom(erly_symbols::Atom::known("alias"))?;
            builder.cons(alias, reference)?
        } else {
            reference
        };
        let body = builder.small(79)?;
        let tuple = builder.tuple(&[tag, body])?;
        builder.select_result(tuple)
    })
    .expect("fiber reply plan");
    install_plan_with_process_roots(process, heap, lease, plan)
}

fn install_non_gen_call_ref_tuple(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    reference: DreamRef,
) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let tag = builder.atom(erly_symbols::Atom::known("other"))?;
        let reference = builder.reference(reference)?;
        let body = builder.small(37)?;
        let tuple = builder.tuple(&[tag, reference, body])?;
        builder.select_result(tuple)
    })
    .expect("non-gen-call tuple plan");
    install_plan_with_process_roots(process, heap, lease, plan)
}

fn install_fiber_down(
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    reference: DreamRef,
    object: Pid,
) -> ExecutionWord {
    install_plan(heap, lease, fiber_down_plan(reference, object))
}

fn fiber_down_plan(reference: DreamRef, object: Pid) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let down = builder.atom(erly_symbols::Atom::known("DOWN"))?;
        let reference = builder.reference(reference)?;
        let process = builder.atom(erly_symbols::Atom::known("process"))?;
        let object = builder.pid(object)?;
        let reason = builder.atom(erly_symbols::Atom::known("normal"))?;
        let tuple = builder.tuple(&[down, reference, process, object, reason])?;
        builder.select_result(tuple)
    })
    .expect("fiber DOWN plan")
}

fn publish_message(
    process: &mut Process,
    payload: ExecutionWord,
    label: Option<ExecutionWord>,
    token: InboxMessageTokenPurpose,
    priority: bool,
) {
    let root_count = 1 + usize::from(label.is_some());
    let reservation = process
        .inbox
        .reserve_message_insertion(token, priority, root_count)
        .expect("fixture mailbox slot");
    let mut roots = Vec::new();
    roots.try_reserve_exact(root_count).expect("fixture roots");
    roots.push(payload);
    if let Some(label) = label {
        roots.push(label);
    }
    process
        .inbox
        .publish_reserved_messages(reservation, roots.into_boxed_slice());
}

fn publish_monitor_down_message(
    process: &mut Process,
    monitor: DreamRef,
    payload: ExecutionWord,
    label: Option<ExecutionWord>,
    token: InboxMessageTokenPurpose,
    priority: bool,
) {
    let root_count = 1 + usize::from(label.is_some());
    let reservation = process
        .inbox
        .reserve_monitor_down_message_insertion(monitor, token, priority, root_count)
        .expect("fixture monitor DOWN slot");
    let mut roots = Vec::new();
    roots.try_reserve_exact(root_count).expect("fixture roots");
    roots.push(payload);
    if let Some(label) = label {
        roots.push(label);
    }
    process
        .inbox
        .publish_reserved_messages(reservation, roots.into_boxed_slice());
}

#[test]
fn selected_inet_forward_proof_is_public_and_commits_only_at_the_terminal() {
    let proof = dreamvm_term::execution_word_proof();
    let payload = proof.small(29).expect("fixture inet payload");
    let (mut process, mut heap, table) = fixture_process();
    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let before = process.inbox.resident_root_counts();
    let source = ForwardAllInetSource {
        socket: dreamvm_resources::Resource::new_unregistered(()).as_resource_ref(),
        old_owner: process.pid.clone(),
    };

    let mut retirement = None;
    let prepared = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope).prepare_next_exact_resident_inet_control_message(
            &mut process,
            table.term_domain_lease(),
            &source,
            table.identity_domain(),
            &mut retirement,
        )
    });
    if let Some(cancellation) = retirement {
        cancellation
            .retire()
            .expect("inet preparation retires after the heap scope");
    }
    let ResidentInetControlMailboxPreparation::Forward {
        removal,
        message,
        trace,
        saw_tcp_closed,
    } = prepared.result.expect("fixture inet message is valid")
    else {
        panic!("fixture inet message must prepare one forward")
    };
    let removal: crate::PreparedResidentInetControlForward = removal;
    assert_eq!(process.inbox.resident_root_counts(), before);
    assert!(process.inbox.has_unscanned_message());
    assert!(trace.is_none());
    assert!(!saw_tcp_closed);
    drop(message);

    commit_prepared_resident_receive_payload_from(&mut process, removal.removal);
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
    assert!(!process.inbox.has_unscanned_message());
}

fn take(
    process: &mut Process,
    heap: &mut ProcessHeap,
    table: &ProcessTable,
) -> Result<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>, ResidentNativeMailboxTakeFailure>
{
    loop {
        match take_step(process, heap, table.term_domain_lease()) {
            Err(ResidentNativeMailboxTakeFailure::Pending) => {}
            terminal => return terminal,
        }
    }
}

fn take_step(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
) -> Result<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>, ResidentNativeMailboxTakeFailure>
{
    take_step_with_work(process, heap, lease).result
}

fn cancel_native_detach_for_test(
    process: &mut Process,
    request: ResidentNativeMailboxDetachRequest,
) -> bool {
    let Some(retirement) = process.cancel_resident_native_mailbox_detach(request) else {
        return false;
    };
    retirement
        .retire()
        .expect("test detach cancellation retires after the process borrow");
    true
}

fn take_until_terminal_with_work(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
) -> ResidentNativeMailboxTakeOutcome<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>> {
    let mut work_performed = 0usize;
    loop {
        let step = take_step_with_work(process, heap, lease);
        work_performed = work_performed.saturating_add(step.work_performed);
        match step.result {
            Err(ResidentNativeMailboxTakeFailure::Pending) => {}
            result => {
                return ResidentNativeMailboxTakeOutcome {
                    work_performed,
                    result,
                };
            }
        }
    }
}

fn take_step_with_work(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
) -> ResidentNativeMailboxTakeOutcome<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>> {
    let mut retirement = None;
    let step = heap.with_term_scope(|mut scope| {
        let context = ProcessTermContext::new(&mut scope);
        let step = take_native_mailbox_message_owned_from(
            process,
            &context,
            lease,
            NativeMailboxTakeMode::Any,
            1,
            &mut retirement,
        );
        ResidentNativeMailboxTakeOutcome {
            work_performed: step.work_performed,
            result: step.result.map(|message| {
                message.map(|taken| match taken {
                    NativeMailboxTaken::Message(message, token, _, _) => (message, token),
                    NativeMailboxTaken::Metadata(_) => {
                        unreachable!("ordinary take selects a message")
                    }
                })
            }),
        }
    });
    if let Some(retirement) = retirement
        && let Err(payload) = retirement.retire()
    {
        std::panic::resume_unwind(payload);
    }
    step
}

fn take_refs_step(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    refs: &[DreamRef],
) -> Result<Option<ResidentNativeOwnedMatch>, ResidentNativeMailboxTakeFailure> {
    take_refs_step_with_work(process, heap, lease, refs).result
}

fn take_refs_step_with_work(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    refs: &[DreamRef],
) -> ResidentNativeMailboxTakeOutcome<Option<ResidentNativeOwnedMatch>> {
    let mut retirement = None;
    let step = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope).take_native_mailbox_matching_owned_with_kind(
            process,
            lease,
            refs,
            1,
            &mut retirement,
        )
    });
    if let Some(retirement) = retirement
        && let Err(payload) = retirement.retire()
    {
        std::panic::resume_unwind(payload);
    }
    step
}

fn take_request_refs_step(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    refs: &[DreamRef],
) -> Result<Option<ResidentNativeOwnedMatch>, ResidentNativeMailboxTakeFailure> {
    let mut retirement = None;
    let result = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope)
            .take_native_request_matching_owned_with_kind(process, lease, refs, 1, &mut retirement)
            .result
    });
    if let Some(retirement) = retirement
        && let Err(payload) = retirement.retire()
    {
        std::panic::resume_unwind(payload);
    }
    result
}

fn collect_process_roots(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
) {
    let root_count = process.execution_root_counts().total();
    let min_heap_size = process.flags.min_heap_size;
    heap.with_term_scope(|mut scope| {
        scope
            .collect_with_region_root_inventory_and_min_heap_size(
                lease,
                dreamvm_term::RegionSetCollectionKind::Full,
                min_heap_size,
                |admission| {
                    let mut roots = Rootset::with_capacity(root_count);
                    let mut rejection = None;
                    let authority = process.visit_execution_roots_mut(|_, slot| {
                        if rejection.is_none() {
                            if let Err(error) = admission.admit(*slot) {
                                rejection = Some(error);
                            } else {
                                roots.push(slot);
                            }
                        }
                    });
                    authority.retain_selected();
                    if let Some(rejection) = rejection {
                        return Err(rejection);
                    }
                    Ok((roots, dreamvm_gc::ProcessRegionPostCollection::none()))
                },
            )
            .expect("one complete process root inventory collects");
    });
}

fn prepare_receive(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    candidate: &ResidentReceiveCandidate,
    identity_domain: &VmIdentityDomain,
) -> Result<
    (
        PreparedResidentReceiveRemoval,
        Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
    ),
    ResidentReceiveRemovalPreparationFailure,
> {
    let mut retirement = None;
    let prepared = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope).prepare_exact_resident_receive_removal(
            process,
            lease,
            candidate,
            identity_domain,
            &mut retirement,
        )
    });
    if let Some(cancellation) = retirement {
        cancellation
            .retire()
            .expect("receive preparation retires after the heap scope");
    }
    prepared.result
}

fn prepare_fiber_receive(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    refs: &[DreamRef],
    identity_domain: &VmIdentityDomain,
) -> Result<ResidentFiberReceivePreparation, ResidentFiberReceivePreparationFailure> {
    let mut retirement = None;
    let prepared = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope).prepare_next_exact_resident_fiber_receive(
            process,
            lease,
            ResidentFiberReceiveSelection::Refs(refs),
            identity_domain,
            &mut retirement,
        )
    });
    if let Some(cancellation) = retirement {
        cancellation
            .retire()
            .expect("fiber receive retires after the heap scope");
    }
    prepared.result
}

fn prepare_fiber_receive_any(
    process: &mut Process,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    identity_domain: &VmIdentityDomain,
) -> Result<ResidentFiberReceivePreparation, ResidentFiberReceivePreparationFailure> {
    let mut retirement = None;
    let prepared = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope).prepare_next_exact_resident_fiber_receive(
            process,
            lease,
            ResidentFiberReceiveSelection::Any,
            identity_domain,
            &mut retirement,
        )
    });
    if let Some(cancellation) = retirement {
        cancellation
            .retire()
            .expect("unfiltered receive retires after the heap scope");
    }
    prepared.result
}

#[test]
fn borrowed_tokenless_receive_preserves_timed_miss_and_consumes_exact_candidate() {
    let (mut process, _heap, mut table) = fixture_process();
    let pid = process.pid.clone();
    let key = table.local_pid_key(&pid).expect("current receive key");
    let domain = table.identity_domain().clone();
    let timer = table
        .identity_domain()
        .mint_ref([97, 0, 0])
        .expect("original receive timer");
    let payload = dreamvm_term::execution_word_proof()
        .small(94)
        .expect("original payload");
    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Reset,
        false,
    );
    process.inbox.fetch_normalized_receive_prefix();
    let mut selected = dreamvm_term::execution_word_proof().nil();
    let candidate = process
        .inbox
        .install_current_resident_receive_candidate(&mut selected)
        .expect("original candidate")
        .expect("original message");
    assert_eq!(selected, payload);
    process.receive_timer = Some(timer.clone());
    let roots = process.inbox.resident_root_counts();
    let mut cancellation_calls = 0;
    assert!(
        !process.try_remove_timed_tokenless_receive(&candidate, |reference| {
            cancellation_calls += 1;
            assert_eq!(reference, &timer);
            false
        })
    );
    assert_eq!(cancellation_calls, 1);
    assert_eq!(process.receive_timer.as_ref(), Some(&timer));
    assert_eq!(process.inbox.resident_root_counts(), roots);
    let callbacks = super::tests::table_callbacks();
    {
        let lender = CurrentResident::new(&pid, &key, &domain, &mut process);
        super::tests::with_detached_lender(&mut table, &callbacks, lender, |ops| {
            assert!(!ops.try_remove_tokenless_current_receive(&candidate));
        });
    }
    assert_eq!(process.receive_timer.as_ref(), Some(&timer));
    assert_eq!(process.inbox.resident_root_counts(), roots);
    // The timer's existing owning path remains responsible for cancellation.
    assert_eq!(process.take_armed_receive_timer(), Some(timer));
    let lender = CurrentResident::new(&pid, &key, &domain, &mut process);
    super::tests::with_detached_lender(&mut table, &callbacks, lender, |ops| {
        assert!(ops.try_remove_tokenless_current_receive(&candidate));
        assert!(!ops.try_remove_tokenless_current_receive(&candidate));
    });
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
}

#[test]
fn selected_beam_receive_candidate_preserves_priority_and_ordinary_order() {
    let proof = dreamvm_term::execution_word_proof();
    let ordinary = proof.small(41).expect("ordinary payload");
    let priority = proof.small(42).expect("priority payload");
    let (mut process, mut heap, table) = fixture_process();
    publish_message(
        &mut process,
        ordinary,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    publish_message(
        &mut process,
        priority,
        None,
        InboxMessageTokenPurpose::Preserve,
        true,
    );
    process.inbox.fetch_normalized_receive_prefix();
    let initial_roots = process.inbox.resident_root_counts();

    let mut target = proof.nil();
    let priority_candidate = process
        .inbox
        .install_current_resident_receive_candidate(&mut target)
        .expect("priority candidate")
        .expect("priority message");
    assert_eq!(target, priority);
    let generation = priority_candidate.generation();
    let (prepared, trace) = prepare_receive(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        &priority_candidate,
        table.identity_domain(),
    )
    .expect("priority preparation");
    assert!(trace.is_none());
    assert_eq!(process.inbox.resident_root_counts(), initial_roots);
    assert!(commit_prepared_resident_receive_removal_from(&mut process, prepared).is_none());
    assert_eq!(
        process.inbox.resident_root_counts(),
        (initial_roots.0 - 1, initial_roots.1)
    );

    let ordinary_candidate = process
        .inbox
        .install_current_resident_receive_candidate(&mut target)
        .expect("ordinary candidate")
        .expect("ordinary message");
    assert_eq!(target, ordinary);
    assert_ne!(ordinary_candidate.generation(), generation);
    let (prepared, trace) = prepare_receive(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        &ordinary_candidate,
        table.identity_domain(),
    )
    .expect("ordinary preparation");
    assert!(trace.is_none());
    assert!(commit_prepared_resident_receive_removal_from(&mut process, prepared).is_none());
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
    assert!(!process.inbox.has_unscanned_message());
}

#[test]
fn selected_beam_receive_rejections_preserve_candidate_and_retry_exactly() {
    let proof = dreamvm_term::execution_word_proof();
    let label = proof.small(52).expect("trace label");
    let (mut process, mut heap, table) = fixture_process();
    let receive_timer = table.mint_ref();
    process.receive_timer = Some(receive_timer.clone());
    process.receive_timeout_ip = Some(91);
    process.receive_timed_out = None;
    let payload = install_compound(&mut heap, table.term_domain_lease());
    publish_message(
        &mut process,
        payload,
        Some(label),
        InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
            7, 11, true, true, false, false, false, false, None,
        )),
        false,
    );
    process.inbox.fetch_normalized_receive_prefix();
    let before = process.inbox.native_receive_snapshot_for_test();
    let before_roots = process.inbox.resident_root_counts();
    let mut target = proof.nil();
    let candidate = process
        .inbox
        .install_current_resident_receive_candidate(&mut target)
        .expect("candidate install")
        .expect("candidate message");
    target = proof.small(999).expect("overwritten receive destination");
    assert_ne!(target, payload);
    collect_process_roots(&mut process, &mut heap, table.term_domain_lease());
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert_eq!(process.inbox.resident_root_counts(), before_roots);
    ProcessRareStateBox::reject_next_allocation_for_test();
    assert!(matches!(
        prepare_receive(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            &candidate,
            table.identity_domain(),
        ),
        Err(ResidentReceiveRemovalPreparationFailure::ColdState(_))
    ));
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert_eq!(process.inbox.resident_root_counts(), before_roots);
    assert!(process.rare_opt().is_none());
    assert_eq!(process.receive_timer.as_ref(), Some(&receive_timer));
    assert_eq!(process.receive_timeout_ip, Some(91));

    let foreign = ProcessTable::new(Arc::new(AtomTable::default()));
    assert!(matches!(
        prepare_receive(
            &mut process,
            &mut heap,
            foreign.term_domain_lease(),
            &candidate,
            table.identity_domain(),
        ),
        Err(ResidentReceiveRemovalPreparationFailure::Detach(_))
    ));
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert_eq!(process.inbox.resident_root_counts(), before_roots);
    assert!(process.rare_opt().is_none());
    assert_eq!(process.receive_timer.as_ref(), Some(&receive_timer));
    assert_eq!(process.receive_timeout_ip, Some(91));

    let (prepared, trace) = prepare_receive(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        &candidate,
        table.identity_domain(),
    )
    .expect("same candidate retry");
    assert!(trace.is_some());
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert_eq!(
        commit_prepared_resident_receive_removal_from(&mut process, prepared),
        Some(receive_timer)
    );
    assert!(process.receive_timer.is_none());
    assert!(process.receive_timeout_ip.is_none());
    assert!(process.receive_timed_out.is_none());
    assert!(!process.inbox.has_unscanned_message());
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
    assert_eq!(
        process
            .flags
            .seq_trace_token
            .as_ref()
            .expect("retry installs exact live token")
            .label,
        label
    );
}

#[test]
fn selected_beam_receive_advance_invalidates_the_old_candidate_without_removal() {
    let proof = dreamvm_term::execution_word_proof();
    let first = proof.small(61).expect("first payload");
    let second = proof.small(62).expect("second payload");
    let (mut process, _heap, _table) = fixture_process();
    publish_message(
        &mut process,
        first,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    publish_message(
        &mut process,
        second,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    process.inbox.fetch_normalized_receive_prefix();
    let before = process.inbox.native_receive_snapshot_for_test();
    let before_roots = process.inbox.resident_root_counts();
    let mut target = proof.nil();
    let first_candidate = process
        .inbox
        .install_current_resident_receive_candidate(&mut target)
        .expect("first candidate")
        .expect("first message");
    assert_eq!(target, first);
    process
        .inbox
        .advance_resident_receive_candidate(&first_candidate)
        .expect("advance first candidate");
    assert!(
        process
            .inbox
            .with_resident_receive_candidate_words(&first_candidate, |_, _| ())
            .is_err()
    );
    let second_candidate = process
        .inbox
        .install_current_resident_receive_candidate(&mut target)
        .expect("second candidate")
        .expect("second message");
    assert_eq!(target, second);
    assert_eq!(second_candidate.generation(), first_candidate.generation());
    assert_eq!(process.inbox.resident_root_counts(), before_roots);
    let after = process.inbox.native_receive_snapshot_for_test();
    assert_ne!(
        after, before,
        "candidate advance changes only scan position"
    );
}

#[test]
fn selected_fiber_receive_skips_then_commits_ordinary_and_priority_matches() {
    let proof = dreamvm_term::execution_word_proof();
    for priority in [false, true] {
        let (mut process, mut heap, table) = fixture_process();
        let watched = table.mint_ref();
        let wake_timer = table.mint_ref();
        process.set_fiber_wake_timer(wake_timer.clone());
        let skipped = proof.small(77).expect("skipped fixture payload");
        let matched =
            install_fiber_reply(&mut heap, table.term_domain_lease(), watched.clone(), false);
        publish_message(
            &mut process,
            skipped,
            None,
            InboxMessageTokenPurpose::Preserve,
            priority,
        );
        publish_message(
            &mut process,
            matched,
            None,
            InboxMessageTokenPurpose::Preserve,
            priority,
        );
        let roots = process.inbox.resident_root_counts();

        assert!(matches!(
            prepare_fiber_receive(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                std::slice::from_ref(&watched),
                table.identity_domain(),
            ),
            Ok(ResidentFiberReceivePreparation::Advanced)
        ));
        assert_eq!(process.inbox.resident_root_counts(), roots);
        assert_eq!(process.fiber_wake_timer(), Some(&wake_timer));

        let ResidentFiberReceivePreparation::Matched {
            removal,
            message,
            trace,
            watched_index,
            kind,
        } = prepare_fiber_receive(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched),
            table.identity_domain(),
        )
        .expect("matching fiber candidate prepares")
        else {
            panic!("the second fiber candidate must match")
        };
        assert_eq!(watched_index, 0);
        assert_eq!(kind, ResidentFiberReceiveMatchKind::Reply);
        assert!(trace.is_none());
        assert_eq!(process.inbox.resident_root_counts(), roots);
        assert_eq!(process.fiber_wake_timer(), Some(&wake_timer));
        drop(message);

        assert_eq!(
            commit_prepared_resident_fiber_receive_removal_from(&mut process, removal),
            Some(wake_timer)
        );
        assert_eq!(process.inbox.resident_root_counts(), (roots.0 - 1, roots.1));
        assert!(process.fiber_wake_timer().is_none());
        assert!(process.inbox.has_unscanned_message());
    }
}

#[test]
fn selected_fiber_receive_any_selects_and_removes_the_exact_head() {
    let proof = dreamvm_term::execution_word_proof();
    for priority in [false, true] {
        let (mut process, mut heap, table) = fixture_process();
        let wake_timer = table.mint_ref();
        process.set_fiber_wake_timer(wake_timer.clone());
        let head = proof.small(83).expect("head fixture payload");
        let later = proof.small(84).expect("later fixture payload");
        publish_message(
            &mut process,
            head,
            None,
            InboxMessageTokenPurpose::Preserve,
            priority,
        );
        publish_message(
            &mut process,
            later,
            None,
            InboxMessageTokenPurpose::Preserve,
            priority,
        );
        let roots = process.inbox.resident_root_counts();

        let ResidentFiberReceivePreparation::Matched {
            removal,
            message,
            trace,
            watched_index,
            kind,
        } = prepare_fiber_receive_any(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            table.identity_domain(),
        )
        .expect("receive-any head prepares")
        else {
            panic!("receive-any must select the exact current head")
        };
        assert_eq!(watched_index, 0);
        assert_eq!(kind, ResidentFiberReceiveMatchKind::Other);
        assert!(trace.is_none());
        assert_eq!(process.inbox.resident_root_counts(), roots);
        drop(message);

        assert_eq!(
            commit_prepared_resident_fiber_receive_removal_from(&mut process, removal),
            Some(wake_timer)
        );
        assert_eq!(process.inbox.resident_root_counts(), (roots.0 - 1, roots.1));
        assert!(process.fiber_wake_timer().is_none());
        assert!(process.inbox.has_unscanned_message());
    }
}

#[test]
fn selected_fiber_receive_any_rejection_preserves_source_for_exact_retry() {
    let proof = dreamvm_term::execution_word_proof();
    let label = proof.small(98).expect("receive-any trace label");
    let payload = proof.small(99).expect("receive-any payload");
    let (mut process, mut heap, table) = fixture_process();
    publish_message(
        &mut process,
        payload,
        Some(label),
        InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
            29, 31, true, true, false, false, false, false, None,
        )),
        false,
    );
    let before = process.inbox.native_receive_snapshot_for_test();
    let roots = process.inbox.resident_root_counts();

    ProcessRareStateBox::reject_next_allocation_for_test();
    assert!(matches!(
        prepare_fiber_receive_any(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            table.identity_domain(),
        ),
        Err(ResidentFiberReceivePreparationFailure::ColdState(_))
    ));
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert_eq!(process.inbox.resident_root_counts(), roots);

    let ResidentFiberReceivePreparation::Matched { removal, trace, .. } =
        prepare_fiber_receive_any(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            table.identity_domain(),
        )
        .expect("receive-any exact retry succeeds")
    else {
        panic!("receive-any retry must retain the exact head")
    };
    assert!(trace.is_some());
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert_eq!(process.inbox.resident_root_counts(), roots);
    assert!(commit_prepared_resident_fiber_receive_removal_from(&mut process, removal).is_none());
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
}

#[test]
fn selected_fiber_receive_classifies_alias_reply_and_down_by_ref_ordinal() {
    let (mut process, mut heap, table) = fixture_process();
    let first = table.mint_ref();
    let second = table.mint_ref();
    let alias_reply =
        install_fiber_reply(&mut heap, table.term_domain_lease(), second.clone(), true);
    publish_message(
        &mut process,
        alias_reply,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let ResidentFiberReceivePreparation::Matched {
        watched_index,
        kind,
        ..
    } = prepare_fiber_receive(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        &[first.clone(), second.clone()],
        table.identity_domain(),
    )
    .expect("alias reply preparation")
    else {
        panic!("alias reply must match")
    };
    assert_eq!(watched_index, 1);
    assert_eq!(kind, ResidentFiberReceiveMatchKind::Reply);

    let (mut process, mut heap, table) = fixture_process();
    let first = table.mint_ref();
    let second = table.mint_ref();
    let object = process.pid.clone();
    let down = install_fiber_down(&mut heap, table.term_domain_lease(), second.clone(), object);
    publish_message(
        &mut process,
        down,
        None,
        InboxMessageTokenPurpose::Preserve,
        true,
    );
    let ResidentFiberReceivePreparation::Matched {
        watched_index,
        kind,
        ..
    } = prepare_fiber_receive(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        &[first, second],
        table.identity_domain(),
    )
    .expect("DOWN preparation")
    else {
        panic!("DOWN must match")
    };
    assert_eq!(watched_index, 1);
    assert_eq!(kind, ResidentFiberReceiveMatchKind::Down);
}

#[test]
fn selected_fiber_receive_rejections_preserve_entry_cursor_token_timer_and_roots() {
    let proof = dreamvm_term::execution_word_proof();
    let label = proof.small(97).expect("trace label");
    let (mut process, mut heap, table) = fixture_process();
    let watched = table.mint_ref();
    let payload = install_fiber_reply(&mut heap, table.term_domain_lease(), watched.clone(), false);
    publish_message(
        &mut process,
        payload,
        Some(label),
        InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
            19, 23, true, true, false, false, false, false, None,
        )),
        true,
    );
    let before = process.inbox.native_receive_snapshot_for_test();
    let roots = process.inbox.resident_root_counts();

    ProcessRareStateBox::reject_next_allocation_for_test();
    assert!(matches!(
        prepare_fiber_receive(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched),
            table.identity_domain(),
        ),
        Err(ResidentFiberReceivePreparationFailure::ColdState(_))
    ));
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert_eq!(process.inbox.resident_root_counts(), roots);
    assert!(process.rare_opt().is_none());

    let foreign = ProcessTable::new(Arc::new(AtomTable::default()));
    assert!(matches!(
        prepare_fiber_receive(
            &mut process,
            &mut heap,
            foreign.term_domain_lease(),
            std::slice::from_ref(&watched),
            table.identity_domain(),
        ),
        Err(ResidentFiberReceivePreparationFailure::Detach(_))
    ));
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert_eq!(process.inbox.resident_root_counts(), roots);
    assert!(process.rare_opt().is_none());

    let ResidentFiberReceivePreparation::Matched { removal, trace, .. } = prepare_fiber_receive(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        std::slice::from_ref(&watched),
        table.identity_domain(),
    )
    .expect("exact retry succeeds") else {
        panic!("the exact retry must match")
    };
    assert!(trace.is_some());
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert_eq!(process.inbox.resident_root_counts(), roots);
    assert!(commit_prepared_resident_fiber_receive_removal_from(&mut process, removal).is_none());
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
    assert_eq!(
        process
            .flags
            .seq_trace_token
            .as_ref()
            .expect("retry installs the exact live token")
            .label,
        label
    );
}

#[test]
fn selected_native_receive_preserves_resets_and_installs_trace_tokens() {
    assert_eq!(
        std::mem::size_of::<Option<ProcessRareStateBox>>(),
        std::mem::size_of::<usize>(),
        "the fallible selected cold holder remains one pointer"
    );
    let proof = dreamvm_term::execution_word_proof();
    let payload = proof.small(11).expect("fixture payload");
    let old_label = proof.small(12).expect("old label");
    let live_label = proof.small(13).expect("live label");
    let (mut process, mut heap, table) = fixture_process();
    process.flags.seq_trace_token = Some(ResidentSeqTraceToken::fixture(old_label, 1, 2));

    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let (_, trace) = take(&mut process, &mut heap, &table)
        .expect("preserve detach")
        .expect("preserve message");
    assert!(trace.is_none());
    assert_eq!(
        process
            .flags
            .seq_trace_token
            .as_ref()
            .expect("preserve keeps receiver token")
            .label,
        old_label
    );

    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Reset,
        false,
    );
    let (_, trace) = take(&mut process, &mut heap, &table)
        .expect("reset detach")
        .expect("reset message");
    assert!(trace.is_none());
    assert!(process.flags.seq_trace_token.is_none());

    publish_message(
        &mut process,
        payload,
        Some(live_label),
        InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
            5, 9, true, true, false, false, false, false, None,
        )),
        false,
    );
    let (_, trace) = take(&mut process, &mut heap, &table)
        .expect("live detach")
        .expect("live message");
    assert!(trace.is_some());
    assert_eq!(
        process
            .flags
            .seq_trace_token
            .as_ref()
            .expect("live receive installs receiver token")
            .label,
        live_label
    );
    let rare = process
        .rare_opt()
        .expect("live receive installs cold clocks");
    assert_eq!(rare.seq_trace_lastcnt, 9);
    assert_eq!(rare.seq_trace_clock, 9);
    assert!(!process.inbox.has_unscanned_message());
}

#[test]
fn selected_native_receive_fitting_payload_finishes_in_its_first_turn() {
    for compound in [false, true] {
        let (mut process, mut heap, table) = fixture_process();
        let payload = if compound {
            install_compound(&mut heap, table.term_domain_lease())
        } else {
            dreamvm_term::execution_word_proof().small(42).unwrap()
        };
        publish_message(
            &mut process,
            payload,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        assert!(process.rare_opt().is_none());
        let mut retirement = None;
        let step = heap.with_term_scope(|mut scope| {
            take_native_mailbox_message_owned_from(
                &mut process,
                &ProcessTermContext::new(&mut scope),
                table.term_domain_lease(),
                NativeMailboxTakeMode::Any,
                256,
                &mut retirement,
            )
        });
        assert!(retirement.is_none());
        let Some(NativeMailboxTaken::Message(message, trace, kind, message_kind)) = step
            .result
            .expect("a fitting take finishes without a forced Pending")
        else {
            panic!("the first turn returns its original message")
        };
        assert!(trace.is_none());
        assert!(kind.is_none());
        assert_eq!(message_kind, ResidentNativeMessageKind::Message);
        if !compound {
            assert_eq!(message.as_portable_small(), Some(42));
        }
        assert!(!process.inbox.has_unscanned_message());
        assert!(process.resident_native_mailbox_detach_request().is_none());
        assert!(
            process.rare_opt().is_none(),
            "a fitting untraced take needs no continuation slot"
        );
    }
}

#[test]
fn selected_native_receive_zero_budget_keeps_its_exact_unread_source() {
    let (mut process, mut heap, table) = fixture_process();
    let payload = dreamvm_term::execution_word_proof().small(42).unwrap();
    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Reset,
        true,
    );
    let before = process.inbox.native_receive_snapshot_for_test();
    let mut retirement = None;
    let step = heap.with_term_scope(|mut scope| {
        take_native_mailbox_message_owned_from(
            &mut process,
            &ProcessTermContext::new(&mut scope),
            table.term_domain_lease(),
            NativeMailboxTakeMode::Any,
            0,
            &mut retirement,
        )
    });
    assert!(matches!(
        step.result,
        Err(ResidentNativeMailboxTakeFailure::Pending)
    ));
    assert!(retirement.is_none());
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert!(process.resident_native_mailbox_detach_request().is_some());
    let (message, token) = take(&mut process, &mut heap, &table).unwrap().unwrap();
    assert_eq!(message.as_portable_small(), Some(42));
    assert!(token.is_none());
    assert!(!process.inbox.has_unscanned_message());
}

#[test]
fn selected_native_receive_detach_is_generation_bound_and_commits_only_when_ready() {
    let (mut process, mut heap, table) = fixture_process();
    let payload = install_compound(&mut heap, table.term_domain_lease());
    let before = process.inbox.native_receive_snapshot_for_test();
    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let installed = process.inbox.native_receive_snapshot_for_test();
    assert_ne!(installed, before);

    assert!(matches!(
        take_step(&mut process, &mut heap, table.term_domain_lease()),
        Err(ResidentNativeMailboxTakeFailure::Pending)
    ));
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), installed);
    let request = process
        .resident_native_mailbox_detach_request()
        .expect("one Pending result retains its exact generation");
    let stale = ResidentNativeMailboxDetachRequest {
        generation: core::num::NonZeroU64::new(request.generation.get() + 1)
            .expect("one later fixture generation is nonzero"),
    };
    assert!(!cancel_native_detach_for_test(&mut process, stale));
    assert_eq!(
        process.resident_native_mailbox_detach_request(),
        Some(request)
    );
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), installed);

    assert!(cancel_native_detach_for_test(&mut process, request));
    assert!(process.resident_native_mailbox_detach_request().is_none());
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), installed);

    let detached = take(&mut process, &mut heap, &table)
        .expect("one cancelled source can restart")
        .expect("one restarted source reaches Ready");
    assert!(detached.1.is_none());
    assert!(process.resident_native_mailbox_detach_request().is_none());
    assert!(!process.inbox.has_unscanned_message());
}

#[test]
fn selected_native_receive_restarts_after_signal_removal_without_consuming_source() {
    let (mut process, mut heap, table) = fixture_process();
    let payload = install_compound(&mut heap, table.term_domain_lease());
    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    assert!(matches!(
        take_step(&mut process, &mut heap, table.term_domain_lease()),
        Err(ResidentNativeMailboxTakeFailure::Pending)
    ));
    let request = process.resident_native_mailbox_detach_request().unwrap();
    let peer = table.identity_domain().mint_pid(79, 0).unwrap();
    process.push_signal(Signal::link(peer));
    assert!(matches!(
        process.inbox.next_signal(false),
        Some(Signal::Link { .. })
    ));
    let before = process.inbox.native_receive_snapshot_for_test();
    assert!(matches!(
        take_step(&mut process, &mut heap, table.term_domain_lease()),
        Err(ResidentNativeMailboxTakeFailure::Pending)
    ));
    assert!(process.resident_native_mailbox_detach_request().is_none());
    assert!(!cancel_native_detach_for_test(&mut process, request));
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    assert!(take(&mut process, &mut heap, &table).unwrap().is_some());
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
}

#[test]
fn selected_native_receive_restarts_when_priority_publication_changes_front() {
    let (mut process, mut heap, table) = fixture_process();
    let payload = install_compound(&mut heap, table.term_domain_lease());
    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    assert!(matches!(
        take_step(&mut process, &mut heap, table.term_domain_lease()),
        Err(ResidentNativeMailboxTakeFailure::Pending)
    ));
    let generation = process.inbox.removals();
    let priority = dreamvm_term::execution_word_proof().small(71).unwrap();
    publish_message(
        &mut process,
        priority,
        None,
        InboxMessageTokenPurpose::Preserve,
        true,
    );
    assert_eq!(process.inbox.removals(), generation);
    assert!(matches!(
        take_step(&mut process, &mut heap, table.term_domain_lease()),
        Err(ResidentNativeMailboxTakeFailure::Pending)
    ));
    assert!(process.resident_native_mailbox_detach_request().is_none());
    let (first, _) = take(&mut process, &mut heap, &table).unwrap().unwrap();
    assert_eq!(first.as_portable_small(), Some(71));
    assert_eq!(process.inbox.resident_root_counts(), (1, 0));
    assert!(take(&mut process, &mut heap, &table).unwrap().is_some());
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
}

#[test]
fn selected_native_ref_detach_restarts_after_settled_prefix_signal() {
    let (mut process, mut heap, table) = fixture_process();
    let watched = table.identity_domain().mint_ref([99, 0, 0]).unwrap();
    let matched = install_fiber_reply(&mut heap, table.term_domain_lease(), watched.clone(), false);
    let peer = table.identity_domain().mint_pid(79, 0).unwrap();
    process.push_signal(Signal::link(peer));
    publish_message(
        &mut process,
        matched,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let other = dreamvm_term::execution_word_proof().small(73).unwrap();
    publish_message(
        &mut process,
        other,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    assert!(matches!(
        take_refs_step(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched)
        ),
        Err(ResidentNativeMailboxTakeFailure::Pending)
    ));
    let (index, signal) = process.inbox.take_next_queued_signal(false).unwrap();
    assert!(matches!(signal, Signal::Link { .. }));
    process.inbox.discard_signal_slot(index);
    let before = process.inbox.native_receive_snapshot_for_test();
    assert!(matches!(
        take_refs_step(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched)
        ),
        Err(ResidentNativeMailboxTakeFailure::Pending)
    ));
    assert!(process.resident_native_mailbox_detach_request().is_none());
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    let mut reply = None;
    for _ in 0..512 {
        match take_refs_step(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched),
        ) {
            Err(ResidentNativeMailboxTakeFailure::Pending) => {}
            Ok(Some(value)) => {
                reply = Some(value);
                break;
            }
            other => panic!("the exact reply must survive prefix signal removal: {other:?}"),
        }
    }
    assert!(reply.is_some());
    let (remaining, _) = take(&mut process, &mut heap, &table).unwrap().unwrap();
    assert_eq!(remaining.as_portable_small(), Some(73));
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
}

#[test]
fn selected_native_ref_scan_leaves_unrelated_messages_in_order() {
    let (mut process, mut heap, table) = fixture_process();
    let watched = table
        .identity_domain()
        .mint_ref([91, 0, 0])
        .expect("fixture watched ref");
    let unrelated = dreamvm_term::execution_word_proof()
        .small(73)
        .expect("fixture unrelated immediate");
    let matched = install_fiber_reply(&mut heap, table.term_domain_lease(), watched.clone(), false);
    publish_message(
        &mut process,
        unrelated,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    publish_message(
        &mut process,
        matched,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let before = process.inbox.native_receive_snapshot_for_test();
    let first = take_refs_step_with_work(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        std::slice::from_ref(&watched),
    );
    assert_eq!(first.work_performed, 1);
    assert!(
        matches!(
            &first.result,
            Err(ResidentNativeMailboxTakeFailure::Pending)
        ),
        "the unrelated candidate advances exactly once: {:?}",
        first.result
    );
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    let mut matched = None;
    let mut observed_detach_work = false;
    for _ in 0..512 {
        let step = take_refs_step_with_work(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched),
        );
        observed_detach_work |= step.work_performed > 0;
        match step.result {
            Err(ResidentNativeMailboxTakeFailure::Pending) => {}
            Ok(Some(value)) => {
                matched = Some(value);
                break;
            }
            other => panic!("the watched reply must commit: {other:?}"),
        }
    }
    let matched = matched.expect("the bounded ref detach reaches Ready");
    assert!(
        observed_detach_work,
        "the real Direct reply object advances through the charged detach session"
    );
    assert_eq!(matched.1, 0);
    assert_eq!(matched.2, ResidentFiberReceiveMatchKind::Reply);
    assert!(matched.3.is_none());
    assert_eq!(process.inbox.resident_root_counts(), (1, 0));
    let remaining = take(&mut process, &mut heap, &table)
        .expect("the unrelated message remains valid")
        .expect("the unrelated message remains first");
    assert!(remaining.1.is_none());
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
}

#[test]
fn selected_native_request_scan_requires_alias_reply_and_keeps_malformed_correlations() {
    let (mut process, mut heap, table) = fixture_process();
    let watched = table
        .identity_domain()
        .mint_ref([93, 0, 0])
        .expect("fixture request ref");
    let bare_reply = install_fiber_reply_with_process_roots(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        watched.clone(),
        false,
    );
    publish_message(
        &mut process,
        bare_reply,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let malformed = install_non_gen_call_ref_tuple(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        watched.clone(),
    );
    publish_message(
        &mut process,
        malformed,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let alias_reply = install_fiber_reply_with_process_roots(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        watched.clone(),
        true,
    );
    publish_message(
        &mut process,
        alias_reply,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );

    let mut selected = None;
    for _ in 0..512 {
        match take_request_refs_step(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched),
        ) {
            Err(ResidentNativeMailboxTakeFailure::Pending) => {}
            Ok(Some(value)) => {
                selected = Some(value);
                break;
            }
            other => panic!("only the alias-tagged reply is selectable: {other:?}"),
        }
    }
    let selected = selected.expect("the bounded request scan reaches its alias reply");
    assert_eq!(selected.1, 0);
    assert_eq!(selected.2, ResidentFiberReceiveMatchKind::Reply);
    assert_eq!(process.pending_message_len(), 2);
    for expected in [
        ResidentFiberReceiveMatchKind::Reply,
        ResidentFiberReceiveMatchKind::Other,
    ] {
        let mut remaining = None;
        for _ in 0..512 {
            match take_refs_step(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                std::slice::from_ref(&watched),
            ) {
                Err(ResidentNativeMailboxTakeFailure::Pending) => {}
                Ok(Some(value)) => {
                    remaining = Some(value);
                    break;
                }
                other => panic!("the original unmatched mailbox value stays valid: {other:?}"),
            }
        }
        assert_eq!(
            remaining
                .expect("the original unmatched value remains in order")
                .2,
            expected
        );
    }
    assert_eq!(process.pending_message_len(), 0);
}

#[test]
fn selected_native_request_scan_accepts_only_exact_down_shape() {
    let (mut process, mut heap, table) = fixture_process();
    let watched = table
        .identity_domain()
        .mint_ref([94, 0, 0])
        .expect("fixture request ref");
    let malformed = install_non_gen_call_ref_tuple(
        &mut process,
        &mut heap,
        table.term_domain_lease(),
        watched.clone(),
    );
    publish_message(
        &mut process,
        malformed,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let plan = fiber_down_plan(watched.clone(), process.pid.clone());
    let down =
        install_plan_with_process_roots(&mut process, &mut heap, table.term_domain_lease(), plan);
    publish_message(
        &mut process,
        down,
        None,
        InboxMessageTokenPurpose::Preserve,
        true,
    );

    let mut selected = None;
    for _ in 0..512 {
        match take_request_refs_step(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched),
        ) {
            Err(ResidentNativeMailboxTakeFailure::Pending) => {}
            Ok(Some(value)) => {
                selected = Some(value);
                break;
            }
            other => panic!("only the exact DOWN is selectable: {other:?}"),
        }
    }
    let selected = selected.expect("the bounded request scan reaches its DOWN");
    assert_eq!(selected.1, 0);
    assert_eq!(selected.2, ResidentFiberReceiveMatchKind::Down);
    assert_eq!(process.pending_message_len(), 1);
}

struct MetadataResourceDrop {
    drops: Arc<AtomicUsize>,
    inside_loan: Arc<core::sync::atomic::AtomicBool>,
    wrong_scope: Arc<AtomicUsize>,
}
impl Drop for MetadataResourceDrop {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        if self.inside_loan.load(Ordering::SeqCst) {
            self.wrong_scope.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[test]
fn native_sys_metadata_refreshes_and_cancels_without_consuming_the_inbox() {
    for cancel in [false, true] {
        let (mut process, mut heap, table) = fixture_process();
        let lease = table.term_domain_lease();
        let drops = Arc::new(AtomicUsize::new(0));
        let inside_loan = Arc::new(core::sync::atomic::AtomicBool::new(false));
        let wrong_scope = Arc::new(AtomicUsize::new(0));
        let resource = dreamvm_resources::Resource::new_unregistered(MetadataResourceDrop {
            drops: drops.clone(),
            inside_loan: inside_loan.clone(),
            wrong_scope: wrong_scope.clone(),
        });
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let mut list = builder.nil()?;
            for index in (0..1024).rev() {
                let value = builder.small(index)?;
                list = builder.cons(value, list)?;
            }
            let head = builder.small(73)?;
            let resource = builder.resource(resource.as_resource_ref())?;
            let payload = builder.tuple(&[head, list, resource])?;
            builder.select_result(payload)
        })
        .unwrap();
        let payload = install_plan(&mut heap, lease, plan);
        drop(resource);
        publish_message(
            &mut process,
            payload,
            None,
            InboxMessageTokenPurpose::Reset,
            false,
        );
        install_repeated_value_dictionary(&mut process, &mut heap, lease, payload, 128);
        let parent = table.identity_domain().mint_pid(72, 0).unwrap();
        process.parent = Some(parent.clone());
        let before = process.inbox.native_receive_snapshot_for_test();
        let step = |process: &mut Process, heap: &mut ProcessHeap| {
            let mut retirement = None;
            inside_loan.store(true, Ordering::SeqCst);
            let result = heap.with_term_scope(|mut scope| {
                let context = ProcessTermContext::new(&mut scope);
                take_native_mailbox_message_owned_from(
                    process,
                    &context,
                    lease,
                    NativeMailboxTakeMode::Metadata,
                    1,
                    &mut retirement,
                )
            });
            inside_loan.store(false, Ordering::SeqCst);
            if let Some(retirement) = retirement {
                retirement
                    .retire()
                    .expect("the deferred native detach retires after the heap loan");
            }
            result
        };
        assert!(matches!(
            step(&mut process, &mut heap).result,
            Err(ResidentNativeMailboxTakeFailure::Pending)
        ));
        collect_process_roots(&mut process, &mut heap, lease);
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(
            process
                .native_process_dictionary()
                .expect("native dictionary remains allocated")
                .len(),
            128
        );
        if cancel {
            let request = process.resident_native_mailbox_detach_request().unwrap();
            assert!(cancel_native_detach_for_test(&mut process, request));
            assert!(process.resident_native_mailbox_detach_request().is_none());
            assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert_eq!(wrong_scope.load(Ordering::SeqCst), 0);
        }
        let metadata = loop {
            match step(&mut process, &mut heap).result {
                Err(ResidentNativeMailboxTakeFailure::Pending) => {}
                Ok(Some(NativeMailboxTaken::Metadata(metadata))) => break metadata,
                _ => panic!("the original dictionary cohort must finish"),
            }
        };
        assert_eq!(metadata.parent, Some(parent));
        assert_eq!(metadata.dictionary_roles.len(), 256);
        // The canonical dictionary owner enumerates hashed buckets, so
        // preserve the complete key/value mapping without assuming Vec order.
        let mut seen_keys = [false; 128];
        for pair in metadata.dictionary_roles.as_chunks::<2>().0 {
            let key = pair[0]
                .as_portable_small()
                .expect("native dictionary keys are immediate integers");
            let index = usize::try_from(key).expect("fixture keys are nonnegative");
            assert!(
                index < seen_keys.len(),
                "metadata retains only fixture keys"
            );
            assert!(!seen_keys[index], "metadata includes each key once");
            seen_keys[index] = true;
            let role = dreamvm_term::OwnedTermRolePath::root()
                .tuple_field(0)
                .unwrap();
            let child = pair[1]
                .clone()
                .select_same_backing_roles(vec![role].into_boxed_slice())
                .unwrap()
                .into_roles()
                .into_iter()
                .next()
                .unwrap();
            assert_eq!(child.as_portable_small(), Some(73));
        }
        assert!(seen_keys.into_iter().all(|seen| seen));
        assert!(process.resident_native_mailbox_detach_request().is_none());
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(
            process
                .native_process_dictionary()
                .expect("native dictionary remains allocated")
                .len(),
            128
        );
        let dictionary = process.take_native_process_dictionary();
        match step(&mut process, &mut heap).result.unwrap() {
            Some(NativeMailboxTaken::Metadata(empty)) => {
                assert!(empty.dictionary_roles.is_empty());
                assert_eq!(empty.parent, process.parent);
            }
            _ => panic!("an empty dictionary needs no detach cohort"),
        }
        assert!(process.resident_native_mailbox_detach_request().is_none());
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        process.restore_native_process_dictionary(dictionary);
        assert!(take(&mut process, &mut heap, &table).unwrap().is_some());
        assert!(!process.inbox.has_unscanned_message());
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(metadata);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(process);
        drop(heap);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(wrong_scope.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn selected_native_receive_detach_survives_full_collection_before_ready() {
    let proof = dreamvm_term::execution_word_proof();
    let live_label = proof.small(82).expect("fixture live label");
    let (mut process, mut heap, table) = fixture_process();
    let payload = install_compound(&mut heap, table.term_domain_lease());
    publish_message(
        &mut process,
        payload,
        Some(live_label),
        InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
            7, 11, true, true, false, false, false, false, None,
        )),
        true,
    );
    let before = process.inbox.native_receive_snapshot_for_test();

    assert!(matches!(
        take_step(&mut process, &mut heap, table.term_domain_lease()),
        Err(ResidentNativeMailboxTakeFailure::Pending)
    ));
    let request = process
        .resident_native_mailbox_detach_request()
        .expect("one bounded detach is installed before collection");
    assert!(
        process
            .execution_root_counts()
            .get(crate::ProcessExecutionRootKind::ResidentNativeMailboxDetach)
            >= 2
    );

    collect_process_roots(&mut process, &mut heap, table.term_domain_lease());
    assert_eq!(
        process.resident_native_mailbox_detach_request(),
        Some(request)
    );
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);

    let (_, trace) = take(&mut process, &mut heap, &table)
        .expect("postcollection continuation remains valid")
        .expect("the exact retained source reaches Ready");
    assert!(trace.is_some());
    assert!(process.resident_native_mailbox_detach_request().is_none());
    assert_eq!(
        process
            .execution_root_counts()
            .get(crate::ProcessExecutionRootKind::ResidentNativeMailboxDetach),
        0
    );
    assert!(!process.inbox.has_unscanned_message());
    assert_eq!(
        process
            .flags
            .seq_trace_token
            .as_ref()
            .expect("Ready applies the exact retained live token")
            .label,
        live_label
    );
}

#[test]
fn selected_native_receive_allocation_rejection_preserves_source_and_retries() {
    let proof = dreamvm_term::execution_word_proof();
    let payload = proof.small(21).expect("fixture payload");
    let live_label = proof.small(22).expect("fixture label");
    let (mut process, mut heap, table) = fixture_process();
    publish_message(
        &mut process,
        payload,
        Some(live_label),
        InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
            3, 7, true, true, false, false, false, false, None,
        )),
        false,
    );
    let before_roots = process.inbox.resident_root_counts();
    assert!(process.rare_opt().is_none());
    assert!(process.flags.seq_trace_token.is_none());

    ProcessRareStateBox::reject_next_allocation_for_test();
    let failed = take_until_terminal_with_work(&mut process, &mut heap, table.term_domain_lease());
    assert!(failed.work_performed > 0);
    assert!(matches!(
        failed.result,
        Err(ResidentNativeMailboxTakeFailure::ColdState(_))
    ));
    assert_eq!(process.inbox.resident_root_counts(), before_roots);
    assert!(process.inbox.has_unscanned_message());
    assert!(process.rare_opt().is_none());
    assert!(process.flags.seq_trace_token.is_none());

    let retry = take_until_terminal_with_work(&mut process, &mut heap, table.term_domain_lease());
    assert!(retry.work_performed > 0);
    let (_, trace) = retry
        .result
        .expect("retry detach")
        .expect("retained message");
    assert!(trace.is_some());
    assert!(!process.inbox.has_unscanned_message());
    assert_eq!(
        process
            .flags
            .seq_trace_token
            .as_ref()
            .expect("retry installs exact token")
            .label,
        live_label
    );
}

#[test]
fn selected_native_ref_detach_rejection_retires_scan_without_consuming_reply() {
    let (mut process, mut heap, table) = fixture_process();
    let watched = table.mint_ref();
    let payload = install_fiber_reply(&mut heap, table.term_domain_lease(), watched.clone(), true);
    publish_message(
        &mut process,
        payload,
        None,
        InboxMessageTokenPurpose::Preserve,
        false,
    );
    let before = process.inbox.native_receive_snapshot_for_test();
    let foreign = ProcessTable::new(Arc::new(AtomTable::default()));
    let mut retirement = None;
    let step = heap.with_term_scope(|mut scope| {
        take_native_mailbox_message_owned_from(
            &mut process,
            &ProcessTermContext::new(&mut scope),
            foreign.term_domain_lease(),
            NativeMailboxTakeMode::AliasRequest(std::slice::from_ref(&watched)),
            256,
            &mut retirement,
        )
    });
    if let Some(cancellation) = retirement {
        cancellation
            .retire()
            .expect("refusal retires after its source loan");
    }
    assert!(matches!(
        step.result,
        Err(ResidentNativeMailboxTakeFailure::Detach(_))
    ));
    assert!(
        !process.has_selected_native_ref_scan(),
        "a fatal detach retires its selection scan"
    );
    assert!(process.resident_native_mailbox_detach_request().is_none());
    assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
    let selected = loop {
        match take_request_refs_step(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched),
        ) {
            Err(ResidentNativeMailboxTakeFailure::Pending) => {}
            Ok(Some(selected)) => break selected,
            _ => panic!("the unchanged reply remains selectable after refusal"),
        }
    };
    assert_eq!(selected.1, 0);
    assert_eq!(selected.2, ResidentFiberReceiveMatchKind::Reply);
    assert!(!process.inbox.has_unscanned_message());
}

#[test]
fn selected_native_receive_detach_rejection_preserves_both_message_lanes() {
    let proof = dreamvm_term::execution_word_proof();
    let live_label = proof.small(32).expect("fixture label");
    let prior_label = proof.small(33).expect("prior active label");
    for priority in [false, true] {
        let (mut process, mut heap, table) = fixture_process();
        let payload = install_compound(&mut heap, table.term_domain_lease());
        process.flags.seq_trace_token = Some(ResidentSeqTraceToken::fixture(prior_label, 1, 2));
        publish_message(
            &mut process,
            payload,
            Some(live_label),
            InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
                4, 8, true, true, false, false, false, false, None,
            )),
            priority,
        );
        let before = process.inbox.native_receive_snapshot_for_test();
        let before_roots = process.inbox.resident_root_counts();
        let foreign_table = ProcessTable::new(Arc::new(AtomTable::default()));

        let failure = take_until_terminal_with_work(
            &mut process,
            &mut heap,
            foreign_table.term_domain_lease(),
        );
        assert!(failure.work_performed > 0);
        assert!(matches!(
            failure.result,
            Err(ResidentNativeMailboxTakeFailure::Detach(_))
        ));
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(process.inbox.resident_root_counts(), before_roots);
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("detach failure preserves active token")
                .label,
            prior_label
        );
        assert!(!process.has_selected_native_ref_scan());
        assert!(process.resident_native_mailbox_detach_request().is_none());

        let (_, trace) = take(&mut process, &mut heap, &table)
            .expect("same source retries")
            .expect("retained message remains current");
        assert!(trace.is_some());
        assert!(!process.inbox.has_unscanned_message());
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("retry installs incoming token")
                .label,
            live_label
        );
    }
}

#[test]
fn selected_native_receive_rejects_foreign_pid_before_heap_authority() {
    let (mut process, _heap, mut table) = fixture_process();
    let pid = process.pid.clone();
    let key = table.local_pid_key(&pid).expect("current resident key");
    let domain = table.identity_domain().clone();
    let foreign = VmIdentityDomain::new()
        .mint_pid(pid.id(), pid.serial())
        .expect("same-number foreign pid");
    let callbacks = super::tests::table_callbacks();
    let lender = CurrentResident::new(&pid, &key, &domain, &mut process);
    super::tests::with_detached_lender(&mut table, &callbacks, lender, |ops| {
        assert!(
            ops.take_native_mailbox_message_owned(&foreign)
                .result
                .expect("foreign identity rejection is not a storage failure")
                .is_none()
        );
    });
}

#[test]
fn selected_exact_current_monitor_down_terminal_uses_only_scalar_identity() {
    let (mut process, _heap, mut table) = fixture_process();
    let pid = process.pid.clone();
    let key = table.local_pid_key(&pid).expect("current resident key");
    let domain = table.identity_domain().clone();
    let monitor_ref = table
        .identity_domain()
        .mint_ref([91, 0, 0])
        .expect("fixture monitor ref");
    let wrong_ref = table
        .identity_domain()
        .mint_ref([92, 0, 0])
        .expect("fixture wrong ref");
    let payload = dreamvm_term::execution_word_proof()
        .small(93)
        .expect("fixture payload");
    let reservation = process
        .inbox
        .reserve_monitor_down_message_insertion(
            monitor_ref.clone(),
            InboxMessageTokenPurpose::Preserve,
            false,
            1,
        )
        .expect("fixture monitor DOWN reservation");
    process
        .inbox
        .publish_reserved_messages(reservation, vec![payload].into_boxed_slice());
    let before_removals = process.inbox.removals();

    let callbacks = super::tests::table_callbacks();
    let lender = CurrentResident::new(&pid, &key, &domain, &mut process);
    super::tests::with_detached_lender(&mut table, &callbacks, lender, |ops| {
        assert!(ops.has_exact_current_delivered_monitor_down(&monitor_ref));
        assert!(!ops.has_exact_current_delivered_monitor_down(&wrong_ref));
        assert!(!ops.remove_exact_current_delivered_monitor_down(&wrong_ref));
        assert!(ops.remove_exact_current_delivered_monitor_down(&monitor_ref));
        assert!(!ops.has_exact_current_delivered_monitor_down(&monitor_ref));
    });

    assert_eq!(process.inbox.removals(), before_removals.wrapping_add(1));
    assert_eq!(process.inbox.resident_root_counts(), (0, 0));
}
