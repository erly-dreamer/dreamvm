//! Source-qualified sharing-preserving size of one persistent literal area.

use super::*;

#[derive(Clone, Copy)]
enum Visit {
    Active,
    Complete,
}

enum Work<'root> {
    Root(&'root PersistentRoot),
    Object(&'root PersistentRoot, ResolvedFragmentRoot),
    Complete(UniqueFragmentIdentity, ResolvedFragmentRoot),
}

/// Include the actual enclosing key/value pair and each original boxed locus
/// once. In particular, a scalar projection must not erase a binary or numeric
/// object's identity before the sharing decision.
///
/// Maps and native record definitions currently lack a qualified unique census
/// of their implicit containers. They return no complete quantity, never a
/// partial size that can admit space.
pub(in crate::execution_word) fn persistent_literal_area_words(
    key: &PersistentRoot,
    value: &PersistentRoot,
) -> Result<Option<u64>, PersistentMapRejection> {
    let mut words = 3_u64;
    let mut pending = Vec::new();
    pending
        .try_reserve_exact(2)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "persistent literal size roots",
        })?;
    pending.extend([Work::Root(value), Work::Root(key)]);
    let mut visits = HashMap::new();
    while let Some(work) = pending.pop() {
        let (root, resolved) = match work {
            Work::Complete(identity, resolved) => {
                *visits
                    .get_mut(&(identity, resolved))
                    .expect("the original active object is present") = Visit::Complete;
                continue;
            }
            Work::Root(root) => match root.project()? {
                PersistentRootProjection::Inline(_) => continue,
                PersistentRootProjection::NestedMap => return Ok(None),
                PersistentRootProjection::Fragment { resolved, .. } => (root, resolved),
            },
            Work::Object(root, resolved) => (root, resolved),
        };
        let identity = root
            .fragment_storage_identity()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        match visits.get(&(identity, resolved)) {
            Some(Visit::Complete) => continue,
            Some(Visit::Active) => return Err(PersistentMapRejection::CyclicFragmentGraph),
            None => {}
        }
        if matches!(
            resolved.shape(),
            FragmentObjectShape::FlatMap
                | FragmentObjectShape::HamtMap
                | FragmentObjectShape::NativeRecord
        ) {
            return Ok(None);
        }
        let source = PersistentRootSemanticSource::new(root)?;
        let value = source.fragment_value(resolved)?;
        let (own_words, fields) = match value {
            SemanticValue::Scalar(scalar) => (semantic_scalar_flat_copy_words(scalar)?, 0),
            SemanticValue::Object(_) => {
                let header = source.fragment_header(resolved)?;
                (
                    semantic_container_copy_words(header)?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                    header.value_count(),
                )
            }
        };
        words = words
            .checked_add(own_words)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        visits
            .try_reserve(1)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "persistent literal size identities",
            })?;
        visits.insert((identity, resolved), Visit::Active);
        pending
            .try_reserve(
                fields
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "persistent literal size children",
            })?;
        pending.push(Work::Complete(identity, resolved));
        let backing = source.backing()?;
        for index in (0..fields).rev() {
            let field = if resolved.shape() == FragmentObjectShape::NativeRecord {
                backing
                    .native_record_projection(resolved)?
                    .value(index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            } else {
                *backing
                    .object_fields(resolved)?
                    .get(index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            };
            match field.decode()? {
                DecodedFragmentStorageWord::Local(reference) => {
                    pending.push(Work::Object(root, backing.resolve_reference(reference)?));
                }
                DecodedFragmentStorageWord::Small(_)
                | DecodedFragmentStorageWord::Atom(_)
                | DecodedFragmentStorageWord::Nil => {}
                DecodedFragmentStorageWord::Header(_) => {
                    return Err(PersistentMapRejection::InvalidFragmentWord);
                }
            }
        }
    }
    Ok(Some(words))
}
