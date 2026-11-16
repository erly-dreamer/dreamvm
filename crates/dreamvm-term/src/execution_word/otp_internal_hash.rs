//! ERTS 29.0.5 internal-hash stream for qualified semantic values.
//!
//! Pinned OTP hashes map keys using `erts_map_hash(key)`, which forwards to
//! `erts_internal_hash(key)`. Immediate terms take the fast path `ihash_mix64(tagged)`,
//! while non-immediates traverse a streaming hash state (`alpha`, `beta`, `ticks`)
//! with MurmurHash3-style mixing. Store and resident sources project their
//! actual typed large-map nodes. External funs retain a local hash because
//! OTP hashes an instance-local Export pointer; cross-VM route identity is
//! not defined for that family.

use core::cell::RefCell;
use core::hash::{BuildHasherDefault, Hash, Hasher};
use core::mem::size_of;
use smallvec::SmallVec;
use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;

#[cfg(test)]
use crate::otp_hamt::Entry as OtpHamtEntry;
use crate::otp_hamt::{MapKeyHasher64, OtpHamtHashChild, OtpHamtHashNode, OtpHamtHashNodeTag};

use super::fragment_lifecycle::{
    JoinedFragmentExternalIdentityNumericRef, JoinedFragmentExternalIdentitySemantic,
};
use super::persistent_map::PersistentRoot;
use super::persistent_map_store::{
    ExactMapKeySemanticSource, PersistentMapRejection, ResidentMapHashChild,
    ResidentMapHashChildKind, ResidentMapHashNode, SemanticBinary, SemanticCanonicalIdentity,
    SemanticLocalIdentity, SemanticObjectHeader, SemanticResourceIdentity, SemanticScalar,
    SemanticValue, SemanticWorkspaceBudget, reserve_semantic_table_with_budget,
    reserve_semantic_vec_with_budget,
};

/// A checked route into one immutable Store's actual HAMT. The map object
/// remains the source authority; no Store pointer is kept in a work task.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) struct OtpMapHashPath {
    packed: u64,
    depth: u8,
}

impl OtpMapHashPath {
    pub(super) const ROOT: Self = Self {
        packed: 0,
        depth: 0,
    };

    pub(super) fn child(self, index: usize) -> Result<Self, PersistentMapRejection> {
        if index >= 16 || self.depth >= 16 {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "OTP hash child path exceeds a 64-bit HAMT",
            });
        }
        Ok(Self {
            packed: self.packed | ((index as u64) << (u32::from(self.depth) * 4)),
            depth: self.depth + 1,
        })
    }

    pub(super) fn resolve<'source>(
        self,
        root: OtpHamtHashNode<'source, PersistentRoot, PersistentRoot>,
    ) -> Result<OtpHamtHashNode<'source, PersistentRoot, PersistentRoot>, PersistentMapRejection>
    {
        let mut node = root;
        for level in 0..self.depth {
            let index = ((self.packed >> (u32::from(level) * 4)) & 15) as usize;
            let Some(OtpHamtHashChild::Node(child)) = node.child(index) else {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            };
            node = child;
        }
        Ok(node)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OtpHashEntryRole {
    Key,
    Value,
}

/// Deferred source position, never a borrowed value from the current loan.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) enum OtpHashValueLocation<Object, Position = ()> {
    BorrowedRoot,
    Source(Position),
    Field {
        object: Object,
        index: usize,
    },
    StoreEntry {
        map: Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    },
    ResidentEntry {
        node: ResidentMapHashNode<Object>,
        index: usize,
        role: OtpHashEntryRole,
    },
}

/// One event in OTP's continuous alpha/beta/ticks stream. The original
/// semantic workspace retains these tasks across refused bulk publication.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) enum OtpHashTask<Object, Position = ()> {
    RootValue(OtpHashValueLocation<Object, Position>),
    Value(OtpHashValueLocation<Object, Position>),
    ExitObject(Object),
    CdrMarker,
    StoreCollisionEntry {
        map: Object,
        path: OtpMapHashPath,
        index: usize,
    },
    ResidentCollisionEntry {
        node: ResidentMapHashNode<Object>,
        index: usize,
    },
    Fields {
        object: Object,
        next: usize,
        count: usize,
        map_pairs: Option<usize>,
        override_position: Option<Position>,
    },
    StoreChild {
        map: Object,
        path: OtpMapHashPath,
        next: usize,
    },
    ResidentChild {
        node: ResidentMapHashNode<Object>,
        next: usize,
    },
    ConsPair {
        object: Option<Object>,
        head: OtpHashValueLocation<Object, Position>,
        tail: OtpHashValueLocation<Object, Position>,
    },
    StringScan {
        first_object: Option<Object>,
        first_tail: OtpHashValueLocation<Object, Position>,
        current_tail: OtpHashValueLocation<Object, Position>,
        packed: u32,
        packed_len: u8,
        consumed_tail: usize,
    },
    StringRelease {
        first_object: Option<Object>,
        release_tail: OtpHashValueLocation<Object, Position>,
        remaining: usize,
        resume_tail: OtpHashValueLocation<Object, Position>,
    },
    BigIntChunk {
        value: OtpHashValueLocation<Object, Position>,
        next: usize,
    },
    BinaryChunk {
        value: OtpHashValueLocation<Object, Position>,
        next_byte: u64,
    },
}

impl<Object, Position: Copy + PartialEq> OtpHashTask<Object, Position> {
    pub(super) fn replace_source_position(&mut self, from: Position, to: Position) -> bool {
        let replace = |location: &mut OtpHashValueLocation<Object, Position>| {
            if matches!(location, OtpHashValueLocation::Source(position) if *position == from) {
                *location = OtpHashValueLocation::Source(to);
                true
            } else {
                false
            }
        };
        match self {
            Self::RootValue(location)
            | Self::Value(location)
            | Self::BigIntChunk {
                value: location, ..
            }
            | Self::BinaryChunk {
                value: location, ..
            } => replace(location),
            Self::ConsPair { head, tail, .. } => {
                let first = replace(head);
                replace(tail) || first
            }
            Self::StringScan {
                first_tail,
                current_tail,
                ..
            } => {
                let first = replace(first_tail);
                replace(current_tail) || first
            }
            Self::StringRelease {
                release_tail,
                resume_tail,
                ..
            } => {
                let first = replace(release_tail);
                replace(resume_tail) || first
            }
            Self::Fields {
                override_position: Some(position),
                ..
            } if *position == from => {
                *position = to;
                true
            }
            _ => false,
        }
    }
}

/// Resolves only the extra positions needed by a yielding lexical source.
/// Ordinary semantic sources use their existing object field projection.
pub(super) trait OtpHashPositionResolver<Source: ExactMapKeySemanticSource + ?Sized> {
    type Position: Copy;

    fn value<'source>(
        &self,
        source: &'source Source,
        position: Self::Position,
    ) -> Result<SemanticValue<'source, Source::Object>, PersistentMapRejection>;

    fn field(
        &self,
        object: Source::Object,
        index: usize,
    ) -> OtpHashValueLocation<Source::Object, Self::Position>;
}

pub(super) struct OtpDirectPositions;

