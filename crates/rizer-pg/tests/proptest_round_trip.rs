// Round-trip property tests for `rizer-pg` BIF reply decoders.
//
// The BIF codec pattern is asymmetric: the codec encodes RPC *requests*
// and decodes RPC *replies*. OTP produces the reply Terms; there is no
// `encode(typed_value) -> Term` path here. The round-trip works reply-side:
//
//   build_term(x) -> parse_*_reply(term) == Ok(x)
//
// Local helpers assemble the OTP reply Term shape from typed values, then
// assert the decoder recovers the originals unchanged.
//
// Three decoders are covered:
//   - `which_groups`: `Vec<Term>` (arbitrary group name terms)
//   - `get_members`: `Vec<Pid>` (list of pids)
//   - `get_local_members`: re-export of `get_members` decoder; same coverage.

use proptest::prelude::*;
use rizer_etf::Term;
use rizer_pg::{parse_get_local_members_reply, parse_get_members_reply, parse_which_groups_reply};
use rizer_symbols::{Atom, Pid};

const WHICH_GROUPS: &str = "pg:which_groups";
const GET_MEMBERS: &str = "pg:get_members";
const GET_LOCAL_MEMBERS: &str = "pg:get_local_members";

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

/// A group name term: `pg` groups are arbitrary terms.
fn arb_group_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        arb_atom().prop_map(Term::Atom),
        any::<u8>().prop_map(Term::SmallInteger),
        any::<i32>().prop_map(Term::Integer),
    ]
}

/// Build a proper-list Term from elements. Empty -> `Term::Nil`.
fn build_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

// ---------------------------------------------------------------------------
// Round-trip tests
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// `which_groups` round-trip: arbitrary group terms -> proper-list Term
    /// -> `parse_which_groups_reply` -> assert elements preserved.
    #[test]
    fn roundtrip_which_groups(groups in prop::collection::vec(arb_group_term(), 0..=16)) {
        let term = build_list(groups.clone());
        let decoded = parse_which_groups_reply(term, WHICH_GROUPS)
            .unwrap_or_else(|e| panic!("decode failed for groups {:?}: {e}", groups));
        prop_assert_eq!(decoded, groups);
    }

    /// `get_members` round-trip: arbitrary Vec<Pid> -> proper-list of
    /// Term::Pid -> `parse_get_members_reply` -> assert pids recovered.
    #[test]
    fn roundtrip_get_members(pids in prop::collection::vec(arb_pid(), 0..=16)) {
        let pid_terms: Vec<Term> = pids.iter().map(|p| Term::Pid(p.clone())).collect();
        let term = build_list(pid_terms);
        let decoded = parse_get_members_reply(term, GET_MEMBERS)
            .unwrap_or_else(|e| panic!("decode failed for pids {:?}: {e}", pids));
        prop_assert_eq!(decoded, pids);
    }

    /// `get_local_members` round-trip: same as `get_members` (re-exported
    /// decoder), exercised with the `get_local_members` call label.
    #[test]
    fn roundtrip_get_local_members(pids in prop::collection::vec(arb_pid(), 0..=16)) {
        let pid_terms: Vec<Term> = pids.iter().map(|p| Term::Pid(p.clone())).collect();
        let term = build_list(pid_terms);
        let decoded = parse_get_local_members_reply(term, GET_LOCAL_MEMBERS)
            .unwrap_or_else(|e| panic!("decode failed for pids {:?}: {e}", pids));
        prop_assert_eq!(decoded, pids);
    }
}
