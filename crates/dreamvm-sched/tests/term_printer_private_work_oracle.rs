#![cfg(feature = "beam")]

//! Real BEAM and pinned OTP receipts for the rooted ERTS diagnostic printer.

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_test_harness::Harness;
use erly_etf::Term;
use erly_symbols::Atom;

const FIXTURE: &str = "term_printer_private_work";
static ORACLE_SERIAL: AtomicUsize = AtomicUsize::new(0);

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
}

fn run_dream(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("load real printer fixture");
    let result = harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .unwrap_or_else(|failure| panic!("{function}/0 failed: {failure:?}"));
    dreamvm_etf::owned_to_etf(result).expect("printer result has a portable ETF form")
}

fn receipt_rows(result: &Term) -> Vec<Term> {
    let Term::List { elements, tail } = result else {
        panic!("printer receipt fixture returned {result:?}");
    };
    assert_eq!(**tail, Term::Nil);
    elements
        .iter()
        .map(|row| {
            let Term::Tuple(fields) = row else {
                panic!("printer receipt row is not a tuple: {row:?}");
            };
            let [label, Term::Tuple(receipt)] = fields.as_slice() else {
                panic!("printer receipt row has unexpected shape: {row:?}");
            };
            let [reductions, no_gc, _summary] = receipt.as_slice() else {
                panic!("printer receipt has unexpected shape: {row:?}");
            };
            Term::Tuple(vec![label.clone(), reductions.clone(), no_gc.clone()])
        })
        .collect()
}

fn pinned_oracle() -> Term {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let result_path = std::env::temp_dir().join(format!(
        "dream-printer-oracle-{}-{}.etf",
        std::process::id(),
        ORACLE_SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), \
         Rows=[{{Label,R,G}} || {{Label,{{R,G,_}}}} <- {FIXTURE}:oracle()], \
         SortReceipt={FIXTURE}:sort_worker_receipt(), \
         Result={{Rows,{FIXTURE}:printer_strings(),SortReceipt}}, \
         ok=file:write_file(\"{}\",term_to_binary(Result)), halt().",
        fixture.display(),
        result_path.display(),
    );
    let output = Command::new(otp.executable("erl").expect("pinned erl"))
        .args([
            "+S", "1:1", "+SDcpu", "1:1", "+SDio", "1", "-noshell", "-eval",
        ])
        .arg(eval)
        .output()
        .expect("run pinned printer oracle");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // display/1 writes diagnostics to stdout, so the complete ETF reply has
    // its own file rather than sharing or scanning that byte stream.
    let bytes = std::fs::read(&result_path).expect("read pinned printer oracle ETF");
    std::fs::remove_file(&result_path).expect("remove pinned printer oracle ETF");
    erly_etf::decode_with_prefix(&bytes).expect("pinned OTP emits printer oracle terms")
}

#[test]
fn real_printer_receipts_match_pinned_otp_without_gc() {
    let result = run_dream("oracle");
    let reference = pinned_oracle();
    let Term::Tuple(reference_parts) = &reference else {
        panic!("pinned printer oracle returned {reference:?}");
    };
    assert_eq!(reference_parts.len(), 3);
    let Term::List {
        elements: reference_rows,
        tail: reference_tail,
    } = &reference_parts[0]
    else {
        panic!(
            "pinned printer receipt rows returned {:?}",
            reference_parts[0]
        );
    };
    assert_eq!(**reference_tail, Term::Nil);
    assert_eq!(receipt_rows(&result), *reference_rows);
    let Term::List { elements, tail } = &result else {
        panic!("printer receipt fixture returned {result:?}");
    };
    assert_eq!(**tail, Term::Nil);
    assert_eq!(elements.len(), 6);
    let expected_labels = [
        "abs",
        "shallow_string",
        "deep_string",
        "bad_precision",
        "shallow_display",
        "deep_display",
    ];
    let mut summaries = Vec::new();
    for (row, label) in elements.iter().zip(expected_labels) {
        let Term::Tuple(fields) = row else {
            panic!("printer receipt row is not a tuple: {row:?}");
        };
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0], atom(label));
        let Term::Tuple(receipt) = &fields[1] else {
            panic!("printer receipt is not a tuple: {row:?}");
        };
        assert_eq!(receipt.len(), 3);
        assert_eq!(receipt[0], Term::SmallInteger(1), "{label} public receipt");
        assert_eq!(receipt[1], atom("true"), "{label} collection count");
        summaries.push(&receipt[2]);
    }
    assert_eq!(
        *summaries[0],
        Term::Tuple(vec![atom("ok"), Term::SmallInteger(1)])
    );
    assert!(
        matches!(summaries[1], Term::Tuple(parts) if parts.len() == 3 && parts[0] == atom("list") && parts[1] == Term::Integer(760))
    );
    assert!(
        matches!(summaries[2], Term::Tuple(parts) if parts.len() == 3 && parts[0] == atom("list") && parts[1] == Term::Integer(1_694))
    );
    assert_eq!(*summaries[3], atom("badarg"));
    for summary in &summaries[4..] {
        assert_eq!(**summary, Term::Tuple(vec![atom("ok"), atom("true")]));
    }
    let sort_result = run_dream("sort_worker_receipt");
    let Term::Tuple(sort_receipt) = &sort_result else {
        panic!("printer sort receipt returned {sort_result:?}");
    };
    assert_eq!(sort_receipt.len(), 3);
    assert_eq!(
        sort_result, reference_parts[2],
        "retained sort keeps the exact pinned public receipt"
    );
    assert_eq!(sort_receipt[0], Term::SmallInteger(1));
    assert_eq!(sort_receipt[1], atom("true"));
}

