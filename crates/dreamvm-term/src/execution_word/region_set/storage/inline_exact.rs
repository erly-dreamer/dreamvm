//! Bounded, non-yielding exact decisions over one immutable read loan.

#![forbid(unsafe_code)]

use super::term_ref::map_live_semantic_rejection;
use super::*;

use crate::execution_word::persistent_map_store::{
    INLINE_EXACT_WORK, InlineWork, semantic_hash_bounded, semantic_values_equal_bounded,
};

/// The key of one inline map query.
///
/// A resident key must be lent from the same read loan as the map.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub enum RegionSetInlineMapKey<'key, 'owner> {
    Resident(&'key RegionSetTermRef<'owner>),
    Activated(&'key ActivatedModuleLiteralTermRef<'owner>),
}

/// The decision of one inline map query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetInlineMapQuery {
    /// The key is present. The value is the owner-qualified resident word, or
    /// `None` when reading it would have to import a Store value.
    Present(Option<ExecutionWord>),
    /// A complete search proved the key absent.
    Absent,
    /// The bound, the representation, or malformed storage left the question
    /// to the resumable engine, which still reports any malformation.
    Undecided,
}

/// A key that is one machine word; it can only equal a stored immediate word.
enum ImmediateKey<'key> {
    Small(i64),
    Nil,
    Atom(&'key str),
}

impl<'key> ImmediateKey<'key> {
    fn of<Object>(value: &SemanticValue<'key, Object>) -> Option<Self> {
        match value {
            SemanticValue::Scalar(SemanticScalar::Small(small)) => Some(Self::Small(small.value())),
            SemanticValue::Scalar(SemanticScalar::Atom(name)) => Some(Self::Atom(name)),
            SemanticValue::Scalar(SemanticScalar::Nil) => Some(Self::Nil),
            _ => None,
        }
    }

    /// Canonical integers make a boxed stored key unequal to an immediate one.
    /// Atoms compare by name because loader and runtime indexes differ.
    fn matches(&self, stored: ExecutionWord) -> Result<bool, PersistentMapRejection> {
        Ok(
            match stored
                .decode()
                .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
            {
                DecodedExecutionWord::Small(value) => {
                    matches!(self, Self::Small(key) if *key == value)
                }
                DecodedExecutionWord::Nil => matches!(self, Self::Nil),
                DecodedExecutionWord::Atom(index) => match self {
                    Self::Atom(name) => {
                        crate::atom_registry::resolve(index)
                            .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index })?
                            .name()
                            == *name
                    }
                    _ => false,
                },
                _ => false,
            },
        )
    }
}

impl RegionSetTermRef<'_> {
    /// Decide BEAM `=:=` against another resident value without yielding.
    ///
    /// Returns `Ok(None)` when the decision needs more than a fixed amount of
    /// work; nothing is retained, so the caller continues with the resumable
    /// comparison. A decided answer is exactly the answer that comparison
    /// would give.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either resident graph is malformed.
    pub fn exact_equal_bounded(
        &self,
        other: &RegionSetTermRef<'_>,
    ) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        if core::ptr::eq(self.owner, other.owner) && self.word == other.word {
            return Ok(Some(true));
        }
        let left = self
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        let right = other
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        let mut work = InlineWork::new(INLINE_EXACT_WORK);
        semantic_values_equal_bounded(
            &left,
            left.root_value().map_err(map_live_semantic_rejection)?,
            &right,
            right.root_value().map_err(map_live_semantic_rejection)?,
            SemanticEquality::Exact,
            &mut work,
        )
        .map_err(map_live_semantic_rejection)
    }

    /// Decide BEAM `=:=` against an activated module literal without yielding.
    ///
    /// The contract is that of [`Self::exact_equal_bounded`].
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either graph is malformed.
    pub fn exact_equal_activated_bounded(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        let left = self
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        let mut work = InlineWork::new(INLINE_EXACT_WORK);
        semantic_values_equal_bounded(
            &left,
            left.root_value().map_err(map_live_semantic_rejection)?,
            other,
            other.root_value().map_err(map_live_semantic_rejection)?,
            SemanticEquality::Exact,
            &mut work,
        )
        .map_err(map_live_semantic_rejection)
    }
}

