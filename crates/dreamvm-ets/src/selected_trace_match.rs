//! Selected trace match-spec compilation over one retained owned source.
//!
//! This module is deliberately separate from the legacy `Term` compiler. The
//! selected compiler consumes no process word and retains no Fragment locus.
//! Its program owns one immutable [`OwnedTerm`] source plus a qualified syntax
//! index whose node ordinals carry no storage authority.

use std::sync::atomic::AtomicU64;

mod compile;
pub use compile::*;
mod evaluate;
pub use evaluate::*;
mod program;
pub use program::*;
mod object_match;
pub use object_match::*;
mod opcodes;
pub use opcodes::*;
#[path = "selected_source_normalization.rs"]
mod selected_source_normalization;
use selected_source_normalization::{SourceNormalization, SourceNormalizationProgress};

pub(crate) use compile::SelectedTraceExpressionScope;
pub(crate) use opcodes::{
    selected_table_call_allowed, selected_trace_call_allowed_in_scope, selected_trace_call_opcode,
};
pub(crate) use program::{
    EventSlot, SourceIndexBuilder, SourceNodeId, SourceNodeKind, bounded_event_begins_node,
    parse_ets_dollar_var,
};

#[path = "selected_match_spec_test.rs"]
mod selected_match_spec_test;
pub use selected_match_spec_test::{
    SelectedMatchSpecTestFailure, SelectedMatchSpecTestProgress, SelectedMatchSpecTestWorkspace,
};

#[path = "selected_match_spec_lint.rs"]
mod selected_match_spec_lint;
pub use selected_match_spec_lint::{
    SelectedMatchSpecDiagnosticNodeCursor, SelectedMatchSpecDiagnosticNodeProgress,
    SelectedMatchSpecDiagnosticNodeRejection, SelectedMatchSpecLintDiagnostic,
    SelectedMatchSpecLintDialect, SelectedMatchSpecLintIndexedDiagnostics,
    SelectedMatchSpecLintProgress, SelectedMatchSpecLintReport, SelectedMatchSpecLintSeverity,
    SelectedMatchSpecLintWorkspace,
};

