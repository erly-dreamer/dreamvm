//! Functional traversal evidence from the real selected ETF BIFs.
//!
//! Exact read-site counters prove payload access; source-opening counts alone
//! cannot do so because one qualified reader serves an entire traversal.
#![cfg(feature = "test-observability")]

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::storage_access_observation::{self, StorageAccessCounts};
use erly_etf::{BigInt, Sign, Term};
use std::sync::Arc;

fn run_fixture(function: &str, arguments: &[Term]) -> (Term, StorageAccessCounts) {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let parsed =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fenced_etf_encode"))
            .unwrap();
    let lowered = dreamvm_ir::lower(&parsed, &bifs).unwrap();
    // garbage_collect/0 is OTP bytecode over the selected GC provider.
    // Load the real wrapper so the identity assertions cross an actual GC.
    let erlang = dreamvm_test_fixtures::otp_fixture_bytes("erlang").unwrap();
    let erlang = dreamvm_loader::parse_beam(erlang).unwrap();
    let erlang = dreamvm_ir::lower(&erlang, &bifs).unwrap();
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs).unwrap();
    scheduler
        .activate_portable_module(Arc::new(erlang))
        .unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(lowered))
        .unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(scheduler.atom_table().intern(function).unwrap(), arguments)
        .unwrap();
    let options = if matches!(
        function,
        "encode_reductions"
            | "decode_reductions"
            | "decode_unaligned_reductions"
            | "decode_error_reductions"
    ) {
        SpawnOpts {
            min_heap_size: Some(100_000),
            ..SpawnOpts::default()
        }
    } else {
        SpawnOpts::default()
    };
    let pid = scheduler.spawn_activated_module(module, entry, options);
    // Argument import, module loading and result projection lie outside this
    // bracket. Only the real BIF traversal can call the counted ETF read sites.
    storage_access_observation::reset();
    for _ in 0..10_000 {
        match scheduler.run_one() {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                let reads = storage_access_observation::snapshot();
                return (dreamvm_etf::owned_to_etf(value).unwrap(), reads);
            }
            RunResult::Exception(exited, error) if exited == pid => {
                if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = error {
                    let (class, flags, reason, stack) = exception.into_parts();
                    panic!(
                        "{function}: {class:?} {flags:?}, reason={:?}, stack={:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stack)
                    );
                }
                panic!("{function}: {error:?}");
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("{function} stopped VM")
            }
            _ => {}
        }
    }
    panic!("{function} exceeded its bounded scheduler drive")
}

fn run_size(term: &Term) -> (Term, StorageAccessCounts) {
    run_fixture("size", std::slice::from_ref(term))
}

fn assert_boolean(term: &Term, expected: bool) {
    let Term::Atom(atom) = term else {
        panic!("expected boolean, got {term:?}");
    };
    assert_eq!(atom.as_str(), if expected { "true" } else { "false" });
}

fn assert_iovec_wire(iovec: &Term, original: &Term) {
    let Term::List { elements, tail } = iovec else {
        panic!("expected iovec list, got {iovec:?}");
    };
    assert_eq!(tail.as_ref(), &Term::Nil);
    let mut bytes = Vec::new();
    for element in elements {
        let Term::Binary(part) = element else {
            panic!("iovec leaf must be a binary, got {element:?}");
        };
        bytes.extend_from_slice(part);
    }
    assert_eq!(bytes, erly_etf::encode_with_prefix(original));
}

fn size_result(width: usize) -> Term {
    Term::Integer(i32::try_from(width).unwrap())
}

#[test]
fn actual_binary_sizing_reads_no_payload_chunks() {
    for width in [1024, 1_048_576] {
        let term = Term::Binary(vec![0x5a; width]);
        let (size, reads) = run_size(&term);
        assert_eq!(size, size_result(erly_etf::encode_with_prefix(&term).len()));
        assert_eq!(reads.etf_binary_chunk_reads, 0);
        assert_eq!(reads.etf_bigint_limb_reads, 0);
    }
}