impl<Source: ExactMapKeySemanticSource + ?Sized> OtpHashPositionResolver<Source>
    for OtpDirectPositions
{
    type Position = ();

    fn value<'source>(
        &self,
        _source: &'source Source,
        _position: (),
    ) -> Result<SemanticValue<'source, Source::Object>, PersistentMapRejection> {
        Err(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn field(&self, object: Source::Object, index: usize) -> OtpHashValueLocation<Source::Object> {
        OtpHashValueLocation::Field { object, index }
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) enum OtpHashVisit {
    Visiting,
    Done,
}

#[derive(Default)]
#[cfg_attr(test, derive(Clone, Debug, PartialEq, Eq))]
pub(super) struct OtpHashReport {
    pub(super) unique_objects: usize,
    pub(super) maps_seen: bool,
    pub(super) field_visits: u64,
    pub(super) maximum_object_arity: usize,
    pub(super) task_peak_len: usize,
    pub(super) task_capacity: usize,
    pub(super) visit_capacity: usize,
    pub(super) known_payload_bytes: usize,
    pub(super) mix_ticks: u64,
}

#[cfg_attr(test, derive(Clone, Debug, PartialEq, Eq))]
pub(super) struct OtpHashStream {
    hasher: OtpInternalHasher,
    report: OtpHashReport,
}

impl Default for OtpHashStream {
    fn default() -> Self {
        Self {
            hasher: OtpInternalHasher::new(0),
            report: OtpHashReport::default(),
        }
    }
}

pub(super) enum OtpHashStep {
    Pending,
    NeedCapacity {
        required_tasks: usize,
        required_seen: usize,
    },
    Done {
        hash: u64,
        report: OtpHashReport,
    },
}

/// The retained lexical workspace grows before its sealed phase. Inline
/// queries use fixed stack storage and decline when these same bounds fill.
pub(super) trait OtpTaskBuffer<Task> {
    fn len(&self) -> usize;
    fn capacity(&self) -> usize;
    fn last(&self) -> Option<&Task>;
    fn pop(&mut self) -> Option<Task>;
    fn push(&mut self, task: Task);
    fn reserve(
        &mut self,
        additional: usize,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection>;
}

impl<Task> OtpTaskBuffer<Task> for Vec<Task> {
    fn len(&self) -> usize {
        Vec::len(self)
    }
    fn capacity(&self) -> usize {
        Vec::capacity(self)
    }
    fn last(&self) -> Option<&Task> {
        self.as_slice().last()
    }
    fn pop(&mut self) -> Option<Task> {
        Vec::pop(self)
    }
    fn push(&mut self, task: Task) {
        Vec::push(self, task);
    }
    fn reserve(
        &mut self,
        additional: usize,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        reserve_semantic_vec_with_budget(self, additional, true, "OTP internal hash tasks", budget)
    }
}

impl<Task, const N: usize> OtpTaskBuffer<Task> for SmallVec<[Task; N]>
where
    [Task; N]: smallvec::Array<Item = Task>,
{
    fn len(&self) -> usize {
        SmallVec::len(self)
    }
    fn capacity(&self) -> usize {
        SmallVec::capacity(self)
    }
    fn last(&self) -> Option<&Task> {
        self.as_slice().last()
    }
    fn pop(&mut self) -> Option<Task> {
        SmallVec::pop(self)
    }
    fn push(&mut self, task: Task) {
        assert!(
            self.len() < self.capacity(),
            "inline OTP task bound was preflighted"
        );
        SmallVec::push(self, task);
    }
    fn reserve(
        &mut self,
        _additional: usize,
        _budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        Err(PersistentMapRejection::SemanticContract {
            message: "inline OTP hash task growth",
        })
    }
}

pub(super) trait OtpVisitBuffer<Object> {
    fn len(&self) -> usize;
    fn capacity(&self) -> usize;
    fn contains_key(&self, object: &Object) -> bool;
    fn get(&self, object: &Object) -> Option<&OtpHashVisit>;
    fn get_mut(&mut self, object: &Object) -> Option<&mut OtpHashVisit>;
    fn insert(&mut self, object: Object, state: OtpHashVisit);
    fn reserve(
        &mut self,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection>;
    fn needs_growth_for_unvisited(&self, _object: &Object) -> bool {
        self.len() >= self.capacity()
    }
    fn required_seen_for_unvisited(
        &self,
        _object: &Object,
    ) -> Result<usize, PersistentMapRejection> {
        self.len()
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)
    }
    fn reserve_for_unvisited(
        &mut self,
        _object: &Object,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        self.reserve(budget)
    }
    fn capacity_bytes(&self) -> Option<usize> {
        self.capacity()
            .checked_mul(size_of::<(Object, OtpHashVisit)>())
    }
}

impl<Object: Eq + Hash, S: core::hash::BuildHasher> OtpVisitBuffer<Object>
    for HashMap<Object, OtpHashVisit, S>
{
    fn len(&self) -> usize {
        HashMap::len(self)
    }
    fn capacity(&self) -> usize {
        HashMap::capacity(self)
    }
    fn contains_key(&self, object: &Object) -> bool {
        HashMap::contains_key(self, object)
    }
    fn get(&self, object: &Object) -> Option<&OtpHashVisit> {
        HashMap::get(self, object)
    }
    fn get_mut(&mut self, object: &Object) -> Option<&mut OtpHashVisit> {
        HashMap::get_mut(self, object)
    }
    fn insert(&mut self, object: Object, state: OtpHashVisit) {
        HashMap::insert(self, object, state);
    }
    fn reserve(
        &mut self,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        reserve_semantic_table_with_budget(self, 1, "OTP internal hash visits", budget)
    }
}

impl<Object: Eq, const N: usize> OtpVisitBuffer<Object> for SmallVec<[(Object, OtpHashVisit); N]>
where
    [(Object, OtpHashVisit); N]: smallvec::Array<Item = (Object, OtpHashVisit)>,
{
    fn len(&self) -> usize {
        SmallVec::len(self)
    }
    fn capacity(&self) -> usize {
        SmallVec::capacity(self)
    }
    fn contains_key(&self, object: &Object) -> bool {
        self.iter().any(|(key, _)| key == object)
    }
    fn get(&self, object: &Object) -> Option<&OtpHashVisit> {
        self.iter()
            .find(|(key, _)| key == object)
            .map(|(_, state)| state)
    }
    fn get_mut(&mut self, object: &Object) -> Option<&mut OtpHashVisit> {
        self.iter_mut()
            .find(|(key, _)| key == object)
            .map(|(_, state)| state)
    }
    fn insert(&mut self, object: Object, state: OtpHashVisit) {
        assert!(
            self.len() < self.capacity(),
            "inline OTP visit bound was preflighted"
        );
        SmallVec::push(self, (object, state));
    }
    fn reserve(
        &mut self,
        _budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        Err(PersistentMapRejection::SemanticContract {
            message: "inline OTP hash visit growth",
        })
    }
}

fn reserve_otp_tasks<Object, Position, Tasks>(
    tasks: &mut Tasks,
    additional: usize,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection>
where
    Tasks: OtpTaskBuffer<OtpHashTask<Object, Position>>,
{
    if tasks
        .len()
        .checked_add(additional)
        .ok_or(PersistentMapRejection::CounterOverflow)?
        > tasks.capacity()
    {
        if !allow_growth {
            return Err(PersistentMapRejection::SemanticContract {
                message: "prepared OTP hash task capacity",
            });
        }
        tasks.reserve(additional, budget)?;
    }
    Ok(())
}

fn reserve_otp_visit<Object, Visited>(
    visited: &mut Visited,
    object: &Object,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection>
where
    Visited: OtpVisitBuffer<Object>,
{
    if visited.needs_growth_for_unvisited(object) {
        if !allow_growth {
            return Err(PersistentMapRejection::SemanticContract {
                message: "prepared OTP hash visit capacity",
            });
        }
        visited.reserve_for_unvisited(object, budget)?;
    }
    Ok(())
}

fn otp_hash_store_node<'source, Source: ExactMapKeySemanticSource + ?Sized>(
    source: &'source Source,
    map: Source::Object,
    path: OtpMapHashPath,
) -> Result<OtpHamtHashNode<'source, PersistentRoot, PersistentRoot>, PersistentMapRejection> {
    let root = source
        .map_hash_node(map)?
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
    path.resolve(root)
}

fn otp_with_value_at<'source, Source, Resolver, Output>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    location: &OtpHashValueLocation<Source::Object, Resolver::Position>,
    inspect: impl FnOnce(
        &SemanticValue<'source, Source::Object>,
    ) -> Result<Output, PersistentMapRejection>,
) -> Result<Output, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
{
    match location {
        OtpHashValueLocation::BorrowedRoot => {
            inspect(root_override.ok_or(PersistentMapRejection::InvalidFragmentProjection)?)
        }
        OtpHashValueLocation::Source(position) => inspect(&resolver.value(source, *position)?),
        OtpHashValueLocation::Field { object, index } => {
            inspect(&source.object_field_value(*object, *index)?)
        }
        OtpHashValueLocation::StoreEntry {
            map,
            path,
            index,
            role,
        } => inspect(&source.map_hash_entry_at(*map, *path, *index, *role)?),
        OtpHashValueLocation::ResidentEntry { node, index, role } => {
            let ResidentMapHashChild::Entry { key, value } =
                source.resident_map_hash_child(*node, *index)?
            else {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            };
            inspect(match role {
                OtpHashEntryRole::Key => &key,
                OtpHashEntryRole::Value => &value,
            })
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "hash event custody stays explicit"
)]
fn otp_stream_preflight<'source, Source, Resolver, Tasks, Visited>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    task: OtpHashTask<Source::Object, Resolver::Position>,
    tasks: &mut Tasks,
    visited: &mut Visited,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<Option<(usize, usize)>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
    Visited: OtpVisitBuffer<Source::Object>,
{
    let (pushes, new_visit_object) = match task {
        OtpHashTask::RootValue(location) | OtpHashTask::Value(location) => {
            otp_with_value_at(source, root_override, resolver, &location, |value| {
                Ok(match value {
                    SemanticValue::Scalar(
                        SemanticScalar::BigInt(_) | SemanticScalar::Binary(_),
                    ) => (1, None),
                    SemanticValue::Scalar(_) => (0, None),
                    SemanticValue::Object(object) => {
                        let header = source.object_header(*object)?;
                        let pushes = if matches!(header, SemanticObjectHeader::Cons) {
                            1
                        } else {
                            2
                        };
                        (pushes, (!visited.contains_key(object)).then_some(*object))
                    }
                })
            })?
        }
        OtpHashTask::ExitObject(_) | OtpHashTask::CdrMarker => (0, None),
        OtpHashTask::Fields { .. } => (2, None),
        OtpHashTask::StoreChild { .. } | OtpHashTask::ResidentChild { .. } => (3, None),
        OtpHashTask::ConsPair { .. } => (4, None),
        OtpHashTask::StringScan { current_tail, .. } => {
            let new_visit =
                otp_with_value_at(source, root_override, resolver, &current_tail, |value| {
                    let SemanticValue::Object(object) = value else {
                        return Ok(None);
                    };
                    if !matches!(source.object_header(*object)?, SemanticObjectHeader::Cons) {
                        return Ok(None);
                    }
                    Ok((source.object_field_small_byte(*object, 0)?.is_some()
                        && !visited.contains_key(object))
                    .then_some(*object))
                })?;
            (1, new_visit)
        }
        OtpHashTask::StringRelease { .. }
        | OtpHashTask::BigIntChunk { .. }
        | OtpHashTask::BinaryChunk { .. }
        | OtpHashTask::StoreCollisionEntry { .. }
        | OtpHashTask::ResidentCollisionEntry { .. } => (1, None),
    };
    let required_tasks = tasks
        .len()
        .checked_sub(1)
        .and_then(|len| len.checked_add(pushes))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let visit_needs_growth = new_visit_object
        .as_ref()
        .is_some_and(|object| visited.needs_growth_for_unvisited(object));
    if required_tasks <= tasks.capacity() && !visit_needs_growth {
        return Ok(None);
    }
    if !allow_growth {
        let required_seen = match new_visit_object.as_ref() {
            Some(object) if visit_needs_growth => visited.required_seen_for_unvisited(object)?,
            _ => visited.len(),
        };
        return Ok(Some((required_tasks, required_seen)));
    }
    if required_tasks > tasks.capacity() {
        reserve_otp_tasks(
            tasks,
            required_tasks.saturating_sub(tasks.len()),
            true,
            budget,
        )?;
    }
    if let Some(object) = new_visit_object.as_ref()
        && visit_needs_growth
    {
        reserve_otp_visit(visited, object, true, budget)?;
    }
    Ok(None)
}

fn otp_stream_push_location<'source, Source, Resolver, Tasks>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    location: OtpHashValueLocation<Source::Object, Resolver::Position>,
) -> Result<(), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
{
    let immediate = match location {
        OtpHashValueLocation::ResidentEntry { node, index, role } => {
            source.resident_map_hash_entry_immediate_word(node, index, role)?
        }
        _ => otp_with_value_at(source, root_override, resolver, &location, |value| {
            if is_immediate_value(value) {
                Ok(Some(otp_immediate_value_word(value)?))
            } else {
                Ok(None)
            }
        })?,
    };
    if let Some(word) = immediate {
        stream.hasher.mix_immediate(word);
    } else {
        stream.hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
        tasks.push(OtpHashTask::Value(location));
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "hash event custody stays explicit"
)]
fn otp_stream_process_value<'source, Source, Resolver, Tasks, Visited>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    visited: &mut Visited,
    location: OtpHashValueLocation<Source::Object, Resolver::Position>,
    root: bool,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<Option<u64>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
    Visited: OtpVisitBuffer<Source::Object>,
{
    otp_with_value_at(source, root_override, resolver, &location, |value| {
        match value {
            SemanticValue::Scalar(scalar) if is_immediate_scalar(scalar) => {
                let word = otp_immediate_word(scalar)?;
                if root {
                    return Ok(Some(otp_ihash_mix64(word)));
                }
                stream.hasher.mix_immediate(word);
            }
            SemanticValue::Scalar(SemanticScalar::BigInt(big)) => {
                let count = u32::try_from(big.limb_count())
                    .map_err(|_| PersistentMapRejection::CounterOverflow)?;
                let tag = if big.negative() {
                    IHASH_TYPE_NEG_BIGNUM
                } else {
                    IHASH_TYPE_POS_BIGNUM
                };
                stream.hasher.mix_alpha_2f32(tag as u32, count);
                if count != 0 {
                    tasks.push(OtpHashTask::BigIntChunk {
                        value: location,
                        next: 0,
                    });
                }
            }
            SemanticValue::Scalar(SemanticScalar::Binary(binary)) => {
                stream.hasher.mix_alpha(IHASH_TYPE_BINARY);
                stream.hasher.mix_beta(binary.bit_len());
                if binary.bit_len() != 0 {
                    tasks.push(OtpHashTask::BinaryChunk {
                        value: location,
                        next_byte: 0,
                    });
                }
            }
            SemanticValue::Scalar(scalar) => {
                otp_mix_non_immediate_scalar(&mut stream.hasher, scalar)?;
            }
            SemanticValue::Object(object) => {
                let header = source.object_header(*object)?;
                otp_enter_object(
                    visited,
                    *object,
                    header.value_count(),
                    &mut stream.report,
                    allow_growth,
                    budget,
                )?;
                match header {
                    SemanticObjectHeader::Tuple { arity } => {
                        stream.hasher.mix_alpha(IHASH_TYPE_TUPLE);
                        stream.hasher.mix_beta(arity as u64);
                        if arity == 0 {
                            otp_exit_object(visited, *object)?;
                        } else {
                            tasks.push(OtpHashTask::ExitObject(*object));
                            tasks.push(OtpHashTask::Fields {
                                object: *object,
                                next: 0,
                                count: arity,
                                map_pairs: None,
                                override_position: None,
                            });
                        }
                    }
                    SemanticObjectHeader::Cons => tasks.push(OtpHashTask::ConsPair {
                        object: Some(*object),
                        head: resolver.field(*object, 0),
                        tail: resolver.field(*object, 1),
                    }),
                    SemanticObjectHeader::Map {
                        pair_count,
                        field_count,
                    } => {
                        stream.report.maps_seen = true;
                        if source.map_hash_node(*object)?.is_some() {
                            tasks.push(OtpHashTask::ExitObject(*object));
                            tasks.push(OtpHashTask::StoreChild {
                                map: *object,
                                path: OtpMapHashPath::ROOT,
                                next: 0,
                            });
                        } else if let Some(node) = source.resident_map_hash_node(*object)? {
                            tasks.push(OtpHashTask::ExitObject(*object));
                            tasks.push(OtpHashTask::ResidentChild { node, next: 0 });
                        } else {
                            let expected = pair_count
                                .checked_mul(2)
                                .ok_or(PersistentMapRejection::CounterOverflow)?;
                            if expected != field_count {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            }
                            stream.hasher.mix_alpha(IHASH_TYPE_FLATMAP);
                            stream.hasher.mix_beta(pair_count as u64);
                            if field_count == 0 {
                                otp_exit_object(visited, *object)?;
                            } else {
                                tasks.push(OtpHashTask::ExitObject(*object));
                                tasks.push(OtpHashTask::Fields {
                                    object: *object,
                                    next: 0,
                                    count: field_count,
                                    map_pairs: Some(pair_count),
                                    override_position: None,
                                });
                            }
                        }
                    }
                    SemanticObjectHeader::NativeRecord { field_count, .. } => {
                        stream.hasher.mix_alpha(IHASH_TYPE_RECORD);
                        stream.hasher.mix_beta(
                            (field_count as u64)
                                .checked_add(1)
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                        );
                        if field_count == 0 {
                            otp_exit_object(visited, *object)?;
                        } else {
                            tasks.push(OtpHashTask::ExitObject(*object));
                            tasks.push(OtpHashTask::Fields {
                                object: *object,
                                next: 0,
                                count: field_count,
                                map_pairs: None,
                                override_position: None,
                            });
                        }
                    }
                    SemanticObjectHeader::FunLocal {
                        index,
                        old_uniq,
                        env_count,
                        module,
                        ..
                    } => {
                        let env = u32::try_from(env_count)
                            .map_err(|_| PersistentMapRejection::CounterOverflow)?;
                        stream
                            .hasher
                            .mix_alpha_2f32(IHASH_TYPE_LOCAL_FUN as u32, env);
                        stream.hasher.mix_beta_2f32(index, old_uniq);
                        let module_word =
                            otp_atom_word(crate::atom_registry::intern(module).index());
                        stream.hasher.mix_alpha(IHASH_TYPE_IMMEDIATE);
                        stream.hasher.mix_beta(module_word);
                        if env_count == 0 {
                            otp_exit_object(visited, *object)?;
                        } else {
                            tasks.push(OtpHashTask::ExitObject(*object));
                            tasks.push(OtpHashTask::Fields {
                                object: *object,
                                next: 0,
                                count: env_count,
                                map_pairs: None,
                                override_position: None,
                            });
                        }
                    }
                    SemanticObjectHeader::FunExternal {
                        module,
                        function,
                        arity,
                    } => {
                        stream.hasher.mix_alpha(IHASH_TYPE_EXTERNAL_FUN);
                        let mut external = std::collections::hash_map::DefaultHasher::new();
                        module.hash(&mut external);
                        function.hash(&mut external);
                        arity.hash(&mut external);
                        stream.hasher.mix_beta(external.finish());
                        otp_exit_object(visited, *object)?;
                    }
                }
            }
        }
        Ok(None)
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "hash event custody stays explicit"
)]
fn otp_stream_field<'source, Source, Resolver, Tasks>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    object: Source::Object,
    next: usize,
    count: usize,
    map_pairs: Option<usize>,
    override_position: Option<Resolver::Position>,
) -> Result<(), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
{
    if next >= count {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    let index = match map_pairs {
        Some(pairs) if next.is_multiple_of(2) => pairs
            .checked_add(next / 2)
            .ok_or(PersistentMapRejection::CounterOverflow)?,
        Some(_) => next / 2,
        None => next,
    };
    let location = override_position
        .map(OtpHashValueLocation::Source)
        .unwrap_or_else(|| resolver.field(object, index));
    if next + 1 == count {
        tasks.push(OtpHashTask::Value(location));
    } else {
        otp_stream_push_location(source, root_override, resolver, stream, tasks, location)?;
        tasks.push(OtpHashTask::Fields {
            object,
            next: next + 1,
            count,
            map_pairs,
            override_position: None,
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "hash event custody stays explicit"
)]
fn otp_stream_store_child<'source, Source, Resolver, Tasks>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    map: Source::Object,
    path: OtpMapHashPath,
    next: usize,
) -> Result<(), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
{
    let node = otp_hash_store_node(source, map, path)?;
    if next == 0 {
        otp_mix_node_tag(&mut stream.hasher, node.tag());
    }
    if next >= node.child_count() {
        return Ok(());
    }
    let child = node
        .child(next)
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
    match (node.tag(), child) {
        (OtpHamtHashNodeTag::Collision { .. }, OtpHamtHashChild::Entry(_)) => {
            if next + 1 < node.child_count() {
                stream.hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
            }
            tasks.push(OtpHashTask::StoreCollisionEntry {
                map,
                path,
                index: next,
            });
        }
        (_, OtpHamtHashChild::Entry(_)) => {
            otp_stream_push_location(
                source,
                root_override,
                resolver,
                stream,
                tasks,
                otp_store_entry_location(map, path, next, OtpHashEntryRole::Value),
            )?;
            otp_stream_push_location(
                source,
                root_override,
                resolver,
                stream,
                tasks,
                otp_store_entry_location(map, path, next, OtpHashEntryRole::Key),
            )?;
        }
        (_, OtpHamtHashChild::Node(_)) => tasks.push(OtpHashTask::StoreChild {
            map,
            path: path.child(next)?,
            next: 0,
        }),
    }
    if next + 1 < node.child_count() {
        tasks.push(OtpHashTask::StoreChild {
            map,
            path,
            next: next + 1,
        });
    }
    Ok(())
}

fn otp_stream_resident_child<'source, Source, Resolver, Tasks>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    node: ResidentMapHashNode<Source::Object>,
    next: usize,
) -> Result<(), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
{
    if next == 0 {
        otp_mix_node_tag(&mut stream.hasher, node.tag());
    }
    if next >= node.child_count() {
        return Ok(());
    }
    match (node.tag(), source.resident_map_hash_child_kind(node, next)?) {
        (OtpHamtHashNodeTag::Collision { .. }, ResidentMapHashChildKind::Entry) => {
            if next + 1 < node.child_count() {
                stream.hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
            }
            tasks.push(OtpHashTask::ResidentCollisionEntry { node, index: next });
        }
        (_, ResidentMapHashChildKind::Entry) => {
            otp_stream_push_location(
                source,
                root_override,
                resolver,
                stream,
                tasks,
                otp_resident_entry_location(node, next, OtpHashEntryRole::Value),
            )?;
            otp_stream_push_location(
                source,
                root_override,
                resolver,
                stream,
                tasks,
                otp_resident_entry_location(node, next, OtpHashEntryRole::Key),
            )?;
        }
        (_, ResidentMapHashChildKind::Node(child)) => tasks.push(OtpHashTask::ResidentChild {
            node: child,
            next: 0,
        }),
    }
    if next + 1 < node.child_count() {
        tasks.push(OtpHashTask::ResidentChild {
            node,
            next: next + 1,
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "hash event custody stays explicit"
)]
fn otp_stream_cons_pair<'source, Source, Resolver, Tasks, Visited>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    visited: &mut Visited,
    object: Option<Source::Object>,
    head: OtpHashValueLocation<Source::Object, Resolver::Position>,
    tail: OtpHashValueLocation<Source::Object, Resolver::Position>,
) -> Result<(), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
    Visited: OtpVisitBuffer<Source::Object>,
{
    let (immediate, byte) = otp_with_value_at(source, root_override, resolver, &head, |value| {
        let byte = match value {
            SemanticValue::Scalar(SemanticScalar::Small(small))
                if (0..=255).contains(&small.value()) =>
            {
                Some(small.value() as u8)
            }
            _ => None,
        };
        let immediate = if is_immediate_value(value) {
            Some(otp_immediate_value_word(value)?)
        } else {
            None
        };
        Ok((immediate, byte))
    })?;
    let tail_cons = otp_with_value_at(source, root_override, resolver, &tail, |value| {
        let SemanticValue::Object(tail_object) = value else {
            return Ok(false);
        };
        if visited
            .get(tail_object)
            .is_some_and(|state| matches!(state, OtpHashVisit::Visiting))
        {
            return Err(PersistentMapRejection::CyclicFragmentGraph);
        }
        Ok(matches!(
            source.object_header(*tail_object)?,
            SemanticObjectHeader::Cons
        ))
    })?;
    if let Some(byte) = byte {
        tasks.push(OtpHashTask::StringScan {
            first_object: object,
            first_tail: tail,
            current_tail: tail,
            packed: u32::from(byte),
            packed_len: 1,
            consumed_tail: 0,
        });
        return Ok(());
    }
    if let Some(word) = immediate {
        stream
            .hasher
            .mix_alpha_2f32(IHASH_TYPE_IMMEDIATE as u32, IHASH_TYPE_CAR as u32);
        stream.hasher.mix_beta(word);
        if !tail_cons {
            stream.hasher.mix_alpha(IHASH_TYPE_CDR);
        }
        if let Some(object) = object {
            otp_exit_object(visited, object)?;
        }
        tasks.push(OtpHashTask::Value(tail));
        return Ok(());
    }
    if let Some(object) = object {
        tasks.push(OtpHashTask::ExitObject(object));
    }
    tasks.push(OtpHashTask::Value(tail));
    if !tail_cons {
        tasks.push(OtpHashTask::CdrMarker);
    }
    stream.hasher.mix_alpha(IHASH_TYPE_CAR);
    tasks.push(OtpHashTask::Value(head));
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "hash event custody stays explicit"
)]
fn otp_stream_string_scan<'source, Source, Resolver, Tasks, Visited>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    visited: &mut Visited,
    first_object: Option<Source::Object>,
    first_tail: OtpHashValueLocation<Source::Object, Resolver::Position>,
    current_tail: OtpHashValueLocation<Source::Object, Resolver::Position>,
    mut packed: u32,
    mut packed_len: u8,
    consumed_tail: usize,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
    Visited: OtpVisitBuffer<Source::Object>,
{
    let next = otp_with_value_at(source, root_override, resolver, &current_tail, |value| {
        let SemanticValue::Object(object) = value else {
            return Ok(None);
        };
        if visited
            .get(object)
            .is_some_and(|state| matches!(state, OtpHashVisit::Visiting))
        {
            return Err(PersistentMapRejection::CyclicFragmentGraph);
        }
        if !matches!(source.object_header(*object)?, SemanticObjectHeader::Cons) {
            return Ok(None);
        }
        Ok(source
            .object_field_small_byte(*object, 0)?
            .map(|byte| (*object, byte)))
    })?;
    if let Some((object, byte)) = next {
        otp_enter_object(visited, object, 2, &mut stream.report, allow_growth, budget)?;
        packed = (packed << 8) | u32::from(byte);
        packed_len += 1;
        if packed_len == 4 {
            stream
                .hasher
                .mix_alpha_2f32((IHASH_TYPE_STRING | (4 << 8)) as u32, packed);
            packed = 0;
            packed_len = 0;
        }
        tasks.push(OtpHashTask::StringScan {
            first_object,
            first_tail,
            current_tail: resolver.field(object, 1),
            packed,
            packed_len,
            consumed_tail: consumed_tail
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        });
        return Ok(());
    }
    if packed_len != 0 {
        stream.hasher.mix_alpha_2f32(
            (IHASH_TYPE_STRING | ((u64::from(packed_len)) << 8)) as u32,
            packed,
        );
    }
    tasks.push(OtpHashTask::StringRelease {
        first_object,
        release_tail: first_tail,
        remaining: consumed_tail,
        resume_tail: current_tail,
    });
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "hash event custody stays explicit"
)]
fn otp_stream_string_release<'source, Source, Resolver, Tasks, Visited>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    tasks: &mut Tasks,
    visited: &mut Visited,
    first_object: Option<Source::Object>,
    release_tail: OtpHashValueLocation<Source::Object, Resolver::Position>,
    remaining: usize,
    resume_tail: OtpHashValueLocation<Source::Object, Resolver::Position>,
) -> Result<(), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
    Visited: OtpVisitBuffer<Source::Object>,
{
    if remaining != 0 {
        let object =
            otp_with_value_at(
                source,
                root_override,
                resolver,
                &release_tail,
                |value| match value {
                    SemanticValue::Object(object) => Ok(*object),
                    SemanticValue::Scalar(_) => {
                        Err(PersistentMapRejection::InvalidFragmentProjection)
                    }
                },
            )?;
        otp_exit_object(visited, object)?;
        tasks.push(OtpHashTask::StringRelease {
            first_object,
            release_tail: resolver.field(object, 1),
            remaining: remaining - 1,
            resume_tail,
        });
    } else {
        if let Some(object) = first_object {
            otp_exit_object(visited, object)?;
        }
        tasks.push(OtpHashTask::Value(resume_tail));
    }
    Ok(())
}

