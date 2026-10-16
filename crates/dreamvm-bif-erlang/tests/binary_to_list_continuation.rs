//! Large selected `erlang:binary_to_list/1` result through a real BEAM caller.

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const OTP_CONTEXT_REDS: usize = 4_000;
const BYTES_PER_REDUCTION: usize = 256;
const OTP_FIRST_CHUNK: usize = (OTP_CONTEXT_REDS + 1) * BYTES_PER_REDUCTION;

#[test]
fn large_binary_to_list_preserves_every_byte_across_selected_slices() {
    let size = OTP_FIRST_CHUNK * 2 + 17;
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real apply wrapper");
    let result = harness
        .call(
            "fun_call_test",
            "apply_local",
            &[
                Term::Export(erly_etf::Export {
                    module: "erlang".parse().unwrap(),
                    function: "binary_to_list".parse().unwrap(),
                    arity: 1,
                }),
                Term::List {
                    elements: vec![Term::Binary((0..size).map(|index| index as u8).collect())],
                    tail: Box::new(Term::Nil),
                },
            ],
        )
        .expect_ok();
    let result = dreamvm_etf::owned_to_etf(result).expect("project selected byte list");
    let Term::List {
        ref elements,
        ref tail,
    } = result
    else {
        panic!("expected proper byte list");
    };
    assert!(matches!(tail.as_ref(), Term::Nil));
    assert_eq!(elements.len(), size);
    for (index, byte) in elements.iter().enumerate() {
        assert_eq!(byte, &Term::SmallInteger(index as u8));
    }
}

#[test]
fn bitstring_to_list_preserves_complete_bytes_and_partial_tail_across_slices() {
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real apply wrapper");
    for size in [0_usize, 1, 4095, 4096, 4097, 8193] {
        for partial in [false, true] {
            let mut bytes: Vec<u8> = (0..size).map(|index| index as u8).collect();
            let input = if partial {
                bytes.push(0xa0);
                Term::BitBinary(erly_etf::BitBinary::new(bytes, 3).unwrap())
            } else {
                Term::Binary(bytes)
            };
            let result = harness
                .call(
                    "fun_call_test",
                    "apply_local",
                    &[
                        Term::Export(erly_etf::Export {
                            module: "erlang".parse().unwrap(),
                            function: "bitstring_to_list".parse().unwrap(),
                            arity: 1,
                        }),
                        Term::List {
                            elements: vec![input],
                            tail: Box::new(Term::Nil),
                        },
                    ],
                )
                .expect_ok();
            let result = dreamvm_etf::owned_to_etf(result).expect("project complete byte list");
            let mut current = &result;
            let mut observed = 0;
            loop {
                match current {
                    Term::Nil => break,
                    Term::List { elements, tail } => {
                        for value in elements {
                            if observed < size {
                                assert_eq!(value, &Term::SmallInteger(observed as u8));
                            } else {
                                assert!(partial && observed == size, "extra list element");
                                assert_eq!(
                                    value,
                                    &Term::BitBinary(
                                        erly_etf::BitBinary::new(vec![0xa0], 3).unwrap()
                                    )
                                );
                            }
                            observed += 1;
                        }
                        current = tail;
                    }
                    _ => panic!("expected proper byte list"),
                }
            }
            assert_eq!(observed, size + usize::from(partial));
        }
    }
}
