#![allow(missing_docs)]

use std::process;

use dreamvm_test_harness::{Harness, Term};
use erly_symbols::Atom;
use sha2::{Digest, Sha256};

const FIXTURE: &str = "term_to_binary_fun_environment_test";
const ENTRY: &str = "work";
const REPETITIONS: i64 = 256;
const SEED: u8 = 10;
const _: () = assert!(cfg!(feature = "selected-etf-fun-env-index-consumer"));
const _: () = assert!(!cfg!(feature = "test-observability"));
const ROWS: [Row; 5] = [
    Row {
        mode: "empty",
        captures: 0,
    },
    Row {
        mode: "one",
        captures: 1,
    },
    Row {
        mode: "eight",
        captures: 8,
    },
    Row {
        mode: "thirtytwo",
        captures: 32,
    },
    Row {
        mode: "sixtyfour",
        captures: 64,
    },
];

struct Row {
    mode: &'static str,
    captures: usize,
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(mode) = args.next() else {
        usage();
    };
    if args.next().is_some() {
        usage();
    }
    let Some(row) = ROWS.iter().find(|row| row.mode == mode) else {
        eprintln!("unknown row {mode:?}");
        usage();
    };

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .unwrap_or_else(|error| panic!("{FIXTURE}.beam must load: {error}"));
    let row_atom = Atom::from_utf8(row.mode.as_bytes()).expect("row name is a valid atom");
    let output = harness
        .call(
            FIXTURE,
            ENTRY,
            &[Term::Atom(row_atom), Term::SmallInteger(SEED)],
        )
        .result
        .unwrap_or_else(|error| panic!("{FIXTURE}:{ENTRY}/2 raised: {error}"));
    let output = dreamvm_etf::owned_to_etf(output).expect("fixed-work result must project to ETF");
    let Term::Tuple(fields) = &output else {
        panic!("fixed-work result must be a six-field tuple: {output:?}");
    };
    assert_eq!(fields.len(), 6, "fixed-work tuple schema changed");
    assert_eq!(
        integer(&fields[0]),
        REPETITIONS,
        "serialization count changed"
    );
    assert_eq!(
        integer(&fields[1]),
        row.captures as i64,
        "fun_info/2 environment count changed"
    );

    let bytes_per_term = integer(&fields[2]);
    let total_bytes = integer(&fields[3]);
    assert!(bytes_per_term > 0, "term_to_binary output must be nonempty");
    assert_eq!(
        total_bytes,
        REPETITIONS * bytes_per_term,
        "BEAM loop must account for every full serialization"
    );
    assert_eq!(
        fields[4],
        expected_value(row.captures, SEED),
        "round-tripped closure returned the wrong captured values"
    );
    let Term::Binary(encoded_fun) = &fields[5] else {
        panic!("fixed-work result must carry the complete encoded fun");
    };
    let decoded = erly_etf::decode_with_prefix(encoded_fun)
        .expect("term_to_binary output must decode as ETF");
    let Term::NewFun(fun) = &decoded else {
        panic!("captured local closure must encode as NEW_FUN_EXT");
    };
    assert_eq!(fun.free_vars.len(), row.captures);
    assert_eq!(fun.num_free() as usize, row.captures);
    assert_eq!(fun.arity, 0, "fixture closure arity changed");
    let expected_environment = expected_environment(row.captures, SEED);
    for expected in &expected_environment {
        assert!(
            fun.free_vars.contains(expected),
            "serialized fun must retain every expected captured value"
        );
    }

    // Hash the fixture's known small-integer captures in emitted order without
    // cloning the decoded ETF terms.
    let mut environment_values = Vec::with_capacity(32 + 9 * fun.free_vars.len());
    environment_values.extend_from_slice(b"small-integer-captures-v1");
    environment_values.extend_from_slice(&(fun.free_vars.len() as u64).to_le_bytes());
    for captured in &fun.free_vars {
        let Term::SmallInteger(value) = captured else {
            panic!("fixture captures must remain small integers: {captured:?}");
        };
        environment_values.push(b'i');
        environment_values.extend_from_slice(&i64::from(*value).to_le_bytes());
    }
    let environment_digest = hex(&Sha256::digest(environment_values));

    println!(
        "schema=dreamvm-perf-v1 workload=term-to-binary-fun-environment row={} repetitions={} captures={} environment_sha256={}",
        row.mode, REPETITIONS, row.captures, environment_digest
    );
}

fn integer(term: &Term) -> i64 {
    match term {
        Term::SmallInteger(value) => i64::from(*value),
        Term::Integer(value) => i64::from(*value),
        other => panic!("expected integer, got {other:?}"),
    }
}

fn expected_value(captures: usize, seed: u8) -> Term {
    match captures {
        0 => Term::Atom(Atom::from_utf8(b"no_captures").unwrap()),
        1 => Term::SmallInteger(seed + 1),
        count => Term::Tuple(
            (1..=count)
                .map(|offset| Term::SmallInteger(seed + offset as u8))
                .collect(),
        ),
    }
}

fn expected_environment(captures: usize, seed: u8) -> Vec<Term> {
    (1..=captures)
        .map(|offset| Term::SmallInteger(seed + offset as u8))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

fn usage() -> ! {
    eprintln!("usage: selected_etf_fun_environment ROW");
    eprintln!("rows: empty, one, eight, thirtytwo, sixtyfour");
    process::exit(2);
}
