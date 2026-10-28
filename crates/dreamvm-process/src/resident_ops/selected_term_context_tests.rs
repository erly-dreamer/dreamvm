use super::*;
use core::convert::Infallible;
use dreamvm_atom_table::AtomTable;
use dreamvm_term::{OwnedTermCohort, OwnedTermRolePath};

fn install_plan(
    heap: &mut dreamvm_gc::ProcessHeap,
    lease: &SchedulerTermLease,
    plan: dreamvm_term::PreparedTermBuildPlan,
) -> ExecutionWord {
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .expect("empty hibernate fixture root map"),
                    |atom| {
                        Ok::<AtomIndex, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom))
                    },
                    |_admission| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .expect("hibernate fixture build preparation")
                .build()
        })
        .expect("hibernate fixture build");
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

#[test]
fn exact_process_term_context_mints_only_i60_immediates() {
    let table = ProcessTable::new(Arc::new(AtomTable::default()));
    let identity_domain = table.identity_domain().clone();
    let pid = identity_domain
        .mint_pid(70, 0)
        .expect("fixture pid belongs to the process domain");
    let admission = Process::new_in_term_domain(
        identity_domain,
        pid,
        SpawnOpts::default(),
        table.term_domain_lease(),
    )
    .expect("fixture process allocation");
    let (_, mut heap) = admission.into_parts();

    heap.with_term_scope(|mut scope| {
        let context = ProcessTermContext::new(&mut scope);
        for expected in [
            dreamvm_term::fixnum::FIXNUM_MIN,
            -1,
            0,
            1,
            dreamvm_term::fixnum::FIXNUM_MAX,
        ] {
            let word = context
                .small_word(expected)
                .expect("every signed i60 value is immediate");
            let mut observed = None;
            context
                .with_term_ref(word, &mut |term| observed = term.as_small())
                .expect("the exact process owner projects its immediate");
            assert_eq!(observed, Some(expected));
        }
        assert!(matches!(
            context.small_word(dreamvm_term::fixnum::FIXNUM_MIN - 1),
            Err(dreamvm_term::ExecutionWordError::SmallOutOfRange(value))
                if value == dreamvm_term::fixnum::FIXNUM_MIN - 1
        ));
        assert!(matches!(
            context.small_word(dreamvm_term::fixnum::FIXNUM_MAX + 1),
            Err(dreamvm_term::ExecutionWordError::SmallOutOfRange(value))
                if value == dreamvm_term::fixnum::FIXNUM_MAX + 1
        ));
    });
}

#[test]
fn hibernate_three_classification_and_projection_preserve_argument_order() {
    let atoms = Arc::new(AtomTable::default());
    let module = atoms.intern("hibernate_owner").unwrap();
    let function = atoms.intern("resume").unwrap();
    let table = ProcessTable::new(Arc::clone(&atoms));
    let identity_domain = table.identity_domain().clone();
    let pid = identity_domain.mint_pid(71, 0).unwrap();
    let admission = Process::new_in_term_domain(
        identity_domain,
        pid,
        SpawnOpts::default(),
        table.term_domain_lease(),
    )
    .expect("fixture process allocation");
    let (_, mut heap) = admission.into_parts();
    let args = install_plan(
        &mut heap,
        table.term_domain_lease(),
        dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let mut list = builder.nil()?;
            for value in [3, 2, 1] {
                let value = builder.small(value)?;
                list = builder.cons(value, list)?;
            }
            builder.select_result(list)
        })
        .unwrap(),
    );

    heap.with_term_scope(|mut scope| {
        let context = ProcessTermContext::new(&mut scope);
        let module_word = context.atom_word(&module).unwrap();
        let function_word = context.atom_word(&function).unwrap();
        assert!(matches!(
            context
                .classify_hibernate3_arguments(module_word, function_word, args, 255)
                .unwrap(),
            ResidentHibernate3ArgumentShape::Ready {
                module: observed_module,
                function: observed_function,
                arity: 3,
            } if observed_module.as_str() == "hibernate_owner"
                && observed_function.as_str() == "resume"
        ));

        let nil = context.nil();
        let mut projected = [nil; 3];
        context
            .project_hibernate3_arguments_into(args, &mut projected)
            .unwrap();
        let mut observed = Vec::new();
        for word in projected {
            context
                .with_term_ref(word, &mut |value| observed.push(value.as_small().unwrap()))
                .unwrap();
        }
        assert_eq!(observed, [1, 2, 3]);
    });
}

