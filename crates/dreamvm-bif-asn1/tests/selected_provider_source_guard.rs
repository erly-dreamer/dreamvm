//! Source-level capability guard for the selected ASN.1 provider boundary.

fn migration_feature(manifest: &str) -> &str {
    manifest
        .split("term-heap-kernel-migration = [")
        .nth(1)
        .and_then(|tail| tail.split(']').next())
        .expect("ASN.1 provider declares the migration feature")
}

#[test]
fn selected_asn1_forwards_only_scoped_term_dependencies() {
    let feature = migration_feature(include_str!("../Cargo.toml"));
    for dependency in ["dreamvm-bif-traits", "dreamvm-error", "dreamvm-term"] {
        assert!(
            feature.contains(&format!("{dependency}/term-heap-kernel-migration")),
            "selected ASN.1 omits {dependency} feature forwarding"
        );
    }
}

#[test]
fn selected_asn1_hides_the_legacy_dispatch_table() {
    let library = include_str!("../src/lib.rs");
    let selector = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    for legacy in ["mod dispatch;", "pub use dispatch::{BIF_REGISTRY"] {
        let offset = library
            .find(legacy)
            .expect("legacy declaration remains present");
        assert!(
            library[..offset].ends_with(&format!("{selector}\n")),
            "selected ASN.1 exposes legacy dispatch through {legacy}"
        );
    }
}

#[test]
fn selected_asn1_bodies_use_the_canonical_lexical_inventory() {
    let ber = include_str!("../src/ber.rs");
    let per = include_str!("../src/per.rs");
    let sources = format!("{ber}\n{per}");

    for body in [
        "pub fn decode_ber_tlv_selected<'call>(",
        "pub fn encode_ber_tlv_selected<'call>(",
        "pub fn encode_per_complete_selected<'call>(",
    ] {
        let offset = sources
            .find(body)
            .unwrap_or_else(|| panic!("missing selected body: {body}"));
        let signature = &sources[offset..sources.len().min(offset + 240)];
        assert!(signature.contains("call: &mut NativeCall<'call>"));
        assert!(signature.contains("args: BifArgs<'call>"));
    }
    for retired in ["ResidentOps", "OffHeapTerm", "YieldingBifContinuation"] {
        assert!(
            !sources.contains(retired),
            "selected ASN.1 revives retired authority: {retired}"
        );
    }
}

#[test]
fn selected_walks_are_cap_free_and_non_escaping() {
    let iolist = include_str!("../src/iolist.rs");
    let ber = include_str!("../src/ber.rs");
    let document = include_str!("../src/ber_document.rs");
    let traits = include_str!("../../dreamvm-bif-traits/src/selected.rs");
    let storage = include_str!("../../dreamvm-term/src/execution_word/region_set/storage.rs");

    assert!(iolist.contains(".walk_selected(|event|"));
    assert!(iolist.contains(".visit_list(usize::MAX"));
    assert!(ber.contains(".walk_selected(|event|"));
    for retired_cap in [
        "SELECTED_IOLIST_NESTING_LIMIT",
        "SELECTED_BER_NESTING_LIMIT",
        "TERM_REF_LIST_ELEMENT_LIMIT",
    ] {
        assert!(!iolist.contains(retired_cap));
        assert!(!ber.contains(retired_cap));
        assert!(!document.contains(retired_cap));
    }
    assert!(document.contains("const MAX_DEPTH: usize = 511;"));
    assert!(document.contains("reason: BerFailureReason::Unknown"));
    assert!(traits.contains("impl for<'child> FnMut(TermRefListItem<'child>) -> bool"));
    assert!(storage.contains("impl for<'child> FnMut(RegionSetListItem<'child>) -> bool"));
    assert!(traits.contains("impl for<'child> FnMut(TermRefWalkEvent<'child>)"));
    assert!(storage.contains("impl for<'child> FnMut(RegionSetTermWalkEvent<'child>)"));
    for forbidden in ["pub fn raw", "pub fn word", "pub fn owner"] {
        assert!(
            !traits.contains(forbidden),
            "TermRef list visitor exposes forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn malformed_ber_retains_only_term_free_scalar_failure_state() {
    let ber = include_str!("../src/ber.rs");
    assert!(ber.contains("struct BerDecodeFailureRecipe(BerDecodeFailure);"));
    assert!(ber.contains("TrapCompletion::Resume(Box::new(BerDecodeFailureRecipe(failure)))"));
    assert!(ber.contains("context.raise_term(Class::Exit"));
    assert!(!ber.contains("BerDecodeFailureRecipe(Term"));
    assert!(!ber.contains("BerDecodeFailureRecipe(OffHeapTerm"));
}
