// Round-trip property tests for `erly-process-info` BIF encoders.
//
// The BIF codec pattern is asymmetric: encoders produce RPC *request*
// envelopes; decoders consume RPC *replies*. The proptest exercises
// encoder structural invariants across the full input space:
//
//   encode_*_call(input) -> RpcEnvelope
//       module == "erlang"
//       function == expected_atom
//       args encodes input correctly
//
// Covered encoders:
//   - `encode_process_info_call`       -- arbitrary Pid
//   - `encode_process_info_items_call` -- Pid + item list (unit variants)
//   - `encode_process_info_items_call` -- Pid + DictionaryKey(Term) variants
//
// `encode_processes_call` takes no arguments; it is covered by the unit
// tests in `tests/encoding.rs`. Proptest adds no value for zero-argument
// encoders.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};
use proptest::prelude::*;

use erly_inspect::process_info::{Item, encode_process_info_call, encode_process_info_items_call};

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

fn arb_atom() -> impl Strategy<Value = Atom> {
    proptest::string::string_regex("[a-z_][a-z0-9_]{0,20}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("atom fits OTP cap"))
}

fn arb_pid() -> impl Strategy<Value = Pid> {
    (arb_atom(), 0u32..=0x7FFF, 0u32..=0x1FFF, 1u32..=50u32)
        .prop_map(|(node, id, serial, creation)| Pid::new(node, id, serial, creation))
}

/// A representative subset of unit-variant Items paired with their independent
/// literal wire atom names (complete literal coverage of all variants lives in
/// `process_info/encoding.rs`).
fn arb_unit_item() -> impl Strategy<Value = (Item, &'static str)> {
    prop_oneof![
        Just((Item::RegisteredName, "registered_name")),
        Just((Item::Status, "status")),
        Just((Item::MessageQueueLen, "message_queue_len")),
        Just((Item::HeapSize, "heap_size")),
        Just((Item::Memory, "memory")),
        Just((Item::Reductions, "reductions")),
        Just((Item::Priority, "priority")),
        Just((Item::TrapExit, "trap_exit")),
        Just((Item::CurrentFunction, "current_function")),
        Just((Item::GarbageCollection, "garbage_collection")),
        Just((Item::Links, "links")),
        Just((Item::MinHeapSize, "min_heap_size")),
    ]
}

/// Simple leaf Terms for use as DictionaryKey arguments.
fn arb_leaf_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        arb_atom().prop_map(Term::Atom),
        any::<u8>().prop_map(Term::SmallInteger),
        (0i32..=i32::MAX).prop_map(Term::Integer),
    ]
}

// ---------------------------------------------------------------------------
// Structural assertion helpers
// ---------------------------------------------------------------------------

fn assert_mf(env: &erly_inspect::process_info::RpcEnvelope, module: &str, function: &str) {
    assert_eq!(
        env.module,
        Atom::known(module),
        "module mismatch: expected {module:?}, got {:?}",
        env.module
    );
    assert_eq!(
        env.function,
        Atom::known(function),
        "function mismatch: expected {function:?}, got {:?}",
        env.function
    );
}

// ---------------------------------------------------------------------------
// Structural property tests
// ---------------------------------------------------------------------------

