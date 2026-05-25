// Round-trip property tests for `rizer-supervisor` BIF reply decoders.
//
// The BIF codec pattern is asymmetric: the codec encodes RPC *requests*
// and decodes RPC *replies*. OTP produces the reply Terms; there is no
// `encode(typed_value) -> Term` path here. The round-trip works reply-side:
//
//   build_term(x) -> parse_*_reply(term) == Ok(x)
//
// Three decoders are covered:
//   - `which_children`:  `Vec<ChildInfo>` list of 4-tuples
//   - `count_children`:  `ChildCounts` from a proplist
//   - `get_childspec`:   `Option<Term>` from `{ok, Spec} | {error, not_found}`
//
// `which_children` is the most complex: each 4-tuple encodes an `Id`
// (Term, preserved verbatim), `Child` (ChildState), `Type` (ChildType),
// and `Modules` (ChildModules). The generator covers all variant combinations.

use proptest::prelude::*;
use rizer_etf::Term;
use rizer_supervisor::{
    ChildCounts, ChildInfo, ChildModules, ChildState, ChildType, parse_count_children_reply,
    parse_get_childspec_reply, parse_which_children_reply,
};
use rizer_symbols::{Atom, Pid};

const WHICH_CHILDREN: &str = "supervisor:which_children";
const COUNT_CHILDREN: &str = "supervisor:count_children";
const GET_CHILDSPEC: &str = "supervisor:get_childspec";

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

fn arb_child_state() -> impl Strategy<Value = ChildState> {
    prop_oneof![
        arb_pid().prop_map(ChildState::Pid),
        Just(ChildState::Restarting),
        Just(ChildState::Undefined),
    ]
}

fn arb_child_type() -> impl Strategy<Value = ChildType> {
    prop_oneof![Just(ChildType::Worker), Just(ChildType::Supervisor)]
}

fn arb_child_modules() -> impl Strategy<Value = ChildModules> {
    prop_oneof![
        // Dynamic: single atom `dynamic` on the wire.
        Just(ChildModules::Dynamic),
        // Static empty list.
        Just(ChildModules::Static(vec![])),
        // Static list of 1..=3 module atoms.
        prop::collection::vec(arb_atom(), 1..=3).prop_map(ChildModules::Static),
    ]
}

/// Child id: any Term preserved verbatim. Covers `undefined` (the sentinel
/// for `simple_one_for_one`), named atom ids, and small integer ids.
fn arb_child_id() -> impl Strategy<Value = Term> {
    prop_oneof![
        // undefined atom -- simple_one_for_one sentinel or user-supplied id
        Just(Term::Atom(
            rizer_symbols::Atom::from_utf8(b"undefined").expect("atom")
        )),
        // named atom id
        arb_atom().prop_map(Term::Atom),
        // small integer id
        any::<u8>().prop_map(Term::SmallInteger),
    ]
}

fn arb_child_info() -> impl Strategy<Value = ChildInfo> {
    (
        arb_child_id(),
        arb_child_state(),
        arb_child_type(),
        arb_child_modules(),
    )
        .prop_map(|(id, child, child_type, modules)| ChildInfo {
            id,
            child,
            child_type,
            modules,
        })
}

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

fn atom_term(s: &'static str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("atom"))
}

fn build_child_id_term(id: &Term) -> Term {
    id.clone()
}

fn build_child_state_term(state: &ChildState) -> Term {
    match state {
        ChildState::Pid(p) => Term::Pid(p.clone()),
        ChildState::Restarting => atom_term("restarting"),
        ChildState::Undefined => atom_term("undefined"),
    }
}

fn build_child_type_term(ct: &ChildType) -> Term {
    match ct {
        ChildType::Worker => atom_term("worker"),
        ChildType::Supervisor => atom_term("supervisor"),
    }
}

fn build_child_modules_term(modules: &ChildModules) -> Term {
    match modules {
        ChildModules::Dynamic => atom_term("dynamic"),
        ChildModules::Static(atoms) if atoms.is_empty() => Term::Nil,
        ChildModules::Static(atoms) => Term::List {
            elements: atoms.iter().map(|a| Term::Atom(a.clone())).collect(),
            tail: Box::new(Term::Nil),
        },
    }
}