#[test]
fn actual_string_limit_list_encoding_matches_pinned_otp() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let output = std::process::Command::new("timeout")
        .arg("20s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "1:1", "+A", "1", "-noshell", "-eval"])
        .arg(r#"Bins = [term_to_binary(lists:duplicate(N,42)) || N <- [65535,65536]], ok = file:write_file("/dev/stdout",term_to_binary(Bins)), halt()."#)
        .output().unwrap();
    assert!(
        output.status.success(),
        "pinned list oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let oracle = erly_etf::decode_with_prefix(&output.stdout).unwrap();
    let Term::List { elements, tail } = &oracle else {
        panic!("pinned list oracle must return binaries");
    };
    assert_eq!(tail.as_ref(), &Term::Nil);
    assert_eq!(elements.len(), 2);
    for (length, expected) in [65_535, 65_536].into_iter().zip(elements) {
        let list = Term::List {
            elements: vec![Term::SmallInteger(42); length],
            tail: Box::new(Term::Nil),
        };
        let (actual, _) = run_fixture("encode", &[list]);
        assert_eq!(&actual, expected, "length={length}");
    }
}

#[test]
fn literal_area_lists_encode_proper_and_improper_values() {
    let (actual, _) = run_fixture("encode_literal_lists", &[]);
    let list = |values: &[i32], tail| Term::List {
        elements: values
            .iter()
            .map(|value| match u8::try_from(*value) {
                Ok(value) => Term::SmallInteger(value),
                Err(_) => Term::Integer(*value),
            })
            .collect(),
        tail: Box::new(tail),
    };
    let expected = Term::Tuple(vec![
        Term::Binary(erly_etf::encode_with_prefix(&list(&[42, 43], Term::Nil))),
        Term::Binary(erly_etf::encode_with_prefix(&list(
            &[42, 256, 99],
            Term::SmallInteger(7),
        ))),
        Term::Binary(erly_etf::encode_with_prefix(&list(
            &[42, 256, 99],
            Term::Nil,
        ))),
    ]);
    assert_eq!(actual, expected);
}

#[test]
fn actual_tuple_encoding_completes_at_host_step_boundaries() {
    // A tuple with scalar children takes two steps per field, plus its begin
    // and end. Arities 127 and 255 end exactly at a 256-step host boundary.
    for arity in [126, 127, 128, 254, 255, 256] {
        let term = Term::Tuple(
            (1..=arity)
                .map(|value| match u8::try_from(value) {
                    Ok(value) => Term::SmallInteger(value),
                    Err(_) => Term::Integer(value),
                })
                .collect(),
        );
        let expected = erly_etf::encode_with_prefix(&term);
        let (encoded, _) = run_fixture("encode", std::slice::from_ref(&term));
        assert_eq!(encoded, Term::Binary(expected.clone()), "arity={arity}");
        let (iovec, _) = run_fixture("iovec", std::slice::from_ref(&term));
        assert_iovec_wire(&iovec, &term);
        let (size, _) = run_size(&term);
        let size = match size {
            Term::SmallInteger(value) => usize::from(value),
            Term::Integer(value) => usize::try_from(value).unwrap(),
            _ => panic!("external_size must return the wire width"),
        };
        assert_eq!(size, expected.len(), "arity={arity}");
    }
}

#[test]
fn actual_bigint_sizing_reads_only_its_high_limb() {
    for width in [1024, 65_536] {
        let term = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0x5a; width],
        });
        let (size, reads) = run_size(&term);
        assert_eq!(size, size_result(erly_etf::encode_with_prefix(&term).len()));
        assert_eq!(reads.etf_binary_chunk_reads, 0);
        assert_eq!(reads.etf_bigint_limb_reads, 1);
    }
}

#[test]
fn actual_map_scalar_sizing_covers_persistent_projection_without_payload_reads() {
    let term = Term::Map(
        (0..64)
            .map(|key| {
                let value = if key % 2 == 0 {
                    Term::Binary(vec![0x5a; 1024])
                } else {
                    Term::BigInt(BigInt {
                        sign: Sign::Positive,
                        digits: vec![0x5a; 1024],
                    })
                };
                // OTP external.c SMALL_DEF uses SMALL_INTEGER_EXT below 256.
                (Term::SmallInteger(key as u8), value)
            })
            .collect(),
    );
    let (size, reads) = run_size(&term);
    assert_eq!(size, size_result(erly_etf::encode_with_prefix(&term).len()));
    assert_eq!(reads.etf_binary_chunk_reads, 0);
    assert_eq!(reads.etf_bigint_limb_reads, 32);
}

