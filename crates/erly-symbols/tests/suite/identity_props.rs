// Property and unit tests for Pid, Port, Ref, and NodeName.

use erly_symbols::{
    Atom, ConstructionError, FunctionRef, ModuleRef, MonitorTarget, NodeName, NodeNameError, Pid,
    Port, REF_MAX_IDS, Ref, RefParseError, TypeRef,
};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// Arbitrary u32 for creation values. Zero is valid: OTP emits
// creation=0 for local-encoding fast paths and non-distributed
// nodes, so rejecting it would recast a valid wire-format value as
// corruption.
fn arb_creation() -> impl Strategy<Value = u32> {
    any::<u32>()
}

// Arbitrary node name string (no @ or whitespace) for proptest.
fn arb_name_part() -> impl Strategy<Value = String> {
    // At least one char, no @, no whitespace, printable ASCII.
    "[a-zA-Z0-9_][a-zA-Z0-9_-]{0,30}"
}

// ---------------------------------------------------------------------------
// Pid tests
// ---------------------------------------------------------------------------

#[test]
fn pid_new_roundtrip() {
    let node = Atom::known("nonode@nohost");
    let pid = Pid::new(node.clone(), 42, 7, 3);
    assert_eq!(pid.node(), &node);
    assert_eq!(pid.id(), 42);
    assert_eq!(pid.serial(), 7);
    assert_eq!(pid.creation(), 3);
}

/// `creation = 0` is accepted. OTP emits it for local-encoding fast
/// paths and for non-distributed nodes; rejecting it would recast a
/// valid wire-format value as corruption.
#[test]
fn pid_creation_zero_accepted() {
    let pid = Pid::new(Atom::known("foo@bar"), 1, 0, 0);
    assert_eq!(pid.creation(), 0);
}

proptest! {
    #[test]
    fn pid_roundtrip_proptest(
        id in any::<u32>(),
        serial in any::<u32>(),
        creation in arb_creation(),
    ) {
        let node = Atom::known("test@host");
        let pid = Pid::new(node.clone(), id, serial, creation);
        prop_assert_eq!(pid.id(), id);
        prop_assert_eq!(pid.serial(), serial);
        prop_assert_eq!(pid.creation(), creation);
        prop_assert_eq!(pid.node(), &node);
    }
}

// OTP compares pid serial, id, then the node's atom and creation.
#[test]
fn pid_ord_by_serial_first() {
    let a = Pid::new(Atom::known("zzz@host"), u32::MAX, 0, u32::MAX);
    let b = Pid::new(Atom::known("aaa@host"), 0, 1, 0);
    assert!(a < b, "serial dominates ordering");
}

#[test]
fn pid_ord_by_id_after_serial() {
    let a = Pid::new(Atom::known("zzz@host"), 1, 0, u32::MAX);
    let b = Pid::new(Atom::known("aaa@host"), 2, 0, 0);
    assert!(a < b, "id is the second ordering key");
}

#[test]
fn pid_ord_by_node_after_serial_and_id() {
    let a = Pid::new(Atom::known("aaa@host"), 1, 0, u32::MAX);
    let b = Pid::new(Atom::known("bbb@host"), 1, 0, 0);
    assert!(a < b, "node atom is the third ordering key");
}

#[test]
fn pid_ord_by_creation_last() {
    let a = Pid::new(Atom::known("same@host"), 1, 0, 1);
    let b = Pid::new(Atom::known("same@host"), 1, 0, 2);
    assert!(a < b, "node creation is the final ordering key");
}

#[test]
fn pid_ord_equal_fields_equal() {
    let a = Pid::new(Atom::known("node@host"), 42, 7, 3);
    let b = Pid::new(Atom::known("node@host"), 42, 7, 3);
    assert_eq!(a.cmp(&b), std::cmp::Ordering::Equal);
}

// ---------------------------------------------------------------------------
// Pid::from_crashdump_text tests
// ---------------------------------------------------------------------------

