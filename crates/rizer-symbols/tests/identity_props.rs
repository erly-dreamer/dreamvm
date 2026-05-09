// Property and unit tests for Pid, Port, Ref, and NodeName.

use proptest::prelude::*;
use rizer_symbols::{
    Atom, ConstructionError, NodeName, NodeNameError, Pid, Port, REF_MAX_IDS, Ref,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    s.parse().expect("valid atom")
}

// Arbitrary non-zero u32 for creation values.
fn arb_creation() -> impl Strategy<Value = u32> {
    1u32..=u32::MAX
}

// Arbitrary node name string (no @ or whitespace) for proptest.
fn arb_name_part() -> impl Strategy<Value = String> {
    // At least one char, no @, no whitespace, printable ASCII.
    "[a-zA-Z0-9_][a-zA-Z0-9_-]{0,30}".prop_map(|s| s)
}

// ---------------------------------------------------------------------------
// Pid tests
// ---------------------------------------------------------------------------

#[test]
fn pid_new_roundtrip() {
    let node = atom("nonode@nohost");
    let pid = Pid::new(node.clone(), 42, 7, 3).expect("valid pid");
    assert_eq!(pid.node(), &node);
    assert_eq!(pid.id(), 42);
    assert_eq!(pid.serial(), 7);
    assert_eq!(pid.creation(), 3);
}

#[test]
fn pid_creation_zero_rejected() {
    let result = Pid::new(atom("foo@bar"), 1, 0, 0);
    assert_eq!(result, Err(ConstructionError::ReservedCreation));
}

proptest! {
    #[test]
    fn pid_roundtrip_proptest(
        id in any::<u32>(),
        serial in any::<u32>(),
        creation in arb_creation(),
    ) {
        let node = atom("test@host");
        let pid = Pid::new(node.clone(), id, serial, creation)
            .expect("non-zero creation must succeed");
        prop_assert_eq!(pid.id(), id);
        prop_assert_eq!(pid.serial(), serial);
        prop_assert_eq!(pid.creation(), creation);
        prop_assert_eq!(pid.node(), &node);
    }
}

proptest! {
    #[test]
    fn pid_creation_zero_always_rejected(
        id in any::<u32>(),
        serial in any::<u32>(),
    ) {
        let result = Pid::new(atom("foo@bar"), id, serial, 0);
        prop_assert_eq!(result, Err(ConstructionError::ReservedCreation));
    }
}

// Pid ordering is lexicographic over (node, id, serial, creation).
// Verify that the derived Ord is stable and consistent with field comparison.
#[test]
fn pid_ord_by_node_first() {
    let a = Pid::new(atom("aaa@host"), 1, 0, 1).unwrap();
    let b = Pid::new(atom("bbb@host"), 0, 0, 1).unwrap();
    assert!(a < b, "node atom dominates ordering");
}

#[test]
fn pid_ord_by_id_second() {
    let a = Pid::new(atom("same@host"), 1, 0, 1).unwrap();
    let b = Pid::new(atom("same@host"), 2, 0, 1).unwrap();
    assert!(a < b, "id is second ordering key");
}

#[test]
fn pid_ord_by_serial_third() {
    let a = Pid::new(atom("same@host"), 1, 0, 1).unwrap();
    let b = Pid::new(atom("same@host"), 1, 1, 1).unwrap();
    assert!(a < b, "serial is third ordering key");
}

#[test]
fn pid_ord_by_creation_fourth() {
    let a = Pid::new(atom("same@host"), 1, 0, 1).unwrap();
    let b = Pid::new(atom("same@host"), 1, 0, 2).unwrap();
    assert!(a < b, "creation is fourth ordering key");
}

#[test]
fn pid_ord_equal_fields_equal() {
    let a = Pid::new(atom("node@host"), 42, 7, 3).unwrap();
    let b = Pid::new(atom("node@host"), 42, 7, 3).unwrap();
    assert_eq!(a.cmp(&b), std::cmp::Ordering::Equal);
}

// ---------------------------------------------------------------------------
// Port tests
// ---------------------------------------------------------------------------

