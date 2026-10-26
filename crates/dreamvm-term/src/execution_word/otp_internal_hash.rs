//! ERTS 29.0.5 internal-hash stream for qualified semantic values.
//!
//! Pinned OTP hashes map keys using `erts_map_hash(key)`, which forwards to
//! `erts_internal_hash(key)`. Immediate terms take the fast path `ihash_mix64(tagged)`,
//! while non-immediates traverse a streaming hash state (`alpha`, `beta`, `ticks`)
//! with MurmurHash3-style mixing. Prepared Store sources borrow their actual
//! large-map nodes; other semantic sources retain the flat-map projection,
//! and external funs still use a Rust hash. This stream does not establish
//! exact OTP map-key routes across all sources.

use core::hash::{Hash, Hasher};
use core::mem::size_of;
use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;

use crate::otp_hamt::{
    Entry as OtpHamtEntry, OtpHamtHashChild, OtpHamtHashNode, OtpHamtHashNodeTag,
};

use super::fragment_lifecycle::{
    JoinedFragmentExternalIdentityNumericRef, JoinedFragmentExternalIdentitySemantic,
};
use super::persistent_map::PersistentRoot;
use super::persistent_map_store::{
    ExactMapKeySemanticSource, PersistentMapRejection, ResidentMapHashChild, ResidentMapHashNode,
    SemanticBinary, SemanticCanonicalIdentity, SemanticLocalIdentity, SemanticObjectHeader,
    SemanticScalar, SemanticValue, SemanticWorkspaceBudget, reserve_semantic_table_with_budget,
    reserve_semantic_vec_with_budget,
};

/// A checked route into one immutable Store's actual HAMT. The map object
/// remains the source authority; no Store pointer is kept in a work task.
#[derive(Clone, Copy)]
pub(super) struct OtpMapHashPath {
    packed: u64,
    depth: u8,
}

impl OtpMapHashPath {
    pub(super) const ROOT: Self = Self {
        packed: 0,
        depth: 0,
    };

    fn child(self, index: usize) -> Result<Self, PersistentMapRejection> {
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

#[derive(Clone, Copy)]
pub(super) enum OtpHashEntryRole {
    Key,
    Value,
}

/// Deferred source position, never a borrowed value from the current loan.
pub(super) enum OtpHashValueLocation<Object> {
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
pub(super) enum OtpHashTask<Object> {
    Value(OtpHashValueLocation<Object>),
    ExitObject(Object),
    CdrMarker,
    StoreNode {
        map: Object,
        path: OtpMapHashPath,
    },
    ResidentNode(ResidentMapHashNode<Object>),
    StoreCollisionEntry {
        map: Object,
        path: OtpMapHashPath,
        index: usize,
    },
    ResidentCollisionEntry {
        node: ResidentMapHashNode<Object>,
        index: usize,
    },
}

#[derive(Clone, Copy)]
pub(super) enum OtpHashVisit {
    Visiting,
    Done,
}

#[derive(Default)]
pub(super) struct OtpHashReport {
    pub(super) unique_objects: usize,
    pub(super) field_visits: u64,
    pub(super) maximum_object_arity: usize,
    pub(super) task_peak_len: usize,
    pub(super) task_capacity: usize,
    pub(super) visit_capacity: usize,
    pub(super) known_payload_bytes: usize,
    pub(super) mix_ticks: u64,
}

fn reserve_otp_tasks<Object>(
    tasks: &mut Vec<OtpHashTask<Object>>,
    additional: usize,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection> {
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
        reserve_semantic_vec_with_budget(
            tasks,
            additional,
            true,
            "OTP internal hash tasks",
            budget,
        )?;
    }
    Ok(())
}

fn reserve_otp_visit<Object, S>(
    visited: &mut HashMap<Object, OtpHashVisit, S>,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection>
where
    Object: Eq + Hash,
    S: core::hash::BuildHasher,
{
    if visited
        .len()
        .checked_add(1)
        .ok_or(PersistentMapRejection::CounterOverflow)?
        > visited.capacity()
    {
        if !allow_growth {
            return Err(PersistentMapRejection::SemanticContract {
                message: "prepared OTP hash visit capacity",
            });
        }
        reserve_semantic_table_with_budget(visited, 1, "OTP internal hash visits", budget)?;
    }
    Ok(())
}

fn otp_hash_store_node<'source, Source: ExactMapKeySemanticSource>(
    source: &'source Source,
    map: Source::Object,
    path: OtpMapHashPath,
) -> Result<OtpHamtHashNode<'source, PersistentRoot, PersistentRoot>, PersistentMapRejection> {
    let root = source
        .map_hash_node(map)?
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
    path.resolve(root)
}

fn otp_hash_value_at<'source, Source: ExactMapKeySemanticSource>(
    source: &'source Source,
    location: &OtpHashValueLocation<Source::Object>,
) -> Result<SemanticValue<'source, Source::Object>, PersistentMapRejection> {
    match location {
        OtpHashValueLocation::Field { object, index } => source.object_field_value(*object, *index),
        OtpHashValueLocation::StoreEntry {
            map,
            path,
            index,
            role,
        } => source.map_hash_entry_at(*map, *path, *index, *role),
        OtpHashValueLocation::ResidentEntry { node, index, role } => {
            let ResidentMapHashChild::Entry { key, value } =
                source.resident_map_hash_child(*node, *index)?
            else {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            };
            Ok(match role {
                OtpHashEntryRole::Key => key,
                OtpHashEntryRole::Value => value,
            })
        }
    }
}

