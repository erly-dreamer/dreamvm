//! Bounded map queries over one immutable read loan.

#![forbid(unsafe_code)]

use super::semantic_source::map_direct_hamt_semantic_rejection;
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

/// The semantic outcome of one complete nonmoving map-update cohort.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetInlineMapUpdate {
    /// The completed map, including an exact-value no-op.
    Updated {
        /// Owner-qualified result published with the cursor cohort.
        word: ExecutionWord,
    },
    /// An exact update proves one key absent.
    ExactKeyAbsent,
}

/// A key that is one machine word; it can only equal a stored immediate word.
enum ImmediateKey<'key> {
    Small(i64),
    Nil,
    Atom(crate::execution_word::persistent_map_store::SemanticAtom<'key>),
}

impl<'key> ImmediateKey<'key> {
    fn of<Object>(value: &SemanticValue<'key, Object>) -> Option<Self> {
        match value {
            SemanticValue::Scalar(SemanticScalar::Small(small)) => Some(Self::Small(small.value())),
            SemanticValue::Scalar(SemanticScalar::Atom(atom)) => Some(Self::Atom(*atom)),
            SemanticValue::Scalar(SemanticScalar::Nil) => Some(Self::Nil),
            _ => None,
        }
    }

    /// Canonical integers make a boxed stored key unequal to an immediate one.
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
                    Self::Atom(key_atom) => {
                        let entry = crate::atom_registry::resolve(index)
                            .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index })?;
                        match key_atom.registry_index() {
                            Some(key_index) => key_index == index,
                            None => entry.name() == key_atom.as_str(),
                        }
                    }
                    _ => false,
                },
                _ => false,
            },
        )
    }
}

/// Immediate value, loan-qualified resident word, or compound marker from a literal-map query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ActivatedInlineMapValue<'map> {
    Small(i64),
    Nil,
    Atom(&'map str),
    /// Existing value qualified by the destination read loan.
    Resident(ExecutionWord),
    Compound,
}

/// The decision of one bounded activated-literal map query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ActivatedInlineMapQuery<'map> {
    Present(ActivatedInlineMapValue<'map>),
    Absent,
    Undecided,
}

impl RegionSetTermReadLoan<'_> {
    /// Query an activated map and reuse a compound value already bound here.
    ///
    /// Returned resident words belong to this loan's original owner. Missing
    /// bindings keep the compound marker for the ordinary importing path.
    #[must_use]
    #[doc(hidden)]
    pub fn exact_activated_map_query_bounded<'map>(
        &self,
        map: &'map ActivatedModuleLiteralTermRef<'_>,
        key: RegionSetInlineMapKey<'_, '_>,
    ) -> ActivatedInlineMapQuery<'map> {
        if let RegionSetInlineMapKey::Resident(key) = key
            && !core::ptr::eq(self.owner, key.owner)
        {
            return ActivatedInlineMapQuery::Undecided;
        }
        let Ok(destination) = self.owner.live_header() else {
            return ActivatedInlineMapQuery::Undecided;
        };
        map.exact_map_query_bounded_in(key, Some(destination))
    }
}

