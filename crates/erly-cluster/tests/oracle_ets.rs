//! Differential oracle: erly-cluster ets inline parsers vs real OTP.
//!
//! The committed oracle (`tests/fixtures/cluster_ets_oracle.toml`, regenerated
//! by `cargo xtask gen-cluster-ets-oracle`) captures, per scenario:
//!
//! - `reply_hex` -- `term_to_binary` hex of the raw `rpc:call/4` reply.
//! - `op`        -- which ets verb was invoked.
//! - `call_arg`  -- provenance only.
//!
//! The probe creates five ETS tables on a real OTP peer with distinct
//! properties, fixes one via `ets:safe_fixtable/2`, then queries:
//!
//!   oracle_named_set      -- named, public, set     (fixed)
//!   oracle_named_bag      -- named, protected, bag  (not fixed)
//!   oracle_named_ordered  -- named, private, ordered_set
//!   oracle_named_duplicate_bag -- named, public, duplicate_bag
//!   unnamed               -- reference-identified, public
//!
//! Table-identity fields (Pid, Ref) are run-specific. Assertions check
//! TYPED shapes (correct variant, valid field invariants) and
//! self-consistency with the captured bytes -- not byte-equal pids or
//! refs across regenerations.
//!
//! Tests run by default -- committed bytes need no live OTP at test time.
//!
//! See ADR 0008 for the oracle discipline.

use erly_cluster::{
    ReplyParser,
    ets::{
        EtsFixation, EtsInfoKeys, EtsProtection, EtsTableId, EtsType, EtsWriteConcurrency, all,
        fixation, fixed, info,
    },
};
use erly_dist::rpc::{LocalCaller, Rpc};
use erly_etf::{Term, decode_with_prefix};
use erly_symbols::NodeName;

const ORACLE_TOML: &str = include_str!("fixtures/cluster_ets_oracle.toml");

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
    op: String,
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

fn test_rpc() -> Rpc {
    let node = NodeName::parse("oracle@127.0.0.1").expect("valid node name");
    let caller = LocalCaller::try_from_raw(node, 7).expect("nonzero literal");
    Rpc::new(caller, false)
}

/// Discard the `(PendingId, DistMessage)` pair from a verb call and return
/// the `ReplyParser`. The sans-io verbs are pure -- they only mutate the
/// `Rpc` counter, and we never actually send the message in this test.
fn all_parser(rpc: &mut Rpc) -> ReplyParser<Vec<EtsTableId>> {
    let (_, _, parser) = all(rpc).expect("all builds without error");
    parser
}

fn info_named_parser(rpc: &mut Rpc) -> ReplyParser<Option<erly_cluster::ets::EtsInfo>> {
    use erly_symbols::Atom;
    let name = Atom::from_utf8(b"oracle_named_set").expect("valid atom");
    let table = EtsTableId::Name(name);
    let (_, _, parser) = info(rpc, table, EtsInfoKeys::all()).expect("info builds without error");
    parser
}

fn info_unnamed_parser(rpc: &mut Rpc) -> ReplyParser<Option<erly_cluster::ets::EtsInfo>> {
    use erly_symbols::{Atom, Ref};
    // Use a dummy ref -- the parser is built from the keys only, not the table id.
    let node = Atom::from_utf8(b"oracle@127.0.0.1").expect("valid atom");
    let r = Ref::new(node, 1, &[1, 0]).expect("valid ref");
    let table = EtsTableId::Reference(r);
    let (_, _, parser) = info(rpc, table, EtsInfoKeys::all()).expect("info builds without error");
    parser
}

fn fixed_parser(rpc: &mut Rpc, name: &str) -> ReplyParser<Option<bool>> {
    use erly_symbols::Atom;
    let a = Atom::from_utf8(name.as_bytes()).expect("valid atom");
    let table = EtsTableId::Name(a);
    let (_, _, parser) = fixed(rpc, table).expect("fixed builds without error");
    parser
}

