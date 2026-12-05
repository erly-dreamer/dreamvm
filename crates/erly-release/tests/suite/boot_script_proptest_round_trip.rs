//! Round-trip property tests.
//!
//! Property: `parse_bytes(encode_bytes(arbitrary)) == Ok(arbitrary)` for
//! proptest-generated `BootScript` values.
//!
//! Generators are bounded to keep the search space tractable:
//! - Atom names: a lowercase letter then up to 11 of `[a-z0-9_]`.
//! - Terms (`progress` payloads and MFA arguments): an atom, an integer
//!   `0..=255`, `[]`, or a proper list or tuple of up to 3 such leaves.
//!   Binaries, floats, maps, negative or large integers, improper lists,
//!   and deeper nesting are not generated.
//! - Strings (name, vsn, paths): 1..=30 of `[a-zA-Z0-9$._/-]`.
//! - Atom lists: 0..=4; path lists and MFA argument lists: 0..=3;
//!   instruction lists: 0..=8.
//!
//! Per ADR 0010 (view-crate oracle-inheritance criterion): no separate
//! oracle is required. The real-fixture tests in
//! `boot_script_realfixture.rs` check that the committed OTP `.boot` files
//! reparse to the same `BootScript` after encoding (a typed round trip,
//! not byte equality); the proptest here covers the same projection
//! invariant across the generated domain above.

use erly_etf::Term;
use erly_release::boot_script::{ApplyMfa, BootScript, Instruction, encode_bytes, parse_bytes};
use erly_symbols::Atom;
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Atom strategy
// ---------------------------------------------------------------------------

fn arb_atom_str() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{0,11}"
}

fn arb_atom() -> impl Strategy<Value = Atom> {
    arb_atom_str().prop_map(|s| Atom::from_utf8(s.as_bytes()).unwrap())
}

fn arb_atom_vec() -> impl Strategy<Value = Vec<Atom>> {
    prop::collection::vec(arb_atom(), 0..=4)
}

// ---------------------------------------------------------------------------
// Simple term strategy (depth <= 3)
// ---------------------------------------------------------------------------

fn arb_leaf_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        arb_atom().prop_map(Term::Atom),
        (0u8..=255u8).prop_map(Term::SmallInteger),
        Just(Term::Nil),
    ]
}

fn arb_term_vec() -> impl Strategy<Value = Vec<Term>> {
    prop::collection::vec(arb_leaf_term(), 0..=3)
}

fn arb_term_args_vec() -> impl Strategy<Value = Vec<Term>> {
    prop::collection::vec(arb_term(), 0..=3)
}

fn arb_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        arb_leaf_term(),
        // Depth-1 list
        arb_term_vec().prop_map(|elems| {
            if elems.is_empty() {
                Term::Nil
            } else {
                Term::List {
                    elements: elems,
                    tail: Box::new(Term::Nil),
                }
            }
        }),
        // Depth-1 tuple
        arb_term_vec().prop_map(Term::Tuple),
    ]
}

// ---------------------------------------------------------------------------
// String strategy (printable ASCII, no unusual escapes)
// ---------------------------------------------------------------------------

fn arb_string() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9$._/\\-]{1,30}"
}

fn arb_string_vec() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(arb_string(), 0..=3)
}

// ---------------------------------------------------------------------------
// ApplyMfa strategy
// ---------------------------------------------------------------------------

fn arb_mfa() -> impl Strategy<Value = ApplyMfa> {
    (arb_atom(), arb_atom(), arb_term_args_vec()).prop_map(|(module, function, args)| ApplyMfa {
        module,
        function,
        args,
    })
}

// ---------------------------------------------------------------------------
// Instruction strategies
// ---------------------------------------------------------------------------

fn arb_instruction() -> impl Strategy<Value = Instruction> {
    prop_oneof![
        arb_atom_vec().prop_map(Instruction::PreLoaded),
        arb_term().prop_map(Instruction::Progress),
        arb_string_vec().prop_map(Instruction::Path),
        arb_atom_vec().prop_map(Instruction::PrimLoad),
        Just(Instruction::KernelLoadCompleted),
        (arb_atom(), arb_mfa())
            .prop_map(|(server, mfa)| Instruction::KernelProcess { server, mfa }),
        arb_mfa().prop_map(Instruction::Apply),
    ]
}

fn arb_instruction_vec() -> impl Strategy<Value = Vec<Instruction>> {
    prop::collection::vec(arb_instruction(), 0..=8)
}

// ---------------------------------------------------------------------------
// BootScript strategy
// ---------------------------------------------------------------------------

fn arb_boot_script() -> impl Strategy<Value = BootScript> {
    (arb_string(), arb_string(), arb_instruction_vec()).prop_map(|(name, vsn, instructions)| {
        BootScript {
            name,
            vsn,
            instructions,
        }
    })
}

// ---------------------------------------------------------------------------
// The round-trip property test
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn prop_encode_parse_round_trips(script in arb_boot_script()) {
        let bytes = encode_bytes(&script);
        assert!(!bytes.is_empty(), "encode_bytes must not produce empty output");

        let parsed = parse_bytes(&bytes)
            .unwrap_or_else(|e| panic!(
                "parse_bytes failed on encode_bytes output: {e:?}\nscript: {script:?}"
            ));

        prop_assert_eq!(parsed, script);
    }
}
