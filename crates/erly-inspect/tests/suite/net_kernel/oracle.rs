use erly_etf::{Term, decode_with_prefix};
use erly_inspect::net_kernel::{
    AllowOutcome, AllowedNodes, DistState, NameDomain, NameType, NetTicktime, NetTicktimeChange,
    NodenameOutcome, StartedKind, parse_allow_reply, parse_allowed_reply,
    parse_dflag_unicode_io_reply, parse_get_net_ticktime_reply, parse_get_state_reply,
    parse_nodename_reply, parse_set_net_ticktime_reply,
};

const ORACLE_TOML: &str = include_str!("../../fixtures/net_kernel_oracle.toml");

// ---------------------------------------------------------------------------
// Oracle TOML schema
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    bif: String,
    peer: String,
    extra: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Every captured `(bif, peer, extra)` scenario the oracle must cover.
/// The dispatcher only iterates the rows that are present, so a fixture
/// that loses rows must fail here instead of silently narrowing coverage;
/// requiring the bif names alone would let one retained row stand in for
/// all of a decoder's peer and extra variants.
const REQUIRED_SCENARIOS: &[(&str, &str, &str)] = &[
    ("nodename", "dist_peer", "-"),
    ("nodename", "nodist_peer", "-"),
    ("get_state", "dist_peer", "-"),
    ("get_state", "nodist_peer", "-"),
    ("get_net_ticktime", "dist_peer", "-"),
    ("get_net_ticktime", "nodist_peer", "-"),
    ("allowed", "dist_peer", "-"),
    ("allowed", "dist_peer", "allowed_restricted"),
    ("allowed", "nodist_peer", "-"),
    ("dflag_unicode_io", "dist_peer", "-"),
    ("dflag_unicode_io", "nodist_peer", "-"),
    ("set_net_ticktime", "dist_peer", "60:60"),
    ("set_net_ticktime", "dist_peer", "65:5"),
    ("set_net_ticktime", "dist_peer", "70:5"),
    ("set_net_ticktime", "nodist_peer", "-"),
    ("allow", "dist_peer", "-"),
    ("allow", "dist_peer", "invalid"),
    ("allow", "nodist_peer", "-"),
];

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(!parsed.entry.is_empty(), "oracle has at least one entry");
    let observed: std::collections::HashSet<(&str, &str, &str)> = parsed
        .entry
        .iter()
        .map(|entry| {
            (
                entry.bif.as_str(),
                entry.peer.as_str(),
                entry.extra.as_str(),
            )
        })
        .collect();
    for scenario in REQUIRED_SCENARIOS {
        assert!(
            observed.contains(scenario),
            "oracle is missing the captured scenario {scenario:?}"
        );
    }
    parsed.entry
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string has even length: {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn decode_reply(entry: &Entry) -> Term {
    let bytes = hex_decode(&entry.reply_hex);
    decode_with_prefix(&bytes).expect("captured reply decodes via erly-etf")
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn net_kernel_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.bif.as_str() {
            "nodename" => assert_nodename(entry, reply),
            "get_state" => assert_get_state(entry, reply),
            "get_net_ticktime" => assert_get_net_ticktime(entry, reply),
            "allowed" => assert_allowed(entry, reply),
            "dflag_unicode_io" => assert_dflag_unicode_io(entry, reply),
            "set_net_ticktime" => assert_set_net_ticktime(entry, reply),
            "allow" => assert_allow(entry, reply),
            other => panic!("unknown bif in oracle entry: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-scenario assertion helpers
// ---------------------------------------------------------------------------

/// `net_kernel:nodename/0` -- Named for the distributed peer; Ignored for
/// the non-distributed peer.
fn assert_nodename(entry: &Entry, reply: Term) {
    let result = parse_nodename_reply(reply, "net_kernel:nodename/0")
        .unwrap_or_else(|e| panic!("{}: parse_nodename_reply failed: {e:?}", entry.description));
    match entry.peer.as_str() {
        "dist_peer" => {
            // The distributed peer has a node name; expect Named.
            match result {
                NodenameOutcome::Named(a) => {
                    // The name contains '@' (it is a real node name, not a sentinel).
                    assert!(
                        a.as_str().contains('@'),
                        "{}: Named node name must contain '@', got {:?}",
                        entry.description,
                        a.as_str()
                    );
                }
                NodenameOutcome::Ignored => panic!(
                    "{}: expected Named for distributed peer, got Ignored",
                    entry.description
                ),
            }
        }
        "nodist_peer" => {
            // net_kernel is not running on the non-distributed peer; expect Ignored.
            assert!(
                matches!(result, NodenameOutcome::Ignored),
                "{}: expected Ignored for non-distributed peer, got Named",
                entry.description
            );
        }
        other => panic!("{}: unknown peer type: {other:?}", entry.description),
    }
}

/// `net_kernel:get_state/0` -- full four-key map for the distributed peer;
/// `#{started => no}` for the non-distributed peer.
fn assert_get_state(entry: &Entry, reply: Term) {
    let result = parse_get_state_reply(reply, "net_kernel:get_state/0")
        .unwrap_or_else(|e| panic!("{}: parse_get_state_reply failed: {e:?}", entry.description));
    match entry.peer.as_str() {
        "dist_peer" => {
            assert_dist_state(entry, &result);
        }
        "nodist_peer" => {
            assert_nodist_state(entry, &result);
        }
        other => panic!("{}: unknown peer type: {other:?}", entry.description),
    }
}

/// Distributed peer: started=Static, name_type=Static, name_domain=Longnames,
/// name=Some (environment-specific atom; we check it is Some and non-empty,
/// not the exact value).
fn assert_dist_state(entry: &Entry, state: &DistState) {
    assert!(
        matches!(state.started, StartedKind::Static),
        "{}: expected started=Static for distributed peer, got {:?}",
        entry.description,
        state.started
    );
    assert!(
        matches!(state.name_type, Some(NameType::Static)),
        "{}: expected name_type=Static for distributed peer, got {:?}",
        entry.description,
        state.name_type
    );
    // The probe starts with longnames, so the distributed peer is longnames.
    assert!(
        matches!(state.name_domain, Some(NameDomain::Longnames)),
        "{}: expected name_domain=Longnames for distributed peer, got {:?}",
        entry.description,
        state.name_domain
    );
    // Name is present and non-empty (environment-specific; we do not pin
    // the exact value).
    let name = state.name.as_ref().unwrap_or_else(|| {
        panic!(
            "{}: name must be Some for distributed peer",
            entry.description
        )
    });
    assert!(
        !name.as_str().is_empty(),
        "{}: name must be non-empty for distributed peer",
        entry.description
    );
}

/// Non-distributed peer: started=No; all optional fields are None.
fn assert_nodist_state(entry: &Entry, state: &DistState) {
    assert!(
        matches!(state.started, StartedKind::No),
        "{}: expected started=No for non-distributed peer, got {:?}",
        entry.description,
        state.started
    );
    assert!(
        state.name.is_none(),
        "{}: name must be None when started=No",
        entry.description
    );
    assert!(
        state.name_type.is_none(),
        "{}: name_type must be None when started=No",
        entry.description
    );
    assert!(
        state.name_domain.is_none(),
        "{}: name_domain must be None when started=No",
        entry.description
    );
}

/// `net_kernel:get_net_ticktime/0` -- Seconds(n) with n > 0 for the
/// distributed peer; Ignored for the non-distributed peer.
fn assert_get_net_ticktime(entry: &Entry, reply: Term) {
    let result = parse_get_net_ticktime_reply(reply, "net_kernel:get_net_ticktime/0")
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_get_net_ticktime_reply failed: {e:?}",
                entry.description
            )
        });
    match entry.peer.as_str() {
        "dist_peer" => match result {
            NetTicktime::Seconds(n) => {
                assert!(
                    n > 0,
                    "{}: tick time seconds must be > 0, got {n}",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected Seconds for distributed peer, got {other:?}",
                entry.description
            ),
        },
        "nodist_peer" => {
            assert!(
                matches!(result, NetTicktime::Ignored),
                "{}: expected Ignored for non-distributed peer, got {result:?}",
                entry.description
            );
        }
        other => panic!("{}: unknown peer type: {other:?}", entry.description),
    }
}

/// `net_kernel:allowed/0` -- Open or Restricted for the distributed peer;
/// Ignored for the non-distributed peer.
fn assert_allowed(entry: &Entry, reply: Term) {
    let result = parse_allowed_reply(reply, "net_kernel:allowed/0")
        .unwrap_or_else(|e| panic!("{}: parse_allowed_reply failed: {e:?}", entry.description));
    match (entry.peer.as_str(), entry.extra.as_str()) {
        ("dist_peer", "-") => {
            // No restriction set: expect Open.
            assert!(
                matches!(result, AllowedNodes::Open),
                "{}: expected Open when no restriction set, got {result:?}",
                entry.description
            );
        }
        ("dist_peer", "allowed_restricted") => {
            // Restriction set via net_kernel:allow/1: expect Restricted with
            // at least one atom in the list.
            match result {
                AllowedNodes::Restricted(nodes) => {
                    assert!(
                        !nodes.is_empty(),
                        "{}: Restricted allow-list must be non-empty",
                        entry.description
                    );
                }
                other => panic!(
                    "{}: expected Restricted after allow/1, got {other:?}",
                    entry.description
                ),
            }
        }
        ("nodist_peer", _) => {
            assert!(
                matches!(result, AllowedNodes::Ignored),
                "{}: expected Ignored for non-distributed peer, got {result:?}",
                entry.description
            );
        }
        (peer, extra) => panic!(
            "{}: unexpected (peer, extra) combination: ({peer:?}, {extra:?})",
            entry.description
        ),
    }
}

/// `net_kernel:dflag_unicode_io/1` -- `true` when the pid's dist entry
/// is the local node (which is the case for a peer-local pid) or has
/// `DFLAG_UNICODE_IO` set on its connection; `false` otherwise. The probe
/// passes a peer-local pid so the BIF's local-pid short-circuit fires
/// (`erts/emulator/beam/dist.c:6678-6680`); both dist_peer and
/// nodist_peer scenarios therefore surface `true`. The `false` and
/// `ignored` decoder paths are covered by the hand-built decoding unit
/// tests in `tests/decoding.rs` (the probe cannot exercise `false` --
/// DFLAG_UNICODE_IO is in the default flag set every modern OTP peer
/// negotiates, and `ignored` is not produced by this C BIF).
fn assert_dflag_unicode_io(entry: &Entry, reply: Term) {
    let result = parse_dflag_unicode_io_reply(reply, "net_kernel:dflag_unicode_io/1")
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_dflag_unicode_io_reply failed: {e:?}",
                entry.description
            )
        });
    match entry.peer.as_str() {
        "dist_peer" | "nodist_peer" => {
            assert!(
                result,
                "{}: expected true for a peer-local pid, got {result}",
                entry.description
            );
        }
        other => panic!("{}: unknown peer type: {other:?}", entry.description),
    }
}

