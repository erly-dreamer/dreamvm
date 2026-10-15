// Untimed observation of actual binding publication through its running scope.
use super::*;

std::thread_local! {
    static PUBLICATIONS: std::cell::Cell<(usize, usize)> = const {
        std::cell::Cell::new((0, 0))
    };
}

pub(super) fn observe_publication(parked_caller: bool) {
    PUBLICATIONS.with(|observed| {
        let (all, parked) = observed.get();
        observed.set((all + 1, parked + usize::from(parked_caller)));
    });
}

fn scheduler() -> crate::Scheduler {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    for name in [
        "otp/erlang", "otp/erts_internal", "otp/lists", "otp/ets",
        "ets_binding_scope_probe",
    ] {
        let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
        let module = dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
        scheduler.activate_portable_module(Arc::new(module)).unwrap();
    }
    scheduler
}

fn execute(
    scheduler: &mut crate::Scheduler,
    function: &str,
    arguments: &[erly_etf::Term],
) -> erly_etf::Term {
    let module = scheduler.atom_table().intern("ets_binding_scope_probe").unwrap();
    let owner = scheduler.env.modules.acquire_current_dispatch(&module).unwrap();
    let function = scheduler.atom_table().intern(function).unwrap();
    let entry = scheduler.prepare_selected_direct_entry(function, arguments).unwrap();
    let pid = scheduler.spawn_activated_module(owner, entry, SpawnOpts::default());
    dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap()
}

#[test]
fn ets_binding_scope_real_match_uses_qualified_publication() {
    let mut scheduler = scheduler();
    PUBLICATIONS.with(|observed| observed.set((0, 0)));
    let result = execute(&mut scheduler, "run", &[
        erly_etf::Term::SmallInteger(17),
        erly_etf::Term::SmallInteger(16),
        erly_etf::Term::SmallInteger(64),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
    ]);
    assert_eq!(result, erly_etf::Term::Tuple(vec![
        erly_etf::Term::SmallInteger(17),
        erly_etf::Term::SmallInteger(16),
        erly_etf::Term::SmallInteger(64),
    ]));
    assert!(PUBLICATIONS.with(|observed| observed.get().0) >= 17 * 16);
}

#[test]
fn ets_binding_scope_match_callback_keeps_its_parked_caller() {
    let mut scheduler = scheduler();
    PUBLICATIONS.with(|observed| observed.set((0, 0)));
    let result = execute(&mut scheduler, "callback", &[]);
    assert_eq!(result, erly_etf::Term::Atom(erly_symbols::Atom::known("callback_ok")));
    let (publications, parked_publications) = PUBLICATIONS.with(std::cell::Cell::get);
    assert!(publications >= 17 * 16);
    assert!(parked_publications > 0, "the actual fold callback must retain its original Task during publication");
}