#[test]
fn from_crashdump_text_valid_typical() {
    // Canonical local pid form from erl_crash.dump: <0.42.0>
    let node = Atom::known("nonode@nohost");
    let pid = Pid::from_crashdump_text("<0.42.0>", node.clone()).expect("valid pid text");
    assert_eq!(pid.node(), &node);
    assert_eq!(pid.id(), 42);
    assert_eq!(pid.serial(), 0);
    // creation = 1 per the erly-crashdump convention (post-restart sentinel).
    assert_eq!(pid.creation(), 1);
}

#[test]
fn from_crashdump_text_non_zero_node_index_discarded() {
    // Node index slot is discarded regardless of its value.
    let node = Atom::known("somenode@host");
    let pid = Pid::from_crashdump_text("<5.100.3>", node.clone()).expect("valid pid text");
    assert_eq!(pid.id(), 100);
    assert_eq!(pid.serial(), 3);
    assert_eq!(pid.node(), &node);
}

#[test]
fn from_crashdump_text_max_u32_components() {
    let node = Atom::known("nonode@nohost");
    let text = format!("<0.{}.{}>", u32::MAX, u32::MAX);
    let pid = Pid::from_crashdump_text(&text, node.clone()).expect("max u32 components accepted");
    assert_eq!(pid.id(), u32::MAX);
    assert_eq!(pid.serial(), u32::MAX);
}

#[test]
fn from_crashdump_text_missing_angle_brackets_rejected() {
    let node = Atom::known("nonode@nohost");
    assert!(Pid::from_crashdump_text("0.42.0", node).is_none());
}

#[test]
fn from_crashdump_text_only_open_bracket_rejected() {
    let node = Atom::known("nonode@nohost");
    assert!(Pid::from_crashdump_text("<0.42.0", node).is_none());
}

#[test]
fn from_crashdump_text_only_close_bracket_rejected() {
    let node = Atom::known("nonode@nohost");
    assert!(Pid::from_crashdump_text("0.42.0>", node).is_none());
}

#[test]
fn from_crashdump_text_wrong_segment_count_two_rejected() {
    let node = Atom::known("nonode@nohost");
    assert!(Pid::from_crashdump_text("<0.42>", node).is_none());
}

#[test]
fn from_crashdump_text_wrong_segment_count_four_rejected() {
    // Four dot-separated components is too many.
    let node = Atom::known("nonode@nohost");
    assert!(Pid::from_crashdump_text("<0.42.0.1>", node).is_none());
}

#[test]
fn from_crashdump_text_non_numeric_component_rejected() {
    let node = Atom::known("nonode@nohost");
    assert!(Pid::from_crashdump_text("<0.abc.0>", node).is_none());
}

#[test]
fn from_crashdump_text_with_whitespace_rejected() {
    let node = Atom::known("nonode@nohost");
    assert!(Pid::from_crashdump_text("<0. 42.0>", node.clone()).is_none());
    assert!(Pid::from_crashdump_text("<0.42.0> ", node).is_none());
}

#[test]
fn from_crashdump_text_empty_string_rejected() {
    let node = Atom::known("nonode@nohost");
    assert!(Pid::from_crashdump_text("", node).is_none());
}

#[test]
fn from_crashdump_text_overflow_component_rejected() {
    // Value exceeding u32::MAX should fail.
    let node = Atom::known("nonode@nohost");
    let text = format!("<0.{}.0>", u64::from(u32::MAX) + 1);
    assert!(Pid::from_crashdump_text(&text, node).is_none());
}

// ---------------------------------------------------------------------------
// Port tests
// ---------------------------------------------------------------------------

#[test]
fn port_new_roundtrip() {
    let node = Atom::known("nonode@nohost");
    let port = Port::new(node.clone(), 99, 5);
    assert_eq!(port.node(), &node);
    assert_eq!(port.id(), 99);
    assert_eq!(port.creation(), 5);
}

/// `creation = 0` is accepted (same wire-format fact as pids).
#[test]
fn port_creation_zero_accepted() {
    let port = Port::new(Atom::known("foo@bar"), 1, 0);
    assert_eq!(port.creation(), 0);
}

