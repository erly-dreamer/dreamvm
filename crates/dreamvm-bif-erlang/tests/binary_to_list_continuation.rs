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
