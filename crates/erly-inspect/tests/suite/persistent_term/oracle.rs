use std::collections::HashMap;

use erly_etf::{Term, decode_with_prefix};
use erly_inspect::persistent_term::{
    PersistentTermError, parse_erase_reply, parse_get_all_reply, parse_get_default_reply,
    parse_get_reply, parse_info_reply, parse_put_new_reply, parse_put_reply,
};

const ORACLE_TOML: &str = include_str!("../../fixtures/persistent_term_oracle.toml");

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
    setup_ops: String,
    bif: String,
    call_args: String,
    reply_hex: String,
    baseline_count: u64,
    baseline_info_count: u64,
    baseline_info_memory: u64,
}

// ---------------------------------------------------------------------------
// Frozen-capture roster
// ---------------------------------------------------------------------------

/// The frozen capture's scenario roster: one row per label, in capture
/// order. The reader asserts every label is present exactly once so a
/// truncated fixture (including all rows of an operation) fails the
/// oracle instead of silently shrinking coverage to the remaining rows.
const EXPECTED_SCENARIOS: &[&str] = &[
    "get/0 empty",
    "get/0 one entry",
    "get/0 multiple entries",
    "get/0 tuple value",
    "get/1 present atom value",
    "get/1 present integer value",
    "get/1 absent key",
    "get/2 present returns stored value",
    "get/2 absent returns default",
    "info/0 with entries",
    "put/2 new key returns ok",
    "put/2 overwrite existing key returns ok",
    "put_new/2 new key returns ok",
    "put_new/2 same existing value returns ok",
    "put_new/2 different existing value raises badarg",
    "erase/1 present key returns true",
    "erase/1 absent key returns false",
];

/// Every decoder entry point the oracle exercises; each must appear in the
/// roster at least once.
const EXPECTED_OPERATIONS: &[&str] = &[
    "get_all",
    "get",
    "get_default",
    "info",
    "put",
    "put_new",
    "erase",
];

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(!parsed.entry.is_empty(), "oracle has at least one entry");

    // The capture must cover the complete frozen roster exactly once, and
    // every decoder entry point must be exercised.
    let mut seen = std::collections::HashSet::new();
    for entry in &parsed.entry {
        let inserted = seen.insert(entry.description.as_str());
        assert!(
            inserted,
            "duplicate oracle scenario description: {:?}",
            entry.description
        );
    }
    for expected in EXPECTED_SCENARIOS {
        assert!(
            seen.contains(*expected),
            "oracle roster is missing scenario {expected:?}"
        );
    }
    for op in EXPECTED_OPERATIONS {
        assert!(
            parsed.entry.iter().any(|entry| entry.bif == *op),
            "oracle roster has no row for operation {op:?}"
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

/// Parse a `put:KEY:VALUE;...` setup_ops string into an ordered vec of
/// `(key_atom, value_term)` pairs. VALUE is an integer if parseable, else atom.
fn parse_setup_ops(setup_ops: &str) -> Vec<(Term, Term)> {
    if setup_ops.is_empty() {
        return vec![];
    }
    setup_ops
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|op| {
            let parts: Vec<&str> = op.splitn(3, ':').collect();
            assert_eq!(parts.len(), 3, "malformed setup_op: {op:?}");
            assert_eq!(parts[0], "put", "only 'put' ops expected: {op:?}");
            // The archived producer splits every ':' and applies a put only
            // for an exact three-field operation, so a value containing the
            // field separator is skipped by the capture but retained here.
            // Reject it: capture and verification must share one grammar.
            assert!(
                !parts[2].contains(':'),
                "setup_op must have exactly three fields: {op:?}"
            );
            let key =
                Term::Atom(erly_symbols::Atom::from_utf8(parts[1].as_bytes()).expect("key atom"));
            let val = parse_value_str(parts[2]);
            (key, val)
        })
        .collect()
}

/// Parse a value string the same way the probe does: integer if parseable,
/// otherwise atom.
fn parse_value_str(s: &str) -> Term {
    if let Ok(n) = s.parse::<i64>() {
        value_int_term(n)
    } else {
        Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("value atom"))
    }
}

