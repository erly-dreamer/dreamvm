// Round-trip property tests for `erly-net-kernel` BIF reply decoders.
//
// The BIF codec pattern is asymmetric: the codec encodes RPC *requests*
// and decodes RPC *replies*. OTP produces the reply Terms; there is no
// `encode(typed_value) -> Term` path here. The round-trip works reply-side:
//
//   build_term(x) -> parse_*_reply(term) == Ok(x)
//
// Six decoders are covered:
//   - `nodename`:          `NodenameOutcome` (Named atom or Ignored sentinel)
//   - `get_net_ticktime`:  `NetTicktime` (Seconds / ChangingTo / Ignored)
//   - `allowed`:           `AllowedNodes` (Open / Restricted / Ignored)
//   - `get_state`:         `DistState` (No, or Started with name/type/domain)
//   - `set_net_ticktime`:  `NetTicktimeChange` (Unchanged / ChangeInitiated /
//                           OngoingChangeTo / Ignored)
//   - `allow`:             `AllowOutcome` (Allowed / Rejected / Ignored)
//
// `get_state` is the most complex: it returns a four-key map when started,
// or `#{started => no}` when distribution is off. Both paths are covered.

use erly_etf::{BigInt, Sign, Term};
use erly_inspect::net_kernel::{
    AllowOutcome, AllowedNodes, DistState, NameDomain, NameType, NetTicktime, NetTicktimeChange,
    NodenameOutcome, StartedKind, parse_allow_reply, parse_allowed_reply,
    parse_get_net_ticktime_reply, parse_get_state_reply, parse_nodename_reply,
    parse_set_net_ticktime_reply,
};
use erly_symbols::Atom;
use proptest::prelude::*;

const NODENAME: &str = "net_kernel:nodename";
const GET_STATE: &str = "net_kernel:get_state";
const GET_NET_TICKTIME: &str = "net_kernel:get_net_ticktime";
const ALLOWED: &str = "net_kernel:allowed";
const SET_NET_TICKTIME: &str = "net_kernel:set_net_ticktime";
const ALLOW: &str = "net_kernel:allow";

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

fn arb_atom() -> impl Strategy<Value = Atom> {
    proptest::string::string_regex("[a-z_][a-z0-9_]{0,20}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("atom fits OTP cap"))
}

/// Generate a node name term: either a non-`ignored` atom (Named) or the
/// atom `ignored` (Ignored). The named path covers any atom that is not
/// the sentinel; the regex alone admits `ignored`, so the generator
/// filters it explicitly.
fn arb_nodename() -> impl Strategy<Value = NodenameOutcome> {
    prop_oneof![
        // Named: any atom that is not `ignored`.
        proptest::string::string_regex("[a-z][a-z0-9_]{0,15}")
            .expect("valid regex")
            .prop_filter("exclude the reserved `ignored` sentinel", |s| s
                != "ignored")
            .prop_map(|s| NodenameOutcome::Named(s.parse::<Atom>().expect("atom"))),
        // Ignored: the sentinel.
        Just(NodenameOutcome::Ignored),
    ]
}

/// Build the Term OTP emits for `nodename/0`.
fn build_nodename_term(name: &NodenameOutcome) -> Term {
    match name {
        NodenameOutcome::Named(a) => Term::Atom(a.clone()),
        NodenameOutcome::Ignored => Term::Atom(Atom::from_utf8(b"ignored").expect("atom")),
    }
}

/// Generate a `NetTicktime` value.
///
/// OTP's ticktime is a `pos_integer()` (seconds); practical values are
/// 1..=60. We generate up to i32::MAX so the builder can use Term::Integer;
/// BigInt encoding is exercised by erly-persistent-term's proptest.
fn arb_net_ticktime() -> impl Strategy<Value = NetTicktime> {
    prop_oneof![
        // Seconds: positive integer in the Integer range.
        (1u64..=(i32::MAX as u64)).prop_map(NetTicktime::Seconds),
        // ChangingTo: same range.
        (1u64..=(i32::MAX as u64)).prop_map(NetTicktime::ChangingTo),
        // Ignored: gen_server unavailable.
        Just(NetTicktime::Ignored),
    ]
}

/// Encode a non-negative `u64` as the narrowest ETF integer term that
/// holds it. Proptest's shrinker can produce values above the generator's
/// declared upper bound, so this must cover the full `u64` range -- not
/// just the generator's nominal `i32::MAX` ceiling.
fn u64_to_term(n: u64) -> Term {
    if n <= 255 {
        Term::SmallInteger(n as u8)
    } else if n <= i32::MAX as u64 {
        Term::Integer(n as i32)
    } else {
        let mut digits = n.to_le_bytes().to_vec();
        while digits.len() > 1 && digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        })
    }
}

