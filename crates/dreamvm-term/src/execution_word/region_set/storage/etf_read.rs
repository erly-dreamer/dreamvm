//! Inert source coordinates for the fenced ETF consumer.
//!
//! A resident word anchors each source coordinate under the original owner.

#![forbid(unsafe_code)]

use super::*;
use crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection;
use crate::execution_word::structural_fragment::FragmentNumericProjection;
use crate::execution_word::{ExecutionPrimaryTag, TAG_MASK};

/// Inert progress anchored in the original fenced process heap.
///
/// This retains no backing, map, root slot or borrow. Projection requires a
/// fresh reader under that heap's qualified yielding-holder claim.
#[doc(hidden)]
pub struct RegionSetEtfEncodeValue {
    word: ExecutionWord,
}

/// Combined term classification and immediate/header projection for one fenced
/// ETF encode step, decoded once per source word.
#[doc(hidden)]
pub enum RegionSetEtfEncodeStep {
    Small(i64),
    BigInt {
        sign: FragmentBigIntSign,
        limb_count: usize,
    },
    Float(f64),
    Atom(Atom),
    Identity(RegionSetEtfEncodeIdentity),
    Tuple {
        arity: usize,
    },
    Nil,
    ListCell,
    Map {
        pairs: usize,
    },
    Binary {
        bit_len: u64,
    },
    Function,
    NativeRecord {
        fields: usize,
    },
    Resource,
}

/// Compact scalar or structural projection for a synchronous serializer.
///
/// Binary payload validation stays with the byte-slice read. Unsupported
/// families retain their ordinary semantic encoder. Atoms borrow their
/// canonical registry identity under the original reader.
#[doc(hidden)]
pub enum RegionSetTermReadStep<'loan> {
    /// Canonical immediate integer.
    Small(i64),
    /// Validated finite float.
    Float(f64),
    /// Borrowed canonical atom identity.
    Atom(&'loan Atom),
    /// Boxed integer whose magnitude uses the limb reader.
    BigInt,
    /// Tuple with its checked header arity.
    Tuple {
        /// Number of fields.
        arity: usize,
    },
    /// One-element tuple with its child projected under the same checked header.
    UnaryTuple(RegionSetEtfEncodeValue),
    /// Canonical empty list.
    Nil,
    /// Qualified cons cell.
    ListCell,
    /// Flat map with its checked head size.
    FlatMap {
        /// Number of associations.
        pairs: usize,
    },
    /// Binary family whose payload is checked by the byte reader.
    Binary,
    /// Valid source requiring the ordinary semantic encoder.
    Other,
}

/// Canonical identity shells copied by the ETF reader, with the existing
/// deferred MagicRef recovery payload retained until output publication.
#[doc(hidden)]
pub enum RegionSetEtfEncodeIdentity {
    /// Ordinary reference identity.
    Reference(crate::Ref),
    /// Same-VM reference with deferred recovery publication.
    MagicReference {
        /// Reference written on the wire.
        reference: crate::Ref,
        /// Exact independently owned recovery payload.
        payload: crate::MagicPayload,
    },
    /// Port identity.
    Port(crate::Port),
    /// Process identity.
    Pid(crate::Pid),
}

impl RegionSetEtfEncodeValue {
    pub(super) fn resident(word: ExecutionWord) -> Self {
        Self { word }
    }

    /// Copy the inert source coordinate.
    ///
    /// # Errors
    /// This operation does not allocate.
    pub fn try_clone(&self) -> Result<Self, RegionSetTermProjectionRejection> {
        Ok(Self { word: self.word })
    }

    /// Hash a potentially shared storage identity for a fenced read cache.
    ///
    /// Immediate values return `None`. Collisions require exact coordinate
    /// comparison under the original reader. This grants no access, retention
    /// or validity proof; the reader still qualifies uncached coordinates.
    #[doc(hidden)]
    #[inline]
    pub fn storage_identity_hash(&self) -> Option<usize> {
        let raw = self.word.raw();
        let tag = raw & TAG_MASK;
        if tag != ExecutionPrimaryTag::DirectBoxed.bits()
            && tag != ExecutionPrimaryTag::DirectCons.bits()
            && tag != ExecutionPrimaryTag::ExternalBoxed.bits()
            && tag != ExecutionPrimaryTag::ExternalCons.bits()
        {
            return None;
        }
        Some(((raw ^ (raw >> 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize)
    }
}

/// Allocation-free physical enumeration progress for one fenced map.
///
/// This owns no provider. Every step rejoins the original map coordinate
/// under a fresh qualified reader, without replaying preceding entries.
#[doc(hidden)]
pub struct RegionSetEtfEncodeMapCursor {
    phase: MapPhase,
    entered_internal_bitmaps: usize,
    direct_hamt: Option<DirectHamtPairCursor>,
    bound_public_map: Option<(ExecutionWord, PublicationTargetReceipt)>,
}

#[derive(Clone, Copy)]
enum MapPhase {
    Initial,
    Indexed(usize),
    DirectHamt,
    Complete,
}

impl Default for RegionSetEtfEncodeMapCursor {
    fn default() -> Self {
        Self {
            phase: MapPhase::Initial,
            entered_internal_bitmaps: 0,
            direct_hamt: None,
            bound_public_map: None,
        }
    }
}

impl RegionSetEtfEncodeMapCursor {
    fn bind_public_map(
        &mut self,
        word: ExecutionWord,
        marker: &PublicationTargetMarker,
    ) -> Result<(), RegionSetTermProjectionRejection> {
        match &self.bound_public_map {
            Some((bound, publication)) if *bound == word && publication.matches_marker(marker) => {
                Ok(())
            }
            None if matches!(self.phase, MapPhase::Initial) => {
                self.bound_public_map = Some((word, marker.pin_receipt()));
                Ok(())
            }
            _ => Err(invalid()),
        }
    }

    /// Consume actual internal bitmap descents selected by the preceding step.
    /// Provider heads and collisions are never debits.
    #[doc(hidden)]
    pub fn take_internal_bitmap_work(&mut self) -> usize {
        std::mem::take(&mut self.entered_internal_bitmaps)
    }
}

enum EncodeRead<'a> {
    Resident(RegionSetTermRef<'a>),
}

impl EncodeRead<'_> {
    fn with_scalar<R>(
        &self,
        read: impl FnOnce(SemanticScalar<'_>) -> Result<R, RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => {
                let source = term
                    .semantic_source()
                    .map_err(term_ref::map_live_semantic_rejection)?;
                let SemanticValue::Scalar(scalar) = source
                    .root_value()
                    .map_err(term_ref::map_live_semantic_rejection)?
                else {
                    return Err(invalid());
                };
                read(scalar)
            }
        }
    }

    fn with_exact_source<R>(
        &self,
        read: impl FnOnce(
            &exact_equality::ExactSource<'_>,
        ) -> Result<R, RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => {
                let source = SocketMessageSource {
                    live: term
                        .semantic_source()
                        .map_err(term_ref::map_live_semantic_rejection)?,
                };
                read(&exact_equality::ExactSource::Resident(&source))
            }
        }
    }
}

fn invalid() -> RegionSetTermProjectionRejection {
    RegionSetTermProjectionRejection::OwnerStorageMalformed
}