fn otp_stream_bigint_chunk<'source, Source, Resolver, Tasks>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    location: OtpHashValueLocation<Source::Object, Resolver::Position>,
    next: usize,
) -> Result<(), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
{
    let count = otp_with_value_at(source, root_override, resolver, &location, |value| {
        let SemanticValue::Scalar(SemanticScalar::BigInt(big)) = value else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let count = big.limb_count();
        if next >= count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let first = big
            .limb(next)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if next + 1 < count {
            let second = big
                .limb(next + 1)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            stream.hasher.mix_alpha(first);
            stream.hasher.mix_beta(second);
        } else {
            stream.hasher.mix_beta(first);
        }
        Ok(count)
    })?;
    if next + 2 < count {
        tasks.push(OtpHashTask::BigIntChunk {
            value: location,
            next: next + 2,
        });
    }
    Ok(())
}

fn otp_stream_binary_chunk<'source, Source, Resolver, Tasks>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    location: OtpHashValueLocation<Source::Object, Resolver::Position>,
    next_byte: u64,
) -> Result<(), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
{
    let next = otp_with_value_at(source, root_override, resolver, &location, |value| {
        let SemanticValue::Scalar(SemanticScalar::Binary(binary)) = value else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        mix_semantic_binary_chunk(&mut stream.hasher, *binary, next_byte)
    })?;
    if let Some(next_byte) = next {
        tasks.push(OtpHashTask::BinaryChunk {
            value: location,
            next_byte,
        });
    }
    Ok(())
}

