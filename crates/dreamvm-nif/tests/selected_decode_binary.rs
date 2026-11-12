//! A fragment-backed binary decodes through the canonical document session
//! as the exact bytes the sender built, whether the session keeps the
//! source allocation (`RetainedBinary`) or copies it.

use core::convert::Infallible;
use dreamvm_nif::{
    Bytes, Decode, Encode, EncodeRecipe, NodeKind, OwnedDecodeCapacityRequest, OwnedDecodeProgress,
    OwnedDecodeSession, OwnedTerm, OwnedTermDocumentCapacityRequest, OwnedTermDocumentProgress,
    OwnedTermDocumentSession,
};
use dreamvm_term::{
    OwnedBitstringBytes, PreparedResidentBinaryMatchSource, PreparedResidentBinaryMatchValue,
    PreparedTermBuildPlan, VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
};

fn owned_plan(plan: PreparedTermBuildPlan) -> OwnedTerm {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().expect("one test owner");
    let (source, incident) =
        dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(&lease, plan, |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .expect("binary builds off the VM");
    assert!(!incident);
    source
}

fn owned_value<T: Encode + Send + 'static>(value: T) -> OwnedTerm {
    let recipe = EncodeRecipe::try_from_owned(value)
        .unwrap_or_else(|failure| panic!("binary recipe: {:?}", failure.rejection));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    owned_plan(plan)
}

fn owned_binary(bytes: Vec<u8>) -> OwnedTerm {
    owned_value(Bytes::from(bytes))
}

fn decode_with_slices<T: Decode>(source: OwnedTerm, budget: usize) -> (OwnedTerm, T, usize) {
    let mut session = OwnedDecodeSession::<T>::new(source);
    let mut slices = 0;
    for _ in 0..100_000 {
        match session.resume(budget) {
            OwnedDecodeProgress::Pending {
                session: next,
                work_charged,
            } => {
                assert!(work_charged <= budget);
                slices += 1;
                session = next;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: next,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                work_charged,
            } => {
                assert!(work_charged <= budget);
                session = next
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("binary cursor capacity"));
            }
            OwnedDecodeProgress::Ready {
                source,
                value,
                work_charged,
            } => {
                assert!(work_charged <= budget);
                return (source, value, slices + 1);
            }
            OwnedDecodeProgress::NeedCapacity { .. } => panic!("binary output allocation refused"),
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("binary decode failed: {rejection:?}")
            }
        }
    }
    panic!("binary decoder does not make bounded progress");
}