/// Build the integer Term matching what OTP would encode for a given i64.
/// OTP uses SmallInteger (u8) for 0..=255, Integer (i32) for larger values
/// that fit; BigInt for larger. For oracle test values we only see small
/// integers (1, 2, 3, 42), so SmallInteger covers everything here. The codec
/// accepts all three variants in extract_nonneg_int; we only need to
/// reconstruct the same shape the oracle probe stored for the value we PUT.
fn value_int_term(n: i64) -> Term {
    if n >= 0 && n <= u8::MAX as i64 {
        Term::SmallInteger(n as u8)
    } else if n >= i32::MIN as i64 && n <= i32::MAX as i64 {
        Term::Integer(n as i32)
    } else {
        panic!("value_int_term: {n} out of range for test scenarios");
    }
}

/// Build the map from setup_ops keys to their values for fast lookup.
fn ops_map(ops: &[(Term, Term)]) -> HashMap<String, Term> {
    ops.iter()
        .map(|(k, v)| {
            let key_str = match k {
                Term::Atom(a) => a.as_str().to_string(),
                other => panic!("expected atom key in setup_ops, got {other:?}"),
            };
            (key_str, v.clone())
        })
        .collect()
}

/// Parse the KEY or KEY|DEFAULT call_args string.
fn parse_call_args(call_args: &str) -> (&str, Option<&str>) {
    if let Some(idx) = call_args.find('|') {
        (&call_args[..idx], Some(&call_args[idx + 1..]))
    } else {
        (call_args, None)
    }
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn persistent_term_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        let ops = parse_setup_ops(&entry.setup_ops);
        let map = ops_map(&ops);
        let (key_str, default_str) = parse_call_args(&entry.call_args);

        match entry.bif.as_str() {
            "get_all" => assert_get_all(entry, reply, &ops, &map),
            "get" => assert_get(entry, reply, key_str, &map),
            "get_default" => assert_get_default(
                entry,
                reply,
                key_str,
                default_str.expect("get_default must have KEY|DEFAULT call_args"),
            ),
            "info" => assert_info(entry, reply, &map),
            "put" => assert_put(entry, reply),
            "put_new" => assert_put_new(
                entry,
                reply,
                key_str,
                default_str.expect("put_new must have KEY|VALUE call_args"),
                &map,
            ),
            "erase" => assert_erase(entry, reply, key_str, &map),
            other => panic!("unknown bif in oracle entry: {other:?}"),
        }
    }
}

fn assert_get_all(entry: &Entry, reply: Term, ops: &[(Term, Term)], map: &HashMap<String, Term>) {
    let result = parse_get_all_reply(reply, "persistent_term:get/0")
        .unwrap_or_else(|e| panic!("{}: parse_get_all_reply failed: {e:?}", entry.description));

    // Total result length = OTP-internal terms + our distinct final keys.
    // OTP increments its entry count only for a newly inserted key, so a
    // setup stream that replaces a key must not count twice.
    let expected_len = entry.baseline_count as usize + map.len();
    assert_eq!(
        result.len(),
        expected_len,
        "{}: get/0 result length must be baseline_count({}) + ops.len({})",
        entry.description,
        entry.baseline_count,
        ops.len()
    );

    // Every key we put must be present with the correct value.
    let result_map: HashMap<String, Term> = result
        .iter()
        .filter_map(|(k, v)| match k {
            Term::Atom(a) => Some((a.as_str().to_string(), v.clone())),
            _ => None,
        })
        .collect();

    for (key_str, expected_val) in map {
        let got = result_map.get(key_str).unwrap_or_else(|| {
            panic!(
                "{}: key {key_str:?} missing from get/0 result",
                entry.description
            )
        });
        assert_eq!(
            got, expected_val,
            "{}: get/0 value for key {key_str:?} must match the put value",
            entry.description
        );
    }
}

fn assert_get(entry: &Entry, reply: Term, key_str: &str, map: &HashMap<String, Term>) {
    let result = parse_get_reply(reply, "persistent_term:get/1")
        .unwrap_or_else(|e| panic!("{}: parse_get_reply failed: {e:?}", entry.description));

    if let Some(expected_val) = map.get(key_str) {
        // Key was put: expect Some(value).
        let got = result.unwrap_or_else(|| {
            panic!(
                "{}: get/1 for key {:?} must return Some, got None",
                entry.description, key_str
            )
        });
        assert_eq!(
            &got, expected_val,
            "{}: get/1 value for key {key_str:?} must match the put value",
            entry.description
        );
    } else {
        // Key was not put: expect None (absent-key badarg EXIT path).
        assert!(
            result.is_none(),
            "{}: get/1 for absent key {:?} must return None, got {:?}",
            entry.description,
            key_str,
            result
        );
    }
}