proptest! {

    /// `encode_process_info_call` structural check: any Pid ->
    /// module=erlang, function=process_info, args=[Pid].
    ///
    /// Exercises the full Pid identity space (id, serial, creation) to
    /// confirm the encoder faithfully preserves all Pid fields.
    #[test]
    fn structural_process_info_no_items(pid in arb_pid()) {
        let expected_pid = pid.clone();
        let env = encode_process_info_call(pid);
        assert_mf(&env, "erlang", "process_info");
        // args must be a single-element list containing the Pid term.
        match &env.args {
            Term::List { elements, tail } if elements.len() == 1 => {
                assert!(matches!(tail.as_ref(), Term::Nil), "args tail not Nil");
                assert_eq!(
                    elements[0],
                    Term::Pid(expected_pid),
                    "pid mismatch in args"
                );
            }
            other => panic!("expected single-element args list, got {other:?}"),
        }
    }

    /// `encode_process_info_items_call` structural check with unit-variant
    /// items: any Pid + non-empty item list -> module=erlang,
    /// function=process_info, args=[Pid, [item_atoms]].
    ///
    /// Checks structural invariants (Pid preservation, list shapes, length,
    /// ordering, Nil terminators) against independent literal wire atom names
    /// for the sampled subset.
    #[test]
    fn structural_process_info_unit_items(
        pid in arb_pid(),
        item_pairs in prop::collection::vec(arb_unit_item(), 1..=6)
    ) {
        let items: Vec<Item> = item_pairs.iter().map(|(item, _)| item.clone()).collect();
        let expected_pid = pid.clone();
        let env = encode_process_info_items_call(pid, &items);
        assert_mf(&env, "erlang", "process_info");
        let elements = match &env.args {
            Term::List { elements, tail } if elements.len() == 2 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                elements
            }
            other => panic!("expected two-element args list, got {other:?}"),
        };
        // First arg: Pid
        assert_eq!(elements[0], Term::Pid(expected_pid), "pid mismatch");
        // Second arg: list of item atoms
        let item_terms = match &elements[1] {
            Term::List { elements: items_elems, tail } => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                items_elems.as_slice()
            }
            other => panic!("item list is not a List: {other:?}"),
        };
        prop_assert_eq!(item_terms.len(), item_pairs.len());
        for (term, (_, expected_name)) in item_terms.iter().zip(item_pairs.iter()) {
            let expected_atom = Term::Atom(Atom::known(expected_name));
            prop_assert_eq!(term, &expected_atom);
        }
    }

    /// `encode_process_info_items_call` structural check with DictionaryKey:
    /// DictionaryKey(Term) items encode as `{dictionary, Key}` tuples in the
    /// args item list.
    #[test]
    fn structural_process_info_dictionary_key(
        pid in arb_pid(),
        keys in prop::collection::vec(arb_leaf_term(), 1..=4)
    ) {
        let items: Vec<Item> = keys.iter().cloned().map(Item::DictionaryKey).collect();
        let expected_pid = pid.clone();
        let env = encode_process_info_items_call(pid, &items);
        assert_mf(&env, "erlang", "process_info");
        let elements = match &env.args {
            Term::List { elements, tail } if elements.len() == 2 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                elements
            }
            other => panic!("expected two-element args, got {other:?}"),
        };
        assert_eq!(elements[0], Term::Pid(expected_pid), "pid mismatch");
        let item_terms = match &elements[1] {
            Term::List { elements: ie, tail } => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                ie.as_slice()
            }
            other => panic!("item list not a List: {other:?}"),
        };
        prop_assert_eq!(item_terms.len(), keys.len());
        for (term, key) in item_terms.iter().zip(keys.iter()) {
            // Each DictionaryKey encodes as {dictionary, Key}.
            let expected = Term::Tuple(vec![
                Term::Atom(Atom::known("dictionary")),
                key.clone(),
            ]);
            prop_assert_eq!(term, &expected);
        }
    }

    /// `encode_process_info_items_call` with an empty item list encodes as
    /// args=[Pid, Nil] (the empty list). Exercises the empty-list edge.
    #[test]
    fn structural_process_info_empty_items(pid in arb_pid()) {
        let expected_pid = pid.clone();
        let env = encode_process_info_items_call(pid, &[]);
        assert_mf(&env, "erlang", "process_info");
        let elements = match &env.args {
            Term::List { elements, tail } if elements.len() == 2 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                elements
            }
            other => panic!("expected two-element args, got {other:?}"),
        };
        assert_eq!(elements[0], Term::Pid(expected_pid));
        // Empty item list encodes as Nil.
        assert_eq!(elements[1], Term::Nil, "empty items should encode as Nil");
    }
}