#[test]
fn actual_iovec_scatter_reads_no_payload_and_preserves_original_leaf_across_gc() {
    for width in [1024, 1_048_576] {
        let original = Term::Binary(vec![0x5a; width]);
        let (result, reads) = run_fixture("iovec_identity", std::slice::from_ref(&original));
        let Term::Tuple(fields) = &result else {
            panic!("expected identity result");
        };
        assert_eq!(fields.len(), 3);
        assert_boolean(&fields[0], true);
        assert_boolean(&fields[1], true);
        assert_iovec_wire(&fields[2], &original);
        assert_eq!(reads.etf_binary_chunk_reads, 0);
    }
}

#[test]
fn actual_iovec_subbinary_reuses_its_original_descriptor_before_and_after_gc() {
    let bytes: Vec<u8> = (0..8192).map(|index| index as u8).collect();
    let expected = Term::Binary(bytes[1..bytes.len() - 1].to_vec());
    let (result, reads) = run_fixture("iovec_subbinary_identity", &[Term::Binary(bytes)]);
    let Term::Tuple(fields) = &result else {
        panic!("expected identity result");
    };
    assert_eq!(fields.len(), 3);
    assert_boolean(&fields[0], true);
    assert_boolean(&fields[1], true);
    assert_iovec_wire(&fields[2], &expected);
    assert_eq!(reads.etf_binary_chunk_reads, 0);
}

#[test]
fn actual_iovec_partial_and_unaligned_sources_preserve_wire_geometry() {
    let bytes = vec![0x5a; 8192];
    let mut partial = bytes.clone();
    *partial.last_mut().unwrap() &= 0xf8;
    let partial = Term::BitBinary(erly_etf::BitBinary::new(partial, 5).unwrap());
    let (result, reads) = run_fixture("iovec_partial_identity", &[Term::Binary(bytes.clone())]);
    let Term::Tuple(fields) = &result else {
        panic!("expected identity result");
    };
    assert_eq!(fields.len(), 3);
    assert_boolean(&fields[0], false);
    assert_boolean(&fields[1], false);
    assert_iovec_wire(&fields[2], &partial);
    assert_eq!(
        reads.etf_binary_chunk_reads, 1,
        "aligned partial output reads only its bounded trailing bits"
    );
    let unaligned: Vec<u8> = bytes
        .windows(2)
        .map(|pair| (pair[0] << 3) | (pair[1] >> 5))
        .collect();
    let (result, reads) = run_fixture("iovec_unaligned", &[Term::Binary(bytes)]);
    assert_iovec_wire(&result, &Term::Binary(unaligned));
    assert!(
        reads.etf_binary_chunk_reads > 0,
        "unaligned fallback reads actual payload"
    );
}

#[test]
fn actual_iovec_nested_map_preserves_original_value_and_output_leaf_across_gc() {
    let term = Term::Map(
        (0..64)
            .map(|key| {
                let value = if key == 42 {
                    Term::Binary(vec![0x5a; 8192])
                } else {
                    Term::SmallInteger(key)
                };
                (Term::SmallInteger(key), value)
            })
            .collect(),
    );
    let (result, reads) = run_fixture(
        "iovec_map_identity",
        &[term.clone(), Term::SmallInteger(42)],
    );
    let Term::Tuple(fields) = &result else {
        panic!("expected map identity result");
    };
    assert_eq!(fields.len(), 4);
    assert_boolean(&fields[0], true);
    assert_boolean(&fields[1], true);
    assert_boolean(&fields[2], true);
    assert_iovec_wire(&fields[3], &term);
    assert_eq!(reads.etf_binary_chunk_reads, 0);
}