fn otp_stream_finish<Object, Position, Tasks, Visited>(
    stream: &mut OtpHashStream,
    tasks: &Tasks,
    visited: &Visited,
    immediate: Option<u64>,
) -> Result<OtpHashStep, PersistentMapRejection>
where
    Object: Eq + Hash,
    Tasks: OtpTaskBuffer<OtpHashTask<Object, Position>>,
    Visited: OtpVisitBuffer<Object>,
{
    stream.report.task_capacity = tasks.capacity();
    stream.report.visit_capacity = visited.capacity();
    stream.report.mix_ticks = stream.hasher.ticks;
    stream.report.known_payload_bytes = tasks
        .capacity()
        .checked_mul(size_of::<OtpHashTask<Object, Position>>())
        .and_then(|bytes| bytes.checked_add(visited.capacity_bytes()?))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    Ok(OtpHashStep::Done {
        hash: immediate.unwrap_or_else(|| stream.hasher.finish()),
        report: core::mem::take(&mut stream.report),
    })
}

/// Consume one bounded hash event. A capacity request does not pop or mutate
/// the retained task, hash state, or source position, so Service can reserve
/// outside the lexical source loan and retry the same event.
#[expect(
    clippy::too_many_arguments,
    reason = "hash event custody stays explicit"
)]
pub(super) fn otp_hash_step<'source, Source, Resolver, Tasks, Visited>(
    source: &'source Source,
    root_override: Option<&SemanticValue<'source, Source::Object>>,
    resolver: &Resolver,
    stream: &mut OtpHashStream,
    tasks: &mut Tasks,
    visited: &mut Visited,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<OtpHashStep, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource + ?Sized,
    Resolver: OtpHashPositionResolver<Source>,
    Tasks: OtpTaskBuffer<OtpHashTask<Source::Object, Resolver::Position>>,
    Visited: OtpVisitBuffer<Source::Object>,
{
    let Some(task) = tasks.last().copied() else {
        return otp_stream_finish(stream, tasks, visited, None);
    };
    if let Some((required_tasks, required_seen)) = otp_stream_preflight(
        source,
        root_override,
        resolver,
        task,
        tasks,
        visited,
        allow_growth,
        budget,
    )? {
        return Ok(OtpHashStep::NeedCapacity {
            required_tasks,
            required_seen,
        });
    }
    tasks.pop();
    let mut immediate = None;
    match task {
        OtpHashTask::RootValue(location) => {
            immediate = otp_stream_process_value(
                source,
                root_override,
                resolver,
                stream,
                tasks,
                visited,
                location,
                true,
                allow_growth,
                budget,
            )?;
        }
        OtpHashTask::Value(location) => {
            otp_stream_process_value(
                source,
                root_override,
                resolver,
                stream,
                tasks,
                visited,
                location,
                false,
                allow_growth,
                budget,
            )?;
        }
        OtpHashTask::ExitObject(object) => otp_exit_object(visited, object)?,
        OtpHashTask::CdrMarker => stream.hasher.mix_beta(IHASH_TYPE_CDR),
        OtpHashTask::Fields {
            object,
            next,
            count,
            map_pairs,
            override_position,
        } => otp_stream_field(
            source,
            root_override,
            resolver,
            stream,
            tasks,
            object,
            next,
            count,
            map_pairs,
            override_position,
        )?,
        OtpHashTask::StoreChild { map, path, next } => otp_stream_store_child(
            source,
            root_override,
            resolver,
            stream,
            tasks,
            map,
            path,
            next,
        )?,
        OtpHashTask::ResidentChild { node, next } => {
            otp_stream_resident_child(source, root_override, resolver, stream, tasks, node, next)?
        }
        OtpHashTask::ConsPair { object, head, tail } => otp_stream_cons_pair(
            source,
            root_override,
            resolver,
            stream,
            tasks,
            visited,
            object,
            head,
            tail,
        )?,
        OtpHashTask::StringScan {
            first_object,
            first_tail,
            current_tail,
            packed,
            packed_len,
            consumed_tail,
        } => otp_stream_string_scan(
            source,
            root_override,
            resolver,
            stream,
            tasks,
            visited,
            first_object,
            first_tail,
            current_tail,
            packed,
            packed_len,
            consumed_tail,
            allow_growth,
            budget,
        )?,
        OtpHashTask::StringRelease {
            first_object,
            release_tail,
            remaining,
            resume_tail,
        } => otp_stream_string_release(
            source,
            root_override,
            resolver,
            tasks,
            visited,
            first_object,
            release_tail,
            remaining,
            resume_tail,
        )?,
        OtpHashTask::BigIntChunk { value, next } => {
            otp_stream_bigint_chunk(source, root_override, resolver, stream, tasks, value, next)?
        }
        OtpHashTask::BinaryChunk { value, next_byte } => otp_stream_binary_chunk(
            source,
            root_override,
            resolver,
            stream,
            tasks,
            value,
            next_byte,
        )?,
        OtpHashTask::StoreCollisionEntry { map, path, index } => {
            tasks.push(OtpHashTask::ConsPair {
                object: None,
                head: otp_store_entry_location(map, path, index, OtpHashEntryRole::Key),
                tail: otp_store_entry_location(map, path, index, OtpHashEntryRole::Value),
            })
        }
        OtpHashTask::ResidentCollisionEntry { node, index } => tasks.push(OtpHashTask::ConsPair {
            object: None,
            head: otp_resident_entry_location(node, index, OtpHashEntryRole::Key),
            tail: otp_resident_entry_location(node, index, OtpHashEntryRole::Value),
        }),
    }
    stream.report.task_peak_len = stream.report.task_peak_len.max(tasks.len());
    if immediate.is_some() || tasks.len() == 0 {
        otp_stream_finish(stream, tasks, visited, immediate)
    } else {
        Ok(OtpHashStep::Pending)
    }
}

fn otp_store_entry_location<Object, Position>(
    map: Object,
    path: OtpMapHashPath,
    index: usize,
    role: OtpHashEntryRole,
) -> OtpHashValueLocation<Object, Position> {
    OtpHashValueLocation::StoreEntry {
        map,
        path,
        index,
        role,
    }
}

fn otp_resident_entry_location<Object, Position>(
    node: ResidentMapHashNode<Object>,
    index: usize,
    role: OtpHashEntryRole,
) -> OtpHashValueLocation<Object, Position> {
    OtpHashValueLocation::ResidentEntry { node, index, role }
}