impl<'map> ActivatedModuleLiteralTermRef<'map> {
    /// Decide whether this activated literal map holds `key`, and project an
    /// immediate value when present, without allocating or yielding.
    #[must_use]
    #[doc(hidden)]
    pub fn exact_map_query_bounded(
        &self,
        key: RegionSetInlineMapKey<'_, '_>,
    ) -> ActivatedInlineMapQuery<'_> {
        self.exact_map_query_bounded_in(key, None)
    }

    fn exact_map_query_bounded_in(
        &self,
        key: RegionSetInlineMapKey<'_, '_>,
        destination: Option<&RegionSetCore>,
    ) -> ActivatedInlineMapQuery<'_> {
        match key {
            RegionSetInlineMapKey::Resident(key) => key
                .semantic_source()
                .and_then(|key| self.activated_map_query_bounded(&key, destination)),
            RegionSetInlineMapKey::Activated(key) => {
                self.activated_map_query_bounded(key, destination)
            }
        }
        .unwrap_or(ActivatedInlineMapQuery::Undecided)
    }

    fn classify_inline_value<'a>(
        value: SemanticValue<'a, PreparedSemanticObject>,
    ) -> ActivatedInlineMapValue<'a> {
        match value {
            SemanticValue::Scalar(SemanticScalar::Small(small)) => {
                ActivatedInlineMapValue::Small(small.value())
            }
            SemanticValue::Scalar(SemanticScalar::Nil) => ActivatedInlineMapValue::Nil,
            SemanticValue::Scalar(SemanticScalar::Atom(name)) => {
                ActivatedInlineMapValue::Atom(name.as_str())
            }
            _ => ActivatedInlineMapValue::Compound,
        }
    }

    fn classify_bound_map_value<'a>(
        value: SemanticValue<'a, PreparedSemanticObject>,
        destination: Option<&RegionSetCore>,
        work: &mut InlineWork,
        origin: impl FnOnce(
            &mut InlineWork,
        ) -> Result<
            Option<(&'a ImmutableLiteralSourceOrigin, ResolvedFragmentRoot)>,
            PersistentMapRejection,
        >,
    ) -> Result<ActivatedInlineMapValue<'a>, PersistentMapRejection> {
        let value = Self::classify_inline_value(value);
        if value != ActivatedInlineMapValue::Compound {
            return Ok(value);
        }
        let Some(destination) = destination else {
            return Ok(value);
        };
        let Some((origin, root)) = origin(work)? else {
            return Ok(value);
        };
        Ok(destination
            .lookup_literal_area_origin(origin, root)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
            .map_or(value, ActivatedInlineMapValue::Resident))
    }

    fn activated_map_query_bounded<'a, Key>(
        &'a self,
        key: &Key,
        destination: Option<&RegionSetCore>,
    ) -> Result<ActivatedInlineMapQuery<'a>, PersistentMapRejection>
    where
        Key: ExactMapKeySemanticSource,
    {
        let mut work = InlineWork::without_nested_maps(INLINE_EXACT_WORK);
        let SemanticValue::Object(map_object) = self.root_value()? else {
            return Ok(ActivatedInlineMapQuery::Undecided);
        };
        let SemanticObjectHeader::Map { pair_count, .. } = self.object_header(map_object)? else {
            return Ok(ActivatedInlineMapQuery::Undecided);
        };
        if let Some(root_node) = self.map_hash_node(map_object)? {
            let key_root = key.root_value()?;
            let Some(hash) = semantic_hash_bounded(key, key_root, &mut work)? else {
                return Ok(ActivatedInlineMapQuery::Undecided);
            };
            let mut node = root_node;
            let mut depth = 0_usize;
            loop {
                if let Some(bitmap) = node.physical_bitmap() {
                    if depth >= 16 || !work.charge(1) {
                        return Ok(ActivatedInlineMapQuery::Undecided);
                    }
                    let route = ((hash >> (depth as u32 * 4)) & 0xf) as usize;
                    let bit = 1_u16 << route;
                    if bitmap & bit == 0 {
                        return Ok(ActivatedInlineMapQuery::Absent);
                    }
                    let index = (bitmap & bit.wrapping_sub(1)).count_ones() as usize;
                    match node.child(index) {
                        Some(crate::otp_hamt::OtpHamtHashChild::Node(child)) => {
                            node = child;
                            depth += 1;
                        }
                        Some(crate::otp_hamt::OtpHamtHashChild::Entry(entry)) => {
                            if !work.charge(1) {
                                return Ok(ActivatedInlineMapQuery::Undecided);
                            }
                            let stored = self.map_entry_value(entry.key())?;
                            return match semantic_values_equal_bounded(
                                self,
                                stored,
                                key,
                                key.root_value()?,
                                SemanticEquality::Exact,
                                &mut work,
                            )? {
                                None => Ok(ActivatedInlineMapQuery::Undecided),
                                Some(false) => Ok(ActivatedInlineMapQuery::Absent),
                                Some(true) => {
                                    let value = self.map_entry_value(entry.value())?;
                                    Ok(ActivatedInlineMapQuery::Present(
                                        Self::classify_bound_map_value(
                                            value,
                                            destination,
                                            &mut work,
                                            |work| {
                                                self.map_entry_literal_origin(entry.value(), work)
                                            },
                                        )?,
                                    ))
                                }
                            };
                        }
                        None => return Ok(ActivatedInlineMapQuery::Undecided),
                    }
                } else {
                    let count = node.child_count();
                    for index in 0..count {
                        if !work.charge(1) {
                            return Ok(ActivatedInlineMapQuery::Undecided);
                        }
                        let Some(crate::otp_hamt::OtpHamtHashChild::Entry(entry)) =
                            node.child(index)
                        else {
                            return Err(PersistentMapRejection::InvalidFragmentProjection);
                        };
                        let stored = self.map_entry_value(entry.key())?;
                        match semantic_values_equal_bounded(
                            self,
                            stored,
                            key,
                            key.root_value()?,
                            SemanticEquality::Exact,
                            &mut work,
                        )? {
                            None => return Ok(ActivatedInlineMapQuery::Undecided),
                            Some(false) => {}
                            Some(true) => {
                                let value = self.map_entry_value(entry.value())?;
                                return Ok(ActivatedInlineMapQuery::Present(
                                    Self::classify_bound_map_value(
                                        value,
                                        destination,
                                        &mut work,
                                        |work| self.map_entry_literal_origin(entry.value(), work),
                                    )?,
                                ));
                            }
                        }
                    }
                    return Ok(ActivatedInlineMapQuery::Absent);
                }
            }
        }
        if pair_count > INLINE_EXACT_WORK {
            return Ok(ActivatedInlineMapQuery::Undecided);
        }
        self.with_flat_map_view(map_object, |flat| {
            let immediate = ImmediateKey::of(&key.root_value()?);
            for pair in 0..pair_count {
                if !work.charge(1) {
                    return Ok(ActivatedInlineMapQuery::Undecided);
                }
                let stored = match &flat {
                    Some(flat) => flat.field(pair)?,
                    None => self.object_field_value(map_object, pair)?,
                };
                let equal = match (&immediate, &stored) {
                    (
                        Some(ImmediateKey::Small(k)),
                        SemanticValue::Scalar(SemanticScalar::Small(s)),
                    ) => *k == s.value(),
                    (Some(ImmediateKey::Nil), SemanticValue::Scalar(SemanticScalar::Nil)) => true,
                    (
                        Some(ImmediateKey::Atom(k)),
                        SemanticValue::Scalar(SemanticScalar::Atom(s)),
                    ) => *k == *s,
                    (Some(_), _) => false,
                    (None, _) => match semantic_values_equal_bounded(
                        self,
                        stored,
                        key,
                        key.root_value()?,
                        SemanticEquality::Exact,
                        &mut work,
                    )? {
                        Some(equal) => equal,
                        None => return Ok(ActivatedInlineMapQuery::Undecided),
                    },
                };
                if equal {
                    let value_index = pair_count
                        .checked_add(pair)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    let value = match &flat {
                        Some(flat) => flat.field(value_index)?,
                        None => self.object_field_value(map_object, value_index)?,
                    };
                    return Ok(ActivatedInlineMapQuery::Present(
                        Self::classify_bound_map_value(value, destination, &mut work, |work| {
                            self.map_field_literal_origin(map_object, value_index, work)
                        })?,
                    ));
                }
            }
            Ok(ActivatedInlineMapQuery::Absent)
        })
    }
}