impl RegionSetTermRef<'_> {
    /// Decide whether this map holds `key`, and where its value is, without
    /// yielding.
    ///
    /// Flat maps are scanned completely, as OTP does, so absence is certified.
    /// A HAMT map hashes the key with the engine's own hash and walks the
    /// overlay-first collision route. Everything the bound or the
    /// representation does not settle is `Undecided`; the call allocates
    /// nothing and changes nothing, so the resumable query can start fresh.
    #[must_use]
    #[doc(hidden)]
    pub fn exact_map_query_bounded(
        &self,
        key: RegionSetInlineMapKey<'_, '_>,
    ) -> RegionSetInlineMapQuery {
        match key {
            RegionSetInlineMapKey::Resident(key) => {
                if !core::ptr::eq(self.owner, key.owner) {
                    return RegionSetInlineMapQuery::Undecided;
                }
                key.semantic_source()
                    .and_then(|key| self.map_query_bounded(&key))
            }
            RegionSetInlineMapKey::Activated(key) => self.map_query_bounded(key),
        }
        .unwrap_or(RegionSetInlineMapQuery::Undecided)
    }

    fn map_query_bounded<Key>(
        &self,
        key: &Key,
    ) -> Result<RegionSetInlineMapQuery, PersistentMapRejection>
    where
        Key: ExactMapKeySemanticSource,
    {
        let socket = SocketMessageSource {
            live: self.semantic_source()?,
        };
        let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
        else {
            return Ok(RegionSetInlineMapQuery::Undecided);
        };
        let qualified = LiveRegionSemanticSource::qualified_descriptor(
            self.owner,
            &socket.live.source,
            reference,
        )?;
        let mut work = InlineWork::without_nested_maps(INLINE_EXACT_WORK);
        match qualified.kind {
            DescriptorRecordKind::ResidentFlatMap => {
                self.flat_map_query_bounded(&socket, qualified, key, &mut work)
            }
            DescriptorRecordKind::HamtMap => {
                self.hamt_map_query_bounded(&socket, qualified, key, &mut work)
            }
            _ => Ok(RegionSetInlineMapQuery::Undecided),
        }
    }

    fn owner_value_word(
        &self,
        socket: &SocketMessageSource<'_>,
        word: ExecutionWord,
    ) -> Result<RegionSetInlineMapQuery, PersistentMapRejection> {
        let decoded = word
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
        self.owner
            .validate_decoded_owner_term_in_source(decoded, Some(&socket.live.source))
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        Ok(RegionSetInlineMapQuery::Present(Some(word)))
    }

    fn flat_map_query_bounded<Key>(
        &self,
        socket: &SocketMessageSource<'_>,
        qualified: DescriptorReference,
        key: &Key,
        work: &mut InlineWork,
    ) -> Result<RegionSetInlineMapQuery, PersistentMapRejection>
    where
        Key: ExactMapKeySemanticSource,
    {
        let ResidentDescriptorView::FlatMap(map) = self
            .owner
            .project_descriptor_in_source(qualified, Some(&socket.live.source))
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
        else {
            return Ok(RegionSetInlineMapQuery::Undecided);
        };
        let immediate = ImmediateKey::of(&key.root_value()?);
        for pair in map.children.slots.chunks_exact(2) {
            if !work.charge(1) {
                return Ok(RegionSetInlineMapQuery::Undecided);
            }
            let equal = match &immediate {
                Some(immediate) => immediate.matches(pair[0])?,
                None => match semantic_values_equal_bounded(
                    socket,
                    socket.word_value(pair[0])?,
                    key,
                    key.root_value()?,
                    SemanticEquality::Exact,
                    work,
                )? {
                    Some(equal) => equal,
                    None => return Ok(RegionSetInlineMapQuery::Undecided),
                },
            };
            if equal {
                return self.owner_value_word(socket, pair[1]);
            }
        }
        Ok(RegionSetInlineMapQuery::Absent)
    }

    fn hamt_map_query_bounded<Key>(
        &self,
        socket: &SocketMessageSource<'_>,
        qualified: DescriptorReference,
        key: &Key,
        work: &mut InlineWork,
    ) -> Result<RegionSetInlineMapQuery, PersistentMapRejection>
    where
        Key: ExactMapKeySemanticSource,
    {
        let descriptor = self
            .owner
            .project_hamt_descriptor_in_source(qualified, Some(&socket.live.source))
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        let Some(hash) = semantic_hash_bounded(key, key.root_value()?, work)? else {
            return Ok(RegionSetInlineMapQuery::Undecided);
        };
        let hash = MapKeyHash64::from_raw(hash);
        let overlay = descriptor
            .origins
            .map
            .borrowed_candidates(hash)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        for index in 0..overlay.len() {
            let candidate = overlay
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let stored =
                socket.origin_value(descriptor, *candidate.key(), ResidentMapOriginRole::Key)?;
            match semantic_values_equal_bounded(
                socket,
                stored,
                key,
                key.root_value()?,
                SemanticEquality::Exact,
                work,
            )? {
                None => return Ok(RegionSetInlineMapQuery::Undecided),
                Some(false) => {}
                Some(true) => {
                    let value = socket
                        .live
                        .source
                        .qualify_resident_map_origin(
                            descriptor,
                            *candidate.value(),
                            ResidentMapOriginRole::Value,
                            RelocationWordLocation::Root(0),
                        )
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    let word = value
                        .descriptor
                        .child(value.offset)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    return self.owner_value_word(socket, word);
                }
            }
        }
        let base = descriptor.store.borrowed_candidates(hash)?;
        for index in 0..base.len() {
            let candidate = base
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let stored = socket.persistent_value(candidate.key())?;
            match semantic_values_equal_bounded(
                socket,
                stored,
                key,
                key.root_value()?,
                SemanticEquality::Exact,
                work,
            )? {
                None => return Ok(RegionSetInlineMapQuery::Undecided),
                Some(false) => {}
                Some(true) => return Ok(RegionSetInlineMapQuery::Present(None)),
            }
        }
        Ok(RegionSetInlineMapQuery::Absent)
    }
}
