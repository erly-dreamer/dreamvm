#![cfg(feature = "beam")]

//! Real-BEAM differential for compound-key hashing during large map iteration.

use std::process::Command;

use dreamvm_test_harness::{Harness, parse_term_notation};
use erly_etf::Term;

const FIXTURE: &str = "map_large_iteration";

fn run_pinned_otp(function: &str) -> Term {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the mise-pinned OTP installation is required for this differential test")
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    assert!(
        erl.is_file(),
        "the pinned OTP erl executable is missing at {}",
        erl.display()
    );
    let fixture_stem = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,map_large_iteration}} = code:load_abs(\"{}\"), \
         io:format(\"~w~n\", [map_large_iteration:{}()]), halt().",
        fixture_stem.display(),
        function,
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP map iteration oracle");
    assert!(
        output.status.success(),
        "OTP map iteration oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    let notation = String::from_utf8(output.stdout).expect("OTP output is UTF-8");
    parse_term_notation(notation.trim()).unwrap_or_else(|error| {
        panic!("cannot parse OTP map iteration result {notation:?}: {error}")
    })
}

#[test]
fn selected_maps_large_compound_hash_matches_pinned_otp() {
    let expected = run_pinned_otp("compound_hash_iteration");

    let selected = run_selected("compound_hash_iteration");

    assert_eq!(
        selected, expected,
        "compound map iteration diverged from OTP"
    );
}

fn run_selected(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("load iterator fixture");
    let result = harness.run_scheduled_etf(FIXTURE, function, &[]);
    if result.result.is_err() {
        let (class, flags, reason, stacktrace) = result.expect_exception().into_parts();
        panic!(
            "{FIXTURE}:{function} raised {class:?} ({flags:?}): reason {:?}, trace {:?}",
            dreamvm_etf::owned_to_etf(reason),
            dreamvm_etf::owned_to_etf(stacktrace),
        );
    }
    dreamvm_etf::owned_to_etf(result.expect_ok()).expect("iterator fixture result has portable ETF")
}

fn tuple(term: &Term) -> &[Term] {
    let Term::Tuple(fields) = term else {
        panic!("expected receipt tuple, got {term:?}")
    };
    fields
}

fn list(term: &Term) -> &[Term] {
    match term {
        Term::Nil => &[],
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        _ => panic!("expected proper receipt list, got {term:?}"),
    }
}

fn batch_shape(row: &[Term]) -> (usize, bool, Option<usize>) {
    let batch = tuple(&row[5]);
    let count = list(&batch[0]).len();
    let tail = &batch[1];
    let complete = matches!(tail, Term::Atom(atom) if matches!(atom.as_str(), "none" | "complete"));
    let ordered = matches!(&row[1], Term::Atom(atom) if atom.as_str() == "ordered");
    let remaining = if ordered && !complete {
        let Term::List { elements, tail } = tail else {
            panic!("ordered batch retains its original key tail and map: {tail:?}")
        };
        assert!(
            matches!(tail.as_ref(), Term::Map(_)),
            "ordered batch retains its map"
        );
        assert_eq!(elements.len(), 1);
        Some(list(&elements[0]).len())
    } else {
        None
    };
    (count, !complete, remaining)
}

#[test]
fn selected_map_iterator_receipts_match_pinned_otp() {
    let otp = run_pinned_otp("iterator_receipts");
    let selected = run_selected("iterator_receipts");
    let expected = list(&otp);
    let actual = list(&selected);
    assert_eq!(actual.len(), expected.len());
    for (expected, actual) in expected.iter().zip(actual) {
        let expected = tuple(expected);
        let actual = tuple(actual);
        // Paths and unordered association order are VM-local. The raw fixture
        // retains them and checks every value and continuation map itself.
        assert_eq!(
            (&actual[0], &actual[1], &actual[2], &actual[3], &actual[6]),
            (
                &expected[0],
                &expected[1],
                &expected[2],
                &expected[3],
                &expected[6]
            ),
            "raw control, entry and complete-drain invoices: actual {actual:?}, OTP {expected:?}"
        );
        assert_eq!(batch_shape(actual), batch_shape(expected));
        assert_eq!(list(&actual[7]).len(), list(&expected[7]).len());
    }
}

#[test]
fn selected_map_enumeration_receipts_match_pinned_otp() {
    let otp = run_pinned_otp("enumeration_receipts");
    let selected = run_selected("enumeration_receipts");
    let expected = list(&otp);
    let actual = list(&selected);
    assert_eq!(actual.len(), expected.len());
    for (expected, actual) in expected.iter().zip(actual) {
        let expected = tuple(expected);
        let actual = tuple(actual);
        assert_eq!(&actual[..4], &expected[..4], "raw enumeration invoices");
        assert_eq!(list(&actual[4]).len(), list(&expected[4]).len());
    }
}

#[test]
fn selected_map_ordered_prefix_validation_matches_pinned_otp() {
    let otp = run_pinned_otp("ordered_prefix_validation");
    let selected = run_selected("ordered_prefix_validation");
    assert_eq!(selected, otp);
    assert_eq!(selected, Term::Atom(erly_symbols::Atom::known("true")));
}

#[test]
fn selected_stateless_tail_receipts_match_pinned_otp() {
    let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE)).unwrap();
    let module = dreamvm_ir::lower(&parsed, &dreamvm_bif_erlang::BifTable::new()).unwrap();
    for (name, tail) in [("ordinary_tail", true), ("ordinary_non_tail", false)] {
        let name = erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap();
        let start = module.resolve_function(&name, 1).unwrap();
        let end = module.instructions[start..]
            .iter()
            .position(|instruction| matches!(instruction, dreamvm_ir::Instruction::FuncInfo { .. }))
            .map_or(module.instructions.len(), |offset| start + offset);
        let calls = module.instructions[start..end]
            .iter()
            .filter_map(|instruction| match instruction {
                dreamvm_ir::Instruction::CallExtOnly { dest, .. } if tail => Some(dest),
                dreamvm_ir::Instruction::CallExt { dest, .. } if !tail => Some(dest),
                _ => None,
            })
            .filter(|dest| {
                module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erlang")
                    && module
                        .atom(dest.function)
                        .is_some_and(|atom| atom.as_str() == "atom_to_list")
                    && dest.arity == 1
                    && dest.bif_ref().is_some()
                    && dest.process_bif_index().is_none()
            })
            .count();
        assert_eq!(
            calls, 1,
            "{name} must retain its canonical stateless call shape"
        );
    }
    let otp = run_pinned_otp("ordinary_receipts");
    let selected = run_selected("ordinary_receipts");
    let expected = list(&otp);
    let actual = list(&selected);
    assert_eq!(actual.len(), expected.len());
    for (expected, actual) in expected.iter().zip(actual) {
        assert_eq!(
            &tuple(actual)[..5],
            &tuple(expected)[..5],
            "ordinary tail/non-tail success/error invoice and result"
        );
    }
}