impl RegionSetTermRef<'_> {
    /// Decide whether this map holds `key`, and where its value is, without
    /// yielding.
    ///
    /// Flat maps are scanned completely, as OTP does, so absence is certified.
    /// A HAMT map hashes the key with the engine's own hash and walks the
    /// checked collision route. Everything the bound or the
    /// representation does not settle is `Undecided`; the call allocates
    /// nothing and changes nothing, so the resumable query can start fresh.
    #[must_use]
    #[doc(hidden)]
    pub fn exact_map_query_bounded(
        &self,
        key: RegionSetInlineMapKey<'_, '_>,
    ) -> RegionSetInlineMapQuery {
        let result = match key {
            RegionSetInlineMapKey::Resident(key) => {
                if !core::ptr::eq(self.owner, key.owner) {
                    return RegionSetInlineMapQuery::Undecided;
                }
                if let Ok(core) = self.owner.live_header()
                    && core.validate_geometry().is_ok()
                {
                    match direct_fast_ops::exact_map_lookup_in_owner(
                        self.owner,
                        core,
                        self.word,
                        DirectMapProbeKey::Resident(key.word),
                        true,
                    ) {
                        DirectMapLookupOutcome::Matched(Some(value)) => {
                            return RegionSetInlineMapQuery::Present(Some(value));
                        }
                        DirectMapLookupOutcome::Absent => return RegionSetInlineMapQuery::Absent,
                        DirectMapLookupOutcome::Fallback
                        | DirectMapLookupOutcome::Matched(None) => {}
                    }
                }
                self.semantic_source().and_then(|map_live| {
                    let socket = SocketMessageSource { live: map_live };
                    let key_live = LiveRegionSemanticSource::from_open_source(
                        self.owner,
                        &socket.live.source,
                        key.word,
                    )?;
                    self.map_query_bounded_with_socket(&socket, &key_live, Some(key.word))
                })
            }
            RegionSetInlineMapKey::Activated(key) => self.semantic_source().and_then(|map_live| {
                let socket = SocketMessageSource { live: map_live };
                self.map_query_bounded_with_socket(&socket, key, None)
            }),
        };
        result.unwrap_or(RegionSetInlineMapQuery::Undecided)
    }

    fn map_query_bounded_with_socket<Key>(
        &self,
        socket: &SocketMessageSource<'_>,
        key: &Key,
        resident_key_word: Option<ExecutionWord>,
    ) -> Result<RegionSetInlineMapQuery, PersistentMapRejection>
    where
        Key: ExactMapKeySemanticSource,
    {
        let mut work = InlineWork::without_nested_maps(INLINE_EXACT_WORK);
        let decoded = self
            .word
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
        match decoded {
            DecodedExecutionWord::Direct(reference) => {
                if reference.kind() != DirectKind::Boxed {
                    return Ok(RegionSetInlineMapQuery::Undecided);
                }
                let (space, start, kind) = socket
                    .live
                    .source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                if kind != DirectKind::Boxed {
                    return Ok(RegionSetInlineMapQuery::Undecided);
                }
                let Some(view) = DirectMapAllocationView::at(&socket.live.source, space, start)
                    .map_err(map_direct_hamt_semantic_rejection)?
                else {
                    return Ok(RegionSetInlineMapQuery::Undecided);
                };
                if view.is_private() {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let object = LiveResidentSemanticObject::Direct { space, start };
                match view.kind() {
                    DirectMapAllocationKind::FlatMap { pair_count } => self
                        .resident_flat_map_query_bounded(
                            socket,
                            object,
                            pair_count,
                            key,
                            resident_key_word,
                            &mut work,
                        ),
                    DirectMapAllocationKind::HamtHead { .. } => self
                        .resident_hamt_map_query_bounded(
                            socket,
                            object,
                            key,
                            resident_key_word,
                            &mut work,
                        ),
                    DirectMapAllocationKind::Bitmap { .. }
                    | DirectMapAllocationKind::Leaf
                    | DirectMapAllocationKind::Collision { .. } => {
                        Ok(RegionSetInlineMapQuery::Undecided)
                    }
                }
            }
            DecodedExecutionWord::External(reference) => {
                let location = RelocationWordLocation::Root(reference.word_offset() as usize);
                if reference.kind() == ExternalKind::Boxed
                    && let Ok((slot, area)) =
                        socket.live.source.literal_area_binding(reference, location)
                {
                    let Some(root) = area.resolve_external_root(reference) else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    if area
                        .fragment_storage()
                        .is_private_map_allocation(root)
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                    match root.shape() {
                        FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                            let Some(kind) = LiteralAreaMapAllocationView::public_value_kind(
                                &socket.live.source,
                                reference,
                                location,
                            )
                            .map_err(map_direct_hamt_semantic_rejection)?
                            else {
                                return Ok(RegionSetInlineMapQuery::Undecided);
                            };
                            let object = LiveResidentSemanticObject::LiteralArea {
                                reference,
                                generation: slot.generation,
                            };
                            return match kind {
                                DirectMapAllocationKind::FlatMap { pair_count } => self
                                    .resident_flat_map_query_bounded(
                                        socket,
                                        object,
                                        pair_count,
                                        key,
                                        resident_key_word,
                                        &mut work,
                                    ),
                                DirectMapAllocationKind::HamtHead { .. } => self
                                    .resident_hamt_map_query_bounded(
                                        socket,
                                        object,
                                        key,
                                        resident_key_word,
                                        &mut work,
                                    ),
                                _ => Ok(RegionSetInlineMapQuery::Undecided),
                            };
                        }
                        _ => return Ok(RegionSetInlineMapQuery::Undecided),
                    }
                }
                LiveRegionSemanticSource::qualified_descriptor(
                    self.owner,
                    &socket.live.source,
                    reference,
                )?;
                Ok(RegionSetInlineMapQuery::Undecided)
            }
            _ => Ok(RegionSetInlineMapQuery::Undecided),
        }
    }

    fn resident_flat_map_query_bounded<Key>(
        &self,
        socket: &SocketMessageSource<'_>,
        object: LiveResidentSemanticObject,
        pair_count: usize,
        key: &Key,
        resident_key_word: Option<ExecutionWord>,
        work: &mut InlineWork,
    ) -> Result<RegionSetInlineMapQuery, PersistentMapRejection>
    where
        Key: ExactMapKeySemanticSource,
    {
        enum FlatMapBacking<'a> {
            Direct {
                space: DirectSpace,
                start: usize,
            },
            Literal {
                view: LiteralAreaObjectView<'a>,
                location: RelocationWordLocation,
            },
        }

        enum FlatMapKeys<'a> {
            Direct {
                space: DirectSpace,
                start: usize,
            },
            Literal {
                view: LiteralAreaObjectView<'a>,
                location: RelocationWordLocation,
            },
        }

        if pair_count == 0 {
            return Ok(RegionSetInlineMapQuery::Absent);
        }
        let (map_backing, key_tuple) = match object {
            LiveResidentSemanticObject::Direct { space, start } => {
                let key_tuple = socket
                    .live
                    .source
                    .word(space, start + 2)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .decode_execution()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
                (FlatMapBacking::Direct { space, start }, key_tuple)
            }
            LiveResidentSemanticObject::LiteralArea {
                reference,
                generation,
            } => {
                let location = RelocationWordLocation::Root(reference.word_offset() as usize);
                let view = LiteralAreaObjectView::at(&socket.live.source, reference, location)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                if view.generation() != generation
                    || view.shape() != FragmentObjectShape::FlatMap
                    || view.physical_words() != 3 + pair_count
                {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let key_tuple = view
                    .execution_value(view.words()[2], location)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                (FlatMapBacking::Literal { view, location }, key_tuple)
            }
            LiveResidentSemanticObject::Descriptor(_) => {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
        };

        let keys = match key_tuple
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
        {
            DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Boxed => {
                let (space, start, kind) = socket
                    .live
                    .source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                if kind != DirectKind::Boxed {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let ObjectStorageControl::Header(header) = socket
                    .live
                    .source
                    .word(space, start)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .decode_control()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                if header.kind() != ObjectKind::Tuple
                    || usize::try_from(header.payload_words()).ok() != Some(pair_count)
                {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                FlatMapKeys::Direct { space, start }
            }
            DecodedExecutionWord::External(reference)
                if reference.kind() == ExternalKind::Boxed =>
            {
                let location = RelocationWordLocation::Root(reference.word_offset() as usize);
                let view = LiteralAreaObjectView::at(&socket.live.source, reference, location)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                if view.shape() != FragmentObjectShape::Tuple
                    || view.physical_words() != 1 + pair_count
                {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                FlatMapKeys::Literal { view, location }
            }
            _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
        };

        let key_root = key.root_value()?;
        let immediate = ImmediateKey::of(&key_root);
        for pair in 0..pair_count {
            if !work.charge(1) {
                return Ok(RegionSetInlineMapQuery::Undecided);
            }
            let key_word = match &keys {
                FlatMapKeys::Direct { space, start } => socket
                    .live
                    .source
                    .word(*space, *start + 1 + pair)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .decode_execution()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?,
                FlatMapKeys::Literal { view, location } => view
                    .public_value_at(1 + pair, *location)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
            };
            let equal = match &immediate {
                Some(imm) => imm.matches(key_word)?,
                None => match resident_key_word {
                    Some(probe_word) => match exact_equality::equal_resident_direct_bounded(
                        self.owner,
                        &socket.live.source,
                        key_word,
                        probe_word,
                        work,
                    )? {
                        None => return Ok(RegionSetInlineMapQuery::Undecided),
                        Some(equal) => equal,
                    },
                    None => {
                        let stored = socket.word_value(key_word)?;
                        match semantic_values_equal_bounded(
                            socket,
                            stored,
                            key,
                            key.root_value()?,
                            SemanticEquality::Exact,
                            work,
                        )? {
                            None => return Ok(RegionSetInlineMapQuery::Undecided),
                            Some(equal) => equal,
                        }
                    }
                },
            };
            if equal {
                let value_word = match &map_backing {
                    FlatMapBacking::Direct { space, start } => socket
                        .live
                        .source
                        .word(*space, *start + 3 + pair)
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                        .decode_execution()
                        .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?,
                    FlatMapBacking::Literal { view, location } => view
                        .execution_value(view.words()[3 + pair], *location)
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                };
                return self.owner_value_word(socket, value_word);
            }
        }
        Ok(RegionSetInlineMapQuery::Absent)
    }

    fn resident_hamt_map_query_bounded<Key>(
        &self,
        socket: &SocketMessageSource<'_>,
        object: LiveResidentSemanticObject,
        key: &Key,
        resident_key_word: Option<ExecutionWord>,
        work: &mut InlineWork,
    ) -> Result<RegionSetInlineMapQuery, PersistentMapRejection>
    where
        Key: ExactMapKeySemanticSource,
    {
        let key_root = key.root_value()?;
        let Some(hash) = semantic_hash_bounded(key, key_root, work)? else {
            return Ok(RegionSetInlineMapQuery::Undecided);
        };
        let Some((root, _)) = socket
            .live
            .direct_hamt_root(LiveSemanticObject::Resident(object))?
        else {
            return Ok(RegionSetInlineMapQuery::Undecided);
        };
        let route = direct_hamt_point_route_from_node(
            &socket.live.source,
            root,
            MapKeyHash64::from_raw(hash),
        )
        .map_err(map_direct_hamt_semantic_rejection)?;
        for candidate in 0..route.candidate_count() {
            if !work.charge(1) {
                return Ok(RegionSetInlineMapQuery::Undecided);
            }
            let candidate_word = route
                .candidate_key(&socket.live.source, candidate)
                .map_err(map_direct_hamt_semantic_rejection)?;
            let matched = if let Some(probe_word) = resident_key_word {
                exact_equality::equal_resident_direct_bounded(
                    self.owner,
                    &socket.live.source,
                    candidate_word,
                    probe_word,
                    work,
                )?
            } else {
                let stored = socket.word_value(candidate_word)?;
                semantic_values_equal_bounded(
                    socket,
                    stored,
                    key,
                    key.root_value()?,
                    SemanticEquality::Exact,
                    work,
                )?
            };
            match matched {
                None => return Ok(RegionSetInlineMapQuery::Undecided),
                Some(false) => {}
                Some(true) => {
                    let value_word = route
                        .candidate_value(&socket.live.source, candidate)
                        .map_err(map_direct_hamt_semantic_rejection)?;
                    return self.owner_value_word(socket, value_word);
                }
            }
        }
        Ok(RegionSetInlineMapQuery::Absent)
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
}