fn otp_push_location<Source: ExactMapKeySemanticSource>(
    source: &Source,
    hasher: &mut OtpInternalHasher,
    tasks: &mut Vec<OtpHashTask<Source::Object>>,
    location: OtpHashValueLocation<Source::Object>,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection> {
    let value = otp_hash_value_at(source, &location)?;
    if is_immediate_value(&value) {
        hasher.mix_immediate(otp_immediate_value_word(&value)?);
    } else {
        hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
        reserve_otp_tasks(tasks, 1, allow_growth, budget)?;
        tasks.push(OtpHashTask::Value(location));
    }
    Ok(())
}

fn otp_store_entry_location<Object>(
    map: Object,
    path: OtpMapHashPath,
    index: usize,
    role: OtpHashEntryRole,
) -> OtpHashValueLocation<Object> {
    OtpHashValueLocation::StoreEntry {
        map,
        path,
        index,
        role,
    }
}

fn otp_resident_entry_location<Object>(
    node: ResidentMapHashNode<Object>,
    index: usize,
    role: OtpHashEntryRole,
) -> OtpHashValueLocation<Object> {
    OtpHashValueLocation::ResidentEntry { node, index, role }
}

fn otp_push_task<Object>(
    tasks: &mut Vec<OtpHashTask<Object>>,
    task: OtpHashTask<Object>,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection> {
    reserve_otp_tasks(tasks, 1, allow_growth, budget)?;
    tasks.push(task);
    Ok(())
}

fn otp_enter_object<Object, S>(
    visited: &mut HashMap<Object, OtpHashVisit, S>,
    object: Object,
    arity: usize,
    report: &mut OtpHashReport,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection>
where
    Object: Copy + Eq + Hash,
    S: core::hash::BuildHasher,
{
    match visited.get_mut(&object) {
        Some(OtpHashVisit::Visiting) => return Err(PersistentMapRejection::CyclicFragmentGraph),
        Some(state @ OtpHashVisit::Done) => *state = OtpHashVisit::Visiting,
        None => {
            reserve_otp_visit(visited, allow_growth, budget)?;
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

fn otp_exit_object<Object, S>(
    visited: &mut HashMap<Object, OtpHashVisit, S>,
    object: Object,
) -> Result<(), PersistentMapRejection>
where
    Object: Eq + Hash,
    S: core::hash::BuildHasher,
{
    let Some(state @ OtpHashVisit::Visiting) = visited.get_mut(&object) else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    *state = OtpHashVisit::Done;
    Ok(())
}

fn otp_scan_store_node<Source: ExactMapKeySemanticSource>(
    source: &Source,
    hasher: &mut OtpInternalHasher,
    tasks: &mut Vec<OtpHashTask<Source::Object>>,
    map: Source::Object,
    path: OtpMapHashPath,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection> {
    let node = otp_hash_store_node(source, map, path)?;
    otp_mix_node_tag(hasher, node.tag());
    for index in 0..node.child_count() {
        let child = node
            .child(index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        match (node.tag(), child) {
            (OtpHamtHashNodeTag::Collision { .. }, OtpHamtHashChild::Entry(_)) => {
                if index + 1 < node.child_count() {
                    hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
                }
                otp_push_task(
                    tasks,
                    OtpHashTask::StoreCollisionEntry { map, path, index },
                    allow_growth,
                    budget,
                )?;
            }
            (_, OtpHamtHashChild::Entry(_)) => {
                otp_push_location(
                    source,
                    hasher,
                    tasks,
                    otp_store_entry_location(map, path, index, OtpHashEntryRole::Value),
                    allow_growth,
                    budget,
                )?;
                otp_push_location(
                    source,
                    hasher,
                    tasks,
                    otp_store_entry_location(map, path, index, OtpHashEntryRole::Key),
                    allow_growth,
                    budget,
                )?;
            }
            (_, OtpHamtHashChild::Node(_)) => otp_push_task(
                tasks,
                OtpHashTask::StoreNode {
                    map,
                    path: path.child(index)?,
                },
                allow_growth,
                budget,
            )?,
        }
    }
    Ok(())
}

fn otp_scan_resident_node<Source: ExactMapKeySemanticSource>(
    source: &Source,
    hasher: &mut OtpInternalHasher,
    tasks: &mut Vec<OtpHashTask<Source::Object>>,
    node: ResidentMapHashNode<Source::Object>,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection> {
    otp_mix_node_tag(hasher, node.tag());
    for index in 0..node.child_count() {
        match (node.tag(), source.resident_map_hash_child(node, index)?) {
            (OtpHamtHashNodeTag::Collision { .. }, ResidentMapHashChild::Entry { .. }) => {
                if index + 1 < node.child_count() {
                    hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
                }
                otp_push_task(
                    tasks,
                    OtpHashTask::ResidentCollisionEntry { node, index },
                    allow_growth,
                    budget,
                )?;
            }
            (_, ResidentMapHashChild::Entry { .. }) => {
                otp_push_location(
                    source,
                    hasher,
                    tasks,
                    otp_resident_entry_location(node, index, OtpHashEntryRole::Value),
                    allow_growth,
                    budget,
                )?;
                otp_push_location(
                    source,
                    hasher,
                    tasks,
                    otp_resident_entry_location(node, index, OtpHashEntryRole::Key),
                    allow_growth,
                    budget,
                )?;
            }
            (_, ResidentMapHashChild::Node(child)) => otp_push_task(
                tasks,
                OtpHashTask::ResidentNode(child),
                allow_growth,
                budget,
            )?,
        }
    }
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

fn otp_is_cons<Source: ExactMapKeySemanticSource>(
    source: &Source,
    value: &SemanticValue<'_, Source::Object>,
) -> Result<bool, PersistentMapRejection> {
    match value {
        SemanticValue::Object(object) => Ok(matches!(
            source.object_header(*object)?,
            SemanticObjectHeader::Cons
        )),
        SemanticValue::Scalar(_) => Ok(false),
    }
}

/// OTP's string shortcut consumes byte cars without retaining their values.
/// Rewalking the consumed spine releases active cycle markers using only
/// original source positions, including under the sealed no-growth phase.
fn otp_scan_string<'source, Source, S>(
    source: &'source Source,
    hasher: &mut OtpInternalHasher,
    visited: &mut HashMap<Source::Object, OtpHashVisit, S>,
    report: &mut OtpHashReport,
    first_object: Option<Source::Object>,
    first_byte: u8,
    tail_location: &OtpHashValueLocation<Source::Object>,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<SemanticValue<'source, Source::Object>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
    S: core::hash::BuildHasher,
{
    let mut packed = u32::from(first_byte);
    let mut packed_len = 1_usize;
    let mut consumed_tail = 0_usize;
    let mut current = otp_hash_value_at(source, tail_location)?;
    loop {
        let SemanticValue::Object(cons) = &current else {
            break;
        };
        let cons = *cons;
        if !matches!(source.object_header(cons)?, SemanticObjectHeader::Cons) {
            break;
        }
        let car = source.object_field_value(cons, 0)?;
        let SemanticValue::Scalar(SemanticScalar::Small(value)) = car else {
            break;
        };
        if !(0..=255).contains(&value.value()) {
            break;
        }
        otp_enter_object(visited, cons, 2, report, allow_growth, budget)?;
        consumed_tail = consumed_tail
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        packed = (packed << 8) | value.value() as u32;
        packed_len += 1;
        if packed_len == 4 {
            hasher.mix_alpha_2f32((IHASH_TYPE_STRING | (4 << 8)) as u32, packed);
            packed = 0;
            packed_len = 0;
        }
        current = source.object_field_value(cons, 1)?;
    }
    if packed_len != 0 {
        hasher.mix_alpha_2f32(
            (IHASH_TYPE_STRING | ((packed_len as u64) << 8)) as u32,
            packed,
        );
    }
    let mut consumed = otp_hash_value_at(source, tail_location)?;
    for _ in 0..consumed_tail {
        let SemanticValue::Object(cons) = consumed else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let next = source.object_field_value(cons, 1)?;
        otp_exit_object(visited, cons)?;
        consumed = next;
    }
    if let Some(object) = first_object {
        otp_exit_object(visited, object)?;
    }
    Ok(current)
}

fn otp_scan_cons_pair<'source, Source, S>(
    source: &'source Source,
    hasher: &mut OtpInternalHasher,
    tasks: &mut Vec<OtpHashTask<Source::Object>>,
    visited: &mut HashMap<Source::Object, OtpHashVisit, S>,
    report: &mut OtpHashReport,
    object: Option<Source::Object>,
    head: SemanticValue<'source, Source::Object>,
    tail_location: OtpHashValueLocation<Source::Object>,
    allow_growth: bool,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<SemanticValue<'source, Source::Object>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
    S: core::hash::BuildHasher,
{
    if let SemanticValue::Scalar(SemanticScalar::Small(value)) = &head
        && (0..=255).contains(&value.value())
    {
        return otp_scan_string(
            source,
            hasher,
            visited,
            report,
            object,
            value.value() as u8,
            &tail_location,
            allow_growth,
            budget,
        );
    }
    let tail = otp_hash_value_at(source, &tail_location)?;
    let tail_is_cons = otp_is_cons(source, &tail)?;
    if is_immediate_value(&head) {
        hasher.mix_alpha_2f32(IHASH_TYPE_IMMEDIATE as u32, IHASH_TYPE_CAR as u32);
        hasher.mix_beta(otp_immediate_value_word(&head)?);
        if !tail_is_cons {
            hasher.mix_alpha(IHASH_TYPE_CDR);
        }
        if let Some(object) = object {
            otp_exit_object(visited, object)?;
        }
        return Ok(tail);
    }
    if let Some(object) = object {
        otp_push_task(tasks, OtpHashTask::ExitObject(object), allow_growth, budget)?;
    }
    otp_push_task(
        tasks,
        OtpHashTask::Value(tail_location),
        allow_growth,
        budget,
    )?;
    if !tail_is_cons {
        otp_push_task(tasks, OtpHashTask::CdrMarker, allow_growth, budget)?;
    }
    hasher.mix_alpha(IHASH_TYPE_CAR);
    Ok(head)
}

/// Run one continuous OTP stream over source-qualified positions. The task
/// and visit buffers belong to the caller's existing semantic workspace.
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
    if let SemanticValue::Scalar(scalar) = &root {
        if is_immediate_scalar(scalar) {
            return Ok((
                otp_ihash_mix64(otp_immediate_word(scalar)?),
                OtpHashReport::default(),
            ));
        }
    }
    let mut hasher = OtpInternalHasher::new(0);
    let mut report = OtpHashReport::default();
    let mut current = root;
    loop {
        match current {
            SemanticValue::Scalar(scalar) => {
                if is_immediate_scalar(&scalar) {
                    hasher.mix_immediate(otp_immediate_word(&scalar)?);
                } else {
                    otp_mix_non_immediate_scalar(&mut hasher, &scalar)?;
                }
            }
            SemanticValue::Object(object) => {
                let header = source.object_header(object)?;
                otp_enter_object(
                    visited,
                    object,
                    header.value_count(),
                    &mut report,
                    allow_growth,
                    budget,
                )?;
                match header {
                    SemanticObjectHeader::Tuple { arity } => {
                        hasher.mix_alpha(IHASH_TYPE_TUPLE);
                        hasher.mix_beta(arity as u64);
                        if arity != 0 {
                            otp_push_task(
                                tasks,
                                OtpHashTask::ExitObject(object),
                                allow_growth,
                                budget,
                            )?;
                            for index in 0..arity - 1 {
                                otp_push_location(
                                    source,
                                    &mut hasher,
                                    tasks,
                                    OtpHashValueLocation::Field { object, index },
                                    allow_growth,
                                    budget,
                                )?;
                            }
                            current = source.object_field_value(object, arity - 1)?;
                            report.task_peak_len = report.task_peak_len.max(tasks.len());
                            continue;
                        }
                        otp_exit_object(visited, object)?;
                    }
                    SemanticObjectHeader::Cons => {
                        current = otp_scan_cons_pair(
                            source,
                            &mut hasher,
                            tasks,
                            visited,
                            &mut report,
                            Some(object),
                            source.object_field_value(object, 0)?,
                            OtpHashValueLocation::Field { object, index: 1 },
                            allow_growth,
                            budget,
                        )?;
                        report.task_peak_len = report.task_peak_len.max(tasks.len());
                        continue;
                    }
                    SemanticObjectHeader::Map { pair_count, .. } => {
                        if source.map_hash_node(object)?.is_some() {
                            otp_push_task(
                                tasks,
                                OtpHashTask::ExitObject(object),
                                allow_growth,
                                budget,
                            )?;
                            otp_scan_store_node(
                                source,
                                &mut hasher,
                                tasks,
                                object,
                                OtpMapHashPath::ROOT,
                                allow_growth,
                                budget,
                            )?;
                        } else if let Some(node) = source.resident_map_hash_node(object)? {
                            otp_push_task(
                                tasks,
                                OtpHashTask::ExitObject(object),
                                allow_growth,
                                budget,
                            )?;
                            otp_scan_resident_node(
                                source,
                                &mut hasher,
                                tasks,
                                node,
                                allow_growth,
                                budget,
                            )?;
                        } else {
                            hasher.mix_alpha(IHASH_TYPE_FLATMAP);
                            hasher.mix_beta(pair_count as u64);
                            if pair_count != 0 {
                                otp_push_task(
                                    tasks,
                                    OtpHashTask::ExitObject(object),
                                    allow_growth,
                                    budget,
                                )?;
                                for index in 0..pair_count - 1 {
                                    otp_push_location(
                                        source,
                                        &mut hasher,
                                        tasks,
                                        OtpHashValueLocation::Field {
                                            object,
                                            index: pair_count + index,
                                        },
                                        allow_growth,
                                        budget,
                                    )?;
                                    otp_push_location(
                                        source,
                                        &mut hasher,
                                        tasks,
                                        OtpHashValueLocation::Field { object, index },
                                        allow_growth,
                                        budget,
                                    )?;
                                }
                                otp_push_location(
                                    source,
                                    &mut hasher,
                                    tasks,
                                    OtpHashValueLocation::Field {
                                        object,
                                        index: pair_count * 2 - 1,
                                    },
                                    allow_growth,
                                    budget,
                                )?;
                                current = source.object_field_value(object, pair_count - 1)?;
                                report.task_peak_len = report.task_peak_len.max(tasks.len());
                                continue;
                            }
                            otp_exit_object(visited, object)?;
                        }
                    }
                    SemanticObjectHeader::NativeRecord { field_count, .. } => {
                        hasher.mix_alpha(IHASH_TYPE_RECORD);
                        hasher.mix_beta(field_count as u64 + 1);
                        if field_count != 0 {
                            otp_push_task(
                                tasks,
                                OtpHashTask::ExitObject(object),
                                allow_growth,
                                budget,
                            )?;
                            for index in 0..field_count - 1 {
                                otp_push_location(
                                    source,
                                    &mut hasher,
                                    tasks,
                                    OtpHashValueLocation::Field { object, index },
                                    allow_growth,
                                    budget,
                                )?;
                            }
                            current = source.object_field_value(object, field_count - 1)?;
                            report.task_peak_len = report.task_peak_len.max(tasks.len());
                            continue;
                        }
                        otp_exit_object(visited, object)?;
                    }
                    SemanticObjectHeader::FunLocal {
                        index,
                        old_uniq,
                        env_count,
                        module,
                        ..
                    } => {
                        hasher.mix_alpha_2f32(IHASH_TYPE_LOCAL_FUN as u32, env_count as u32);
                        hasher.mix_beta_2f32(index, old_uniq);
                        let module_word =
                            otp_atom_word(crate::atom_registry::intern(module).index());
                        hasher.mix_alpha(IHASH_TYPE_IMMEDIATE);
                        hasher.mix_beta(module_word);
                        if env_count != 0 {
                            otp_push_task(
                                tasks,
                                OtpHashTask::ExitObject(object),
                                allow_growth,
                                budget,
                            )?;
                            for index in 0..env_count - 1 {
                                otp_push_location(
                                    source,
                                    &mut hasher,
                                    tasks,
                                    OtpHashValueLocation::Field { object, index },
                                    allow_growth,
                                    budget,
                                )?;
                            }
                            current = source.object_field_value(object, env_count - 1)?;
                            report.task_peak_len = report.task_peak_len.max(tasks.len());
                            continue;
                        }
                        otp_exit_object(visited, object)?;
                    }
                    SemanticObjectHeader::FunExternal {
                        module,
                        function,
                        arity,
                    } => {
                        hasher.mix_alpha(IHASH_TYPE_EXTERNAL_FUN);
                        let mut external = std::collections::hash_map::DefaultHasher::new();
                        module.hash(&mut external);
                        function.hash(&mut external);
                        arity.hash(&mut external);
                        hasher.mix_beta(external.finish());
                        otp_exit_object(visited, object)?;
                    }
                }
            }
        }
        report.task_peak_len = report.task_peak_len.max(tasks.len());
        loop {
            let Some(task) = tasks.pop() else {
                report.task_capacity = tasks.capacity();
                report.visit_capacity = visited.capacity();
                report.mix_ticks = hasher.ticks;
                report.known_payload_bytes = tasks
                    .capacity()
                    .checked_mul(size_of::<OtpHashTask<Source::Object>>())
                    .and_then(|bytes| {
                        bytes.checked_add(visited.capacity().checked_mul(size_of::<(
                            Source::Object,
                            OtpHashVisit,
                        )>(
                        ))?)
                    })
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                return Ok((hasher.finish(), report));
            };
            match task {
                OtpHashTask::ExitObject(object) => otp_exit_object(visited, object)?,
                OtpHashTask::CdrMarker => hasher.mix_beta(IHASH_TYPE_CDR),
                OtpHashTask::StoreNode { map, path } => otp_scan_store_node(
                    source,
                    &mut hasher,
                    tasks,
                    map,
                    path,
                    allow_growth,
                    budget,
                )?,
                OtpHashTask::ResidentNode(node) => {
                    otp_scan_resident_node(source, &mut hasher, tasks, node, allow_growth, budget)?
                }
                OtpHashTask::Value(location) => {
                    current = otp_hash_value_at(source, &location)?;
                    break;
                }
                OtpHashTask::StoreCollisionEntry { map, path, index } => {
                    current = otp_scan_cons_pair(
                        source,
                        &mut hasher,
                        tasks,
                        visited,
                        &mut report,
                        None,
                        otp_hash_value_at(
                            source,
                            &otp_store_entry_location(map, path, index, OtpHashEntryRole::Key),
                        )?,
                        otp_store_entry_location(map, path, index, OtpHashEntryRole::Value),
                        allow_growth,
                        budget,
                    )?;
                    break;
                }
                OtpHashTask::ResidentCollisionEntry { node, index } => {
                    current = otp_scan_cons_pair(
                        source,
                        &mut hasher,
                        tasks,
                        visited,
                        &mut report,
                        None,
                        otp_hash_value_at(
                            source,
                            &otp_resident_entry_location(node, index, OtpHashEntryRole::Key),
                        )?,
                        otp_resident_entry_location(node, index, OtpHashEntryRole::Value),
                        allow_growth,
                        budget,
                    )?;
                    break;
                }
            }
            report.task_peak_len = report.task_peak_len.max(tasks.len());
        }
    }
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

/// OTP 64-bit immediate term encoding for local port.
#[inline]
pub(crate) fn otp_local_port_word(id: u32) -> u64 {
    ((id as u64) << 4) | 0x07
}

/// State of OTP's `make_internal_hash`.
#[derive(Clone, Copy, Debug)]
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

/// Bit-exact binary / bitstring mixing from OTP `erl_term_hashing.c` lines 2020-2099.
pub(crate) fn mix_binary_bytes(hasher: &mut OtpInternalHasher, bytes: &[u8], size: u64) {
    hasher.mix_alpha(IHASH_TYPE_BINARY);
    hasher.mix_beta(size);

    if size == 0 {
        return;
    }

    let byte_size = usize::try_from(size / 8).unwrap_or(0);
    let mut it = 0;
    while it + 16 <= byte_size {
        let w1 = u64::from_le_bytes(bytes[it..it + 8].try_into().unwrap());
        let w2 = u64::from_le_bytes(bytes[it + 8..it + 16].try_into().unwrap());
        hasher.mix_alpha(w1);
        hasher.mix_beta(w2);
        it += 16;
    }

    let rem = byte_size % 16;
    let mut value: u64 = 0;
    if rem >= 9 {
        for i in 8..rem {
            value ^= (bytes[it + i] as u64) << ((i - 8) * 8);
        }
        value = value.wrapping_mul(IHASH_C2);
        value = value.rotate_left(33);
        value = value.wrapping_mul(IHASH_C1);
        hasher.beta ^= value;
        value = 0;
    }

    if rem >= 1 {
        let first_chunk_len = rem.min(8);
        for i in 0..first_chunk_len {
            value ^= (bytes[it + i] as u64) << (i * 8);
        }
        value = value.wrapping_mul(IHASH_C1);
        value = value.rotate_left(31);
        value = value.wrapping_mul(IHASH_C2);
        hasher.alpha ^= value;
    }

    let tail_bits = (size % 8) as u8;
    if tail_bits != 0 {
        let shift = 8 - tail_bits;
        let last_byte = bytes.get(byte_size).copied().unwrap_or(0);
        hasher.mix_alpha((last_byte >> shift) as u64);
    }
}

pub(crate) fn mix_semantic_binary(
    hasher: &mut OtpInternalHasher,
    binary: SemanticBinary<'_>,
) -> Result<(), PersistentMapRejection> {
    let bit_len = binary.bit_len();
    hasher.mix_alpha(IHASH_TYPE_BINARY);
    hasher.mix_beta(bit_len);
    let full_bytes = bit_len / 8;
    let mut position = 0_u64;
    while full_bytes - position >= 16 {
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
        position += 16;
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
    if bit_len % 8 != 0 {
        let (chunk, width) = binary
            .chunk_bits(full_bytes * 8)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if u64::from(width) != bit_len % 8 {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        hasher.mix_alpha(chunk >> (64 - u32::from(width)));
    }
    Ok(())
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
        SemanticScalar::Atom(name) => {
            let atom_idx = crate::atom_registry::intern(name).index();
            Ok(otp_atom_word(atom_idx))
        }
        SemanticScalar::LocalIdentity(SemanticLocalIdentity::Pid { id, serial, .. }) => {
            Ok(otp_local_pid_word(*id, *serial))
        }
        SemanticScalar::LocalIdentity(SemanticLocalIdentity::Port { id, .. }) => {
            Ok(otp_local_port_word(*id as u32))
        }
        SemanticScalar::CanonicalIdentity(SemanticCanonicalIdentity { value, .. }) => match value {
            SemanticLocalIdentity::Pid { id, serial, .. } => Ok(otp_local_pid_word(*id, *serial)),
            SemanticLocalIdentity::Port { id, .. } => Ok(otp_local_port_word(*id as u32)),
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

#[cfg(test)]
enum OtpStackItem<'source, Object> {
    Value(SemanticValue<'source, Object>),
    CdrMarker,
    ExitObject(Object),
    MapNode(OtpHamtHashNode<'source, PersistentRoot, PersistentRoot>),
    MapCollisionEntry(&'source OtpHamtEntry<PersistentRoot, PersistentRoot>),
    ResidentMapNode(ResidentMapHashNode<Object>),
    ResidentMapCollisionEntry {
        key: SemanticValue<'source, Object>,
        value: SemanticValue<'source, Object>,
    },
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

#[inline]
#[cfg(test)]
fn push_term_to_stack<'source, Source: ExactMapKeySemanticSource>(
    hasher: &mut OtpInternalHasher,
    stack: &mut Vec<OtpStackItem<'source, Source::Object>>,
    term: SemanticValue<'source, Source::Object>,
) -> Result<(), PersistentMapRejection> {
    if is_immediate_value(&term) {
        let word = otp_immediate_value_word(&term)?;
        hasher.mix_immediate(word);
    } else {
        hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
        push_hash_task(stack, OtpStackItem::Value(term))?;
    }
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

#[cfg(test)]
fn scan_hamt_node<'source, Source: ExactMapKeySemanticSource>(
    source: &'source Source,
    hasher: &mut OtpInternalHasher,
    stack: &mut Vec<OtpStackItem<'source, Source::Object>>,
    node: OtpHamtHashNode<'source, PersistentRoot, PersistentRoot>,
) -> Result<(), PersistentMapRejection> {
    match node.tag() {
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
    for index in 0..node.child_count() {
        let child = node
            .child(index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        match (node.tag(), child) {
            (OtpHamtHashNodeTag::Collision { .. }, OtpHamtHashChild::Entry(entry)) => {
                if index + 1 < node.child_count() {
                    hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
                }
                push_hash_task(stack, OtpStackItem::MapCollisionEntry(entry))?;
            }
            (_, OtpHamtHashChild::Entry(entry)) => {
                push_term_to_stack::<Source>(
                    hasher,
                    stack,
                    source.map_hash_entry_value(entry.value())?,
                )?;
                push_term_to_stack::<Source>(
                    hasher,
                    stack,
                    source.map_hash_entry_value(entry.key())?,
                )?;
            }
            (_, OtpHamtHashChild::Node(child)) => {
                push_hash_task(stack, OtpStackItem::MapNode(child))?
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn scan_resident_hamt_node<'source, Source: ExactMapKeySemanticSource>(
    source: &'source Source,
    hasher: &mut OtpInternalHasher,
    stack: &mut Vec<OtpStackItem<'source, Source::Object>>,
    node: ResidentMapHashNode<Source::Object>,
) -> Result<(), PersistentMapRejection> {
    match node.tag() {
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
    for index in 0..node.child_count() {
        match (node.tag(), source.resident_map_hash_child(node, index)?) {
            (OtpHamtHashNodeTag::Collision { .. }, ResidentMapHashChild::Entry { key, value }) => {
                if index + 1 < node.child_count() {
                    hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
                }
                push_hash_task(
                    stack,
                    OtpStackItem::ResidentMapCollisionEntry { key, value },
                )?;
            }
            (_, ResidentMapHashChild::Entry { key, value }) => {
                push_term_to_stack::<Source>(hasher, stack, value)?;
                push_term_to_stack::<Source>(hasher, stack, key)?;
            }
            (_, ResidentMapHashChild::Node(child)) => {
                push_hash_task(stack, OtpStackItem::ResidentMapNode(child))?
            }
        }
    }
    Ok(())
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
