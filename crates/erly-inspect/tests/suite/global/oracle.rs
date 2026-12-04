use erly_etf::{Term, decode_with_prefix};
use erly_inspect::global::{
    parse_del_lock_reply, parse_re_register_name_reply, parse_register_name_reply,
    parse_registered_names_reply, parse_set_lock_reply, parse_unregister_name_reply,
    parse_whereis_name_reply,
};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

const ORACLE_TOML: &str = include_str!("../../fixtures/global_oracle.toml");

/// Every scenario the probe recorded, one row each: a truncated or
/// duplicated table must fail loudly instead of silently narrowing the
/// decoder evidence.
const EXPECTED_TAGS: [&str; 13] = [
    "registered_names",
    "whereis_name_present",
    "whereis_name_beta",
    "whereis_name_tuple",
    "whereis_name_integer",
    "whereis_name_absent",
    "register_name_new",
    "register_name_taken",
    "unregister_name",
    "re_register_name",
    "set_lock",
    "set_lock_retries_zero",
    "del_lock",
];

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
    /// Provenance: the call arg. Not used by assertions.
    #[allow(dead_code)]
    call_arg: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(!parsed.entry.is_empty(), "oracle has at least one entry");
    let mut tags: Vec<&str> = parsed.entry.iter().map(|e| e.bif.as_str()).collect();
    tags.sort_unstable();
    let mut expected: Vec<&str> = EXPECTED_TAGS.to_vec();
    expected.sort_unstable();
    assert_eq!(
        tags, expected,
        "oracle table must carry each recognized scenario exactly once"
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
fn global_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.bif.as_str() {
            "registered_names" => assert_registered_names(entry, reply),
            "whereis_name_present" => assert_whereis_name_present(entry, reply),
            "whereis_name_beta" => assert_whereis_name_present(entry, reply),
            "whereis_name_tuple" => assert_whereis_name_present(entry, reply),
            "whereis_name_integer" => assert_whereis_name_present(entry, reply),
            "whereis_name_absent" => assert_whereis_name_absent(entry, reply),
            "register_name_new" => assert_register_name(entry, reply, true),
            "register_name_taken" => assert_register_name(entry, reply, false),
            "unregister_name" => assert_unregister_name(entry, reply),
            "re_register_name" => assert_re_register_name(entry, reply),
            "set_lock" => assert_set_lock(entry, reply),
            "set_lock_retries_zero" => assert_set_lock_retries_zero(entry, reply),
            "del_lock" => assert_del_lock(entry, reply),
            other => panic!("unknown bif in oracle entry: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-bif assertion functions
// ---------------------------------------------------------------------------

fn assert_registered_names(entry: &Entry, reply: Term) {
    let call = "global:registered_names";
    let names = parse_registered_names_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_registered_names_reply failed: {e:?}",
            entry.description
        )
    });
    // The probe registers exactly four names (probe.erl: the atoms
    // oracle_alpha and oracle_beta, the tuple {oracle_tuple, 1}, and the
    // integer 42), and the committed ETF row carries exactly those four
    // terms. OTP's ETS scan order is unspecified, so compare as a set:
    // exactly four entries, each expected name present, no extras.
    let expected: Vec<Term> = vec![
        atom_term("oracle_alpha"),
        atom_term("oracle_beta"),
        Term::Tuple(vec![atom_term("oracle_tuple"), Term::SmallInteger(1)]),
        Term::SmallInteger(42),
    ];
    assert_eq!(
        names.len(),
        expected.len(),
        "{}: registered_names must return exactly {} entries (got {names:?})",
        entry.description,
        expected.len()
    );
    for exp in &expected {
        assert!(
            names.contains(exp),
            "{}: registered_names must contain {exp:?}; got {names:?}",
            entry.description
        );
    }
}

/// Verify a `whereis_name` reply that should return `Some(Pid)`.
///
/// Pid identity is run-specific. Assertions pin only:
/// - The decoder returns `Ok(Some(_))` (not None, not Err).
/// - The Pid's node atom is non-empty (valid field).
/// - The Pid's creation is non-zero (ADR 0012 guarantee for real pids).
fn assert_whereis_name_present(entry: &Entry, reply: Term) {
    let call = "global:whereis_name";
    let result = parse_whereis_name_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_whereis_name_reply failed: {e:?}",
            entry.description
        )
    });
    let pid = result.unwrap_or_else(|| {
        panic!(
            "{}: whereis_name for registered name must return Some(Pid), got None",
            entry.description
        )
    });
    assert!(
        !pid.node().as_str().is_empty(),
        "{}: Pid node atom must be non-empty",
        entry.description
    );
    assert!(
        pid.creation() > 0,
        "{}: Pid creation must be > 0 for a real OTP node (ADR 0012)",
        entry.description
    );
}

/// Verify a `whereis_name` reply for an unregistered name (`undefined`).
fn assert_whereis_name_absent(entry: &Entry, reply: Term) {
    let call = "global:whereis_name";
    let result = parse_whereis_name_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_whereis_name_reply (absent) failed: {e:?}",
            entry.description
        )
    });
    assert!(
        result.is_none(),
        "{}: whereis_name for absent name must return None, got {result:?}",
        entry.description
    );
}

fn assert_register_name(entry: &Entry, reply: Term, expected: bool) {
    let call = "global:register_name";
    let result = parse_register_name_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_register_name_reply failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result, expected,
        "{}: register_name outcome must be {expected}",
        entry.description
    );
}

fn assert_unregister_name(entry: &Entry, reply: Term) {
    let call = "global:unregister_name";
    parse_unregister_name_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_unregister_name_reply failed: {e:?}",
            entry.description
        )
    });
}

fn assert_re_register_name(entry: &Entry, reply: Term) {
    let call = "global:re_register_name";
    parse_re_register_name_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_re_register_name_reply failed: {e:?}",
            entry.description
        )
    });
}

fn assert_set_lock(entry: &Entry, reply: Term) {
    let call = "global:set_lock/1";
    let result = parse_set_lock_reply(reply, call)
        .unwrap_or_else(|e| panic!("{}: parse_set_lock_reply failed: {e:?}", entry.description));
    assert!(
        result,
        "{}: set_lock on an uncontested resource must return true",
        entry.description
    );
}

fn assert_set_lock_retries_zero(entry: &Entry, reply: Term) {
    let call = "global:set_lock/3";
    let result = parse_set_lock_reply(reply, call)
        .unwrap_or_else(|e| panic!("{}: parse_set_lock_reply failed: {e:?}", entry.description));
    assert!(
        !result,
        "{}: a contested set_lock with zero retries must return false",
        entry.description
    );
}

fn assert_del_lock(entry: &Entry, reply: Term) {
    let call = "global:del_lock/1";
    parse_del_lock_reply(reply, call)
        .unwrap_or_else(|e| panic!("{}: parse_del_lock_reply failed: {e:?}", entry.description));
}