fn otp_enter_object<Object, Visited>(
    visited: &mut Visited,
    object: Object,
    arity: usize,
    report: &mut OtpHashReport,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection>
where
    Object: Copy + Eq + Hash,
    Visited: OtpVisitBuffer<Object>,
{
    match visited.get_mut(&object) {
        Some(OtpHashVisit::Visiting) => return Err(PersistentMapRejection::CyclicFragmentGraph),
        Some(state @ OtpHashVisit::Done) => *state = OtpHashVisit::Visiting,
        None => {
            reserve_otp_visit(visited, &object, allow_growth, budget)?;
            visited.insert(object, OtpHashVisit::Visiting);
            report.unique_objects = report
                .unique_objects
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            report.field_visits = report
                .field_visits
                .checked_add(arity as u64)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            report.maximum_object_arity = report.maximum_object_arity.max(arity);
        }
    }
    Ok(())
}

fn otp_exit_object<Object, Visited>(
    visited: &mut Visited,
    object: Object,
) -> Result<(), PersistentMapRejection>
where
    Object: Eq + Hash,
    Visited: OtpVisitBuffer<Object>,
{
    let Some(state @ OtpHashVisit::Visiting) = visited.get_mut(&object) else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    *state = OtpHashVisit::Done;
    Ok(())
}

fn otp_mix_node_tag(hasher: &mut OtpInternalHasher, tag: OtpHamtHashNodeTag) {
    match tag {
        OtpHamtHashNodeTag::HeadArray16 { size } => {
            hasher.mix_alpha(IHASH_TYPE_HASHMAP_HEAD_ARRAY);
            hasher.mix_beta(size as u64);
        }
        OtpHamtHashNodeTag::HeadBitmap { size } => {
            hasher.mix_alpha(IHASH_TYPE_HASHMAP_HEAD_BITMAP);
            hasher.mix_beta(size as u64);
        }
        OtpHamtHashNodeTag::Bitmap => hasher.mix_alpha(IHASH_TYPE_HASHMAP_NODE),
        OtpHamtHashNodeTag::Collision { len } => {
            hasher.mix_alpha(IHASH_TYPE_TUPLE);
            hasher.mix_beta(len as u64);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct OtpObjectId(u32);

trait ErasedOtpHashSource {
    fn erased_root_value(&self) -> Result<SemanticValue<'_, OtpObjectId>, PersistentMapRejection>;

    fn erased_object_header(
        &self,
        object: OtpObjectId,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection>;

    fn erased_native_record_field_name(
        &self,
        object: OtpObjectId,
        index: usize,
    ) -> Result<&str, PersistentMapRejection>;

    fn erased_object_field_value(
        &self,
        object: OtpObjectId,
        index: usize,
    ) -> Result<SemanticValue<'_, OtpObjectId>, PersistentMapRejection>;

    fn erased_object_field_small_byte(
        &self,
        object: OtpObjectId,
        index: usize,
    ) -> Result<Option<u8>, PersistentMapRejection>;

    fn erased_map_hash_node(
        &self,
        object: OtpObjectId,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>;

    fn erased_resident_map_hash_node(
        &self,
        object: OtpObjectId,
    ) -> Result<Option<ResidentMapHashNode<OtpObjectId>>, PersistentMapRejection>;

    fn erased_resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<OtpObjectId>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, OtpObjectId>, PersistentMapRejection>;

    fn erased_resident_map_hash_child_kind(
        &self,
        node: ResidentMapHashNode<OtpObjectId>,
        index: usize,
    ) -> Result<ResidentMapHashChildKind<OtpObjectId>, PersistentMapRejection>;

    fn erased_resident_map_hash_entry_immediate_word(
        &self,
        node: ResidentMapHashNode<OtpObjectId>,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<Option<u64>, PersistentMapRejection>;

    fn erased_map_hash_entry_value<'borrow>(
        &'borrow self,
        root: &'borrow PersistentRoot,
    ) -> Result<SemanticValue<'borrow, OtpObjectId>, PersistentMapRejection>;

    fn erased_map_hash_entry_at(
        &self,
        map: OtpObjectId,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, OtpObjectId>, PersistentMapRejection>;

    fn erased_object_field_magic_resource(
        &self,
        object: OtpObjectId,
        index: usize,
    ) -> Result<Option<SemanticResourceIdentity<'_>>, PersistentMapRejection>;
}

impl ExactMapKeySemanticSource for dyn ErasedOtpHashSource + '_ {
    type Object = OtpObjectId;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.erased_root_value()
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        self.erased_object_header(object)
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        self.erased_native_record_field_name(object, index)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.erased_object_field_value(object, index)
    }

    fn object_field_small_byte(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<Option<u8>, PersistentMapRejection> {
        self.erased_object_field_small_byte(object, index)
    }

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        self.erased_map_hash_node(object)
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        self.erased_resident_map_hash_node(object)
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        self.erased_resident_map_hash_child(node, index)
    }

    fn resident_map_hash_child_kind(
        &self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChildKind<Self::Object>, PersistentMapRejection> {
        self.erased_resident_map_hash_child_kind(node, index)
    }

    fn resident_map_hash_entry_immediate_word(
        &self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<Option<u64>, PersistentMapRejection> {
        self.erased_resident_map_hash_entry_immediate_word(node, index, role)
    }

    fn map_hash_entry_value<'borrow>(
        &'borrow self,
        root: &'borrow PersistentRoot,
    ) -> Result<SemanticValue<'borrow, Self::Object>, PersistentMapRejection> {
        self.erased_map_hash_entry_value(root)
    }

    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.erased_map_hash_entry_at(map, path, index, role)
    }

    fn object_field_magic_resource(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<Option<SemanticResourceIdentity<'_>>, PersistentMapRejection> {
        self.erased_object_field_magic_resource(object, index)
    }
}

struct OtpHashAdapterState<Object> {
    inline: SmallVec<[Object; 8]>,
    overflow: Vec<Object>,
    ids: HashMap<Object, OtpObjectId, BuildHasherDefault<MapKeyHasher64>>,
    charged_bytes: usize,
}

struct OtpHashAdapter<'source, Source: ExactMapKeySemanticSource> {
    source: &'source Source,
    budget: Option<&'source SemanticWorkspaceBudget>,
    state: RefCell<OtpHashAdapterState<Source::Object>>,
}

impl<'source, Source: ExactMapKeySemanticSource> OtpHashAdapter<'source, Source> {
    fn new(source: &'source Source, budget: Option<&'source SemanticWorkspaceBudget>) -> Self {
        Self {
            source,
            budget,
            state: RefCell::new(OtpHashAdapterState {
                inline: SmallVec::new(),
                overflow: Vec::new(),
                ids: HashMap::with_hasher(BuildHasherDefault::default()),
                charged_bytes: 0,
            }),
        }
    }

    fn resolve_object(
        &self,
        object: OtpObjectId,
    ) -> Result<Source::Object, PersistentMapRejection> {
        let index = object.0 as usize;
        let state = self.state.borrow();
        if index < 8 {
            state.inline.get(index).copied()
        } else {
            state.overflow.get(index - 8).copied()
        }
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn intern_object(&self, object: Source::Object) -> Result<OtpObjectId, PersistentMapRejection> {
        let mut state = self.state.borrow_mut();
        if let Some(pos) = state.inline.iter().position(|existing| *existing == object) {
            return Ok(OtpObjectId(pos as u32));
        }
        if state.inline.len() < 8 {
            let id = OtpObjectId(state.inline.len() as u32);
            state.inline.push(object);
            return Ok(id);
        }
        if let Some(&id) = state.ids.get(&object) {
            return Ok(id);
        }
        let index = 8_usize
            .checked_add(state.overflow.len())
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let id =
            OtpObjectId(u32::try_from(index).map_err(|_| PersistentMapRejection::CounterOverflow)?);
        let old_obj_cap = state.overflow.capacity();
        reserve_semantic_vec_with_budget(
            &mut state.overflow,
            1,
            false,
            "OTP internal hash adapter objects",
            self.budget,
        )?;
        let new_obj_cap = state.overflow.capacity();
        if new_obj_cap > old_obj_cap {
            state.charged_bytes = state
                .charged_bytes
                .checked_add(
                    (new_obj_cap - old_obj_cap)
                        .checked_mul(size_of::<Source::Object>())
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        }
        let old_ids_cap = state.ids.capacity();
        reserve_semantic_table_with_budget(
            &mut state.ids,
            1,
            "OTP internal hash adapter ids",
            self.budget,
        )?;
        let new_ids_cap = state.ids.capacity();
        if new_ids_cap > old_ids_cap {
            state.charged_bytes = state
                .charged_bytes
                .checked_add(
                    (new_ids_cap - old_ids_cap)
                        .checked_mul(size_of::<(Source::Object, OtpObjectId)>())
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        }
        state.overflow.push(object);
        state.ids.insert(object, id);
        Ok(id)
    }

    fn intern_value<'val>(
        &self,
        value: SemanticValue<'val, Source::Object>,
    ) -> Result<SemanticValue<'val, OtpObjectId>, PersistentMapRejection> {
        Ok(match value {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => SemanticValue::Object(self.intern_object(object)?),
        })
    }
}

impl<Source: ExactMapKeySemanticSource> Drop for OtpHashAdapter<'_, Source> {
    fn drop(&mut self) {
        if let Some(budget) = self.budget {
            let charged = self.state.borrow().charged_bytes;
            if charged != 0 {
                let _ = budget.release_known_payload_bytes(charged);
            }
        }
    }
}

impl<Source: ExactMapKeySemanticSource> ErasedOtpHashSource for OtpHashAdapter<'_, Source> {
    fn erased_root_value(&self) -> Result<SemanticValue<'_, OtpObjectId>, PersistentMapRejection> {
        let value = self.source.root_value()?;
        self.intern_value(value)
    }

    fn erased_object_header(
        &self,
        object: OtpObjectId,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        let resolved = self.resolve_object(object)?;
        self.source.object_header(resolved)
    }

    fn erased_native_record_field_name(
        &self,
        object: OtpObjectId,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        let resolved = self.resolve_object(object)?;
        self.source.native_record_field_name(resolved, index)
    }

    fn erased_object_field_value(
        &self,
        object: OtpObjectId,
        index: usize,
    ) -> Result<SemanticValue<'_, OtpObjectId>, PersistentMapRejection> {
        let resolved = self.resolve_object(object)?;
        let value = self.source.object_field_value(resolved, index)?;
        self.intern_value(value)
    }

    fn erased_object_field_small_byte(
        &self,
        object: OtpObjectId,
        index: usize,
    ) -> Result<Option<u8>, PersistentMapRejection> {
        let resolved = self.resolve_object(object)?;
        self.source.object_field_small_byte(resolved, index)
    }

    fn erased_map_hash_node(
        &self,
        object: OtpObjectId,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        let resolved = self.resolve_object(object)?;
        self.source.map_hash_node(resolved)
    }

    fn erased_resident_map_hash_node(
        &self,
        object: OtpObjectId,
    ) -> Result<Option<ResidentMapHashNode<OtpObjectId>>, PersistentMapRejection> {
        let resolved = self.resolve_object(object)?;
        let Some(node) = self.source.resident_map_hash_node(resolved)? else {
            return Ok(None);
        };
        let node_id = self.intern_object(node.object())?;
        Ok(Some(node.map_object(|_| node_id)))
    }

    fn erased_resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<OtpObjectId>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, OtpObjectId>, PersistentMapRejection> {
        let resolved = self.resolve_object(node.object())?;
        match self
            .source
            .resident_map_hash_child(node.map_object(|_| resolved), index)?
        {
            ResidentMapHashChild::Node(child) => {
                let child_id = self.intern_object(child.object())?;
                Ok(ResidentMapHashChild::Node(child.map_object(|_| child_id)))
            }
            ResidentMapHashChild::Entry { key, value } => Ok(ResidentMapHashChild::Entry {
                key: self.intern_value(key)?,
                value: self.intern_value(value)?,
            }),
        }
    }

    fn erased_resident_map_hash_child_kind(
        &self,
        node: ResidentMapHashNode<OtpObjectId>,
        index: usize,
    ) -> Result<ResidentMapHashChildKind<OtpObjectId>, PersistentMapRejection> {
        let resolved = self.resolve_object(node.object())?;
        match self
            .source
            .resident_map_hash_child_kind(node.map_object(|_| resolved), index)?
        {
            ResidentMapHashChildKind::Node(child) => {
                let child_id = self.intern_object(child.object())?;
                Ok(ResidentMapHashChildKind::Node(
                    child.map_object(|_| child_id),
                ))
            }
            ResidentMapHashChildKind::Entry => Ok(ResidentMapHashChildKind::Entry),
        }
    }

    fn erased_resident_map_hash_entry_immediate_word(
        &self,
        node: ResidentMapHashNode<OtpObjectId>,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<Option<u64>, PersistentMapRejection> {
        let resolved = self.resolve_object(node.object())?;
        self.source.resident_map_hash_entry_immediate_word(
            node.map_object(|_| resolved),
            index,
            role,
        )
    }

    fn erased_map_hash_entry_value<'borrow>(
        &'borrow self,
        root: &'borrow PersistentRoot,
    ) -> Result<SemanticValue<'borrow, OtpObjectId>, PersistentMapRejection> {
        let value = self.source.map_hash_entry_value(root)?;
        self.intern_value(value)
    }

    fn erased_map_hash_entry_at(
        &self,
        map: OtpObjectId,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, OtpObjectId>, PersistentMapRejection> {
        let resolved = self.resolve_object(map)?;
        let value = self.source.map_hash_entry_at(resolved, path, index, role)?;
        self.intern_value(value)
    }

    fn erased_object_field_magic_resource(
        &self,
        object: OtpObjectId,
        index: usize,
    ) -> Result<Option<SemanticResourceIdentity<'_>>, PersistentMapRejection> {
        let resolved = self.resolve_object(object)?;
        self.source.object_field_magic_resource(resolved, index)
    }
}

