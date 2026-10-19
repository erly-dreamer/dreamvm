//! Real selected write retry after destination refusal. Unlike the getopts
//! component law, prim_buffer already maps RootInventory to Yielded(0), so
//! this test uses the ordinary scheduler restoration and next resume.

use super::*;
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifStep, YieldingResumeContext, YieldingResumeDestination,
    YieldingResumeFailure, YieldingResumeTerminal,
};
use dreamvm_resources::prim_buffer::PrimBufferResource;

const ALIAS: &str = "dream_prim_buffer_native";
const PAYLOAD_LEN: usize = 2048;

std::thread_local! {
    static PROBE: std::cell::Cell<(bool, usize)> = const {
        std::cell::Cell::new((false, 0))
    };
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        PROBE.with(|probe| probe.set((false, 0)));
        yielding_plan_refusal::reset();
    }
}

pub(super) fn targets_write(destination: &RunningYieldingResumeDestination<'_, '_>) -> bool {
    PROBE.with(|probe| probe.get().0)
        && destination
            .task
            .interp
            .resident_yielding_bif_origin()
            .and_then(|(bif, _)| {
                destination
                    .task
                    .interp
                    .bif_table
                    .as_deref()?
                    .entry_view(bif)
            })
            .is_some_and(|entry| {
                entry.module == ALIAS
                    && entry.function == "write"
                    && entry.arity == 2
                    && entry.native_impl == "dreamvm-bif-erlang"
            })
}

pub(super) fn resume_observing_refusal(
    continuation: &mut dyn YieldingBifContinuation,
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
) -> (
    Result<YieldingBifStep, YieldingResumeFailure>,
    YieldingResumeTerminal,
) {
    let attempt = PROBE.with(|probe| {
        let (active, attempts) = probe.get();
        assert!(active);
        probe.set((active, attempts + 1));
        attempts + 1
    });
    assert!(
        attempt <= 2,
        "one refused write needs only its original retry"
    );
    let origin = destination
        .task
        .interp
        .resident_yielding_bif_origin()
        .unwrap()
        .1
        .to_vec();
    assert_eq!(origin.len(), 2);
    // These roles were minted by the interpreter from real apply arguments.
    let resource = destination.resource_ref(origin[0]).unwrap().unwrap();
    let buffer = resource
        .as_erased_any()
        .downcast_ref::<PrimBufferResource>()
        .unwrap();
    {
        let bytes = buffer.selected.lock().unwrap();
        assert_eq!((bytes.len, bytes.generation), (0, 0));
        assert!(bytes.queue.is_empty() && bytes.accumulator.is_empty());
    }
    if attempt == 1 {
        yielding_plan_refusal::arm();
    }
    let mut context = YieldingResumeContext::new(destination);
    let step = continuation.resume(&mut context);
    let terminal = context.into_terminal();
    assert_eq!(yielding_plan_refusal::snapshot(), (false, 1));
    if attempt == 1 {
        assert!(matches!(
            &step,
            Ok(YieldingBifStep::Yielded { reductions: 0 })
        ));
        assert!(matches!(&terminal, YieldingResumeTerminal::Active));
        assert_eq!(
            destination
                .task
                .interp
                .resident_yielding_bif_origin()
                .unwrap()
                .1,
            origin
        );
        let bytes = buffer.selected.lock().unwrap();
        assert_eq!((bytes.len, bytes.generation), (0, 0));
        assert!(bytes.queue.is_empty() && bytes.accumulator.is_empty());
    } else {
        assert!(matches!(&step, Ok(YieldingBifStep::Complete { .. })));
        assert!(matches!(&terminal, YieldingResumeTerminal::Returned));
        let bytes = buffer.selected.lock().unwrap();
        assert_eq!((bytes.len, bytes.generation), (PAYLOAD_LEN, 1));
        assert_eq!(bytes.queue.len(), 1);
        assert!(bytes.accumulator.is_empty());
        PROBE.with(|probe| probe.set((false, attempt)));
    }
    (step, terminal)
}

fn argument(scheduler: &crate::Scheduler, plan: PreparedTermBuildPlan) -> OwnedTerm {
    let environment = scheduler.arc_environment();
    let lease = environment.acquire_scheduler_term_lease().unwrap();
    let (argument, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        &lease,
        plan,
        |atom: erly_symbols::Atom| scheduler.atom_table().intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    argument
}

#[test]
fn actual_prim_buffer_write_retries_destination_refusal_before_one_commit() {
    let _reset = Reset;
    yielding_plan_refusal::reset();
    PROBE.with(|probe| probe.set((false, 0)));
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    let original = *bifs
        .entry(bifs.lookup("prim_buffer", "write", 2).unwrap())
        .unwrap();
    // Only the name changes: provider, capabilities and cost stay canonical.
    // This component test bypasses the OTP wrapper, not the selected provider.
    bifs.extend_entries([dreamvm_bif_traits::BifRegistration {
        module: ALIAS,
        ..original
    }]);
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
    let parsed =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fun_call_test")).unwrap();
    let module =
        dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let buffer = PrimBufferResource::new();
    let resource = Arc::clone(&buffer).into_resource_ref();
    let expected: Vec<u8> = (0..PAYLOAD_LEN).map(|index| (index % 251) as u8).collect();
    let input = expected.clone();
    let callable = argument(
        &scheduler,
        PreparedTermBuildPlan::build(0, |builder, _| {
            let callable = builder.external_fun(
                erly_symbols::Atom::known(ALIAS),
                erly_symbols::Atom::known("write"),
                2,
            )?;
            builder.select_result(callable)
        })
        .unwrap(),
    );
    let arguments = argument(
        &scheduler,
        PreparedTermBuildPlan::build(0, move |builder, _| {
            let buffer = builder.resource_magic_reference(resource)?;
            let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(input))?;
            let nil = builder.nil()?;
            let chunk = builder.cons(binary, nil)?;
            let tail = builder.cons(chunk, nil)?;
            let arguments = builder.cons(buffer, tail)?;
            builder.select_result(arguments)
        })
        .unwrap(),
    );
    let pid = scheduler.spawn_activated_module(
        module,
        crate::EntryPoint {
            function: scheduler.atom_table().intern("apply_local").unwrap(),
            args: vec![callable, arguments],
        },
        dreamvm_process::SpawnOpts::default(),
    );
    PROBE.with(|probe| probe.set((true, 0)));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let result = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "selected buffer write did not complete"
        );
        match scheduler.run_one() {
            crate::RunResult::Exited(target, _, value) if target == pid => break value,
            crate::RunResult::Exception(target, failure) if target == pid => {
                panic!("selected buffer write failed: {failure:?}")
            }
            _ => std::thread::sleep(std::time::Duration::from_millis(1)),
        }
    };
    let result = dreamvm_etf::owned_to_etf(result).unwrap();
    assert!(matches!(&result, erly_etf::Term::Atom(atom) if atom.as_str() == "ok"));
    assert_eq!(PROBE.with(std::cell::Cell::get), (false, 2));
    assert_eq!(yielding_plan_refusal::snapshot(), (false, 1));
    let bytes = buffer.selected.lock().unwrap();
    assert_eq!((bytes.len, bytes.generation), (PAYLOAD_LEN, 1));
    assert_eq!(bytes.segment(0).unwrap(), expected);
    assert!(bytes.segment(1).is_none());
}
