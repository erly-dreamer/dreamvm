//! Source laws for the feature-invariant host reference-minting boundary.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-host-runtime remains below <workspace>/crates")
        .to_path_buf()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn item_body<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing source marker {marker:?}"));
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("source marker {marker:?} has no body"));
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().copied().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("source marker {marker:?} is unbalanced"));
                if depth == 0 {
                    return &source[start..=open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("source marker {marker:?} has an unterminated body")
}

#[test]
fn make_ref_returns_the_canonical_identity_without_a_term_carrier() {
    let node = read(workspace_root().join("crates/dreamvm-host-runtime/src/node.rs"));
    let marker = "pub fn make_ref(&self) -> Result<DreamRef, ReferenceMintError>";
    assert_eq!(node.matches(marker).count(), 1);
    assert!(!node.contains("pub fn make_ref_owned"));

    let make_ref = item_body(&node, marker);
    assert_eq!(make_ref.matches("vm_ingress_is_closed()").count(), 1);
    assert_eq!(make_ref.matches("next_ref_counter()").count(), 1);
    assert_eq!(make_ref.matches("ref_counter_words(").count(), 1);
    assert_eq!(make_ref.matches(".vm_identity_domain()").count(), 1);
    assert_eq!(make_ref.matches(".mint_ref(").count(), 1);
    assert!(make_ref.contains("Ok(reference) => Ok(reference)"));

    let ingress = make_ref
        .find("vm_ingress_is_closed()")
        .expect("ingress check");
    let counter = make_ref.find("next_ref_counter()").expect("counter draw");
    let words = make_ref
        .find("ref_counter_words(counter)")
        .expect("reference words");
    let domain = make_ref
        .find(".vm_identity_domain()")
        .expect("identity domain");
    let mint = make_ref.find(".mint_ref(").expect("reference mint");
    let returned = make_ref
        .find("Ok(reference) => Ok(reference)")
        .expect("direct identity return");
    assert!(ingress < counter);
    assert!(counter < words);
    assert!(words < domain);
    assert!(domain < mint);
    assert!(mint < returned);

    assert!(make_ref.contains(
        "Err(dreamvm_term::VmIdentityError::Terminal) => Err(ReferenceMintError::VmStopped)"
    ));
    assert!(
        make_ref.contains("Err(error) => panic!(\"canonical fresh reference rejected: {error}\")")
    );
    assert!(!make_ref.contains("map_err(|_|"));

    for forbidden in [
        "OwnedTerm",
        "OffHeapTerm",
        "Term::",
        "from_raw",
        "into_raw",
        "detach(",
        "encode_to_term",
        "encode_owned_to_term",
        "scheduler",
        "lease",
    ] {
        assert!(
            !make_ref.contains(forbidden),
            "make_ref must not use {forbidden:?}"
        );
    }
}

#[test]
fn make_ref_is_not_split_by_heap_feature() {
    let node = read(workspace_root().join("crates/dreamvm-host-runtime/src/node.rs"));
    let intern_marker = "pub fn intern_atom(&self, name: &str) -> Result<Atom, AtomInternError>";
    let intern_start = node.find(intern_marker).expect("intern_atom signature");
    let intern_end = intern_start + item_body(&node, intern_marker).len();
    let marker = "pub fn make_ref(&self) -> Result<DreamRef, ReferenceMintError>";
    let make_ref_start = node.find(marker).expect("make_ref signature");
    let make_ref_end = make_ref_start + item_body(&node, marker).len();
    let feature_invariant_boundary = &node[intern_end..make_ref_end];
    assert!(
        feature_invariant_boundary.contains("/// Mint a fresh BEAM reference owned by this VM.")
    );
    assert!(!feature_invariant_boundary.contains("#[cfg("));
    assert!(!feature_invariant_boundary.contains("term-heap-kernel-migration"));
}

#[test]
fn behavioral_evidence_uses_typed_reference_delivery() {
    let tests = read(workspace_root().join("crates/dreamvm-host-runtime/tests/owned_term_send.rs"));
    let make_ref = item_body(
        &tests,
        "async fn make_ref_is_unique_vm_owned_encodable_and_terminal_aware()",
    );
    assert!(make_ref.contains("node.send(&process, first.clone())"));
    assert!(make_ref.contains("process\n        .send_blocking(second.clone())"));
    assert_eq!(make_ref.matches("decode::<DreamRef>()").count(), 2);
    assert!(make_ref.contains("assert!(first.is_internal())"));
    assert!(make_ref.contains("assert!(second.is_internal())"));
    assert!(make_ref.contains("Err(ReferenceMintError::VmStopped)"));

    let foreign = item_body(
        &tests,
        "async fn cross_vm_send_admits_portable_values_and_rejects_local_authority()",
    );
    assert_eq!(
        foreign
            .matches("node_b.send(&receiver_b, local_reference")
            .count(),
        2
    );
    assert_eq!(
        foreign
            .matches("TermTransferError::NonPortableSource")
            .count(),
        2
    );

    let distributed = item_body(
        &tests,
        "async fn distributed_source_identity_externalizes_once_and_external_stays_external()",
    );
    assert!(distributed.contains("node_b\n        .send(&receiver_b, internal)"));
    assert!(distributed.contains("node_b\n        .send(&receiver_b, external)"));
    assert_eq!(distributed.matches("assert!(!").count(), 2);
}