/// `net_kernel:set_net_ticktime/2` -- Unchanged, ChangeInitiated, or
/// OngoingChangeTo for the distributed peer (selected by `entry.extra`,
/// which mirrors the probe's `T:TP` argument encoding); Ignored for the
/// non-distributed peer.
fn assert_set_net_ticktime(entry: &Entry, reply: Term) {
    let result = parse_set_net_ticktime_reply(reply, "net_kernel:set_net_ticktime/2")
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_set_net_ticktime_reply failed: {e:?}",
                entry.description
            )
        });
    match (entry.peer.as_str(), entry.extra.as_str()) {
        ("dist_peer", "60:60") => {
            // Requesting the peer's current (default) tick time.
            assert!(
                matches!(result, NetTicktimeChange::Unchanged),
                "{}: expected Unchanged, got {result:?}",
                entry.description
            );
        }
        ("dist_peer", "65:5") => {
            assert!(
                matches!(result, NetTicktimeChange::ChangeInitiated),
                "{}: expected ChangeInitiated, got {result:?}",
                entry.description
            );
        }
        ("dist_peer", "70:5") => {
            // The requested T (70) is discarded by OTP while a change is
            // already in progress; the reply carries the in-progress
            // target (65) from the preceding scenario.
            match result {
                NetTicktimeChange::OngoingChangeTo(n) => {
                    assert_eq!(
                        n, 65,
                        "{}: expected in-progress target 65, got {n}",
                        entry.description
                    );
                }
                other => panic!(
                    "{}: expected OngoingChangeTo, got {other:?}",
                    entry.description
                ),
            }
        }
        ("nodist_peer", _) => {
            assert!(
                matches!(result, NetTicktimeChange::Ignored),
                "{}: expected Ignored for non-distributed peer, got {result:?}",
                entry.description
            );
        }
        (peer, extra) => panic!(
            "{}: unexpected (peer, extra) combination: ({peer:?}, {extra:?})",
            entry.description
        ),
    }
}

/// `net_kernel:allow/1` -- Allowed or Rejected for the distributed peer
/// (selected by `entry.extra`); Ignored for the non-distributed peer.
fn assert_allow(entry: &Entry, reply: Term) {
    let result = parse_allow_reply(reply, "net_kernel:allow/1")
        .unwrap_or_else(|e| panic!("{}: parse_allow_reply failed: {e:?}", entry.description));
    match (entry.peer.as_str(), entry.extra.as_str()) {
        ("dist_peer", "invalid") => {
            assert!(
                matches!(result, AllowOutcome::Rejected),
                "{}: expected Rejected, got {result:?}",
                entry.description
            );
        }
        ("dist_peer", _) => {
            assert!(
                matches!(result, AllowOutcome::Allowed),
                "{}: expected Allowed, got {result:?}",
                entry.description
            );
        }
        ("nodist_peer", _) => {
            assert!(
                matches!(result, AllowOutcome::Ignored),
                "{}: expected Ignored for non-distributed peer, got {result:?}",
                entry.description
            );
        }
        (peer, extra) => panic!(
            "{}: unexpected (peer, extra) combination: ({peer:?}, {extra:?})",
            entry.description
        ),
    }
}
