//! Component-provider law: directly retry the real selected Query after an
//! atomic destination refusal. This does not change or claim production retry
//! policy: the ordinary scheduler retires a continuation that returns an error.

use super::*;
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifStep, YieldingResumeContext, YieldingResumeDestination,
    YieldingResumeFailure, YieldingResumeTerminal,
};

#[derive(Debug, Default)]
struct Probe {
    armed: bool,
    refuse_plan: bool,
    refusals: usize,
    attempts: usize,
    closed: usize,
}

thread_local! {
    static PROBE: std::cell::RefCell<Probe> = std::cell::RefCell::new(Probe::default());
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        PROBE.with(|probe| *probe.borrow_mut() = Probe::default());
    }
}

pub(super) fn refuse_one_plan() -> bool {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if !core::mem::take(&mut probe.refuse_plan) {
            return false;
        }
        probe.refusals += 1;
        true
    })
}

pub(super) fn targets_query(destination: &RunningYieldingResumeDestination<'_, '_>) -> bool {
    PROBE.with(|probe| probe.borrow().armed)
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
                entry.module == "dream_inet_snapshot_native"
                    && entry.function == "getopts"
                    && entry.arity == 2
                    && entry.native_impl == "dreamvm-bif-inet"
            })
}

pub(super) fn resume_direct_refusal_law(
    continuation: &mut dyn YieldingBifContinuation,
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
) -> (
    Result<YieldingBifStep, YieldingResumeFailure>,
    YieldingResumeTerminal,
) {
    let origin = destination
        .task
        .interp
        .resident_yielding_bif_origin()
        .unwrap()
        .1
        .to_vec();
    assert_eq!(origin.len(), 2);
    // The interpreter minted these roles from the actual fixture arguments.
    // No constructor for a fake root slab or substitute context is used.
    assert!(destination.resource_ref(origin[0]).unwrap().is_some());
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        probe.armed = false;
        probe.refuse_plan = true;
        probe.attempts += 1;
    });
    let mut context = YieldingResumeContext::new(destination);
    assert!(matches!(
        continuation.resume(&mut context),
        Err(YieldingResumeFailure::RootInventory)
    ));
    assert!(matches!(
        context.into_terminal(),
        YieldingResumeTerminal::Active
    ));
    assert_eq!(
        destination
            .task
            .interp
            .resident_yielding_bif_origin()
            .unwrap()
            .1,
        origin
    );
    PROBE.with(|probe| assert_eq!(probe.borrow().refusals, 1));
    // The first plan is built only after Query saved its descriptor snapshot
    // and first value. Closing the real native resource now makes any later
    // resource lookup fail; a retained snapshot must still finish all fields.
    let closed = dreamvm_bif_inet::close_owned_udp_for_owner_with_owned_reason(
        &destination.environment.udp_registry,
        &destination.environment.inet_monitor_registry,
        &destination.resident.process().pid,
        &OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
    );
    assert_eq!(closed, 1);
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        probe.closed = closed;
        probe.attempts += 1;
    });
    let mut context = YieldingResumeContext::new(destination);
    let step = continuation.resume(&mut context);
    let terminal = context.into_terminal();
    assert!(matches!(&step, Ok(YieldingBifStep::Complete { .. })));
    assert!(matches!(terminal, YieldingResumeTerminal::Returned));
    (step, terminal)
}

#[test]
fn actual_selected_getopts_query_retains_snapshot_across_direct_publication_refusal() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let _reset = Reset;
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    let original = *bifs
        .entry(bifs.lookup("inet", "getopts", 2).unwrap())
        .unwrap();
    // Reuse the exact canonical provider, cost, capabilities and implementation
    // metadata. The private test name bypasses loaded OTP wrapper dispatch;
    // this test qualifies the selected component, not that wrapper path.
    let open = *bifs
        .entry(bifs.lookup("gen_udp", "open", 2).unwrap())
        .unwrap();
    bifs.extend_entries([
        dreamvm_bif_traits::BifRegistration {
            module: "dream_inet_snapshot_native",
            ..original
        },
        dreamvm_bif_traits::BifRegistration {
            module: "dream_inet_snapshot_native",
            ..open
        },
    ]);
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "dream_inet_socket_opts_probe",
    ))
    .unwrap();
    let module =
        dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let pid = scheduler.spawn_activated_module(
        module,
        crate::EntryPoint {
            function: scheduler.atom_table().intern("snapshot_retry").unwrap(),
            args: Vec::new(),
        },
        dreamvm_process::SpawnOpts::default(),
    );
    PROBE.with(|probe| probe.borrow_mut().armed = true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let result = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "real selected Query did not complete"
        );
        match scheduler.run_one() {
            crate::RunResult::Exited(target, _, value) if target == pid => {
                break dreamvm_etf::owned_to_etf(value).unwrap();
            }
            crate::RunResult::Exception(target, failure) if target == pid => {
                let probe = PROBE.with(|probe| format!("{:?}", probe.borrow()));
                if let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = &failure {
                    panic!(
                        "selected Query failed: reason={:?}, trace={:?}, probe={probe}",
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                    );
                }
                panic!("selected Query failed: {failure:?}, probe={probe}")
            }
            _ => std::thread::sleep(std::time::Duration::from_millis(1)),
        }
    };
    assert!(matches!(&result, erly_etf::Term::Atom(atom) if atom.as_str() == "snapshot_retained"));
    PROBE.with(|probe| {
        let probe = probe.borrow();
        assert_eq!((probe.refusals, probe.attempts, probe.closed), (1, 2, 1));
        assert!(!probe.armed && !probe.refuse_plan);
    });
}