struct OtpIndexedVisitVec<'a> {
    slots: &'a mut Vec<Option<OtpHashVisit>>,
    inserted_len: usize,
}

impl OtpVisitBuffer<OtpObjectId> for OtpIndexedVisitVec<'_> {
    fn len(&self) -> usize {
        self.inserted_len
    }

    fn capacity(&self) -> usize {
        self.slots.capacity()
    }

    fn contains_key(&self, object: &OtpObjectId) -> bool {
        self.slots
            .get(object.0 as usize)
            .copied()
            .flatten()
            .is_some()
    }

    fn get(&self, object: &OtpObjectId) -> Option<&OtpHashVisit> {
        self.slots
            .get(object.0 as usize)
            .and_then(|slot| slot.as_ref())
    }

    fn get_mut(&mut self, object: &OtpObjectId) -> Option<&mut OtpHashVisit> {
        self.slots
            .get_mut(object.0 as usize)
            .and_then(|slot| slot.as_mut())
    }

    fn insert(&mut self, object: OtpObjectId, state: OtpHashVisit) {
        let index = object.0 as usize;
        assert!(
            index < self.slots.capacity(),
            "erased OTP visit bound was preflighted"
        );
        if index >= self.slots.len() {
            self.slots.resize(index + 1, None);
        }
        if self.slots[index].replace(state).is_none() {
            self.inserted_len += 1;
        }
    }

    fn reserve(
        &mut self,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        reserve_semantic_vec_with_budget(self.slots, 1, false, "OTP internal hash visits", budget)
    }

    fn needs_growth_for_unvisited(&self, object: &OtpObjectId) -> bool {
        (object.0 as usize) >= self.slots.capacity()
    }

    fn required_seen_for_unvisited(
        &self,
        object: &OtpObjectId,
    ) -> Result<usize, PersistentMapRejection> {
        (object.0 as usize)
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)
    }

    fn reserve_for_unvisited(
        &mut self,
        object: &OtpObjectId,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        let required_len = (object.0 as usize)
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if required_len <= self.slots.capacity() {
            return Ok(());
        }
        let additional = required_len.saturating_sub(self.slots.len()).max(1);
        reserve_semantic_vec_with_budget(
            self.slots,
            additional,
            false,
            "OTP internal hash visits",
            budget,
        )
    }

    fn capacity_bytes(&self) -> Option<usize> {
        self.slots
            .capacity()
            .checked_mul(size_of::<Option<OtpHashVisit>>())
    }
}

fn otp_internal_hash_erased<'source>(
    source: &'source (dyn ErasedOtpHashSource + 'source),
    root_override: Option<&SemanticValue<'source, OtpObjectId>>,
    tasks: &mut Vec<OtpHashTask<OtpObjectId>>,
    visited: &mut Vec<Option<OtpHashVisit>>,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(u64, OtpHashReport), PersistentMapRejection> {
    tasks.clear();
    visited.clear();
    reserve_otp_tasks(tasks, 1, allow_growth, budget)?;
    tasks.push(OtpHashTask::RootValue(OtpHashValueLocation::BorrowedRoot));
    let mut visited_buf = OtpIndexedVisitVec {
        slots: visited,
        inserted_len: 0,
    };
    let mut stream = OtpHashStream::default();
    stream.report.task_peak_len = 1;
    loop {
        match otp_hash_step::<dyn ErasedOtpHashSource + 'source, _, _, _>(
            source,
            root_override,
            &OtpDirectPositions,
            &mut stream,
            tasks,
            &mut visited_buf,
            allow_growth,
            budget,
        )? {
            OtpHashStep::Pending => {}
            OtpHashStep::Done { hash, report } => return Ok((hash, report)),
            OtpHashStep::NeedCapacity { .. } => {
                return Err(PersistentMapRejection::SemanticContract {
                    message: "prepared OTP hash capacity",
                });
            }
        }
    }
}

pub(super) fn otp_internal_hash_erased_source<'source, Source>(
    source: &'source Source,
    root: Option<SemanticValue<'source, Source::Object>>,
    tasks: &mut Vec<OtpHashTask<OtpObjectId>>,
    visited: &mut Vec<Option<OtpHashVisit>>,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(u64, OtpHashReport), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let adapter = OtpHashAdapter::new(source, budget);
    let root_id = match root {
        Some(value) => Some(adapter.intern_value(value)?),
        None => None,
    };
    otp_internal_hash_erased(
        &adapter,
        root_id.as_ref(),
        tasks,
        visited,
        allow_growth,
        budget,
    )
}

pub(super) fn otp_internal_hash_with_workspace<'source, Source, S>(
    source: &'source Source,
    root: SemanticValue<'source, Source::Object>,
    tasks: &mut Vec<OtpHashTask<Source::Object>>,
    visited: &mut HashMap<Source::Object, OtpHashVisit, S>,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(u64, OtpHashReport), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
    S: core::hash::BuildHasher,
{
    tasks.clear();
    visited.clear();
    let mut erased_tasks = Vec::new();
    let mut erased_visited = Vec::new();
    otp_internal_hash_erased_source(
        source,
        Some(root),
        &mut erased_tasks,
        &mut erased_visited,
        allow_growth,
        budget,
    )
}

pub(crate) const IHASH_C1: u64 = 0x87c3_7b91_1142_53d5;
pub(crate) const IHASH_C2: u64 = 0x4cf5_ad43_2745_937f;

pub(crate) const IHASH_TYPE_IMMEDIATE: u64 = 1;
pub(crate) const IHASH_TYPE_ARRAY_ELEMENT: u64 = 2;
pub(crate) const IHASH_TYPE_CAR: u64 = 3;
pub(crate) const IHASH_TYPE_CDR: u64 = 4;
pub(crate) const IHASH_TYPE_STRING: u64 = 5;
pub(crate) const IHASH_TYPE_TUPLE: u64 = 6;
pub(crate) const IHASH_TYPE_RECORD: u64 = 7;
pub(crate) const IHASH_TYPE_FLATMAP: u64 = 8;
pub(crate) const IHASH_TYPE_HASHMAP_HEAD_ARRAY: u64 = 9;
pub(crate) const IHASH_TYPE_HASHMAP_HEAD_BITMAP: u64 = 10;
pub(crate) const IHASH_TYPE_HASHMAP_NODE: u64 = 11;
pub(crate) const IHASH_TYPE_BINARY: u64 = 12;
pub(crate) const IHASH_TYPE_LOCAL_FUN: u64 = 13;
pub(crate) const IHASH_TYPE_EXTERNAL_FUN: u64 = 14;
pub(crate) const IHASH_TYPE_NEG_BIGNUM: u64 = 15;
pub(crate) const IHASH_TYPE_POS_BIGNUM: u64 = 16;
pub(crate) const IHASH_TYPE_LOCAL_REF: u64 = 17;
pub(crate) const IHASH_TYPE_EXTERNAL_REF: u64 = 18;
pub(crate) const IHASH_TYPE_EXTERNAL_PID: u64 = 19;
pub(crate) const IHASH_TYPE_EXTERNAL_PORT: u64 = 20;
pub(crate) const IHASH_TYPE_FLOAT: u64 = 21;

#[inline]
pub(crate) fn otp_ihash_mix64(mut hash: u64) -> u64 {
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    hash ^= hash >> 33;
    hash
}

/// OTP 64-bit immediate term encoding for fixnum (small integer).
#[inline]
pub(crate) fn otp_small_word(val: i64) -> u64 {
    ((val as u64) << 4) | 0x0f
}

/// OTP 64-bit immediate term encoding for atom.
#[inline]
pub(crate) fn otp_atom_word(atom_index: u32) -> u64 {
    ((atom_index as u64) << 6) | 0x0b
}

/// OTP 64-bit immediate term encoding for nil `[]`.
#[inline]
pub(crate) fn otp_nil_word() -> u64 {
    0x3b
}

/// OTP 64-bit immediate term encoding for local pid.
#[inline]
pub(crate) fn otp_local_pid_word(id: u32, serial: u32) -> u64 {
    (((serial as u64) << 28 | (id as u64)) << 4) | 0x03
}

/// Full-width local port projection for DREAM's canonical route.
///
/// OTP 29.0.5 `make_internal_port` permutes the low number bits through its
/// process table layout before internal hashing. That physical table layout
/// depends on `+Q`; DREAM's local port route uses the canonical numeric ID.
#[inline]
pub(crate) fn otp_local_port_word(id: u64) -> u64 {
    (id << 4) | 0x07
}

/// State of OTP's `make_internal_hash`.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(test, derive(PartialEq, Eq))]
pub(crate) struct OtpInternalHasher {
    pub(crate) alpha: u64,
    pub(crate) beta: u64,
    pub(crate) ticks: u64,
}

impl OtpInternalHasher {
    #[inline]
    pub(crate) fn new(salt: u64) -> Self {
        Self {
            alpha: salt,
            beta: salt,
            ticks: 0,
        }
    }

