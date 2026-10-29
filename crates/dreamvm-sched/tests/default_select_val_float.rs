#![cfg(feature = "beam")]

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
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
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

#[test]
fn real_dense_and_atom_select_val_match_pinned_otp_hits_misses_and_float() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP installation");
    let fixture = dreamvm_test_fixtures::fixture_path("float_arith");
    let eval = format!(
        "{{module,float_arith}}=code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [[float_arith:select_dense(X) || X <- [0,15,16,1.0]] ++ \
         [float_arith:select_atom(X) || X <- [second,missing]]]), halt().",
        fixture.with_extension("").display()
    );
    let oracle = std::process::Command::new("timeout")
        .arg("30")
        .arg(otp.root().join("bin/erl"))
        .args(["-noshell", "-eval", &eval])
        .output()
        .expect("run pinned OTP dense selector");
    assert!(oracle.status.success(), "OTP selector failed: {oracle:?}");

    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("float_arith"))
        .expect("parse float_arith fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower float_arith fixture");
    assert!(
        module
            .instructions
            .iter()
            .enumerate()
            .any(|(ip, instruction)| {
                matches!(instruction, dreamvm_ir::Instruction::SelectVal { .. })
                    && module
                        .select_val_index_lookup(ip, 0)
                        .is_some_and(|label| label.is_some())
                    && module.select_val_index_lookup(ip, 16) == Some(None)
            }),
        "the real fixture must retain a dense indexed select_val"
    );
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate dense selector fixture");
    let inputs = [
        ("select_dense", erly_etf::Term::SmallInteger(0)),
        ("select_dense", erly_etf::Term::SmallInteger(15)),
        ("select_dense", erly_etf::Term::SmallInteger(16)),
        (
            "select_dense",
            erly_etf::Term::Float(erly_etf::EtfFloat::try_from(1.0).unwrap()),
        ),
        (
            "select_atom",
            erly_etf::Term::Atom(erly_symbols::Atom::known("second")),
        ),
        (
            "select_atom",
            erly_etf::Term::Atom(erly_symbols::Atom::known("missing")),
        ),
    ];
    let mut results = Vec::new();
    for (function, input) in inputs {
        let function = scheduler
            .atom_table()
            .intern(function)
            .expect("fixture function");
        let entry = scheduler
            .prepare_selected_direct_entry(function.clone(), &[input])
            .expect("canonical selector input");
        let pid = scheduler.spawn_activated_module(Arc::clone(&owner), entry, SpawnOpts::default());
        let result = scheduler.run_entry(&pid).expect("dense selector runs");
        let mut visitor = AtomResult::default();
        assert!(result.visit_consuming(&mut visitor).is_ok());
        results.push(visitor.0.expect("selector returns an atom"));
    }
    assert_eq!(
        format!("[{}]\n", results.join(",")),
        String::from_utf8(oracle.stdout).expect("OTP result is UTF-8")
    );
}
