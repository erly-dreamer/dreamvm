//! A fragment-backed binary decodes through the canonical document session
//! as the exact bytes the sender built, whether the session keeps the
//! source allocation (`RetainedBinary`) or copies it.

use core::convert::Infallible;
use dreamvm_nif::{
    Bytes, OwnedDecodeSession, OwnedTerm, OwnedTermDocumentCapacityRequest,
    OwnedTermDocumentProgress, OwnedTermDocumentSession, SelectedEncodeRecipe, SelectedNodeKind,
};
use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry};

fn owned_binary(bytes: Vec<u8>) -> OwnedTerm {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().expect("one test owner");
    let recipe = SelectedEncodeRecipe::try_from_owned(Bytes::from(bytes))
        .unwrap_or_else(|failure| panic!("binary recipe: {:?}", failure.rejection));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, incident) =
        dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(&lease, plan, |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .expect("binary builds off the VM");
    assert!(!incident);
    source
}

fn document_root_kind(source: OwnedTerm) -> (OwnedTerm, SelectedNodeKind) {
    let mut session = OwnedTermDocumentSession::new(source);
    loop {
        match session.resume(64) {
            OwnedTermDocumentProgress::Pending { session: next, .. } => session = next,
            OwnedTermDocumentProgress::Ready {
                source, document, ..
            } => {
                let kind = document.kind(document.root()).expect("root").clone();
                return (source, kind);
            }
            OwnedTermDocumentProgress::NeedCapacity {
                session: next,
                request: OwnedTermDocumentCapacityRequest::CursorWork(required),
                ..
            } => {
                session = next
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("cursor capacity"));
            }
            _ => panic!("document session must complete"),
        }
    }
}

#[test]
fn large_binary_is_retained_and_decodes_to_its_exact_bytes() {
    let expected: Vec<u8> = (0..=255).cycle().take(300).collect();
    let (source, kind) = document_root_kind(owned_binary(expected.clone()));
    assert!(
        matches!(kind, SelectedNodeKind::RetainedBinary(_)),
        "a fragment-backed binary keeps its source allocation: {kind:?}"
    );

    let (_source, decoded) = OwnedDecodeSession::<Bytes>::drive(source, 4)
        .unwrap_or_else(|(_, rejection)| panic!("decode rejected: {rejection:?}"));
    assert_eq!(decoded.into_vec(), expected);
}

#[test]
fn small_binary_decodes_to_its_exact_bytes() {
    let expected = b"hello".to_vec();
    let (_source, decoded) = OwnedDecodeSession::<Bytes>::drive(owned_binary(expected.clone()), 4)
        .unwrap_or_else(|(_, rejection)| panic!("decode rejected: {rejection:?}"));
    assert_eq!(decoded.into_vec(), expected);
}
