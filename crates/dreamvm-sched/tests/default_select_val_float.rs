//! Real-bytecode proof for select_val over boxed float literals.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::Scheduler;
use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor};
use std::sync::Arc;

#[derive(Default)]
struct AtomResult(Option<String>);
impl OwnedTermVisitor for AtomResult {
    type Error = ();
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Atom(atom) => self.0 = Some(atom.as_str().to_owned()),
            _ => return Err(()),
        }
        Ok(())
    }
}

#[test]
fn real_float_select_val_matches_the_pinned_otp_table() {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("float_arith"))
        .expect("parse float_arith fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower float_arith fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("fixture activation publishes one exact dispatch owner");
    let function = scheduler
        .atom_table()
        .intern("select_float")
        .expect("fixture function");
    for (input, expected) in [
        (1.5, "one_point_five"),
        (2.5, "two_point_five"),
        (3.5, "other"),
    ] {
        let argument = erly_etf::Term::Float(erly_etf::EtfFloat::try_from(input).unwrap());
        let entry = scheduler
            .prepare_selected_direct_entry(function.clone(), &[argument])
            .expect("canonical float input");
        let pid = scheduler.spawn_activated_module(Arc::clone(&owner), entry, SpawnOpts::default());
        let result = scheduler
            .run_entry(&pid)
            .unwrap_or_else(|error| panic!("select_float({input}) must run: {error:?}"));
        let mut visitor = AtomResult::default();
        assert!(
            result.visit_consuming(&mut visitor).is_ok(),
            "fixture returns an atom"
        );
        assert_eq!(visitor.0.as_deref(), Some(expected));
    }
}