#[test]
fn port_new_roundtrip() {
    let node = atom("nonode@nohost");
    let port = Port::new(node.clone(), 99, 5).expect("valid port");
    assert_eq!(port.node(), &node);
    assert_eq!(port.id(), 99);
    assert_eq!(port.creation(), 5);
}

#[test]
fn port_creation_zero_rejected() {
    let result = Port::new(atom("foo@bar"), 1, 0);
    assert_eq!(result, Err(ConstructionError::ReservedCreation));
}

proptest! {
    #[test]
    fn port_roundtrip_proptest(
        id in any::<u64>(),
        creation in arb_creation(),
    ) {
        let node = atom("test@host");
        let port = Port::new(node.clone(), id, creation)
            .expect("non-zero creation must succeed");
        prop_assert_eq!(port.id(), id);
        prop_assert_eq!(port.creation(), creation);
        prop_assert_eq!(port.node(), &node);
    }
}

proptest! {
    #[test]
    fn port_creation_zero_always_rejected(id in any::<u64>()) {
        let result = Port::new(atom("foo@bar"), id, 0);
        prop_assert_eq!(result, Err(ConstructionError::ReservedCreation));
    }
}

// ---------------------------------------------------------------------------
// Ref tests
// ---------------------------------------------------------------------------

#[test]
fn ref_new_roundtrip_single() {
    let node = atom("nonode@nohost");
    let r = Ref::new(node.clone(), 1, &[42]).expect("valid ref");
    assert_eq!(r.node(), &node);
    assert_eq!(r.creation(), 1);
    assert_eq!(r.ids(), &[42]);
}

#[test]
fn ref_new_roundtrip_max_ids() {
    let ids = [1u32, 2, 3, 4, 5];
    let r = Ref::new(atom("foo@bar"), 2, &ids).expect("valid ref with 5 ids");
    assert_eq!(r.ids(), &ids[..]);
}

#[test]
fn ref_creation_zero_rejected() {
    let result = Ref::new(atom("foo@bar"), 0, &[1]);
    assert_eq!(result, Err(ConstructionError::ReservedCreation));
}

#[test]
fn ref_zero_ids_rejected() {
    let result = Ref::new(atom("foo@bar"), 1, &[]);
    assert_eq!(result, Err(ConstructionError::InvalidRefLen));
}

#[test]
fn ref_too_many_ids_rejected() {
    let ids: Vec<u32> = (0..REF_MAX_IDS + 1).map(|i| i as u32).collect();
    let result = Ref::new(atom("foo@bar"), 1, &ids);
    assert_eq!(result, Err(ConstructionError::InvalidRefLen));
}

/// `Ref::new` with `ids[..len]` equals `Ref::new` with `ids[..len]` padded by
/// trailing zeros -- the significant prefix is what matters.
#[test]
fn ref_zero_tail_equality() {
    let node = atom("foo@bar");
    let short = [10u32, 20];
    let padded = [10u32, 20, 0, 0, 0];

    let r1 = Ref::new(node.clone(), 1, &short).expect("valid");
    let r2 = Ref::new(node.clone(), 1, &padded).expect("valid");

    // Both should be equal: the significant ids are the same, and the
    // zero-init contract means the trailing slots in r1 are also zero.
    assert_eq!(r1, r2);
}

proptest! {
    #[test]
    fn ref_roundtrip_proptest(
        creation in arb_creation(),
        ids in proptest::collection::vec(any::<u32>(), 1..=REF_MAX_IDS),
    ) {
        let node = atom("test@host");
        let r = Ref::new(node.clone(), creation, &ids)
            .expect("valid len in 1..=5 must succeed");
        // Ref::new normalises trailing zeros: compare against the normalised
        // form, not the raw input. Strip trailing zeros, keeping at least one.
        let sig_len = ids.iter().rposition(|&x| x != 0).map_or(1, |p| p + 1);
        let expected = &ids[..sig_len];
        prop_assert_eq!(r.ids(), expected);
        prop_assert_eq!(r.creation(), creation);
        prop_assert_eq!(r.node(), &node);
    }
}