proptest! {
    #[test]
    fn port_roundtrip_proptest(
        id in any::<u64>(),
        creation in arb_creation(),
    ) {
        let node = Atom::known("test@host");
        let port = Port::new(node.clone(), id, creation);
        prop_assert_eq!(port.id(), id);
        prop_assert_eq!(port.creation(), creation);
        prop_assert_eq!(port.node(), &node);
    }
}

/// OTP compares a port's node atom, then creation, then id.
#[test]
fn port_order_matches_otp_node_then_id_order() {
    let a = Port::new(Atom::known("a@host"), u64::MAX, 1);
    let b = Port::new(Atom::known("a@host"), 0, 2);
    let b_same_creation_higher_id = Port::new(Atom::known("a@host"), 7, 2);
    let c = Port::new(Atom::known("b@host"), 0, 0);
    assert!(a < b, "node creation precedes id");
    assert!(
        b < b_same_creation_higher_id,
        "id is the final ordering key at equal node and creation"
    );
    assert!(b < c, "node atom precedes creation and id");
    let mut set = std::collections::BTreeSet::new();
    set.insert(c.clone());
    set.insert(a.clone());
    set.insert(b.clone());
    set.insert(b_same_creation_higher_id.clone());
    let ordered: Vec<_> = set.into_iter().collect();
    assert_eq!(ordered, vec![a, b, b_same_creation_higher_id, c]);
}

// ---------------------------------------------------------------------------
// Ref tests
// ---------------------------------------------------------------------------

#[test]
fn ref_new_roundtrip_single() {
    let node = Atom::known("nonode@nohost");
    let r = Ref::new(node.clone(), 1, &[42]).expect("valid ref");
    assert_eq!(r.node(), &node);
    assert_eq!(r.creation(), 1);
    assert_eq!(r.ids(), &[42]);
}

#[test]
fn ref_new_roundtrip_max_ids() {
    let ids = [1u32, 2, 3, 4, 5];
    let r = Ref::new(Atom::known("foo@bar"), 2, &ids).expect("valid ref with 5 ids");
    assert_eq!(r.ids(), &ids[..]);
}

/// `creation = 0` is accepted (same wire-format fact as pids).
#[test]
fn ref_creation_zero_accepted() {
    let r = Ref::new(Atom::known("foo@bar"), 0, &[1]).expect("creation=0 is valid");
    assert_eq!(r.creation(), 0);
}

#[test]
fn ref_zero_ids_rejected() {
    let result = Ref::new(Atom::known("foo@bar"), 1, &[]);
    assert_eq!(result, Err(ConstructionError::InvalidRefLen));
}

#[test]
fn ref_too_many_ids_rejected() {
    let ids: Vec<u32> = (0..REF_MAX_IDS + 1).map(|i| i as u32).collect();
    let result = Ref::new(Atom::known("foo@bar"), 1, &ids);
    assert_eq!(result, Err(ConstructionError::InvalidRefLen));
}

/// `Ref::new` preserves `ids.len()` exactly for wire re-encoding, while value
/// identity ignores trailing zero words. OTP uses the encoded word count to
/// classify alias-pid-refs, but `=:=` normalizes a zero suffix.
#[test]
fn ref_length_preserved_not_stripped() {
    let node = Atom::known("foo@bar");
    let short = [10u32, 20];
    let padded = [10u32, 20, 0, 0, 0];

    let r1 = Ref::new(node.clone(), 1, &short).expect("valid");
    let r2 = Ref::new(node.clone(), 1, &padded).expect("valid");

    assert_eq!(r1.ids(), &[10, 20]);
    assert_eq!(r2.ids(), &[10, 20, 0, 0, 0]);
    assert_eq!(r1, r2, "a trailing zero suffix does not change identity");
}