impl RegionSetTermReadLoan<'_> {
    /// Compare inert coordinates captured under this same synchronous reader.
    ///
    /// This is physical word identity, not semantic equality. Neither value
    /// may come from a different heap or survive the reader's original fence.
    #[doc(hidden)]
    #[inline]
    pub fn etf_encode_same_word(
        &self,
        left: &RegionSetEtfEncodeValue,
        right: &RegionSetEtfEncodeValue,
    ) -> bool {
        left.word == right.word
    }

    /// Project a compact scalar or shape under this immutable source.
    ///
    /// Binary bytes and bignum limbs keep their own payload validation before
    /// use. Identities, resources and non-Flat maps return `Other`.
    ///
    /// # Errors
    /// Rejects malformed coordinates, headers, floats or canonical immediates.
    #[doc(hidden)]
    pub fn read_step(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<RegionSetTermReadStep<'_>, RegionSetTermProjectionRejection> {
        use RegionSetTermReadStep as Step;
        let decoded = value.word.decode().map_err(|_| invalid())?;
        let source = self.source_for(decoded).map_err(|_| invalid())?;
        if let Some(source) = source {
            source.ensure_domain_live().map_err(|_| invalid())?;
        }
        match decoded {
            DecodedExecutionWord::Small(small) => {
                self.owner
                    .validate_decoded_owner_term_in_source(decoded, source)
                    .map_err(|_| invalid())?;
                Ok(Step::Small(small))
            }
            DecodedExecutionWord::Atom(index) => {
                self.owner
                    .validate_decoded_owner_term_in_source(decoded, source)
                    .map_err(|_| invalid())?;
                let atom = crate::atom_registry::resolve(index).ok_or_else(invalid)?;
                Ok(Step::Atom(atom.atom_index().atom()))
            }
            DecodedExecutionWord::Nil | DecodedExecutionWord::EmptyTuple => {
                self.owner
                    .validate_decoded_owner_term_in_source(decoded, source)
                    .map_err(|_| invalid())?;
                Ok(if matches!(decoded, DecodedExecutionWord::Nil) {
                    Step::Nil
                } else {
                    Step::Tuple { arity: 0 }
                })
            }
            DecodedExecutionWord::Direct(reference) => {
                let source = source.ok_or_else(invalid)?;
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                if kind == DirectKind::Cons {
                    return Ok(Step::ListCell);
                }
                let header = LiveRegionSemanticSource::direct_header(source, space, start)
                    .map_err(|_| invalid())?;
                match header.kind() {
                    ObjectKind::Tuple if header.payload_words() == 1 => {
                        let child = source
                            .word(space, start + 1)
                            .map_err(|_| invalid())?
                            .decode_execution()
                            .map_err(|_| invalid())?;
                        Ok(Step::UnaryTuple(RegionSetEtfEncodeValue::resident(child)))
                    }
                    ObjectKind::Tuple => Ok(Step::Tuple {
                        arity: usize::try_from(header.payload_words()).map_err(|_| invalid())?,
                    }),
                    ObjectKind::Float => Ok(Step::Float(f64::from_bits(
                        source
                            .direct_float_bits(space, start, header)
                            .map_err(|_| invalid())?,
                    ))),
                    ObjectKind::BigInt => Ok(Step::BigInt),
                    ObjectKind::Binary | ObjectKind::BitBinary => Ok(Step::Binary),
                    ObjectKind::FlatMap => {
                        let view = DirectMapAllocationView::at(source, space, start)
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?;
                        let DirectMapAllocationKind::FlatMap { pair_count } = view.kind() else {
                            return Err(invalid());
                        };
                        Ok(Step::FlatMap { pairs: pair_count })
                    }
                    _ => Ok(Step::Other),
                }
            }
            DecodedExecutionWord::External(reference) => {
                let source = source.ok_or_else(invalid)?;
                let Some(view) = term_ref::literal_area_object_view(
                    self.owner,
                    source,
                    reference,
                    reference.kind(),
                )?
                else {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| invalid())?;
                    return Ok(Step::Other);
                };
                match view.shape() {
                    FragmentObjectShape::Tuple if view.words().len() == 2 => {
                        let child = view
                            .execution_value(view.words()[1], RelocationWordLocation::Root(0))
                            .map_err(|_| invalid())?;
                        Ok(Step::UnaryTuple(RegionSetEtfEncodeValue::resident(child)))
                    }
                    FragmentObjectShape::Tuple => Ok(Step::Tuple {
                        arity: view.words().len() - 1,
                    }),
                    FragmentObjectShape::Cons => Ok(Step::ListCell),
                    FragmentObjectShape::BigInt => Ok(Step::BigInt),
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                        Ok(Step::Binary)
                    }
                    FragmentObjectShape::Float => {
                        let FragmentNumericProjection::FloatBits(bits) = view
                            .area()
                            .fragment_storage()
                            .numeric_projection(view.root())
                            .map_err(|_| invalid())?
                        else {
                            return Err(invalid());
                        };
                        Ok(Step::Float(f64::from_bits(bits)))
                    }
                    FragmentObjectShape::FlatMap => {
                        let pairs = view.words().len().checked_sub(3).ok_or_else(invalid)?;
                        if view.words()[1].scalar_payload_bits() != pairs as u64 {
                            return Err(invalid());
                        }
                        Ok(Step::FlatMap { pairs })
                    }
                    _ => Ok(Step::Other),
                }
            }
            DecodedExecutionWord::LocalPid { .. } => {
                self.owner
                    .validate_decoded_owner_term_in_source(decoded, source)
                    .map_err(|_| invalid())?;
                Ok(Step::Other)
            }
            DecodedExecutionWord::NonValue => Err(invalid()),
        }
    }

    /// Read the original VM identity domain for local encoding options.
    ///
    /// # Errors
    /// Rejects a terminal source domain or malformed owner storage.
    #[doc(hidden)]
    pub fn etf_encode_identity_domain(
        &self,
    ) -> Result<VmIdentityDomain, RegionSetTermProjectionRejection> {
        if let Some(source) = self.source.get() {
            source.ensure_domain_live().map_err(|_| invalid())?;
            return source
                .marker()
                .current_encode_identity_domain()
                .map_err(|_| invalid());
        }
        let source =
            LiveB5Source::open_detach_in(self.owner, self.qualified_core).map_err(|_| invalid())?;
        source
            .marker()
            .current_encode_identity_domain()
            .map_err(|_| invalid())
    }

    /// Copy serialization-complete callable metadata without its environment.
    ///
    /// # Errors
    /// Rejects malformed coordinates or callable metadata.
    #[doc(hidden)]
    pub fn etf_encode_fun_header(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<crate::OwnedTermFunHeader>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                Ok(term
                    .fun_metadata()?
                    .map(|metadata| crate::OwnedTermFunHeader {
                        kind: metadata.kind(),
                        module: metadata.module().atom().clone(),
                        function: metadata.function().atom().clone(),
                        arity: metadata.arity(),
                        fun_label: metadata.fun_label(),
                        index: metadata.index(),
                        old_index: metadata.old_index(),
                        old_uniq: metadata.old_uniq(),
                        new_uniq: metadata.new_uniq().copied(),
                        creator: metadata.creator().cloned(),
                        env_len: metadata.environment_len(),
                    }))
            }
        })
    }

    /// Copy definition-order record metadata without retaining its value graph.
    ///
    /// # Errors
    /// Rejects malformed coordinates or fallible field-name storage.
    #[doc(hidden)]
    pub fn etf_encode_record_header(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<crate::OwnedTermNativeRecordHeader>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => term
                .with_native_record(|record| {
                    let mut fields = Vec::new();
                    fields
                        .try_reserve_exact(record.field_count())
                        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                    for index in 0..record.field_count() {
                        fields.push(record.field_name(index).ok_or_else(invalid)?.clone());
                    }
                    Ok(crate::OwnedTermNativeRecordHeader {
                        module: record.module().clone(),
                        name: record.name().clone(),
                        is_exported: record.is_exported(),
                        field_names: fields.into_boxed_slice(),
                    })
                })?
                .transpose(),
        })
    }

    /// Copy the original canonical identity shell without detaching its graph.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed identity storage.
    #[doc(hidden)]
    pub fn etf_encode_identity(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<RegionSetEtfEncodeIdentity>, RegionSetTermProjectionRejection> {
        use RegionSetEtfEncodeIdentity as Identity;
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                if let Some(reference) = term.with_ordinary_ref(Clone::clone)? {
                    return Ok(Some(Identity::Reference(reference)));
                }
                if let Some((reference, payload)) =
                    term.with_magic_ref(|reference, payload| (reference.clone(), payload.clone()))?
                {
                    return Ok(Some(Identity::MagicReference { reference, payload }));
                }
                if let Some(port) = term.as_port()? {
                    return Ok(Some(Identity::Port(port)));
                }
                Ok(term.with_pid(Clone::clone)?.map(Identity::Pid))
            }
        })
    }

    /// Retain a scattered payload's immutable backing before releasing raw
    /// encode coordinates. Its exact resource and source geometry survive
    /// ordinary moving result installation.
    ///
    /// # Errors
    /// Rejects invalid coordinates, malformed binary storage or allocation
    /// refusal while normalizing a bounded inline source.
    #[doc(hidden)]
    pub fn etf_encode_binary_range(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<RetainedBinaryRange>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| {
            let range = match read {
                EncodeRead::Resident(term) => {
                    let Some(source) = term.prepare_binary_match_source()? else {
                        return Ok(None);
                    };
                    RetainedBinaryRange::from_source(RetainedBinaryRangeOrigin::Source, source)
                }
            }
            .map_err(|error| match error {
                RegionSetTermBuildRejection::Allocation => {
                    RegionSetTermProjectionRejection::Allocation
                }
                _ => invalid(),
            })?;
            Ok(Some(range))
        })
    }

    /// Qualify an original full-source iovec binary for completed output.
    ///
    /// The caller retains no projected source during raw traversal. It may
    /// admit this role only once traversal completes, before clearing raw
    /// coordinates and releasing the original heap's movement exclusion.
    /// The original resident or literal Area word enters the holder's output
    /// roots and retains its owner through result publication.
    ///
    /// # Errors
    /// Rejects malformed coordinates or a source that is not a whole-byte binary.
    #[doc(hidden)]
    pub fn etf_encode_output_source(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<ExecutionWord, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                let LexicalTermClass::Binary { bit_len } = term.class()? else {
                    return Err(invalid());
                };
                if !bit_len.is_multiple_of(8) {
                    return Err(invalid());
                }
                Ok(term.word)
            }
        })
    }

    /// Whether the source uses OTP's aligned referenced iovec payload form.
    ///
    /// # Errors
    /// Rejects malformed binary coordinates or source storage.
    #[doc(hidden)]
    pub fn etf_encode_iovec_scattered(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => term.etf_iovec_scattered_payload(),
        })
    }

    /// Read one immediate integer without retaining a numeric owner.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_small(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<i64>, RegionSetTermProjectionRejection> {
        if let Ok(DecodedExecutionWord::Small(small)) = value.word.decode() {
            return Ok(Some(small));
        }
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| {
                Ok(match scalar {
                    SemanticScalar::Small(value) => Some(value.value()),
                    _ => None,
                })
            })
        })
    }

    /// Read a finite float through its existing semantic scalar projection.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_float(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<f64>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |EncodeRead::Resident(term)| term.exact_f64())
    }

    /// Clone only an atom identity, retaining no graph owner.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_atom(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<Atom>, RegionSetTermProjectionRejection> {
        if let Ok(DecodedExecutionWord::Atom(index)) = value.word.decode() {
            let entry = crate::atom_registry::resolve(index).ok_or_else(invalid)?;
            return Atom::from_utf8(entry.name().as_bytes())
                .map(Some)
                .map_err(|_| invalid());
        }
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| match scalar {
                SemanticScalar::Atom(name) => Atom::from_utf8(name.as_bytes())
                    .map(Some)
                    .map_err(|_| invalid()),
                _ => Ok(None),
            })
        })
    }

    /// Read bignum sign and extent without copying its magnitude.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_bigint_header(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<(FragmentBigIntSign, usize)>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| {
                Ok(match scalar {
                    SemanticScalar::BigInt(value) => Some((
                        if value.negative() {
                            FragmentBigIntSign::Negative
                        } else {
                            FragmentBigIntSign::Positive
                        },
                        value.limb_count(),
                    )),
                    _ => None,
                })
            })
        })
    }

    /// Copy one magnitude limb directly from the original descriptor or Fragment.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_bigint_limb(
        &self,
        value: &RegionSetEtfEncodeValue,
        index: usize,
    ) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| {
                Ok(match scalar {
                    SemanticScalar::BigInt(value) => {
                        let limb = value.limb(index);
                        #[cfg(feature = "test-observability")]
                        if limb.is_some() {
                            crate::storage_access_observation::note_etf_bigint_limb_read();
                        }
                        limb
                    }
                    _ => None,
                })
            })
        })
    }

    /// Read up to one machine word of MSB-first binary content.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_binary_chunk(
        &self,
        value: &RegionSetEtfEncodeValue,
        start: u64,
    ) -> Result<Option<(u64, u8)>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| {
                Ok(match scalar {
                    SemanticScalar::Binary(binary) => {
                        let chunk = binary.chunk_bits(start);
                        #[cfg(feature = "test-observability")]
                        if chunk.is_some() {
                            crate::storage_access_observation::note_etf_binary_chunk_read();
                        }
                        chunk
                    }
                    _ => None,
                })
            })
        })
    }

    /// Compare encoder coordinates with the current synchronous key comparator.
    ///
    /// # Errors
    /// Rejects invalid coordinates or fallible relation scratch reservation.
    #[doc(hidden)]
    pub fn etf_encode_compare(
        &self,
        left: &RegionSetEtfEncodeValue,
        right: &RegionSetEtfEncodeValue,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        self.with_encode_read(left, |left| {
            self.with_encode_read(right, |right| {
                left.with_exact_source(|left| {
                    right.with_exact_source(|right| {
                        exact_equality::encode_order(left, right)
                            .map_err(term_ref::map_live_semantic_rejection)
                    })
                })
            })
        })
    }

    /// Capture the original encode source without admitting another root.
    ///
    /// # Errors
    /// Rejects a word outside this immutable owner reader.
    #[doc(hidden)]
    pub fn etf_encode_source(
        &self,
        word: ExecutionWord,
    ) -> Result<RegionSetEtfEncodeValue, RegionSetTermProjectionRejection> {
        self.with_term_ref(word, |_| ()).map_err(|_| invalid())?;
        Ok(RegionSetEtfEncodeValue::resident(word))
    }

    fn with_encode_read<R>(
        &self,
        value: &RegionSetEtfEncodeValue,
        read: impl FnOnce(EncodeRead<'_>) -> Result<R, RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        self.with_term_ref(value.word, |term| read(EncodeRead::Resident(term)))
            .map_err(|_| invalid())?
    }

    /// Classify a retained source coordinate through this exact reader.
    ///
    /// # Errors
    /// Rejects malformed or foreign source progress.
    #[doc(hidden)]
    pub fn etf_encode_class(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<LexicalTermClass, RegionSetTermProjectionRejection> {
        self.classify_word(value.word)
    }

    /// Decode and classify one source coordinate in a single pass, returning
    /// inline scalars, identities, or compound headers without reopening the
    /// underlying storage view.
    ///
    /// # Errors
    /// Rejects malformed or foreign source coordinates, non-finite floats,
    /// `NonValue` words, and dangling descriptors.
    #[doc(hidden)]
    #[inline]
    pub fn etf_encode_step(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<RegionSetEtfEncodeStep, RegionSetTermProjectionRejection> {
        let decoded = value.word.decode().map_err(|_| invalid())?;
        let opened;
        let source = match self.source_for(decoded).map_err(|_| invalid())? {
            Some(source) => source,
            None => {
                opened = LiveB5Source::open_region_set_detach(self.owner).map_err(|_| invalid())?;
                &opened
            }
        };
        source.ensure_domain_live().map_err(|_| invalid())?;
        match decoded {
            DecodedExecutionWord::Small(small) => {
                if source.domain_pinned {
                    debug_assert!(CanonicalSmall::new(small).is_ok());
                } else {
                    CanonicalSmall::new(small).map_err(|_| invalid())?;
                }
                Ok(RegionSetEtfEncodeStep::Small(small))
            }
            DecodedExecutionWord::Atom(index) => {
                let entry = crate::atom_registry::resolve(index).ok_or_else(invalid)?;
                Ok(RegionSetEtfEncodeStep::Atom(
                    entry.atom_index().atom().clone(),
                ))
            }
            DecodedExecutionWord::Nil => Ok(RegionSetEtfEncodeStep::Nil),
            DecodedExecutionWord::EmptyTuple => Ok(RegionSetEtfEncodeStep::Tuple { arity: 0 }),
            DecodedExecutionWord::LocalPid { id, serial } => Ok(RegionSetEtfEncodeStep::Identity(
                RegionSetEtfEncodeIdentity::Pid(Pid::from_internal(
                    source.core.vm.clone(),
                    id,
                    serial,
                )),
            )),
            DecodedExecutionWord::NonValue => Err(invalid()),
            DecodedExecutionWord::Direct(reference) => {
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                if kind == DirectKind::Cons {
                    return Ok(RegionSetEtfEncodeStep::ListCell);
                }
                let header = LiveRegionSemanticSource::direct_header(source, space, start)
                    .map_err(|_| invalid())?;
                match header.kind() {
                    ObjectKind::Tuple => Ok(RegionSetEtfEncodeStep::Tuple {
                        arity: usize::try_from(header.payload_words()).map_err(|_| invalid())?,
                    }),
                    ObjectKind::Binary | ObjectKind::BitBinary => {
                        Ok(RegionSetEtfEncodeStep::Binary {
                            bit_len: source
                                .validate_binary_window(space, start, header)
                                .map_err(|_| invalid())?
                                .bit_len,
                        })
                    }
                    ObjectKind::BigInt => {
                        let view = source
                            .direct_bigint_view(space, start, header)
                            .map_err(|_| invalid())?;
                        Ok(RegionSetEtfEncodeStep::BigInt {
                            sign: view.sign,
                            limb_count: view.limb_count(),
                        })
                    }
                    ObjectKind::Float => {
                        let bits = source
                            .direct_float_bits(space, start, header)
                            .map_err(|_| invalid())?;
                        Ok(RegionSetEtfEncodeStep::Float(f64::from_bits(bits)))
                    }
                    ObjectKind::HamtMap => {
                        let view = DirectMapAllocationView::at(source, space, start)
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?;
                        let DirectMapAllocationKind::HamtHead { map_size, .. } = view.kind() else {
                            return Err(invalid());
                        };
                        if view.is_private() {
                            return Err(invalid());
                        }
                        Ok(RegionSetEtfEncodeStep::Map { pairs: map_size })
                    }
                    ObjectKind::FlatMap => {
                        let pair_count = usize::try_from(header.payload_words())
                            .ok()
                            .and_then(|payload| payload.checked_sub(2))
                            .ok_or_else(invalid)?;
                        let stored_count =
                            source.word(space, start + 1).map_err(|_| invalid())?.raw();
                        if u64::try_from(pair_count).ok() != Some(stored_count) {
                            return Err(invalid());
                        }
                        Ok(RegionSetEtfEncodeStep::Map { pairs: pair_count })
                    }
                    ObjectKind::Ref => {
                        let term = RegionSetTermRef {
                            owner: self.owner,
                            word: value.word,
                            source: Some(source),
                            _thread_bound: PhantomData,
                        };
                        let reference =
                            term.with_ordinary_ref(Clone::clone)?.ok_or_else(invalid)?;
                        Ok(RegionSetEtfEncodeStep::Identity(
                            RegionSetEtfEncodeIdentity::Reference(reference),
                        ))
                    }
                    _ => Err(invalid()),
                }
            }
            DecodedExecutionWord::External(reference) => {
                if let Some(view) = term_ref::literal_area_object_view(
                    self.owner,
                    source,
                    reference,
                    reference.kind(),
                )? {
                    match view.shape() {
                        FragmentObjectShape::Tuple => {
                            return Ok(RegionSetEtfEncodeStep::Tuple {
                                arity: view.words().len() - 1,
                            });
                        }
                        FragmentObjectShape::Cons => return Ok(RegionSetEtfEncodeStep::ListCell),
                        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                            let projection = view
                                .area()
                                .joined_binary_projection(view.root())
                                .map_err(|_| invalid())?;
                            let (_, bit_len) = validate_fragment_binary_projection(&projection)
                                .map_err(|_| invalid())?;
                            return Ok(RegionSetEtfEncodeStep::Binary { bit_len });
                        }
                        _ => {}
                    }
                }
                source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                let qualified =
                    LiveRegionSemanticSource::qualified_descriptor(self.owner, source, reference)
                        .map_err(|_| invalid())?;
                match qualified.kind {
                    DescriptorRecordKind::ResidentLiteralArea => {
                        let term = RegionSetTermRef {
                            owner: self.owner,
                            word: value.word,
                            source: Some(source),
                            _thread_bound: PhantomData,
                        };
                        match term.class_from_decoded(decoded)? {
                            LexicalTermClass::Integer => {
                                if let Some(small) = self.etf_encode_small(value)? {
                                    Ok(RegionSetEtfEncodeStep::Small(small))
                                } else {
                                    let (sign, limb_count) = self
                                        .etf_encode_bigint_header(value)?
                                        .ok_or_else(invalid)?;
                                    Ok(RegionSetEtfEncodeStep::BigInt { sign, limb_count })
                                }
                            }
                            LexicalTermClass::Float => Ok(RegionSetEtfEncodeStep::Float(
                                term.exact_f64()?.ok_or_else(invalid)?,
                            )),
                            LexicalTermClass::Atom => Ok(RegionSetEtfEncodeStep::Atom(
                                self.etf_encode_atom(value)?.ok_or_else(invalid)?,
                            )),
                            LexicalTermClass::Reference
                            | LexicalTermClass::Port
                            | LexicalTermClass::Pid => Ok(RegionSetEtfEncodeStep::Identity(
                                self.etf_encode_identity(value)?.ok_or_else(invalid)?,
                            )),
                            LexicalTermClass::Tuple { arity } => {
                                Ok(RegionSetEtfEncodeStep::Tuple { arity })
                            }
                            LexicalTermClass::Nil => Ok(RegionSetEtfEncodeStep::Nil),
                            LexicalTermClass::ListCell => Ok(RegionSetEtfEncodeStep::ListCell),
                            LexicalTermClass::Map { pairs } => {
                                Ok(RegionSetEtfEncodeStep::Map { pairs })
                            }
                            LexicalTermClass::Binary { bit_len } => {
                                Ok(RegionSetEtfEncodeStep::Binary { bit_len })
                            }
                            LexicalTermClass::Function => Ok(RegionSetEtfEncodeStep::Function),
                            LexicalTermClass::NativeRecord { fields } => {
                                Ok(RegionSetEtfEncodeStep::NativeRecord { fields })
                            }
                            LexicalTermClass::Resource => Ok(RegionSetEtfEncodeStep::Resource),
                        }
                    }
                    DescriptorRecordKind::ResidentFun => {
                        self.owner
                            .project_fun_descriptor_in_source(qualified, Some(source))
                            .map_err(|_| invalid())?;
                        Ok(RegionSetEtfEncodeStep::Function)
                    }
                    _ => match self
                        .owner
                        .project_descriptor_in_source(qualified, Some(source))
                        .map_err(|_| invalid())?
                    {
                        ResidentDescriptorView::Ref(descriptor) => {
                            SemanticLocalIdentity::reference(descriptor.identity.ids())
                                .map_err(|_| invalid())?;
                            Ok(RegionSetEtfEncodeStep::Identity(
                                RegionSetEtfEncodeIdentity::Reference(descriptor.identity.clone()),
                            ))
                        }
                        ResidentDescriptorView::MagicRef(descriptor) => {
                            SemanticLocalIdentity::reference(descriptor.identity.ids())
                                .map_err(|_| invalid())?;
                            Ok(RegionSetEtfEncodeStep::Identity(
                                RegionSetEtfEncodeIdentity::MagicReference {
                                    reference: descriptor.identity.clone(),
                                    payload: descriptor.payload.clone(),
                                },
                            ))
                        }
                        ResidentDescriptorView::Pid(descriptor) => {
                            Ok(RegionSetEtfEncodeStep::Identity(
                                RegionSetEtfEncodeIdentity::Pid(descriptor.identity.clone()),
                            ))
                        }
                        ResidentDescriptorView::Port(descriptor) => {
                            Ok(RegionSetEtfEncodeStep::Identity(
                                RegionSetEtfEncodeIdentity::Port(descriptor.identity.clone()),
                            ))
                        }
                        ResidentDescriptorView::Resource(_) => Ok(RegionSetEtfEncodeStep::Resource),
                        ResidentDescriptorView::NativeRecord(record) => {
                            Ok(RegionSetEtfEncodeStep::NativeRecord {
                                fields: record.field_count(),
                            })
                        }
                        ResidentDescriptorView::BinaryLease(_)
                        | ResidentDescriptorView::MatchContext(_) => Err(invalid()),
                    },
                }
            }
        }
    }

    /// Read both cons children and optionally classify the head as a byte.
    ///
    /// Returns `None` for a non-cons source without classifying that other
    /// family. The caller must still qualify a terminal list tail. The inert
    /// children remain bound to this reader's original fenced owner.
    ///
    /// # Errors
    /// Rejects malformed cons geometry or child words. Byte classification
    /// also validates the head's term family.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "one checked cons supplies both coordinates and byte eligibility"
    )]
    #[inline]
    pub fn etf_encode_list_cell(
        &self,
        value: &RegionSetEtfEncodeValue,
        check_byte: bool,
    ) -> Result<
        Option<(RegionSetEtfEncodeValue, RegionSetEtfEncodeValue, Option<u8>)>,
        RegionSetTermProjectionRejection,
    > {
        let decoded = value.word.decode().map_err(|_| invalid())?;
        if matches!(decoded, DecodedExecutionWord::NonValue) {
            return Err(invalid());
        }
        let source = self.source_for(decoded).map_err(|_| invalid())?;
        self.etf_encode_list_cell_in_source(decoded, source, check_byte)
    }

    /// Visit list heads while reusing this loan's original immutable source.
    ///
    /// The visitor returns `false` to stop. The result is `true` only after
    /// reaching a validated Nil tail; an improper tail or an early stop yields
    /// `false`. Callers bound work in their visitor and retain no coordinates
    /// beyond the enclosing read fence. Every cell keeps its ordinary source,
    /// exact-start and child checks, including unpinned domain liveness.
    ///
    /// # Errors
    /// Rejects malformed source coordinates, fields or terminal tails.
    #[doc(hidden)]
    pub fn etf_encode_visit_list_cells(
        &self,
        value: &RegionSetEtfEncodeValue,
        mut visit: impl FnMut(RegionSetEtfEncodeValue) -> bool,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        let mut decoded = value.word.decode().map_err(|_| invalid())?;
        if matches!(decoded, DecodedExecutionWord::NonValue) {
            return Err(invalid());
        }
        let source = self.source_for(decoded).map_err(|_| invalid())?;
        loop {
            let Some((head, tail, _)) =
                self.etf_encode_list_cell_in_source(decoded, source, false)?
            else {
                return Ok(matches!(decoded, DecodedExecutionWord::Nil));
            };
            if !visit(head) {
                return Ok(false);
            }
            decoded = tail.word.decode().map_err(|_| invalid())?;
        }
    }

    #[allow(
        clippy::type_complexity,
        reason = "one checked cons supplies both coordinates and byte eligibility"
    )]
    #[inline(always)]
    fn etf_encode_list_cell_in_source(
        &self,
        decoded: DecodedExecutionWord,
        source: Option<&LiveB5Source<'_>>,
        check_byte: bool,
    ) -> Result<
        Option<(RegionSetEtfEncodeValue, RegionSetEtfEncodeValue, Option<u8>)>,
        RegionSetTermProjectionRejection,
    > {
        match decoded {
            DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Cons => {
                let source = source.ok_or_else(invalid)?;
                source.ensure_domain_live().map_err(|_| invalid())?;
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                if kind != DirectKind::Cons {
                    return Err(invalid());
                }
                let head = source
                    .word(space, start)
                    .map_err(|_| invalid())?
                    .decode_execution()
                    .map_err(|_| invalid())?;
                let tail = source
                    .word(space, start + 1)
                    .map_err(|_| invalid())?
                    .decode_execution()
                    .map_err(|_| invalid())?;
                let byte = if check_byte {
                    let decoded_head = head.decode().map_err(|_| invalid())?;
                    if let DecodedExecutionWord::Small(small) = decoded_head {
                        if source.domain_pinned {
                            debug_assert!(CanonicalSmall::new(small).is_ok());
                        } else {
                            CanonicalSmall::new(small).map_err(|_| invalid())?;
                        }
                        u8::try_from(small).ok()
                    } else {
                        let head_term = RegionSetTermRef {
                            owner: self.owner,
                            word: head,
                            source: Some(source),
                            _thread_bound: PhantomData,
                        };
                        let _ = head_term.class_from_decoded(decoded_head)?;
                        None
                    }
                } else {
                    None
                };
                Ok(Some((
                    RegionSetEtfEncodeValue::resident(head),
                    RegionSetEtfEncodeValue::resident(tail),
                    byte,
                )))
            }
            DecodedExecutionWord::External(reference) if reference.kind() == ExternalKind::Cons => {
                let source = source.ok_or_else(invalid)?;
                source.ensure_domain_live().map_err(|_| invalid())?;
                let view =
                    LiteralAreaObjectView::at(source, reference, RelocationWordLocation::Root(0))
                        .map_err(|_| invalid())?;
                let Some((head, tail)) = view
                    .cons_fields(RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?
                else {
                    return Ok(None);
                };
                let byte = if check_byte {
                    match head.decode().map_err(|_| invalid())? {
                        DecodedExecutionWord::Small(small) => u8::try_from(small).ok(),
                        _ => None,
                    }
                } else {
                    None
                };
                Ok(Some((
                    RegionSetEtfEncodeValue::resident(head),
                    RegionSetEtfEncodeValue::resident(tail),
                    byte,
                )))
            }
            DecodedExecutionWord::NonValue => Err(invalid()),
            other => {
                if let Some(source) = source {
                    source.ensure_domain_live().map_err(|_| invalid())?;
                }
                self.owner
                    .validate_decoded_owner_term_in_source(other, source)
                    .map_err(|_| invalid())?;
                Ok(None)
            }
        }
    }

    /// Borrow an aligned byte slice for a whole-byte resident binary without
    /// chunk-loop decoding. Returns `Ok(None)` for bitstrings, unaligned
    /// sub-binaries or non-binaries so callers can
    /// stream through [`Self::etf_encode_binary_chunk`].
    ///
    /// # Errors
    /// Rejects malformed binary coordinates or corrupt payloads.
    #[doc(hidden)]
    #[inline]
    pub fn with_etf_encode_aligned_binary_bytes<R>(
        &self,
        value: &RegionSetEtfEncodeValue,
        read: impl FnOnce(&[u8]) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let decoded = value.word.decode().map_err(|_| invalid())?;
        match decoded {
            DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Boxed => {
                let source = self
                    .source_for(decoded)
                    .map_err(|_| invalid())?
                    .ok_or_else(invalid)?;
                source.ensure_domain_live().map_err(|_| invalid())?;
                let (space, object_start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                if kind != DirectKind::Boxed {
                    return Ok(None);
                }
                let ObjectStorageControl::Header(header) = source
                    .word(space, object_start)
                    .map_err(|_| invalid())?
                    .decode_control()
                    .map_err(|_| invalid())?
                else {
                    return Err(invalid());
                };
                if !matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) {
                    return Ok(None);
                }
                let (window, descriptor) = source
                    .validate_binary_window_with_lease(space, object_start, header)
                    .map_err(|_| invalid())?;
                if header.kind() != ObjectKind::Binary || !window.bit_len.is_multiple_of(8) {
                    return Ok(None);
                }
                let byte_len = usize::try_from(window.bit_len / 8)
                    .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                if let (Some(bit_start), Some(descriptor)) = (window.bit_start, descriptor) {
                    if !bit_start.is_multiple_of(8) {
                        return Ok(None);
                    }
                    let value_start = usize::try_from(bit_start / 8)
                        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                    let value_end = value_start
                        .checked_add(byte_len)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    let bytes = descriptor
                        .owner()
                        .accessible_bytes()
                        .get(value_start..value_end)
                        .ok_or_else(invalid)?;
                    #[cfg(feature = "test-observability")]
                    if !bytes.is_empty() {
                        crate::storage_access_observation::note_etf_binary_chunk_read();
                    }
                    return Ok(Some(read(bytes)));
                }
                if window.bit_start.is_some() || descriptor.is_some() || byte_len > 64 {
                    return Err(invalid());
                }
                let mut inline = [0_u8; 64];
                for word_index in 0..byte_len.div_ceil(8) {
                    let word = source
                        .word(space, object_start + 3 + word_index)
                        .map_err(|_| invalid())?
                        .raw();
                    let bytes = word.to_be_bytes();
                    let offset = word_index * 8;
                    let take = (byte_len - offset).min(8);
                    inline[offset..offset + take].copy_from_slice(&bytes[..take]);
                }
                #[cfg(feature = "test-observability")]
                if byte_len > 0 {
                    crate::storage_access_observation::note_etf_binary_chunk_read();
                }
                Ok(Some(read(&inline[..byte_len])))
            }
            DecodedExecutionWord::External(reference) => {
                let source = self
                    .source_for(decoded)
                    .map_err(|_| invalid())?
                    .ok_or_else(invalid)?;
                source.ensure_domain_live().map_err(|_| invalid())?;
                let Some(view) = term_ref::literal_area_object_view(
                    self.owner,
                    source,
                    reference,
                    reference.kind(),
                )?
                else {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| invalid())?;
                    return Ok(None);
                };
                if !matches!(
                    view.shape(),
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                ) {
                    return Ok(None);
                }
                let projection = view
                    .area()
                    .joined_binary_projection(view.root())
                    .map_err(|_| invalid())?;
                let (kind, bit_len) =
                    validate_fragment_binary_projection(&projection).map_err(|_| invalid())?;
                if kind != ObjectKind::Binary {
                    return Ok(None);
                }
                let byte_len = usize::try_from(bit_len / 8)
                    .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                match projection {
                    JoinedFragmentBinaryProjection::Inline { data, .. } => {
                        let mut inline = [0u8; 64];
                        for (index, word) in data.iter().enumerate() {
                            let offset = index * 8;
                            let take = (byte_len - offset).min(8);
                            inline[offset..offset + take]
                                .copy_from_slice(&word.scalar_payload_bits().to_be_bytes()[..take]);
                        }
                        #[cfg(feature = "test-observability")]
                        if byte_len > 0 {
                            crate::storage_access_observation::note_etf_binary_chunk_read();
                        }
                        Ok(Some(read(&inline[..byte_len])))
                    }
                    JoinedFragmentBinaryProjection::Leased {
                        owner, bit_start, ..
                    } if bit_start.is_multiple_of(8) => {
                        let start = usize::try_from(bit_start / 8).map_err(|_| invalid())?;
                        let end = start.checked_add(byte_len).ok_or_else(invalid)?;
                        let bytes = owner
                            .accessible_bytes()
                            .get(start..end)
                            .ok_or_else(invalid)?;
                        #[cfg(feature = "test-observability")]
                        if byte_len > 0 {
                            crate::storage_access_observation::note_etf_binary_chunk_read();
                        }
                        Ok(Some(read(bytes)))
                    }
                    _ => Ok(None),
                }
            }
            DecodedExecutionWord::NonValue => Err(invalid()),
            other => {
                let source = self.source_for(other).map_err(|_| invalid())?;
                if let Some(source) = source {
                    source.ensure_domain_live().map_err(|_| invalid())?;
                }
                self.owner
                    .validate_decoded_owner_term_in_source(other, source)
                    .map_err(|_| invalid())?;
                Ok(None)
            }
        }
    }

    /// Capture both fields of a checked two-element tuple in one projection.
    ///
    /// # Errors
    /// Rejects malformed tuple storage; other shapes return `None`.
    #[doc(hidden)]
    pub fn etf_encode_tuple_pair(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<
        Option<(RegionSetEtfEncodeValue, RegionSetEtfEncodeValue)>,
        RegionSetTermProjectionRejection,
    > {
        let decoded = value.word.decode().map_err(|_| invalid())?;
        let source = self.source_for(decoded).map_err(|_| invalid())?;
        let pair = match decoded {
            DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Boxed => {
                let source = source.ok_or_else(invalid)?;
                source.ensure_domain_live().map_err(|_| invalid())?;
                let (space, start, _) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                let header = LiveRegionSemanticSource::direct_header(source, space, start)
                    .map_err(|_| invalid())?;
                if header.kind() != ObjectKind::Tuple || header.payload_words() != 2 {
                    return Ok(None);
                }
                (
                    source
                        .word(space, start + 1)
                        .map_err(|_| invalid())?
                        .decode_execution()
                        .map_err(|_| invalid())?,
                    source
                        .word(space, start + 2)
                        .map_err(|_| invalid())?
                        .decode_execution()
                        .map_err(|_| invalid())?,
                )
            }
            DecodedExecutionWord::External(reference) => {
                let source = source.ok_or_else(invalid)?;
                source.ensure_domain_live().map_err(|_| invalid())?;
                let Some(view) = term_ref::literal_area_object_view(
                    self.owner,
                    source,
                    reference,
                    reference.kind(),
                )?
                else {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| invalid())?;
                    return Ok(None);
                };
                if view.shape() != FragmentObjectShape::Tuple || view.words().len() != 3 {
                    return Ok(None);
                }
                (
                    view.execution_value(view.words()[1], RelocationWordLocation::Root(0))
                        .map_err(|_| invalid())?,
                    view.execution_value(view.words()[2], RelocationWordLocation::Root(0))
                        .map_err(|_| invalid())?,
                )
            }
            _ => {
                self.owner
                    .validate_decoded_owner_term_in_source(decoded, source)
                    .map_err(|_| invalid())?;
                return Ok(None);
            }
        };
        Ok(Some((
            RegionSetEtfEncodeValue::resident(pair.0),
            RegionSetEtfEncodeValue::resident(pair.1),
        )))
    }

    /// Capture one direct or literal-area tuple child directly from this reader.
    ///
    /// # Errors
    /// Rejects malformed tuple coordinates or out-of-range ordinals.
    #[doc(hidden)]
    #[inline]
    pub fn etf_encode_tuple_child_fast(
        &self,
        value: &RegionSetEtfEncodeValue,
        index: usize,
    ) -> Result<RegionSetEtfEncodeValue, RegionSetTermProjectionRejection> {
        let decoded = value.word.decode().map_err(|_| invalid())?;
        if let DecodedExecutionWord::Direct(reference) = decoded
            && reference.kind() == DirectKind::Boxed
        {
            let source = self
                .source_for(decoded)
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
            source.ensure_domain_live().map_err(|_| invalid())?;
            let (space, start, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?;
            if kind != DirectKind::Boxed {
                return Err(invalid());
            }
            let ObjectStorageControl::Header(header) = source
                .word(space, start)
                .map_err(|_| invalid())?
                .decode_control()
                .map_err(|_| invalid())?
            else {
                return Err(invalid());
            };
            if header.kind() != ObjectKind::Tuple {
                return Err(invalid());
            }
            let arity = usize::try_from(header.payload_words()).map_err(|_| invalid())?;
            if index >= arity {
                return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                    index,
                    arity,
                });
            }
            let word = source
                .word(space, start + 1 + index)
                .map_err(|_| invalid())?
                .decode_execution()
                .map_err(|_| invalid())?;
            return Ok(RegionSetEtfEncodeValue::resident(word));
        }
        if let DecodedExecutionWord::External(reference) = decoded {
            let source = self
                .source_for(decoded)
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
            source.ensure_domain_live().map_err(|_| invalid())?;
            let view =
                LiteralAreaObjectView::at(source, reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
            if view.shape() != FragmentObjectShape::Tuple {
                return Err(invalid());
            }
            let arity = view.words().len() - 1;
            if index >= arity {
                return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                    index,
                    arity,
                });
            }
            let word = view
                .public_value_at(index + 1, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
            return Ok(RegionSetEtfEncodeValue::resident(word));
        }
        let word = self
            .etf_encode_tuple_child(value.word, index)?
            .ok_or_else(invalid)?;
        Ok(RegionSetEtfEncodeValue::resident(word))
    }

    /// Capture a tuple, fun or record child as inert encode progress.
    ///
    /// Record children keep definition order. Map fields use the physical
    /// map provider separately.
    ///
    /// # Errors
    /// Rejects malformed storage, an invalid child ordinal or scratch refusal.
    #[doc(hidden)]
    pub fn etf_encode_child(
        &self,
        value: &RegionSetEtfEncodeValue,
        index: usize,
    ) -> Result<RegionSetEtfEncodeValue, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                if let Some(word) = term.with_tuple_element(index, |child| child.word)? {
                    return Ok(RegionSetEtfEncodeValue::resident(word));
                }
                let word = match term.class()? {
                    LexicalTermClass::Function => self.etf_encode_fun_child(term.word, index)?,
                    LexicalTermClass::NativeRecord { .. } => {
                        self.etf_encode_record_child(term.word, index)?
                    }
                    _ => None,
                }
                .ok_or_else(invalid)?;
                Ok(RegionSetEtfEncodeValue::resident(word))
            }
        })
    }

    /// Capture the next Flat map pair in its original physical order.
    ///
    /// Other map representations decline before advancing the cursor, so a
    /// synchronous consumer can retain its ordinary map-ordering fallback.
    ///
    /// # Errors
    /// Rejects malformed map storage or a stale cursor.
    #[doc(hidden)]
    pub fn etf_encode_flat_map_next(
        &self,
        value: &RegionSetEtfEncodeValue,
        cursor: &mut RegionSetEtfEncodeMapCursor,
    ) -> Result<
        Option<(RegionSetEtfEncodeValue, RegionSetEtfEncodeValue)>,
        RegionSetTermProjectionRejection,
    > {
        if matches!(cursor.phase, MapPhase::Initial)
            && !self.with_encode_read(value, |read| match read {
                EncodeRead::Resident(term) => {
                    term.with_flat_map_keys(|_| ()).map(|keys| keys.is_some())
                }
            })?
        {
            return Ok(None);
        }
        self.etf_encode_map_next(value, cursor)
    }

    /// Capture the next physical map pair without root admission or replay.
    ///
    /// # Errors
    /// Rejects malformed storage, a foreign cursor or fallible coordinate scratch.
    #[doc(hidden)]
    pub fn etf_encode_map_next(
        &self,
        value: &RegionSetEtfEncodeValue,
        cursor: &mut RegionSetEtfEncodeMapCursor,
    ) -> Result<
        Option<(RegionSetEtfEncodeValue, RegionSetEtfEncodeValue)>,
        RegionSetTermProjectionRejection,
    > {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                if cursor.bound_public_map.is_some() {
                    cursor.bind_public_map(term.word, term.source.ok_or_else(invalid)?.marker())?;
                }
                if let DecodedExecutionWord::Direct(reference) =
                    term.word.decode().map_err(|_| invalid())?
                {
                    let live = term.source.ok_or_else(invalid)?;
                    let (space, start, kind) = live
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| invalid())?;
                    if kind == DirectKind::Boxed
                        && let Some(view) = DirectMapAllocationView::at(live, space, start)
                            .map_err(|_| invalid())?
                    {
                        if view.is_private() {
                            return Err(invalid());
                        }
                        cursor.bind_public_map(term.word, live.marker())?;
                        match view.kind() {
                            DirectMapAllocationKind::FlatMap { pair_count } => {
                                let index = match cursor.phase {
                                    MapPhase::Initial => 0,
                                    MapPhase::Indexed(index) => index,
                                    MapPhase::Complete => return Ok(None),
                                    _ => return Err(invalid()),
                                };
                                if index == pair_count {
                                    cursor.phase = MapPhase::Complete;
                                    return Ok(None);
                                }
                                let semantic = LiveRegionSemanticSource::from_open_source(
                                    term.owner, live, term.word,
                                )
                                .map_err(map_live_semantic_rejection)?;
                                let SemanticValue::Object(LiveSemanticObject::Resident(object)) =
                                    semantic.root_value().map_err(map_live_semantic_rejection)?
                                else {
                                    return Err(invalid());
                                };
                                let value_field =
                                    pair_count.checked_add(index).ok_or_else(invalid)?;
                                let key = semantic
                                    .resident_loader_field_word(object, index)
                                    .map_err(map_live_semantic_rejection)?;
                                let item = semantic
                                    .resident_loader_field_word(object, value_field)
                                    .map_err(map_live_semantic_rejection)?;
                                term.owner
                                    .validate_owner_term_word(key)
                                    .map_err(|_| invalid())?;
                                term.owner
                                    .validate_owner_term_word(item)
                                    .map_err(|_| invalid())?;
                                cursor.phase = MapPhase::Indexed(index + 1);
                                return Ok(Some((
                                    RegionSetEtfEncodeValue::resident(key),
                                    RegionSetEtfEncodeValue::resident(item),
                                )));
                            }
                            DirectMapAllocationKind::HamtHead { map_size, .. } => {
                                if matches!(cursor.phase, MapPhase::Complete) {
                                    return Ok(None);
                                }
                                if matches!(cursor.phase, MapPhase::Initial) {
                                    cursor.direct_hamt =
                                        Some(DirectHamtPairCursor::new_reverse(map_size));
                                    cursor.phase = MapPhase::DirectHamt;
                                }
                                if !matches!(cursor.phase, MapPhase::DirectHamt) {
                                    return Err(invalid());
                                }
                                let root = DirectHamtNodeRef::Process {
                                    space,
                                    start,
                                    kind: view.kind(),
                                };
                                let selected = cursor
                                    .direct_hamt
                                    .as_mut()
                                    .ok_or_else(invalid)?
                                    .next_pair(live, root)
                                    .map_err(|_| invalid())?;
                                let Some([key, item]) = selected else {
                                    cursor.phase = MapPhase::Complete;
                                    cursor.direct_hamt = None;
                                    return Ok(None);
                                };
                                term.owner
                                    .validate_owner_term_word(key)
                                    .map_err(|_| invalid())?;
                                term.owner
                                    .validate_owner_term_word(item)
                                    .map_err(|_| invalid())?;
                                cursor.entered_internal_bitmaps = cursor
                                    .direct_hamt
                                    .as_mut()
                                    .ok_or_else(invalid)?
                                    .take_internal_bitmap_work();
                                return Ok(Some((
                                    RegionSetEtfEncodeValue::resident(key),
                                    RegionSetEtfEncodeValue::resident(item),
                                )));
                            }
                            DirectMapAllocationKind::Bitmap { .. }
                            | DirectMapAllocationKind::Leaf
                            | DirectMapAllocationKind::Collision { .. } => return Err(invalid()),
                        }
                    }
                }
                if let DecodedExecutionWord::External(reference) =
                    term.word.decode().map_err(|_| invalid())?
                {
                    let slot = NonZeroU32::new(reference.owner_slot()).ok_or_else(invalid)?;
                    let qualified = term
                        .owner
                        .descriptor_reference_in_source(slot, term.source)
                        .map_err(|_| invalid())?;
                    if qualified.kind == DescriptorRecordKind::ResidentLiteralArea {
                        let live = term.source.ok_or_else(invalid)?;
                        let location = RelocationWordLocation::Root(0);
                        let (binding, area) = live
                            .literal_area_binding(reference, location)
                            .map_err(|_| invalid())?;
                        let resolved = area.resolve_external_root(reference).ok_or_else(invalid)?;
                        let kind = LiteralAreaMapAllocationView::public_value_kind(
                            live, reference, location,
                        )
                        .map_err(|_| invalid())?
                        .ok_or_else(invalid)?;
                        let map = LiteralAreaMapAllocationView::at(live, reference, kind, location)
                            .map_err(|_| invalid())?;
                        if map.generation() != binding.generation {
                            return Err(invalid());
                        }
                        cursor.bind_public_map(term.word, live.marker())?;
                        match kind {
                            DirectMapAllocationKind::HamtHead { map_size, .. } => {
                                if matches!(cursor.phase, MapPhase::Complete) {
                                    return Ok(None);
                                }
                                if matches!(cursor.phase, MapPhase::Initial) {
                                    cursor.direct_hamt =
                                        Some(DirectHamtPairCursor::new_reverse(map_size));
                                    cursor.phase = MapPhase::DirectHamt;
                                }
                                if !matches!(cursor.phase, MapPhase::DirectHamt) {
                                    return Err(invalid());
                                }
                                let root = DirectHamtNodeRef::LiteralArea {
                                    reference,
                                    generation: binding.generation,
                                    kind,
                                };
                                let selected = cursor
                                    .direct_hamt
                                    .as_mut()
                                    .ok_or_else(invalid)?
                                    .next_pair(live, root)
                                    .map_err(|_| invalid())?;
                                let Some([key, item]) = selected else {
                                    cursor.phase = MapPhase::Complete;
                                    cursor.direct_hamt = None;
                                    return Ok(None);
                                };
                                term.owner
                                    .validate_owner_term_word(key)
                                    .map_err(|_| invalid())?;
                                term.owner
                                    .validate_owner_term_word(item)
                                    .map_err(|_| invalid())?;
                                cursor.entered_internal_bitmaps = cursor
                                    .direct_hamt
                                    .as_mut()
                                    .ok_or_else(invalid)?
                                    .take_internal_bitmap_work();
                                return Ok(Some((
                                    RegionSetEtfEncodeValue::resident(key),
                                    RegionSetEtfEncodeValue::resident(item),
                                )));
                            }
                            DirectMapAllocationKind::FlatMap { pair_count } => {
                                let index = match cursor.phase {
                                    MapPhase::Initial => 0,
                                    MapPhase::Indexed(index) => index,
                                    MapPhase::Complete => return Ok(None),
                                    _ => return Err(invalid()),
                                };
                                if resolved.shape() != FragmentObjectShape::FlatMap {
                                    return Err(invalid());
                                }
                                if index == pair_count {
                                    cursor.phase = MapPhase::Complete;
                                    return Ok(None);
                                }
                                let key_tuple_word =
                                    match map.field_at(2, location).map_err(|_| invalid())? {
                                        Some(LiteralAreaMapAllocationField::PublicValue {
                                            value,
                                        }) => value,
                                        _ => return Err(invalid()),
                                    };
                                let DecodedExecutionWord::External(key_tuple_reference) =
                                    key_tuple_word.decode().map_err(|_| invalid())?
                                else {
                                    return Err(invalid());
                                };
                                let keys =
                                    LiteralAreaObjectView::at(live, key_tuple_reference, location)
                                        .map_err(|_| invalid())?;
                                if keys.generation() != binding.generation
                                    || keys.shape() != FragmentObjectShape::Tuple
                                    || keys.physical_words()
                                        != pair_count.checked_add(1).ok_or_else(invalid)?
                                {
                                    return Err(invalid());
                                }
                                let order = area
                                    .module_literal_map_lineage()
                                    .and_then(|lineage| lineage.flat_order(resolved));
                                if order.is_some_and(|order| order.len() != pair_count) {
                                    return Err(invalid());
                                }
                                let physical = order.map_or(index, |order| order[index]);
                                if physical >= pair_count {
                                    return Err(invalid());
                                }
                                let key_word = keys
                                    .words()
                                    .get(physical + 1)
                                    .copied()
                                    .ok_or_else(invalid)?;
                                let key = keys
                                    .execution_value(key_word, location)
                                    .map_err(|_| invalid())?;
                                let item = match map
                                    .field_at(
                                        physical.checked_add(3).ok_or_else(invalid)?,
                                        location,
                                    )
                                    .map_err(|_| invalid())?
                                {
                                    Some(LiteralAreaMapAllocationField::PublicValue { value }) => {
                                        value
                                    }
                                    _ => return Err(invalid()),
                                };
                                term.owner
                                    .validate_owner_term_word(key)
                                    .map_err(|_| invalid())?;
                                term.owner
                                    .validate_owner_term_word(item)
                                    .map_err(|_| invalid())?;
                                cursor.phase = MapPhase::Indexed(index + 1);
                                return Ok(Some((
                                    RegionSetEtfEncodeValue::resident(key),
                                    RegionSetEtfEncodeValue::resident(item),
                                )));
                            }
                            _ => return Err(invalid()),
                        }
                    }
                }
                term.external_descriptor()?.ok_or_else(invalid)?;
                Err(invalid())
            }
        })
    }
}

impl RegionSetTermRef<'_> {
    /// Run bounded synchronous serialization through the original immutable owner.
    ///
    /// The callback receives no heap mutation authority. Its source coordinate
    /// is inert and must not be retained after this synchronous read.
    ///
    /// # Errors
    /// Rejects malformed source storage before the callback begins.
    #[doc(hidden)]
    pub fn with_etf_encode_reader<R>(
        &self,
        read: impl for<'loan> FnOnce(&RegionSetTermReadLoan<'loan>, RegionSetEtfEncodeValue) -> R,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        let source_cell = std::cell::OnceCell::new();
        let qualified_core = if let Some(existing) = self.source {
            let _ = source_cell.set(LiveB5Source {
                core: existing.core,
                descriptor: existing.descriptor,
                domain_pinned: existing.domain_pinned,
            });
            existing.domain_pinned.then_some(existing.core)
        } else {
            None
        };
        let reader = RegionSetTermReadLoan {
            owner: self.owner,
            qualified_core,
            source: source_cell,
            _thread_bound: PhantomData,
        };
        let source = reader.etf_encode_source(self.word)?;
        Ok(read(&reader, source))
    }
}