proptest! {
    #[test]
    fn ref_creation_zero_always_rejected(
        ids in proptest::collection::vec(any::<u32>(), 1..=REF_MAX_IDS),
    ) {
        let result = Ref::new(atom("foo@bar"), 0, &ids);
        prop_assert_eq!(result, Err(ConstructionError::ReservedCreation));
    }
}

// Same significant prefix with different trailing zeros must be equal.
proptest! {
    #[test]
    fn ref_zero_tail_equality_proptest(
        creation in arb_creation(),
        sig in proptest::collection::vec(any::<u32>(), 1..=REF_MAX_IDS),
    ) {
        let node = atom("foo@bar");
        // Build a padded version by appending zeros up to REF_MAX_IDS.
        let mut padded = sig.clone();
        while padded.len() < REF_MAX_IDS {
            padded.push(0);
        }
        let r_sig = Ref::new(node.clone(), creation, &sig).expect("valid");
        let r_padded = Ref::new(node.clone(), creation, &padded).expect("valid");
        prop_assert_eq!(r_sig, r_padded);
    }
}

// ---------------------------------------------------------------------------
// NodeName tests
// ---------------------------------------------------------------------------

#[test]
fn nodename_simple_roundtrip() {
    let nn = NodeName::parse("foo@bar").expect("valid node name");
    assert_eq!(nn.name(), "foo");
    assert_eq!(nn.host(), "bar");
    assert_eq!(nn.as_str(), "foo@bar");
}

#[test]
fn nodename_display_equals_as_str() {
    let nn = NodeName::parse("mynode@example.com").expect("valid");
    assert_eq!(format!("{nn}"), "mynode@example.com");
}

#[test]
fn nodename_no_at_rejected() {
    assert_eq!(NodeName::parse("noat"), Err(NodeNameError::BadAtCount));
}

#[test]
fn nodename_two_at_rejected() {
    assert_eq!(
        NodeName::parse("foo@bar@baz"),
        Err(NodeNameError::BadAtCount)
    );
}

#[test]
fn nodename_empty_name_rejected() {
    assert_eq!(NodeName::parse("@bar"), Err(NodeNameError::EmptyName));
}

#[test]
fn nodename_empty_host_rejected() {
    assert_eq!(NodeName::parse("foo@"), Err(NodeNameError::EmptyHost));
}

#[test]
fn nodename_whitespace_in_name_rejected() {
    assert_eq!(NodeName::parse("foo @bar"), Err(NodeNameError::Whitespace));
}

#[test]
fn nodename_whitespace_in_host_rejected() {
    assert_eq!(
        NodeName::parse("foo@bar baz"),
        Err(NodeNameError::Whitespace)
    );
}

#[test]
fn nodename_tab_rejected() {
    assert_eq!(
        NodeName::parse("foo@bar\tbaz"),
        Err(NodeNameError::Whitespace)
    );
}

#[test]
fn nodename_newline_rejected() {
    assert_eq!(
        NodeName::parse("foo@bar\nbaz"),
        Err(NodeNameError::Whitespace)
    );
}

#[test]
fn nodename_cr_rejected() {
    assert_eq!(
        NodeName::parse("foo@bar\rbaz"),
        Err(NodeNameError::Whitespace)
    );
}

/// IPv6 literal host is permitted (permissive validation).
#[test]
fn nodename_ipv6_accepted() {
    let nn = NodeName::parse("node@[::1]").expect("IPv6 literal should be accepted");
    assert_eq!(nn.name(), "node");
    assert_eq!(nn.host(), "[::1]");
}

/// IDN-style punycode host is permitted.
#[test]
fn nodename_idn_accepted() {
    let nn = NodeName::parse("node@xn--example.com").expect("IDN host should be accepted");
    assert_eq!(nn.name(), "node");
    assert_eq!(nn.host(), "xn--example.com");
}