/// Maximum selected trace-pattern syntax nodes admitted by one program.
///
/// The bound is a correctness limit for the program index and every later
/// source-node cache. OTP independently reports system-limit for excessive
/// match-program compiler demand.
pub const MAX_SELECTED_TRACE_PATTERN_NODES: usize = 65_536;
pub(crate) const MAX_SELECTED_TRACE_VARIABLES: usize = 256;
pub(crate) static NEXT_SELECTED_TRACE_PROGRAM_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) static NEXT_SELECTED_TRACE_EVALUATION_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(name: &'static str) -> OwnedTermBoundedVisitEvent {
        OwnedTermBoundedVisitEvent::Atom(Atom::known(name))
    }

    fn small(value: i64) -> Vec<OwnedTermBoundedVisitEvent> {
        vec![OwnedTermBoundedVisitEvent::Small(value)]
    }

    fn tuple(children: Vec<Vec<OwnedTermBoundedVisitEvent>>) -> Vec<OwnedTermBoundedVisitEvent> {
        let mut events = vec![OwnedTermBoundedVisitEvent::BeginTuple {
            arity: children.len(),
        }];
        for child in children {
            events.extend(child);
        }
        events.push(OwnedTermBoundedVisitEvent::End);
        events
    }

    fn map(
        pairs: Vec<(
            Vec<OwnedTermBoundedVisitEvent>,
            Vec<OwnedTermBoundedVisitEvent>,
        )>,
    ) -> Vec<OwnedTermBoundedVisitEvent> {
        let mut events = vec![OwnedTermBoundedVisitEvent::BeginMap {
            pair_count: pairs.len(),
        }];
        for (key, value) in pairs {
            events.extend(key);
            events.extend(value);
        }
        events.push(OwnedTermBoundedVisitEvent::End);
        events
    }

    fn list(values: Vec<Vec<OwnedTermBoundedVisitEvent>>) -> Vec<OwnedTermBoundedVisitEvent> {
        let mut tail = vec![OwnedTermBoundedVisitEvent::Nil];
        for value in values.into_iter().rev() {
            let mut next = vec![OwnedTermBoundedVisitEvent::BeginCons];
            next.extend(value);
            next.extend(tail);
            next.push(OwnedTermBoundedVisitEvent::End);
            tail = next;
        }
        tail
    }

    fn clause(
        pattern: Vec<OwnedTermBoundedVisitEvent>,
        guards: Vec<Vec<OwnedTermBoundedVisitEvent>>,
        body: Vec<Vec<OwnedTermBoundedVisitEvent>>,
    ) -> Vec<OwnedTermBoundedVisitEvent> {
        tuple(vec![pattern, list(guards), list(body)])
    }

    fn call(
        operator: &'static str,
        arguments: Vec<Vec<OwnedTermBoundedVisitEvent>>,
    ) -> Vec<OwnedTermBoundedVisitEvent> {
        let mut fields = vec![vec![atom(operator)]];
        fields.extend(arguments);
        tuple(fields)
    }

    fn build_source_index(events: &[OwnedTermBoundedVisitEvent]) -> SourceIndexBuilder {
        let mut builder = SourceIndexBuilder::new();
        let bound = events.len().saturating_add(1);
        builder
            .reserve(SelectedTraceMatchCompileCapacity {
                nodes: bound,
                edges: bound,
                frames: bound,
                ..Default::default()
            })
            .unwrap();
        for event in events {
            builder.process(event).unwrap();
        }
        assert!(builder.frames.is_empty());
        assert!(builder.root.is_some());
        builder
    }

    fn validate_builder(
        builder: &mut SourceIndexBuilder,
        target: TraceMatchSpecTarget,
    ) -> Result<usize, SelectedTraceMatchCompileRejection> {
        let root = builder.root.unwrap();
        let mut tasks = vec![ValidationTask::ClauseList(root)];
        let mut bindings = Vec::with_capacity(MAX_SELECTED_TRACE_VARIABLES);
        let labels = (0..MAX_SELECTED_TRACE_VARIABLES as u32).collect::<Vec<_>>();
        let mut generation = 0;
        let mut work = 0;
        while let Some(task) = tasks.pop() {
            required_variable_capacity(builder, task)?;
            let expansion = validation_expansion(builder, target, false, None, &[], task)?;
            install_validation_opcode(
                builder,
                &mut bindings,
                &mut generation,
                &labels,
                target,
                false,
                task,
            )?;
            if let Some(second) = expansion[1] {
                tasks.push(second);
            }
            if let Some(first) = expansion[0] {
                tasks.push(first);
            }
            work += 1;
        }
        Ok(work)
    }

    #[test]
    fn replacement_key_proof_distinguishes_local_fun_generation() {
        let fun = |uniq| {
            vec![
                OwnedTermBoundedVisitEvent::BeginFun(OwnedTermFunHeader {
                    kind: dreamvm_term::FunKind::Local,
                    module: Atom::known("erlang"),
                    function: Atom::known("self"),
                    arity: 0,
                    fun_label: 1,
                    index: 1,
                    old_index: 1,
                    old_uniq: 7,
                    new_uniq: Some([uniq; 16]),
                    creator: None,
                    env_len: 0,
                }),
                OwnedTermBoundedVisitEvent::End,
            ]
        };
        for (replacement_uniq, accepted) in [(1, true), (2, false)] {
            let events = list(vec![clause(
                tuple(vec![fun(1)]),
                vec![],
                vec![call("const", vec![tuple(vec![fun(replacement_uniq)])])],
            )]);
            let builder = build_source_index(&events);
            let (clause, _) = builder.two_children(builder.root.unwrap()).unwrap();
            let (pattern, _, body) = builder.three_children(clause).unwrap();
            let mut tasks = vec![ValidationTask::ReplaceBody { pattern, body }];
            let mut result = Ok(());
            let mut steps = 0;
            while let Some(task) = tasks.pop() {
                steps += 1;
                match replace_key_expansion(&builder, &events, 1, task) {
                    Ok(expansion) => {
                        if let Some(second) = expansion[1] {
                            tasks.push(second);
                        }
                        if let Some(first) = expansion[0] {
                            tasks.push(first);
                        }
                    }
                    Err(rejection) => {
                        result = Err(rejection);
                        break;
                    }
                }
            }
            assert_eq!(result.is_ok(), accepted);
            assert!(steps <= events.len());
        }
    }

    fn synthetic_program(
        events: Vec<OwnedTermBoundedVisitEvent>,
        target: TraceMatchSpecTarget,
    ) -> Arc<SelectedTraceMatchProgram> {
        let mut builder = build_source_index(&events);
        validate_builder(&mut builder, target).unwrap();
        Arc::new(SelectedTraceMatchProgram {
            identity: NEXT_SELECTED_TRACE_PROGRAM_ID.fetch_add(1, Ordering::Relaxed),
            source: OwnedTerm::portable_nil(),
            original_source: None,
            target,
            backtrace_depth: 8,
            nodes: builder.nodes,
            edges: builder.edges,
            root: builder.root.unwrap(),
            variable_slots: MAX_SELECTED_TRACE_VARIABLES,
            variable_labels: (0..MAX_SELECTED_TRACE_VARIABLES as u32).collect(),
            ets_pattern: false,
            ets_object: false,
            ets_match_spec: false,
            ets_replace_keypos: None,
            ets_ordered_bounds: false,
            ets_events: None,
            ets_node_owners: Vec::new(),
        })
    }

    fn synthetic_ets_program(
        events: Vec<OwnedTermBoundedVisitEvent>,
        pattern: bool,
    ) -> Arc<SelectedTraceMatchProgram> {
        let mut builder = build_source_index(&events);
        let mut labels = Vec::with_capacity(MAX_SELECTED_TRACE_VARIABLES);
        if pattern {
            let mut tasks = vec![ValidationTask::Pattern {
                node: builder.root.unwrap(),
                ground_map_key: false,
            }];
            while let Some(task) = tasks.pop() {
                let expansion = validation_expansion(
                    &builder,
                    TraceMatchSpecTarget::Call,
                    false,
                    None,
                    &[],
                    task,
                )
                .unwrap();
                if let ValidationTask::Pattern { node, .. } = task {
                    let opcode = ets_pattern_opcode_for(&builder, node).unwrap();
                    builder.nodes[node.0 as usize].pattern_opcode = Some(opcode);
                    if let SelectedTracePatternOpcode::Bind(label) = opcode
                        && let Err(index) = labels.binary_search(&label)
                    {
                        labels.insert(index, label);
                    }
                }
                if let Some(second) = expansion[1] {
                    tasks.push(second);
                }
                if let Some(first) = expansion[0] {
                    tasks.push(first);
                }
            }
        }
        Arc::new(SelectedTraceMatchProgram {
            identity: NEXT_SELECTED_TRACE_PROGRAM_ID.fetch_add(1, Ordering::Relaxed),
            source: OwnedTerm::portable_nil(),
            original_source: None,
            target: TraceMatchSpecTarget::Call,
            backtrace_depth: 8,
            nodes: builder.nodes,
            edges: builder.edges,
            root: builder.root.unwrap(),
            variable_slots: labels.len(),
            variable_labels: labels,
            ets_pattern: pattern,
            ets_object: !pattern,
            ets_match_spec: false,
            ets_replace_keypos: None,
            ets_ordered_bounds: false,
            ets_events: Some(events),
            ets_node_owners: Vec::new(),
        })
    }

    fn synthetic_ets_match(
        pattern: Vec<OwnedTermBoundedVisitEvent>,
        object: Vec<OwnedTermBoundedVisitEvent>,
    ) -> bool {
        let pattern = synthetic_ets_program(pattern, true);
        let object = synthetic_ets_program(object, false);
        let mut matcher = SelectedEtsPatternMatchWorkspace::new(pattern, object).unwrap();
        loop {
            match matcher.resume(1).unwrap() {
                SelectedEtsPatternMatchProgress::Pending { .. } => {}
                SelectedEtsPatternMatchProgress::NeedCapacity { required, .. } => {
                    matcher.reserve_capacity(required).unwrap();
                }
                SelectedEtsPatternMatchProgress::Ready { matched, .. } => return matched,
            }
        }
    }

    #[test]
    fn completed_ets_bindings_keep_numeric_slots_and_object_owner() {
        use OwnedTermBoundedVisitEvent as Event;
        let pattern = synthetic_ets_program(
            vec![
                Event::BeginTuple { arity: 3 },
                Event::Atom(Atom::known("$1000000")),
                Event::Atom(Atom::known("$2")),
                Event::Atom(Atom::known("$2")),
                Event::End,
            ],
            true,
        );
        let object = synthetic_ets_program(
            vec![
                Event::BeginTuple { arity: 3 },
                Event::Small(10),
                Event::Small(20),
                Event::Small(20),
                Event::End,
            ],
            false,
        );
        let mut matcher = SelectedEtsPatternMatchWorkspace::new(pattern, object).unwrap();
        assert!(matcher.binding_node(2).is_none());
        loop {
            match matcher.resume(1).unwrap() {
                SelectedEtsPatternMatchProgress::NeedCapacity { required, .. } => {
                    matcher.reserve_capacity(required).unwrap();
                }
                SelectedEtsPatternMatchProgress::Pending { .. } => {}
                SelectedEtsPatternMatchProgress::Ready { matched, .. } => {
                    assert!(matched);
                    break;
                }
            }
        }
        assert_eq!(matcher.binding_slot_count(), 2);
        assert!(matcher.binding_node(2).is_none());
        let program = matcher.object_program();
        assert!(matches!(
            program.program_node_shape(matcher.binding_node(0).unwrap()),
            Some(SelectedTraceProgramNodeShape::Small(20))
        ));
        assert!(matches!(
            program.program_node_shape(matcher.binding_node(1).unwrap()),
            Some(SelectedTraceProgramNodeShape::Small(10))
        ));
    }

    fn resume_object_compile(
        compiler: &mut SelectedTraceMatchCompileWorkspace,
    ) -> Arc<SelectedTraceMatchProgram> {
        loop {
            match compiler.resume(1).unwrap() {
                SelectedTraceMatchCompileProgress::Pending { .. } => {}
                SelectedTraceMatchCompileProgress::NeedSourceBuild { .. } => {
                    let plan = compiler
                        .take_source_build()
                        .expect("retained normalization plan");

                    compiler
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                    compiler.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchCompileProgress::Ready { program, .. } => return program,
            }
        }
    }

    fn resume_object_match(matcher: &mut SelectedEtsPatternMatchWorkspace) -> bool {
        loop {
            match matcher.resume(1).unwrap() {
                SelectedEtsPatternMatchProgress::Pending { .. } => {}
                SelectedEtsPatternMatchProgress::NeedCapacity { required, .. } => {
                    matcher.reserve_capacity(required).unwrap();
                }
                SelectedEtsPatternMatchProgress::Ready { matched, .. } => return matched,
            }
        }
    }

    #[test]
    fn completed_ets_object_match_recycles_only_unshared_index_storage() {
        let mut compiler = SelectedTraceMatchCompileWorkspace::new_ets_object(
            OwnedTerm::portable_atom(Atom::known("first")),
        );
        let first_program = resume_object_compile(&mut compiler);
        let node_capacity = first_program.nodes.capacity();
        let edge_capacity = first_program.edges.capacity();
        let event_capacity = first_program
            .ets_events
            .as_ref()
            .expect("ETS object events")
            .capacity();
        let owner_capacity = first_program.ets_node_owners.capacity();
        let pattern = synthetic_ets_program(vec![atom("_")], true);
        let mut matcher = SelectedEtsPatternMatchWorkspace::new(pattern, first_program).unwrap();
        assert!(resume_object_match(&mut matcher));

        assert!(compiler.recycle_completed_ets_object(matcher));
        assert!(compiler.builder.nodes.capacity() >= node_capacity);
        assert!(compiler.builder.edges.capacity() >= edge_capacity);
        assert!(compiler.ets_events.capacity() >= event_capacity);
        assert!(compiler.ets_node_owners.capacity() >= owner_capacity);

        compiler
            .prepare_next_ets_object(OwnedTerm::portable_atom(Atom::known("second")))
            .unwrap();
        let second_program = resume_object_compile(&mut compiler);
        assert_eq!(second_program.node_count(), 1);
        assert!(matches!(
            second_program.program_node_shape(SelectedTraceProgramNode {
                program: second_program.identity,
                ordinal: second_program.root.0,
            }),
            Some(SelectedTraceProgramNodeShape::Atom(atom)) if atom.as_str() == "second"
        ));

        let mut shared_compiler = SelectedTraceMatchCompileWorkspace::new_ets_object(
            OwnedTerm::portable_atom(Atom::known("shared")),
        );
        let shared_program = resume_object_compile(&mut shared_compiler);
        let observer = Arc::clone(&shared_program);
        let pattern = synthetic_ets_program(vec![atom("_")], true);
        let mut matcher = SelectedEtsPatternMatchWorkspace::new(pattern, shared_program).unwrap();
        assert!(resume_object_match(&mut matcher));
        assert!(!shared_compiler.recycle_completed_ets_object(matcher));
        assert_eq!(observer.node_count(), 1);
        assert!(matches!(
            observer.program_node_shape(SelectedTraceProgramNode {
                program: observer.identity,
                ordinal: observer.root.0,
            }),
            Some(SelectedTraceProgramNodeShape::Atom(atom)) if atom.as_str() == "shared"
        ));
        shared_compiler
            .prepare_next_ets_object(OwnedTerm::portable_nil())
            .unwrap();
        assert!(resume_object_compile(&mut shared_compiler).ets_object);
    }

    fn compile_real(
        source: OwnedTerm,
    ) -> Result<Arc<SelectedTraceMatchProgram>, SelectedTraceMatchCompileFailure> {
        let mut workspace =
            SelectedTraceMatchCompileWorkspace::new(source, TraceMatchSpecTarget::Call);
        loop {
            match workspace.resume(1)? {
                SelectedTraceMatchCompileProgress::Pending { .. } => {}
                SelectedTraceMatchCompileProgress::NeedSourceBuild { .. } => {
                    let plan = workspace
                        .take_source_build()
                        .expect("retained normalization plan");

                    workspace
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                    workspace.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchCompileProgress::Ready { program, .. } => return Ok(program),
            }
        }
    }

    #[test]
    fn standalone_ets_pattern_compiles_and_matches_without_a_trace_clause() {
        let mut compiler = SelectedTraceMatchCompileWorkspace::new_ets_pattern(
            OwnedTerm::portable_atom(Atom::known("_")),
        );
        let program = loop {
            match compiler.resume(1).unwrap() {
                SelectedTraceMatchCompileProgress::Pending { .. } => {}
                SelectedTraceMatchCompileProgress::NeedSourceBuild { .. } => {
                    let plan = compiler
                        .take_source_build()
                        .expect("retained normalization plan");

                    compiler
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                    compiler.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchCompileProgress::Ready { program, .. } => break program,
            }
        };
        assert!(program.is_ets_pattern());
        let mut evaluation = SelectedTraceMatchEvaluationWorkspace::new(program);
        loop {
            match evaluation.resume(1).unwrap() {
                SelectedTraceMatchEvaluationProgress::Pending { .. } => {}
                SelectedTraceMatchEvaluationProgress::NeedCapacity { required, .. } => {
                    evaluation.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchEvaluationProgress::NeedSemantic { .. } => {
                    panic!("wildcard pattern needs no semantic reply")
                }
                SelectedTraceMatchEvaluationProgress::Ready { outcome, .. } => {
                    assert!(outcome.emit);
                    break;
                }
            }
        }
    }

    #[test]
    fn ets_object_pattern_reuses_tuple_binding_and_nested_map_subset() {
        let repeated = || {
            tuple(vec![
                vec![atom("repeat")],
                vec![atom("$1")],
                vec![atom("$1")],
            ])
        };
        assert!(synthetic_ets_match(
            repeated(),
            tuple(vec![
                vec![atom("repeat")],
                vec![atom("red")],
                vec![atom("red")]
            ])
        ));
        assert!(!synthetic_ets_match(
            repeated(),
            tuple(vec![
                vec![atom("repeat")],
                vec![atom("red")],
                vec![atom("blue")]
            ])
        ));

        let compound_key = || tuple(vec![vec![atom("key")], vec![atom("$256")]]);
        let pattern = || {
            tuple(vec![
                vec![atom("nested")],
                map(vec![(compound_key(), vec![atom("$1")])]),
                vec![atom("$1")],
            ])
        };
        let matching = tuple(vec![
            vec![atom("nested")],
            map(vec![
                (compound_key(), vec![atom("red")]),
                (vec![atom("extra")], small(2)),
            ]),
            vec![atom("red")],
        ]);
        let mismatching = tuple(vec![
            vec![atom("nested")],
            map(vec![(compound_key(), vec![atom("blue")])]),
            vec![atom("red")],
        ]);
        assert!(synthetic_ets_match(pattern(), matching));
        assert!(!synthetic_ets_match(pattern(), mismatching));
    }

    fn true_outcome() -> SelectedTraceBodyOutcome {
        SelectedTraceBodyOutcome {
            emit: true,
            result_slot: Some(0),
            return_trace: false,
            exception_trace: false,
            silent: None,
            flag_actions: Vec::new().into_boxed_slice(),
        }
    }

    fn next_semantic(
        workspace: &mut SelectedTraceMatchEvaluationWorkspace,
        total_work: &mut usize,
    ) -> SelectedTraceSemanticRequest {
        loop {
            match workspace.resume(1).unwrap() {
                SelectedTraceMatchEvaluationProgress::Pending { work_charged } => {
                    *total_work += work_charged;
                }
                SelectedTraceMatchEvaluationProgress::NeedCapacity {
                    work_charged,
                    required,
                } => {
                    *total_work += work_charged;
                    workspace.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchEvaluationProgress::NeedSemantic {
                    work_charged,
                    request,
                } => {
                    *total_work += work_charged;
                    return request;
                }
                SelectedTraceMatchEvaluationProgress::Ready { .. } => {
                    panic!("expected one semantic request")
                }
            }
        }
    }

    #[test]
    fn empty_spec_compiles_with_exact_no_growth_resume() {
        let program = compile_real(OwnedTerm::portable_nil()).unwrap();
        assert_eq!(program.node_count(), 1);
        assert_eq!(program.target(), TraceMatchSpecTarget::Call);
    }

    #[test]
    fn malformed_source_is_recovered_before_publication() {
        let source = OwnedTerm::portable_atom(Atom::known("not_a_match_spec"));
        let mut workspace =
            SelectedTraceMatchCompileWorkspace::new(source, TraceMatchSpecTarget::Call);
        let failure = loop {
            match workspace.resume(1) {
                Ok(SelectedTraceMatchCompileProgress::Pending { .. }) => {}
                Ok(SelectedTraceMatchCompileProgress::NeedSourceBuild { .. }) => {
                    let plan = workspace
                        .take_source_build()
                        .expect("retained normalization plan");

                    workspace
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                Ok(SelectedTraceMatchCompileProgress::NeedCapacity { required, .. }) => {
                    workspace.reserve_capacity(required).unwrap();
                }
                Ok(SelectedTraceMatchCompileProgress::Ready { .. }) => {
                    panic!("malformed source published")
                }
                Err(failure) => break failure,
            }
        };
        assert!(matches!(
            failure.rejection,
            SelectedTraceMatchCompileRejection::Invalid(_)
        ));
        let recovered = workspace.recover_failed_source().unwrap();
        assert_eq!(
            recovered.as_portable_atom().map(Atom::as_str),
            Some("not_a_match_spec")
        );
    }

    #[test]
    fn bound_variables_are_admitted_and_unbound_uses_are_rejected() {
        let accepted = list(vec![clause(
            vec![atom("$0")],
            Vec::new(),
            vec![vec![atom("$0")]],
        )]);
        let mut accepted = build_source_index(&accepted);
        validate_builder(&mut accepted, TraceMatchSpecTarget::Call).unwrap();

        let rejected = list(vec![clause(
            vec![atom("$1")],
            Vec::new(),
            vec![vec![atom("$2")]],
        )]);
        let mut rejected = build_source_index(&rejected);
        assert!(matches!(
            validate_builder(&mut rejected, TraceMatchSpecTarget::Call),
            Err(SelectedTraceMatchCompileRejection::Invalid(
                "match-spec expression uses an unbound variable"
            ))
        ));

        let over_bound = list(vec![clause(
            tuple(
                (0..=MAX_SELECTED_TRACE_VARIABLES)
                    .map(|label| {
                        vec![OwnedTermBoundedVisitEvent::Atom(
                            Atom::from_utf8(format!("${label}").as_bytes()).unwrap(),
                        )]
                    })
                    .collect(),
            ),
            Vec::new(),
            vec![vec![atom("true")]],
        )]);
        let mut over_bound = build_source_index(&over_bound);
        assert!(matches!(
            validate_builder(&mut over_bound, TraceMatchSpecTarget::Call),
            Err(SelectedTraceMatchCompileRejection::SystemLimit)
        ));
    }

    fn owned_sparse_table_spec(second_clause_unbound: bool) -> OwnedTerm {
        use dreamvm_term::PreparedTermBuildPlan;
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let label = builder.atom(Atom::known("$2147483647"))?;
            let guard_name = builder.atom(Atom::known("is_integer"))?;
            let guard = builder.tuple(&[guard_name, label])?;
            let nil = builder.nil()?;
            let guards = builder.cons(guard, nil)?;
            let body = builder.cons(label, nil)?;
            let first = builder.tuple(&[label, guards, body])?;
            let tail = if second_clause_unbound {
                let wildcard = builder.atom(Atom::known("_"))?;
                let second_body = builder.cons(label, nil)?;
                let second = builder.tuple(&[wildcard, nil, second_body])?;
                builder.cons(second, nil)?
            } else {
                nil
            };
            let source = builder.cons(first, tail)?;
            builder.select_result(source)
        })
        .unwrap();
        materialize_compiler_source(plan)
    }

    fn materialize_compiler_source(plan: dreamvm_term::PreparedTermBuildPlan) -> OwnedTerm {
        use dreamvm_term::{
            RegionSetFragmentInstallVHeapBase, RegionSetOwner, TermBuildRootMap, VmIdentityDomain,
            VmIdentityRuntimeOwner,
        };

        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = RegionSetOwner::new_empty(&lease).unwrap();
        let atoms = dreamvm_atom_table::AtomTable::new(128);
        let plan = plan
            .prepare_same_vm_process_term_build(
                |atom: Atom| atoms.intern(atom.as_str()),
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            )
            .unwrap();
        let installed = heap
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        heap.detach_term(&lease, installed.exported_root)
            .unwrap()
            .into_owned()
            .unwrap()
    }

    #[test]
    fn normalized_map_key_collision_is_a_retained_typed_refusal() {
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let head = builder.atom(Atom::known("$25"))?;
            let first_key = builder.atom(Atom::known("$0"))?;
            let alias_key = builder.atom(Atom::known("$4294967296"))?;
            let first = builder.atom(Atom::known("zero"))?;
            let alias = builder.atom(Atom::known("wrapped"))?;
            let map = builder.canonical_map(
                &[(first_key, first), (alias_key, alias)],
                dreamvm_term::CanonicalMapBuildBudget::new(2, 16, usize::MAX, usize::MAX),
            )?;
            let constant = builder.atom(Atom::known("const"))?;
            let expression = builder.tuple(&[constant, map])?;
            let nil = builder.nil()?;
            let body = builder.cons(expression, nil)?;
            let clause = builder.tuple(&[head, nil, body])?;
            let source = builder.cons(clause, nil)?;
            builder.select_result(source)
        })
        .unwrap();
        let mut compiler = SelectedTraceMatchCompileWorkspace::new_ets_match_spec(
            materialize_compiler_source(plan),
        );
        let failure = loop {
            match compiler.resume(1) {
                Ok(SelectedTraceMatchCompileProgress::Pending { .. }) => {}
                Ok(SelectedTraceMatchCompileProgress::NeedCapacity { required, .. }) => {
                    compiler.reserve_capacity(required).unwrap();
                }
                Ok(
                    SelectedTraceMatchCompileProgress::NeedSourceBuild { .. }
                    | SelectedTraceMatchCompileProgress::Ready { .. },
                ) => {
                    panic!("colliding source must not publish a shortened canonical map")
                }
                Err(failure) => break failure,
            }
        };
        assert_eq!(
            failure.rejection,
            SelectedTraceMatchCompileRejection::Invalid(
                "match-variable rewriting collapses map keys",
            )
        );
        assert!(failure.work_charged > 0);
        assert!(compiler.recover_failed_source().is_some());
    }

    #[test]
    fn sparse_table_label_survives_full_compile_and_evaluate() {
        const LABEL: u32 = 0;
        let mut compiler =
            SelectedTraceMatchCompileWorkspace::new_ets_match_spec(owned_sparse_table_spec(false));
        let program = loop {
            match compiler.resume(1).unwrap() {
                SelectedTraceMatchCompileProgress::Pending { .. } => {}
                SelectedTraceMatchCompileProgress::NeedSourceBuild { .. } => {
                    let plan = compiler
                        .take_source_build()
                        .expect("retained normalization plan");

                    compiler
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                    compiler.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchCompileProgress::Ready { program, .. } => break program,
            }
        };
        assert_eq!(program.variable_slots, 1);
        assert_eq!(program.variable_labels, [LABEL]);

        let mut evaluation = SelectedTraceMatchEvaluationWorkspace::new_ets_select(program);
        let mut work = 0;
        let guard = next_semantic(&mut evaluation, &mut work);
        assert_eq!(evaluation.variable_slot_count(), 1);
        assert!(evaluation.variable_input_path(LABEL).is_some());
        assert!(evaluation.variable_input_path(2_147_483_647).is_none());
        assert_eq!(
            evaluation.variable_input_path_at_slot(0),
            evaluation.variable_input_path(LABEL)
        );
        assert!(evaluation.variable_input_path_at_slot(1).is_none());
        let guard_recipe = match guard.operation() {
            SelectedTraceSemanticOperation::EvaluateGuard { recipe } => recipe,
            _ => panic!("expected guard over the sparse variable"),
        };
        let guard_view = evaluation.value_recipe(guard_recipe).unwrap();
        assert_eq!(
            guard_view.opcode,
            SelectedTraceValueRecipeOpcode::Call(SelectedTraceCallOpcode::IsInteger)
        );
        let guard_input = evaluation.value_recipe(guard_view.operands[0]).unwrap();
        let SelectedTraceValueRecipeOpcode::Input(path) = guard_input.opcode else {
            panic!("guard did not read the sparse head binding")
        };
        assert_eq!(
            evaluation.input_path_root(path),
            Some(SelectedTraceInputRole::MatchedObject)
        );
        evaluation.accept_reply(guard.reply_boolean(true)).unwrap();

        let body = next_semantic(&mut evaluation, &mut work);
        let body_recipe = match body.operation() {
            SelectedTraceSemanticOperation::EvaluateBody { recipe } => recipe,
            _ => panic!("expected table result over the sparse variable"),
        };
        let body_view = evaluation.value_recipe(body_recipe).unwrap();
        assert_eq!(body_view.opcode, SelectedTraceValueRecipeOpcode::Sequence);
        let body_input = evaluation.value_recipe(body_view.operands[0]).unwrap();
        let SelectedTraceValueRecipeOpcode::Input(path) = body_input.opcode else {
            panic!("body did not read the sparse head binding")
        };
        assert_eq!(
            evaluation.input_path_root(path),
            Some(SelectedTraceInputRole::MatchedObject)
        );
        evaluation
            .accept_reply(body.reply_body(true_outcome()))
            .unwrap();
        assert!(matches!(
            evaluation.resume(1).unwrap(),
            SelectedTraceMatchEvaluationProgress::Ready { .. }
        ));
    }

    #[test]
    fn sparse_table_binding_does_not_leak_to_the_next_clause() {
        let mut compiler =
            SelectedTraceMatchCompileWorkspace::new_ets_match_spec(owned_sparse_table_spec(true));
        let rejection = loop {
            match compiler.resume(1) {
                Ok(SelectedTraceMatchCompileProgress::Pending { .. }) => {}
                Ok(SelectedTraceMatchCompileProgress::NeedSourceBuild { .. }) => {
                    let plan = compiler
                        .take_source_build()
                        .expect("retained normalization plan");

                    compiler
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                Ok(SelectedTraceMatchCompileProgress::NeedCapacity { required, .. }) => {
                    compiler.reserve_capacity(required).unwrap();
                }
                Ok(SelectedTraceMatchCompileProgress::Ready { .. }) => {
                    panic!("unbound second-clause variable compiled")
                }
                Err(failure) => break failure.rejection,
            }
        };
        assert_eq!(
            rejection,
            SelectedTraceMatchCompileRejection::Invalid(
                "match-spec expression uses an unbound variable"
            )
        );
    }

    #[test]
    fn expression_nesting_limit_excludes_literal_graphs_and_siblings() {
        let nested_or = |depth| {
            let mut events = Vec::new();
            for _ in 0..depth {
                events.push(OwnedTermBoundedVisitEvent::BeginTuple { arity: 3 });
                events.push(atom("or"));
            }
            events.push(atom("true"));
            for _ in 0..depth {
                events.push(atom("true"));
                events.push(OwnedTermBoundedVisitEvent::End);
            }
            events
        };
        let specification = |guards| list(vec![clause(vec![atom("_")], guards, Vec::new())]);
        let accepted = specification(vec![nested_or(MAX_SELECTED_EXPRESSION_DESCENTS)]);
        validate_builder(
            &mut build_source_index(&accepted),
            TraceMatchSpecTarget::Call,
        )
        .unwrap();

        let rejected = specification(vec![nested_or(5000)]);
        assert!(matches!(
            validate_builder(
                &mut build_source_index(&rejected),
                TraceMatchSpecTarget::Call
            ),
            Err(SelectedTraceMatchCompileRejection::SystemLimit)
        ));
        let literal = specification(vec![call(
            "is_tuple",
            vec![call("const", vec![nested_or(5000)])],
        )]);
        validate_builder(
            &mut build_source_index(&literal),
            TraceMatchSpecTarget::Call,
        )
        .unwrap();

        let siblings = specification((0..5000).map(|_| vec![atom("true")]).collect());
        validate_builder(
            &mut build_source_index(&siblings),
            TraceMatchSpecTarget::Call,
        )
        .unwrap();
    }

    #[test]
    fn trace_actions_are_body_only_and_empty_bodies_remain_legal() {
        let message = call("message", vec![vec![atom("true")]]);
        let guarded = list(vec![clause(
            vec![atom("_")],
            vec![message],
            vec![vec![atom("true")]],
        )]);
        let mut guarded = build_source_index(&guarded);
        assert!(matches!(
            validate_builder(&mut guarded, TraceMatchSpecTarget::Call),
            Err(SelectedTraceMatchCompileRejection::Invalid(
                "trace action found in match-spec guard"
            ))
        ));

        let actions = [
            call("message", vec![vec![atom("true")]]),
            call("set_seq_token", vec![vec![atom("label")], small(17)]),
            call("get_seq_token", Vec::new()),
            call("return_trace", Vec::new()),
            call("exception_trace", Vec::new()),
            call("display", vec![vec![atom("$0")]]),
            call("silent", vec![vec![atom("true")]]),
            call("enable_trace", vec![vec![atom("call")]]),
            call("enable_trace", vec![vec![atom("$0")], vec![atom("call")]]),
            call("disable_trace", vec![vec![atom("call")]]),
            call("disable_trace", vec![vec![atom("$0")], vec![atom("call")]]),
            call(
                "trace",
                vec![list(Vec::new()), list(vec![vec![atom("call")]])],
            ),
            call(
                "trace",
                vec![
                    vec![atom("$0")],
                    list(Vec::new()),
                    list(vec![vec![atom("call")]]),
                ],
            ),
            call("caller", Vec::new()),
            call("caller_line", Vec::new()),
            call("current_stacktrace", Vec::new()),
            call("current_stacktrace", vec![small(5)]),
            call("process_dump", Vec::new()),
        ];
        let body = list(vec![clause(
            vec![atom("$0")],
            Vec::new(),
            actions.into_iter().collect(),
        )]);
        let mut body = build_source_index(&body);
        validate_builder(&mut body, TraceMatchSpecTarget::Call).unwrap();

        let empty = list(vec![clause(vec![atom("_")], Vec::new(), Vec::new())]);
        let mut empty = build_source_index(&empty);
        validate_builder(&mut empty, TraceMatchSpecTarget::Receive).unwrap();
    }

    #[test]
    fn dynamic_element_and_trace_special_form_constraints_match_otp() {
        let accepted = list(vec![clause(
            vec![atom("$0")],
            vec![
                call("is_seq_trace", Vec::new()),
                call("get_tcw", Vec::new()),
            ],
            vec![
                call("set_tcw", vec![small(0)]),
                call("element", vec![vec![atom("$0")], vec![atom("$_")]]),
            ],
        )]);
        let mut accepted = build_source_index(&accepted);
        validate_builder(&mut accepted, TraceMatchSpecTarget::Call).unwrap();

        // OTP guard_tab marks set_tcw/1 DBIF_TRACE_BODY only.
        let rejected_guard = list(vec![clause(
            vec![atom("_")],
            vec![call("set_tcw", vec![small(0)])],
            vec![vec![atom("true")]],
        )]);
        let mut rejected_guard = build_source_index(&rejected_guard);
        assert!(matches!(
            validate_builder(&mut rejected_guard, TraceMatchSpecTarget::Call),
            Err(SelectedTraceMatchCompileRejection::Invalid(
                "trace action found in match-spec guard"
            ))
        ));

        for depth in [small(-1), vec![atom("$0")]] {
            let rejected = list(vec![clause(
                vec![atom("$0")],
                Vec::new(),
                vec![call("current_stacktrace", vec![depth])],
            )]);
            let mut rejected = build_source_index(&rejected);
            assert!(matches!(
                validate_builder(&mut rejected, TraceMatchSpecTarget::Call),
                Err(SelectedTraceMatchCompileRejection::Invalid(
                    "current_stacktrace depth must be a nonnegative small integer"
                ))
            ));
        }
    }

    #[test]
    fn every_trace_call_opcode_and_target_gate_is_pinned() {
        use SelectedTraceCallOpcode as Op;
        let rows = [
            ("const", 1, Op::Constant),
            ("element", 2, Op::Element),
            ("+", 2, Op::Add),
            ("-", 2, Op::Subtract),
            ("*", 2, Op::Multiply),
            ("/", 2, Op::FloatDivide),
            ("div", 2, Op::IntegerDivide),
            ("rem", 2, Op::Remainder),
            ("+", 1, Op::UnaryPlus),
            ("-", 1, Op::UnaryMinus),
            ("band", 2, Op::BitAnd),
            ("bor", 2, Op::BitOr),
            ("bxor", 2, Op::BitXor),
            ("bnot", 1, Op::BitNot),
            ("bsl", 2, Op::BitShiftLeft),
            ("bsr", 2, Op::BitShiftRight),
            ("abs", 1, Op::Absolute),
            ("float", 1, Op::Float),
            ("round", 1, Op::Round),
            ("trunc", 1, Op::Truncate),
            ("ceil", 1, Op::Ceiling),
            ("floor", 1, Op::Floor),
            ("hd", 1, Op::Head),
            ("tl", 1, Op::Tail),
            ("length", 1, Op::Length),
            ("size", 1, Op::Size),
            ("tuple_size", 1, Op::TupleSize),
            ("byte_size", 1, Op::ByteSize),
            ("bit_size", 1, Op::BitSize),
            ("map_size", 1, Op::MapSize),
            ("map_get", 2, Op::MapGet),
            ("node", 0, Op::NodeSelf),
            ("node", 1, Op::Node),
            ("self", 0, Op::SelfPid),
            ("min", 2, Op::Minimum),
            ("max", 2, Op::Maximum),
            ("binary_part", 2, Op::BinaryPart2),
            ("binary_part", 3, Op::BinaryPart3),
            ("andalso", 1, Op::AndAlso),
            ("orelse", 1, Op::OrElse),
            ("==", 2, Op::Equal),
            ("/=", 2, Op::NotEqual),
            ("=:=", 2, Op::ExactEqual),
            ("=/=", 2, Op::ExactNotEqual),
            ("<", 2, Op::Less),
            (">", 2, Op::Greater),
            ("=<", 2, Op::LessEqual),
            (">=", 2, Op::GreaterEqual),
            ("is_integer", 1, Op::IsInteger),
            ("is_integer", 3, Op::IsIntegerRange),
            ("is_atom", 1, Op::IsAtom),
            ("is_bitstring", 1, Op::IsBitstring),
            ("is_float", 1, Op::IsFloat),
            ("is_list", 1, Op::IsList),
            ("is_tuple", 1, Op::IsTuple),
            ("is_binary", 1, Op::IsBinary),
            ("is_pid", 1, Op::IsPid),
            ("is_number", 1, Op::IsNumber),
            ("is_reference", 1, Op::IsReference),
            ("is_port", 1, Op::IsPort),
            ("is_function", 1, Op::IsFunction),
            ("is_function", 2, Op::IsFunctionArity),
            ("is_record", 3, Op::IsRecord),
            ("is_map", 1, Op::IsMap),
            ("is_map_key", 2, Op::IsMapKey),
            ("is_boolean", 1, Op::IsBoolean),
            ("not", 1, Op::Not),
            ("and", 1, Op::And),
            ("or", 1, Op::Or),
            ("xor", 2, Op::Xor),
            ("get_tcw", 0, Op::GetTraceControlWord),
            ("set_tcw", 1, Op::SetTraceControlWord),
            ("message", 1, Op::Message),
            ("is_seq_trace", 0, Op::IsSequentialTrace),
            ("set_seq_token", 2, Op::SetSequentialTraceToken),
            ("get_seq_token", 0, Op::GetSequentialTraceToken),
            ("return_trace", 0, Op::ReturnTrace),
            ("exception_trace", 0, Op::ExceptionTrace),
            ("display", 1, Op::Display),
            ("silent", 1, Op::Silent),
            ("enable_trace", 1, Op::EnableTrace),
            ("enable_trace", 2, Op::EnableTraceFor),
            ("disable_trace", 1, Op::DisableTrace),
            ("disable_trace", 2, Op::DisableTraceFor),
            ("trace", 2, Op::Trace),
            ("trace", 3, Op::TraceFor),
            ("caller", 0, Op::Caller),
            ("caller_line", 0, Op::CallerLine),
            ("current_stacktrace", 0, Op::CurrentStacktrace),
            ("current_stacktrace", 1, Op::CurrentStacktrace),
            ("process_dump", 0, Op::ProcessDump),
        ];
        for (name, arity, expected) in rows {
            assert_eq!(
                selected_trace_call_opcode(name, arity, TraceMatchSpecTarget::Call),
                Some(expected),
                "{name}/{arity}"
            );
        }
        for (name, arity) in [
            ("silent", 1),
            ("enable_trace", 1),
            ("enable_trace", 2),
            ("disable_trace", 1),
            ("disable_trace", 2),
            ("trace", 2),
            ("trace", 3),
            ("caller", 0),
            ("caller_line", 0),
            ("current_stacktrace", 0),
            ("current_stacktrace", 1),
            ("process_dump", 0),
            ("is_seq_trace", 0),
            ("set_seq_token", 2),
            ("get_seq_token", 0),
        ] {
            assert_eq!(
                selected_trace_call_opcode(name, arity, TraceMatchSpecTarget::Receive),
                None,
                "receive accepted {name}/{arity}"
            );
        }
        assert_eq!(
            selected_trace_call_opcode("caller", 0, TraceMatchSpecTarget::Send),
            None
        );
        assert_eq!(
            selected_trace_call_opcode("caller_line", 0, TraceMatchSpecTarget::Send),
            None
        );
        assert_eq!(
            selected_trace_call_opcode("current_stacktrace", 0, TraceMatchSpecTarget::Send),
            None
        );
        assert_eq!(
            selected_trace_call_opcode("process_dump", 0, TraceMatchSpecTarget::Send),
            Some(Op::ProcessDump)
        );
        assert_eq!(
            selected_trace_call_opcode("is_seq_trace", 0, TraceMatchSpecTarget::Send),
            Some(Op::IsSequentialTrace)
        );
    }

    #[test]
    fn evaluator_qualifies_replies_paths_recipes_and_program_nodes() {
        let pattern = tuple(vec![vec![atom("$1")], vec![atom("$1")]]);
        let events = list(vec![clause(pattern, Vec::new(), vec![vec![atom("true")]])]);
        let program = synthetic_program(events, TraceMatchSpecTarget::Call);
        let mut first = SelectedTraceMatchEvaluationWorkspace::new(program.clone());
        let mut second = SelectedTraceMatchEvaluationWorkspace::new(program.clone());
        let mut work = 0;

        let first_describe = next_semantic(&mut first, &mut work);
        let duplicate_describe = next_semantic(&mut first, &mut work);
        let stale_describe = next_semantic(&mut first, &mut work);
        let second_describe = next_semantic(&mut second, &mut work);
        let foreign_path = match second_describe.operation() {
            SelectedTraceSemanticOperation::Describe { input } => input,
            _ => unreachable!(),
        };
        assert!(matches!(
            first.accept_reply(
                second_describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 })
            ),
            Err(SelectedTraceMatchEvaluationRejection::ForeignReply)
        ));
        assert!(matches!(
            first.accept_reply(first_describe.reply_boolean(true)),
            Err(SelectedTraceMatchEvaluationRejection::ReplyKindMismatch)
        ));
        first
            .accept_reply(
                duplicate_describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 }),
            )
            .unwrap();
        assert!(matches!(
            first.accept_reply(
                stale_describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 })
            ),
            Err(SelectedTraceMatchEvaluationRejection::DuplicateReply)
        ));

        let repeated = next_semantic(&mut first, &mut work);
        let repeated_again = next_semantic(&mut first, &mut work);
        let (left, right) = match repeated.operation() {
            SelectedTraceSemanticOperation::ExactInputs { left, right } => (left, right),
            _ => panic!("expected repeated-variable equality"),
        };
        assert_eq!(
            first.input_path_root(left),
            Some(SelectedTraceInputRole::MatchedObject)
        );
        assert_eq!(
            first.input_path_root(right),
            Some(SelectedTraceInputRole::MatchedObject)
        );
        assert_eq!(first.input_path_root(foreign_path), None);
        first.accept_reply(repeated.reply_boolean(true)).unwrap();
        let body = next_semantic(&mut first, &mut work);
        assert!(matches!(
            first.accept_reply(repeated_again.reply_boolean(true)),
            Err(SelectedTraceMatchEvaluationRejection::StaleReply)
        ));
        let recipe = match body.operation() {
            SelectedTraceSemanticOperation::EvaluateBody { recipe } => recipe,
            _ => panic!("expected body recipe"),
        };
        assert!(first.value_recipe(recipe).is_some());
        assert!(second.value_recipe(recipe).is_none());
        first.accept_reply(body.reply_body(true_outcome())).unwrap();
        match first.resume(1).unwrap() {
            SelectedTraceMatchEvaluationProgress::Ready { outcome, .. } => {
                assert_eq!(outcome, true_outcome())
            }
            _ => panic!("body reply did not finish evaluation"),
        }

        let foreign_program = synthetic_program(
            list(vec![clause(
                tuple(vec![vec![atom("foreign")]]),
                Vec::new(),
                vec![vec![atom("true")]],
            )]),
            TraceMatchSpecTarget::Call,
        );
        let mut foreign_eval = SelectedTraceMatchEvaluationWorkspace::new(foreign_program);
        // Trace heads match the argument tuple. Qualify its shape through the
        // original semantic request before obtaining the foreign literal node.
        let describe = next_semantic(&mut foreign_eval, &mut work);
        assert!(matches!(
            describe.operation(),
            SelectedTraceSemanticOperation::Describe { .. }
        ));
        foreign_eval
            .accept_reply(describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 1 }))
            .unwrap();
        let literal = match next_semantic(&mut foreign_eval, &mut work).operation() {
            SelectedTraceSemanticOperation::ExactInputLiteral { literal, .. } => literal,
            _ => panic!("expected literal comparison"),
        };
        assert!(matches!(
            program.literal_cursor(literal),
            Err(SelectedTraceProgramLiteralRejection::InvalidProgramNode)
        ));
    }

    #[test]
    fn deep_patterns_and_path_reuse_have_a_linear_work_ceiling() {
        const DEPTH: usize = 96;
        let mut pattern = vec![atom("_")];
        for _ in 0..DEPTH {
            pattern = tuple(vec![pattern]);
        }
        let program = synthetic_program(
            list(vec![clause(pattern, Vec::new(), vec![vec![atom("true")]])]),
            TraceMatchSpecTarget::Call,
        );
        let mut workspace = SelectedTraceMatchEvaluationWorkspace::new(program);
        let mut total_work = 0;
        for _ in 0..DEPTH {
            let request = next_semantic(&mut workspace, &mut total_work);
            assert!(matches!(
                request.operation(),
                SelectedTraceSemanticOperation::Describe { .. }
            ));
            workspace
                .accept_reply(request.reply_shape(SelectedTraceValueShape::Tuple { arity: 1 }))
                .unwrap();
        }
        let body = next_semantic(&mut workspace, &mut total_work);
        workspace
            .accept_reply(body.reply_body(true_outcome()))
            .unwrap();
        match workspace.resume(1).unwrap() {
            SelectedTraceMatchEvaluationProgress::Ready { work_charged, .. } => {
                total_work += work_charged
            }
            _ => panic!("deep match did not complete"),
        }
        assert_eq!(workspace.paths.len(), DEPTH + 1);
        assert!(total_work <= DEPTH * 9 + 32, "work={total_work}");
    }

    #[test]
    fn clause_retry_reuses_the_same_qualified_input_path() {
        let first = clause(
            tuple(vec![vec![atom("first")], vec![atom("_")]]),
            Vec::new(),
            vec![vec![atom("true")]],
        );
        let second = clause(
            tuple(vec![vec![atom("second")], vec![atom("_")]]),
            Vec::new(),
            vec![vec![atom("true")]],
        );
        let program = synthetic_program(list(vec![first, second]), TraceMatchSpecTarget::Call);
        let mut workspace = SelectedTraceMatchEvaluationWorkspace::new(program);
        let mut work = 0;

        for clause_index in 0..2 {
            let describe = next_semantic(&mut workspace, &mut work);
            workspace
                .accept_reply(describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 }))
                .unwrap();
            let literal = next_semantic(&mut workspace, &mut work);
            workspace
                .accept_reply(literal.reply_boolean(clause_index == 1))
                .unwrap();
        }
        let body = next_semantic(&mut workspace, &mut work);
        workspace
            .accept_reply(body.reply_body(true_outcome()))
            .unwrap();
        assert!(matches!(
            workspace.resume(1).unwrap(),
            SelectedTraceMatchEvaluationProgress::Ready { .. }
        ));
        assert_eq!(workspace.paths.len(), 3);
        assert!(work <= 48, "work={work}");
    }

    #[test]
    fn preadmitted_evaluation_capacity_never_requests_growth() {
        let program = synthetic_program(
            list(vec![clause(
                tuple(vec![vec![atom("$1")], vec![atom("$1")]]),
                Vec::new(),
                vec![vec![atom("true")]],
            )]),
            TraceMatchSpecTarget::Call,
        );
        let mut workspace = SelectedTraceMatchEvaluationWorkspace::new(program);
        workspace
            .reserve_capacity(SelectedTraceMatchEvaluationCapacity {
                tasks: 64,
                paths: 64,
                bindings: MAX_SELECTED_TRACE_VARIABLES,
                recipes: 64,
                recipe_operands: 64,
                values: 64,
            })
            .unwrap();
        loop {
            match workspace.resume(1).unwrap() {
                SelectedTraceMatchEvaluationProgress::Pending { .. } => {}
                SelectedTraceMatchEvaluationProgress::NeedCapacity { .. } => {
                    panic!("preadmitted workspace requested growth")
                }
                SelectedTraceMatchEvaluationProgress::NeedSemantic { request, .. } => {
                    let reply = match request.operation() {
                        SelectedTraceSemanticOperation::Describe { .. } => {
                            request.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 })
                        }
                        SelectedTraceSemanticOperation::ExactInputs { .. } => {
                            request.reply_boolean(true)
                        }
                        SelectedTraceSemanticOperation::EvaluateBody { .. } => {
                            request.reply_body(true_outcome())
                        }
                        operation => panic!("unexpected operation: {operation:?}"),
                    };
                    workspace.accept_reply(reply).unwrap();
                }
                SelectedTraceMatchEvaluationProgress::Ready { outcome, .. } => {
                    assert!(outcome.emit);
                    break;
                }
            }
        }
    }

    struct NilVisitor(bool);

    impl OwnedTermBoundedVisitor for NilVisitor {
        type Error = ();

        fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
            if matches!(event, OwnedTermBoundedVisitEvent::Nil) {
                self.0 = true;
                Ok(())
            } else {
                Err(())
            }
        }
    }

    #[test]
    fn qualified_literal_cursor_charges_and_closes_the_selected_subtree() {
        let program = compile_real(OwnedTerm::portable_nil()).unwrap();
        let node = SelectedTraceProgramNode {
            program: program.identity,
            ordinal: 0,
        };
        let mut cursor = program.literal_cursor(node).unwrap();
        let mut visitor = NilVisitor(false);
        loop {
            match cursor.resume(&mut visitor, 1).unwrap() {
                SelectedTraceProgramLiteralProgress::Pending { .. } => {}
                SelectedTraceProgramLiteralProgress::NeedCapacity { required, .. } => {
                    cursor.reserve_capacity(required).unwrap();
                }
                SelectedTraceProgramLiteralProgress::Ready { work_charged } => {
                    assert!(work_charged <= 1);
                    break;
                }
            }
        }
        assert!(visitor.0);
    }
}