#[test]
fn real_printer_returns_complete_pinned_otp_byte_charlists() {
    let reference = pinned_oracle();
    let Term::Tuple(parts) = &reference else {
        panic!("pinned printer oracle returned {reference:?}");
    };
    assert_eq!(parts.len(), 3);
    assert_eq!(run_dream("printer_strings"), parts[1]);
}

#[test]
fn real_printer_large_map_preserves_all_associations() {
    let mut harness = Harness::new();
    harness.load_fixture("fun_call_test").unwrap();
    let pairs: Vec<_> = (1..=40)
        .map(|value| (Term::SmallInteger(value), Term::SmallInteger(value)))
        .collect();
    let value = harness
        .run_scheduled_etf(
            "fun_call_test",
            "apply_local",
            &[
                Term::Export(erly_etf::Export {
                    module: Atom::known("erts_internal"),
                    function: Atom::known("term_to_string"),
                    arity: 2,
                }),
                Term::List {
                    elements: vec![Term::Map(pairs), atom("undefined")],
                    tail: Box::new(Term::Nil),
                },
            ],
        )
        .result
        .unwrap();
    let value = dreamvm_etf::owned_to_etf(value).unwrap();
    let Term::List { elements, tail } = &value else {
        panic!("printer must return a byte charlist")
    };
    assert_eq!(**tail, Term::Nil);
    let bytes: Vec<_> = elements
        .iter()
        .map(|value| match value {
            Term::SmallInteger(byte) => *byte,
            _ => panic!("printer charlist must contain bytes"),
        })
        .collect();
    let text = String::from_utf8(bytes).unwrap();
    let associations = text.strip_prefix("#{").unwrap().strip_suffix('}').unwrap();
    let mut actual = std::collections::BTreeMap::new();
    for association in associations.split(',') {
        let (key, value) = association.split_once("=>").unwrap();
        assert!(
            actual
                .insert(key.parse::<u8>().unwrap(), value.parse::<u8>().unwrap())
                .is_none()
        );
    }
    assert_eq!(actual, (1..=40).map(|value| (value, value)).collect());
}