/// Build the Term OTP emits for `get_net_ticktime/0`.
fn build_net_ticktime_term(tt: &NetTicktime) -> Term {
    match tt {
        NetTicktime::Seconds(n) => u64_to_term(*n),
        NetTicktime::ChangingTo(n) => Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"ongoing_change_to").expect("atom")),
            u64_to_term(*n),
        ]),
        NetTicktime::Ignored => Term::Atom(Atom::from_utf8(b"ignored").expect("atom")),
    }
}

/// Generate an `AllowedNodes` value.
fn arb_allowed() -> impl Strategy<Value = AllowedNodes> {
    prop_oneof![
        // Open: empty allowed list.
        Just(AllowedNodes::Open),
        // Restricted: 1..=4 node name atoms.
        prop::collection::vec(arb_atom(), 1..=4).prop_map(AllowedNodes::Restricted),
        // Ignored: gen_server unavailable.
        Just(AllowedNodes::Ignored),
    ]
}

/// Build the `{ok, Nodes} | ignored` Term OTP emits for `allowed/0`.
fn build_allowed_term(allowed: &AllowedNodes) -> Term {
    let ok = Term::Atom(Atom::from_utf8(b"ok").expect("atom"));
    match allowed {
        AllowedNodes::Open => Term::Tuple(vec![ok, Term::Nil]),
        AllowedNodes::Restricted(atoms) => {
            let node_terms: Vec<Term> = atoms.iter().map(|a| Term::Atom(a.clone())).collect();
            let list = Term::List {
                elements: node_terms,
                tail: Box::new(Term::Nil),
            };
            Term::Tuple(vec![ok, list])
        }
        AllowedNodes::Ignored => Term::Atom(Atom::from_utf8(b"ignored").expect("atom")),
    }
}

/// Generate a `DistState` value.
fn arb_dist_state() -> impl Strategy<Value = DistState> {
    prop_oneof![
        // Not started: `#{started => no}` only.
        Just(DistState {
            started: StartedKind::No,
            name: None,
            name_type: None,
            name_domain: None,
        }),
        // Static shortnames.
        arb_atom().prop_map(|name| DistState {
            started: StartedKind::Static,
            name: Some(name),
            name_type: Some(NameType::Static),
            name_domain: Some(NameDomain::Shortnames),
        }),
        // Static longnames.
        arb_atom().prop_map(|name| DistState {
            started: StartedKind::Static,
            name: Some(name),
            name_type: Some(NameType::Static),
            name_domain: Some(NameDomain::Longnames),
        }),
        // Dynamic shortnames.
        arb_atom().prop_map(|name| DistState {
            started: StartedKind::Dynamic,
            name: Some(name),
            name_type: Some(NameType::Dynamic),
            name_domain: Some(NameDomain::Shortnames),
        }),
        // Dynamic longnames.
        arb_atom().prop_map(|name| DistState {
            started: StartedKind::Dynamic,
            name: Some(name),
            name_type: Some(NameType::Dynamic),
            name_domain: Some(NameDomain::Longnames),
        }),
    ]
}

/// Build the map Term OTP emits for `get_state/0`.
fn build_dist_state_term(state: &DistState) -> Term {
    let started_key = Term::Atom(Atom::from_utf8(b"started").expect("atom"));
    let started_val = match state.started {
        StartedKind::No => Term::Atom(Atom::from_utf8(b"no").expect("atom")),
        StartedKind::Static => Term::Atom(Atom::from_utf8(b"static").expect("atom")),
        StartedKind::Dynamic => Term::Atom(Atom::from_utf8(b"dynamic").expect("atom")),
    };
    if state.started == StartedKind::No {
        // `#{started => no}` only.
        return Term::Map(vec![(started_key, started_val)]);
    }
    // All four keys present when started.
    let name_key = Term::Atom(Atom::from_utf8(b"name").expect("atom"));
    let name_type_key = Term::Atom(Atom::from_utf8(b"name_type").expect("atom"));
    let name_domain_key = Term::Atom(Atom::from_utf8(b"name_domain").expect("atom"));

    let name_val = Term::Atom(
        state
            .name
            .as_ref()
            .expect("name present when started")
            .clone(),
    );
    let name_type_val = match state.name_type.expect("name_type present when started") {
        NameType::Static => Term::Atom(Atom::from_utf8(b"static").expect("atom")),
        NameType::Dynamic => Term::Atom(Atom::from_utf8(b"dynamic").expect("atom")),
    };
    let name_domain_val = match state.name_domain.expect("name_domain present when started") {
        NameDomain::Shortnames => Term::Atom(Atom::from_utf8(b"shortnames").expect("atom")),
        NameDomain::Longnames => Term::Atom(Atom::from_utf8(b"longnames").expect("atom")),
    };
    Term::Map(vec![
        (started_key, started_val),
        (name_key, name_val),
        (name_type_key, name_type_val),
        (name_domain_key, name_domain_val),
    ])
}

