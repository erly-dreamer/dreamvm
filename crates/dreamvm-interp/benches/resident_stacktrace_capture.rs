//! Fixed real-BEAM stacktrace-capture consumer for the owning interpreter.

#![allow(missing_docs)]

use std::fmt::Write as _;

use dreamvm_test_harness::{Harness, Term};
use erly_symbols::Atom;

const FIXTURE: &str = "try_after_reraise_class";
const REPEATS: i64 = 1_024;

fn atom(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("fixed atom name"))
}

fn integer(term: &Term, field: usize) -> i64 {
    match term {
        Term::SmallInteger(value) => i64::from(*value),
        Term::Integer(value) => i64::from(*value),
        other => panic!("result field {field} must be an integer, got {other:?}"),
    }
}

fn main() {
    let row_text = std::env::var("DREAM_F19_ROW")
        .expect("DREAM_F19_ROW selects one fixed resident stacktrace row");
    let (row_atom, chain_depth, backtrace_depth) = match row_text.as_str() {
        "deep-default" => ("deep_default", 256, 8),
        "deep-cap-one" => ("deep_cap_one", 256, 1),
        "full-depth" => ("full_depth", 64, 128),
        "shallow-default" => ("shallow_default", 1, 8),
        _ => panic!("unknown DREAM_F19_ROW: {row_text}"),
    };

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("try_after_reraise_class fixture must load");
    let value = harness
        .run_scheduled_etf(
            FIXTURE,
            "stacktrace_capture_fixed_work",
            &[atom(row_atom), atom("f19_invalid_abs")],
        )
        .expect_ok();
    let Term::Tuple(ref fields) =
        dreamvm_etf::owned_to_etf(value).expect("stacktrace result must be representable as ETF")
    else {
        panic!("expected stacktrace fixed-work result tuple");
    };
    assert_eq!(fields.len(), 8, "fixture result has its complete contract");
    assert_eq!(fields[0], atom("f19_stacktrace_capture"));
    assert_eq!(fields[1], atom(row_atom));
    assert_eq!(integer(&fields[2], 2), chain_depth);
    assert_eq!(integer(&fields[3], 3), backtrace_depth);
    assert_eq!(integer(&fields[4], 4), REPEATS);
    assert_eq!(integer(&fields[5], 5), REPEATS);

    let sample_frames = integer(&fields[6], 6);
    assert!(sample_frames > 0 && sample_frames <= backtrace_depth);
    match row_text.as_str() {
        "deep-default" => assert_eq!(sample_frames, backtrace_depth),
        "deep-cap-one" => assert_eq!(sample_frames, 1),
        "full-depth" => assert!(sample_frames > chain_depth),
        "shallow-default" => assert!(sample_frames < backtrace_depth),
        _ => unreachable!("row was validated above"),
    }
    let Term::Binary(sample_etf) = &fields[7] else {
        panic!("result field 7 must carry the complete captured trace ETF");
    };
    let mut sample_hex = String::with_capacity(sample_etf.len() * 2);
    for byte in sample_etf {
        write!(&mut sample_hex, "{byte:02x}").expect("writing to String cannot fail");
    }

    println!(
        "schema=dreamvm-perf-v1 workload=resident-stacktrace-cap row={row_text} \
         chain_depth={chain_depth} backtrace_depth={backtrace_depth} \
         requested={REPEATS} completed={REPEATS} sample_frames={sample_frames} \
         trace_control=complete-etf"
    );
    println!("stacktrace_sample_etf={sample_hex}");
    println!(
        "work_digest=resident-stacktrace-cap:{row_text}:{chain_depth}:\
         {backtrace_depth}:{REPEATS}:{REPEATS}:{sample_frames}"
    );
}
