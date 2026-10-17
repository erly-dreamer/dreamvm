//! Fixed-work owning-Harness consumer for the selected Unicode byte window.
//!
//! `unicode_conv_wrapper:ctb2/2` calls `unicode:characters_to_binary/2` through
//! the committed CallExt fixture. Its source explains why entering `unicode`
//! directly would hit the loaded module's `nif_error` stub instead of the
//! native BIF. The ASCII cases wrap the binary with a following codepoint, so
//! the input is not eligible for the BIF's whole-binary return shortcut. The
//! large Latin-1 case expands each high byte to two UTF-8 bytes.

#![allow(missing_docs)]

use std::hint::black_box;

use dreamvm_test_harness::{Harness, Term};
use erly_symbols::Atom;

const _: () = assert!(cfg!(feature = "unicode-borrowed-window-consumer"));
const _: () = assert!(!cfg!(feature = "test-observability"));

const ITERATIONS: usize = 1_024;
const LARGE_BINARY_BYTES: usize = 8_193;
const ROW_NAMES: &str = "small-ascii,large-ascii,large-latin1,fragmented-utf8";
const MODULE: &str = "unicode_conv_wrapper";
const ENTRY: &str = "ctb2";
const DIGEST_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const DIGEST_PRIME: u64 = 0x0000_0100_0000_01b3;

struct Case {
    input: Term,
    encoding: &'static str,
    expected: Vec<u8>,
    input_bytes: usize,
}

fn binary(bytes: Vec<u8>) -> Term {
    Term::Binary(bytes)
}

fn list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn ascii_case(bytes: &[u8]) -> Case {
    let mut expected = bytes.to_vec();
    expected.push(b'!');
    Case {
        input: list(vec![binary(bytes.to_vec()), Term::SmallInteger(b'!')]),
        encoding: "utf8",
        expected,
        input_bytes: bytes.len() + 1,
    }
}

fn case(name: &str) -> Case {
    match name {
        "small-ascii" => ascii_case(b"dream"),
        "large-ascii" => {
            let bytes = vec![b'a'; LARGE_BINARY_BYTES];
            ascii_case(&bytes)
        }
        "large-latin1" => {
            let input = vec![0xff; LARGE_BINARY_BYTES];
            let mut expected = Vec::with_capacity(LARGE_BINARY_BYTES * 2);
            for _ in 0..LARGE_BINARY_BYTES {
                expected.extend_from_slice(&[0xc3, 0xbf]);
            }
            Case {
                input: binary(input),
                encoding: "latin1",
                expected,
                input_bytes: LARGE_BINARY_BYTES,
            }
        }
        "fragmented-utf8" => Case {
            input: list(vec![
                binary(vec![0xe2]),
                binary(vec![0x82]),
                binary(vec![0xac]),
            ]),
            encoding: "utf8",
            expected: vec![0xe2, 0x82, 0xac],
            input_bytes: 3,
        },
        _ => usage(),
    }
}

fn digest_bytes(mut digest: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        digest = (digest ^ u64::from(byte)).wrapping_mul(DIGEST_PRIME);
    }
    digest
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(row) = args.next() else {
        usage();
    };
    if args.next().is_some() {
        usage();
    }
    if !ROW_NAMES.split(',').any(|name| name == row.as_str()) {
        usage();
    }

    let Case {
        input,
        encoding,
        expected,
        input_bytes,
    } = case(&row);
    let args = [input, Term::Atom(Atom::known(encoding))];
    let expected_result_digest = digest_bytes(DIGEST_OFFSET, &expected);

    let mut harness = Harness::new();
    for fixture in [
        "otp/binary",
        "otp/unicode_util",
        "otp/unicode",
        MODULE,
    ] {
        harness
            .load_fixture(fixture)
            .unwrap_or_else(|error| panic!("{fixture}.beam must load: {error}"));
    }

    let mut result_digest = DIGEST_OFFSET;
    let mut completed = 0;
    for _ in 0..ITERATIONS {
        let result = black_box(&harness)
            .call(MODULE, ENTRY, &args)
            .expect_ok();
        let result = dreamvm_etf::owned_to_etf(result)
            .unwrap_or_else(|error| panic!("project Unicode result: {error}"));
        let Term::Binary(result) = result else {
            panic!("unicode:characters_to_binary/2 must return a binary");
        };
        let actual_result_digest = digest_bytes(DIGEST_OFFSET, &result);
        assert_eq!(
            actual_result_digest, expected_result_digest,
            "full output byte digest"
        );
        result_digest = result_digest.wrapping_add(actual_result_digest);
        completed += 1;
    }

    let expected_digest = expected_result_digest.wrapping_mul(ITERATIONS as u64);
    assert_eq!(completed, ITERATIONS);
    assert_eq!(result_digest, expected_digest, "all result digests");

    println!(
        "schema=dreamvm-perf-v1 workload=unicode-borrowed-window row={row} iterations={ITERATIONS} completed={completed} input_bytes={} output_bytes={} full_result_digests_checked=true expected_result_digest={expected_result_digest} result_digest={result_digest} candidate_feature={}",
        input_bytes,
        expected.len(),
        if cfg!(feature = "unicode-borrowed-window") {
            "on"
        } else {
            "off"
        }
    );
    println!(
        "work_digest=unicode-borrowed-window:{row}:{ITERATIONS}:{}:{result_digest}",
        input_bytes
    );
}

fn usage() -> ! {
    eprintln!("usage: unicode_borrowed_window_consumer ROW\nrows: {ROW_NAMES}");
    std::process::exit(2);
}