fn document_root_kind(source: OwnedTerm) -> (OwnedTerm, NodeKind) {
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
        matches!(kind, NodeKind::RetainedBinary(_)),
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

#[test]
fn aligned_large_binary_finishes_in_one_bounded_decode_slice() {
    let expected: Vec<u8> = (0..=255).cycle().take(64 * 1024).collect();
    let (source, decoded, slices) =
        decode_with_slices::<Bytes>(owned_binary(expected.clone()), 256);
    assert_eq!(decoded.into_vec(), expected);
    assert_eq!(slices, 1, "an aligned binary must use bounded bulk copying");
    let (_, decoded) = OwnedDecodeSession::<Bytes>::drive(source, 3)
        .unwrap_or_else(|(_, failure)| panic!("retained original source: {failure:?}"));
    assert_eq!(decoded.into_vec(), expected);
}

#[test]
fn peeked_optional_binary_bulk_copy_preserves_its_tuple_sibling() {
    let expected: Vec<u8> = (0..=255).cycle().take(64 * 1024).collect();
    let source = owned_value((Some(Bytes::from(expected.clone())), 17_i64));
    let (_, (decoded, sibling), slices) = decode_with_slices::<(Option<Bytes>, i64)>(source, 256);
    assert_eq!(decoded.unwrap().into_vec(), expected);
    assert_eq!(sibling, 17);
    let control = owned_value((Some(Bytes::from(Vec::new())), 17_i64));
    let (_, (empty, control_sibling), control_slices) =
        decode_with_slices::<(Option<Bytes>, i64)>(control, 256);
    assert!(empty.unwrap().into_vec().is_empty());
    assert_eq!(control_sibling, 17);
    assert_eq!(
        slices, control_slices,
        "binary size must not add parent traversal yields"
    );
}

#[test]
fn binary_decode_respects_tiny_work_budgets() {
    let expected: Vec<u8> = (0..=255).cycle().take(64 * 1024).collect();
    for budget in [1, 3, 64, usize::MAX] {
        let (_, decoded, _) = decode_with_slices::<Bytes>(owned_binary(expected.clone()), budget);
        assert_eq!(decoded.into_vec(), expected);
    }
}

#[test]
fn optional_binary_lookahead_keeps_one_bounded_bulk_slice() {
    let expected = vec![0x5a; 64 * 1024];
    let source = owned_value(Some(Bytes::from(expected.clone())));
    let (_, decoded, slices) = decode_with_slices::<Option<Bytes>>(source, 256);
    assert_eq!(decoded.unwrap().into_vec(), expected);
    assert_eq!(slices, 1);
}

#[test]
fn string_decode_keeps_utf8_validation_across_copy_blocks() {
    let expected = "ab\u{20ac}\u{1f600}".repeat(8193);
    let (_, decoded, _) = decode_with_slices::<String>(owned_value(expected.clone()), 3);
    assert_eq!(decoded, expected);
    let invalid = vec![0xf0, 0x28, 0x8c, 0xbc];
    let (source, error) = OwnedDecodeSession::<String>::drive(owned_binary(invalid.clone()), 1)
        .err()
        .expect("invalid UTF-8 must reject");
    let dreamvm_nif::OwnedDecodeRejection::Typed(error) = error else {
        panic!("invalid UTF-8 preserves the original typed error");
    };
    assert_eq!(
        error.to_string(),
        "expected UTF-8 binary, observed non-UTF-8 binary"
    );
    let (_, bytes) = OwnedDecodeSession::<Bytes>::drive(source, 1)
        .unwrap_or_else(|(_, error)| panic!("recover invalid text as bytes: {error:?}"));
    assert_eq!(bytes.into_vec(), invalid);
}

#[test]
fn unaligned_large_binary_uses_checked_chunk_fallback() {
    let size = 64 * 1024;
    let backing: Vec<u8> = (0..=255).cycle().take(size + 1).collect();
    let expected = backing
        .windows(2)
        .map(|pair| (pair[0] << 3) | (pair[1] >> 5))
        .collect::<Vec<_>>();
    let binary = PreparedResidentBinaryMatchSource::try_from_iovec_copied_bytes(backing).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let window = builder.binary_match_value(
            &binary,
            &PreparedResidentBinaryMatchValue::Binary {
                bit_start: 3,
                bit_len: (size as u64) * 8,
            },
        )?;
        builder.select_result(window)
    })
    .unwrap();
    let (_, decoded, slices) = decode_with_slices::<Bytes>(owned_plan(plan), 256);
    assert_eq!(decoded.into_vec(), expected);
    assert!(
        slices > 1,
        "unaligned input must decline before range normalization"
    );
}

#[test]
fn partial_bitstring_rejection_preserves_original_source() {
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let bits =
            builder.bitstring(OwnedBitstringBytes::try_from_vec(vec![0b1010_1000], 5).unwrap())?;
        builder.select_result(bits)
    })
    .unwrap();
    let (source, error) = OwnedDecodeSession::<Bytes>::drive(owned_plan(plan), 4)
        .err()
        .expect("partial byte must reject");
    let dreamvm_nif::OwnedDecodeRejection::Typed(error) = error else {
        panic!("partial byte preserves the original typed error");
    };
    assert_eq!(
        error.to_string(),
        "expected whole-byte binary, observed bitstring"
    );
    let (_, kind) = document_root_kind(source);
    match kind {
        NodeKind::Binary { bit_len, .. } => assert_eq!(bit_len, 5),
        NodeKind::RetainedBinary(range) => assert_eq!(range.bit_len(), 5),
        _ => panic!("the rejected source remains the original partial bitstring"),
    }
}