/// Build the `{Id, Child, Type, Modules}` 4-tuple OTP emits.
fn build_child_tuple(info: &ChildInfo) -> Term {
    Term::Tuple(vec![
        build_child_id_term(&info.id),
        build_child_state_term(&info.child),
        build_child_type_term(&info.child_type),
        build_child_modules_term(&info.modules),
    ])
}

/// Build the `which_children` proper-list reply.
fn build_which_children_term(children: &[ChildInfo]) -> Term {
    if children.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements: children.iter().map(build_child_tuple).collect(),
        tail: Box::new(Term::Nil),
    }
}

/// Encode a u64 as a Term. Bounded to i32::MAX so the Integer variant
/// is sufficient; BigInt path is exercised by rizer-persistent-term.
fn u32_to_term(n: u64) -> Term {
    if n <= 255 {
        Term::SmallInteger(n as u8)
    } else {
        Term::Integer(n as i32)
    }
}

/// Build the `count_children` proplist reply:
/// `[{specs,N}, {active,N}, {supervisors,N}, {workers,N}]`.
fn build_count_children_term(counts: &ChildCounts) -> Term {
    let make_pair = |key: &'static str, n: u64| Term::Tuple(vec![atom_term(key), u32_to_term(n)]);
    Term::List {
        elements: vec![
            make_pair("specs", counts.specs),
            make_pair("active", counts.active),
            make_pair("supervisors", counts.supervisors),
            make_pair("workers", counts.workers),
        ],
        tail: Box::new(Term::Nil),
    }
}

/// Build the `get_childspec` reply: `{ok, Spec}` or `{error, not_found}`.
fn build_get_childspec_term(spec: &Option<Term>) -> Term {
    match spec {
        Some(s) => Term::Tuple(vec![atom_term("ok"), s.clone()]),
        None => Term::Tuple(vec![atom_term("error"), atom_term("not_found")]),
    }
}

/// A simple leaf Term usable as a childspec (opaque by design in this crate).
fn arb_childspec_term() -> impl Strategy<Value = Option<Term>> {
    prop_oneof![
        // Absent: not_found maps to None.
        Just(None),
        // Present: any leaf term (the spec is opaque at this crate's boundary).
        arb_atom().prop_map(|a| Some(Term::Atom(a))),
        any::<u8>().prop_map(|n| Some(Term::SmallInteger(n))),
    ]
}

// ---------------------------------------------------------------------------
// Round-trip tests
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// `which_children` round-trip: Vec<ChildInfo> -> list of 4-tuples ->
    /// parse -> assert ChildInfo values recovered.
    ///
    /// Covers all ChildState variants (Pid/Restarting/Undefined),
    /// both ChildType variants, and all ChildModules shapes
    /// (Dynamic, Static empty, Static non-empty).
    #[test]
    fn roundtrip_which_children(
        children in prop::collection::vec(arb_child_info(), 0..=8)
    ) {
        let term = build_which_children_term(&children);
        let decoded = parse_which_children_reply(term, WHICH_CHILDREN)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", children));
        prop_assert_eq!(decoded, children);
    }

    /// `count_children` round-trip: ChildCounts -> proplist Term -> parse
    /// -> assert counts recovered. Bounded to u8-max for spec/active/
    /// supervisors/workers so SmallInteger encoding is used.
    #[test]
    fn roundtrip_count_children(
        specs in 0u64..=255,
        active in 0u64..=255,
        supervisors in 0u64..=255,
        workers in 0u64..=255,
    ) {
        let counts = ChildCounts { specs, active, supervisors, workers };
        let term = build_count_children_term(&counts);
        let decoded = parse_count_children_reply(term, COUNT_CHILDREN)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", counts));
        prop_assert_eq!(decoded, counts);
    }

    /// `get_childspec` round-trip: Some(Term)/None -> `{ok, Spec} |
    /// {error, not_found}` Term -> parse -> assert Option<Term> recovered.
    #[test]
    fn roundtrip_get_childspec(spec in arb_childspec_term()) {
        let term = build_get_childspec_term(&spec);
        let decoded = parse_get_childspec_reply(term, GET_CHILDSPEC)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", spec));
        prop_assert_eq!(decoded, spec);
    }
}
