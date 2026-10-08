//! Atomic selected trace-pattern publication evidence.
//!
//! The selected trace registry admits a call-pattern replacement only at the
//! generation observed by its caller. This test proves that a stale attempt
//! returns the exact match-program owner without disturbing the published
//! route, and that retrying with the returned generation publishes that same
//! owner atomically.

use std::any::Any;
use std::sync::Arc;

use dreamvm_bif_erlang::trace::{
    SelectedTracePatternPublication, publish_selected_call_pattern_if_generation,
    selected_trace_pattern_generation, snapshot_selected_call_routes,
};
use dreamvm_trace::flags::TRACE_CALLS;
use dreamvm_trace::registry::{
    MfaKey, SESSION_DEFAULT, SelectedCallTracePattern, SelectedCallTraceRoute,
    SelectedTraceDestination, SelectedTraceMatchProgram, SelectedTraceMatchProgramRef,
    SelectedTraceeAssociation, SelectedTraceePublication,
};

#[derive(Debug)]
struct FixtureProgram(u8);

impl SelectedTraceMatchProgram for FixtureProgram {
    fn source_for_trace_info(&self) -> dreamvm_term::OwnedTerm {
        panic!("the publication identity fixture does not expose match source")
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

#[test]
fn generation_conflict_returns_exact_program_before_atomic_retry() {
    let vm = dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock");
    let domain = dreamvm_term::VmIdentityDomain::new();
    let tracee = domain.mint_pid(301, 0).expect("fixture tracee");
    let tracer = domain.mint_pid(302, 0).expect("fixture tracer");
    let key = MfaKey {
        module: "selected_trace_fixture".to_string(),
        function: "call".to_string(),
        arity: 0,
    };
    let stale_generation = selected_trace_pattern_generation(&vm);

    let armed_generation = publish_selected_call_pattern_if_generation(
        &vm,
        stale_generation,
        SESSION_DEFAULT,
        key.clone(),
        false,
        SelectedTracePatternPublication::Enable,
    )
    .unwrap_or_else(|_| panic!("initial publication"));
    // This is registry publication evidence; it does not mutate a live PCB.
    {
        let mut sessions = vm.trace.write().unwrap();
        let reservation = sessions
            .reserve_selected_tracee(SESSION_DEFAULT, 1)
            .expect("reserve exact fixture trace row");
        assert!(
            sessions
                .publish_selected_tracee(
                    &reservation,
                    tracee.clone(),
                    SelectedTraceePublication::Set {
                        flags: TRACE_CALLS,
                        association: SelectedTraceeAssociation::Direct(
                            SelectedTraceDestination::Process(tracer.clone()),
                        ),
                    }
                )
                .expect("publish exact fixture trace row")
                .is_none()
        );
    }

    let program = Arc::new(FixtureProgram(17));
    let conflict = match publish_selected_call_pattern_if_generation(
        &vm,
        stale_generation,
        SESSION_DEFAULT,
        key.clone(),
        false,
        SelectedTracePatternPublication::Program(SelectedTraceMatchProgramRef::new(
            program.clone(),
        )),
    ) {
        Ok(_) => panic!("stale generation must conflict"),
        Err(conflict) => conflict,
    };
    assert_eq!(conflict.current_generation, armed_generation);
    let SelectedTracePatternPublication::Program(returned) = conflict.publication else {
        panic!("a program conflict returns the exact program")
    };
    let returned = returned
        .downcast_arc::<FixtureProgram>()
        .expect("concrete program type remains exact");
    assert!(Arc::ptr_eq(&program, &returned));
    assert_eq!(returned.0, 17);

    let before_retry =
        snapshot_selected_call_routes(&vm, &tracee, "selected_trace_fixture", "call", 0);
    assert!(matches!(
        before_retry.as_slice(),
        [SelectedCallTraceRoute {
            purpose: dreamvm_trace::registry::SelectedCallTraceRoutePurpose::Ordinary,
            meta_revision: None,
            generation,
            session_id: SESSION_DEFAULT,
            destination: SelectedTraceDestination::Process(route_tracer),
            flags,
            pattern: SelectedCallTracePattern::Enable,
            local: false,
        }] if *generation == armed_generation
            && route_tracer == &tracer
            && *flags == TRACE_CALLS
    ));

    let published_generation = publish_selected_call_pattern_if_generation(
        &vm,
        conflict.current_generation,
        SESSION_DEFAULT,
        key,
        false,
        SelectedTracePatternPublication::Program(SelectedTraceMatchProgramRef::new(
            returned.clone(),
        )),
    )
    .unwrap_or_else(|_| panic!("exact returned program retries atomically"));
    let after_retry =
        snapshot_selected_call_routes(&vm, &tracee, "selected_trace_fixture", "call", 0);
    let [route] = after_retry.as_slice() else {
        panic!("one selected call route remains")
    };
    assert_eq!(route.generation, published_generation);
    let SelectedCallTracePattern::Program(installed) = &route.pattern else {
        panic!("retry replaces the enable breakpoint")
    };
    let installed = installed
        .downcast_arc::<FixtureProgram>()
        .expect("installed program type remains exact");
    assert!(Arc::ptr_eq(&returned, &installed));
}