proptest! {
    #[test]
    fn ref_roundtrip_proptest(
        creation in arb_creation(),
        ids in proptest::collection::vec(any::<u32>(), 1..=REF_MAX_IDS),
    ) {
        let node = Atom::known("test@host");
        let r = Ref::new(node.clone(), creation, &ids)
            .expect("valid len in 1..=5 must succeed");
        // Length is preserved exactly; ids() returns the input verbatim.
        prop_assert_eq!(r.ids(), ids.as_slice());
        prop_assert_eq!(r.creation(), creation);
        prop_assert_eq!(r.node(), &node);
    }
}

// Padding with trailing zeros preserves value identity and ordering while the
// encoded word count remains observable through ids(). Inputs already at
// REF_MAX_IDS have no trailing slot to pad, so only the equal-construction
// assertion applies to them.
proptest! {
    #[test]
    fn ref_trailing_zero_padding_preserves_identity(
        creation in arb_creation(),
        sig in proptest::collection::vec(any::<u32>(), 1..=REF_MAX_IDS),
    ) {
        let node = Atom::known("foo@bar");
        let r1 = Ref::new(node.clone(), creation, &sig).expect("valid");
        let r2 = Ref::new(node.clone(), creation, &sig).expect("valid");
        prop_assert_eq!(&r1, &r2);
        if sig.len() < REF_MAX_IDS {
            let mut padded = sig.clone();
            padded.push(0);
            let r_padded = Ref::new(node.clone(), creation, &padded).expect("valid");
            prop_assert_eq!(r1.ids(), sig.as_slice());
            prop_assert_eq!(r_padded.ids(), padded.as_slice());
            prop_assert_eq!(&r1, &r_padded);
            prop_assert_eq!(r1.cmp(&r_padded), std::cmp::Ordering::Equal);
        }
    }
}

/// Source-locked characterization of OTP 29 reference identity.
///
/// `erts/emulator/beam/utils.c` uses `ref_common` in exact equality to
/// compare common words and accept only a zero suffix. Its compound-term
/// comparator removes the same suffix before comparing words high-to-low.
#[test]
fn ref_otp29_value_identity_matrix() {
    use std::collections::{BTreeSet, HashSet};

    let node = Atom::known("foreign@node");
    let r1 = Ref::new(node.clone(), 7, &[10]).expect("valid");
    let r3 = Ref::new(node.clone(), 7, &[10, 0, 0]).expect("valid");
    let r4_zero = Ref::new(node.clone(), 7, &[10, 0, 0, 0]).expect("valid");
    let r5_zero = Ref::new(node.clone(), 7, &[10, 0, 0, 0, 0]).expect("valid");
    let r4_nonzero = Ref::new(node.clone(), 7, &[10, 0, 0, 1]).expect("valid");
    let r5_nonzero = Ref::new(node, 7, &[10, 0, 0, 1, 0]).expect("valid");

    for padded in [&r3, &r4_zero, &r5_zero] {
        assert_eq!(&r1, padded);
        assert_eq!(r1.cmp(padded), std::cmp::Ordering::Equal);
    }
    assert_eq!(r4_nonzero, r5_nonzero);
    assert_eq!(r4_nonzero.cmp(&r5_nonzero), std::cmp::Ordering::Equal);
    assert!(r3 < r4_nonzero);

    let hash_set = HashSet::from([r1.clone(), r3.clone(), r5_zero]);
    assert_eq!(hash_set.len(), 1, "equal refs must share one hash key");

    let tree_set = BTreeSet::from([r1, r3, r4_zero]);
    assert_eq!(tree_set.len(), 1, "equal refs must share one ordered key");
}