    #[inline]
    pub(crate) fn mix_alpha(&mut self, expr: u64) {
        let mut expr = expr.wrapping_mul(IHASH_C1);
        expr = expr.rotate_left(31);
        expr = expr.wrapping_mul(IHASH_C2);
        self.alpha ^= expr;
        self.alpha = self.alpha.rotate_left(27);
        self.alpha = self.alpha.wrapping_add(self.beta);
        self.alpha = self.alpha.wrapping_mul(5).wrapping_add(0x52dc_e729);
        self.ticks = self.ticks.wrapping_add(1);
    }

    #[inline]
    pub(crate) fn mix_alpha_2f32(&mut self, expr1: u32, expr2: u32) {
        self.mix_alpha((expr1 as u64) | ((expr2 as u64) << 32));
    }

    #[inline]
    pub(crate) fn mix_beta(&mut self, expr: u64) {
        let mut expr = expr.wrapping_mul(IHASH_C2);
        expr = expr.rotate_left(33);
        expr = expr.wrapping_mul(IHASH_C1);
        self.beta ^= expr;
        self.beta = self.beta.rotate_left(31);
        self.beta = self.beta.wrapping_add(self.alpha);
        self.beta = self.beta.wrapping_mul(5).wrapping_add(0x3849_5ab5);
        self.ticks = self.ticks.wrapping_add(1);
    }

    #[inline]
    pub(crate) fn mix_beta_2f32(&mut self, expr1: u32, expr2: u32) {
        self.mix_beta((expr1 as u64) | ((expr2 as u64) << 32));
    }

    #[inline]
    pub(crate) fn mix_immediate(&mut self, term: u64) {
        self.mix_alpha(IHASH_TYPE_IMMEDIATE);
        self.mix_beta(term);
    }

    pub(crate) fn finish(mut self) -> u64 {
        self.alpha ^= self.ticks;
        self.beta ^= self.ticks;

        self.alpha = self.alpha.wrapping_add(self.beta);
        self.beta = self.beta.wrapping_add(self.alpha);

        self.alpha = otp_ihash_mix64(self.alpha);
        self.beta = otp_ihash_mix64(self.beta);

        self.alpha = self.alpha.wrapping_add(self.beta);
        self.beta = self.beta.wrapping_add(self.alpha);

        self.alpha ^ self.beta
    }
}

pub(crate) fn mix_semantic_binary(
    hasher: &mut OtpInternalHasher,
    binary: SemanticBinary<'_>,
) -> Result<(), PersistentMapRejection> {
    hasher.mix_alpha(IHASH_TYPE_BINARY);
    hasher.mix_beta(binary.bit_len());
    let mut position = 0;
    while let Some(next) = mix_semantic_binary_chunk(hasher, binary, position)? {
        position = next;
    }
    Ok(())
}

