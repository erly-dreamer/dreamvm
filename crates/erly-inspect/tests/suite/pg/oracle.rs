use erly_etf::{Term, decode_with_prefix};
use erly_inspect::pg::{
    LeaveOutcome, PgError, parse_get_local_members_reply, parse_get_members_reply,
    parse_join_reply, parse_leave_reply, parse_which_groups_reply,
};

const ORACLE_TOML: &str = include_str!("../../fixtures/pg_oracle.toml");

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
    /// Provenance only; not used in assertions.
    #[allow(dead_code)]
    call_arg: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Every captured scenario, in fixture order. Dropping, repeating or
/// reordering a row must be a deliberate change to this inventory.
const EXPECTED_SCENARIOS: [(&str, &str); 12] = [
    (
        "which_groups_custom_scope",
        "which_groups explicit custom scope returns group list",
    ),
    (
        "which_groups_empty",
        "which_groups empty scope returns empty list",
    ),
    (
        "which_groups_unknown",
        "which_groups unknown scope returns badrpc",
    ),
    (
        "get_members_populated",
        "get_members populated group returns two pids",
    ),
    (
        "get_members_single",
        "get_members single member group returns one pid",
    ),
    (
        "get_members_empty",
        "get_members absent group returns empty list",
    ),
    (
        "get_members_unknown",
        "get_members unknown scope returns empty list",
    ),
    (
        "get_local_members_pop",
        "get_local_members populated group returns pids",
    ),
    (
        "get_local_members_empty",
        "get_local_members absent group returns empty list",
    ),
    ("join_new", "join new pid returns ok"),
    ("leave_present", "leave present pid returns ok"),
    ("leave_absent", "leave absent pid returns not_joined"),
];

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    let found: Vec<(&str, &str)> = parsed
        .entry
        .iter()
        .map(|e| (e.bif.as_str(), e.description.as_str()))
        .collect();
    assert_eq!(
        found, EXPECTED_SCENARIOS,
        "oracle fixture scenarios differ from the expected inventory"
    );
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
fn pg_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.bif.as_str() {
            "which_groups_custom_scope" => assert_which_groups_populated(entry, reply),
            "which_groups_empty" => assert_which_groups_empty(entry, reply),
            "which_groups_unknown" => assert_which_groups_unknown_badrpc(entry, reply),
            "get_members_populated" => assert_get_members_populated(entry, reply, 2),
            "get_members_single" => assert_get_members_populated(entry, reply, 1),
            "get_members_empty" => assert_get_members_empty(entry, reply),
            "get_members_unknown" => assert_get_members_empty(entry, reply),
            "get_local_members_pop" => assert_get_local_members_populated(entry, reply),
            "get_local_members_empty" => assert_get_local_members_empty(entry, reply),
            "join_new" => assert_join_ok(entry, reply),
            "leave_present" => assert_leave(entry, reply, LeaveOutcome::Left),
            "leave_absent" => assert_leave(entry, reply, LeaveOutcome::NotJoined),
            other => panic!("unknown bif in oracle entry: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-bif assertion functions
// ---------------------------------------------------------------------------

fn assert_which_groups_populated(entry: &Entry, reply: Term) {
    let call = "pg:which_groups";
    let groups = parse_which_groups_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_which_groups_reply failed: {e:?}",
            entry.description
        )
    });
    // oracle_scope has exactly oracle_group_a and oracle_group_b joined; pg
    // enumerates its ETS table, so compare as a set.
    let mut names: Vec<String> = groups.iter().map(|g| format!("{g:?}")).collect();
    names.sort();
    let mut want: Vec<String> = ["oracle_group_a", "oracle_group_b"]
        .iter()
        .map(|n| format!("{:?}", Term::Atom(erly_symbols::Atom::known(n))))
        .collect();
    want.sort();
    assert_eq!(names, want, "{}: groups on oracle_scope", entry.description);
}

fn assert_which_groups_empty(entry: &Entry, reply: Term) {
    let call = "pg:which_groups";
    let groups = parse_which_groups_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_which_groups_reply (empty scope) failed: {e:?}",
            entry.description
        )
    });
    assert!(
        groups.is_empty(),
        "{}: which_groups on empty_scope must be empty; got {} groups",
        entry.description,
        groups.len()
    );
}

fn assert_which_groups_unknown_badrpc(entry: &Entry, reply: Term) {
    let call = "pg:which_groups";
    let result = parse_which_groups_reply(reply, call);
    match result {
        Err(PgError::BadRpc { .. }) => {}
        other => panic!(
            "{}: expected Err(BadRpc) for unknown scope, got {other:?}",
            entry.description
        ),
    }
}

fn assert_get_members_populated(entry: &Entry, reply: Term, expected_count: usize) {
    let call = "pg:get_members";
    let pids = parse_get_members_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_members_reply failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        pids.len(),
        expected_count,
        "{}: expected {expected_count} members, got {}",
        entry.description,
        pids.len()
    );
}

fn assert_get_members_empty(entry: &Entry, reply: Term) {
    let call = "pg:get_members";
    let pids = parse_get_members_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_members_reply (empty/absent) failed: {e:?}",
            entry.description
        )
    });
    assert!(
        pids.is_empty(),
        "{}: expected empty member list, got {} pids",
        entry.description,
        pids.len()
    );
}

fn assert_get_local_members_populated(entry: &Entry, reply: Term) {
    let call = "pg:get_local_members";
    let pids = parse_get_local_members_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_local_members_reply failed: {e:?}",
            entry.description
        )
    });
    // Both members were spawned on the one peer node, so the local view
    // equals the all-members view.
    assert_eq!(
        pids.len(),
        2,
        "{}: expected two local members",
        entry.description
    );
    assert_ne!(
        pids[0], pids[1],
        "{}: members are distinct",
        entry.description
    );
    assert_eq!(
        pids[0].node(),
        pids[1].node(),
        "{}: members share the peer node",
        entry.description
    );
}

fn assert_get_local_members_empty(entry: &Entry, reply: Term) {
    let call = "pg:get_local_members";
    let pids = parse_get_local_members_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_local_members_reply (absent group) failed: {e:?}",
            entry.description
        )
    });
    assert!(
        pids.is_empty(),
        "{}: get_local_members on absent group must be empty, got {} pids",
        entry.description,
        pids.len()
    );
}

fn assert_join_ok(entry: &Entry, reply: Term) {
    parse_join_reply(reply, "pg:join/3")
        .unwrap_or_else(|e| panic!("{}: parse_join_reply failed: {e:?}", entry.description));
}

fn assert_leave(entry: &Entry, reply: Term, expected: LeaveOutcome) {
    let outcome = parse_leave_reply(reply, "pg:leave/3")
        .unwrap_or_else(|e| panic!("{}: parse_leave_reply failed: {e:?}", entry.description));
    assert_eq!(
        outcome, expected,
        "{}: leave/3 outcome must be {expected:?}",
        entry.description
    );
}