#[test]
fn ref_order_compares_high_words_first() {
    let node = Atom::known("foreign@node");
    let high_word = Ref::new(node.clone(), 7, &[1, 1]).expect("valid");
    let larger_low_word = Ref::new(node, 7, &[u32::MAX]).expect("valid");

    assert!(high_word > larger_low_word);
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
fn nodename_whitespace_error_names_the_rejected_bytes() {
    // The diagnostic must name all four rejected ASCII whitespace bytes,
    // so a tab (not just a space) is visible in the rendered error.
    let err = NodeName::parse("foo\t@bar").unwrap_err();
    assert_eq!(err, NodeNameError::Whitespace);
    assert_eq!(
        err.to_string(),
        "node name contains whitespace (`' '`, `'\\t'`, `'\\r'`, `'\\n'`), which is not permitted"
    );
}

#[test]
fn nodename_over_255_codepoints_rejected() {
    // Regression: NodeName must enforce the OTP atom cap so downstream code
    // synthesising atoms from the node name (erly-dist's rpc local pid,
    // erly-dist's HandshakeIdentity, etc.) cannot fail construction.
    let long_host = "x".repeat(256);
    let input = format!("foo@{long_host}");
    assert_eq!(NodeName::parse(&input), Err(NodeNameError::TooLong));
}

#[test]
fn nodename_at_exactly_255_codepoints_accepted() {
    // Boundary: 255 codepoints is the OTP atom limit (inclusive).
    let host = "x".repeat(251); // "foo@" + 251 chars = 255 total
    let input = format!("foo@{host}");
    assert_eq!(input.chars().count(), 255);
    assert!(NodeName::parse(&input).is_ok());
}

#[test]
fn nodename_at_cap_with_more_than_255_utf8_bytes_accepted() {
    let input = format!("{}@host", "é".repeat(250));
    assert_eq!(input.chars().count(), 255);
    assert!(input.len() > 255);
    assert!(NodeName::parse(&input).is_ok());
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
    fn nodename_missing_separator_rejected(s in "[a-zA-Z0-9_.-]{0,20}") {
        // Any string with no @ (empty or not) and no whitespace should be
        // rejected as BadAtCount. The regex above excludes @ and whitespace
        // so we always hit BadAtCount.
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

/// A single all-zero id word is valid. `Ref::new` stores `len=1` and
/// `ids=[0,0,0,0,0]`; `ids()` returns `&[0]` verbatim. No stripping
/// or fallback logic involved -- `len` is the stored input length.
#[test]
fn ref_all_zero_single() {
    let node = Atom::known("nonode@nohost");
    let r = Ref::new(node.clone(), 1, &[0]).expect("single zero id must be valid");
    assert_eq!(r.ids(), &[0u32]);
    assert_eq!(r.node(), &node);
    assert_eq!(r.creation(), 1);
}

/// A padded all-zero slice preserves its encoded length but has the same
/// Erlang value identity as the single-zero form.
#[test]
fn ref_all_zero_padded_keeps_length() {
    let node = Atom::known("nonode@nohost");
    let single = Ref::new(node.clone(), 1, &[0]).expect("valid");
    let padded = Ref::new(node.clone(), 1, &[0, 0, 0]).expect("valid");
    assert_eq!(single.ids(), &[0u32]);
    assert_eq!(padded.ids(), &[0u32, 0, 0]);
    assert_eq!(single, padded);
    assert_eq!(single.cmp(&padded), std::cmp::Ordering::Equal);
}

// ---------------------------------------------------------------------------
// Ref Display + FromStr round-trip
// ---------------------------------------------------------------------------

proptest! {
    #[test]
fn ref_display_fromstr_roundtrip(
        creation in arb_creation(),
        ids in proptest::collection::vec(any::<u32>(), 1..=REF_MAX_IDS),
    ) {
        // creation is not preserved in the display form; the parsed Ref carries
        // creation = 0. We verify node, ids, and len are preserved.
        let node = Atom::known("test@host");
        let r = Ref::new(node.clone(), creation, &ids)
            .expect("valid len in 1..=5 must succeed");
        let displayed = r.to_string();
        let parsed: Ref = displayed.parse().expect("display form must parse");
        // creation is zeroed by parse (not in the display form).
        prop_assert_eq!(parsed.node(), &node);
        prop_assert_eq!(parsed.ids(), ids.as_slice());
    }
}

#[test]
fn ref_display_fromstr_roundtrip_with_dotted_node() {
    let node = Atom::known("node@127.0.0.1");
    let reference = Ref::new(node.clone(), 7, &[42, 100]).expect("valid");
    let displayed = reference.to_string();
    assert_eq!(displayed, "#Ref<'node@127.0.0.1'.42.100>");
    let parsed: Ref = displayed.parse().expect("quoted node parses");
    assert_eq!(parsed.node(), &node);
    assert_eq!(parsed.ids(), &[42, 100]);
}

#[test]
fn ref_fromstr_rejects_more_than_max_id_words() {
    // Six id words exceed REF_MAX_IDS. The parser reads into a fixed-size
    // buffer, so the rejection happens at the word that breaks the bound
    // rather than after the whole list is collected.
    let err = "#Ref<n@h.1.2.3.4.5.6>"
        .parse::<Ref>()
        .expect_err("six id words must not parse");
    assert!(
        matches!(err, RefParseError::InvalidLen(_)),
        "expected InvalidLen, got {err:?}"
    );
}

#[test]
fn ref_fromstr_accepts_exactly_max_id_words() {
    let parsed: Ref = "#Ref<n@h.1.2.3.4.5>".parse().expect("five id words parse");
    assert_eq!(parsed.ids(), &[1, 2, 3, 4, 5]);
}

#[test]
fn ref_fromstr_rejects_non_numeric_id_word() {
    let err = "#Ref<n@h.1.x>"
        .parse::<Ref>()
        .expect_err("non-numeric id word must not parse");
    assert!(
        matches!(err, RefParseError::InvalidId(_)),
        "expected InvalidId, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// FunctionRef constructor-accessor round-trip
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn function_ref_roundtrip_proptest(
        module_name in arb_name_part(),
        fn_name in arb_name_part(),
        arity in any::<u8>(),
    ) {
        let module = ModuleRef::Erlang(module_name.parse().expect("valid atom"));
        let name: Atom = fn_name.parse().expect("valid atom");
        let fref = FunctionRef::new(module.clone(), name.clone(), arity);
        prop_assert_eq!(fref.module(), &module);
        prop_assert_eq!(fref.name(), &name);
        prop_assert_eq!(fref.arity(), arity);
    }
}

// ---------------------------------------------------------------------------
// TypeRef constructor-accessor round-trip
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn type_ref_roundtrip_proptest(
        module_name in arb_name_part(),
        type_name in arb_name_part(),
        arity in any::<u32>(),
    ) {
        let module = ModuleRef::Erlang(module_name.parse().expect("valid atom"));
        let name: Atom = type_name.parse().expect("valid atom");
        let tref = TypeRef::new(module.clone(), name.clone(), arity);
        prop_assert_eq!(tref.module(), &module);
        prop_assert_eq!(tref.name(), &name);
        prop_assert_eq!(tref.arity(), arity);
    }
}

// ---------------------------------------------------------------------------
// MonitorTarget constructor round-trip
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn monitor_target_roundtrip_proptest(
        id in any::<u32>(),
        serial in any::<u32>(),
        creation in arb_creation(),
        name in arb_name_part(),
    ) {
        // Pid variant: extract the pid back from the target.
        let node = Atom::known("test@host");
        let pid = Pid::new(node.clone(), id, serial, creation);
        let target_pid = MonitorTarget::Pid(pid.clone());
        prop_assert!(matches!(&target_pid, MonitorTarget::Pid(p) if p == &pid));

        // Name variant: extract the atom name back from the target.
        let atom: Atom = name.parse().expect("valid atom");
        let target_name = MonitorTarget::Name(atom.clone());
        prop_assert!(matches!(&target_name, MonitorTarget::Name(a) if a == &atom));
    }
}

/// U+FFFE and U+FFFF are valid `Atom` characters that Erlang source cannot
/// spell; `Display` still emits them, so `FromStr` must read them back.
#[test]
fn ref_display_round_trips_unicode_noncharacters() {
    for node in ["a\u{fffe}b@host", "\u{ffff}@host"] {
        let r = Ref::new(Atom::known(node), 0, &[1, 2]).expect("valid ref");
        let parsed: Ref = r.to_string().parse().expect("display output parses");
        assert_eq!(r, parsed);
    }
}