#[test]
fn actual_iovec_activated_literal_reuses_original_qualified_fragment_leaf_across_gc() {
    let expected = Term::Map(
        (0..64)
            .map(|key| {
                let value = if key == 42 {
                    Term::Binary(vec![b'Z'; 128])
                } else {
                    Term::SmallInteger(key)
                };
                (Term::SmallInteger(key), value)
            })
            .collect(),
    );
    let (result, reads) = run_fixture("iovec_literal_map_identity", &[]);
    let Term::Tuple(fields) = &result else {
        panic!("expected literal identity result");
    };
    assert_eq!(fields.len(), 4);
    assert_boolean(&fields[0], true);
    assert_boolean(&fields[1], true);
    assert_boolean(&fields[2], true);
    assert_iovec_wire(&fields[3], &expected);
    assert_eq!(reads.etf_binary_chunk_reads, 0);
}

#[test]
fn actual_map_wire_order_matches_pinned_otp_with_and_without_deterministic() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let erl = otp.executable("erl").unwrap();
    let output = std::process::Command::new("timeout")
        .arg("20s")
        .arg(erl)
        .args(["+S", "1:1", "+A", "1", "-noshell", "-eval"])
        .arg(
            "Maps = [maps:from_list([{I,I+1000} || I <- lists:seq(0,N-1)]) \
             || N <- [16,64]], \
             Inner = maps:from_list([{I,case I of 42 -> binary:copy(<<90>>,128); _ -> I end} || I <- lists:seq(0,63)]), \
             Nested = maps:from_list([{I,case I of 0 -> Inner; _ -> I end} || I <- lists:seq(0,63)]), \
             Bins = lists:append([[term_to_binary(M), \
             term_to_binary(M,[deterministic]), \
             term_to_binary(M#{7 := 99999}), term_to_binary(M#{7 := 99999},[deterministic])] || M <- Maps]) ++ [term_to_binary(Nested),term_to_binary(Nested,[deterministic]), \
             term_to_binary(Nested#{7 := 99999}),term_to_binary(Nested#{7 := 99999},[deterministic])], \
             ok = file:write_file(\"/dev/stdout\",term_to_binary(Bins)), halt().",
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "pinned map encoding oracle: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    let oracle = erly_etf::decode_with_prefix(&output.stdout).unwrap();
    let Term::List { elements, tail } = &oracle else {
        panic!("pinned map oracle must return a binary list");
    };
    assert_eq!(tail.as_ref(), &Term::Nil);
    assert_eq!(elements.len(), 12);
    assert_ne!(
        elements[4], elements[5],
        "the HAMT oracle distinguishes physical traversal from sorted order",
    );
    for (map_index, width) in [16, 64].into_iter().enumerate() {
        let map = Term::Map(
            (0..width)
                .map(|key| {
                    (
                        Term::SmallInteger(key),
                        Term::Integer(i32::from(key) + 1000),
                    )
                })
                .collect(),
        );
        for (option_index, options) in [
            Term::Nil,
            Term::List {
                elements: vec![Term::Atom(erly_symbols::Atom::known("deterministic"))],
                tail: Box::new(Term::Nil),
            },
        ]
        .into_iter()
        .enumerate()
        {
            let (encoded, reads) = run_fixture("encode", &[map.clone(), options.clone()]);
            if option_index == 1 {
                assert_eq!(encoded, elements[map_index * 4 + option_index]);
                assert!(
                    reads.order_comparisons > 0,
                    "deterministic sorting reaches the real comparator"
                );
            } else {
                // Ordinary HAMT order is not portable across runtime route hashes.
                // The original WideFlat direct-entry provider is forward; no key
                // comparator may silently canonicalize its ordinary output.
                assert_eq!(reads.order_comparisons, 0);
                if width == 16 {
                    assert_eq!(encoded, elements[map_index * 4]);
                }
            }
            let (equal, _) = run_fixture("encode_roundtrip", &[map.clone(), options.clone()]);
            assert_boolean(&equal, true);
            let (updated, _) = run_fixture(
                "encode_updated",
                &[
                    map.clone(),
                    Term::SmallInteger(7),
                    Term::Integer(99999),
                    options,
                ],
            );
            let Term::Tuple(fields) = &updated else {
                panic!("updated roundtrip result");
            };
            assert_boolean(&fields[1], true);
            if option_index == 1 || width == 16 {
                assert_eq!(fields[0], elements[map_index * 4 + option_index + 2]);
            }
            let Term::Binary(wire) = &fields[0] else {
                panic!("updated ETF bytes");
            };
            assert!(
                matches!(&erly_etf::decode_with_prefix(wire).unwrap(), Term::Map(pairs) if pairs.len() == usize::from(width))
            );
        }
    }
    for (function, offset) in [
        ("encode_nested_literal", 8),
        ("encode_updated_nested_literal", 10),
    ] {
        for (index, options) in [
            Term::Nil,
            Term::List {
                elements: vec![Term::Atom(erly_symbols::Atom::known("deterministic"))],
                tail: Box::new(Term::Nil),
            },
        ]
        .into_iter()
        .enumerate()
        {
            let (encoded, _) = run_fixture(function, &[options]);
            let Term::Tuple(fields) = &encoded else {
                panic!("nested roundtrip result");
            };
            assert_boolean(&fields[1], true);
            if index == 1 {
                assert_eq!(fields[0], elements[offset + index]);
            }
            let Term::Binary(wire) = &fields[0] else {
                panic!("nested ETF bytes");
            };
            assert!(
                matches!(&erly_etf::decode_with_prefix(wire).unwrap(), Term::Map(pairs) if pairs.len() == 64)
            );
        }
    }
}