/// Mix at most one 16-byte body block or the fixed-size final tail.
fn mix_semantic_binary_chunk(
    hasher: &mut OtpInternalHasher,
    binary: SemanticBinary<'_>,
    position: u64,
) -> Result<Option<u64>, PersistentMapRejection> {
    let bit_len = binary.bit_len();
    let full_bytes = bit_len / 8;
    if position > full_bytes {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    if full_bytes - position >= 16 {
        let first = binary
            .chunk_bits(position * 8)
            .filter(|(_, width)| *width == 64)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let second = binary
            .chunk_bits((position + 8) * 8)
            .filter(|(_, width)| *width == 64)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        hasher.mix_alpha(u64::from_le_bytes(first.0.to_be_bytes()));
        hasher.mix_beta(u64::from_le_bytes(second.0.to_be_bytes()));
        return Ok(Some(position + 16));
    }
    let remainder = usize::try_from(full_bytes - position)
        .map_err(|_| PersistentMapRejection::CounterOverflow)?;
    let mut tail = [0_u8; 16];
    for (index, byte) in tail.iter_mut().take(remainder).enumerate() {
        let offset = position
            .checked_add(index as u64)
            .and_then(|byte| byte.checked_mul(8))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let (chunk, width) = binary
            .chunk_bits(offset)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if width < 8 {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        *byte = (chunk >> 56) as u8;
    }
    if remainder >= 9 {
        let mut word = 0_u64;
        for (index, byte) in tail.iter().enumerate().take(remainder).skip(8) {
            word ^= u64::from(*byte) << ((index - 8) * 8);
        }
        word = word
            .wrapping_mul(IHASH_C2)
            .rotate_left(33)
            .wrapping_mul(IHASH_C1);
        hasher.beta ^= word;
    }
    if remainder > 0 {
        let mut word = 0_u64;
        for (index, byte) in tail.iter().enumerate().take(remainder.min(8)) {
            word ^= u64::from(*byte) << (index * 8);
        }
        word = word
            .wrapping_mul(IHASH_C1)
            .rotate_left(31)
            .wrapping_mul(IHASH_C2);
        hasher.alpha ^= word;
    }
    if !bit_len.is_multiple_of(8) {
        let (chunk, width) = binary
            .chunk_bits(full_bytes * 8)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if u64::from(width) != bit_len % 8 {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        hasher.mix_alpha(chunk >> (64 - u32::from(width)));
    }
    Ok(None)
}

pub(crate) fn mix_external_identity(
    hasher: &mut OtpInternalHasher,
    ext: &JoinedFragmentExternalIdentitySemantic<'_>,
) -> Result<(), PersistentMapRejection> {
    ext.with_parts(|_kind, node, _creation, numeric| {
        let node_word = otp_atom_word(crate::atom_registry::intern_atom(node).index());
        match numeric {
            JoinedFragmentExternalIdentityNumericRef::Ref(words) => {
                let n = words.len();
                hasher.mix_alpha_2f32(IHASH_TYPE_EXTERNAL_REF as u32, n as u32);
                let mut i = 0;
                while i + 2 <= n {
                    hasher.mix_beta_2f32(words[i], words[i + 1]);
                    i += 2;
                }
                if i < n {
                    hasher.mix_beta(words[i] as u64);
                }
                hasher.mix_alpha(node_word);
            }
            JoinedFragmentExternalIdentityNumericRef::Port(id) => {
                hasher.mix_alpha(IHASH_TYPE_EXTERNAL_PORT);
                hasher.mix_beta(node_word);
                hasher.mix_alpha(id);
            }
            JoinedFragmentExternalIdentityNumericRef::Pid { id, serial } => {
                hasher.mix_alpha(IHASH_TYPE_EXTERNAL_PID);
                hasher.mix_beta(node_word);
                hasher.mix_alpha_2f32(id, serial);
            }
        }
    });
    Ok(())
}

#[inline]
pub(crate) fn is_immediate_scalar(scalar: &SemanticScalar<'_>) -> bool {
    matches!(
        scalar,
        SemanticScalar::Small(_)
            | SemanticScalar::Nil
            | SemanticScalar::Atom(_)
            | SemanticScalar::LocalIdentity(SemanticLocalIdentity::Pid { .. })
            | SemanticScalar::LocalIdentity(SemanticLocalIdentity::Port { .. })
            | SemanticScalar::CanonicalIdentity(SemanticCanonicalIdentity {
                value: SemanticLocalIdentity::Pid { .. } | SemanticLocalIdentity::Port { .. },
                ..
            })
    )
}

#[inline]
pub(crate) fn otp_immediate_word(
    scalar: &SemanticScalar<'_>,
) -> Result<u64, PersistentMapRejection> {
    match scalar {
        SemanticScalar::Small(val) => Ok(otp_small_word(val.value())),
        SemanticScalar::Nil => Ok(otp_nil_word()),
        SemanticScalar::Atom(atom) => {
            let atom_idx = atom
                .registry_index()
                .unwrap_or_else(|| crate::atom_registry::intern_index(atom.as_str()));
            Ok(otp_atom_word(atom_idx))
        }
        SemanticScalar::LocalIdentity(SemanticLocalIdentity::Pid { id, serial, .. }) => {
            Ok(otp_local_pid_word(*id, *serial))
        }
        SemanticScalar::LocalIdentity(SemanticLocalIdentity::Port { id, .. }) => {
            Ok(otp_local_port_word(*id))
        }
        SemanticScalar::CanonicalIdentity(SemanticCanonicalIdentity { value, .. }) => match value {
            SemanticLocalIdentity::Pid { id, serial, .. } => Ok(otp_local_pid_word(*id, *serial)),
            SemanticLocalIdentity::Port { id, .. } => Ok(otp_local_port_word(*id)),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        },
        _ => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

#[inline]
pub(crate) fn is_immediate_value<Object>(val: &SemanticValue<'_, Object>) -> bool {
    match val {
        SemanticValue::Scalar(scalar) => is_immediate_scalar(scalar),
        SemanticValue::Object(_) => false,
    }
}

#[inline]
pub(crate) fn otp_immediate_value_word<Object>(
    val: &SemanticValue<'_, Object>,
) -> Result<u64, PersistentMapRejection> {
    match val {
        SemanticValue::Scalar(scalar) => otp_immediate_word(scalar),
        SemanticValue::Object(_) => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

pub(crate) fn otp_mix_non_immediate_scalar(
    hasher: &mut OtpInternalHasher,
    scalar: &SemanticScalar<'_>,
) -> Result<(), PersistentMapRejection> {
    match scalar {
        SemanticScalar::EmptyTuple => {
            hasher.mix_alpha(IHASH_TYPE_TUPLE);
            hasher.mix_beta(0);
            Ok(())
        }
        SemanticScalar::Float(val) => {
            hasher.mix_alpha(IHASH_TYPE_FLOAT);
            hasher.mix_beta(val.0);
            Ok(())
        }
        SemanticScalar::BigInt(big) => {
            let n = big.limb_count() as u32;
            let tag = if big.negative() {
                IHASH_TYPE_NEG_BIGNUM
            } else {
                IHASH_TYPE_POS_BIGNUM
            };
            hasher.mix_alpha_2f32(tag as u32, n);
            let mut i = 0;
            while i + 2 <= big.limb_count() {
                let l0 = big
                    .limb(i)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let l1 = big
                    .limb(i + 1)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                hasher.mix_alpha(l0);
                hasher.mix_beta(l1);
                i += 2;
            }
            if i < big.limb_count() {
                let l0 = big
                    .limb(i)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                hasher.mix_beta(l0);
            }
            Ok(())
        }
        SemanticScalar::Binary(binary) => mix_semantic_binary(hasher, *binary),
        SemanticScalar::LocalIdentity(SemanticLocalIdentity::Ref { words, len }) => {
            hasher.mix_alpha_2f32(IHASH_TYPE_LOCAL_REF as u32, words[0]);
            hasher.mix_beta_2f32(words[1], words[2]);
            if *len > 3 {
                hasher.mix_alpha_2f32(words[3], words.get(4).copied().unwrap_or(0));
            }
            Ok(())
        }
        SemanticScalar::CanonicalIdentity(SemanticCanonicalIdentity { value, .. }) => {
            if let SemanticLocalIdentity::Ref { words, len } = value {
                hasher.mix_alpha_2f32(IHASH_TYPE_LOCAL_REF as u32, words[0]);
                hasher.mix_beta_2f32(words[1], words[2]);
                if *len > 3 {
                    hasher.mix_alpha_2f32(words[3], words.get(4).copied().unwrap_or(0));
                }
                Ok(())
            } else {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
        SemanticScalar::ExternalIdentity(ext) => mix_external_identity(hasher, ext),
        SemanticScalar::Resource(res) => {
            hasher.mix_alpha(IHASH_TYPE_LOCAL_REF);
            hasher.mix_beta(res.address() as u64);
            Ok(())
        }
        _ => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

/// Hash a scalar under the same OTP state used by the resumable term stream.
/// The caller owns any work or byte admission for variable-width scalars.
pub(crate) fn otp_internal_hash_scalar(
    scalar: &SemanticScalar<'_>,
) -> Result<u64, PersistentMapRejection> {
    if is_immediate_scalar(scalar) {
        return Ok(otp_ihash_mix64(otp_immediate_word(scalar)?));
    }
    let mut hasher = OtpInternalHasher::new(0);
    otp_mix_non_immediate_scalar(&mut hasher, scalar)?;
    Ok(hasher.finish())
}

struct FixedAtomTupleSource<'source> {
    names: &'source [&'source str],
}

impl ExactMapKeySemanticSource for FixedAtomTupleSource<'_> {
    type Object = ();

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        Ok(SemanticValue::Object(()))
    }

    fn object_header(
        &self,
        _object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        Ok(SemanticObjectHeader::Tuple {
            arity: self.names.len(),
        })
    }

    fn native_record_field_name(
        &self,
        _object: Self::Object,
        _index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        Err(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn object_field_value(
        &self,
        _object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.names
            .get(index)
            .copied()
            .map(super::persistent_map_store::SemanticAtom::from_str)
            .map(SemanticScalar::Atom)
            .map(SemanticValue::Scalar)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }
}

/// Feed the selected ETS atom tuples through the same OTP event pump as
/// general resident keys. The fixed source and scratch stay on this call's
/// stack, so the table bootstrap and lexical fast path need no allocation.
pub(crate) fn otp_internal_hash_fixed_atom_tuple(names: &[&str]) -> u64 {
    otp_internal_hash_fixed_atom_tuple_with_budget(names, usize::MAX)
        .expect("a fixed atom tuple has finite OTP hash work")
        .0
}

pub(crate) fn otp_internal_hash_fixed_atom_tuple_with_budget(
    names: &[&str],
    work_budget: usize,
) -> Option<(u64, usize)> {
    let source = FixedAtomTupleSource { names };
    let root = SemanticValue::Object(());
    let mut tasks = SmallVec::<[OtpHashTask<()>; 64]>::new();
    let mut visited = SmallVec::<[((), OtpHashVisit); 64]>::new();
    tasks.push(OtpHashTask::RootValue(OtpHashValueLocation::BorrowedRoot));
    let mut stream = OtpHashStream::default();
    let mut work_charged = 0;
    loop {
        if work_charged == work_budget {
            return None;
        }
        match otp_hash_step(
            &source,
            Some(&root),
            &OtpDirectPositions,
            &mut stream,
            &mut tasks,
            &mut visited,
            false,
            None,
        )
        .expect("a fixed atom tuple is an admitted OTP semantic source")
        {
            OtpHashStep::Pending => work_charged += 1,
            OtpHashStep::Done { hash, .. } => return Some((hash, work_charged + 1)),
            OtpHashStep::NeedCapacity { .. } => {
                panic!("a fixed atom tuple fits the inline OTP scratch")
            }
        }
    }
}

/// Hash a bounded non-map semantic key directly on the stack without allocating
/// a lexical workspace. Returns `Ok(None)` when the key contains a non-empty
/// map (whose flat-map pairs may require canonical key-order scheduling),
/// exceeds `work_budget`, or overflows the inline 64-entry stack scratch.
pub(crate) fn otp_internal_hash_source_bounded<Source: ExactMapKeySemanticSource>(
    source: &Source,
    work_budget: usize,
) -> Result<Option<(u64, usize)>, PersistentMapRejection>
where
    Source::Object: Copy + PartialEq,
{
    if work_budget == 0 {
        return Ok(None);
    }
    let root = source.root_value()?;
    if let SemanticValue::Scalar(ref scalar) = root
        && is_immediate_scalar(scalar)
    {
        return Ok(Some((otp_ihash_mix64(otp_immediate_word(scalar)?), 1)));
    }
    let mut tasks = SmallVec::<[OtpHashTask<Source::Object>; 64]>::new();
    let mut visited = SmallVec::<[(Source::Object, OtpHashVisit); 64]>::new();
    tasks.push(OtpHashTask::RootValue(OtpHashValueLocation::BorrowedRoot));
    let mut stream = OtpHashStream::default();
    let mut work_charged = 0;
    loop {
        if work_charged == work_budget {
            return Ok(None);
        }
        match otp_hash_step(
            source,
            Some(&root),
            &OtpDirectPositions,
            &mut stream,
            &mut tasks,
            &mut visited,
            false,
            None,
        )? {
            OtpHashStep::Pending => {
                if stream.report.maps_seen {
                    return Ok(None);
                }
                work_charged += 1;
            }
            OtpHashStep::Done { hash, .. } => {
                if stream.report.maps_seen {
                    return Ok(None);
                }
                return Ok(Some((hash, work_charged + 1)));
            }
            OtpHashStep::NeedCapacity { .. } => return Ok(None),
        }
    }
}

#[cfg(test)]
enum OtpStackItem<'source, Object> {
    Value(SemanticValue<'source, Object>),
    CdrMarker,
}

#[cfg(test)]
fn push_hash_task<'source, Object>(
    stack: &mut Vec<OtpStackItem<'source, Object>>,
    task: OtpStackItem<'source, Object>,
) -> Result<(), PersistentMapRejection> {
    stack
        .try_reserve(1)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "OTP internal hash task",
        })?;
    stack.push(task);
    Ok(())
}

#[cfg(test)]
fn is_cons_value<Source: ExactMapKeySemanticSource>(
    source: &Source,
    val: &SemanticValue<'_, Source::Object>,
) -> bool {
    if let SemanticValue::Object(obj) = val
        && let Ok(SemanticObjectHeader::Cons) = source.object_header(*obj)
    {
        return true;
    }
    false
}

/// Process a collision tuple's `[Key | Value]` term as one ordinary cons.
/// The returned term is the next outer-loop term, including a non-list tail.
#[cfg(test)]
fn scan_collision_cons<'source, Source: ExactMapKeySemanticSource>(
    source: &'source Source,
    hasher: &mut OtpInternalHasher,
    stack: &mut Vec<OtpStackItem<'source, Source::Object>>,
    active: &mut HashSet<Source::Object>,
    entry: &'source OtpHamtEntry<PersistentRoot, PersistentRoot>,
) -> Result<SemanticValue<'source, Source::Object>, PersistentMapRejection> {
    let head = source.map_hash_entry_value(entry.key())?;
    let tail = source.map_hash_entry_value(entry.value())?;
    scan_collision_terms(source, hasher, stack, active, head, tail)
}

#[cfg(test)]
fn scan_collision_terms<'source, Source: ExactMapKeySemanticSource>(
    source: &'source Source,
    hasher: &mut OtpInternalHasher,
    stack: &mut Vec<OtpStackItem<'source, Source::Object>>,
    active: &mut HashSet<Source::Object>,
    head: SemanticValue<'source, Source::Object>,
    tail: SemanticValue<'source, Source::Object>,
) -> Result<SemanticValue<'source, Source::Object>, PersistentMapRejection> {
    if let SemanticValue::Scalar(SemanticScalar::Small(value)) = &head
        && (0..=255).contains(&value.value())
    {
        let mut bytes = 1_usize;
        let mut word = value.value() as u32;
        let mut rest = tail;
        let mut scanned = Vec::new();
        while let SemanticValue::Object(cons) = rest {
            if !matches!(source.object_header(cons)?, SemanticObjectHeader::Cons) {
                break;
            }
            let car = source.object_field_value(cons, 0)?;
            let SemanticValue::Scalar(SemanticScalar::Small(next)) = car else {
                break;
            };
            if !(0..=255).contains(&next.value()) {
                break;
            }
            if !active.insert(cons) {
                return Err(PersistentMapRejection::CyclicFragmentGraph);
            }
            scanned
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "OTP collision string scan",
                })?;
            scanned.push(cons);
            word = (word << 8) | next.value() as u32;
            bytes += 1;
            if bytes == 4 {
                hasher.mix_alpha_2f32((IHASH_TYPE_STRING | ((bytes as u64) << 8)) as u32, word);
                word = 0;
                bytes = 0;
            }
            rest = source.object_field_value(cons, 1)?;
        }
        if bytes > 0 {
            hasher.mix_alpha_2f32((IHASH_TYPE_STRING | ((bytes as u64) << 8)) as u32, word);
        }
        for cons in scanned {
            active.remove(&cons);
        }
        return Ok(rest);
    }
    if is_immediate_value(&head) {
        hasher.mix_alpha_2f32(IHASH_TYPE_IMMEDIATE as u32, IHASH_TYPE_CAR as u32);
        hasher.mix_beta(otp_immediate_value_word(&head)?);
        if !is_cons_value(source, &tail) {
            hasher.mix_alpha(IHASH_TYPE_CDR);
        }
        return Ok(tail);
    }
    let tail_is_cons = is_cons_value(source, &tail);
    push_hash_task(stack, OtpStackItem::Value(tail))?;
    if !tail_is_cons {
        push_hash_task(stack, OtpStackItem::CdrMarker)?;
    }
    hasher.mix_alpha(IHASH_TYPE_CAR);
    Ok(head)
}

#[cfg(test)]
pub(super) fn otp_internal_hash_collision_cons_only_source<
    'source,
    Source: ExactMapKeySemanticSource,
>(
    source: &'source Source,
    entry: &'source OtpHamtEntry<PersistentRoot, PersistentRoot>,
) -> Result<u64, PersistentMapRejection> {
    let mut hasher = OtpInternalHasher::new(0);
    let mut stack = Vec::new();
    let mut active = HashSet::new();
    let tail = scan_collision_cons(source, &mut hasher, &mut stack, &mut active, entry)?;
    if !stack.is_empty() || !active.is_empty() {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    match tail {
        SemanticValue::Scalar(scalar) if is_immediate_scalar(&scalar) => {
            hasher.mix_immediate(otp_immediate_word(&scalar)?);
            Ok(hasher.finish())
        }
        _ => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

/// Compute the OTP internal hash through the same fallible semantic stream used
/// by prepared Store and resident map operations.
pub(super) fn otp_internal_hash_source<'source, Source: ExactMapKeySemanticSource>(
    source: &'source Source,
    root: SemanticValue<'source, Source::Object>,
) -> Result<u64, PersistentMapRejection> {
    let local_budget = SemanticWorkspaceBudget::new(
        super::persistent_map_store::MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
    );
    let budget = source.semantic_workspace_budget().unwrap_or(&local_budget);
    let _charge = budget.scratch();
    let mut tasks = Vec::new();
    let mut visited = HashMap::new();
    otp_internal_hash_with_workspace(source, root, &mut tasks, &mut visited, true, Some(budget))
        .map(|(hash, _)| hash)
}