fn assert_get_default(entry: &Entry, reply: Term, key_str: &str, default_str: &str) {
    let result = parse_get_default_reply(reply, "persistent_term:get/2").unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_default_reply failed: {e:?}",
            entry.description
        )
    });

    let ops = parse_setup_ops(&entry.setup_ops);
    let map = ops_map(&ops);

    if let Some(expected_val) = map.get(key_str) {
        // Key was put: decoder returns the stored value.
        assert_eq!(
            &result, expected_val,
            "{}: get/2 for present key {key_str:?} must return stored value",
            entry.description
        );
    } else {
        // Key was not put: decoder returns the default term. The archived
        // get_default producer always converts the default text to an
        // atom, so the expected term is the atom with this spelling -- not
        // an integer that a numeric spelling would denote in the setup
        // grammar.
        let expected_default = Term::Atom(
            erly_symbols::Atom::from_utf8(default_str.as_bytes()).expect("default atom"),
        );
        assert_eq!(
            result, expected_default,
            "{}: get/2 for absent key {key_str:?} must return the default",
            entry.description
        );
    }
}

fn assert_info(entry: &Entry, reply: Term, map: &HashMap<String, Term>) {
    let result = parse_info_reply(reply, "persistent_term:info/0")
        .unwrap_or_else(|e| panic!("{}: parse_info_reply failed: {e:?}", entry.description));

    // OTP always has internal persistent terms: count > 0, memory > 0.
    assert!(
        result.count > 0,
        "{}: info/0 count must be > 0 (OTP-internal terms always present)",
        entry.description
    );
    assert!(
        result.memory > 0,
        "{}: info/0 memory must be > 0",
        entry.description
    );

    // After our put ops, count == baseline + distinct final keys (OTP
    // counts entries, not writes).
    let expected_count = entry.baseline_info_count + map.len() as u64;
    assert_eq!(
        result.count,
        expected_count,
        "{}: info/0 count must be baseline_info_count({}) + distinct keys({})",
        entry.description,
        entry.baseline_info_count,
        map.len()
    );

    // After our put ops, memory must be > baseline memory (we added entries).
    if !map.is_empty() {
        assert!(
            result.memory > entry.baseline_info_memory,
            "{}: info/0 memory must grow after put ops: baseline={}, got={}",
            entry.description,
            entry.baseline_info_memory,
            result.memory
        );
    }
}

/// `put/2` returns the atom `ok`; the decoder maps it to `Ok(())`.
fn assert_put(entry: &Entry, reply: Term) {
    parse_put_reply(reply, "persistent_term:put/2")
        .unwrap_or_else(|e| panic!("{}: parse_put_reply failed: {e:?}", entry.description));
}

fn assert_put_new(
    entry: &Entry,
    reply: Term,
    key_str: &str,
    value_str: &str,
    map: &HashMap<String, Term>,
) {
    let result = parse_put_new_reply(reply, "persistent_term:put_new/2");
    let requested = parse_value_str(value_str);
    match map.get(key_str) {
        Some(existing) if existing != &requested => assert!(
            matches!(result, Err(PersistentTermError::BadRpc { .. })),
            "{}: different existing value must raise badarg, got {result:?}",
            entry.description
        ),
        _ => result
            .unwrap_or_else(|e| panic!("{}: parse_put_new_reply failed: {e:?}", entry.description)),
    }
}

/// `erase/1` returns `true` when the key was present (put in setup_ops),
/// `false` when it was absent.
fn assert_erase(entry: &Entry, reply: Term, key_str: &str, map: &HashMap<String, Term>) {
    let removed = parse_erase_reply(reply, "persistent_term:erase/1")
        .unwrap_or_else(|e| panic!("{}: parse_erase_reply failed: {e:?}", entry.description));

    let expected = map.contains_key(key_str);
    assert_eq!(
        removed, expected,
        "{}: erase/1 for key {key_str:?} must return {expected} (present-in-setup_ops == {expected})",
        entry.description
    );
}