#[test]
fn actual_deterministic_flat_sort_debit_matches_pinned_otp() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let output = std::process::Command::new("timeout")
        .arg("20s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "1:1", "+A", "1", "-noshell", "-eval"])
        .arg(
            "process_flag(min_heap_size,100000),garbage_collect(), \
            Maps=[maps:from_list([{I,V(I)} || I<-lists:seq(0,15)]) || \
            V<-[fun(I)->I+1000 end,fun(I)->{I,I} end]], \
            F=fun(M,O)->{reductions,B}=process_info(self(),reductions), \
                _=term_to_binary(M,O),{reductions,A}=process_info(self(),reductions),A-B end, \
            Rows=[{F(M,[]),F(M,[deterministic])} || M<-Maps], \
            ok=file:write_file(\"/dev/stdout\",term_to_binary(Rows)),halt().",
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let oracle = erly_etf::decode_with_prefix(&output.stdout).unwrap();
    let Term::List { elements: rows, .. } = &oracle else {
        panic!("reduction rows");
    };
    fn integer(term: &Term) -> i64 {
        match term {
            Term::SmallInteger(value) => i64::from(*value),
            Term::Integer(value) => i64::from(*value),
            _ => panic!("reduction integer: {term:?}"),
        }
    }
    for (compound, row) in [false, true].into_iter().zip(rows) {
        let Term::Tuple(otp) = row else {
            panic!("reduction pair");
        };
        let map = Term::Map(
            (0..16)
                .map(|key| {
                    (
                        Term::SmallInteger(key),
                        if compound {
                            Term::Tuple(vec![Term::SmallInteger(key), Term::SmallInteger(key)])
                        } else {
                            Term::Integer(i32::from(key) + 1000)
                        },
                    )
                })
                .collect(),
        );
        let mut measured = Vec::new();
        for options in [
            Term::Nil,
            Term::List {
                elements: vec![Term::Atom(erly_symbols::Atom::known("deterministic"))],
                tail: Box::new(Term::Nil),
            },
        ] {
            let (value, _) = run_fixture("encode_reductions", &[map.clone(), options]);
            let Term::Tuple(fields) = &value else {
                panic!("actual reduction result");
            };
            measured.push(integer(&fields[0]));
        }
        // Identical bytecode brackets cancel process_info and call overhead.
        // At 16 pairs pinned qsort's insertion branch has a fixed work debit;
        // no address-dependent partition seed or topology estimate is involved.
        assert!(integer(&otp[1]) > integer(&otp[0]));
        assert_eq!(
            measured[1] - measured[0],
            integer(&otp[1]) - integer(&otp[0]),
            "compound={compound}, actual={measured:?}, OTP={otp:?}"
        );
    }
}

#[test]
fn nonbyte_prefix_and_improper_tail_debit_match_pinned_otp() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let output = std::process::Command::new("timeout")
        .arg("20s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "1:1", "+A", "1", "-noshell", "-eval"])
        .arg(
            "Path=filename:join(hd(init:get_plain_arguments()),\"fenced_etf_encode\"), \
            {module,fenced_etf_encode}=code:load_abs(Path), P=self(), \
            Cases=[lists:duplicate(N,42) ++ [256,99|Tail] || \
                N<-[2,31,32,1023,1024], Tail<-[[],7]], \
            Rows=[begin spawn_opt(fun()->P!{self(),fenced_etf_encode:encode_reductions(T,[])} end, \
                [{min_heap_size,100000}]), receive {_,R}->R end end || T<-Cases], \
            ok=file:write_file(\"/dev/stdout\",term_to_binary(Rows)),halt().",
        )
        .arg("-extra")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../dreamvm-test-fixtures/fixtures"
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let oracle = erly_etf::decode_with_prefix(&output.stdout).unwrap();
    let Term::List { elements: rows, .. } = &oracle else {
        panic!("reduction rows");
    };
    let mut rows = rows.iter();
    for prefix in [2, 31, 32, 1023, 1024] {
        for improper in [false, true] {
            let mut elements = vec![Term::SmallInteger(42); prefix];
            elements.extend([Term::Integer(256), Term::SmallInteger(99)]);
            let term = Term::List {
                elements,
                tail: Box::new(if improper {
                    Term::SmallInteger(7)
                } else {
                    Term::Nil
                }),
            };
            let (actual, _) = run_fixture("encode_reductions", &[term, Term::Nil]);
            assert_eq!(
                &actual,
                rows.next().expect("OTP row"),
                "prefix={prefix}, improper={improper}"
            );
        }
    }
    assert!(rows.next().is_none());
}

#[test]
fn actual_decode_work_boundaries_match_pinned_otp_exactly() {
    fn tuple(arity: u8) -> Vec<u8> {
        let mut bytes = vec![131, 104, arity];
        for _ in 0..arity {
            bytes.extend_from_slice(&[97, 1]);
        }
        bytes
    }
    fn map(pairs: u8) -> Vec<u8> {
        let mut bytes = vec![131, 116, 0, 0, 0, pairs];
        for key in 0..pairs {
            bytes.extend_from_slice(&[97, key, 97, 1]);
        }
        bytes
    }
    fn native_chain(depth: usize) -> Vec<u8> {
        let mut term = Term::SmallInteger(1);
        for _ in 0..depth {
            term = Term::native_record(erly_etf::NativeRecord {
                module: erly_symbols::Atom::known("fixture"),
                name: erly_symbols::Atom::known("chain"),
                is_exported: true,
                fields: vec![(erly_symbols::Atom::known("field"), term)],
            });
        }
        erly_etf::encode_with_prefix(&term)
    }
    let mut cases = vec![
        vec![131, 106],
        tuple(41),
        tuple(42),
        tuple(83),
        tuple(84),
        map(0),
        map(31),
        map(32),
        native_chain(1),
        native_chain(64),
    ];
    for len in [125_u16, 126] {
        let mut bytes = vec![131, 107];
        bytes.extend_from_slice(&len.to_be_bytes());
        bytes.resize(bytes.len() + usize::from(len), 7);
        cases.push(bytes);
    }
    for len in [1007_u32, 1008] {
        let mut bytes = vec![131, 109];
        bytes.extend_from_slice(&len.to_be_bytes());
        bytes.resize(bytes.len() + len as usize, 7);
        cases.push(bytes);
    }
    for (counts, child) in [
        (
            [20_u8, 21, 42, 43],
            erly_etf::encode_with_prefix(&Term::Export(erly_etf::Export {
                module: erly_symbols::Atom::known("erlang"),
                function: erly_symbols::Atom::known("length"),
                arity: 1,
            })),
        ),
        (
            [15, 16, 31, 32],
            erly_etf::encode_with_prefix(&Term::new_fun(erly_etf::NewFun {
                size: 0,
                arity: 0,
                uniq: [3; 16],
                index: 1,
                module: erly_symbols::Atom::known("fixture"),
                old_index: 1,
                old_uniq: 2,
                pid: erly_symbols::Pid::new(erly_symbols::Atom::known("nonode@nohost"), 0, 0, 0),
                free_vars: Vec::new(),
            })),
        ),
    ] {
        for count in counts {
            let mut bytes = vec![131, 104, count];
            for _ in 0..count {
                bytes.extend_from_slice(&child[1..]);
            }
            cases.push(bytes);
        }
    }
    let mut compressed = vec![131, 80, 0, 0, 0, 1, 0x78, 0x01];
    for _ in 0..30 {
        compressed.extend_from_slice(&[0, 0, 0, 255, 255]);
    }
    compressed.extend_from_slice(&[1, 1, 0, 254, 255, 106, 0, 107, 0, 107]);
    cases.push(compressed);
    let unaligned = [cases[12].clone(), cases[13].clone()];
    let cases: Vec<_> = cases
        .into_iter()
        .map(|bytes| ("decode_reductions", bytes))
        .chain(
            unaligned
                .into_iter()
                .map(|bytes| ("decode_unaligned_reductions", bytes)),
        )
        .collect();
    let wire_cases = cases
        .iter()
        .map(|(function, bytes)| {
            format!(
                "{{{function},<<{}>>}}",
                bytes
                    .iter()
                    .map(u8::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let fixture = dreamvm_test_fixtures::fixture_path("fenced_etf_encode").with_extension("");
    let eval = format!(
        "{{module,fenced_etf_encode}}=code:load_abs(\"{}\"), P=self(), \
        Rows=[begin Child=spawn_opt(fun()->P!{{self(),apply(fenced_etf_encode,F,[B,[]])}} end, \
            [{{min_heap_size,100000}}]), receive {{Child,{{Cost,_}}}}->Cost end end || {{F,B}}<-[{wire_cases}]], \
        ok=file:write_file(\"/dev/stdout\",term_to_binary(Rows)),halt().",
        fixture.display(),
    );
    let output = std::process::Command::new("timeout")
        .arg("20s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "1:1", "+A", "1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let oracle = erly_etf::decode_with_prefix(&output.stdout).unwrap();
    let Term::List {
        elements: oracle, ..
    } = &oracle
    else {
        panic!("codec reduction rows");
    };
    fn integer(term: &Term) -> i64 {
        match term {
            Term::SmallInteger(n) => i64::from(*n),
            Term::Integer(n) => i64::from(*n),
            _ => panic!("reduction count {term:?}"),
        }
    }
    let mut actual = Vec::new();
    for (function, bytes) in cases {
        let (result, _) = run_fixture(function, &[Term::Binary(bytes), Term::Nil]);
        let Term::Tuple(fields) = &result else {
            panic!("decode reduction bracket");
        };
        actual.push(integer(&fields[0]));
    }
    let expected: Vec<_> = oracle.iter().map(integer).collect();
    // The same bytecode brackets cancel fixed process_info and BIF ingress.
    // No tolerance hides a whole reduction at an exact /128 boundary.
    let actual_delta: Vec<_> = actual.iter().map(|cost| cost - actual[0]).collect();
    let expected_delta: Vec<_> = expected.iter().map(|cost| cost - expected[0]).collect();
    assert_eq!(
        actual_delta, expected_delta,
        "structure, payload, inflation and alignment codec fees"
    );
}

#[test]
fn borrowed_export_safe_admission_and_stub_visibility_match_pinned_otp() {
    let values = [
        erly_etf::Export {
            module: erly_symbols::Atom::known("erlang"),
            function: erly_symbols::Atom::known("length"),
            arity: 1,
        },
        erly_etf::Export {
            module: erly_symbols::Atom::known("fenced_etf_encode"),
            function: erly_symbols::Atom::known("export_stub_target"),
            arity: 7,
        },
    ];
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let fixture = dreamvm_test_fixtures::fixture_path("fenced_etf_encode").with_extension("");
    for value in values {
        let bytes = erly_etf::encode_with_prefix(&Term::Export(value));
        let wire = bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let eval = format!(
            r#"{{module,fenced_etf_encode}}=code:load_abs("{}"), Result=fenced_etf_encode:export_admission(<<{wire}>>), ok=file:write_file("/dev/stdout",term_to_binary(Result)),halt()."#,
            fixture.display()
        );
        let output = std::process::Command::new("timeout")
            .arg("20s")
            .arg(otp.executable("erl").unwrap())
            .args(["+S", "1:1", "+A", "1", "-noshell", "-eval"])
            .arg(eval)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected = erly_etf::decode_with_prefix(&output.stdout).unwrap();
        let (actual, _) = run_fixture("export_admission", &[Term::Binary(bytes)]);
        assert_eq!(actual, expected);
    }
}

#[test]
fn local_wrapper_hash_selection_and_following_identity_match_pinned_otp() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let fixture = dreamvm_test_fixtures::fixture_path("fenced_etf_encode").with_extension("");
    for size in [0, 1024, 1_048_576] {
        let eval = format!(
            r#"{{module,fenced_etf_encode}}=code:load_abs("{}"), Result=fenced_etf_encode:local_wrapper_edges({size}), ok=file:write_file("/dev/stdout",term_to_binary(Result)),halt()."#,
            fixture.display()
        );
        let output = std::process::Command::new("timeout")
            .env("ERL_CRASH_DUMP", "/dev/null")
            .arg("20s")
            .arg(otp.executable("erl").unwrap())
            .args(["+S", "1:1", "+A", "1", "-noshell", "-eval"])
            .arg(eval)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected = erly_etf::decode_with_prefix(&output.stdout).unwrap();
        let (actual, _) = run_fixture("local_wrapper_edges", &[Term::Integer(size)]);
        assert_eq!(actual, expected, "LOCAL payload bytes={size}");
    }
}

#[test]
fn failed_sizing_does_not_bill_private_physical_slices() {
    let cases = [
        ("tuple", 0),
        ("tuple", 1000),
        ("tuple", 100_000),
        ("local", 0),
        ("local", 1024),
        ("local", 65_536),
    ];
    let wire_cases = cases
        .iter()
        .map(|(kind, size)| format!("{{{kind},{size}}}"))
        .collect::<Vec<_>>()
        .join(",");
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let fixture = dreamvm_test_fixtures::fixture_path("fenced_etf_encode").with_extension("");
    let eval = format!(
        "{{module,fenced_etf_encode}}=code:load_abs(\"{}\"), P=self(), \
         Rows=[begin Child=spawn_opt(fun()->P!{{self(),fenced_etf_encode:decode_error_reductions(K,N)}} end, \
         [{{min_heap_size,100000}}]), receive {{Child,Row}}->Row end end || {{K,N}}<-[{wire_cases}]], \
         ok=file:write_file(\"/dev/stdout\",term_to_binary(Rows)),halt().",
        fixture.display()
    );
    let output = std::process::Command::new("timeout")
        .env("ERL_CRASH_DUMP", "/dev/null")
        .arg("20s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "1:1", "+A", "1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = erly_etf::decode_with_prefix(&output.stdout).unwrap();
    let Term::List {
        elements: expected, ..
    } = &expected
    else {
        panic!("error receipt rows");
    };
    let mut actual = Vec::new();
    for (kind, size) in cases {
        actual.push(
            run_fixture(
                "decode_error_reductions",
                &[
                    Term::Atom(erly_symbols::Atom::known(kind)),
                    Term::Integer(size),
                ],
            )
            .0,
        );
    }
    fn normalized(rows: &[Term]) -> Vec<(i64, Term)> {
        let mut baseline = None;
        rows.iter()
            .map(|row| {
                let Term::Tuple(fields) = row else {
                    panic!("error receipt row");
                };
                let cost = match fields[0] {
                    Term::SmallInteger(n) => i64::from(n),
                    Term::Integer(n) => i64::from(n),
                    _ => panic!("error receipt cost"),
                };
                (cost - *baseline.get_or_insert(cost), fields[1].clone())
            })
            .collect()
    }
    assert_eq!(normalized(&actual), normalized(expected));
}
