//! Borrowed copied-word observation over the original qualified graph.

use super::*;

impl RegionSetTermRef<'_> {
    /// Count logical BEAM words needed by a flat copy of this value.
    ///
    /// Shared child edges count repeatedly and literals remain included.
    /// HAMT containers use the current owner's canonical routes; this is not
    /// a census of RegionSet allocation bytes or unique live objects.
    ///
    /// # Errors
    /// Returns allocation refusal, count overflow or malformed source storage.
    #[doc(hidden)]
    pub fn flat_copy_words(&self) -> Result<u64, RegionSetTermProjectionRejection> {
        let source = SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        };
        count(&source).map_err(term_ref::map_live_semantic_rejection)
    }
}

fn container_words(
    source: &SocketMessageSource<'_>,
    object: SocketMessageObject<'_>,
    header: SemanticObjectHeader<'_>,
) -> Result<u64, PersistentMapRejection> {
    let words = match header {
        SemanticObjectHeader::Cons => Some(2),
        SemanticObjectHeader::Tuple { arity: 0 } => Some(0),
        SemanticObjectHeader::Tuple { arity } => (arity as u64).checked_add(1),
        SemanticObjectHeader::FunExternal { .. } => Some(2),
        SemanticObjectHeader::FunLocal { env_count, .. } => (env_count as u64).checked_add(2),
        SemanticObjectHeader::NativeRecord { field_count, .. } => {
            // erl_record.h: instance, definition tuple and field-order tuple.
            (field_count as u64)
                .checked_mul(3)
                .and_then(|words| words.checked_add(if field_count == 0 { 8 } else { 9 }))
        }
        SemanticObjectHeader::Map { pair_count, .. } if pair_count <= 32 => (pair_count as u64)
            .checked_mul(2)
            .and_then(|words| words.checked_add(if pair_count == 0 { 3 } else { 4 })),
        SemanticObjectHeader::Map { pair_count, .. } => {
            return match object {
                SocketMessageObject::Persistent(SocketPersistentObject::Map(store)) => {
                    store.flat_copy_hamt_words(std::iter::empty())
                }
                SocketMessageObject::Live(LiveSemanticObject::Resident(
                    LiveResidentSemanticObject::Descriptor(reference),
                )) if reference.kind == DescriptorRecordKind::HamtMap => {
                    let descriptor = source
                        .live
                        .owner
                        .project_hamt_descriptor(reference)
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    descriptor
                        .store
                        .flat_copy_hamt_words(descriptor.origins.entries().map(OtpHamtEntry::hash))
                }
                _ => {
                    // Large Flat descriptors and raw Fragment pair payloads
                    // have no cached routes. Reuse canonical key hashing over
                    // their original borrowed fields, as map iteration does.
                    let mut routes = Vec::new();
                    routes.try_reserve_exact(pair_count).map_err(|_| {
                        PersistentMapRejection::Storage {
                            stage: "copied map routes",
                        }
                    })?;
                    for key in 0..pair_count {
                        routes.push(canonical_map_field_hash(source, object, key)?);
                    }
                    crate::otp_hamt::flat_copy_container_words(routes.into_iter()).map_err(
                        |error| match error {
                            crate::otp_hamt::OtpHamtError::Semantic(never) => match never {},
                            crate::otp_hamt::OtpHamtError::Storage(stage) => {
                                PersistentMapRejection::Storage { stage }
                            }
                            _ => PersistentMapRejection::InvalidFragmentProjection,
                        },
                    )
                }
            };
        }
    };
    words.ok_or(PersistentMapRejection::CounterOverflow)
}

// Persistent object keys compare only their borrowed owner address and sealed
// fragment coordinates. Allocator accounting inside those owners cannot change
// their Eq/Hash identity during this lexical graph loan.
#[allow(clippy::mutable_key_type)]
pub(super) fn count(source: &SocketMessageSource<'_>) -> Result<u64, PersistentMapRejection> {
    struct Frame<Object> {
        object: Object,
        next: usize,
        fields: usize,
        words: u64,
    }
    let mut stack: Vec<Frame<SocketMessageObject<'_>>> = Vec::new();
    let mut completed = HashMap::new();
    let mut active = HashSet::new();
    let mut value = source.root_value()?;
    loop {
        let words = match value {
            SemanticValue::Scalar(scalar) => semantic_scalar_flat_copy_words(scalar)?,
            SemanticValue::Object(object) => {
                if let Some(words) = completed.get(&object) {
                    *words
                } else {
                    if active.contains(&object) {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                    let header = source.object_header(object)?;
                    let fields = header.value_count();
                    let words = container_words(source, object, header)?;
                    if fields == 0 {
                        words
                    } else {
                        stack
                            .try_reserve(1)
                            .map_err(|_| PersistentMapRejection::Storage {
                                stage: "copied-size traversal",
                            })?;
                        active
                            .try_reserve(1)
                            .map_err(|_| PersistentMapRejection::Storage {
                                stage: "copied-size active path",
                            })?;
                        active.insert(object);
                        stack.push(Frame {
                            object,
                            next: 1,
                            fields,
                            words,
                        });
                        value = source.object_field_value(object, 0)?;
                        continue;
                    }
                }
            }
        };
        let mut subtotal = words;
        loop {
            let Some(frame) = stack.last_mut() else {
                return Ok(subtotal);
            };
            frame.words = frame
                .words
                .checked_add(subtotal)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if frame.next < frame.fields {
                value = source.object_field_value(frame.object, frame.next)?;
                frame.next += 1;
                break;
            }
            let frame = stack.pop().expect("the completed frame is present");
            active.remove(&frame.object);
            completed
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "copied-size completed objects",
                })?;
            completed.insert(frame.object, frame.words);
            subtotal = frame.words;
        }
    }
}