/// Hyphenated and dotted hostnames pass through.
#[test]
fn nodename_dotted_host_accepted() {
    let nn = NodeName::parse("foo@my-host.example.com").expect("dotted host accepted");
    assert_eq!(nn.host(), "my-host.example.com");
}

/// Clone produces an equal value.
#[test]
fn nodename_clone_equal() {
    let nn = NodeName::parse("a@b").expect("valid");
    assert_eq!(nn.clone(), nn);
}

proptest! {
    #[test]
    fn nodename_wellformed_roundtrip(
        name in arb_name_part(),
        host in arb_name_part(),
    ) {
        let s = format!("{name}@{host}");
        let nn = NodeName::parse(&s).expect("well-formed name@host must succeed");
        prop_assert_eq!(nn.name(), name.as_str());
        prop_assert_eq!(nn.host(), host.as_str());
        prop_assert_eq!(nn.as_str(), s.as_str());
    }
}

proptest! {
    #[test]
    fn nodename_empty_input_rejected(s in "[a-zA-Z0-9_.-]{0,20}") {
        // Any string with no @ and no whitespace should be rejected as BadAtCount.
        // The regex above excludes @ and whitespace so we always hit BadAtCount.
        let result = NodeName::parse(&s);
        prop_assert_eq!(result, Err(NodeNameError::BadAtCount));
    }
}

// ---------------------------------------------------------------------------
// NodeName multi-byte (non-ASCII) tests
// ---------------------------------------------------------------------------

/// Latin-extended name part with multi-byte UTF-8 sequences.
/// "müncheñ" contains `ü` (U+00FC, 2 bytes: 0xC3 0xBC) and `ñ` (U+00F1).
/// Verify that `name()` and `host()` return the expected string slices.
#[test]
fn nodename_multibyte_name_and_host() {
    let nn = NodeName::parse("müncheñ@example.com").expect("multi-byte name must be accepted");
    assert_eq!(nn.name(), "müncheñ");
    assert_eq!(nn.host(), "example.com");
    assert_eq!(nn.as_str(), "müncheñ@example.com");
}

/// CJK characters in the host portion.
/// "北京" (U+5317 U+4EAC, 3 bytes each).
#[test]
fn nodename_cjk_host() {
    let nn = NodeName::parse("node@北京").expect("CJK host must be accepted");
    assert_eq!(nn.name(), "node");
    assert_eq!(nn.host(), "北京");
}

/// Multi-byte characters in both name and host, verifying byte-position
/// tracking is correct across codepoints wider than one byte.
#[test]
fn nodename_multibyte_both_parts_roundtrip() {
    // "ñoño" has two ñ (U+00F1) codepoints -- each 2 bytes in UTF-8.
    let nn = NodeName::parse("ñoño@ñoño.example.com").expect("multi-byte roundtrip");
    assert_eq!(nn.name(), "ñoño");
    assert_eq!(nn.host(), "ñoño.example.com");
}

// ---------------------------------------------------------------------------
// Ref all-zero ids tests
// ---------------------------------------------------------------------------

/// A single all-zero id word is valid and the ids() accessor returns &[0].
/// Exercises the `map_or(1, ...)` fallback in the trailing-zero strip logic.
#[test]
fn ref_all_zero_single() {
    let node = atom("nonode@nohost");
    let r = Ref::new(node.clone(), 1, &[0]).expect("single zero id must be valid");
    // All-zero single word: sig_len = 1 (the map_or(1, ...) path).
    assert_eq!(r.ids(), &[0u32]);
    assert_eq!(r.node(), &node);
    assert_eq!(r.creation(), 1);
}

/// A padded all-zero slice (all elements zero) normalises to a single zero word.
#[test]
fn ref_all_zero_padded_normalises_to_single() {
    let node = atom("nonode@nohost");
    let single = Ref::new(node.clone(), 1, &[0]).expect("valid");
    let padded = Ref::new(node.clone(), 1, &[0, 0, 0]).expect("valid");
    // Both should be equal: padded trailing zeros are stripped back to one word.
    assert_eq!(single, padded);
    assert_eq!(padded.ids(), &[0u32]);
}