/// Generate a `NetTicktimeChange` value.
///
/// Same seconds range rationale as `arb_net_ticktime`: up to `i32::MAX` here;
/// BigInt encoding is exercised by the hand-built unit tests.
fn arb_net_ticktime_change() -> impl Strategy<Value = NetTicktimeChange> {
    prop_oneof![
        Just(NetTicktimeChange::Unchanged),
        Just(NetTicktimeChange::ChangeInitiated),
        (1u64..=(i32::MAX as u64)).prop_map(NetTicktimeChange::OngoingChangeTo),
        Just(NetTicktimeChange::Ignored),
    ]
}

/// Build the Term OTP emits for `set_net_ticktime/1,2`.
fn build_net_ticktime_change_term(change: &NetTicktimeChange) -> Term {
    match change {
        NetTicktimeChange::Unchanged => Term::Atom(Atom::from_utf8(b"unchanged").expect("atom")),
        NetTicktimeChange::ChangeInitiated => {
            Term::Atom(Atom::from_utf8(b"change_initiated").expect("atom"))
        }
        NetTicktimeChange::OngoingChangeTo(n) => Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"ongoing_change_to").expect("atom")),
            u64_to_term(*n),
        ]),
        NetTicktimeChange::Ignored => Term::Atom(Atom::from_utf8(b"ignored").expect("atom")),
    }
}

/// Generate an `AllowOutcome` value.
fn arb_allow_outcome() -> impl Strategy<Value = AllowOutcome> {
    prop_oneof![
        Just(AllowOutcome::Allowed),
        Just(AllowOutcome::Rejected),
        Just(AllowOutcome::Ignored),
    ]
}

/// Build the Term OTP emits for `allow/1`.
fn build_allow_outcome_term(outcome: &AllowOutcome) -> Term {
    match outcome {
        AllowOutcome::Allowed => Term::Atom(Atom::from_utf8(b"ok").expect("atom")),
        AllowOutcome::Rejected => Term::Atom(Atom::from_utf8(b"error").expect("atom")),
        AllowOutcome::Ignored => Term::Atom(Atom::from_utf8(b"ignored").expect("atom")),
    }
}

// ---------------------------------------------------------------------------
// Round-trip tests
// ---------------------------------------------------------------------------

proptest! {

    /// `nodename` round-trip: Named/Ignored -> atom Term -> parse -> same.
    #[test]
    fn roundtrip_nodename(name in arb_nodename()) {
        let term = build_nodename_term(&name);
        let decoded = parse_nodename_reply(term, NODENAME)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", name));
        prop_assert_eq!(decoded, name);
    }

    /// `get_net_ticktime` round-trip: Seconds/ChangingTo/Ignored -> Term
    /// -> parse -> same.
    #[test]
    fn roundtrip_net_ticktime(tt in arb_net_ticktime()) {
        let term = build_net_ticktime_term(&tt);
        let decoded = parse_get_net_ticktime_reply(term, GET_NET_TICKTIME)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", tt));
        prop_assert_eq!(decoded, tt);
    }

    /// `allowed` round-trip: Open/Restricted/Ignored -> {ok,Nodes}/ignored
    /// Term -> parse -> same.
    #[test]
    fn roundtrip_allowed(allowed in arb_allowed()) {
        let term = build_allowed_term(&allowed);
        let decoded = parse_allowed_reply(term, ALLOWED)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", allowed));
        prop_assert_eq!(decoded, allowed);
    }

    /// `get_state` round-trip: DistState variants -> map Term -> parse -> same.
    ///
    /// Covers both the `#{started => no}` path (single-key map) and the
    /// full four-key map path (started + name + name_type + name_domain).
    #[test]
    fn roundtrip_get_state(state in arb_dist_state()) {
        let term = build_dist_state_term(&state);
        let decoded = parse_get_state_reply(term, GET_STATE)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", state));
        prop_assert_eq!(decoded, state);
    }

    /// `set_net_ticktime` round-trip: Unchanged/ChangeInitiated/
    /// OngoingChangeTo/Ignored -> Term -> parse -> same.
    #[test]
    fn roundtrip_net_ticktime_change(change in arb_net_ticktime_change()) {
        let term = build_net_ticktime_change_term(&change);
        let decoded = parse_set_net_ticktime_reply(term, SET_NET_TICKTIME)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", change));
        prop_assert_eq!(decoded, change);
    }

    /// `allow` round-trip: Allowed/Rejected/Ignored -> ok/error/ignored
    /// Term -> parse -> same.
    #[test]
    fn roundtrip_allow_outcome(outcome in arb_allow_outcome()) {
        let term = build_allow_outcome_term(&outcome);
        let decoded = parse_allow_reply(term, ALLOW)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", outcome));
        prop_assert_eq!(decoded, outcome);
    }
}
