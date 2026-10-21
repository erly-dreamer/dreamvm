//! Real BEAM and pinned OTP receipts for the rooted ERTS diagnostic printer.

use std::process::Command;

use dreamvm_test_harness::Harness;
use erly_etf::Term;
use erly_symbols::Atom;

const FIXTURE: &str = "term_printer_private_work";

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
}

fn run_dream(function: &str) -> Term {
    let mut harness = Harness::new();
    harness.load_fixture(FIXTURE).expect("load real printer fixture");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .unwrap_or_else(|failure| panic!("{function}/0 failed: {failure:?}"))
}

#[test]
fn real_printer_receipts_match_pinned_otp_without_gc() {
    let result = run_dream("oracle");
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
    assert_eq!(*summaries[0], Term::Tuple(vec![atom("ok"), Term::SmallInteger(1)]));
    assert!(matches!(summaries[1], Term::Tuple(parts) if parts.len() == 3 && parts[0] == atom("list") && parts[1] == Term::Integer(760)));
    assert!(matches!(summaries[2], Term::Tuple(parts) if parts.len() == 3 && parts[0] == atom("list") && parts[1] == Term::Integer(1_694)));
    assert_eq!(*summaries[3], atom("badarg"));
    for summary in &summaries[4..] {
        assert_eq!(**summary, Term::Tuple(vec![atom("ok"), atom("true")]));
    }
}

#[test]
fn real_printer_returns_complete_pinned_otp_byte_charlists() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), \
         Result={FIXTURE}:printer_strings(), \
         ok=file:write_file(\"/dev/stdout\",term_to_binary(Result)), halt().",
        fixture.display(),
    );
    let output = Command::new(otp.executable("erl").expect("pinned erl"))
        .args(["+S", "1:1", "+SDcpu", "1:1", "+SDio", "1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned printer output oracle");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = erly_etf::decode_with_prefix(&output.stdout)
        .expect("pinned OTP emits the complete byte charlists");
    assert_eq!(run_dream("printer_strings"), expected);
}