#[test]
fn port_send_detach_keeps_command_return_and_trace_roles_in_one_cohort() {
    let table = ProcessTable::new(Arc::new(AtomTable::default()));
    let identity_domain = table.identity_domain().clone();
    let pid = identity_domain
        .mint_pid(72, 0)
        .expect("fixture pid belongs to the process domain");
    let admission = Process::new_in_term_domain(
        identity_domain,
        pid,
        SpawnOpts::default(),
        table.term_domain_lease(),
    )
    .expect("fixture process allocation");
    let (mut process, mut heap) = admission.into_parts();
    let message = install_plan(
        &mut heap,
        table.term_domain_lease(),
        dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let sender = builder.small(11)?;
            let command = builder.atom(erly_symbols::Atom::known("command"))?;
            let data = builder.small(73)?;
            let operation = builder.tuple(&[command, data])?;
            let message = builder.tuple(&[sender, operation])?;
            builder.select_result(message)
        })
        .expect("port fixture build plan"),
    );
    let proof = dreamvm_term::execution_word_proof();
    process.flags.seq_trace_token = Some(crate::inbox::ResidentSeqTraceToken::fixture(
        proof.small(29).expect("small label"),
        7,
        11,
    ));
    {
        let rare = process.rare_mut();
        rare.seq_trace_clock = 20;
        rare.seq_trace_lastcnt = 5;
    }

    let mut session = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope)
            .start_exact_resident_port_send_source_detach(
                &process,
                table.term_domain_lease(),
                message,
                true,
                true,
                2,
                ResidentSendSeqTraceEffect::AdvanceAndEmit,
            )
            .expect("one port command starts its bounded detach")
    });
    // The six detach roles and the prepared token each retain a root.
    assert_eq!(session.root_count(), 7);
    let mut visited_roots = 0;
    session.visit_roots_mut(|_| visited_roots += 1);
    assert_eq!(visited_roots, 7);
    let mut ready = false;
    for _ in 0..512 {
        let progress = heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .advance_exact_resident_send_source_detach(
                    table.term_domain_lease(),
                    &mut session,
                    1,
                )
                .result
                .expect("one port cohort advances")
        });
        match progress {
            ResidentSendSourceDetachProgress::Pending => {}
            ResidentSendSourceDetachProgress::Ready => {
                ready = true;
                break;
            }
        }
    }
    assert!(ready, "the bounded detach reaches Ready");
    let sources = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope)
            .finish_exact_resident_send_source_detach(
                &mut process,
                table.term_domain_lease(),
                &mut session,
            )
            .result
            .expect("one ready port cohort finishes")
    });
    let (command_data, message_return, ordinary, seq) = sources.into_port_parts();
    assert_eq!(
        command_data.and_then(|data| data.as_portable_small()),
        Some(73)
    );
    assert_eq!(ordinary.len(), 2);
    let (seq_message, seq_token) = seq.expect("the live token emits one SEND source");
    let (label, _) = seq_token.into_parts();
    assert_eq!(label.as_portable_small(), Some(29));
    let mut message_roles = Vec::with_capacity(4);
    message_roles.push(message_return.expect("send/2 retains its exact message"));
    message_roles.extend(ordinary);
    message_roles.push(seq_message);
    for role in &message_roles {
        let fields = role
            .clone()
            .select_same_backing_roles(
                vec![
                    OwnedTermRolePath::root().tuple_field(0).unwrap(),
                    OwnedTermRolePath::root()
                        .tuple_field(1)
                        .unwrap()
                        .tuple_field(0)
                        .unwrap(),
                    OwnedTermRolePath::root()
                        .tuple_field(1)
                        .unwrap()
                        .tuple_field(1)
                        .unwrap(),
                ]
                .into_boxed_slice(),
            )
            .expect("every message role retains the command tuple")
            .into_roles();
        assert_eq!(fields[0].as_portable_small(), Some(11));
        assert_eq!(
            fields[1].as_portable_atom().map(|atom| atom.as_str()),
            Some("command")
        );
        assert_eq!(fields[2].as_portable_small(), Some(73));
    }
    assert_eq!(
        OwnedTermCohort::new(message_roles)
            .expect("all whole-message roles share one immutable backing")
            .len(),
        4
    );
    let rare = process
        .rare_opt()
        .expect("seq counters remain materialised");
    assert_eq!(rare.seq_trace_clock, 21);
    assert_eq!(rare.seq_trace_lastcnt, 5);
}

#[test]
fn noncommand_port_send_detach_has_no_command_or_send3_return_role() {
    let table = ProcessTable::new(Arc::new(AtomTable::default()));
    let identity_domain = table.identity_domain().clone();
    let pid = identity_domain
        .mint_pid(73, 0)
        .expect("fixture pid belongs to the process domain");
    let admission = Process::new_in_term_domain(
        identity_domain,
        pid,
        SpawnOpts::default(),
        table.term_domain_lease(),
    )
    .expect("fixture process allocation");
    let (mut process, mut heap) = admission.into_parts();
    let message = install_plan(
        &mut heap,
        table.term_domain_lease(),
        dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let sender = builder.small(11)?;
            let close = builder.atom(erly_symbols::Atom::known("close"))?;
            let message = builder.tuple(&[sender, close])?;
            builder.select_result(message)
        })
        .expect("port close fixture build plan"),
    );
    let mut session = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope)
            .start_exact_resident_port_send_source_detach(
                &process,
                table.term_domain_lease(),
                message,
                false,
                false,
                1,
                ResidentSendSeqTraceEffect::SuppressBeforeDelivery,
            )
            .expect("one noncommand port send starts its bounded detach")
    });
    assert_eq!(
        session.root_count(),
        1,
        "one ordinary trace role retains one source root"
    );
    let mut ready = false;
    for _ in 0..512 {
        let progress = heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .advance_exact_resident_send_source_detach(
                    table.term_domain_lease(),
                    &mut session,
                    1,
                )
                .result
                .expect("one noncommand port cohort advances")
        });
        match progress {
            ResidentSendSourceDetachProgress::Pending => {}
            ResidentSendSourceDetachProgress::Ready => {
                ready = true;
                break;
            }
        }
    }
    assert!(ready, "the bounded detach reaches Ready");
    let sources = heap.with_term_scope(|mut scope| {
        ProcessTermContext::new(&mut scope)
            .finish_exact_resident_send_source_detach(
                &mut process,
                table.term_domain_lease(),
                &mut session,
            )
            .result
            .expect("one ready noncommand port cohort finishes")
    });
    let (command_data, message_return, ordinary, seq) = sources.into_port_parts();
    assert!(command_data.is_none());
    assert!(message_return.is_none());
    assert_eq!(ordinary.len(), 1);
    assert!(seq.is_none());
}