fn fixation_parser(rpc: &mut Rpc, name: &str) -> ReplyParser<Option<EtsFixation>> {
    use erly_symbols::Atom;
    let a = Atom::from_utf8(name.as_bytes()).expect("valid atom");
    let table = EtsTableId::Name(a);
    let (_, _, parser) = fixation(rpc, table).expect("fixation builds without error");
    parser
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn cluster_ets_parsers_match_otp() {
    let entries = load_oracle();
    let mut rpc = test_rpc();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.op.as_str() {
            "all" => assert_all(entry, reply, &mut rpc),
            "info_named" => assert_info_named(entry, reply, &mut rpc),
            "info_unnamed" => assert_info_unnamed(entry, reply, &mut rpc),
            "info_undefined" => assert_info_undefined(entry, reply, &mut rpc),
            "info_ordered_set" => assert_info_ordered_set(entry, reply, &mut rpc),
            "info_bag" => assert_info_bag(entry, reply, &mut rpc),
            "info_duplicate_bag" => assert_info_duplicate_bag(entry, reply, &mut rpc),
            "fixed_true" => assert_fixed(entry, reply, &mut rpc, Some(true)),
            "fixed_false" => assert_fixed(entry, reply, &mut rpc, Some(false)),
            "fixed_undefined" => assert_fixed(entry, reply, &mut rpc, None),
            "fixation_fixed" => assert_fixation_fixed(entry, reply, &mut rpc),
            "fixation_unfixed" => assert_fixation_unfixed(entry, reply, &mut rpc),
            "fixation_undefined" => assert_fixation_undefined(entry, reply, &mut rpc),
            other => panic!("unknown op in oracle entry: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-op assertion functions
// ---------------------------------------------------------------------------

/// `ets:all/0` -- list contains at least one Reference and at least one Atom id.
fn assert_all(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = all_parser(rpc);
    let ids = parser
        .parse(reply)
        .unwrap_or_else(|e| panic!("{}: ets:all parse failed: {e:?}", entry.description));
    // The probe creates at least three named tables and one unnamed table,
    // so we must see at least one Reference and at least one Atom id.
    let has_ref = ids.iter().any(|id| matches!(id, EtsTableId::Reference(_)));
    let has_name = ids.iter().any(|id| matches!(id, EtsTableId::Name(_)));
    assert!(
        has_ref,
        "{}: ets:all must contain at least one Reference id (got {:?})",
        entry.description, ids
    );
    assert!(
        has_name,
        "{}: ets:all must contain at least one Name id (got {:?})",
        entry.description, ids
    );
    // The three named tables must be in the list.
    let has_named_set = ids
        .iter()
        .any(|id| matches!(id, EtsTableId::Name(a) if a.as_str() == "oracle_named_set"));
    let has_named_bag = ids
        .iter()
        .any(|id| matches!(id, EtsTableId::Name(a) if a.as_str() == "oracle_named_bag"));
    let has_named_ordered = ids
        .iter()
        .any(|id| matches!(id, EtsTableId::Name(a) if a.as_str() == "oracle_named_ordered"));
    let has_named_duplicate_bag = ids
        .iter()
        .any(|id| matches!(id, EtsTableId::Name(a) if a.as_str() == "oracle_named_duplicate_bag"));
    assert!(
        has_named_set,
        "{}: oracle_named_set must be in ets:all",
        entry.description
    );
    assert!(
        has_named_bag,
        "{}: oracle_named_bag must be in ets:all",
        entry.description
    );
    assert!(
        has_named_ordered,
        "{}: oracle_named_ordered must be in ets:all",
        entry.description
    );
    assert!(
        has_named_duplicate_bag,
        "{}: oracle_named_duplicate_bag must be in ets:all",
        entry.description
    );
}

/// `ets:info/1` for a named set table -- verify parse succeeds and
/// structural shape (type Set, Public protection, named_table = true).
///
/// Note: the `id` key from `ets:info/1` returns an internal reference
/// identifier in OTP 23+ -- even for named tables. The `EtsTableId::Name`
/// variant appears only in `ets:all/0` output (and as call arguments), not
/// in the `id` info-key value. The parser handles both; this scenario
/// exercises the Reference path for `id`.
fn assert_info_named(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = info_named_parser(rpc);
    let info = parser
        .parse(reply)
        .unwrap_or_else(|e| panic!("{}: ets:info named parse failed: {e:?}", entry.description))
        .unwrap_or_else(|| panic!("{}: named table unexpectedly absent", entry.description));
    // The `id` field in ets:info/1 is an internal reference in OTP 23+,
    // even for named tables. Assert the Reference path.
    let id = info.id.unwrap_or_else(|| {
        panic!(
            "{}: ets:info named must have an id field",
            entry.description
        )
    });
    assert!(
        matches!(id, EtsTableId::Reference(_)),
        "{}: ets:info id must be EtsTableId::Reference in OTP 23+ (even for named tables), got {:?}",
        entry.description,
        id
    );
    // Type must be Set.
    let table_type = info
        .table_type
        .unwrap_or_else(|| panic!("{}: ets:info must return a type field", entry.description));
    assert_eq!(
        table_type,
        EtsType::Set,
        "{}: oracle_named_set must have type Set",
        entry.description
    );
    // Protection must be Public.
    let prot = info.protection.unwrap_or_else(|| {
        panic!(
            "{}: ets:info must return a protection field",
            entry.description
        )
    });
    assert_eq!(
        prot,
        EtsProtection::Public,
        "{}: oracle_named_set must have Public protection",
        entry.description
    );
    // named_table must be true.
    let named_table = info.named_table.unwrap_or_else(|| {
        panic!(
            "{}: ets:info must return a named_table field",
            entry.description
        )
    });
    assert!(
        named_table,
        "{}: oracle_named_set must have named_table = true",
        entry.description
    );
    assert_eq!(
        info.decentralized_counters,
        Some(false),
        "{}: oracle_named_set must decode decentralized_counters",
        entry.description
    );
    // Owner pid must be present and valid.
    let owner = info
        .owner
        .unwrap_or_else(|| panic!("{}: ets:info must return an owner pid", entry.description));
    assert!(
        owner.creation() > 0,
        "{}: owner pid creation must be > 0 (ADR 0012)",
        entry.description
    );
}

/// `ets:info/1` for an unnamed table -- check the `id` is a Reference.
fn assert_info_unnamed(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = info_unnamed_parser(rpc);
    let info = parser
        .parse(reply)
        .unwrap_or_else(|e| {
            panic!(
                "{}: ets:info unnamed parse failed: {e:?}",
                entry.description
            )
        })
        .unwrap_or_else(|| panic!("{}: unnamed table unexpectedly absent", entry.description));
    // Unnamed table: `id` must be a Reference.
    let id = info.id.unwrap_or_else(|| {
        panic!(
            "{}: ets:info unnamed must have an id field",
            entry.description
        )
    });
    assert!(
        matches!(id, EtsTableId::Reference(_)),
        "{}: ets:info unnamed id must be EtsTableId::Reference, got {:?}",
        entry.description,
        id
    );
    // named_table must be false for an unnamed table.
    let named_table = info.named_table.unwrap_or_else(|| {
        panic!(
            "{}: ets:info unnamed must return a named_table field",
            entry.description
        )
    });
    assert!(
        !named_table,
        "{}: unnamed table must have named_table = false",
        entry.description
    );
}

/// `ets:info/1` for a missing table -- the table itself must be absent.
fn assert_info_undefined(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = info_named_parser(rpc);
    let info = parser.parse(reply).unwrap_or_else(|e| {
        panic!(
            "{}: ets:info undefined parse failed: {e:?}",
            entry.description
        )
    });
    assert!(
        info.is_none(),
        "{}: OTP undefined must decode as table absence",
        entry.description
    );
}

/// `ets:info/1` for the named ordered_set table -- type = OrderedSet,
/// protection = Private.
///
/// Covers two decode branches in a single scenario: the `ordered_set`
/// atom from the `type` key and the `private` atom from the `protection` key.
fn assert_info_ordered_set(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = info_named_parser(rpc);
    let info = parser
        .parse(reply)
        .unwrap_or_else(|e| {
            panic!(
                "{}: ets:info ordered_set parse failed: {e:?}",
                entry.description
            )
        })
        .unwrap_or_else(|| panic!("{}: ordered_set unexpectedly absent", entry.description));
    let table_type = info
        .table_type
        .unwrap_or_else(|| panic!("{}: ets:info must return a type field", entry.description));
    assert_eq!(
        table_type,
        EtsType::OrderedSet,
        "{}: oracle_named_ordered must have type OrderedSet",
        entry.description
    );
    let prot = info.protection.unwrap_or_else(|| {
        panic!(
            "{}: ets:info must return a protection field",
            entry.description
        )
    });
    assert_eq!(
        prot,
        EtsProtection::Private,
        "{}: oracle_named_ordered must have Private protection",
        entry.description
    );
    // write_concurrency must decode as one of the three variants without error.
    let _wc: Option<EtsWriteConcurrency> = info.write_concurrency;
}

/// `ets:info/1` for the named bag table -- type = Bag, protection = Protected.
fn assert_info_bag(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = info_named_parser(rpc);
    let info = parser
        .parse(reply)
        .unwrap_or_else(|e| panic!("{}: ets:info bag parse failed: {e:?}", entry.description))
        .unwrap_or_else(|| panic!("{}: bag unexpectedly absent", entry.description));
    let table_type = info
        .table_type
        .unwrap_or_else(|| panic!("{}: ets:info must return a type field", entry.description));
    assert_eq!(
        table_type,
        EtsType::Bag,
        "{}: oracle_named_bag must have type Bag",
        entry.description
    );
    let prot = info.protection.unwrap_or_else(|| {
        panic!(
            "{}: ets:info must return a protection field",
            entry.description
        )
    });
    assert_eq!(
        prot,
        EtsProtection::Protected,
        "{}: oracle_named_bag must have Protected protection",
        entry.description
    );
}

/// `ets:info/1` for the named duplicate_bag table -- type = DuplicateBag.
fn assert_info_duplicate_bag(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = info_named_parser(rpc);
    let info = parser
        .parse(reply)
        .unwrap_or_else(|e| {
            panic!(
                "{}: ets:info duplicate_bag parse failed: {e:?}",
                entry.description
            )
        })
        .unwrap_or_else(|| panic!("{}: duplicate_bag unexpectedly absent", entry.description));
    let table_type = info
        .table_type
        .unwrap_or_else(|| panic!("{}: ets:info must return a type field", entry.description));
    assert_eq!(
        table_type,
        EtsType::DuplicateBag,
        "{}: oracle_named_duplicate_bag must have type DuplicateBag",
        entry.description
    );
}

/// `ets:info(Table, fixed)` -- assert the decoded value matches `expected`.
fn assert_fixed(entry: &Entry, reply: Term, rpc: &mut Rpc, expected: Option<bool>) {
    let name = match entry.op.as_str() {
        "fixed_true" => "oracle_named_set",
        "fixed_false" => "oracle_named_bag",
        "fixed_undefined" => "oracle_absent",
        other => panic!("unexpected op in assert_fixed: {other}"),
    };
    let parser = fixed_parser(rpc, name);
    let result = parser
        .parse(reply)
        .unwrap_or_else(|e| panic!("{}: ets:info fixed parse failed: {e:?}", entry.description));
    assert_eq!(
        result, expected,
        "{}: ets:info fixed expected {expected:?}",
        entry.description
    );
}

/// `ets:info(Table, safe_fixed_monotonic_time)` -- table is fixed; assert
/// `Fixed` variant with non-empty holders.
fn assert_fixation_fixed(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = fixation_parser(rpc, "oracle_named_set");
    let result = parser.parse(reply).unwrap_or_else(|e| {
        panic!(
            "{}: ets:info fixation (fixed) parse failed: {e:?}",
            entry.description
        )
    });
    let fixation = result.unwrap_or_else(|| {
        panic!(
            "{}: fixation for an existing table must be Some",
            entry.description
        )
    });
    let (since, holders) = match fixation {
        EtsFixation::Fixed {
            since_monotonic_time,
            holders,
        } => (since_monotonic_time, holders),
        EtsFixation::NotFixed => {
            panic!(
                "{}: oracle_named_set is fixed; expected Fixed, got NotFixed",
                entry.description
            )
        }
    };
    // `since_monotonic_time` is a native-units monotonic clock value.
    // It can be negative on some OTP configurations (large negative clock
    // offset), but must decode without error (which it already has).
    let _ = since;
    // There must be at least one holder (the process that called safe_fixtable).
    assert!(
        !holders.is_empty(),
        "{}: Fixed table must have at least one holder",
        entry.description
    );
    // Every holder must have creation > 0 (real OTP pid, ADR 0012).
    for (pid, refcount) in &holders {
        assert!(
            pid.creation() > 0,
            "{}: fixation holder pid creation must be > 0 (ADR 0012)",
            entry.description
        );
        assert!(
            *refcount > 0,
            "{}: fixation holder refcount must be > 0",
            entry.description
        );
    }
}

/// `ets:info(Table, safe_fixed_monotonic_time)` -- table is not fixed;
/// assert `Some(NotFixed)`.
fn assert_fixation_unfixed(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = fixation_parser(rpc, "oracle_named_bag");
    let result = parser.parse(reply).unwrap_or_else(|e| {
        panic!(
            "{}: ets:info fixation (unfixed) parse failed: {e:?}",
            entry.description
        )
    });
    let fixation = result.unwrap_or_else(|| {
        panic!(
            "{}: fixation for an existing unfixed table must be Some",
            entry.description
        )
    });
    assert_eq!(
        fixation,
        EtsFixation::NotFixed,
        "{}: unfixed table must return NotFixed",
        entry.description
    );
}

/// `ets:info(Table, safe_fixed_monotonic_time)` -- table does not exist;
/// assert `None`.
fn assert_fixation_undefined(entry: &Entry, reply: Term, rpc: &mut Rpc) {
    let parser = fixation_parser(rpc, "oracle_absent");
    let result = parser.parse(reply).unwrap_or_else(|e| {
        panic!(
            "{}: ets:info fixation (undefined) parse failed: {e:?}",
            entry.description
        )
    });
    assert!(
        result.is_none(),
        "{}: fixation for a missing table must be None, got {result:?}",
        entry.description
    );
}
