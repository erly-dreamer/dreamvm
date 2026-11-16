//! Consuming proof of one immutable Fragment-local DAG.
//!
//! This module deliberately stops below production Fragment ownership. The
//! candidate owns unpublished structural storage and is thread-bound. A
//! successful proof owns only immutable sealed segments, their compact start
//! metadata, and packed typed roots. The completed report returns separately.
//! It grants no projection, mutation, VM, generation, manifest, lifecycle,
//! carrier, transfer, attachment, integration, or collector authority.

use core::fmt;
use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::num::NonZeroU32;
use std::rc::Rc;

#[cfg(test)]
use std::sync::Arc;

use crate::atom_registry;
use crate::vm_identity::ValidatedLocalIdentityPayload;
use crate::{AtomIndex, FunKind};

use super::{
    BINARY_WINDOW_ALIAS, BINARY_WINDOW_INLINE, BINARY_WINDOW_LEASED, DecodedFragmentStorageWord,
    ExecutionWordProof, FragmentReference, FragmentReferenceKind, FragmentStorageWord,
    MAX_EXECUTION_EXTERNAL_OWNER_SLOT, MAX_FRAGMENT_SEGMENT_ID, ObjectKind, SMALL_MAX, SMALL_MIN,
    SegmentId, WordCount, WordOffset,
};

// Imported buffers keep their allocating owner; fresh canonical payloads retain
// the qualified allocator through proof, publication, and final release.
pub(super) enum FragmentVec<T> {
    Imported(Vec<T>),
    Allocated(allocator_api2::vec::Vec<T, dreamvm_alloc::OriginAllocator>),
}
pub(super) enum FragmentBox<T> {
    Imported(Box<[T]>),
    Allocated(allocator_api2::boxed::Box<[T], dreamvm_alloc::OriginAllocator>),
}
impl<T> From<Vec<T>> for FragmentVec<T> {
    fn from(value: Vec<T>) -> Self {
        Self::Imported(value)
    }
}
impl<T> From<allocator_api2::vec::Vec<T, dreamvm_alloc::OriginAllocator>> for FragmentVec<T> {
    fn from(value: allocator_api2::vec::Vec<T, dreamvm_alloc::OriginAllocator>) -> Self {
        Self::Allocated(value)
    }
}
impl<T> From<Box<[T]>> for FragmentBox<T> {
    fn from(value: Box<[T]>) -> Self {
        Self::Imported(value)
    }
}
impl<T> From<allocator_api2::boxed::Box<[T], dreamvm_alloc::OriginAllocator>> for FragmentBox<T> {
    fn from(value: allocator_api2::boxed::Box<[T], dreamvm_alloc::OriginAllocator>) -> Self {
        Self::Allocated(value)
    }
}
impl<T> FragmentVec<T> {
    pub(crate) fn allocator(&self) -> dreamvm_alloc::OriginAllocator {
        match self {
            Self::Imported(_) => dreamvm_alloc::capture_allocator(),
            Self::Allocated(v) => v.allocator().clone(),
        }
    }
    pub(crate) fn capacity(&self) -> usize {
        match self {
            Self::Imported(v) => v.capacity(),
            Self::Allocated(v) => v.capacity(),
        }
    }
}
impl<T: fmt::Debug> fmt::Debug for FragmentBox<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.deref_slice().fmt(f)
    }
}
impl<T, const N: usize> From<Box<[T; N]>> for FragmentBox<T> {
    fn from(value: Box<[T; N]>) -> Self {
        let value: Box<[T]> = value;
        Self::Imported(value)
    }
}
impl<T> IntoIterator for FragmentBox<T> {
    type Item = T;
    type IntoIter = FragmentIntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}
impl<T> FragmentBox<T> {
    fn deref_slice(&self) -> &[T] {
        self
    }
}
impl<'a, T> IntoIterator for &'a mut FragmentBox<T> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}
impl<T> core::ops::Deref for FragmentVec<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        match self {
            Self::Imported(v) => v,
            Self::Allocated(v) => v,
        }
    }
}
impl<T> core::ops::DerefMut for FragmentVec<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        match self {
            Self::Imported(v) => v,
            Self::Allocated(v) => v,
        }
    }
}
impl<T> core::ops::Deref for FragmentBox<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        match self {
            Self::Imported(v) => v,
            Self::Allocated(v) => v,
        }
    }
}
impl<T> core::ops::DerefMut for FragmentBox<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        match self {
            Self::Imported(v) => v,
            Self::Allocated(v) => v,
        }
    }
}
impl<T> FragmentBox<T> {
    pub(crate) fn allocator(&self) -> dreamvm_alloc::OriginAllocator {
        match self {
            Self::Imported(_) => dreamvm_alloc::capture_allocator(),
            Self::Allocated(v) => allocator_api2::boxed::Box::allocator(v).clone(),
        }
    }
    pub(crate) fn into_vec(self) -> FragmentVec<T> {
        match self {
            Self::Imported(v) => v.into_vec().into(),
            Self::Allocated(v) => v.into_vec().into(),
        }
    }
}
pub(super) enum FragmentIntoIter<T> {
    Imported(std::vec::IntoIter<T>),
    Allocated(allocator_api2::vec::IntoIter<T, dreamvm_alloc::OriginAllocator>),
}
impl<T> Iterator for FragmentIntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        match self {
            Self::Imported(v) => v.next(),
            Self::Allocated(v) => v.next(),
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Imported(v) => v.size_hint(),
            Self::Allocated(v) => v.size_hint(),
        }
    }
}
impl<T> IntoIterator for FragmentVec<T> {
    type Item = T;
    type IntoIter = FragmentIntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        match self {
            Self::Imported(v) => FragmentIntoIter::Imported(v.into_iter()),
            Self::Allocated(v) => FragmentIntoIter::Allocated(v.into_iter()),
        }
    }
}
impl<'a, T> IntoIterator for &'a FragmentVec<T> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl<'a, T> IntoIterator for &'a FragmentBox<T> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

const ROOT_SHAPE_BITS: u32 = 1;
const ROOT_SEGMENT_SHIFT: u32 = ROOT_SHAPE_BITS;
const ROOT_OFFSET_SHIFT: u32 = ROOT_SEGMENT_SHIFT + 28;
const EMPTY_INDEX: usize = usize::MAX;
const TWO_COLOR_BITS: u64 = 2;
const START_KIND_BITS: u64 = 2;
const START_KINDS_PER_BYTE: usize = 4;
const START_KIND_MASK: u8 = 0b11;
#[cfg(test)]
const COMPACT_SEGMENT_LIMIT: usize = 512;
#[cfg(test)]
const COMPACT_SEGMENT_WORDS: u64 = 1_u64 << 24;

/// Shape carried by one packed Fragment root location.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FragmentRootShape {
    /// Exact header word of a tuple.
    Boxed = 0,
    /// First word of a two-word cons cell.
    Cons = 1,
}

impl FragmentRootShape {
    const fn matches(self, shape: FragmentObjectShape) -> bool {
        match self {
            Self::Boxed => shape.is_boxed(),
            Self::Cons => matches!(shape, FragmentObjectShape::Cons),
        }
    }
}

/// One private packed Fragment root location.
///
/// The type has no raw constructor, bit projection, coordinate projection, or
/// conversion to a Fragment storage word. The proof facade is its only
/// constructor.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct FragmentRootLocation(u64);

const _: () = {
    assert!(size_of::<FragmentRootLocation>() == 8);
    assert!(align_of::<FragmentRootLocation>() == 8);
    assert!(ROOT_OFFSET_SHIFT + 33 <= 64);
};

impl FragmentRootLocation {
    const fn new(shape: FragmentRootShape, segment: SegmentId, offset: WordOffset) -> Self {
        Self(
            (offset.get() << ROOT_OFFSET_SHIFT)
                | ((segment.get() as u64) << ROOT_SEGMENT_SHIFT)
                | shape as u64,
        )
    }

    const fn shape(self) -> FragmentRootShape {
        if self.0 & 1 == 0 {
            FragmentRootShape::Boxed
        } else {
            FragmentRootShape::Cons
        }
    }

    const fn segment(self) -> u32 {
        ((self.0 >> ROOT_SEGMENT_SHIFT) & ((1_u64 << 28) - 1)) as u32
    }

    const fn offset(self) -> u64 {
        self.0 >> ROOT_OFFSET_SHIFT
    }

    pub(super) const fn from_region_set_detach(
        shape: FragmentRootShape,
        segment: SegmentId,
        offset: WordOffset,
    ) -> Self {
        Self::new(shape, segment, offset)
    }

    pub(super) const fn same_backing_selector(self) -> u64 {
        self.0
    }

    pub(super) const fn from_same_backing_selector(selector: u64) -> Option<Self> {
        if selector < (1_u64 << 63) {
            Some(Self(selector))
        } else {
            None
        }
    }
}

impl fmt::Debug for FragmentRootLocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FragmentRootLocation(..)")
    }
}

/// Admitted object shape in an unpublished structural ledger.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FragmentObjectShape {
    /// Canonical tuple header followed by term-bearing fields.
    Tuple,
    /// Canonical finite IEEE-754 payload.
    Float,
    /// Canonical signed magnitude outside the i60 immediate range.
    BigInt,
    /// Exact VM-local reference scalar shell.
    Ref,
    /// Exact VM-local port scalar shell.
    Port,
    /// Exact VM-local process identity scalar shell.
    Pid,
    /// Dormant local or external fun metadata with ordered environment values.
    Fun,
    /// Self-describing OTP 29 native record with ordered value children.
    NativeRecord,
    /// FlatMap header, pair count, actual keys tuple reference, then values.
    ///
    /// Structural sealing preserves the key tuple and its sharing with other
    /// map heads. It does not certify BEAM key order or uniqueness; the
    /// private persistent-map semantic planner owns that validation.
    FlatMap,
    /// Checked alternating key/value fields from a topology-erased source.
    ///
    /// The source may be a raw resident HAMT enumeration or portable unordered
    /// ETF pairs. Structural sealing preserves physical order only long enough
    /// for the private persistent-map planner to validate and canonicalize it
    /// with exact destination-VM semantics. No pair order, source topology,
    /// routing hash, or cache becomes Fragment authority.
    HamtMap,
    /// Canonical binary value, either inline or backed by one manifest edge.
    Binary,
    /// Canonical non-byte-aligned bitstring with inline or leased storage.
    BitBinary,
    /// Exact external resource lease-ID shell.
    Resource,
    /// Exact manifest-owned magic-reference lease-ID shell.
    MagicRef,
    /// Two headerless term-bearing words.
    Cons,
}

impl FragmentObjectShape {
    const fn root_shape(self) -> FragmentRootShape {
        match self {
            Self::Tuple
            | Self::Float
            | Self::BigInt
            | Self::Ref
            | Self::Port
            | Self::Pid
            | Self::Fun
            | Self::NativeRecord
            | Self::FlatMap
            | Self::HamtMap
            | Self::Binary
            | Self::BitBinary
            | Self::Resource
            | Self::MagicRef => FragmentRootShape::Boxed,
            Self::Cons => FragmentRootShape::Cons,
        }
    }

    const fn is_boxed(self) -> bool {
        !matches!(self, Self::Cons)
    }
}

const FRAGMENT_BINARY_INLINE_BITS_LIMIT: u64 = 512;
const FRAGMENT_BINARY_LEASED_PAYLOAD_WORDS: usize = 4;
pub(super) const FRAGMENT_EXTERNAL_IDENTITY_MARKER: u64 = 1 << 60;
pub(super) const FRAGMENT_PERSISTENT_MAP_MARKER: u64 = 1 << 59;
pub(super) const FRAGMENT_FUN_METADATA_WORDS: usize = 14;

/// Physical shell provenance, independent of Module/Persistent origins.
/// Global exports are literal coordinates; copied exports occupy heap shells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FunCarrier {
    Local,
    GlobalExport,
    CopiedExternal,
}

impl FunCarrier {
    pub(super) const fn kind(self) -> FunKind {
        match self {
            Self::Local => FunKind::Local,
            Self::GlobalExport | Self::CopiedExternal => FunKind::External,
        }
    }

    pub(super) const fn ordinary(kind: FunKind) -> Self {
        match kind {
            FunKind::Local => Self::Local,
            FunKind::External => Self::GlobalExport,
        }
    }

    pub(super) const fn literal_copy(self) -> Self {
        match self {
            Self::GlobalExport => Self::CopiedExternal,
            other => other,
        }
    }

    pub(super) fn heap_words(self, env: usize) -> Option<usize> {
        match self {
            Self::GlobalExport => Some(0),
            Self::Local | Self::CopiedExternal => env.checked_add(2),
        }
    }

    pub(super) const fn fragment_tag(self) -> u64 {
        match self {
            Self::Local => 0,
            Self::GlobalExport => 1,
            Self::CopiedExternal => 2,
        }
    }

    fn from_fragment_tag(tag: u64) -> Option<Self> {
        match tag {
            0 => Some(Self::Local),
            1 => Some(Self::GlobalExport),
            2 => Some(Self::CopiedExternal),
            _ => None,
        }
    }
}

/// Value-only view of one dormant fun carrier.
pub(super) struct FragmentFunProjection<'backing> {
    pub(super) carrier: FunCarrier,
    pub(super) module: AtomIndex,
    pub(super) function: AtomIndex,
    pub(super) arity: u32,
    pub(super) fun_label: u32,
    pub(super) index: u32,
    pub(super) old_index: i32,
    pub(super) old_uniq: u32,
    pub(super) new_uniq: Option<[u8; 16]>,
    pub(super) creator: Option<ValidatedLocalIdentityPayload>,
    pub(super) env: &'backing [FragmentStorageWord],
}

#[derive(Clone, Copy)]
pub(super) enum FragmentBinaryProjection<'backing> {
    Inline {
        kind: ObjectKind,
        bit_len: u64,
        data: &'backing [FragmentStorageWord],
    },
    Leased {
        kind: ObjectKind,
        bit_len: u64,
        bit_start: u64,
        lease_id: NonZeroU32,
        lease_word_offset: u64,
    },
    Alias {
        kind: ObjectKind,
        bit_len: u64,
        bit_start: u64,
        carrier: FragmentReference,
    },
}

/// Shape-only view of one structurally sealed flat-map or raw-HAMT carrier.
///
/// Pair order and exact-key uniqueness are deliberately not certified here.
/// The private persistent-map semantic planner validates both before Store or
/// B5 publication.
#[derive(Clone, Copy)]
pub(super) struct FragmentStructuralMapProjection<'backing> {
    backing: &'backing FragmentBackingV1,
    fields: FragmentStructuralMapFields<'backing>,
}

/// Exact physical role of one node in a structurally sealed raw HAMT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentStructuralHamtNodeKind {
    /// The public map head and its admitted size metadata.
    Head { bitmap: u16, map_size: usize },
    /// One private bitmap node and its child bitmap.
    Bitmap { bitmap: u16 },
    /// One private collision tuple and its pair count.
    Collision { pair_count: usize },
    /// One private leaf cons containing exactly a key and value.
    Leaf,
}

/// Checked physical child words for one raw HAMT node.
#[derive(Clone, Copy)]
pub(super) struct FragmentStructuralHamtNodeProjection<'backing> {
    pub(super) kind: FragmentStructuralHamtNodeKind,
    pub(super) children: &'backing [FragmentStorageWord],
}

#[derive(Clone, Copy)]
enum FragmentStructuralMapFields<'backing> {
    Flat {
        root: ResolvedFragmentRoot,
        keys_tuple: Option<ResolvedFragmentRoot>,
        keys: &'backing [FragmentStorageWord],
        values: &'backing [FragmentStorageWord],
    },
    Hamt {
        root: ResolvedFragmentRoot,
        pair_count: usize,
    },
}

#[derive(Clone, Copy)]
enum FragmentStructuralHamtFrameKind {
    Head,
    Bitmap,
    Collision,
}

#[derive(Clone, Copy)]
struct FragmentStructuralHamtFrame {
    node: ResolvedFragmentRoot,
    kind: FragmentStructuralHamtFrameKind,
    next_child: usize,
}

#[derive(Clone, Copy)]
#[allow(
    clippy::large_enum_variant,
    reason = "the bounded HAMT route stays inline so the Copy cursor needs no allocation"
)]
enum FragmentStructuralMapCursorFields {
    Flat {
        root: ResolvedFragmentRoot,
    },
    Hamt {
        frames: [Option<FragmentStructuralHamtFrame>; 18],
        depth: usize,
    },
}

/// Allocation-free ordered traversal of one sealed Fragment map.
///
/// The cursor keeps only source-qualified coordinates and traversal progress.
/// A caller can retain it across bounded resumptions, then resolve the current
/// words from the still-rooted backing without retaining heap borrows.
#[derive(Clone, Copy)]
pub(super) struct FragmentStructuralMapCursor {
    fields: FragmentStructuralMapCursorFields,
    pair_count: usize,
    emitted: usize,
}

impl FragmentStructuralMapCursor {
    pub(super) const fn pair_count(&self) -> usize {
        self.pair_count
    }

    pub(super) fn next_pair(
        &mut self,
        backing: &FragmentBackingV1,
    ) -> Result<Option<(FragmentStorageWord, FragmentStorageWord)>, FragmentProjectionRejection>
    {
        Ok(self.next_entry(backing)?.map(|(_, pair)| pair))
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn next_hamt_leaf_and_pair(
        &mut self,
        backing: &FragmentBackingV1,
    ) -> Result<
        Option<(
            FragmentRootLocation,
            (FragmentStorageWord, FragmentStorageWord),
        )>,
        FragmentProjectionRejection,
    > {
        match self.next_entry(backing)? {
            Some((Some(leaf), pair)) => Ok(Some((leaf, pair))),
            Some((None, _)) => Err(FragmentProjectionRejection::MalformedObject),
            None => Ok(None),
        }
    }

    #[allow(clippy::type_complexity)]
    fn next_entry(
        &mut self,
        backing: &FragmentBackingV1,
    ) -> Result<
        Option<(
            Option<FragmentRootLocation>,
            (FragmentStorageWord, FragmentStorageWord),
        )>,
        FragmentProjectionRejection,
    > {
        match &mut self.fields {
            FragmentStructuralMapCursorFields::Flat { root } => {
                if self.emitted == self.pair_count {
                    return Ok(None);
                }
                let projection = backing.structural_map_projection(*root)?;
                let FragmentStructuralMapFields::Flat { keys, values, .. } = projection.fields
                else {
                    return Err(FragmentProjectionRejection::MalformedObject);
                };
                if keys.len() != self.pair_count || values.len() != self.pair_count {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                let index = self.emitted;
                let pair = (
                    *keys
                        .get(index)
                        .ok_or(FragmentProjectionRejection::MalformedObject)?,
                    *values
                        .get(index)
                        .ok_or(FragmentProjectionRejection::MalformedObject)?,
                );
                self.emitted = self
                    .emitted
                    .checked_add(1)
                    .ok_or(FragmentProjectionRejection::MalformedObject)?;
                Ok(Some((None, pair)))
            }
            FragmentStructuralMapCursorFields::Hamt { frames, depth } => loop {
                if *depth == 0 {
                    if self.emitted != self.pair_count {
                        return Err(FragmentProjectionRejection::MalformedObject);
                    }
                    return Ok(None);
                }
                let frame_index = *depth - 1;
                let (word, parent_kind) = {
                    let frame = frames[frame_index]
                        .as_mut()
                        .ok_or(FragmentProjectionRejection::MalformedObject)?;
                    let children = backing.structural_hamt_children(frame.node, frame.kind)?;
                    let word = children.get(frame.next_child).copied();
                    if word.is_some() {
                        frame.next_child = frame
                            .next_child
                            .checked_add(1)
                            .ok_or(FragmentProjectionRejection::MalformedObject)?;
                    }
                    (word, frame.kind)
                };
                let Some(word) = word else {
                    frames[frame_index] = None;
                    *depth -= 1;
                    continue;
                };
                let expected_kind =
                    matches!(parent_kind, FragmentStructuralHamtFrameKind::Collision)
                        .then_some(FragmentReferenceKind::Cons);
                let child = backing.fragment_map_child(word, expected_kind)?;
                let role = backing.fragment_map_allocation_role(child)?;
                match role {
                    FragmentMapAllocationRole::Leaf => {
                        if self.emitted >= self.pair_count {
                            return Err(FragmentProjectionRejection::MalformedObject);
                        }
                        let fields = backing.object_fields(child)?;
                        let pair = (
                            *fields
                                .first()
                                .ok_or(FragmentProjectionRejection::MalformedObject)?,
                            *fields
                                .get(1)
                                .ok_or(FragmentProjectionRejection::MalformedObject)?,
                        );
                        if fields.len() != 2 {
                            return Err(FragmentProjectionRejection::MalformedObject);
                        }
                        self.emitted = self
                            .emitted
                            .checked_add(1)
                            .ok_or(FragmentProjectionRejection::MalformedObject)?;
                        return Ok(Some((Some(child.root_location()), pair)));
                    }
                    FragmentMapAllocationRole::Bitmap => {
                        if matches!(parent_kind, FragmentStructuralHamtFrameKind::Collision) {
                            return Err(FragmentProjectionRejection::MalformedObject);
                        }
                        push_fragment_hamt_frame(
                            frames,
                            depth,
                            FragmentStructuralHamtFrame {
                                node: child,
                                kind: FragmentStructuralHamtFrameKind::Bitmap,
                                next_child: 0,
                            },
                        )?;
                    }
                    FragmentMapAllocationRole::Collision => {
                        if matches!(parent_kind, FragmentStructuralHamtFrameKind::Collision) {
                            return Err(FragmentProjectionRejection::MalformedObject);
                        }
                        push_fragment_hamt_frame(
                            frames,
                            depth,
                            FragmentStructuralHamtFrame {
                                node: child,
                                kind: FragmentStructuralHamtFrameKind::Collision,
                                next_child: 0,
                            },
                        )?;
                    }
                    FragmentMapAllocationRole::Head => {
                        return Err(FragmentProjectionRejection::MalformedObject);
                    }
                }
            },
        }
    }
}

fn push_fragment_hamt_frame(
    frames: &mut [Option<FragmentStructuralHamtFrame>; 18],
    depth: &mut usize,
    frame: FragmentStructuralHamtFrame,
) -> Result<(), FragmentProjectionRejection> {
    let slot = frames
        .get_mut(*depth)
        .ok_or(FragmentProjectionRejection::MalformedObject)?;
    *slot = Some(frame);
    *depth = (*depth)
        .checked_add(1)
        .ok_or(FragmentProjectionRejection::MalformedObject)?;
    Ok(())
}

impl<'backing> FragmentStructuralMapProjection<'backing> {
    pub(super) const fn pair_count(self) -> usize {
        match self.fields {
            FragmentStructuralMapFields::Flat { keys, .. } => keys.len(),
            FragmentStructuralMapFields::Hamt { pair_count, .. } => pair_count,
        }
    }

    pub(super) const fn flat_keys_tuple(self) -> Option<ResolvedFragmentRoot> {
        match self.fields {
            FragmentStructuralMapFields::Flat { keys_tuple, .. } => keys_tuple,
            FragmentStructuralMapFields::Hamt { .. } => None,
        }
    }

    pub(super) const fn flat_values(self) -> Option<&'backing [FragmentStorageWord]> {
        match self.fields {
            FragmentStructuralMapFields::Flat { values, .. } => Some(values),
            FragmentStructuralMapFields::Hamt { .. } => None,
        }
    }

    pub(super) fn pair(self, index: usize) -> Option<(FragmentStorageWord, FragmentStorageWord)> {
        match self.fields {
            FragmentStructuralMapFields::Flat { keys, values, .. } => {
                Some((*keys.get(index)?, *values.get(index)?))
            }
            FragmentStructuralMapFields::Hamt { .. } => {
                let target = index.checked_add(1)?;
                if index >= self.pair_count() {
                    return None;
                }
                let mut cursor = self.cursor().ok()?;
                loop {
                    let pair = cursor.next_pair(self.backing).ok()??;
                    if cursor.emitted == target {
                        return Some(pair);
                    }
                }
            }
        }
    }

    pub(super) fn cursor(self) -> Result<FragmentStructuralMapCursor, FragmentProjectionRejection> {
        match self.fields {
            FragmentStructuralMapFields::Flat { root, keys, .. } => {
                Ok(FragmentStructuralMapCursor {
                    fields: FragmentStructuralMapCursorFields::Flat { root },
                    pair_count: keys.len(),
                    emitted: 0,
                })
            }
            FragmentStructuralMapFields::Hamt { root, pair_count } => {
                let mut frames = [None; 18];
                frames[0] = Some(FragmentStructuralHamtFrame {
                    node: root,
                    kind: FragmentStructuralHamtFrameKind::Head,
                    next_child: 0,
                });
                Ok(FragmentStructuralMapCursor {
                    fields: FragmentStructuralMapCursorFields::Hamt { frames, depth: 1 },
                    pair_count,
                    emitted: 0,
                })
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct FragmentResourceProjection {
    pub(super) lease_id: NonZeroU32,
    pub(super) lease_word_offset: WordOffset,
}

#[derive(Clone, Copy)]
pub(super) struct FragmentMagicProjection {
    pub(super) lease_id: NonZeroU32,
    pub(super) lease_word_offset: WordOffset,
}

#[derive(Clone, Copy)]
pub(super) struct FragmentExternalIdentityProjection {
    pub(super) kind: ObjectKind,
    pub(super) lease_id: NonZeroU32,
    pub(super) lease_word_offset: WordOffset,
}

#[derive(Clone, Copy)]
pub(super) struct FragmentPersistentMapProjection {
    pub(super) lease_id: NonZeroU32,
    pub(super) lease_word_offset: WordOffset,
}

#[derive(Clone, Copy)]
pub(super) enum FragmentManifestProjection<'backing> {
    Binary(FragmentBinaryProjection<'backing>),
    Resource(FragmentResourceProjection),
    Magic(FragmentMagicProjection),
    ExternalIdentity(FragmentExternalIdentityProjection),
    PersistentMap(FragmentPersistentMapProjection),
}

/// Closed sign code in one immutable Fragment bignum payload.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u64)]
pub enum FragmentBigIntSign {
    /// Strictly positive magnitude.
    Positive = 0,
    /// Strictly negative magnitude.
    Negative = 1,
}

/// Why a proof builder could not encode one numeric Fragment payload.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentNumericPayloadRejection {
    /// Nonfinite floats are not valid BEAM terms.
    NonFiniteFloat,
}

/// Why a proof builder could not encode one manifest lease-ID payload.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentLeaseIdRejection {
    /// The nonzero ID exceeds the shared 28-bit external-owner schema.
    LeaseIdOutsideSchema,
}

/// One exact object start in an unpublished segment ledger.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FragmentObjectStart {
    offset: WordOffset,
    shape: FragmentObjectShape,
    private_map_allocation: bool,
}

impl FragmentObjectStart {
    const fn new(offset: WordOffset, shape: FragmentObjectShape) -> Self {
        Self {
            offset,
            shape,
            private_map_allocation: false,
        }
    }

    const fn private_map_allocation(offset: WordOffset, shape: FragmentObjectShape) -> Self {
        Self {
            offset,
            shape,
            private_map_allocation: true,
        }
    }

    pub(super) const fn from_region_set_detach(
        offset: WordOffset,
        shape: FragmentObjectShape,
    ) -> Self {
        Self::new(offset, shape)
    }

    pub(super) const fn private_map_from_region_set_detach(
        offset: WordOffset,
        shape: FragmentObjectShape,
    ) -> Self {
        Self::private_map_allocation(offset, shape)
    }
}

/// One unpublished structural segment input.
///
/// `words.len()` is the initialized allocation length. `published_words` is
/// the claimed dense extent. Seal requires them to be equal while preserving
/// any unused `words.capacity()` after that extent.
#[doc(hidden)]
pub struct StructuralFragmentSegment {
    id: SegmentId,
    published_words: WordCount,
    words: FragmentVec<FragmentStorageWord>,
    object_starts: FragmentVec<FragmentObjectStart>,
}

/// Thread-bound unpublished input to the structural Fragment seal.
///
/// Sealing consumes this value. Rejection never returns its storage.
#[doc(hidden)]
pub struct FragmentStorageSealCandidate {
    segments: FragmentVec<StructuralFragmentSegment>,
    roots: FragmentBox<FragmentRootLocation>,
    _thread_bound: PhantomData<Rc<()>>,
    #[cfg(test)]
    drop_probe: Option<Arc<()>>,
}

impl StructuralFragmentSegment {
    pub(super) fn from_region_set_detach(
        id: SegmentId,
        published_words: WordCount,
        words: allocator_api2::vec::Vec<FragmentStorageWord, dreamvm_alloc::OriginAllocator>,
        object_starts: allocator_api2::vec::Vec<
            FragmentObjectStart,
            dreamvm_alloc::OriginAllocator,
        >,
    ) -> Self {
        Self {
            id,
            published_words,
            words: words.into(),
            object_starts: object_starts.into(),
        }
    }
}

impl FragmentStorageSealCandidate {
    pub(super) fn from_region_set_detach(
        segments: allocator_api2::vec::Vec<
            StructuralFragmentSegment,
            dreamvm_alloc::OriginAllocator,
        >,
        roots: impl Into<FragmentBox<FragmentRootLocation>>,
    ) -> Self {
        Self {
            segments: segments.into(),
            roots: roots.into(),
            _thread_bound: PhantomData,
            #[cfg(test)]
            drop_probe: None,
        }
    }

    #[cfg(test)]
    pub(super) fn start_seal_region_set_detach_with_fault(
        self,
        fault: RegionSetDetachStructuralFault,
    ) -> FragmentStorageSealSession {
        self.start_seal_with_fault(match fault {
            RegionSetDetachStructuralFault::ObjectIndexAllocation => {
                SealFault::ObjectIndexAllocation
            }
            RegionSetDetachStructuralFault::ColorAllocation => SealFault::ColorAllocation,
            RegionSetDetachStructuralFault::WorklistAllocation => SealFault::WorklistAllocation,
            RegionSetDetachStructuralFault::SealedSegmentAllocation => {
                SealFault::SealedSegmentAllocation
            }
            RegionSetDetachStructuralFault::StartIndexAllocation => SealFault::StartIndexAllocation,
            RegionSetDetachStructuralFault::CounterOverflow => SealFault::CounterOverflow,
        })
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RegionSetDetachStructuralFault {
    ObjectIndexAllocation,
    ColorAllocation,
    WorklistAllocation,
    SealedSegmentAllocation,
    StartIndexAllocation,
    CounterOverflow,
}

/// One fixed structural rejection class.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructuralFragmentSealRejection {
    /// The packed root table was empty.
    ZeroRoots,
    /// Segment identity, extent, or initialized-length validation failed.
    SegmentOrExtent,
    /// The object ledger overlapped, left a gap, or exceeded an extent.
    ObjectCoverage,
    /// A header kind had no admitted immutable scanner.
    UnsupportedObjectKind,
    /// A header or term-bearing field was not canonical Fragment storage.
    MalformedWord,
    /// A structurally valid atom word named no canonical registry entry.
    UnknownCanonicalAtom { index: u32 },
    /// A root did not resolve to an exact object start and shape.
    RootTarget,
    /// A local field did not resolve to an exact object start and shape.
    EdgeTarget,
    /// Iterative traversal observed an edge to a gray object.
    Cycle,
    /// At least one initialized object was outside the root union.
    UnreachableObject,
    /// A temporary or final immutable metadata allocation failed.
    TemporaryAllocation,
    /// Checked observer arithmetic overflowed.
    CounterOverflow,
}

impl StructuralFragmentSealRejection {
    const REPORT_BUCKET_WORDS: usize = 11;

    const fn index(self) -> usize {
        match self {
            Self::ZeroRoots => 0,
            Self::SegmentOrExtent => 1,
            Self::ObjectCoverage => 2,
            Self::UnsupportedObjectKind => 3,
            Self::MalformedWord => 4,
            Self::UnknownCanonicalAtom { .. } => 5,
            Self::RootTarget => 6,
            Self::EdgeTarget => 7,
            Self::Cycle => 8,
            Self::UnreachableObject => 9,
            Self::TemporaryAllocation => 10,
            Self::CounterOverflow => 11,
        }
    }

    const fn report_bucket(self) -> (usize, u32) {
        let logical = self.index();
        match logical {
            0..=4 => (logical, 0),
            5 => (4, 32),
            6..=11 => (logical - 1, 0),
            _ => unreachable!(),
        }
    }
}

/// Exact work, storage, and consuming-cleanup observation for one attempt.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuralFragmentSealReport {
    /// Seal attempts represented by this report.
    pub seal_attempts: u64,
    /// Successful attempts represented by this report.
    pub seal_successes: u64,
    /// Rejected attempts represented by this report.
    pub seal_rejections: u64,
    rejection_buckets: [u64; StructuralFragmentSealRejection::REPORT_BUCKET_WORDS],
    /// Segment records checked.
    pub segments_checked: u64,
    /// Packed roots checked.
    pub roots_checked: u64,
    /// Header, scalar-payload, and term-field word positions visited.
    pub published_words_scanned: u64,
    /// Objects admitted to the exact-start index.
    pub objects_indexed: u64,
    /// Admitted cons cells.
    pub cons_objects: u64,
    /// Admitted tuples.
    pub tuple_objects: u64,
    /// Objects rejected for an unsupported header kind.
    pub unsupported_objects: u64,
    /// Term-bearing fields decoded during layout validation.
    pub fields_decoded: u64,
    /// Local edges encountered during layout validation.
    pub layout_edges_examined: u64,
    /// Local edges resolved to an exact target and shape.
    pub local_edges_validated: u64,
    /// White objects entered by iterative traversal.
    pub traversal_objects_entered: u64,
    /// Local edges examined by iterative traversal.
    pub traversal_edges_examined: u64,
    /// Traversal edges that reached an already black object.
    pub shared_black_edges: u64,
    /// Traversal edges that reached a gray object.
    pub gray_cycle_edges: u64,
    /// White objects remaining after root traversal.
    pub unreachable_objects: u64,
    /// Words spanned by white objects after root traversal.
    pub unreachable_words: u64,
    /// Iterative traversal frame pushes.
    pub worklist_pushes: u64,
    /// Iterative traversal frame pops.
    pub worklist_pops: u64,
    /// Maximum simultaneous traversal frames.
    pub worklist_peak_len: u64,
    /// Initialized words in the candidate segment buffers.
    pub segment_live_words: u64,
    /// Allocated word capacity in candidate segment buffers.
    pub segment_capacity_words: u64,
    /// Allocated word capacity after the published extents.
    pub segment_slack_words: u64,
    /// Requested bytes occupied by initialized segment words.
    pub segment_live_requested_bytes: u64,
    /// Requested bytes reserved by segment word allocations.
    pub segment_capacity_requested_bytes: u64,
    /// Requested bytes reserved after initialized segment words.
    pub segment_slack_requested_bytes: u64,
    /// Packed root entries supplied by the candidate.
    pub root_count: u64,
    /// Requested bytes occupied by the candidate root table.
    pub root_requested_bytes: u64,
    /// Root bytes retained by a successful structural proof.
    pub retained_root_requested_bytes: u64,
    /// Object-ledger entries supplied by the builder.
    pub object_ledger_len: u64,
    /// Object-ledger entry capacity supplied by the builder.
    pub object_ledger_capacity: u64,
    /// Bytes in one builder object-ledger entry.
    pub object_ledger_element_bytes: u64,
    /// Requested bytes in all builder object ledgers.
    pub object_ledger_requested_bytes: u64,
    /// Published word positions represented by retained start metadata.
    pub start_index_word_len: u64,
    /// Word positions representable by the retained packed allocation.
    pub start_index_capacity_words: u64,
    /// Logical start-kind bits represented by the retained packed allocation.
    pub start_index_logical_bits: u64,
    /// Requested bytes retained by the packed exact-start allocation.
    pub start_index_requested_bytes: u64,
    /// Logical tri-color bits.
    pub color_state_logical_bits: u64,
    /// Physical tri-color byte entries.
    pub color_state_len: u64,
    /// Physical tri-color byte capacity.
    pub color_state_capacity: u64,
    /// Requested bytes in the physical tri-color allocation.
    pub color_state_requested_bytes: u64,
    /// Traversal frames remaining after the attempt.
    pub worklist_len: u64,
    /// Traversal frame capacity.
    pub worklist_capacity: u64,
    /// Bytes in one traversal frame.
    pub worklist_element_bytes: u64,
    /// Requested bytes in the traversal worklist allocation.
    pub worklist_requested_bytes: u64,
    /// Resolved local edge entries.
    pub adjacency_len: u64,
    /// Resolved local edge capacity.
    pub adjacency_capacity: u64,
    /// Bytes in one resolved local edge entry.
    pub adjacency_element_bytes: u64,
    /// Requested bytes in the resolved local edge allocation.
    pub adjacency_requested_bytes: u64,
    /// Requested bytes in object metadata, start lookup, segment extents,
    /// roots, and native-record permutation scratch.
    pub auxiliary_temporary_requested_bytes: u64,
    /// Maximum aggregate requested bytes in temporary heap allocations.
    pub temporary_requested_bytes_peak: u64,
    /// Temporary requested bytes retained after success.
    pub retained_temporary_requested_bytes: u64,
    /// Payload words copied during seal.
    pub payload_words_copied: u64,
    /// Local references rewritten during seal.
    pub references_swizzled: u64,
    /// Candidates consumed into structural success.
    pub candidates_consumed_into_success: u64,
    /// Candidates consumed by structural rejection.
    pub candidates_consumed_by_rejection: u64,
    /// Segment word allocations released after rejection.
    pub segment_allocations_released_after_rejection: u64,
    /// Packed root allocations released after rejection.
    pub root_allocations_released_after_rejection: u64,
    /// Structural cleanup attempts.
    pub structural_cleanup_attempts: u64,
    /// Successful structural cleanup attempts.
    pub structural_cleanup_successes: u64,
    /// Duplicate structural cleanup attempts.
    pub duplicate_structural_cleanup: u64,
}

impl StructuralFragmentSealReport {
    fn new() -> Self {
        Self {
            seal_attempts: 1,
            seal_successes: 0,
            seal_rejections: 0,
            rejection_buckets: [0; StructuralFragmentSealRejection::REPORT_BUCKET_WORDS],
            segments_checked: 0,
            roots_checked: 0,
            published_words_scanned: 0,
            objects_indexed: 0,
            cons_objects: 0,
            tuple_objects: 0,
            unsupported_objects: 0,
            fields_decoded: 0,
            layout_edges_examined: 0,
            local_edges_validated: 0,
            traversal_objects_entered: 0,
            traversal_edges_examined: 0,
            shared_black_edges: 0,
            gray_cycle_edges: 0,
            unreachable_objects: 0,
            unreachable_words: 0,
            worklist_pushes: 0,
            worklist_pops: 0,
            worklist_peak_len: 0,
            segment_live_words: 0,
            segment_capacity_words: 0,
            segment_slack_words: 0,
            segment_live_requested_bytes: 0,
            segment_capacity_requested_bytes: 0,
            segment_slack_requested_bytes: 0,
            root_count: 0,
            root_requested_bytes: 0,
            retained_root_requested_bytes: 0,
            object_ledger_len: 0,
            object_ledger_capacity: 0,
            object_ledger_element_bytes: size_of::<FragmentObjectStart>() as u64,
            object_ledger_requested_bytes: 0,
            start_index_word_len: 0,
            start_index_capacity_words: 0,
            start_index_logical_bits: 0,
            start_index_requested_bytes: 0,
            color_state_logical_bits: 0,
            color_state_len: 0,
            color_state_capacity: 0,
            color_state_requested_bytes: 0,
            worklist_len: 0,
            worklist_capacity: 0,
            worklist_element_bytes: size_of::<WalkFrame>() as u64,
            worklist_requested_bytes: 0,
            adjacency_len: 0,
            adjacency_capacity: 0,
            adjacency_element_bytes: size_of::<usize>() as u64,
            adjacency_requested_bytes: 0,
            auxiliary_temporary_requested_bytes: 0,
            temporary_requested_bytes_peak: 0,
            retained_temporary_requested_bytes: 0,
            payload_words_copied: 0,
            references_swizzled: 0,
            candidates_consumed_into_success: 0,
            candidates_consumed_by_rejection: 0,
            segment_allocations_released_after_rejection: 0,
            root_allocations_released_after_rejection: 0,
            structural_cleanup_attempts: 0,
            structural_cleanup_successes: 0,
            duplicate_structural_cleanup: 0,
        }
    }

    /// Return the fixed rejection-bucket count for `reason`.
    #[must_use]
    pub const fn rejection_count(&self, reason: StructuralFragmentSealRejection) -> u64 {
        let (word, shift) = reason.report_bucket();
        (self.rejection_buckets[word] >> shift) & u32::MAX as u64
    }
}

/// Consuming structural-seal failure without returned candidate storage.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuralFragmentSealError {
    reason: StructuralFragmentSealRejection,
    report: StructuralFragmentSealReport,
}

impl StructuralFragmentSealError {
    /// Exact fixed rejection class.
    #[must_use]
    pub const fn reason(&self) -> StructuralFragmentSealRejection {
        self.reason
    }

    /// Exact completed observation for the rejected attempt.
    #[must_use]
    pub const fn report(&self) -> &StructuralFragmentSealReport {
        &self.report
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum PackedFragmentStartKind {
    None = 0,
    Boxed = 1,
    Cons = 2,
    PrivateMapAllocation = 3,
}

impl PackedFragmentStartKind {
    const fn from_shape(shape: FragmentObjectShape) -> Self {
        match shape {
            FragmentObjectShape::Tuple
            | FragmentObjectShape::Float
            | FragmentObjectShape::BigInt
            | FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::Fun
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::FlatMap
            | FragmentObjectShape::HamtMap
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef => Self::Boxed,
            FragmentObjectShape::Cons => Self::Cons,
        }
    }

    const fn decode(bits: u8) -> Self {
        match bits & START_KIND_MASK {
            0 => Self::None,
            1 => Self::Boxed,
            2 => Self::Cons,
            _ => Self::PrivateMapAllocation,
        }
    }
}

struct PackedFragmentStartIndex {
    bytes: FragmentBox<u8>,
}

#[cfg(test)]
std::thread_local! {
    static TRACK_PACKED_START_INDEX_DROPS: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
    static PACKED_START_INDEX_DROPS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

#[cfg(test)]
impl Drop for PackedFragmentStartIndex {
    fn drop(&mut self) {
        TRACK_PACKED_START_INDEX_DROPS.with(|tracking| {
            if tracking.get() {
                PACKED_START_INDEX_DROPS.with(|drops| {
                    drops.set(drops.get().checked_add(1).expect("test drop count fits"));
                });
            }
        });
    }
}

impl PackedFragmentStartIndex {
    #[cfg(test)]
    fn new(
        word_len: usize,
        allocator: dreamvm_alloc::OriginAllocator,
    ) -> Result<Self, StructuralFragmentSealRejection> {
        let byte_len = word_len
            .checked_add(START_KINDS_PER_BYTE - 1)
            .ok_or(StructuralFragmentSealRejection::CounterOverflow)?
            / START_KINDS_PER_BYTE;
        let mut bytes = allocator_api2::vec::Vec::new_in(allocator);
        bytes
            .try_reserve_exact(byte_len)
            .map_err(|_| StructuralFragmentSealRejection::TemporaryAllocation)?;
        bytes.resize(byte_len, 0);
        Ok(Self {
            bytes: bytes.into_boxed_slice().into(),
        })
    }

    #[cfg(test)]
    fn record(
        &mut self,
        word_len: usize,
        offset: usize,
        object: &FragmentObjectStart,
    ) -> Result<(), StructuralFragmentSealRejection> {
        record_start_kind(&mut self.bytes, word_len, offset, object)
    }

    fn kind(&self, word_len: usize, offset: usize) -> PackedFragmentStartKind {
        if offset >= word_len {
            return PackedFragmentStartKind::None;
        }
        let byte_index = offset / START_KINDS_PER_BYTE;
        let shift = (offset % START_KINDS_PER_BYTE) * START_KIND_BITS as usize;
        self.bytes
            .get(byte_index)
            .map_or(PackedFragmentStartKind::None, |byte| {
                PackedFragmentStartKind::decode(*byte >> shift)
            })
    }

    fn is_private_map_allocation(&self, word_len: usize, offset: usize) -> bool {
        self.kind(word_len, offset) == PackedFragmentStartKind::PrivateMapAllocation
    }

    fn requested_bytes(&self) -> usize {
        self.bytes.len()
    }
}

fn record_start_kind(
    bytes: &mut [u8],
    word_len: usize,
    offset: usize,
    object: &FragmentObjectStart,
) -> Result<(), StructuralFragmentSealRejection> {
    if offset >= word_len {
        return Err(StructuralFragmentSealRejection::ObjectCoverage);
    }
    let byte_index = offset / START_KINDS_PER_BYTE;
    let shift = (offset % START_KINDS_PER_BYTE) * START_KIND_BITS as usize;
    let byte = bytes
        .get_mut(byte_index)
        .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
    let mask = START_KIND_MASK << shift;
    if *byte & mask != 0 {
        return Err(StructuralFragmentSealRejection::ObjectCoverage);
    }
    let kind = if object.private_map_allocation {
        PackedFragmentStartKind::PrivateMapAllocation
    } else {
        PackedFragmentStartKind::from_shape(object.shape)
    };
    *byte |= (kind as u8) << shift;
    Ok(())
}

/// One immutable Fragment segment with dense identity and exact starts.
struct SealedFragmentSegment {
    _id: SegmentId,
    _extent: WordCount,
    words: FragmentVec<FragmentStorageWord>,
    start_index: PackedFragmentStartIndex,
}

impl SealedFragmentSegment {
    fn exact_start_shape(&self, offset: WordOffset) -> Option<FragmentObjectShape> {
        self.exact_start_shape_and_span(offset)
            .map(|(shape, _)| shape)
    }

    fn exact_public_start_shape_and_span(
        &self,
        offset: WordOffset,
    ) -> Option<(FragmentObjectShape, usize)> {
        let extent = usize::try_from(self._extent.get()).ok()?;
        let offset = usize::try_from(offset.get()).ok()?;
        match self.start_index.kind(extent, offset) {
            PackedFragmentStartKind::None | PackedFragmentStartKind::PrivateMapAllocation => None,
            PackedFragmentStartKind::Boxed => {
                exact_boxed_shape_and_span(&self.words, offset, extent)
            }
            PackedFragmentStartKind::Cons => offset
                .checked_add(2)
                .filter(|end| *end <= extent && *end <= self.words.len())
                .map(|_| (FragmentObjectShape::Cons, 2)),
        }
    }

    fn exact_start_shape_and_span(
        &self,
        offset: WordOffset,
    ) -> Option<(FragmentObjectShape, usize)> {
        let extent = usize::try_from(self._extent.get()).ok()?;
        let offset = usize::try_from(offset.get()).ok()?;
        match self.start_index.kind(extent, offset) {
            PackedFragmentStartKind::None => None,
            PackedFragmentStartKind::Boxed => {
                exact_boxed_shape_and_span(&self.words, offset, extent)
            }
            PackedFragmentStartKind::Cons => offset
                .checked_add(2)
                .filter(|end| *end <= extent && *end <= self.words.len())
                .map(|_| (FragmentObjectShape::Cons, 2)),
            PackedFragmentStartKind::PrivateMapAllocation => {
                match self.words.get(offset)?.decode().ok()? {
                    DecodedFragmentStorageWord::Header(header) => {
                        let first = offset.checked_add(1)?;
                        let payload_words = usize::try_from(header.payload_words()).ok()?;
                        let end = first.checked_add(payload_words)?;
                        if end > extent || end > self.words.len() {
                            return None;
                        }
                        let payload = self.words.get(first..end)?;
                        match header.kind() {
                            ObjectKind::HamtMap
                                if fragment_hamt_payload_layout(payload, true).is_some() =>
                            {
                                Some((FragmentObjectShape::HamtMap, payload_words + 1))
                            }
                            ObjectKind::Tuple => {
                                exact_boxed_shape_and_span(&self.words, offset, extent)
                            }
                            _ => None,
                        }
                    }
                    _ => offset
                        .checked_add(2)
                        .filter(|end| *end <= extent && *end <= self.words.len())
                        .map(|_| (FragmentObjectShape::Cons, 2)),
                }
            }
        }
    }
}

fn exact_boxed_shape_and_span(
    words: &[FragmentStorageWord],
    offset: usize,
    extent: usize,
) -> Option<(FragmentObjectShape, usize)> {
    let header = match words.get(offset)?.decode().ok()? {
        DecodedFragmentStorageWord::Header(header) => header,
        _ => return None,
    };
    let payload_words = usize::try_from(header.payload_words()).ok()?;
    let first = offset.checked_add(1)?;
    let end = first.checked_add(payload_words)?;
    if end > extent || end > words.len() {
        return None;
    }
    let payload = words.get(first..end)?;
    let shape = match header.kind() {
        ObjectKind::Tuple => FragmentObjectShape::Tuple,
        ObjectKind::Float if payload.len() == 1 => f64::from_bits(payload[0].scalar_payload_bits())
            .is_finite()
            .then_some(FragmentObjectShape::Float)?,
        ObjectKind::BigInt if canonical_bigint_payload(payload) => FragmentObjectShape::BigInt,
        ObjectKind::Ref
            if fragment_external_identity_payload(ObjectKind::Ref, payload, offset).is_ok()
                || validate_local_identity_payload(ObjectKind::Ref, payload).is_some() =>
        {
            FragmentObjectShape::Ref
        }
        ObjectKind::Port
            if fragment_external_identity_payload(ObjectKind::Port, payload, offset).is_ok()
                || validate_local_identity_payload(ObjectKind::Port, payload).is_some() =>
        {
            FragmentObjectShape::Port
        }
        ObjectKind::Pid
            if fragment_external_identity_payload(ObjectKind::Pid, payload, offset).is_ok()
                || validate_local_identity_payload(ObjectKind::Pid, payload).is_some() =>
        {
            FragmentObjectShape::Pid
        }
        ObjectKind::Fun if fragment_fun_shape(payload).is_some() => FragmentObjectShape::Fun,
        ObjectKind::NativeRecord if native_record_shape_layout(payload).is_some() => {
            FragmentObjectShape::NativeRecord
        }
        ObjectKind::FlatMap if fragment_flat_map_shape(payload) => FragmentObjectShape::FlatMap,
        ObjectKind::HamtMap
            if fragment_persistent_map_payload(payload, offset).is_ok()
                || fragment_hamt_payload_layout(payload, false).is_some() =>
        {
            FragmentObjectShape::HamtMap
        }
        ObjectKind::Binary | ObjectKind::BitBinary => {
            match fragment_binary_payload(header.kind(), payload, offset).ok()? {
                FragmentBinaryProjection::Inline { kind, .. }
                | FragmentBinaryProjection::Leased { kind, .. }
                | FragmentBinaryProjection::Alias { kind, .. } => match kind {
                    ObjectKind::Binary => FragmentObjectShape::Binary,
                    ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
                    _ => unreachable!("binary validation returns a binary family"),
                },
            }
        }
        ObjectKind::Resource => {
            fragment_resource_payload(payload, offset).ok()?;
            FragmentObjectShape::Resource
        }
        ObjectKind::MagicRef => {
            fragment_magic_payload(payload, offset).ok()?;
            FragmentObjectShape::MagicRef
        }
        _ => return None,
    };
    Some((shape, payload_words.checked_add(1)?))
}

fn fragment_flat_map_shape(payload: &[FragmentStorageWord]) -> bool {
    let Some((&count_word, rest)) = payload.split_first() else {
        return false;
    };
    let Ok(count) = usize::try_from(count_word.scalar_payload_bits()) else {
        return false;
    };
    if count.checked_add(1) != Some(rest.len()) {
        return false;
    }
    let Some((&keys, values)) = rest.split_first() else {
        return false;
    };
    if values.len() != count {
        return false;
    }
    if count == 0 {
        keys == FragmentStorageWord::empty_tuple()
    } else {
        matches!(keys.decode(), Ok(DecodedFragmentStorageWord::Local(reference))
            if reference.kind() == super::FragmentReferenceKind::Boxed)
    }
}

fn fragment_hamt_payload_layout(
    payload: &[FragmentStorageWord],
    private_bitmap: bool,
) -> Option<(usize, usize)> {
    let control_words = if private_bitmap { 1 } else { 2 };
    if payload.len() <= control_words {
        return None;
    }
    let bitmap = u16::try_from(payload.first()?.scalar_payload_bits()).ok()?;
    if bitmap == 0 {
        return None;
    }
    let child_count = payload.len().checked_sub(control_words)?;
    if bitmap.count_ones() as usize != child_count {
        return None;
    }
    if !private_bitmap {
        let map_size = payload.get(1)?.scalar_payload_bits();
        if map_size == 0 {
            return None;
        }
    }
    Some((control_words, child_count))
}

fn fragment_external_identity_payload(
    kind: ObjectKind,
    payload: &[FragmentStorageWord],
    object_offset: usize,
) -> Result<FragmentExternalIdentityProjection, FragmentProjectionRejection> {
    if !matches!(kind, ObjectKind::Ref | ObjectKind::Port | ObjectKind::Pid) {
        return Err(FragmentProjectionRejection::MalformedObject);
    }
    let [marker, lease_word] = payload else {
        return Err(FragmentProjectionRejection::MalformedObject);
    };
    if marker.scalar_payload_bits() != FRAGMENT_EXTERNAL_IDENTITY_MARKER {
        return Err(FragmentProjectionRejection::MalformedObject);
    }
    let raw_id = u32::try_from(lease_word.scalar_payload_bits())
        .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
    if raw_id > MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
        return Err(FragmentProjectionRejection::MalformedObject);
    }
    let lease_id = NonZeroU32::new(raw_id).ok_or(FragmentProjectionRejection::MalformedObject)?;
    let lease_word_offset = u64::try_from(object_offset)
        .ok()
        .and_then(|offset| offset.checked_add(2))
        .and_then(|offset| WordOffset::new(offset).ok())
        .ok_or(FragmentProjectionRejection::MalformedObject)?;
    Ok(FragmentExternalIdentityProjection {
        kind,
        lease_id,
        lease_word_offset,
    })
}

fn fragment_persistent_map_payload(
    payload: &[FragmentStorageWord],
    object_offset: usize,
) -> Result<FragmentPersistentMapProjection, FragmentProjectionRejection> {
    let [marker, lease_word] = payload else {
        return Err(FragmentProjectionRejection::MalformedObject);
    };
    if marker.scalar_payload_bits() != FRAGMENT_PERSISTENT_MAP_MARKER {
        return Err(FragmentProjectionRejection::MalformedObject);
    }
    let raw_id = u32::try_from(lease_word.scalar_payload_bits())
        .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
    if raw_id > MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
        return Err(FragmentProjectionRejection::MalformedObject);
    }
    let lease_id = NonZeroU32::new(raw_id).ok_or(FragmentProjectionRejection::MalformedObject)?;
    let lease_word_offset = u64::try_from(object_offset)
        .ok()
        .and_then(|offset| offset.checked_add(2))
        .and_then(|offset| WordOffset::new(offset).ok())
        .ok_or(FragmentProjectionRejection::MalformedObject)?;
    Ok(FragmentPersistentMapProjection {
        lease_id,
        lease_word_offset,
    })
}

fn fragment_magic_payload(
    payload: &[FragmentStorageWord],
    object_offset: usize,
) -> Result<FragmentMagicProjection, FragmentProjectionRejection> {
    let [lease_word] = payload else {
        return Err(FragmentProjectionRejection::MalformedObject);
    };
    let raw_id = u32::try_from(lease_word.scalar_payload_bits())
        .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
    if raw_id > MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
        return Err(FragmentProjectionRejection::MalformedObject);
    }
    let lease_id = NonZeroU32::new(raw_id).ok_or(FragmentProjectionRejection::MalformedObject)?;
    let lease_word_offset = u64::try_from(object_offset)
        .ok()
        .and_then(|offset| offset.checked_add(1))
        .and_then(|offset| WordOffset::new(offset).ok())
        .ok_or(FragmentProjectionRejection::MalformedObject)?;
    Ok(FragmentMagicProjection {
        lease_id,
        lease_word_offset,
    })
}

fn fragment_resource_payload(
    payload: &[FragmentStorageWord],
    object_offset: usize,
) -> Result<FragmentResourceProjection, FragmentProjectionRejection> {
    let [lease_word] = payload else {
        return Err(FragmentProjectionRejection::MalformedObject);
    };
    let raw_id = u32::try_from(lease_word.scalar_payload_bits())
        .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
    if raw_id > MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
        return Err(FragmentProjectionRejection::MalformedObject);
    }
    let lease_id = NonZeroU32::new(raw_id).ok_or(FragmentProjectionRejection::MalformedObject)?;
    let lease_word_offset = u64::try_from(object_offset)
        .ok()
        .and_then(|offset| offset.checked_add(1))
        .and_then(|offset| WordOffset::new(offset).ok())
        .ok_or(FragmentProjectionRejection::MalformedObject)?;
    Ok(FragmentResourceProjection {
        lease_id,
        lease_word_offset,
    })
}

fn fragment_binary_payload(
    kind: ObjectKind,
    payload: &[FragmentStorageWord],
    object_offset: usize,
) -> Result<FragmentBinaryProjection<'_>, FragmentProjectionRejection> {
    if !matches!(kind, ObjectKind::Binary | ObjectKind::BitBinary) || payload.len() < 2 {
        return Err(FragmentProjectionRejection::MalformedObject);
    }
    let mode = payload[0].scalar_payload_bits();
    let bit_len = payload[1].scalar_payload_bits();
    let canonical_family = match kind {
        ObjectKind::Binary => bit_len.is_multiple_of(8),
        ObjectKind::BitBinary => !bit_len.is_multiple_of(8),
        _ => false,
    };
    if !canonical_family {
        return Err(FragmentProjectionRejection::MalformedObject);
    }
    match mode {
        BINARY_WINDOW_INLINE => {
            if bit_len > FRAGMENT_BINARY_INLINE_BITS_LIMIT {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
            let data_words = usize::try_from(bit_len.div_ceil(64))
                .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
            if payload.len() != data_words + 2 {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
            let data = &payload[2..];
            let tail = bit_len % 64;
            if tail != 0 {
                let last = data
                    .last()
                    .ok_or(FragmentProjectionRejection::MalformedObject)?
                    .scalar_payload_bits();
                let significant = u64::MAX << (64 - tail);
                if last & !significant != 0 {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
            }
            Ok(FragmentBinaryProjection::Inline {
                kind,
                bit_len,
                data,
            })
        }
        BINARY_WINDOW_LEASED => {
            if payload.len() != FRAGMENT_BINARY_LEASED_PAYLOAD_WORDS {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
            let bit_start = payload[2].scalar_payload_bits();
            let raw_id = u32::try_from(payload[3].scalar_payload_bits())
                .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
            if raw_id > MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
            let lease_id =
                NonZeroU32::new(raw_id).ok_or(FragmentProjectionRejection::MalformedObject)?;
            let lease_word_offset = u64::try_from(object_offset)
                .ok()
                .and_then(|offset| offset.checked_add(4))
                .ok_or(FragmentProjectionRejection::MalformedObject)?;
            Ok(FragmentBinaryProjection::Leased {
                kind,
                bit_len,
                bit_start,
                lease_id,
                lease_word_offset,
            })
        }
        BINARY_WINDOW_ALIAS => {
            if payload.len() != FRAGMENT_BINARY_LEASED_PAYLOAD_WORDS {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
            let bit_start = payload[2].scalar_payload_bits();
            let carrier = match payload[3].decode() {
                Ok(DecodedFragmentStorageWord::Local(reference))
                    if reference.kind() == FragmentReferenceKind::Boxed =>
                {
                    reference
                }
                _ => return Err(FragmentProjectionRejection::MalformedObject),
            };
            Ok(FragmentBinaryProjection::Alias {
                kind,
                bit_len,
                bit_start,
                carrier,
            })
        }
        _ => Err(FragmentProjectionRejection::MalformedObject),
    }
}

#[derive(Clone, Copy)]
struct FragmentNativeRecordLayout {
    field_count: usize,
}

fn decoded_atom_index(word: FragmentStorageWord) -> Option<u32> {
    let DecodedFragmentStorageWord::Atom(index) = word.decode().ok()? else {
        return None;
    };
    Some(index)
}

fn canonical_atom_word(word: FragmentStorageWord) -> Option<&'static atom_registry::AtomEntry> {
    atom_registry::resolve(decoded_atom_index(word)?)
}

fn require_canonical_atom_word(
    word: FragmentStorageWord,
) -> Result<(), StructuralFragmentSealRejection> {
    let index = decoded_atom_index(word).ok_or(StructuralFragmentSealRejection::MalformedWord)?;
    atom_registry::resolve(index)
        .map(|_| ())
        .ok_or(StructuralFragmentSealRejection::UnknownCanonicalAtom { index })
}

fn native_record_shape_layout(
    payload: &[FragmentStorageWord],
) -> Option<FragmentNativeRecordLayout> {
    Some(FragmentNativeRecordLayout {
        field_count: payload.len().checked_sub(1)?,
    })
}

struct FragmentFunShape<'payload> {
    carrier: FunCarrier,
    module_index: u32,
    function_index: u32,
    arity: u32,
    fun_label: u32,
    index: u32,
    old_index: i32,
    old_uniq: u32,
    new_uniq: Option<[u8; 16]>,
    creator: Option<ValidatedLocalIdentityPayload>,
    env: &'payload [FragmentStorageWord],
}

fn fragment_fun_shape(payload: &[FragmentStorageWord]) -> Option<FragmentFunShape<'_>> {
    let metadata = payload.get(..FRAGMENT_FUN_METADATA_WORDS)?;
    let carrier = FunCarrier::from_fragment_tag(metadata[0].scalar_payload_bits())?;
    let kind = carrier.kind();
    let module_index = decoded_atom_index(metadata[1])?;
    let function_index = decoded_atom_index(metadata[2])?;
    let arity = u32::try_from(metadata[3].scalar_payload_bits()).ok()?;
    let fun_label = u32::try_from(metadata[4].scalar_payload_bits()).ok()?;
    let index = u32::try_from(metadata[5].scalar_payload_bits()).ok()?;
    let old_index = u32::try_from(metadata[6].scalar_payload_bits()).ok()? as i32;
    let old_uniq = u32::try_from(metadata[7].scalar_payload_bits()).ok()?;
    let new_uniq = match metadata[8].scalar_payload_bits() {
        0 if metadata[9].scalar_payload_bits() == 0 && metadata[10].scalar_payload_bits() == 0 => {
            None
        }
        1 => {
            let mut bytes = [0_u8; 16];
            bytes[..8].copy_from_slice(&metadata[9].scalar_payload_bits().to_le_bytes());
            bytes[8..].copy_from_slice(&metadata[10].scalar_payload_bits().to_le_bytes());
            Some(bytes)
        }
        _ => return None,
    };
    let creator = match metadata[11].scalar_payload_bits() {
        0 if metadata[12].scalar_payload_bits() == 0 && metadata[13].scalar_payload_bits() == 0 => {
            None
        }
        1 if kind == FunKind::Local
            && metadata[12].scalar_payload_bits() == 0
            && metadata[13].scalar_payload_bits() == 0 =>
        {
            ValidatedLocalIdentityPayload::pid(&[0, 0]).ok()
        }
        _ => return None,
    };
    if metadata[11].scalar_payload_bits() == 1 && creator.is_none() {
        return None;
    }
    let env = &payload[FRAGMENT_FUN_METADATA_WORDS..];
    if kind == FunKind::Local && (arity > u32::from(u8::MAX) || env.len() > usize::from(u8::MAX)) {
        return None;
    }
    if kind == FunKind::External
        && (fun_label != u32::MAX
            || index != 0
            || old_index != 0
            || old_uniq != 0
            || new_uniq.is_some()
            || creator.is_some()
            || !env.is_empty())
    {
        return None;
    }
    Some(FragmentFunShape {
        carrier,
        module_index,
        function_index,
        arity,
        fun_label,
        index,
        old_index,
        old_uniq,
        new_uniq,
        creator,
        env,
    })
}

fn fragment_fun_payload(payload: &[FragmentStorageWord]) -> Option<FragmentFunProjection<'_>> {
    let shape = fragment_fun_shape(payload)?;
    Some(FragmentFunProjection {
        carrier: shape.carrier,
        module: atom_registry::resolve(shape.module_index)?
            .atom_index()
            .clone(),
        function: atom_registry::resolve(shape.function_index)?
            .atom_index()
            .clone(),
        arity: shape.arity,
        fun_label: shape.fun_label,
        index: shape.index,
        old_index: shape.old_index,
        old_uniq: shape.old_uniq,
        new_uniq: shape.new_uniq,
        creator: shape.creator,
        env: shape.env,
    })
}

fn validate_local_identity_payload(
    kind: ObjectKind,
    payload: &[FragmentStorageWord],
) -> Option<ValidatedLocalIdentityPayload> {
    match kind {
        ObjectKind::Ref => {
            if payload.len() > erly_symbols::REF_MAX_IDS {
                return None;
            }
            let mut scalar_words = [0; erly_symbols::REF_MAX_IDS];
            for (index, word) in payload.iter().enumerate() {
                scalar_words[index] = word.scalar_payload_bits();
            }
            ValidatedLocalIdentityPayload::reference(&scalar_words[..payload.len()]).ok()
        }
        ObjectKind::Port => {
            let [id] = payload else {
                return None;
            };
            ValidatedLocalIdentityPayload::port(&[id.scalar_payload_bits()]).ok()
        }
        ObjectKind::Pid => {
            let [id, serial] = payload else {
                return None;
            };
            ValidatedLocalIdentityPayload::pid(&[
                id.scalar_payload_bits(),
                serial.scalar_payload_bits(),
            ])
            .ok()
        }
        ObjectKind::Tuple
        | ObjectKind::Float
        | ObjectKind::BigInt
        | ObjectKind::MagicRef
        | ObjectKind::Fun
        | ObjectKind::Resource
        | ObjectKind::FlatMap
        | ObjectKind::HamtMap
        | ObjectKind::Binary
        | ObjectKind::BitBinary
        | ObjectKind::MatchContext
        | ObjectKind::NativeRecord => None,
    }
}

fn canonical_bigint_payload(payload: &[FragmentStorageWord]) -> bool {
    let Some((sign, limbs)) = payload.split_first() else {
        return false;
    };
    let negative = match sign.scalar_payload_bits() {
        value if value == FragmentBigIntSign::Positive as u64 => false,
        value if value == FragmentBigIntSign::Negative as u64 => true,
        _ => return false,
    };
    let Some(high) = limbs.last().map(|limb| limb.scalar_payload_bits()) else {
        return false;
    };
    if high == 0 {
        return false;
    }
    if limbs.len() != 1 {
        return true;
    }
    let magnitude = limbs[0].scalar_payload_bits();
    let canonical_limit = if negative {
        SMALL_MIN.unsigned_abs()
    } else {
        SMALL_MAX as u64
    };
    magnitude > canonical_limit
}

/// Why a structurally valid proof cannot enter canonical Fragment backing V1.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentBackingRejection {
    /// The dense segment directory is empty or exceeds the coordinate schema.
    SegmentCount,
    /// A segment lost dense identity or no longer matches its sealed extent.
    SegmentDirectory,
    /// The nonempty root table cannot use one-based ordinals.
    RootCount,
    /// A retained root no longer resolves to its exact start and shape.
    RootTarget,
}

impl fmt::Display for FragmentBackingRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::SegmentCount => "Fragment segment count is outside the coordinate schema",
            Self::SegmentDirectory => "Fragment segment identity or extent is no longer exact",
            Self::RootCount => "Fragment root count is outside 1..=u32::MAX",
            Self::RootTarget => "Fragment root target is no longer exact",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for FragmentBackingRejection {}

/// Immutable first-version Fragment backing with one dense local directory.
///
/// Its fields, segment directory, words, start indexes, coordinate resolution,
/// and mutation remain private. Full `SegmentId` plus `WordOffset` coordinates
/// are its correctness identity. A fallible compact view exists only for the
/// historical 5c attachment proof. The lifecycle consumes a structural proof
/// without copying or rewriting payload words.
#[doc(hidden)]
pub struct FragmentBackingV1 {
    segments: FragmentBox<SealedFragmentSegment>,
    #[cfg(test)]
    _drop_probe: Option<Arc<()>>,
}

impl fmt::Debug for FragmentBackingV1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FragmentBackingV1")
            .finish_non_exhaustive()
    }
}

impl FragmentBackingV1 {
    pub(super) fn is_private_map_allocation(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<bool, FragmentProjectionRejection> {
        let current = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == resolved.shape)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let segment = self.segment_for(current)?;
        let extent = usize::try_from(segment._extent.get())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let offset = usize::try_from(current.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        Ok(segment
            .start_index
            .is_private_map_allocation(extent, offset))
    }

    pub(super) fn segment_published_words(&self, id: SegmentId) -> Option<u64> {
        let index = usize::try_from(id.get().checked_sub(1)?).ok()?;
        self.segments
            .get(index)
            .filter(|segment| segment._id == id)
            .map(|segment| segment._extent.get())
    }

    pub(super) const fn manifest_cursor(&self) -> FragmentManifestCursor {
        FragmentManifestCursor {
            segment: 0,
            offset: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn visit_manifest_projections(
        &self,
        mut visit: impl FnMut(
            ResolvedFragmentRoot,
            FragmentManifestProjection<'_>,
        ) -> Result<(), FragmentProjectionRejection>,
    ) -> Result<(), FragmentProjectionRejection> {
        let mut cursor = self.manifest_cursor();
        loop {
            match cursor.advance(self, usize::MAX).result? {
                FragmentManifestProgress::Pending => {}
                FragmentManifestProgress::Projection(root, projection) => visit(root, projection)?,
                FragmentManifestProgress::Done => return Ok(()),
            }
        }
    }
}

/// Coordinates into an immutable sealed backing, without a retained borrow.
pub(super) struct FragmentManifestCursor {
    segment: usize,
    offset: usize,
}

pub(super) struct FragmentManifestStep<'backing> {
    pub(super) work_performed: usize,
    pub(super) result: Result<FragmentManifestProgress<'backing>, FragmentProjectionRejection>,
}

pub(super) enum FragmentManifestProgress<'backing> {
    Pending,
    Projection(ResolvedFragmentRoot, FragmentManifestProjection<'backing>),
    Done,
}

impl FragmentManifestCursor {
    pub(super) fn advance<'backing>(
        &mut self,
        backing: &'backing FragmentBackingV1,
        budget: usize,
    ) -> FragmentManifestStep<'backing> {
        let mut work_performed = 0;
        while work_performed < budget {
            work_performed += 1;
            match self.advance_one(backing) {
                Ok(FragmentManifestProgress::Pending) => {}
                result => {
                    return FragmentManifestStep {
                        work_performed,
                        result,
                    };
                }
            }
        }
        FragmentManifestStep {
            work_performed,
            result: Ok(FragmentManifestProgress::Pending),
        }
    }

    fn advance_one<'backing>(
        &mut self,
        backing: &'backing FragmentBackingV1,
    ) -> Result<FragmentManifestProgress<'backing>, FragmentProjectionRejection> {
        let Some(segment) = backing.segments.get(self.segment) else {
            return Ok(FragmentManifestProgress::Done);
        };
        let extent = usize::try_from(segment._extent.get())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        if self.offset == extent {
            self.segment += 1;
            self.offset = 0;
            return Ok(FragmentManifestProgress::Pending);
        }
        let offset_word = WordOffset::new(
            u64::try_from(self.offset)
                .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?,
        )
        .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let (shape, span) = segment
            .exact_start_shape_and_span(offset_word)
            .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?;
        // Sealing proves complete coverage. Advance before family skips so
        // interiors are never mistaken for independent object starts.
        self.offset = self
            .offset
            .checked_add(span)
            .filter(|end| *end <= extent)
            .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?;
        if !matches!(
            shape,
            FragmentObjectShape::Binary
                | FragmentObjectShape::BitBinary
                | FragmentObjectShape::Resource
                | FragmentObjectShape::MagicRef
                | FragmentObjectShape::Ref
                | FragmentObjectShape::Port
                | FragmentObjectShape::Pid
                | FragmentObjectShape::HamtMap
        ) {
            return Ok(FragmentManifestProgress::Pending);
        }
        let resolved = ResolvedFragmentRoot {
            location: FragmentRootLocation::new(FragmentRootShape::Boxed, segment._id, offset_word),
            shape,
        };
        let projection = match shape {
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                FragmentManifestProjection::Binary(backing.binary_projection(resolved)?)
            }
            FragmentObjectShape::Resource => {
                FragmentManifestProjection::Resource(backing.resource_projection(resolved)?)
            }
            FragmentObjectShape::MagicRef => {
                FragmentManifestProjection::Magic(backing.magic_projection(resolved)?)
            }
            FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid => {
                let Some(projection) = backing.external_identity_projection(resolved)? else {
                    return Ok(FragmentManifestProgress::Pending);
                };
                FragmentManifestProjection::ExternalIdentity(projection)
            }
            FragmentObjectShape::HamtMap => {
                let Some(projection) = backing.persistent_map_projection(resolved)? else {
                    return Ok(FragmentManifestProgress::Pending);
                };
                FragmentManifestProjection::PersistentMap(projection)
            }
            _ => unreachable!("manifest visitor is closed"),
        };
        Ok(FragmentManifestProgress::Projection(resolved, projection))
    }
}

#[cfg(test)]
pub(super) fn cyclic_tuple_fragment_test_projection(
    drop_probe: Arc<()>,
) -> (FragmentBackingV1, ResolvedFragmentRoot) {
    let proof = super::execution_word_proof();
    let segment_id = SegmentId::new(1).expect("one is a valid test segment");
    let offset = WordOffset::new(0).expect("zero is a valid test offset");
    let words = vec![
        proof
            .fragment_header(ObjectKind::Tuple, 1)
            .expect("one-field tuple header is canonical"),
        proof.fragment_local(FragmentReferenceKind::Boxed, segment_id, offset),
    ];
    let mut start_index =
        PackedFragmentStartIndex::new(words.len(), dreamvm_alloc::capture_allocator())
            .expect("two-word test start index is representable");
    start_index
        .record(
            words.len(),
            0,
            &FragmentObjectStart::new(offset, FragmentObjectShape::Tuple),
        )
        .expect("zero is the sole test object start");
    let segment = SealedFragmentSegment {
        _id: segment_id,
        _extent: WordCount::new(2).expect("two is a valid test extent"),
        words: words.into(),
        start_index,
    };
    (
        FragmentBackingV1 {
            segments: vec![segment].into_boxed_slice().into(),
            _drop_probe: Some(drop_probe),
        },
        ResolvedFragmentRoot {
            location: FragmentRootLocation::new(FragmentRootShape::Boxed, segment_id, offset),
            shape: FragmentObjectShape::Tuple,
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ResolvedFragmentRoot {
    location: FragmentRootLocation,
    shape: FragmentObjectShape,
}

impl ResolvedFragmentRoot {
    pub(super) const fn root_location(self) -> FragmentRootLocation {
        self.location
    }

    pub(super) const fn root_shape(self) -> FragmentRootShape {
        self.location.shape()
    }

    pub(super) fn segment_offset(self) -> (SegmentId, WordOffset) {
        (
            SegmentId::new(self.location.segment())
                .expect("a resolved Fragment root has a nonzero segment"),
            WordOffset::new(self.location.offset())
                .expect("a resolved Fragment root has a representable offset"),
        )
    }

    #[cfg(test)]
    pub(super) fn compact_coordinate(self) -> Result<u64, FragmentProjectionRejection> {
        let segment_index = self
            .location
            .segment()
            .checked_sub(1)
            .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?;
        if usize::try_from(segment_index)
            .ok()
            .is_none_or(|index| index >= COMPACT_SEGMENT_LIMIT)
            || self.location.offset() >= COMPACT_SEGMENT_WORDS
        {
            return Err(FragmentProjectionRejection::CoordinateOutsideBacking);
        }
        Ok((u64::from(segment_index) << 24) | self.location.offset())
    }

    pub(super) const fn shape(self) -> FragmentObjectShape {
        self.shape
    }

    pub(super) const fn segment(self) -> u32 {
        self.location.segment()
    }

    pub(super) const fn word_offset(self) -> u64 {
        self.location.offset()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentProjectionRejection {
    CoordinateOutsideBacking,
    MalformedObject,
    NotTermContainer,
    NotBoxedNumeric,
}

pub(super) enum FragmentNumericProjection<'backing> {
    FloatBits(u64),
    BigInt {
        sign: FragmentBigIntSign,
        limbs: FragmentBigIntLimbs<'backing>,
    },
}

#[derive(Clone, Copy)]
pub(super) struct FragmentBigIntLimbs<'backing> {
    words: &'backing [FragmentStorageWord],
}

impl FragmentBigIntLimbs<'_> {
    pub(super) fn len(&self) -> usize {
        self.words.len()
    }

    pub(super) fn get(&self, index: usize) -> Option<u64> {
        self.words.get(index).map(|word| word.scalar_payload_bits())
    }

    pub(super) fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = u64> + DoubleEndedIterator + Clone + '_ {
        self.words.iter().map(|word| word.scalar_payload_bits())
    }
}

impl FragmentBackingV1 {
    pub(super) fn resolve_location(
        &self,
        location: FragmentRootLocation,
    ) -> Option<ResolvedFragmentRoot> {
        let segment_index = location.segment().checked_sub(1)?;
        let segment_index = usize::try_from(segment_index).ok()?;
        let local_word_offset = location.offset();
        let segment = self.segments.get(segment_index)?;
        let expected_segment = u32::try_from(segment_index.checked_add(1)?).ok()?;
        if segment._id.get() != expected_segment {
            return None;
        }
        let offset = WordOffset::new(local_word_offset).ok()?;
        let shape = segment.exact_start_shape(offset)?;
        if !location.shape().matches(shape) {
            return None;
        }
        Some(ResolvedFragmentRoot { location, shape })
    }

    pub(super) fn resolve_location_and_words(
        &self,
        location: FragmentRootLocation,
    ) -> Option<(ResolvedFragmentRoot, &[FragmentStorageWord])> {
        let segment_index = location.segment().checked_sub(1)?;
        let segment_index = usize::try_from(segment_index).ok()?;
        let local_word_offset = location.offset();
        let segment = self.segments.get(segment_index)?;
        let expected_segment = u32::try_from(segment_index.checked_add(1)?).ok()?;
        if segment._id.get() != expected_segment {
            return None;
        }
        let offset = WordOffset::new(local_word_offset).ok()?;
        let (shape, span) = segment.exact_start_shape_and_span(offset)?;
        if !location.shape().matches(shape) {
            return None;
        }
        let start = usize::try_from(offset.get()).ok()?;
        let end = start.checked_add(span)?;
        let words = segment.words.get(start..end)?;
        Some((ResolvedFragmentRoot { location, shape }, words))
    }

    pub(super) fn resolve_public_location_and_words(
        &self,
        location: FragmentRootLocation,
    ) -> Option<(ResolvedFragmentRoot, &[FragmentStorageWord])> {
        let segment_index = location.segment().checked_sub(1)?;
        let segment_index = usize::try_from(segment_index).ok()?;
        let local_word_offset = location.offset();
        let segment = self.segments.get(segment_index)?;
        let expected_segment = u32::try_from(segment_index.checked_add(1)?).ok()?;
        if segment._id.get() != expected_segment {
            return None;
        }
        let offset = WordOffset::new(local_word_offset).ok()?;
        let (shape, span) = segment.exact_public_start_shape_and_span(offset)?;
        if !location.shape().matches(shape) {
            return None;
        }
        let start = usize::try_from(offset.get()).ok()?;
        let end = start.checked_add(span)?;
        let words = segment.words.get(start..end)?;
        Some((ResolvedFragmentRoot { location, shape }, words))
    }

    /// Project an immutable sealed span using its admitted public start and
    /// header. Sealing has already checked the payload and every child edge.
    #[inline]
    pub(super) fn sealed_public_location_and_words(
        &self,
        location: FragmentRootLocation,
    ) -> Option<(ResolvedFragmentRoot, &[FragmentStorageWord])> {
        let segment = self
            .segments
            .get(location.segment().checked_sub(1)? as usize)?;
        if segment._id.get() != location.segment() {
            return None;
        }
        let start = usize::try_from(location.offset()).ok()?;
        let (shape, span) = match segment.start_index.kind(segment.words.len(), start) {
            PackedFragmentStartKind::Cons => (FragmentObjectShape::Cons, 2),
            PackedFragmentStartKind::Boxed => {
                let DecodedFragmentStorageWord::Header(header) =
                    segment.words.get(start)?.decode().ok()?
                else {
                    return None;
                };
                let shape = match header.kind() {
                    ObjectKind::Tuple => FragmentObjectShape::Tuple,
                    ObjectKind::Float => FragmentObjectShape::Float,
                    ObjectKind::BigInt => FragmentObjectShape::BigInt,
                    ObjectKind::Ref => FragmentObjectShape::Ref,
                    ObjectKind::Port => FragmentObjectShape::Port,
                    ObjectKind::Pid => FragmentObjectShape::Pid,
                    ObjectKind::Fun => FragmentObjectShape::Fun,
                    ObjectKind::NativeRecord => FragmentObjectShape::NativeRecord,
                    ObjectKind::FlatMap => FragmentObjectShape::FlatMap,
                    ObjectKind::HamtMap => FragmentObjectShape::HamtMap,
                    ObjectKind::Binary => FragmentObjectShape::Binary,
                    ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
                    ObjectKind::Resource => FragmentObjectShape::Resource,
                    ObjectKind::MagicRef => FragmentObjectShape::MagicRef,
                    ObjectKind::MatchContext => return None,
                };
                (
                    shape,
                    usize::try_from(header.payload_words())
                        .ok()?
                        .checked_add(1)?,
                )
            }
            PackedFragmentStartKind::None | PackedFragmentStartKind::PrivateMapAllocation => {
                return None;
            }
        };
        if !location.shape().matches(shape) {
            return None;
        }
        let words = segment.words.get(start..start.checked_add(span)?)?;
        Some((ResolvedFragmentRoot { location, shape }, words))
    }

    /// A sealed public child's start tag proves its shape. Its immutable
    /// payload was validated when this backing was sealed; re-encoding an
    /// edge needs neither a payload projection nor another object-span walk.
    #[inline]
    pub(super) fn contains_public_reference(&self, reference: super::FragmentReference) -> bool {
        let Some(index) = reference.segment().get().checked_sub(1) else {
            return false;
        };
        let Some(segment) = self.segments.get(index as usize) else {
            return false;
        };
        if segment._id != reference.segment() {
            return false;
        }
        let Ok(offset) = usize::try_from(reference.word_offset().get()) else {
            return false;
        };
        let kind = segment.start_index.kind(segment.words.len(), offset);
        matches!(
            (reference.kind(), kind),
            (
                super::FragmentReferenceKind::Cons,
                PackedFragmentStartKind::Cons
            ) | (
                super::FragmentReferenceKind::Boxed,
                PackedFragmentStartKind::Boxed
            )
        )
    }

    pub(super) fn resolve_reference(
        &self,
        reference: super::FragmentReference,
    ) -> Result<ResolvedFragmentRoot, FragmentProjectionRejection> {
        let shape = match reference.kind() {
            super::FragmentReferenceKind::Boxed => FragmentRootShape::Boxed,
            super::FragmentReferenceKind::Cons => FragmentRootShape::Cons,
        };
        self.resolve_location(FragmentRootLocation::new(
            shape,
            reference.segment(),
            reference.word_offset(),
        ))
        .ok_or(FragmentProjectionRejection::MalformedObject)
    }

    pub(super) fn resolve_public_reference(
        &self,
        reference: super::FragmentReference,
    ) -> Result<ResolvedFragmentRoot, FragmentProjectionRejection> {
        self.resolve_public_reference_and_words(reference)
            .map(|(root, _)| root)
    }

    pub(super) fn resolve_public_reference_and_words(
        &self,
        reference: super::FragmentReference,
    ) -> Result<(ResolvedFragmentRoot, &[FragmentStorageWord]), FragmentProjectionRejection> {
        let shape = match reference.kind() {
            super::FragmentReferenceKind::Boxed => FragmentRootShape::Boxed,
            super::FragmentReferenceKind::Cons => FragmentRootShape::Cons,
        };
        self.resolve_public_location_and_words(FragmentRootLocation::new(
            shape,
            reference.segment(),
            reference.word_offset(),
        ))
        .ok_or(FragmentProjectionRejection::MalformedObject)
    }

    /// Borrow the exact sealed object span for the existing detach writer.
    /// Owning fields still pass through its original-selection encoder.
    pub(super) fn detach_object_words(
        &self,
        object: ResolvedFragmentRoot,
    ) -> Result<&[FragmentStorageWord], FragmentProjectionRejection> {
        let segment = self.segment_for(object)?;
        let offset = WordOffset::new(object.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let (_, span) = segment
            .exact_start_shape_and_span(offset)
            .filter(|(shape, _)| *shape == object.shape())
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let start = usize::try_from(offset.get())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let end = start
            .checked_add(span)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        segment
            .words
            .get(start..end)
            .ok_or(FragmentProjectionRejection::MalformedObject)
    }

    pub(super) fn object_fields(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<&[FragmentStorageWord], FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == resolved.shape)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let segment_index = usize::try_from(
            resolved
                .segment()
                .checked_sub(1)
                .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?,
        )
        .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let segment = self
            .segments
            .get(segment_index)
            .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?;
        match resolved.shape {
            FragmentObjectShape::Tuple
            | FragmentObjectShape::FlatMap
            | FragmentObjectShape::HamtMap => {
                let header = match segment.words.get(offset).copied().and_then(|word| {
                    match word.decode().ok()? {
                        DecodedFragmentStorageWord::Header(header)
                            if matches!(
                                (resolved.shape, header.kind()),
                                (FragmentObjectShape::Tuple, ObjectKind::Tuple)
                                    | (FragmentObjectShape::FlatMap, ObjectKind::FlatMap)
                                    | (FragmentObjectShape::HamtMap, ObjectKind::HamtMap)
                            ) =>
                        {
                            Some(header)
                        }
                        _ => None,
                    }
                }) {
                    Some(header) => header,
                    None => return Err(FragmentProjectionRejection::MalformedObject),
                };
                let first = offset
                    .checked_add(1)
                    .ok_or(FragmentProjectionRejection::MalformedObject)?;
                let end = first
                    .checked_add(
                        usize::try_from(header.payload_words())
                            .map_err(|_| FragmentProjectionRejection::MalformedObject)?,
                    )
                    .ok_or(FragmentProjectionRejection::MalformedObject)?;
                if resolved.shape == FragmentObjectShape::HamtMap
                    && fragment_persistent_map_payload(
                        segment
                            .words
                            .get(first..end)
                            .ok_or(FragmentProjectionRejection::MalformedObject)?,
                        offset,
                    )
                    .is_ok()
                {
                    return Err(FragmentProjectionRejection::NotTermContainer);
                }
                let fields = segment
                    .words
                    .get(first..end)
                    .ok_or(FragmentProjectionRejection::MalformedObject)?;
                if resolved.shape == FragmentObjectShape::HamtMap {
                    // The bitmap and head count are raw controls. Only links
                    // belong to term-field consumers.
                    let (controls, children) = fragment_hamt_payload_layout(
                        fields,
                        self.is_private_map_allocation(resolved)?,
                    )
                    .ok_or(FragmentProjectionRejection::MalformedObject)?;
                    return fields
                        .get(controls..controls + children)
                        .ok_or(FragmentProjectionRejection::MalformedObject);
                }
                if resolved.shape == FragmentObjectShape::FlatMap {
                    if !fragment_flat_map_shape(fields) {
                        return Err(FragmentProjectionRejection::MalformedObject);
                    }
                    return fields
                        .get(1..)
                        .ok_or(FragmentProjectionRejection::MalformedObject);
                }
                Ok(fields)
            }
            FragmentObjectShape::Cons => segment
                .words
                .get(
                    offset
                        ..offset
                            .checked_add(2)
                            .ok_or(FragmentProjectionRejection::MalformedObject)?,
                )
                .ok_or(FragmentProjectionRejection::MalformedObject),
            FragmentObjectShape::Fun => self.fun_projection(resolved).map(|fun| fun.env),
            FragmentObjectShape::Float
            | FragmentObjectShape::BigInt
            | FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef => Err(FragmentProjectionRejection::NotTermContainer),
        }
    }

    pub(super) fn fun_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<FragmentFunProjection<'_>, FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == FragmentObjectShape::Fun)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let segment = self.segment_for(resolved)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        fragment_fun_payload(boxed_payload(segment, offset, ObjectKind::Fun)?)
            .ok_or(FragmentProjectionRejection::MalformedObject)
    }

    pub(super) fn numeric_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<FragmentNumericProjection<'_>, FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == resolved.shape)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let segment_index = usize::try_from(
            resolved
                .segment()
                .checked_sub(1)
                .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?,
        )
        .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let segment = self
            .segments
            .get(segment_index)
            .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let header =
            match segment
                .words
                .get(offset)
                .copied()
                .and_then(|word| match word.decode().ok()? {
                    DecodedFragmentStorageWord::Header(header) => Some(header),
                    _ => None,
                }) {
                Some(header) => header,
                None => return Err(FragmentProjectionRejection::MalformedObject),
            };
        let first = offset
            .checked_add(1)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let end = first
            .checked_add(
                usize::try_from(header.payload_words())
                    .map_err(|_| FragmentProjectionRejection::MalformedObject)?,
            )
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let payload = segment
            .words
            .get(first..end)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        match resolved.shape {
            FragmentObjectShape::Float if payload.len() == 1 => Ok(
                FragmentNumericProjection::FloatBits(payload[0].scalar_payload_bits()),
            ),
            FragmentObjectShape::BigInt if canonical_bigint_payload(payload) => {
                let sign = match payload[0].scalar_payload_bits() {
                    value if value == FragmentBigIntSign::Positive as u64 => {
                        FragmentBigIntSign::Positive
                    }
                    value if value == FragmentBigIntSign::Negative as u64 => {
                        FragmentBigIntSign::Negative
                    }
                    _ => return Err(FragmentProjectionRejection::MalformedObject),
                };
                Ok(FragmentNumericProjection::BigInt {
                    sign,
                    limbs: FragmentBigIntLimbs {
                        words: &payload[1..],
                    },
                })
            }
            FragmentObjectShape::Tuple
            | FragmentObjectShape::Cons
            | FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::Fun
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::FlatMap
            | FragmentObjectShape::HamtMap
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef => Err(FragmentProjectionRejection::NotBoxedNumeric),
            FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                Err(FragmentProjectionRejection::MalformedObject)
            }
        }
    }

    pub(super) fn structural_map_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<FragmentStructuralMapProjection<'_>, FragmentProjectionRejection> {
        if !matches!(
            resolved.shape(),
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
        ) {
            return Err(FragmentProjectionRejection::NotTermContainer);
        }
        if self.is_private_map_allocation(resolved)? {
            return Err(FragmentProjectionRejection::NotTermContainer);
        }
        if resolved.shape() == FragmentObjectShape::FlatMap {
            let segment = self.segment_for(resolved)?;
            let offset = usize::try_from(resolved.word_offset())
                .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
            let fields = boxed_payload(segment, offset, ObjectKind::FlatMap)?;
            let Some((count_word, after_count)) = fields.split_first() else {
                return Err(FragmentProjectionRejection::MalformedObject);
            };
            let count = usize::try_from(count_word.scalar_payload_bits())
                .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
            let Some((keys_word, values)) = after_count.split_first() else {
                return Err(FragmentProjectionRejection::MalformedObject);
            };
            if values.len() != count {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
            let (keys_tuple, keys) = if count == 0 {
                if *keys_word != FragmentStorageWord::empty_tuple() {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                (None, &[][..])
            } else {
                let reference = match keys_word.decode() {
                    Ok(DecodedFragmentStorageWord::Local(reference))
                        if reference.kind() == super::FragmentReferenceKind::Boxed =>
                    {
                        reference
                    }
                    _ => return Err(FragmentProjectionRejection::MalformedObject),
                };
                let tuple = self.resolve_reference(reference)?;
                if tuple.shape() != FragmentObjectShape::Tuple
                    || self.is_private_map_allocation(tuple)?
                {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                let keys = self.object_fields(tuple)?;
                if keys.len() != count {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                (Some(tuple), keys)
            };
            return Ok(FragmentStructuralMapProjection {
                backing: self,
                fields: FragmentStructuralMapFields::Flat {
                    root: resolved,
                    keys_tuple,
                    keys,
                    values,
                },
            });
        }
        let segment = self.segment_for(resolved)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let payload = boxed_payload(segment, offset, ObjectKind::HamtMap)?;
        if fragment_persistent_map_payload(payload, offset).is_ok() {
            return Err(FragmentProjectionRejection::NotTermContainer);
        }
        let (_, child_count) = fragment_hamt_payload_layout(payload, false)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        if payload.len() != child_count + 2 {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        let pair_count = usize::try_from(payload[1].scalar_payload_bits())
            .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
        if pair_count == 0 {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        Ok(FragmentStructuralMapProjection {
            backing: self,
            fields: FragmentStructuralMapFields::Hamt {
                root: resolved,
                pair_count,
            },
        })
    }

    pub(super) fn hamt_leaf_pair(
        &self,
        leaf: FragmentRootLocation,
    ) -> Result<(FragmentStorageWord, FragmentStorageWord), FragmentProjectionRejection> {
        let child = self
            .resolve_location(leaf)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        if self.fragment_map_allocation_role(child)? != FragmentMapAllocationRole::Leaf {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        let fields = self.object_fields(child)?;
        let [key, value] = fields else {
            return Err(FragmentProjectionRejection::MalformedObject);
        };
        Ok((*key, *value))
    }

    fn structural_hamt_children(
        &self,
        node: ResolvedFragmentRoot,
        kind: FragmentStructuralHamtFrameKind,
    ) -> Result<&[FragmentStorageWord], FragmentProjectionRejection> {
        match kind {
            FragmentStructuralHamtFrameKind::Head => {
                if node.shape() != FragmentObjectShape::HamtMap
                    || self.is_private_map_allocation(node)?
                {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                self.object_fields(node)
            }
            FragmentStructuralHamtFrameKind::Bitmap => {
                if self.fragment_map_allocation_role(node)? != FragmentMapAllocationRole::Bitmap {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                self.object_fields(node)
            }
            FragmentStructuralHamtFrameKind::Collision => {
                if self.fragment_map_allocation_role(node)? != FragmentMapAllocationRole::Collision
                {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                let fields = self.object_fields(node)?;
                if fields.len() < 2 {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                Ok(fields)
            }
        }
    }

    pub(super) fn hamt_node_children(
        &self,
        node: ResolvedFragmentRoot,
    ) -> Result<&[FragmentStorageWord], FragmentProjectionRejection> {
        if node.shape() != FragmentObjectShape::HamtMap {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        let kind = if self.is_private_map_allocation(node)? {
            FragmentStructuralHamtFrameKind::Bitmap
        } else {
            FragmentStructuralHamtFrameKind::Head
        };
        self.structural_hamt_children(node, kind)
    }

    /// Project one checked physical node from a raw Fragment HAMT.
    pub(super) fn structural_hamt_node(
        &self,
        node: ResolvedFragmentRoot,
    ) -> Result<FragmentStructuralHamtNodeProjection<'_>, FragmentProjectionRejection> {
        if node.shape() == FragmentObjectShape::HamtMap && !self.is_private_map_allocation(node)? {
            let segment = self.segment_for(node)?;
            let offset = usize::try_from(node.word_offset())
                .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
            let payload = boxed_payload(segment, offset, ObjectKind::HamtMap)?;
            if fragment_persistent_map_payload(payload, offset).is_ok() {
                return Err(FragmentProjectionRejection::NotTermContainer);
            }
            let (control_words, child_count) = fragment_hamt_payload_layout(payload, false)
                .ok_or(FragmentProjectionRejection::MalformedObject)?;
            let bitmap = u16::try_from(
                payload
                    .first()
                    .ok_or(FragmentProjectionRejection::MalformedObject)?
                    .scalar_payload_bits(),
            )
            .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
            let map_size = usize::try_from(
                payload
                    .get(1)
                    .ok_or(FragmentProjectionRejection::MalformedObject)?
                    .scalar_payload_bits(),
            )
            .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
            let children = payload
                .get(control_words..)
                .filter(|children| children.len() == child_count)
                .ok_or(FragmentProjectionRejection::MalformedObject)?;
            return Ok(FragmentStructuralHamtNodeProjection {
                kind: FragmentStructuralHamtNodeKind::Head { bitmap, map_size },
                children,
            });
        }

        match self.fragment_map_allocation_role(node)? {
            FragmentMapAllocationRole::Bitmap => {
                let segment = self.segment_for(node)?;
                let offset = usize::try_from(node.word_offset())
                    .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
                let payload = boxed_payload(segment, offset, ObjectKind::HamtMap)?;
                let (control_words, child_count) = fragment_hamt_payload_layout(payload, true)
                    .ok_or(FragmentProjectionRejection::MalformedObject)?;
                let bitmap = u16::try_from(
                    payload
                        .first()
                        .ok_or(FragmentProjectionRejection::MalformedObject)?
                        .scalar_payload_bits(),
                )
                .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
                let children = payload
                    .get(control_words..)
                    .filter(|children| children.len() == child_count)
                    .ok_or(FragmentProjectionRejection::MalformedObject)?;
                Ok(FragmentStructuralHamtNodeProjection {
                    kind: FragmentStructuralHamtNodeKind::Bitmap { bitmap },
                    children,
                })
            }
            FragmentMapAllocationRole::Collision => {
                let children = self.object_fields(node)?;
                if children.len() < 2 {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                Ok(FragmentStructuralHamtNodeProjection {
                    kind: FragmentStructuralHamtNodeKind::Collision {
                        pair_count: children.len(),
                    },
                    children,
                })
            }
            FragmentMapAllocationRole::Leaf => {
                let children = self.object_fields(node)?;
                if children.len() != 2 {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                Ok(FragmentStructuralHamtNodeProjection {
                    kind: FragmentStructuralHamtNodeKind::Leaf,
                    children,
                })
            }
            FragmentMapAllocationRole::Head => Err(FragmentProjectionRejection::MalformedObject),
        }
    }

    /// Resolve one checked child link from a raw HAMT node.
    pub(super) fn structural_hamt_child(
        &self,
        node: ResolvedFragmentRoot,
        index: usize,
    ) -> Result<Option<ResolvedFragmentRoot>, FragmentProjectionRejection> {
        let projection = self.structural_hamt_node(node)?;
        let Some(word) = projection.children.get(index).copied() else {
            return Ok(None);
        };
        if matches!(projection.kind, FragmentStructuralHamtNodeKind::Leaf) {
            return match word.decode() {
                Ok(DecodedFragmentStorageWord::Local(reference)) => {
                    self.resolve_reference(reference).map(Some)
                }
                Ok(
                    DecodedFragmentStorageWord::Small(_)
                    | DecodedFragmentStorageWord::Atom(_)
                    | DecodedFragmentStorageWord::Nil
                    | DecodedFragmentStorageWord::EmptyTuple,
                ) => Ok(None),
                _ => Err(FragmentProjectionRejection::MalformedObject),
            };
        }
        let expected_kind = match projection.kind {
            FragmentStructuralHamtNodeKind::Head { .. }
            | FragmentStructuralHamtNodeKind::Bitmap { .. } => None,
            FragmentStructuralHamtNodeKind::Collision { .. } => Some(FragmentReferenceKind::Cons),
            FragmentStructuralHamtNodeKind::Leaf => {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
        };
        self.fragment_map_child(word, expected_kind).map(Some)
    }

    fn fragment_map_child(
        &self,
        word: FragmentStorageWord,
        expected_kind: Option<FragmentReferenceKind>,
    ) -> Result<ResolvedFragmentRoot, FragmentProjectionRejection> {
        let reference = match word.decode() {
            Ok(DecodedFragmentStorageWord::Local(reference))
                if expected_kind.is_none_or(|expected| reference.kind() == expected) =>
            {
                reference
            }
            _ => return Err(FragmentProjectionRejection::MalformedObject),
        };
        self.resolve_reference(reference)
    }

    fn fragment_map_allocation_role(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<FragmentMapAllocationRole, FragmentProjectionRejection> {
        if !self.is_private_map_allocation(resolved)? {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        match resolved.shape() {
            FragmentObjectShape::HamtMap => Ok(FragmentMapAllocationRole::Bitmap),
            FragmentObjectShape::Cons => Ok(FragmentMapAllocationRole::Leaf),
            FragmentObjectShape::Tuple => Ok(FragmentMapAllocationRole::Collision),
            _ => Err(FragmentProjectionRejection::MalformedObject),
        }
    }

    pub(super) fn persistent_map_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<FragmentPersistentMapProjection>, FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == FragmentObjectShape::HamtMap)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let segment = self.segment_for(resolved)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let payload = boxed_payload(segment, offset, ObjectKind::HamtMap)?;
        if payload.first().map(|word| word.scalar_payload_bits())
            != Some(FRAGMENT_PERSISTENT_MAP_MARKER)
        {
            return Ok(None);
        }
        fragment_persistent_map_payload(payload, offset).map(Some)
    }

    pub(super) fn identity_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<ValidatedLocalIdentityPayload, FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == resolved.shape)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let segment_index = usize::try_from(
            resolved
                .segment()
                .checked_sub(1)
                .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?,
        )
        .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let segment = self
            .segments
            .get(segment_index)
            .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let header =
            match segment
                .words
                .get(offset)
                .copied()
                .and_then(|word| match word.decode().ok()? {
                    DecodedFragmentStorageWord::Header(header) => Some(header),
                    _ => None,
                }) {
                Some(header) => header,
                None => return Err(FragmentProjectionRejection::MalformedObject),
            };
        let first = offset
            .checked_add(1)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let end = first
            .checked_add(
                usize::try_from(header.payload_words())
                    .map_err(|_| FragmentProjectionRejection::MalformedObject)?,
            )
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let payload = segment
            .words
            .get(first..end)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let expected = match resolved.shape {
            FragmentObjectShape::Ref => ObjectKind::Ref,
            FragmentObjectShape::Port => ObjectKind::Port,
            FragmentObjectShape::Pid => ObjectKind::Pid,
            FragmentObjectShape::Tuple
            | FragmentObjectShape::Float
            | FragmentObjectShape::BigInt
            | FragmentObjectShape::Fun
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::FlatMap
            | FragmentObjectShape::HamtMap
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef
            | FragmentObjectShape::Cons => {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
        };
        if header.kind() != expected {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        validate_local_identity_payload(expected, payload)
            .ok_or(FragmentProjectionRejection::MalformedObject)
    }

    pub(super) fn external_identity_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<FragmentExternalIdentityProjection>, FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == resolved.shape)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let expected = match resolved.shape {
            FragmentObjectShape::Ref => ObjectKind::Ref,
            FragmentObjectShape::Port => ObjectKind::Port,
            FragmentObjectShape::Pid => ObjectKind::Pid,
            _ => return Err(FragmentProjectionRejection::MalformedObject),
        };
        let segment = self.segment_for(resolved)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let payload = boxed_payload(segment, offset, expected)?;
        if payload.first().map(|word| word.scalar_payload_bits())
            != Some(FRAGMENT_EXTERNAL_IDENTITY_MARKER)
        {
            return Ok(None);
        }
        fragment_external_identity_payload(expected, payload, offset).map(Some)
    }

    pub(super) fn native_record_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<FragmentNativeRecordProjection<'_>, FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == FragmentObjectShape::NativeRecord)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let segment = self.segment_for(resolved)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        let payload = boxed_payload(segment, offset, ObjectKind::NativeRecord)?;
        let layout = native_record_shape_layout(payload)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let definition = payload[0];
        let fields = self.native_record_definition_tuple(definition)?;
        if fields.len() != layout.field_count + 5 {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        let order = self.native_record_definition_tuple(fields[0])?;
        if order.len() != layout.field_count {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        let atom = |word| {
            canonical_atom_word(word)
                .map(|entry| entry.atom_index().clone())
                .ok_or(FragmentProjectionRejection::MalformedObject)
        };
        let module = atom(fields[2])?;
        let name = atom(fields[3])?;
        let is_exported = match atom(fields[4])?.atom().as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(FragmentProjectionRejection::MalformedObject),
        };
        Ok(FragmentNativeRecordProjection {
            module,
            name,
            is_exported,
            order,
            field_names: &fields[5..],
            values: &payload[1..],
            physical_children: payload,
        })
    }

    fn native_record_definition_tuple(
        &self,
        word: FragmentStorageWord,
    ) -> Result<&[FragmentStorageWord], FragmentProjectionRejection> {
        if word == FragmentStorageWord::empty_tuple() {
            return Ok(&[]);
        }
        let DecodedFragmentStorageWord::Local(reference) = word
            .decode()
            .map_err(|_| FragmentProjectionRejection::MalformedObject)?
        else {
            return Err(FragmentProjectionRejection::MalformedObject);
        };
        let root = self.resolve_reference(reference)?;
        if root.shape() != FragmentObjectShape::Tuple {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        self.object_fields(root)
    }

    pub(super) fn binary_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<FragmentBinaryProjection<'_>, FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == resolved.shape)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let expected = match resolved.shape {
            FragmentObjectShape::Binary => ObjectKind::Binary,
            FragmentObjectShape::BitBinary => ObjectKind::BitBinary,
            _ => return Err(FragmentProjectionRejection::MalformedObject),
        };
        let segment = self.segment_for(resolved)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        fragment_binary_payload(expected, boxed_payload(segment, offset, expected)?, offset)
    }

    pub(super) fn resource_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<FragmentResourceProjection, FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == FragmentObjectShape::Resource)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let segment = self.segment_for(resolved)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        fragment_resource_payload(
            boxed_payload(segment, offset, ObjectKind::Resource)?,
            offset,
        )
    }

    pub(super) fn magic_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<FragmentMagicProjection, FragmentProjectionRejection> {
        let resolved = self
            .resolve_location(resolved.location)
            .filter(|current| current.shape == FragmentObjectShape::MagicRef)
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let segment = self.segment_for(resolved)?;
        let offset = usize::try_from(resolved.word_offset())
            .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        fragment_magic_payload(
            boxed_payload(segment, offset, ObjectKind::MagicRef)?,
            offset,
        )
    }

    fn segment_for(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<&SealedFragmentSegment, FragmentProjectionRejection> {
        let segment_index = usize::try_from(
            resolved
                .segment()
                .checked_sub(1)
                .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)?,
        )
        .map_err(|_| FragmentProjectionRejection::CoordinateOutsideBacking)?;
        self.segments
            .get(segment_index)
            .ok_or(FragmentProjectionRejection::CoordinateOutsideBacking)
    }
}

fn boxed_payload(
    segment: &SealedFragmentSegment,
    offset: usize,
    expected: ObjectKind,
) -> Result<&[FragmentStorageWord], FragmentProjectionRejection> {
    let header =
        match segment
            .words
            .get(offset)
            .copied()
            .and_then(|word| match word.decode().ok()? {
                DecodedFragmentStorageWord::Header(header) if header.kind() == expected => {
                    Some(header)
                }
                _ => None,
            }) {
            Some(header) => header,
            None => return Err(FragmentProjectionRejection::MalformedObject),
        };
    let first = offset
        .checked_add(1)
        .ok_or(FragmentProjectionRejection::MalformedObject)?;
    let end = first
        .checked_add(
            usize::try_from(header.payload_words())
                .map_err(|_| FragmentProjectionRejection::MalformedObject)?,
        )
        .ok_or(FragmentProjectionRejection::MalformedObject)?;
    segment
        .words
        .get(first..end)
        .ok_or(FragmentProjectionRejection::MalformedObject)
}

pub(super) struct FragmentNativeRecordProjection<'backing> {
    pub(super) module: AtomIndex,
    pub(super) name: AtomIndex,
    pub(super) is_exported: bool,
    order: &'backing [FragmentStorageWord],
    field_names: &'backing [FragmentStorageWord],
    pub(super) physical_children: &'backing [FragmentStorageWord],
    pub(super) values: &'backing [FragmentStorageWord],
}

impl FragmentNativeRecordProjection<'_> {
    pub(super) fn module_str(&self) -> &'static str {
        atom_registry::resolve(self.module.index())
            .expect("sealed NativeRecord module atom remains canonical")
            .name()
    }

    pub(super) fn name_str(&self) -> &'static str {
        atom_registry::resolve(self.name.index())
            .expect("sealed NativeRecord name atom remains canonical")
            .name()
    }

    pub(super) fn field_count(&self) -> usize {
        self.field_names.len()
    }

    pub(super) fn field_name(&self, index: usize) -> Option<AtomIndex> {
        canonical_atom_word(*self.field_names.get(self.value_index(index)?)?)
            .map(|entry| entry.atom_index().clone())
    }

    pub(super) fn field_name_str(&self, index: usize) -> Option<&'static str> {
        canonical_atom_word(*self.field_names.get(self.value_index(index)?)?)
            .map(atom_registry::AtomEntry::name)
    }

    pub(super) fn value_index(&self, index: usize) -> Option<usize> {
        let DecodedFragmentStorageWord::Small(index) = self.order.get(index)?.decode().ok()? else {
            return None;
        };
        usize::try_from(index)
            .ok()
            .filter(|index| *index < self.values.len())
    }

    pub(super) fn value(&self, index: usize) -> Option<FragmentStorageWord> {
        self.values.get(self.value_index(index)?).copied()
    }
}

pub(super) struct ValidatedFragmentRootTable {
    roots: FragmentBox<FragmentRootLocation>,
    count: NonZeroU32,
}

impl ValidatedFragmentRootTable {
    pub(super) fn literal_area_locations(&self) -> &[FragmentRootLocation] {
        &self.roots
    }

    pub(super) const fn count(&self) -> NonZeroU32 {
        self.count
    }

    pub(super) fn location(&self, ordinal: NonZeroU32) -> Option<FragmentRootLocation> {
        let index = usize::try_from(ordinal.get().checked_sub(1)?).ok()?;
        self.roots.get(index).copied()
    }

    #[cfg(test)]
    pub(super) fn replace_location(
        &mut self,
        ordinal: NonZeroU32,
        location: FragmentRootLocation,
    ) -> Option<FragmentRootLocation> {
        let index = usize::try_from(ordinal.get().checked_sub(1)?).ok()?;
        let root = self.roots.get_mut(index)?;
        Some(core::mem::replace(root, location))
    }
}

pub(super) struct FragmentProofParts {
    backing: FragmentBackingV1,
    roots: ValidatedFragmentRootTable,
    retained_report: Option<RetainedFragmentBackingReport>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RetainedFragmentBackingReport {
    requested_bytes: u64,
    requested_allocations: u64,
}

impl RetainedFragmentBackingReport {
    pub(super) const fn requested_bytes(self) -> u64 {
        self.requested_bytes
    }

    pub(super) const fn requested_allocations(self) -> u64 {
        self.requested_allocations
    }
}

impl FragmentProofParts {
    pub(super) fn retained_backing_report(&self) -> Option<RetainedFragmentBackingReport> {
        self.retained_report
    }

    #[cfg(test)]
    pub(super) fn retained_requested_bytes(&self) -> Option<u64> {
        self.retained_backing_report()
            .map(RetainedFragmentBackingReport::requested_bytes)
    }

    #[cfg(test)]
    pub(super) fn retained_requested_allocations(&self) -> Option<u64> {
        self.retained_backing_report()
            .map(RetainedFragmentBackingReport::requested_allocations)
    }

    pub(super) fn into_parts(self) -> (FragmentBackingV1, ValidatedFragmentRootTable) {
        (self.backing, self.roots)
    }
}

/// Immutable proof that retained words and roots form one complete local DAG.
///
/// This type exposes no payload, root, or report projection, mutation, raw
/// reconstruction, owner lookup, lifecycle, or runtime join.
#[doc(hidden)]
pub struct ValidatedFragmentStorageProof {
    _segments: FragmentBox<SealedFragmentSegment>,
    _roots: FragmentBox<FragmentRootLocation>,
    #[cfg(test)]
    _drop_probe: Option<Arc<()>>,
}

impl ValidatedFragmentStorageProof {
    #[cfg(test)]
    pub(super) fn retained_requested_bytes(&self) -> Option<u64> {
        retained_backing_report(&self._segments, &self._roots)
            .map(RetainedFragmentBackingReport::requested_bytes)
            .ok()
    }

    #[cfg(test)]
    pub(super) fn retained_requested_allocations(&self) -> Option<u64> {
        retained_backing_report(&self._segments, &self._roots)
            .map(RetainedFragmentBackingReport::requested_allocations)
            .ok()
    }

    pub(super) fn start_fragment_backing(self) -> FragmentBackingPreparationSession {
        FragmentBackingPreparationSession {
            cursor: Some(FragmentBackingPreparationCursor {
                backing: Some(FragmentBackingV1 {
                    segments: self._segments,
                    #[cfg(test)]
                    _drop_probe: self._drop_probe,
                }),
                roots: Some(self._roots),
                count: None,
                phase: FragmentBackingPreparationPhase::SegmentCount,
                retained_report: None,
            }),
        }
    }

    #[cfg(test)]
    pub(super) fn into_fragment_backing(
        self,
    ) -> Result<FragmentProofParts, FragmentBackingRejection> {
        self.start_fragment_backing().finish()
    }

    #[cfg(test)]
    fn exact_start_shape(
        &self,
        segment: SegmentId,
        offset: WordOffset,
    ) -> Option<FragmentObjectShape> {
        let dense_index = usize::try_from(segment.get().checked_sub(1)?).ok()?;
        let sealed = self._segments.get(dense_index)?;
        (sealed._id == segment)
            .then(|| sealed.exact_start_shape(offset))
            .flatten()
    }
}

pub(super) struct FragmentBackingPreparationSession {
    cursor: Option<FragmentBackingPreparationCursor>,
}

pub(super) struct FragmentBackingPreparationStep {
    pub(super) work_performed: usize,
    pub(super) result: Result<FragmentBackingPreparationProgress, FragmentBackingRejection>,
}

pub(super) enum FragmentBackingPreparationProgress {
    Pending,
    Ready(FragmentProofParts),
}

enum FragmentBackingPreparationPhase {
    SegmentCount,
    Segments(usize),
    RootCount,
    Roots(usize),
}

struct FragmentBackingPreparationCursor {
    backing: Option<FragmentBackingV1>,
    roots: Option<FragmentBox<FragmentRootLocation>>,
    count: Option<NonZeroU32>,
    phase: FragmentBackingPreparationPhase,
    retained_report: Option<RetainedFragmentBackingReport>,
}

impl FragmentBackingPreparationSession {
    pub(super) fn advance(&mut self, budget: usize) -> FragmentBackingPreparationStep {
        let mut work_performed = 0;
        while work_performed < budget {
            work_performed += 1;
            match self
                .cursor
                .as_mut()
                .expect("backing preparation is pending")
                .advance_one()
            {
                Ok(false) => {}
                Ok(true) => {
                    let cursor = self
                        .cursor
                        .take()
                        .expect("completed preparation owns backing");
                    return FragmentBackingPreparationStep {
                        work_performed,
                        result: Ok(FragmentBackingPreparationProgress::Ready(cursor.finish())),
                    };
                }
                Err(error) => {
                    self.cursor = None;
                    return FragmentBackingPreparationStep {
                        work_performed,
                        result: Err(error),
                    };
                }
            }
        }
        FragmentBackingPreparationStep {
            work_performed,
            result: Ok(FragmentBackingPreparationProgress::Pending),
        }
    }

    #[cfg(test)]
    fn finish(mut self) -> Result<FragmentProofParts, FragmentBackingRejection> {
        loop {
            match self.advance(usize::MAX).result? {
                FragmentBackingPreparationProgress::Pending => {}
                FragmentBackingPreparationProgress::Ready(parts) => return Ok(parts),
            }
        }
    }
}

impl FragmentBackingPreparationCursor {
    fn advance_one(&mut self) -> Result<bool, FragmentBackingRejection> {
        let backing = self.backing.as_ref().expect("preparation retains backing");
        let roots = self.roots.as_ref().expect("preparation retains roots");
        match self.phase {
            FragmentBackingPreparationPhase::SegmentCount => {
                if backing.segments.is_empty()
                    || u32::try_from(backing.segments.len())
                        .ok()
                        .is_none_or(|count| count > MAX_FRAGMENT_SEGMENT_ID)
                {
                    return Err(FragmentBackingRejection::SegmentCount);
                }
                // Parts are immutable until consumed. Accumulate the existing
                // checked report beside directory qualification, so later
                // lifecycle admission does not replay the directory walk.
                self.retained_report = initial_retained_bytes(backing.segments.len(), roots.len())
                    .ok()
                    .map(|requested_bytes| RetainedFragmentBackingReport {
                        requested_bytes,
                        requested_allocations: u64::from(!backing.segments.is_empty()),
                    });
                self.phase = FragmentBackingPreparationPhase::Segments(0);
            }
            FragmentBackingPreparationPhase::Segments(index) => {
                if let Some(segment) = backing.segments.get(index) {
                    let expected = u32::try_from(
                        index
                            .checked_add(1)
                            .ok_or(FragmentBackingRejection::SegmentDirectory)?,
                    )
                    .map_err(|_| FragmentBackingRejection::SegmentDirectory)?;
                    let extent = segment._extent.get();
                    let extent_matches_words = usize::try_from(extent)
                        .ok()
                        .is_some_and(|extent| extent == segment.words.len());
                    if segment._id.get() != expected || extent == 0 || !extent_matches_words {
                        return Err(FragmentBackingRejection::SegmentDirectory);
                    }
                    if let Some(report) = &mut self.retained_report
                        && accumulate_retained_segment(
                            segment,
                            &mut report.requested_bytes,
                            &mut report.requested_allocations,
                        )
                        .is_err()
                    {
                        self.retained_report = None;
                    }
                    self.phase = FragmentBackingPreparationPhase::Segments(index + 1);
                } else {
                    self.phase = FragmentBackingPreparationPhase::RootCount;
                }
            }
            FragmentBackingPreparationPhase::RootCount => {
                self.count = Some(
                    u32::try_from(roots.len())
                        .ok()
                        .and_then(NonZeroU32::new)
                        .ok_or(FragmentBackingRejection::RootCount)?,
                );
                if let Some(report) = &mut self.retained_report {
                    if let Some(allocations) = report
                        .requested_allocations
                        .checked_add(root_table_allocation_count(roots))
                    {
                        report.requested_allocations = allocations;
                    } else {
                        self.retained_report = None;
                    }
                }
                self.phase = FragmentBackingPreparationPhase::Roots(0);
            }
            FragmentBackingPreparationPhase::Roots(index) => {
                let Some(root) = roots.get(index).copied() else {
                    return Ok(true);
                };
                let resolved = backing
                    .resolve_location(root)
                    .ok_or(FragmentBackingRejection::RootTarget)?;
                if backing
                    .is_private_map_allocation(resolved)
                    .map_err(|_| FragmentBackingRejection::RootTarget)?
                {
                    return Err(FragmentBackingRejection::RootTarget);
                }
                self.phase = FragmentBackingPreparationPhase::Roots(index + 1);
            }
        }
        Ok(false)
    }

    fn finish(mut self) -> FragmentProofParts {
        FragmentProofParts {
            backing: self.backing.take().expect("qualified backing is owned"),
            roots: ValidatedFragmentRootTable {
                roots: self.roots.take().expect("qualified roots are owned"),
                count: self.count.expect("root count is qualified"),
            },
            retained_report: self.retained_report,
        }
    }
}

impl fmt::Debug for ValidatedFragmentStorageProof {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ValidatedFragmentStorageProof")
            .finish_non_exhaustive()
    }
}

/// Successful structural seal with cold observation separate from backing.
#[doc(hidden)]
pub struct StructuralFragmentSealSuccess {
    proof: ValidatedFragmentStorageProof,
    report: StructuralFragmentSealReport,
}

impl StructuralFragmentSealSuccess {
    /// Exact completed observation for the successful attempt.
    #[must_use]
    pub const fn report(&self) -> &StructuralFragmentSealReport {
        &self.report
    }

    /// Split runtime backing from the cold attempt observation.
    #[must_use]
    pub fn into_parts(self) -> (ValidatedFragmentStorageProof, StructuralFragmentSealReport) {
        (self.proof, self.report)
    }
}

impl fmt::Debug for StructuralFragmentSealSuccess {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StructuralFragmentSealSuccess")
            .field("report", &self.report)
            .finish_non_exhaustive()
    }
}

impl ExecutionWordProof {
    /// Encode one exact finite float payload for a Fragment float object.
    ///
    /// # Errors
    ///
    /// Rejects infinities and NaNs before unpublished storage is formed.
    pub fn fragment_float_payload(
        &self,
        value: f64,
    ) -> Result<FragmentStorageWord, FragmentNumericPayloadRejection> {
        if !value.is_finite() {
            return Err(FragmentNumericPayloadRejection::NonFiniteFloat);
        }
        Ok(FragmentStorageWord::scalar_payload(value.to_bits()))
    }

    /// Encode the closed sign word for a Fragment bignum object.
    #[must_use]
    pub const fn fragment_bigint_sign(&self, sign: FragmentBigIntSign) -> FragmentStorageWord {
        FragmentStorageWord::scalar_payload(sign as u64)
    }

    /// Encode one little-endian magnitude limb for a Fragment bignum object.
    ///
    /// The consuming structural scanner checks that the complete limb slice
    /// is nonempty, has a nonzero high limb, and lies outside canonical i60.
    #[must_use]
    pub const fn fragment_bigint_limb(&self, limb: u64) -> FragmentStorageWord {
        FragmentStorageWord::scalar_payload(limb)
    }

    /// Encode one exact nonzero Resource, MagicRef, or external-identity
    /// manifest lease ID.
    ///
    /// # Errors
    ///
    /// Rejects IDs outside the shared 28-bit external-owner schema.
    pub const fn fragment_lease_id(
        &self,
        lease_id: NonZeroU32,
    ) -> Result<FragmentStorageWord, FragmentLeaseIdRejection> {
        if lease_id.get() > MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
            return Err(FragmentLeaseIdRejection::LeaseIdOutsideSchema);
        }
        Ok(FragmentStorageWord::scalar_payload(lease_id.get() as u64))
    }

    /// Encode the closed external-identity marker word.
    #[must_use]
    pub(super) const fn fragment_external_identity_marker(&self) -> FragmentStorageWord {
        FragmentStorageWord::scalar_payload(FRAGMENT_EXTERNAL_IDENTITY_MARKER)
    }

    /// Pack one proof-only typed Fragment root location.
    #[must_use]
    pub const fn fragment_root_location(
        &self,
        shape: FragmentRootShape,
        segment: SegmentId,
        offset: WordOffset,
    ) -> FragmentRootLocation {
        FragmentRootLocation::new(shape, segment, offset)
    }

    /// Record one exact proof-only object start.
    #[must_use]
    pub const fn fragment_object_start(
        &self,
        offset: WordOffset,
        shape: FragmentObjectShape,
    ) -> FragmentObjectStart {
        FragmentObjectStart::new(offset, shape)
    }

    /// Bind one unpublished word buffer to its claimed extent and ledger.
    #[must_use]
    pub fn structural_fragment_segment(
        &self,
        id: SegmentId,
        published_words: WordCount,
        words: Vec<FragmentStorageWord>,
        object_starts: Vec<FragmentObjectStart>,
    ) -> StructuralFragmentSegment {
        StructuralFragmentSegment {
            id,
            published_words,
            words: words.into(),
            object_starts: object_starts.into(),
        }
    }

    /// Bind structural segments and packed roots into one consuming candidate.
    #[must_use]
    pub fn fragment_storage_seal_candidate(
        &self,
        segments: Vec<StructuralFragmentSegment>,
        roots: Vec<FragmentRootLocation>,
    ) -> FragmentStorageSealCandidate {
        FragmentStorageSealCandidate {
            segments: segments.into(),
            roots: roots.into_boxed_slice().into(),
            _thread_bound: PhantomData,
            #[cfg(test)]
            drop_probe: None,
        }
    }
}

#[derive(Clone, Copy)]
struct ObjectMetadata {
    shape: FragmentObjectShape,
    private_map_allocation: bool,
    span_words: u64,
    segment_index: usize,
    start: usize,
    field_start: usize,
    field_count: usize,
    adjacency_start: usize,
    adjacency_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FragmentMapAllocationRole {
    Head,
    Bitmap,
    Leaf,
    Collision,
}

impl ObjectMetadata {
    fn map_allocation_role(self) -> Option<FragmentMapAllocationRole> {
        match (self.shape, self.private_map_allocation) {
            (FragmentObjectShape::HamtMap, false) => Some(FragmentMapAllocationRole::Head),
            (FragmentObjectShape::HamtMap, true) => Some(FragmentMapAllocationRole::Bitmap),
            (FragmentObjectShape::Cons, true) => Some(FragmentMapAllocationRole::Leaf),
            (FragmentObjectShape::Tuple, true) => Some(FragmentMapAllocationRole::Collision),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct IndexedSegment {
    start_lookup_base: usize,
    published_words: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum ObjectColor {
    White,
    Gray,
    Black,
}

#[derive(Clone, Copy)]
struct WalkFrame {
    object_index: usize,
    next_edge: usize,
}

#[derive(Default)]
struct TemporaryUsage {
    ledger: u64,
    start_lookup: u64,
    object_metadata: u64,
    segment_extents: u64,
    adjacency: u64,
    native_order: u64,
    root_targets: u64,
    colors: u64,
    worklist: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SealFault {
    None,
    #[cfg(test)]
    ObjectIndexAllocation,
    #[cfg(test)]
    ColorAllocation,
    #[cfg(test)]
    WorklistAllocation,
    #[cfg(test)]
    SealedStartIndexAllocation,
    #[cfg(test)]
    SealedSegmentAllocation,
    #[cfg(test)]
    StartIndexAllocation,
    #[cfg(test)]
    CounterOverflow,
}

impl TemporaryUsage {
    fn total(&self) -> Result<u64, StructuralFragmentSealRejection> {
        [
            self.ledger,
            self.start_lookup,
            self.object_metadata,
            self.segment_extents,
            self.adjacency,
            self.native_order,
            self.root_targets,
            self.colors,
            self.worklist,
        ]
        .into_iter()
        .try_fold(0_u64, |sum, bytes| {
            sum.checked_add(bytes)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)
        })
    }

    fn observe(
        &self,
        report: &mut StructuralFragmentSealReport,
    ) -> Result<(), StructuralFragmentSealRejection> {
        let total = self.total()?;
        report.temporary_requested_bytes_peak = report.temporary_requested_bytes_peak.max(total);
        report.auxiliary_temporary_requested_bytes = [
            self.start_lookup,
            self.object_metadata,
            self.segment_extents,
            self.native_order,
            self.root_targets,
        ]
        .into_iter()
        .try_fold(0_u64, |sum, bytes| {
            sum.checked_add(bytes)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)
        })?;
        Ok(())
    }
}

fn usize_u64(value: usize) -> Result<u64, StructuralFragmentSealRejection> {
    u64::try_from(value).map_err(|_| StructuralFragmentSealRejection::CounterOverflow)
}

fn requested_bytes<T>(capacity: usize) -> Result<u64, StructuralFragmentSealRejection> {
    usize_u64(capacity)?
        .checked_mul(size_of::<T>() as u64)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)
}

fn add(counter: &mut u64, value: u64) -> Result<(), StructuralFragmentSealRejection> {
    *counter = counter
        .checked_add(value)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    Ok(())
}

fn reserve_exact<T>(
    values: &mut Vec<T>,
    additional: usize,
) -> Result<(), StructuralFragmentSealRejection> {
    values
        .try_reserve_exact(additional)
        .map_err(|_| StructuralFragmentSealRejection::TemporaryAllocation)
}

fn reserve_one<T>(values: &mut Vec<T>) -> Result<(), StructuralFragmentSealRejection> {
    if values.len() == values.capacity() {
        values
            .try_reserve(1)
            .map_err(|_| StructuralFragmentSealRejection::TemporaryAllocation)?;
    }
    Ok(())
}

/// Retained proof of one unpublished candidate. No candidate scan occurs at
/// construction; each advance visits one word, object, edge, root or directory
/// entry, or performs one fixed-size stage admission. Allocation reservation
/// latency is separate from the cooperative initialization and traversal bound.
pub(super) struct FragmentStorageSealSession {
    cursor: Option<SealCursor>,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Inert custody of unpublished proof state between seated detach advances.
/// This type grants neither validation progress nor projection authority.
pub(super) struct FragmentStorageSealSessionStorage(Option<SealCursor>);

pub(super) struct FragmentStorageSealStep {
    pub(super) work_performed: usize,
    pub(super) result: Result<FragmentStorageSealProgress, StructuralFragmentSealError>,
}

pub(super) enum FragmentStorageSealProgress {
    Pending,
    Ready,
}

#[derive(Clone, Copy)]
enum SealPhase {
    StorageReport(usize),
    Normalize(usize),
    ReserveValidation,
    InitializeStarts,
    IndexSegment(usize),
    IndexObject {
        segment: usize,
        object: usize,
        expected_start: usize,
    },
    Fields {
        object: usize,
        field: usize,
    },
    NativeRecords(usize),
    HamtCardinalities(usize),
    ReserveRoots,
    Roots(usize),
    ReserveColors,
    InitializeColors,
    Traverse(usize),
    Unreachable(usize),
    ReserveSealed,
    SealSegments,
    RetainedReport(usize),
    Complete,
}

struct ObjectLayoutCursor {
    metadata: ObjectMetadata,
    raw_next: usize,
    raw_end: usize,
    end: usize,
}

struct NativeRecordValidation {
    definition: usize,
    order: Option<usize>,
    count: usize,
    next: usize,
    previous: Option<u32>,
}

#[derive(Clone, Copy)]
struct HamtCountFrame {
    object_index: usize,
    next_child: usize,
    count: usize,
}

struct SealingSegment {
    segment: StructuralFragmentSegment,
    bytes: allocator_api2::vec::Vec<u8, dreamvm_alloc::OriginAllocator>,
    byte_len: usize,
    next_object: usize,
}

struct SealCursor {
    segments: Option<FragmentVec<StructuralFragmentSegment>>,
    roots: Option<FragmentBox<FragmentRootLocation>>,
    segment_iter: Option<FragmentIntoIter<StructuralFragmentSegment>>,
    sealing: Option<SealingSegment>,
    sealed: allocator_api2::vec::Vec<SealedFragmentSegment, dreamvm_alloc::OriginAllocator>,
    allocator: dreamvm_alloc::OriginAllocator,
    phase: SealPhase,
    fault: SealFault,
    report: StructuralFragmentSealReport,
    temporary: TemporaryUsage,
    segment_allocations: usize,
    root_allocations: usize,
    indexed_segments: Vec<IndexedSegment>,
    start_lookup: Vec<usize>,
    objects: Vec<ObjectMetadata>,
    adjacency: Vec<usize>,
    root_targets: Vec<usize>,
    colors: Vec<ObjectColor>,
    worklist: Vec<WalkFrame>,
    layout: Option<ObjectLayoutCursor>,
    native: Option<NativeRecordValidation>,
    native_seen: Vec<u8>,
    hamt_frames: [Option<HamtCountFrame>; 18],
    hamt_depth: usize,
    hamt_expected: usize,
    retained_bytes: u64,
    retained_allocations: u64,
    #[cfg(test)]
    drop_probe: Option<Arc<()>>,
}

impl FragmentStorageSealCandidate {
    #[cfg(test)]
    pub(super) fn install_drop_probe(&mut self, probe: Arc<()>) {
        self.drop_probe = Some(probe);
    }

    pub(super) fn start_seal(self) -> FragmentStorageSealSession {
        self.start_seal_with_fault(SealFault::None)
    }

    fn start_seal_with_fault(self, fault: SealFault) -> FragmentStorageSealSession {
        let Self {
            segments,
            roots,
            _thread_bound: _,
            #[cfg(test)]
            drop_probe,
        } = self;
        let allocator = segments.allocator();
        let root_allocations = usize::from(!roots.is_empty());
        FragmentStorageSealSession {
            _thread_bound: PhantomData,
            cursor: Some(SealCursor {
                segments: Some(segments),
                roots: Some(roots),
                segment_iter: None,
                sealing: None,
                sealed: allocator_api2::vec::Vec::new_in(allocator.clone()),
                allocator,
                phase: SealPhase::StorageReport(0),
                fault,
                report: StructuralFragmentSealReport::new(),
                temporary: TemporaryUsage::default(),
                segment_allocations: 0,
                root_allocations,
                indexed_segments: Vec::new(),
                start_lookup: Vec::new(),
                objects: Vec::new(),
                adjacency: Vec::new(),
                root_targets: Vec::new(),
                colors: Vec::new(),
                worklist: Vec::new(),
                layout: None,
                native: None,
                native_seen: Vec::new(),
                hamt_frames: [None; 18],
                hamt_depth: 0,
                hamt_expected: 0,
                retained_bytes: 0,
                retained_allocations: 0,
                #[cfg(test)]
                drop_probe,
            }),
        }
    }

    /// Consume and validate the unpublished structural storage.
    ///
    /// # Errors
    ///
    /// Returns one typed structural rejection and its exact attempt report.
    /// Candidate storage is consumed and released rather than returned.
    #[allow(
        clippy::result_large_err,
        reason = "the proof-only rejection returns its complete exact counter packet"
    )]
    pub fn seal(self) -> Result<StructuralFragmentSealSuccess, StructuralFragmentSealError> {
        self.start_seal().finish()
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "test faults preserve the same complete rejection observation"
    )]
    fn seal_with_fault(
        self,
        fault: SealFault,
    ) -> Result<StructuralFragmentSealSuccess, StructuralFragmentSealError> {
        self.start_seal_with_fault(fault).finish()
    }
}

impl FragmentStorageSealSession {
    pub(super) fn into_storage(self) -> FragmentStorageSealSessionStorage {
        FragmentStorageSealSessionStorage(self.cursor)
    }

    pub(super) fn from_storage(storage: FragmentStorageSealSessionStorage) -> Self {
        Self {
            cursor: storage.0,
            _thread_bound: PhantomData,
        }
    }

    pub(super) fn advance(&mut self, budget: usize) -> FragmentStorageSealStep {
        let mut work_performed = 0;
        while work_performed < budget {
            let cursor = self.cursor.as_mut().expect("seal session is pending");
            work_performed += 1;
            match cursor.advance_one() {
                Ok(false) => {}
                Ok(true) => {
                    return FragmentStorageSealStep {
                        work_performed,
                        result: Ok(FragmentStorageSealProgress::Ready),
                    };
                }
                Err(reason) => {
                    let cursor = self.cursor.take().expect("rejected seal owns its cursor");
                    return FragmentStorageSealStep {
                        work_performed,
                        result: Err(reject(
                            reason,
                            cursor.report,
                            cursor.segment_allocations,
                            cursor.root_allocations,
                        )),
                    };
                }
            }
        }
        FragmentStorageSealStep {
            work_performed,
            result: Ok(FragmentStorageSealProgress::Pending),
        }
    }

    pub(super) fn take_ready(&mut self) -> StructuralFragmentSealSuccess {
        let cursor = self.cursor.take().expect("completed seal owns its cursor");
        assert!(
            matches!(cursor.phase, SealPhase::Complete),
            "seal output is ready"
        );
        cursor.finish()
    }

    #[allow(
        clippy::result_large_err,
        reason = "synchronous sealing preserves the exact rejection packet"
    )]
    fn finish(mut self) -> Result<StructuralFragmentSealSuccess, StructuralFragmentSealError> {
        let cursor = self.cursor.as_mut().expect("seal session is pending");
        if let Err(reason) = cursor.advance_unbounded() {
            let cursor = self.cursor.take().expect("rejected seal owns its cursor");
            return Err(reject(
                reason,
                cursor.report,
                cursor.segment_allocations,
                cursor.root_allocations,
            ));
        }
        Ok(self.take_ready())
    }
}

impl SealCursor {
    fn segments(&self) -> &[StructuralFragmentSegment] {
        self.segments
            .as_deref()
            .expect("validation retains candidate segments")
    }

    fn roots(&self) -> &[FragmentRootLocation] {
        self.roots
            .as_deref()
            .expect("pending seal retains its roots")
    }

    // Synchronous owners have no cooperative budget. Keep the same validators,
    // allocation admissions and reports, but initialize whole reserved buffers
    // and drain homogeneous phases without dispatching the full state machine
    // for every word. Budgeted sessions continue to use advance_one alone.
    fn advance_unbounded(&mut self) -> Result<(), StructuralFragmentSealRejection> {
        loop {
            match self.phase {
                SealPhase::InitializeStarts => {
                    let words = usize::try_from(self.report.segment_live_words)
                        .map_err(|_| StructuralFragmentSealRejection::CounterOverflow)?;
                    self.start_lookup.resize(words, EMPTY_INDEX);
                    self.phase = SealPhase::IndexSegment(0);
                }
                SealPhase::InitializeColors => {
                    self.colors.resize(self.objects.len(), ObjectColor::White);
                    self.report.color_state_len = usize_u64(self.colors.len())?;
                    self.phase = SealPhase::Traverse(0);
                }
                SealPhase::IndexObject { .. } => {
                    while let SealPhase::IndexObject {
                        segment,
                        object,
                        expected_start,
                    } = self.phase
                    {
                        self.advance_object_layout::<true>(segment, object, expected_start)?;
                    }
                }
                SealPhase::Fields { .. } => {
                    while let SealPhase::Fields { object, field } = self.phase {
                        self.advance_fields(object, field)?;
                    }
                }
                SealPhase::Roots(_) => {
                    while let SealPhase::Roots(index) = self.phase {
                        self.advance_root(index)?;
                    }
                }
                SealPhase::Traverse(_) => {
                    while let SealPhase::Traverse(root) = self.phase {
                        self.advance_traversal(root)?;
                    }
                }
                SealPhase::Unreachable(_) => {
                    while let SealPhase::Unreachable(index) = self.phase {
                        self.advance_unreachable(index)?;
                    }
                }
                SealPhase::SealSegments => {
                    while matches!(self.phase, SealPhase::SealSegments) {
                        // The packed start index has the same allocation and
                        // fault boundaries, including its exact capacity.
                        if let Some(sealing) = &mut self.sealing {
                            sealing.bytes.resize(sealing.byte_len, 0);
                        }
                        self.advance_sealing()?;
                    }
                }
                _ => {
                    if self.advance_one()? {
                        return Ok(());
                    }
                }
            }
        }
    }

    fn advance_one(&mut self) -> Result<bool, StructuralFragmentSealRejection> {
        match self.phase {
            SealPhase::StorageReport(index) => {
                if let Some(segment) = self.segments().get(index) {
                    let live = usize_u64(segment.words.len())?;
                    let capacity = usize_u64(segment.words.capacity())?;
                    let ledger_len = usize_u64(segment.object_starts.len())?;
                    let ledger_capacity = usize_u64(segment.object_starts.capacity())?;
                    let ledger_bytes =
                        requested_bytes::<FragmentObjectStart>(segment.object_starts.capacity())?;
                    self.segment_allocations += usize::from(capacity != 0);
                    add(&mut self.report.segment_live_words, live)?;
                    add(&mut self.report.segment_capacity_words, capacity)?;
                    add(&mut self.report.object_ledger_len, ledger_len)?;
                    add(&mut self.report.object_ledger_capacity, ledger_capacity)?;
                    add(&mut self.report.object_ledger_requested_bytes, ledger_bytes)?;
                    self.phase = SealPhase::StorageReport(index + 1);
                } else {
                    finish_storage_report(
                        self.roots().len(),
                        &mut self.report,
                        &mut self.temporary,
                    )?;
                    #[cfg(test)]
                    if self.fault == SealFault::CounterOverflow {
                        return Err(StructuralFragmentSealRejection::CounterOverflow);
                    }
                    if self.roots().is_empty() {
                        return Err(StructuralFragmentSealRejection::ZeroRoots);
                    }
                    if self.segments().is_empty() {
                        return Err(StructuralFragmentSealRejection::SegmentOrExtent);
                    }
                    self.phase = SealPhase::Normalize(0);
                }
            }
            SealPhase::Normalize(index) => {
                if index == self.segments().len() {
                    self.phase = SealPhase::ReserveValidation;
                } else {
                    let expected = u32::try_from(
                        index
                            .checked_add(1)
                            .ok_or(StructuralFragmentSealRejection::CounterOverflow)?,
                    )
                    .map_err(|_| StructuralFragmentSealRejection::SegmentOrExtent)?;
                    let id = self.segments()[index].id.get();
                    if id == expected {
                        self.phase = SealPhase::Normalize(index + 1);
                    } else {
                        let destination = usize::try_from(
                            id.checked_sub(1)
                                .ok_or(StructuralFragmentSealRejection::SegmentOrExtent)?,
                        )
                        .map_err(|_| StructuralFragmentSealRejection::SegmentOrExtent)?;
                        let target = self
                            .segments()
                            .get(destination)
                            .ok_or(StructuralFragmentSealRejection::SegmentOrExtent)?;
                        if target.id.get() == id {
                            return Err(StructuralFragmentSealRejection::SegmentOrExtent);
                        }
                        self.segments
                            .as_mut()
                            .expect("normalization owns segments")
                            .swap(index, destination);
                    }
                }
            }
            SealPhase::ReserveValidation => {
                #[cfg(test)]
                if self.fault == SealFault::ObjectIndexAllocation {
                    return Err(StructuralFragmentSealRejection::TemporaryAllocation);
                }
                let words = usize::try_from(self.report.segment_live_words)
                    .map_err(|_| StructuralFragmentSealRejection::CounterOverflow)?;
                let objects = usize::try_from(self.report.object_ledger_len)
                    .map_err(|_| StructuralFragmentSealRejection::CounterOverflow)?;
                let segments = self.segments().len();
                reserve_exact(&mut self.start_lookup, words)?;
                reserve_exact(&mut self.objects, objects)?;
                reserve_exact(&mut self.indexed_segments, segments)?;
                self.temporary.start_lookup =
                    requested_bytes::<usize>(self.start_lookup.capacity())?;
                self.temporary.object_metadata =
                    requested_bytes::<ObjectMetadata>(self.objects.capacity())?;
                self.temporary.segment_extents =
                    requested_bytes::<IndexedSegment>(self.indexed_segments.capacity())?;
                self.temporary.observe(&mut self.report)?;
                self.phase = SealPhase::InitializeStarts;
            }
            SealPhase::InitializeStarts => {
                let words = usize::try_from(self.report.segment_live_words)
                    .map_err(|_| StructuralFragmentSealRejection::CounterOverflow)?;
                if self.start_lookup.len() < words {
                    self.start_lookup.push(EMPTY_INDEX);
                } else {
                    self.phase = SealPhase::IndexSegment(0);
                }
            }
            SealPhase::IndexSegment(index) => {
                if index == self.segments().len() {
                    self.phase = SealPhase::Fields {
                        object: 0,
                        field: 0,
                    };
                } else {
                    add(&mut self.report.segments_checked, 1)?;
                    let segment = &self.segments()[index];
                    let published = usize::try_from(segment.published_words.get())
                        .map_err(|_| StructuralFragmentSealRejection::SegmentOrExtent)?;
                    if published == 0
                        || segment.words.len() != published
                        || segment.object_starts.is_empty()
                    {
                        return Err(StructuralFragmentSealRejection::SegmentOrExtent);
                    }
                    let start_lookup_base =
                        self.indexed_segments.last().map_or(Ok(0), |previous| {
                            previous
                                .start_lookup_base
                                .checked_add(previous.published_words)
                                .ok_or(StructuralFragmentSealRejection::CounterOverflow)
                        })?;
                    self.indexed_segments.push(IndexedSegment {
                        start_lookup_base,
                        published_words: published,
                    });
                    self.phase = SealPhase::IndexObject {
                        segment: index,
                        object: 0,
                        expected_start: 0,
                    };
                }
            }
            SealPhase::IndexObject {
                segment,
                object,
                expected_start,
            } => {
                self.advance_object_layout::<false>(segment, object, expected_start)?;
            }
            SealPhase::Fields { object, field } => self.advance_fields(object, field)?,
            SealPhase::NativeRecords(object) => self.advance_native_record(object)?,
            SealPhase::HamtCardinalities(object) => self.advance_hamt(object)?,
            SealPhase::ReserveRoots => {
                self.report.adjacency_len = usize_u64(self.adjacency.len())?;
                self.report.adjacency_capacity = usize_u64(self.adjacency.capacity())?;
                self.report.adjacency_requested_bytes =
                    requested_bytes::<usize>(self.adjacency.capacity())?;
                let roots = self.roots().len();
                reserve_exact(&mut self.root_targets, roots)?;
                self.temporary.root_targets =
                    requested_bytes::<usize>(self.root_targets.capacity())?;
                self.temporary.observe(&mut self.report)?;
                self.phase = SealPhase::Roots(0);
            }
            SealPhase::Roots(index) => self.advance_root(index)?,
            SealPhase::ReserveColors => {
                #[cfg(test)]
                if self.fault == SealFault::ColorAllocation {
                    return Err(StructuralFragmentSealRejection::TemporaryAllocation);
                }
                reserve_exact(&mut self.colors, self.objects.len())?;
                self.report.color_state_logical_bits = usize_u64(self.objects.len())?
                    .checked_mul(TWO_COLOR_BITS)
                    .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
                self.report.color_state_capacity = usize_u64(self.colors.capacity())?;
                self.report.color_state_requested_bytes =
                    requested_bytes::<ObjectColor>(self.colors.capacity())?;
                self.temporary.colors = self.report.color_state_requested_bytes;
                self.temporary.observe(&mut self.report)?;
                self.phase = SealPhase::InitializeColors;
            }
            SealPhase::InitializeColors => {
                if self.colors.len() < self.objects.len() {
                    self.colors.push(ObjectColor::White);
                    self.report.color_state_len = usize_u64(self.colors.len())?;
                } else {
                    self.phase = SealPhase::Traverse(0);
                }
            }
            SealPhase::Traverse(root) => self.advance_traversal(root)?,
            SealPhase::Unreachable(index) => self.advance_unreachable(index)?,
            SealPhase::ReserveSealed => {
                #[cfg(test)]
                if self.fault == SealFault::SealedSegmentAllocation {
                    return Err(StructuralFragmentSealRejection::TemporaryAllocation);
                }
                self.sealed
                    .try_reserve_exact(self.segments().len())
                    .map_err(|_| StructuralFragmentSealRejection::TemporaryAllocation)?;
                self.segment_iter = Some(
                    self.segments
                        .take()
                        .expect("validated segments are owned")
                        .into_iter(),
                );
                self.phase = SealPhase::SealSegments;
            }
            SealPhase::SealSegments => self.advance_sealing()?,
            SealPhase::RetainedReport(index) => {
                if let Some(segment) = self.sealed.get(index) {
                    accumulate_retained_segment(
                        segment,
                        &mut self.retained_bytes,
                        &mut self.retained_allocations,
                    )?;
                    self.phase = SealPhase::RetainedReport(index + 1);
                } else {
                    self.retained_allocations
                        .checked_add(root_table_allocation_count(self.roots()))
                        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
                    self.phase = SealPhase::Complete;
                    return Ok(true);
                }
            }
            SealPhase::Complete => unreachable!("completed seal is moved out"),
        }
        Ok(false)
    }

    fn advance_root(&mut self, index: usize) -> Result<(), StructuralFragmentSealRejection> {
        if let Some(root) = self.roots().get(index).copied() {
            let target = resolve_target(
                &self.indexed_segments,
                &self.start_lookup,
                &self.objects,
                root.segment(),
                root.offset(),
                root.shape(),
            )
            .ok_or(StructuralFragmentSealRejection::RootTarget)?;
            if self
                .objects
                .get(target)
                .is_none_or(|object| object.private_map_allocation)
            {
                return Err(StructuralFragmentSealRejection::RootTarget);
            }
            self.root_targets.push(target);
            add(&mut self.report.roots_checked, 1)?;
            self.phase = SealPhase::Roots(index + 1);
        } else {
            self.phase = SealPhase::ReserveColors;
        }

        Ok(())
    }

    fn advance_unreachable(&mut self, index: usize) -> Result<(), StructuralFragmentSealRejection> {
        if let Some(object) = self.objects.get(index) {
            if self.colors[index] == ObjectColor::White {
                add(&mut self.report.unreachable_objects, 1)?;
                add(&mut self.report.unreachable_words, object.span_words)?;
            }
            self.phase = SealPhase::Unreachable(index + 1);
        } else {
            self.report.worklist_len = usize_u64(self.worklist.len())?;
            self.report.worklist_capacity = usize_u64(self.worklist.capacity())?;
            self.report.worklist_requested_bytes =
                requested_bytes::<WalkFrame>(self.worklist.capacity())?;
            if self.report.unreachable_objects != 0 {
                return Err(StructuralFragmentSealRejection::UnreachableObject);
            }
            // The synchronous validator formerly released this scratch
            // before sealing. Retain the same lifetime boundary.
            self.indexed_segments = Vec::new();
            self.start_lookup = Vec::new();
            self.objects = Vec::new();
            self.adjacency = Vec::new();
            self.root_targets = Vec::new();
            self.colors = Vec::new();
            self.worklist = Vec::new();
            self.phase = SealPhase::ReserveSealed;
        }

        Ok(())
    }

    fn advance_object_layout<const UNBOUNDED: bool>(
        &mut self,
        segment_index: usize,
        object_index: usize,
        expected_start: usize,
    ) -> Result<(), StructuralFragmentSealRejection> {
        if let Some(layout) = &mut self.layout {
            if layout.raw_next < layout.raw_end {
                // Scalar words have no term decoder, but their physical extent
                // is still cooperative work, including arbitrarily wide limbs.
                let segment = &self.segments.as_ref().expect("layout owns segments")[segment_index];
                if UNBOUNDED {
                    segment
                        .words
                        .get(layout.raw_next..layout.raw_end)
                        .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
                    add(
                        &mut self.report.published_words_scanned,
                        usize_u64(layout.raw_end - layout.raw_next)?,
                    )?;
                    layout.raw_next = layout.raw_end;
                } else {
                    segment
                        .words
                        .get(layout.raw_next)
                        .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
                    layout.raw_next += 1;
                    add(&mut self.report.published_words_scanned, 1)?;
                }
                return Ok(());
            }
            let layout = self.layout.take().expect("layout is pending");
            let lookup_index = self.indexed_segments[segment_index]
                .start_lookup_base
                .checked_add(layout.metadata.start)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
            let lookup = self
                .start_lookup
                .get_mut(lookup_index)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            debug_assert_eq!(*lookup, EMPTY_INDEX);
            *lookup = self.objects.len();
            self.objects.push(layout.metadata);
            add(&mut self.report.objects_indexed, 1)?;
            self.phase = SealPhase::IndexObject {
                segment: segment_index,
                object: object_index + 1,
                expected_start: layout.end,
            };
            return Ok(());
        }
        let segment = &self.segments.as_ref().expect("layout owns segments")[segment_index];
        let published = self.indexed_segments[segment_index].published_words;
        let Some(object) = segment.object_starts.get(object_index) else {
            if expected_start != published {
                return Err(StructuralFragmentSealRejection::ObjectCoverage);
            }
            self.phase = SealPhase::IndexSegment(segment_index + 1);
            return Ok(());
        };
        let start = usize::try_from(object.offset.get())
            .map_err(|_| StructuralFragmentSealRejection::ObjectCoverage)?;
        if start != expected_start || start >= published {
            return Err(StructuralFragmentSealRejection::ObjectCoverage);
        }
        let (field_start, field_count, span) =
            scan_object_layout(segment, object, start, published, &mut self.report)?;
        let end = start
            .checked_add(span)
            .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
        if end > published {
            return Err(StructuralFragmentSealRejection::ObjectCoverage);
        }
        self.layout = Some(ObjectLayoutCursor {
            metadata: ObjectMetadata {
                shape: object.shape,
                private_map_allocation: object.private_map_allocation,
                span_words: usize_u64(span)?,
                segment_index,
                start,
                field_start,
                field_count,
                adjacency_start: 0,
                adjacency_len: 0,
            },
            raw_next: if object.shape == FragmentObjectShape::Cons {
                start
            } else {
                start + 1
            },
            raw_end: if field_count == 0 { end } else { field_start },
            end,
        });
        Ok(())
    }

    fn advance_fields(
        &mut self,
        object_index: usize,
        field: usize,
    ) -> Result<(), StructuralFragmentSealRejection> {
        let Some(object) = self.objects.get(object_index).copied() else {
            self.phase = SealPhase::NativeRecords(0);
            return Ok(());
        };
        if field == 0 {
            self.objects[object_index].adjacency_start = self.adjacency.len();
            validate_flat_map_keys(
                self.segments(),
                object,
                &self.indexed_segments,
                &self.start_lookup,
                &self.objects,
            )?;
        }
        if field == object.field_count {
            self.objects[object_index].adjacency_len =
                self.adjacency.len() - self.objects[object_index].adjacency_start;
            self.phase = SealPhase::Fields {
                object: object_index + 1,
                field: 0,
            };
            return Ok(());
        }
        let word = self.segments()[object.segment_index].words[object.field_start + field];
        add(&mut self.report.published_words_scanned, 1)?;
        if object.shape != FragmentObjectShape::FlatMap || field != 0 {
            scan_field(
                self.segments.as_deref().expect("field scan owns segments"),
                object,
                word,
                &self.objects,
                &self.indexed_segments,
                &self.start_lookup,
                &mut self.adjacency,
                &mut self.report,
                &mut self.temporary,
            )?;
        }
        self.phase = SealPhase::Fields {
            object: object_index,
            field: field + 1,
        };
        Ok(())
    }

    fn advance_native_record(
        &mut self,
        object_index: usize,
    ) -> Result<(), StructuralFragmentSealRejection> {
        if let Some(validation) = &mut self.native {
            if self.native_seen.len() < validation.count {
                self.native_seen.push(0);
                return Ok(());
            }
            if validation.next < validation.count {
                let definition = self.objects[validation.definition];
                let order = self.objects[validation.order.expect("nonempty order has a tuple")];
                let segments = self
                    .segments
                    .as_deref()
                    .expect("native validation owns segments");
                let word = segments[definition.segment_index].words
                    [definition.field_start + 5 + validation.next];
                let key = canonical_atom_word(word)
                    .ok_or(StructuralFragmentSealRejection::MalformedWord)?
                    .atom_index()
                    .index();
                if validation.previous.is_some_and(|previous| previous > key) {
                    return Err(StructuralFragmentSealRejection::MalformedWord);
                }
                validation.previous = Some(key);
                let word = segments[order.segment_index].words[order.field_start + validation.next];
                let DecodedFragmentStorageWord::Small(ordinal) = word
                    .decode()
                    .map_err(|_| StructuralFragmentSealRejection::MalformedWord)?
                else {
                    return Err(StructuralFragmentSealRejection::MalformedWord);
                };
                let ordinal = usize::try_from(ordinal)
                    .map_err(|_| StructuralFragmentSealRejection::MalformedWord)?;
                if ordinal >= validation.count || self.native_seen[ordinal] != 0 {
                    return Err(StructuralFragmentSealRejection::MalformedWord);
                }
                self.native_seen[ordinal] = 1;
                validation.next += 1;
                return Ok(());
            }
            self.native = None;
            self.phase = SealPhase::NativeRecords(object_index + 1);
            return Ok(());
        }
        let Some(object) = self.objects.get(object_index).copied() else {
            self.native_seen = Vec::new();
            self.temporary.native_order = 0;
            self.phase = SealPhase::HamtCardinalities(0);
            return Ok(());
        };
        if object.shape != FragmentObjectShape::NativeRecord {
            self.phase = SealPhase::NativeRecords(object_index + 1);
            return Ok(());
        }
        let validation = begin_native_record_validation(
            self.segments(),
            object,
            &self.objects,
            &self.indexed_segments,
            &self.start_lookup,
        )?;
        self.native_seen.clear();
        reserve_exact(&mut self.native_seen, validation.count)?;
        self.temporary.native_order = requested_bytes::<u8>(self.native_seen.capacity())?;
        self.temporary.observe(&mut self.report)?;
        self.native = Some(validation);
        Ok(())
    }

    fn advance_hamt(&mut self, object_index: usize) -> Result<(), StructuralFragmentSealRejection> {
        if self.hamt_depth == 0 {
            let Some(object) = self.objects.get(object_index).copied() else {
                self.phase = SealPhase::ReserveRoots;
                return Ok(());
            };
            let expected = hamt_expected_count(self.segments(), object)?;
            let Some(expected) = expected else {
                self.phase = SealPhase::HamtCardinalities(object_index + 1);
                return Ok(());
            };
            self.hamt_expected = expected;
            self.hamt_frames[0] = Some(HamtCountFrame {
                object_index,
                next_child: 0,
                count: 0,
            });
            self.hamt_depth = 1;
            return Ok(());
        }
        let frame_index = self.hamt_depth - 1;
        let frame = self.hamt_frames[frame_index].expect("active HAMT frame exists");
        let object = self
            .objects
            .get(frame.object_index)
            .copied()
            .ok_or(StructuralFragmentSealRejection::EdgeTarget)?;
        let end = object
            .adjacency_start
            .checked_add(object.adjacency_len)
            .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
        let children = self
            .adjacency
            .get(object.adjacency_start..end)
            .ok_or(StructuralFragmentSealRejection::EdgeTarget)?;
        let count = match object.map_allocation_role() {
            Some(FragmentMapAllocationRole::Leaf) => 1,
            Some(FragmentMapAllocationRole::Collision) => {
                if children.len() < 2 || children.len() != object.field_count {
                    return Err(StructuralFragmentSealRejection::MalformedWord);
                }
                children.len()
            }
            Some(FragmentMapAllocationRole::Bitmap | FragmentMapAllocationRole::Head) => {
                if let Some(child) = children.get(frame.next_child).copied() {
                    if self.hamt_depth == self.hamt_frames.len() {
                        return Err(StructuralFragmentSealRejection::MalformedWord);
                    }
                    self.hamt_frames[frame_index]
                        .as_mut()
                        .expect("active HAMT frame exists")
                        .next_child += 1;
                    self.hamt_frames[self.hamt_depth] = Some(HamtCountFrame {
                        object_index: child,
                        next_child: 0,
                        count: 0,
                    });
                    self.hamt_depth += 1;
                    return Ok(());
                }
                if frame.count == 0 {
                    return Err(StructuralFragmentSealRejection::MalformedWord);
                }
                frame.count
            }
            None => return Err(StructuralFragmentSealRejection::EdgeTarget),
        };
        self.hamt_frames[frame_index] = None;
        self.hamt_depth -= 1;
        if let Some(parent_index) = self.hamt_depth.checked_sub(1) {
            let parent = self.hamt_frames[parent_index]
                .as_mut()
                .expect("parent HAMT frame exists");
            parent.count = parent
                .count
                .checked_add(count)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
        } else {
            if count != self.hamt_expected {
                return Err(StructuralFragmentSealRejection::MalformedWord);
            }
            self.phase = SealPhase::HamtCardinalities(object_index + 1);
        }
        Ok(())
    }

    fn advance_traversal(
        &mut self,
        root_index: usize,
    ) -> Result<(), StructuralFragmentSealRejection> {
        if let Some(frame_index) = self.worklist.len().checked_sub(1) {
            let frame = self.worklist[frame_index];
            let object = self.objects[frame.object_index];
            if frame.next_edge < object.adjacency_len {
                let target = self.adjacency[object.adjacency_start + frame.next_edge];
                self.worklist[frame_index].next_edge += 1;
                add(&mut self.report.traversal_edges_examined, 1)?;
                match self.colors[target] {
                    ObjectColor::White => push_frame(
                        target,
                        &mut self.colors,
                        &mut self.worklist,
                        &mut self.report,
                        &mut self.temporary,
                        self.fault,
                    )?,
                    ObjectColor::Gray => {
                        add(&mut self.report.gray_cycle_edges, 1)?;
                        self.report.worklist_len = usize_u64(self.worklist.len())?;
                        return Err(StructuralFragmentSealRejection::Cycle);
                    }
                    ObjectColor::Black => add(&mut self.report.shared_black_edges, 1)?,
                }
            } else {
                self.colors[frame.object_index] = ObjectColor::Black;
                self.worklist.pop();
                add(&mut self.report.worklist_pops, 1)?;
            }
        } else if let Some(root) = self.root_targets.get(root_index).copied() {
            if self.colors[root] != ObjectColor::Black {
                debug_assert_eq!(self.colors[root], ObjectColor::White);
                push_frame(
                    root,
                    &mut self.colors,
                    &mut self.worklist,
                    &mut self.report,
                    &mut self.temporary,
                    self.fault,
                )?;
            }
            self.phase = SealPhase::Traverse(root_index + 1);
        } else {
            self.phase = SealPhase::Unreachable(0);
        }
        Ok(())
    }

    fn advance_sealing(&mut self) -> Result<(), StructuralFragmentSealRejection> {
        if let Some(sealing) = &mut self.sealing {
            if sealing.bytes.len() < sealing.byte_len {
                sealing.bytes.push(0);
                return Ok(());
            }
            if let Some(object) = sealing.segment.object_starts.get(sealing.next_object) {
                let offset = usize::try_from(object.offset.get())
                    .map_err(|_| StructuralFragmentSealRejection::CounterOverflow)?;
                record_start_kind(
                    &mut sealing.bytes,
                    sealing.segment.words.len(),
                    offset,
                    object,
                )?;
                sealing.next_object += 1;
                return Ok(());
            }
            let sealing = self.sealing.take().expect("sealed segment is retained");
            let published_words = usize_u64(sealing.segment.words.len())?;
            let requested_bytes = usize_u64(sealing.bytes.len())?;
            if sealing.bytes.capacity() != sealing.bytes.len() {
                return Err(StructuralFragmentSealRejection::TemporaryAllocation);
            }
            let start_index = PackedFragmentStartIndex {
                bytes: sealing.bytes.into_boxed_slice().into(),
            };
            #[cfg(test)]
            if self.fault == SealFault::SealedStartIndexAllocation && !self.sealed.is_empty() {
                return Err(StructuralFragmentSealRejection::TemporaryAllocation);
            }
            add(&mut self.report.start_index_word_len, published_words)?;
            add(
                &mut self.report.start_index_logical_bits,
                published_words
                    .checked_mul(START_KIND_BITS)
                    .ok_or(StructuralFragmentSealRejection::CounterOverflow)?,
            )?;
            add(
                &mut self.report.start_index_requested_bytes,
                requested_bytes,
            )?;
            add(
                &mut self.report.start_index_capacity_words,
                requested_bytes
                    .checked_mul(START_KINDS_PER_BYTE as u64)
                    .ok_or(StructuralFragmentSealRejection::CounterOverflow)?,
            )?;
            self.sealed.push(SealedFragmentSegment {
                _id: sealing.segment.id,
                _extent: sealing.segment.published_words,
                words: sealing.segment.words,
                start_index,
            });
        } else if let Some(segment) = self
            .segment_iter
            .as_mut()
            .expect("sealing owns segment iterator")
            .next()
        {
            #[cfg(test)]
            if self.fault == SealFault::StartIndexAllocation {
                return Err(StructuralFragmentSealRejection::TemporaryAllocation);
            }
            let byte_len = segment
                .words
                .len()
                .checked_add(START_KINDS_PER_BYTE - 1)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)?
                / START_KINDS_PER_BYTE;
            let mut bytes = allocator_api2::vec::Vec::new_in(self.allocator.clone());
            bytes
                .try_reserve_exact(byte_len)
                .map_err(|_| StructuralFragmentSealRejection::TemporaryAllocation)?;
            self.sealing = Some(SealingSegment {
                segment,
                bytes,
                byte_len,
                next_object: 0,
            });
        } else {
            if self.sealed.capacity() != self.sealed.len() {
                return Err(StructuralFragmentSealRejection::TemporaryAllocation);
            }
            self.segment_iter = None;
            self.retained_bytes = initial_retained_bytes(self.sealed.len(), self.roots().len())?;
            self.retained_allocations = u64::from(!self.sealed.is_empty());
            self.phase = SealPhase::RetainedReport(0);
        }
        Ok(())
    }

    fn finish(mut self) -> StructuralFragmentSealSuccess {
        self.report.seal_successes = 1;
        self.report.candidates_consumed_into_success = 1;
        self.report.retained_root_requested_bytes = self.report.root_requested_bytes;
        self.report.retained_temporary_requested_bytes = 0;
        debug_assert_eq!(self.report.payload_words_copied, 0);
        debug_assert_eq!(self.report.references_swizzled, 0);
        StructuralFragmentSealSuccess {
            proof: ValidatedFragmentStorageProof {
                _segments: self.sealed.into_boxed_slice().into(),
                _roots: self.roots.take().expect("completed proof retains roots"),
                #[cfg(test)]
                _drop_probe: self.drop_probe,
            },
            report: self.report,
        }
    }
}

fn finish_storage_report(
    roots: usize,
    report: &mut StructuralFragmentSealReport,
    temporary: &mut TemporaryUsage,
) -> Result<(), StructuralFragmentSealRejection> {
    report.root_count = usize_u64(roots)?;
    report.root_requested_bytes = requested_bytes::<FragmentRootLocation>(roots)?;
    report.segment_slack_words = report
        .segment_capacity_words
        .checked_sub(report.segment_live_words)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    report.segment_live_requested_bytes = report
        .segment_live_words
        .checked_mul(size_of::<FragmentStorageWord>() as u64)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    report.segment_capacity_requested_bytes = report
        .segment_capacity_words
        .checked_mul(size_of::<FragmentStorageWord>() as u64)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    report.segment_slack_requested_bytes = report
        .segment_capacity_requested_bytes
        .checked_sub(report.segment_live_requested_bytes)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    temporary.ledger = report.object_ledger_requested_bytes;
    temporary.observe(report)
}

fn initial_retained_bytes(
    segments: usize,
    roots: usize,
) -> Result<u64, StructuralFragmentSealRejection> {
    let mut bytes = requested_bytes::<SealedFragmentSegment>(segments)?;
    add(&mut bytes, requested_bytes::<FragmentRootLocation>(roots)?)?;
    Ok(bytes)
}

fn accumulate_retained_segment(
    segment: &SealedFragmentSegment,
    bytes: &mut u64,
    allocations: &mut u64,
) -> Result<(), StructuralFragmentSealRejection> {
    add(
        bytes,
        requested_bytes::<FragmentStorageWord>(segment.words.capacity())?,
    )?;
    add(bytes, usize_u64(segment.start_index.requested_bytes())?)?;
    *allocations = allocations
        .saturating_add(u64::from(segment.words.capacity() != 0))
        .saturating_add(u64::from(segment.start_index.requested_bytes() != 0));
    Ok(())
}

#[cfg(test)]
fn retained_backing_report(
    segments: &[SealedFragmentSegment],
    roots: &[FragmentRootLocation],
) -> Result<RetainedFragmentBackingReport, StructuralFragmentSealRejection> {
    let mut bytes = initial_retained_bytes(segments.len(), roots.len())?;
    let mut allocations = u64::from(!segments.is_empty());
    for segment in segments {
        accumulate_retained_segment(segment, &mut bytes, &mut allocations)?;
    }
    let allocations = allocations
        .checked_add(root_table_allocation_count(roots))
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    Ok(RetainedFragmentBackingReport {
        requested_bytes: bytes,
        requested_allocations: allocations,
    })
}

fn root_table_allocation_count(roots: &[FragmentRootLocation]) -> u64 {
    u64::from(!roots.is_empty())
}

fn reject(
    reason: StructuralFragmentSealRejection,
    mut report: StructuralFragmentSealReport,
    segment_allocations: usize,
    root_allocations: usize,
) -> StructuralFragmentSealError {
    report.seal_rejections = 1;
    let (word, shift) = reason.report_bucket();
    report.rejection_buckets[word] |= 1_u64 << shift;
    report.candidates_consumed_by_rejection = 1;
    report.segment_allocations_released_after_rejection =
        u64::try_from(segment_allocations).unwrap_or(u64::MAX);
    report.root_allocations_released_after_rejection =
        u64::try_from(root_allocations).unwrap_or(u64::MAX);
    report.structural_cleanup_attempts = 1;
    report.structural_cleanup_successes = 1;
    report.retained_root_requested_bytes = 0;
    report.retained_temporary_requested_bytes = 0;
    report.start_index_word_len = 0;
    report.start_index_capacity_words = 0;
    report.start_index_logical_bits = 0;
    report.start_index_requested_bytes = 0;
    StructuralFragmentSealError { reason, report }
}

fn scan_object_layout(
    segment: &StructuralFragmentSegment,
    object: &FragmentObjectStart,
    start: usize,
    published: usize,
    report: &mut StructuralFragmentSealReport,
) -> Result<(usize, usize, usize), StructuralFragmentSealRejection> {
    if object.private_map_allocation
        && !matches!(
            object.shape,
            FragmentObjectShape::HamtMap | FragmentObjectShape::Tuple | FragmentObjectShape::Cons
        )
    {
        return Err(StructuralFragmentSealRejection::UnsupportedObjectKind);
    }
    let (field_start, field_count, span) = match object.shape {
        FragmentObjectShape::Cons => {
            add(&mut report.cons_objects, 1)?;
            (start, 2_usize, 2_usize)
        }
        FragmentObjectShape::Tuple | FragmentObjectShape::FlatMap => {
            let header_word = segment
                .words
                .get(start)
                .copied()
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            add(&mut report.published_words_scanned, 1)?;
            let header = match header_word.decode() {
                Ok(DecodedFragmentStorageWord::Header(header)) => header,
                _ => return Err(StructuralFragmentSealRejection::MalformedWord),
            };
            let expected_kind = match object.shape {
                FragmentObjectShape::Tuple => ObjectKind::Tuple,
                FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
                _ => unreachable!("the structural map arm is exhaustive"),
            };
            if header.kind() != expected_kind {
                add(&mut report.unsupported_objects, 1)?;
                return Err(StructuralFragmentSealRejection::UnsupportedObjectKind);
            }
            if object.shape == FragmentObjectShape::Tuple {
                add(&mut report.tuple_objects, 1)?;
            }
            let field_count = usize::try_from(header.payload_words())
                .map_err(|_| StructuralFragmentSealRejection::ObjectCoverage)?;
            if object.private_map_allocation && field_count < 2 {
                return Err(StructuralFragmentSealRejection::MalformedWord);
            }
            let span = field_count
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            let payload = segment
                .words
                .get(start + 1..start + span)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            if object.shape == FragmentObjectShape::FlatMap && !fragment_flat_map_shape(payload) {
                return Err(StructuralFragmentSealRejection::MalformedWord);
            }
            (start + 1, field_count, span)
        }
        FragmentObjectShape::HamtMap => {
            let header_word = segment
                .words
                .get(start)
                .copied()
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            add(&mut report.published_words_scanned, 1)?;
            let header = match header_word.decode() {
                Ok(DecodedFragmentStorageWord::Header(header))
                    if header.kind() == ObjectKind::HamtMap =>
                {
                    header
                }
                _ => return Err(StructuralFragmentSealRejection::MalformedWord),
            };
            let payload_words = usize::try_from(header.payload_words())
                .map_err(|_| StructuralFragmentSealRejection::ObjectCoverage)?;
            let span = payload_words
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            let payload = segment
                .words
                .get(start + 1..start + span)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            if !object.private_map_allocation
                && fragment_persistent_map_payload(payload, start).is_ok()
            {
                return Ok((start + 1, 0, span));
            }
            let (control_words, child_count) =
                fragment_hamt_payload_layout(payload, object.private_map_allocation)
                    .ok_or(StructuralFragmentSealRejection::MalformedWord)?;
            let field_start = start
                .checked_add(1 + control_words)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            (field_start, child_count, span)
        }
        FragmentObjectShape::Float
        | FragmentObjectShape::BigInt
        | FragmentObjectShape::Ref
        | FragmentObjectShape::Port
        | FragmentObjectShape::Pid
        | FragmentObjectShape::Resource
        | FragmentObjectShape::MagicRef => {
            let header_word = segment
                .words
                .get(start)
                .copied()
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            add(&mut report.published_words_scanned, 1)?;
            let header = match header_word.decode() {
                Ok(DecodedFragmentStorageWord::Header(header)) => header,
                _ => return Err(StructuralFragmentSealRejection::MalformedWord),
            };
            let admitted_shape = match header.kind() {
                ObjectKind::Float => FragmentObjectShape::Float,
                ObjectKind::BigInt => FragmentObjectShape::BigInt,
                ObjectKind::Ref => FragmentObjectShape::Ref,
                ObjectKind::Port => FragmentObjectShape::Port,
                ObjectKind::Pid => FragmentObjectShape::Pid,
                ObjectKind::Binary => FragmentObjectShape::Binary,
                ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
                ObjectKind::Resource => FragmentObjectShape::Resource,
                ObjectKind::MagicRef => FragmentObjectShape::MagicRef,
                ObjectKind::Tuple => FragmentObjectShape::Tuple,
                _ => {
                    add(&mut report.unsupported_objects, 1)?;
                    return Err(StructuralFragmentSealRejection::UnsupportedObjectKind);
                }
            };
            if admitted_shape != object.shape {
                return Err(StructuralFragmentSealRejection::MalformedWord);
            }
            let (_, span) = exact_boxed_shape_and_span(&segment.words, start, published)
                .filter(|(shape, _)| *shape == object.shape)
                .ok_or(StructuralFragmentSealRejection::MalformedWord)?;
            (start + 1, 0, span)
        }
        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
            let header = match segment.words.get(start).copied().and_then(|word| {
                match word.decode().ok()? {
                    DecodedFragmentStorageWord::Header(header) => Some(header),
                    _ => None,
                }
            }) {
                Some(header) => header,
                None => return Err(StructuralFragmentSealRejection::MalformedWord),
            };
            add(&mut report.published_words_scanned, 1)?;
            let expected = match object.shape {
                FragmentObjectShape::Binary => ObjectKind::Binary,
                FragmentObjectShape::BitBinary => ObjectKind::BitBinary,
                _ => unreachable!("the binary arm is exhaustive"),
            };
            if header.kind() != expected {
                return Err(StructuralFragmentSealRejection::MalformedWord);
            }
            let payload_words = usize::try_from(header.payload_words())
                .map_err(|_| StructuralFragmentSealRejection::ObjectCoverage)?;
            let first = start
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            let end = first
                .checked_add(payload_words)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            if end > published {
                return Err(StructuralFragmentSealRejection::ObjectCoverage);
            }
            let payload = segment
                .words
                .get(first..end)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            let projection = fragment_binary_payload(expected, payload, start)
                .map_err(|_| StructuralFragmentSealRejection::MalformedWord)?;
            let span = payload_words
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            match projection {
                FragmentBinaryProjection::Alias { .. } => Ok((end - 1, 1, span)),
                FragmentBinaryProjection::Inline { .. }
                | FragmentBinaryProjection::Leased { .. } => Ok((first, 0, span)),
            }?
        }
        FragmentObjectShape::NativeRecord => {
            let header_word = segment
                .words
                .get(start)
                .copied()
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            add(&mut report.published_words_scanned, 1)?;
            let header = match header_word.decode() {
                Ok(DecodedFragmentStorageWord::Header(header)) => header,
                _ => return Err(StructuralFragmentSealRejection::MalformedWord),
            };
            if header.kind() != ObjectKind::NativeRecord {
                add(&mut report.unsupported_objects, 1)?;
                return Err(StructuralFragmentSealRejection::UnsupportedObjectKind);
            }
            let payload_words = usize::try_from(header.payload_words())
                .map_err(|_| StructuralFragmentSealRejection::ObjectCoverage)?;
            let payload_start = start
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            let payload_end = payload_start
                .checked_add(payload_words)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            let payload = segment
                .words
                .get(payload_start..payload_end)
                .ok_or(StructuralFragmentSealRejection::MalformedWord)?;
            native_record_shape_layout(payload)
                .ok_or(StructuralFragmentSealRejection::MalformedWord)?;
            let span = payload_words
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            (payload_start, payload_words, span)
        }

        FragmentObjectShape::Fun => {
            let header_word = segment
                .words
                .get(start)
                .copied()
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            add(&mut report.published_words_scanned, 1)?;
            let header = match header_word.decode() {
                Ok(DecodedFragmentStorageWord::Header(header)) => header,
                _ => return Err(StructuralFragmentSealRejection::MalformedWord),
            };
            if header.kind() != ObjectKind::Fun {
                add(&mut report.unsupported_objects, 1)?;
                return Err(StructuralFragmentSealRejection::UnsupportedObjectKind);
            }
            let payload_words = usize::try_from(header.payload_words())
                .map_err(|_| StructuralFragmentSealRejection::ObjectCoverage)?;
            let payload_start = start
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            let payload_end = payload_start
                .checked_add(payload_words)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            let payload = segment
                .words
                .get(payload_start..payload_end)
                .ok_or(StructuralFragmentSealRejection::MalformedWord)?;
            let shape = fragment_fun_shape(payload)
                .ok_or(StructuralFragmentSealRejection::MalformedWord)?;
            require_canonical_atom_word(payload[1])?;
            require_canonical_atom_word(payload[2])?;
            let span = payload_words
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            (
                payload_start
                    .checked_add(FRAGMENT_FUN_METADATA_WORDS)
                    .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?,
                shape.env.len(),
                span,
            )
        }
    };

    let field_end = field_start
        .checked_add(field_count)
        .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
    if field_end > published {
        return Err(StructuralFragmentSealRejection::ObjectCoverage);
    }
    Ok((field_start, field_count, span))
}

fn validate_flat_map_keys(
    segments: &[StructuralFragmentSegment],
    object: ObjectMetadata,
    indexed_segments: &[IndexedSegment],
    start_lookup: &[usize],
    objects: &[ObjectMetadata],
) -> Result<(), StructuralFragmentSealRejection> {
    let segment = &segments[object.segment_index];
    let field_end = object
        .field_start
        .checked_add(object.field_count)
        .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
    if object.shape == FragmentObjectShape::FlatMap {
        let fields = segment
            .words
            .get(object.field_start..field_end)
            .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
        if !fragment_flat_map_shape(fields) {
            return Err(StructuralFragmentSealRejection::MalformedWord);
        }
        let count = usize::try_from(fields[0].scalar_payload_bits())
            .map_err(|_| StructuralFragmentSealRejection::MalformedWord)?;
        if count == 0 {
            if fields[1] != FragmentStorageWord::empty_tuple() {
                return Err(StructuralFragmentSealRejection::MalformedWord);
            }
        } else {
            let reference = match fields[1].decode() {
                Ok(DecodedFragmentStorageWord::Local(reference))
                    if reference.kind() == FragmentReferenceKind::Boxed =>
                {
                    reference
                }
                _ => return Err(StructuralFragmentSealRejection::MalformedWord),
            };
            let tuple = resolve_target(
                indexed_segments,
                start_lookup,
                objects,
                reference.segment().get(),
                reference.word_offset().get(),
                FragmentRootShape::Boxed,
            )
            .ok_or(StructuralFragmentSealRejection::EdgeTarget)?;
            let tuple = objects
                .get(tuple)
                .ok_or(StructuralFragmentSealRejection::EdgeTarget)?;
            if tuple.shape != FragmentObjectShape::Tuple
                || tuple.private_map_allocation
                || tuple.field_count != count
            {
                return Err(StructuralFragmentSealRejection::EdgeTarget);
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn scan_field(
    segments: &[StructuralFragmentSegment],
    object: ObjectMetadata,
    word: FragmentStorageWord,
    objects: &[ObjectMetadata],
    indexed_segments: &[IndexedSegment],
    start_lookup: &[usize],
    adjacency: &mut Vec<usize>,
    report: &mut StructuralFragmentSealReport,
    temporary: &mut TemporaryUsage,
) -> Result<(), StructuralFragmentSealRejection> {
    add(&mut report.fields_decoded, 1)?;
    match word.decode() {
        Ok(
            DecodedFragmentStorageWord::Small(_)
            | DecodedFragmentStorageWord::EmptyTuple
            | DecodedFragmentStorageWord::Nil,
        ) => {}
        Ok(DecodedFragmentStorageWord::Atom(index)) => {
            if atom_registry::resolve(index).is_none() {
                return Err(StructuralFragmentSealRejection::UnknownCanonicalAtom { index });
            }
        }
        Ok(DecodedFragmentStorageWord::Local(reference)) => {
            add(&mut report.layout_edges_examined, 1)?;
            let expected_shape = match reference.kind() {
                FragmentReferenceKind::Boxed => FragmentRootShape::Boxed,
                FragmentReferenceKind::Cons => FragmentRootShape::Cons,
            };
            let target = resolve_target(
                indexed_segments,
                start_lookup,
                objects,
                reference.segment().get(),
                reference.word_offset().get(),
                expected_shape,
            )
            .ok_or(StructuralFragmentSealRejection::EdgeTarget)?;
            let target_object = objects
                .get(target)
                .ok_or(StructuralFragmentSealRejection::EdgeTarget)?;
            match object.map_allocation_role() {
                Some(FragmentMapAllocationRole::Head | FragmentMapAllocationRole::Bitmap) => {
                    if !matches!(
                        target_object.map_allocation_role(),
                        Some(
                            FragmentMapAllocationRole::Bitmap
                                | FragmentMapAllocationRole::Leaf
                                | FragmentMapAllocationRole::Collision
                        )
                    ) {
                        return Err(StructuralFragmentSealRejection::EdgeTarget);
                    }
                }
                Some(FragmentMapAllocationRole::Collision) => {
                    if target_object.map_allocation_role() != Some(FragmentMapAllocationRole::Leaf)
                    {
                        return Err(StructuralFragmentSealRejection::EdgeTarget);
                    }
                }
                Some(FragmentMapAllocationRole::Leaf) | None => {
                    if target_object.private_map_allocation {
                        return Err(StructuralFragmentSealRejection::EdgeTarget);
                    }
                }
            }
            if matches!(
                object.shape,
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
            ) {
                let target_object = objects
                    .get(target)
                    .ok_or(StructuralFragmentSealRejection::EdgeTarget)?;
                let target_kind = match target_object.shape {
                    FragmentObjectShape::Binary => ObjectKind::Binary,
                    FragmentObjectShape::BitBinary => ObjectKind::BitBinary,
                    _ => return Err(StructuralFragmentSealRejection::MalformedWord),
                };
                let target_segment = segments
                    .get(target_object.segment_index)
                    .ok_or(StructuralFragmentSealRejection::EdgeTarget)?;
                let target_header = match target_segment
                    .words
                    .get(target_object.start)
                    .copied()
                    .and_then(|word| match word.decode().ok()? {
                        DecodedFragmentStorageWord::Header(header)
                            if header.kind() == target_kind =>
                        {
                            Some(header)
                        }
                        _ => None,
                    }) {
                    Some(header) => header,
                    None => return Err(StructuralFragmentSealRejection::MalformedWord),
                };
                let target_first = target_object
                    .start
                    .checked_add(1)
                    .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
                let target_end = target_first
                    .checked_add(
                        usize::try_from(target_header.payload_words())
                            .map_err(|_| StructuralFragmentSealRejection::ObjectCoverage)?,
                    )
                    .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
                let payload = target_segment
                    .words
                    .get(target_first..target_end)
                    .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
                if !matches!(
                    fragment_binary_payload(target_kind, payload, target_object.start),
                    Ok(FragmentBinaryProjection::Leased { .. })
                ) {
                    return Err(StructuralFragmentSealRejection::MalformedWord);
                }
            }
            reserve_one(adjacency)?;
            temporary.adjacency = requested_bytes::<usize>(adjacency.capacity())?;
            adjacency.push(target);
            add(&mut report.local_edges_validated, 1)?;
            temporary.observe(report)?;
        }
        Ok(DecodedFragmentStorageWord::Header(_)) | Err(_) => {
            return Err(StructuralFragmentSealRejection::MalformedWord);
        }
    }
    Ok(())
}

fn begin_native_record_validation(
    segments: &[StructuralFragmentSegment],
    object: ObjectMetadata,
    objects: &[ObjectMetadata],
    indexed_segments: &[IndexedSegment],
    start_lookup: &[usize],
) -> Result<NativeRecordValidation, StructuralFragmentSealRejection> {
    let count = object
        .field_count
        .checked_sub(1)
        .ok_or(StructuralFragmentSealRejection::MalformedWord)?;
    let definition_word = segments[object.segment_index].words[object.field_start];
    let definition =
        candidate_tuple_target(definition_word, objects, indexed_segments, start_lookup)
            .ok_or(StructuralFragmentSealRejection::MalformedWord)?;
    let definition_object = objects[definition];
    if count.checked_add(5) != Some(definition_object.field_count) {
        return Err(StructuralFragmentSealRejection::MalformedWord);
    }
    let fields = &segments[definition_object.segment_index].words[definition_object.field_start
        ..definition_object.field_start + definition_object.field_count];
    let order = if fields[0] == FragmentStorageWord::empty_tuple() {
        if count != 0 {
            return Err(StructuralFragmentSealRejection::MalformedWord);
        }
        None
    } else {
        let order = candidate_tuple_target(fields[0], objects, indexed_segments, start_lookup)
            .ok_or(StructuralFragmentSealRejection::MalformedWord)?;
        if objects[order].field_count != count {
            return Err(StructuralFragmentSealRejection::MalformedWord);
        }
        Some(order)
    };
    match fields[1].decode().ok() {
        Some(DecodedFragmentStorageWord::Small(hash)) if u32::try_from(hash).is_ok() => {}
        _ => return Err(StructuralFragmentSealRejection::MalformedWord),
    }
    canonical_atom_word(fields[2]).ok_or(StructuralFragmentSealRejection::MalformedWord)?;
    canonical_atom_word(fields[3]).ok_or(StructuralFragmentSealRejection::MalformedWord)?;
    match canonical_atom_word(fields[4]).map(|entry| entry.name()) {
        Some("true" | "false") => {}
        _ => return Err(StructuralFragmentSealRejection::MalformedWord),
    }
    Ok(NativeRecordValidation {
        definition,
        order,
        count,
        next: 0,
        previous: None,
    })
}

fn candidate_tuple_target(
    word: FragmentStorageWord,
    objects: &[ObjectMetadata],
    indexed_segments: &[IndexedSegment],
    start_lookup: &[usize],
) -> Option<usize> {
    let DecodedFragmentStorageWord::Local(reference) = word.decode().ok()? else {
        return None;
    };
    let target = resolve_target(
        indexed_segments,
        start_lookup,
        objects,
        reference.segment().get(),
        reference.word_offset().get(),
        FragmentRootShape::Boxed,
    )?;
    (objects[target].shape == FragmentObjectShape::Tuple).then_some(target)
}

fn hamt_expected_count(
    segments: &[StructuralFragmentSegment],
    object: ObjectMetadata,
) -> Result<Option<usize>, StructuralFragmentSealRejection> {
    if object.map_allocation_role() != Some(FragmentMapAllocationRole::Head) {
        return Ok(None);
    }
    let segment = segments
        .get(object.segment_index)
        .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
    let header = match segment.words.get(object.start).copied().and_then(|word| {
        match word.decode().ok()? {
            DecodedFragmentStorageWord::Header(header) if header.kind() == ObjectKind::HamtMap => {
                Some(header)
            }
            _ => None,
        }
    }) {
        Some(header) => header,
        None => return Err(StructuralFragmentSealRejection::MalformedWord),
    };
    let payload_end = object
        .start
        .checked_add(1)
        .and_then(|start| start.checked_add(usize::try_from(header.payload_words()).ok()?))
        .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
    let payload = segment
        .words
        .get(object.start + 1..payload_end)
        .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
    if fragment_persistent_map_payload(payload, object.start).is_ok() {
        return Ok(None);
    }
    let expected = usize::try_from(
        payload
            .get(1)
            .ok_or(StructuralFragmentSealRejection::MalformedWord)?
            .scalar_payload_bits(),
    )
    .map_err(|_| StructuralFragmentSealRejection::CounterOverflow)?;
    Ok(Some(expected))
}

fn resolve_target(
    indexed_segments: &[IndexedSegment],
    start_lookup: &[usize],
    objects: &[ObjectMetadata],
    segment: u32,
    offset: u64,
    expected_shape: FragmentRootShape,
) -> Option<usize> {
    let segment_index = usize::try_from(segment.checked_sub(1)?).ok()?;
    let indexed_segment = indexed_segments.get(segment_index)?;
    let offset = usize::try_from(offset).ok()?;
    if offset >= indexed_segment.published_words {
        return None;
    }
    let lookup_index = indexed_segment.start_lookup_base.checked_add(offset)?;
    let object_index = *start_lookup.get(lookup_index)?;
    if object_index == EMPTY_INDEX
        || objects.get(object_index)?.shape.root_shape() != expected_shape
    {
        return None;
    }
    Some(object_index)
}

fn push_frame(
    object_index: usize,
    colors: &mut [ObjectColor],
    worklist: &mut Vec<WalkFrame>,
    report: &mut StructuralFragmentSealReport,
    temporary: &mut TemporaryUsage,
    fault: SealFault,
) -> Result<(), StructuralFragmentSealRejection> {
    #[cfg(not(test))]
    let _ = fault;
    #[cfg(test)]
    if fault == SealFault::WorklistAllocation && worklist.is_empty() {
        return Err(StructuralFragmentSealRejection::TemporaryAllocation);
    }
    reserve_one(worklist)?;
    temporary.worklist = requested_bytes::<WalkFrame>(worklist.capacity())?;
    temporary.observe(report)?;
    colors[object_index] = ObjectColor::Gray;
    worklist.push(WalkFrame {
        object_index,
        next_edge: 0,
    });
    add(&mut report.traversal_objects_entered, 1)?;
    add(&mut report.worklist_pushes, 1)?;
    report.worklist_peak_len = report.worklist_peak_len.max(usize_u64(worklist.len())?);
    report.worklist_capacity = usize_u64(worklist.capacity())?;
    report.worklist_requested_bytes = requested_bytes::<WalkFrame>(worklist.capacity())?;
    Ok(())
}

#[cfg(test)]
impl ExecutionWordProof {
    /// Append an actual native instance and its definition/order graph for
    /// ownership and malformed-storage unit controls.
    #[allow(
        clippy::too_many_arguments,
        reason = "fixture inputs mirror the actual native definition and destination graph"
    )]
    pub(in crate::execution_word) fn append_native_record_fixture(
        &self,
        segment: SegmentId,
        words: &mut Vec<FragmentStorageWord>,
        starts: &mut Vec<FragmentObjectStart>,
        module: u32,
        name: u32,
        exported: bool,
        fields: &[(u32, FragmentStorageWord)],
    ) -> usize {
        let start = words.len();
        let order = start + fields.len() + 2;
        let definition = order + fields.len() + 1;
        let boxed = |offset| {
            self.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(offset as u64).unwrap(),
            )
        };
        let object = |offset, shape| {
            self.fragment_object_start(WordOffset::new(offset as u64).unwrap(), shape)
        };
        let mut sorted: Vec<_> = (0..fields.len()).collect();
        sorted.sort_unstable_by_key(|index| (fields[*index].0, *index));
        let mut positions = vec![0; fields.len()];
        for (physical, original) in sorted.iter().copied().enumerate() {
            positions[original] = physical;
        }
        let atom = |index| atom_registry::resolve(index).unwrap().atom_index().atom();
        let hash = crate::execution_word::native_record_definition_hash(
            atom(module),
            atom(name),
            exported,
            fields.len(),
            fields.iter().map(|(index, _)| atom(*index)),
        )
        .unwrap();
        starts.push(object(start, FragmentObjectShape::NativeRecord));
        words.push(
            self.fragment_header(ObjectKind::NativeRecord, (fields.len() + 1) as u64)
                .unwrap(),
        );
        words.push(boxed(definition));
        words.extend(sorted.iter().map(|index| fields[*index].1));
        starts.push(object(order, FragmentObjectShape::Tuple));
        words.push(
            self.fragment_header(ObjectKind::Tuple, fields.len() as u64)
                .unwrap(),
        );
        words.extend(
            positions
                .into_iter()
                .map(|index| self.fragment_small(index as i64).unwrap()),
        );
        starts.push(object(definition, FragmentObjectShape::Tuple));
        words.extend([
            self.fragment_header(ObjectKind::Tuple, (fields.len() + 5) as u64)
                .unwrap(),
            boxed(order),
            self.fragment_small(i64::from(hash)).unwrap(),
            self.fragment_atom(module).unwrap(),
            self.fragment_atom(name).unwrap(),
            self.fragment_atom(
                atom_registry::intern(if exported { "true" } else { "false" }).index(),
            )
            .unwrap(),
        ]);
        words.extend(
            sorted
                .iter()
                .map(|index| self.fragment_atom(fields[*index].0).unwrap()),
        );
        start
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        ExecutionPrimaryTag, ExecutionWord, HEADER_KIND_SHIFT, ObjectStorageWord, TAG_BITS,
    };
    use super::*;

    use proptest::prelude::*;
    use std::sync::{Arc, Weak};

    fn sid(value: u32) -> SegmentId {
        SegmentId::new(value).unwrap()
    }

    fn offset(value: u64) -> WordOffset {
        WordOffset::new(value).unwrap()
    }

    fn count(value: usize) -> WordCount {
        WordCount::new(u64::try_from(value).unwrap()).unwrap()
    }

    fn object(
        proof: &ExecutionWordProof,
        start: usize,
        shape: FragmentObjectShape,
    ) -> FragmentObjectStart {
        proof.fragment_object_start(offset(u64::try_from(start).unwrap()), shape)
    }

    fn root(
        proof: &ExecutionWordProof,
        segment: u32,
        start: usize,
        shape: FragmentRootShape,
    ) -> FragmentRootLocation {
        proof.fragment_root_location(shape, sid(segment), offset(u64::try_from(start).unwrap()))
    }

    fn local(
        proof: &ExecutionWordProof,
        segment: u32,
        start: usize,
        shape: FragmentRootShape,
    ) -> FragmentStorageWord {
        proof.fragment_local(
            match shape {
                FragmentRootShape::Boxed => FragmentReferenceKind::Boxed,
                FragmentRootShape::Cons => FragmentReferenceKind::Cons,
            },
            sid(segment),
            offset(u64::try_from(start).unwrap()),
        )
    }

    fn segment(
        proof: &ExecutionWordProof,
        id: u32,
        words: Vec<FragmentStorageWord>,
        starts: Vec<FragmentObjectStart>,
        extra_capacity_words: usize,
    ) -> StructuralFragmentSegment {
        let mut allocated = Vec::with_capacity(words.len() + extra_capacity_words);
        allocated.extend(words);
        let published = count(allocated.len());
        proof.structural_fragment_segment(sid(id), published, allocated, starts)
    }

    fn candidate(
        proof: &ExecutionWordProof,
        segments: Vec<StructuralFragmentSegment>,
        roots: Vec<FragmentRootLocation>,
    ) -> FragmentStorageSealCandidate {
        proof.fragment_storage_seal_candidate(segments, roots)
    }

    fn registered_atom(name: &str) -> u32 {
        atom_registry::intern(name).index()
    }

    fn native_record_candidate(
        proof: &ExecutionWordProof,
        module: u32,
        name: u32,
        exported: bool,
        fields: &[(u32, FragmentStorageWord)],
    ) -> FragmentStorageSealCandidate {
        let mut words = Vec::new();
        let mut starts = Vec::new();
        proof.append_native_record_fixture(
            sid(1),
            &mut words,
            &mut starts,
            module,
            name,
            exported,
            fields,
        );
        candidate(
            proof,
            vec![segment(proof, 1, words, starts, 0)],
            vec![root(proof, 1, 0, FragmentRootShape::Boxed)],
        )
    }

    fn empty_tuple_candidate(
        proof: &ExecutionWordProof,
        extra_capacity_words: usize,
    ) -> FragmentStorageSealCandidate {
        let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = vec![object(proof, 0, FragmentObjectShape::Tuple)];
        candidate(
            proof,
            vec![segment(proof, 1, words, starts, extra_capacity_words)],
            vec![root(proof, 1, 0, FragmentRootShape::Boxed)],
        )
    }

    fn binary_candidate(
        proof: &ExecutionWordProof,
        kind: ObjectKind,
        shape: FragmentObjectShape,
        payload: &[u64],
    ) -> FragmentStorageSealCandidate {
        let mut words = vec![proof.fragment_header(kind, payload.len() as u64).unwrap()];
        words.extend(
            payload
                .iter()
                .copied()
                .map(|word| proof.fragment_bigint_limb(word)),
        );
        candidate(
            proof,
            vec![segment(proof, 1, words, vec![object(proof, 0, shape)], 0)],
            vec![root(proof, 1, 0, FragmentRootShape::Boxed)],
        )
    }

    fn resource_candidate(
        proof: &ExecutionWordProof,
        kind: ObjectKind,
        shape: FragmentObjectShape,
        payload: &[u64],
    ) -> FragmentStorageSealCandidate {
        binary_candidate(proof, kind, shape, payload)
    }

    fn valid_resource_candidate(
        proof: &ExecutionWordProof,
        lease_id: NonZeroU32,
    ) -> FragmentStorageSealCandidate {
        let words = vec![
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof.fragment_lease_id(lease_id).unwrap(),
        ];
        candidate(
            proof,
            vec![segment(
                proof,
                1,
                words,
                vec![object(proof, 0, FragmentObjectShape::Resource)],
                0,
            )],
            vec![root(proof, 1, 0, FragmentRootShape::Boxed)],
        )
    }

    fn valid_magic_candidate(
        proof: &ExecutionWordProof,
        lease_id: NonZeroU32,
    ) -> FragmentStorageSealCandidate {
        let words = vec![
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof.fragment_lease_id(lease_id).unwrap(),
        ];
        candidate(
            proof,
            vec![segment(
                proof,
                1,
                words,
                vec![object(proof, 0, FragmentObjectShape::MagicRef)],
                0,
            )],
            vec![root(proof, 1, 0, FragmentRootShape::Boxed)],
        )
    }

    #[test]
    fn resource_shell_pins_exact_id_word_locus_and_boundaries() {
        let proof = super::super::execution_word_proof();
        for raw_id in [1, MAX_EXECUTION_EXTERNAL_OWNER_SLOT] {
            let backing = valid_resource_candidate(&proof, NonZeroU32::new(raw_id).unwrap())
                .seal()
                .unwrap()
                .into_parts()
                .0
                .into_fragment_backing()
                .unwrap()
                .into_parts()
                .0;
            let root = backing
                .resolve_location(root(&proof, 1, 0, FragmentRootShape::Boxed))
                .unwrap();
            let projection = backing.resource_projection(root).unwrap();
            assert_eq!(projection.lease_id.get(), raw_id);
            assert_eq!(projection.lease_word_offset.get(), 1);
            assert!(matches!(
                backing.object_fields(root),
                Err(FragmentProjectionRejection::NotTermContainer)
            ));
        }

        for (kind, shape, payload) in [
            (
                ObjectKind::Resource,
                FragmentObjectShape::Resource,
                Vec::new(),
            ),
            (
                ObjectKind::Resource,
                FragmentObjectShape::Resource,
                vec![1, 2],
            ),
            (ObjectKind::Resource, FragmentObjectShape::Resource, vec![0]),
            (
                ObjectKind::Resource,
                FragmentObjectShape::Resource,
                vec![u64::from(MAX_EXECUTION_EXTERNAL_OWNER_SLOT) + 1],
            ),
            (ObjectKind::Binary, FragmentObjectShape::Resource, vec![1]),
            (ObjectKind::Resource, FragmentObjectShape::Binary, vec![1]),
        ] {
            assert_eq!(
                resource_candidate(&proof, kind, shape, &payload)
                    .seal()
                    .unwrap_err()
                    .reason(),
                StructuralFragmentSealRejection::MalformedWord
            );
        }
    }

    #[test]
    fn manifest_projection_order_skips_complete_tuple_cons_and_bigint_spans() {
        let proof = super::super::execution_word_proof();
        let lease = NonZeroU32::new(1).unwrap();
        let mut first_words = vec![proof.fragment_header(ObjectKind::Tuple, 1024).unwrap()];
        first_words.resize(1025, proof.fragment_nil());
        first_words.extend([
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof.fragment_lease_id(lease).unwrap(),
        ]);
        let second_words = vec![
            proof.fragment_nil(),
            proof.fragment_nil(),
            proof.fragment_header(ObjectKind::BigInt, 3).unwrap(),
            proof.fragment_bigint_sign(FragmentBigIntSign::Positive),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(1),
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof.fragment_lease_id(lease).unwrap(),
        ];
        let backing = candidate(
            &proof,
            vec![
                segment(
                    &proof,
                    1,
                    first_words,
                    vec![
                        object(&proof, 0, FragmentObjectShape::Tuple),
                        object(&proof, 1025, FragmentObjectShape::Resource),
                    ],
                    0,
                ),
                segment(
                    &proof,
                    2,
                    second_words,
                    vec![
                        object(&proof, 0, FragmentObjectShape::Cons),
                        object(&proof, 2, FragmentObjectShape::BigInt),
                        object(&proof, 6, FragmentObjectShape::MagicRef),
                    ],
                    0,
                ),
            ],
            vec![
                root(&proof, 1, 0, FragmentRootShape::Boxed),
                root(&proof, 1, 1025, FragmentRootShape::Boxed),
                root(&proof, 2, 0, FragmentRootShape::Cons),
                root(&proof, 2, 2, FragmentRootShape::Boxed),
                root(&proof, 2, 6, FragmentRootShape::Boxed),
            ],
        )
        .seal()
        .unwrap()
        .into_parts()
        .0
        .into_fragment_backing()
        .unwrap()
        .into_parts()
        .0;
        let mut visited = Vec::new();
        backing
            .visit_manifest_projections(|resolved, projection| {
                assert!(matches!(
                    projection,
                    FragmentManifestProjection::Resource(_) | FragmentManifestProjection::Magic(_)
                ));
                visited.push(resolved.root_location());
                Ok(())
            })
            .unwrap();
        assert_eq!(
            visited,
            [
                root(&proof, 1, 1025, FragmentRootShape::Boxed),
                root(&proof, 2, 6, FragmentRootShape::Boxed),
            ]
        );
        let mut calls = 0;
        assert_eq!(
            backing.visit_manifest_projections(|_, _| {
                calls += 1;
                Err(FragmentProjectionRejection::CoordinateOutsideBacking)
            }),
            Err(FragmentProjectionRejection::CoordinateOutsideBacking)
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn magic_shell_pins_exact_id_word_locus_and_boundaries() {
        let proof = super::super::execution_word_proof();
        for raw_id in [1, MAX_EXECUTION_EXTERNAL_OWNER_SLOT] {
            let backing = valid_magic_candidate(&proof, NonZeroU32::new(raw_id).unwrap())
                .seal()
                .unwrap()
                .into_parts()
                .0
                .into_fragment_backing()
                .unwrap()
                .into_parts()
                .0;
            let root = backing
                .resolve_location(root(&proof, 1, 0, FragmentRootShape::Boxed))
                .unwrap();
            let projection = backing.magic_projection(root).unwrap();
            assert_eq!(projection.lease_id.get(), raw_id);
            assert_eq!(projection.lease_word_offset.get(), 1);
            assert!(matches!(
                backing.object_fields(root),
                Err(FragmentProjectionRejection::NotTermContainer)
            ));
            assert!(matches!(
                backing.numeric_projection(root),
                Err(FragmentProjectionRejection::NotBoxedNumeric)
            ));
            let mut visited = Vec::new();
            backing
                .visit_manifest_projections(|resolved, projection| {
                    let FragmentManifestProjection::Magic(projection) = projection else {
                        panic!("MagicRef start must visit as Magic projection");
                    };
                    visited.push((resolved, projection.lease_id));
                    Ok(())
                })
                .unwrap();
            assert_eq!(visited.len(), 1);
            assert_eq!(visited[0].0, root);
            assert_eq!(visited[0].1.get(), raw_id);
        }

        for (kind, shape, payload) in [
            (
                ObjectKind::MagicRef,
                FragmentObjectShape::MagicRef,
                Vec::new(),
            ),
            (
                ObjectKind::MagicRef,
                FragmentObjectShape::MagicRef,
                vec![1, 2],
            ),
            (ObjectKind::MagicRef, FragmentObjectShape::MagicRef, vec![0]),
            (
                ObjectKind::MagicRef,
                FragmentObjectShape::MagicRef,
                vec![u64::from(MAX_EXECUTION_EXTERNAL_OWNER_SLOT) + 1],
            ),
            (ObjectKind::Resource, FragmentObjectShape::MagicRef, vec![1]),
            (ObjectKind::MagicRef, FragmentObjectShape::Resource, vec![1]),
        ] {
            assert_eq!(
                resource_candidate(&proof, kind, shape, &payload)
                    .seal()
                    .unwrap_err()
                    .reason(),
                StructuralFragmentSealRejection::MalformedWord
            );
        }
    }

    #[test]
    fn binary_modes_preserve_b5_tags_and_exact_shell_loci() {
        assert_eq!(BINARY_WINDOW_INLINE, 0x4249_4e41_5259_0001);
        assert_eq!(BINARY_WINDOW_LEASED, 0x4249_4e41_5259_0002);
        assert_eq!(BINARY_WINDOW_ALIAS, 0x4249_4e41_5259_0003);
        let proof = super::super::execution_word_proof();
        let inline = binary_candidate(
            &proof,
            ObjectKind::BitBinary,
            FragmentObjectShape::BitBinary,
            &[BINARY_WINDOW_INLINE, 1, 1_u64 << 63],
        )
        .seal()
        .unwrap()
        .into_parts()
        .0
        .into_fragment_backing()
        .unwrap()
        .into_parts()
        .0;
        let inline_root = inline
            .resolve_location(root(&proof, 1, 0, FragmentRootShape::Boxed))
            .unwrap();
        assert!(matches!(
            inline.binary_projection(inline_root).unwrap(),
            FragmentBinaryProjection::Inline {
                kind: ObjectKind::BitBinary,
                bit_len: 1,
                data
            } if data.len() == 1 && data[0].scalar_payload_bits() == 1_u64 << 63
        ));

        let leased = binary_candidate(
            &proof,
            ObjectKind::Binary,
            FragmentObjectShape::Binary,
            &[BINARY_WINDOW_LEASED, 520, 1, 1],
        )
        .seal()
        .unwrap()
        .into_parts()
        .0
        .into_fragment_backing()
        .unwrap()
        .into_parts()
        .0;
        let leased_root = leased
            .resolve_location(root(&proof, 1, 0, FragmentRootShape::Boxed))
            .unwrap();
        assert!(matches!(
            leased.binary_projection(leased_root).unwrap(),
            FragmentBinaryProjection::Leased {
                kind: ObjectKind::Binary,
                bit_len: 520,
                bit_start: 1,
                lease_id,
                lease_word_offset: 4,
            } if lease_id.get() == 1
        ));
    }

    #[test]
    fn binary_alias_mode_requires_one_direct_leased_carrier_edge() {
        let proof = super::super::execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let leased_words = || {
            vec![
                proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
                proof.fragment_bigint_limb(520),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(1),
            ]
        };
        let alias_words = |target_kind, target_segment, target_offset| {
            vec![
                proof.fragment_header(ObjectKind::BitBinary, 4).unwrap(),
                proof.fragment_bigint_limb(BINARY_WINDOW_ALIAS),
                proof.fragment_bigint_limb(701),
                proof.fragment_bigint_limb(3),
                proof.fragment_local(target_kind, target_segment, target_offset),
            ]
        };

        let mut words = leased_words();
        words.extend(alias_words(
            FragmentReferenceKind::Boxed,
            segment_id,
            WordOffset::new(0).unwrap(),
        ));
        let valid = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                words,
                vec![
                    object(&proof, 0, FragmentObjectShape::Binary),
                    object(&proof, 5, FragmentObjectShape::BitBinary),
                ],
                0,
            )],
            vec![root(&proof, 1, 5, FragmentRootShape::Boxed)],
        )
        .seal()
        .unwrap()
        .into_parts()
        .0
        .into_fragment_backing()
        .unwrap()
        .into_parts()
        .0;
        let alias_root = valid
            .resolve_location(root(&proof, 1, 5, FragmentRootShape::Boxed))
            .unwrap();
        assert!(matches!(
            valid.binary_projection(alias_root).unwrap(),
            FragmentBinaryProjection::Alias {
                kind: ObjectKind::BitBinary,
                bit_len: 701,
                bit_start: 3,
                carrier,
            } if carrier.segment() == segment_id
                && carrier.word_offset() == WordOffset::new(0).unwrap()
                && carrier.kind() == FragmentReferenceKind::Boxed
        ));

        let mut inline_target = vec![
            proof.fragment_header(ObjectKind::Binary, 3).unwrap(),
            proof.fragment_bigint_limb(BINARY_WINDOW_INLINE),
            proof.fragment_bigint_limb(8),
            proof.fragment_bigint_limb(0xa5_u64 << 56),
        ];
        inline_target.extend(alias_words(
            FragmentReferenceKind::Boxed,
            segment_id,
            WordOffset::new(0).unwrap(),
        ));
        assert_rejection(
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    inline_target,
                    vec![
                        object(&proof, 0, FragmentObjectShape::Binary),
                        object(&proof, 4, FragmentObjectShape::BitBinary),
                    ],
                    0,
                )],
                vec![root(&proof, 1, 4, FragmentRootShape::Boxed)],
            ),
            StructuralFragmentSealRejection::MalformedWord,
        );

        for (target_kind, target_segment, target_offset, expected) in [
            (
                FragmentReferenceKind::Cons,
                segment_id,
                WordOffset::new(0).unwrap(),
                StructuralFragmentSealRejection::MalformedWord,
            ),
            (
                FragmentReferenceKind::Boxed,
                SegmentId::new(2).unwrap(),
                WordOffset::new(0).unwrap(),
                StructuralFragmentSealRejection::EdgeTarget,
            ),
            (
                FragmentReferenceKind::Boxed,
                segment_id,
                WordOffset::new(1).unwrap(),
                StructuralFragmentSealRejection::EdgeTarget,
            ),
        ] {
            let mut malformed = leased_words();
            malformed.extend(alias_words(target_kind, target_segment, target_offset));
            assert_rejection(
                candidate(
                    &proof,
                    vec![segment(
                        &proof,
                        1,
                        malformed,
                        vec![
                            object(&proof, 0, FragmentObjectShape::Binary),
                            object(&proof, 5, FragmentObjectShape::BitBinary),
                        ],
                        0,
                    )],
                    vec![root(&proof, 1, 5, FragmentRootShape::Boxed)],
                ),
                expected,
            );
        }

        let mut wrong_shape = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        wrong_shape.extend(alias_words(
            FragmentReferenceKind::Boxed,
            segment_id,
            WordOffset::new(0).unwrap(),
        ));
        assert_rejection(
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    wrong_shape,
                    vec![
                        object(&proof, 0, FragmentObjectShape::Tuple),
                        object(&proof, 1, FragmentObjectShape::BitBinary),
                    ],
                    0,
                )],
                vec![root(&proof, 1, 1, FragmentRootShape::Boxed)],
            ),
            StructuralFragmentSealRejection::MalformedWord,
        );

        let mut alias_chain = alias_words(
            FragmentReferenceKind::Boxed,
            segment_id,
            WordOffset::new(5).unwrap(),
        );
        alias_chain.extend(alias_words(
            FragmentReferenceKind::Boxed,
            segment_id,
            WordOffset::new(0).unwrap(),
        ));
        assert_rejection(
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    alias_chain,
                    vec![
                        object(&proof, 0, FragmentObjectShape::BitBinary),
                        object(&proof, 5, FragmentObjectShape::BitBinary),
                    ],
                    0,
                )],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            ),
            StructuralFragmentSealRejection::MalformedWord,
        );
    }

    #[test]
    fn binary_shells_reject_padding_family_extent_and_lease_id_errors() {
        let proof = super::super::execution_word_proof();
        for (kind, shape, payload) in [
            (
                ObjectKind::BitBinary,
                FragmentObjectShape::BitBinary,
                vec![BINARY_WINDOW_INLINE, 1, 1],
            ),
            (
                ObjectKind::Binary,
                FragmentObjectShape::Binary,
                vec![BINARY_WINDOW_INLINE, 1, 1_u64 << 63],
            ),
            (
                ObjectKind::Binary,
                FragmentObjectShape::Binary,
                vec![BINARY_WINDOW_LEASED, 520, 0, 0],
            ),
            (
                ObjectKind::Binary,
                FragmentObjectShape::Binary,
                vec![
                    BINARY_WINDOW_LEASED,
                    520,
                    0,
                    u64::from(MAX_EXECUTION_EXTERNAL_OWNER_SLOT) + 1,
                ],
            ),
            (
                ObjectKind::Binary,
                FragmentObjectShape::Binary,
                vec![BINARY_WINDOW_INLINE, 520],
            ),
            (
                ObjectKind::Binary,
                FragmentObjectShape::Binary,
                vec![BINARY_WINDOW_INLINE, 64],
            ),
            (
                ObjectKind::Binary,
                FragmentObjectShape::Binary,
                vec![0xdead_beef, 520, 0, 1],
            ),
            (
                ObjectKind::BitBinary,
                FragmentObjectShape::BitBinary,
                vec![BINARY_WINDOW_LEASED, 520, 0, 1],
            ),
        ] {
            assert_rejection(
                binary_candidate(&proof, kind, shape, &payload),
                StructuralFragmentSealRejection::MalformedWord,
            );
        }

        binary_candidate(
            &proof,
            ObjectKind::Binary,
            FragmentObjectShape::Binary,
            &[
                BINARY_WINDOW_LEASED,
                520,
                0,
                u64::from(MAX_EXECUTION_EXTERNAL_OWNER_SLOT),
            ],
        )
        .seal()
        .expect("the exact 28-bit manifest ID ceiling is admitted");
    }

    fn with_drop_probe(
        mut candidate: FragmentStorageSealCandidate,
    ) -> (FragmentStorageSealCandidate, Weak<()>) {
        let probe = Arc::new(());
        let weak = Arc::downgrade(&probe);
        candidate.drop_probe = Some(probe);
        (candidate, weak)
    }

    fn assert_rejection(
        candidate: FragmentStorageSealCandidate,
        expected: StructuralFragmentSealRejection,
    ) -> StructuralFragmentSealError {
        assert_rejection_case(candidate, expected, "")
    }

    fn assert_rejection_case(
        candidate: FragmentStorageSealCandidate,
        expected: StructuralFragmentSealRejection,
        case: &str,
    ) -> StructuralFragmentSealError {
        let (candidate, weak) = with_drop_probe(candidate);
        let error = candidate.seal().unwrap_err();
        assert_eq!(error.reason(), expected, "{case}");
        assert_eq!(error.report().seal_attempts, 1);
        assert_eq!(error.report().seal_successes, 0);
        assert_eq!(error.report().seal_rejections, 1);
        assert_eq!(
            error.report().seal_attempts,
            error.report().seal_successes + error.report().seal_rejections
        );
        assert_eq!(error.report().rejection_count(expected), 1);
        assert_eq!(error.report().candidates_consumed_by_rejection, 1);
        assert_eq!(error.report().structural_cleanup_attempts, 1);
        assert_eq!(error.report().structural_cleanup_successes, 1);
        assert_eq!(error.report().duplicate_structural_cleanup, 0);
        assert_eq!(error.report().payload_words_copied, 0);
        assert_eq!(error.report().references_swizzled, 0);
        assert!(weak.upgrade().is_none());
        error
    }

    #[test]
    fn packed_roots_and_successful_proofs_have_the_selected_auto_traits() {
        fn assert_inert_root<T: Copy + Send + Sync>() {}
        fn assert_inert_proof<T: Send + Sync>() {}

        assert_inert_root::<FragmentRootLocation>();
        assert_inert_proof::<ValidatedFragmentStorageProof>();
        assert_eq!(size_of::<FragmentRootLocation>(), 8);
        assert_eq!(align_of::<FragmentRootLocation>(), 8);
        // Retained segment bytes follow the allocator-bearing element layout.
        // The requested-byte conservation tests below cover its exact extent.
        assert_eq!(size_of::<StructuralFragmentSealReport>(), 592);
        assert!(
            size_of::<ValidatedFragmentStorageProof>() < size_of::<StructuralFragmentSealReport>()
        );
        assert!(!core::mem::needs_drop::<FragmentRootLocation>());
    }

    #[test]
    fn fragment_storage_consumes_proof_and_resolves_multiple_exact_roots() {
        fn assert_immutable_backing<T: Send + Sync>() {}

        assert_immutable_backing::<FragmentBackingV1>();
        assert_eq!(COMPACT_SEGMENT_LIMIT, 512);
        assert_eq!(COMPACT_SEGMENT_WORDS, 1_u64 << 24);

        let proof = super::super::execution_word_proof();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
            proof.fragment_nil(),
            proof.fragment_nil(),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::Tuple),
            object(&proof, 1, FragmentObjectShape::Cons),
        ];
        let success = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![
                root(&proof, 1, 0, FragmentRootShape::Boxed),
                root(&proof, 1, 1, FragmentRootShape::Cons),
            ],
        )
        .seal()
        .unwrap();
        assert_eq!(success.report().payload_words_copied, 0);
        assert_eq!(success.report().references_swizzled, 0);
        let (storage_proof, _report) = success.into_parts();
        let expected_bytes = storage_proof.retained_requested_bytes().unwrap();
        let expected_allocations = storage_proof.retained_requested_allocations().unwrap();
        assert_eq!(expected_allocations, 4);
        let backing_parts = storage_proof.into_fragment_backing().unwrap();
        assert_eq!(
            backing_parts.retained_requested_bytes().unwrap(),
            expected_bytes
        );
        assert_eq!(
            backing_parts.retained_requested_allocations().unwrap(),
            expected_allocations
        );
        let (backing, roots) = backing_parts.into_parts();
        assert_eq!(roots.count(), NonZeroU32::new(2).unwrap());

        let boxed = backing
            .resolve_location(roots.location(NonZeroU32::new(1).unwrap()).unwrap())
            .unwrap();
        assert_eq!(boxed.compact_coordinate().unwrap(), 0);
        assert_eq!(boxed.shape(), FragmentObjectShape::Tuple);
        let cons = backing
            .resolve_location(roots.location(NonZeroU32::new(2).unwrap()).unwrap())
            .unwrap();
        assert_eq!(cons.compact_coordinate().unwrap(), 1);
        assert_eq!(cons.shape(), FragmentObjectShape::Cons);
    }

    #[test]
    fn boxed_numeric_scanners_preserve_exact_payloads_in_one_mixed_dag() {
        let proof = super::super::execution_word_proof();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
            local(&proof, 1, 3, FragmentRootShape::Boxed),
            local(&proof, 1, 5, FragmentRootShape::Boxed),
            proof.fragment_header(ObjectKind::Float, 1).unwrap(),
            proof.fragment_float_payload(-0.0).unwrap(),
            proof.fragment_header(ObjectKind::BigInt, 3).unwrap(),
            proof.fragment_bigint_sign(FragmentBigIntSign::Positive),
            proof.fragment_bigint_limb(5),
            proof.fragment_bigint_limb(1),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::Tuple),
            object(&proof, 3, FragmentObjectShape::Float),
            object(&proof, 5, FragmentObjectShape::BigInt),
        ];
        let success = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![
                root(&proof, 1, 0, FragmentRootShape::Boxed),
                root(&proof, 1, 3, FragmentRootShape::Boxed),
                root(&proof, 1, 5, FragmentRootShape::Boxed),
            ],
        )
        .seal()
        .unwrap();
        assert_eq!(success.report().objects_indexed, 3);
        assert_eq!(success.report().layout_edges_examined, 2);
        assert_eq!(success.report().local_edges_validated, 2);
        assert_eq!(success.report().payload_words_copied, 0);
        assert_eq!(success.report().references_swizzled, 0);

        let (backing, roots) = success
            .into_parts()
            .0
            .into_fragment_backing()
            .unwrap()
            .into_parts();
        let float = backing
            .resolve_location(roots.location(NonZeroU32::new(2).unwrap()).unwrap())
            .unwrap();
        assert_eq!(float.shape(), FragmentObjectShape::Float);
        match backing.numeric_projection(float).unwrap() {
            FragmentNumericProjection::FloatBits(bits) => {
                assert_eq!(bits, (-0.0_f64).to_bits());
            }
            FragmentNumericProjection::BigInt { .. } => panic!("expected exact float bits"),
        }

        let bigint = backing
            .resolve_location(roots.location(NonZeroU32::new(3).unwrap()).unwrap())
            .unwrap();
        assert_eq!(bigint.shape(), FragmentObjectShape::BigInt);
        match backing.numeric_projection(bigint).unwrap() {
            FragmentNumericProjection::BigInt { sign, limbs } => {
                assert_eq!(sign, FragmentBigIntSign::Positive);
                assert_eq!(limbs.len(), 2);
                assert_eq!(limbs.get(0), Some(5));
                assert_eq!(limbs.get(1), Some(1));
            }
            FragmentNumericProjection::FloatBits(_) => panic!("expected exact bignum limbs"),
        }
    }

    #[test]
    fn native_record_scanner_preserves_public_order_and_traces_definition() {
        let proof = super::super::execution_word_proof();
        let module = registered_atom("fragment_native_record_module");
        let name = registered_atom("fragment_native_record_name");
        let field = registered_atom("fragment_native_record_field");
        let value_atom = registered_atom("fragment_native_record_value");
        let success = native_record_candidate(
            &proof,
            module,
            name,
            true,
            &[
                (field, proof.fragment_small(41).unwrap()),
                (field, proof.fragment_atom(value_atom).unwrap()),
            ],
        )
        .seal()
        .unwrap();
        assert_eq!(success.report().layout_edges_examined, 2);
        assert_eq!(success.report().fields_decoded, 12);
        let (backing, roots) = success
            .into_parts()
            .0
            .into_fragment_backing()
            .unwrap()
            .into_parts();
        let root = backing
            .resolve_location(roots.location(NonZeroU32::MIN).unwrap())
            .unwrap();
        assert_eq!(root.shape(), FragmentObjectShape::NativeRecord);
        assert_eq!(
            backing.object_fields(root),
            Err(FragmentProjectionRejection::NotTermContainer)
        );
        let projection = backing.native_record_projection(root).unwrap();
        assert_eq!(projection.module.index(), module);
        assert_eq!(projection.name.index(), name);
        assert!(projection.is_exported);
        assert_eq!(projection.field_count(), 2);
        assert_eq!(projection.field_name(0).unwrap().index(), field);
        assert_eq!(projection.field_name(1).unwrap().index(), field);
        assert_eq!(projection.values.len(), 2);
        assert_eq!(
            projection.value(0).unwrap().decode().unwrap(),
            DecodedFragmentStorageWord::Small(41)
        );
        assert_eq!(
            projection.value(1).unwrap().decode().unwrap(),
            DecodedFragmentStorageWord::Atom(value_atom)
        );
    }

    #[test]
    fn native_record_scanner_validates_large_permutations_and_boundary_ordinals() {
        const COUNT: usize = 8192;
        let proof = super::super::execution_word_proof();
        let module = registered_atom("native_permutation_module");
        let name = registered_atom("native_permutation_name");
        let field = registered_atom("native_permutation_field");
        let fields = vec![(field, proof.fragment_nil()); COUNT];
        let make = || {
            let mut candidate = native_record_candidate(&proof, module, name, false, &fields);
            for index in 0..COUNT {
                candidate.segments[0].words[COUNT + 3 + index] =
                    proof.fragment_small((COUNT - 1 - index) as i64).unwrap();
            }
            candidate
        };
        let mut session = make().start_seal();
        let mut permutation_steps = 0;
        loop {
            let cursor = session.cursor.as_ref().unwrap();
            let initialized = cursor.native_seen.len();
            let qualified = cursor.native.as_ref().map_or(0, |record| record.next);
            let had_native = cursor.native.is_some();
            let step = session.advance(17);
            assert!(step.work_performed > 0 && step.work_performed <= 17);
            match step.result.unwrap() {
                FragmentStorageSealProgress::Pending => {
                    let cursor = session.cursor.as_ref().unwrap();
                    assert!(cursor.native_seen.len().saturating_sub(initialized) <= 17);
                    if let Some(record) = &cursor.native {
                        assert!(record.next.saturating_sub(qualified) <= 17);
                        permutation_steps = permutation_steps.max(record.next);
                    } else if had_native {
                        assert!(COUNT - qualified <= 17);
                        permutation_steps = COUNT;
                    }
                }
                FragmentStorageSealProgress::Ready => {
                    session.take_ready();
                    break;
                }
            }
        }
        assert_eq!(permutation_steps, COUNT);
        // The final slot normally contains zero; duplicate one, upper bound,
        // and negative ordinals must all reject without publishing a fragment.
        for ordinal in [1, COUNT as i64, -1] {
            let mut malformed = make();
            malformed.segments[0].words[2 * COUNT + 2] = proof.fragment_small(ordinal).unwrap();
            assert_rejection(malformed, StructuralFragmentSealRejection::MalformedWord);
        }
    }

    #[test]
    fn native_record_scanner_rejects_malformed_metadata_before_publication() {
        let proof = super::super::execution_word_proof();
        let module = registered_atom("fragment_native_record_malformed_module");
        let name = registered_atom("fragment_native_record_malformed_name");
        let field = registered_atom("fragment_native_record_malformed_field");
        let invalid_flag = registered_atom("invalid_record_export_flag");
        for (index, word) in [
            (1, proof.fragment_nil()),
            (6, proof.fragment_nil()),
            (7, proof.fragment_small(-1).unwrap()),
            (8, proof.fragment_small(1).unwrap()),
            (9, proof.fragment_nil()),
            (10, proof.fragment_atom(invalid_flag).unwrap()),
            (11, proof.fragment_small(7).unwrap()),
            (4, proof.fragment_small(1).unwrap()),
        ] {
            let mut malformed = native_record_candidate(
                &proof,
                module,
                name,
                false,
                &[(field, proof.fragment_nil())],
            );
            malformed.segments[0].words[index] = word;
            assert_rejection(malformed, StructuralFragmentSealRejection::MalformedWord);
        }
    }

    #[test]
    fn flat_map_seal_preserves_shared_key_tuple_and_rejects_malformed_shape() {
        let proof = super::super::execution_word_proof();
        let keys = [2_i64, 1].map(|value| proof.fragment_small(value).unwrap());
        let values = [20_i64, 10].map(|value| proof.fragment_small(value).unwrap());
        let segment_id = SegmentId::new(1).unwrap();
        let success = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
                    keys[0],
                    keys[1],
                    proof.fragment_header(ObjectKind::FlatMap, 4).unwrap(),
                    FragmentStorageWord::from_region_set_scalar(2),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment_id,
                        WordOffset::new(0).unwrap(),
                    ),
                    values[0],
                    values[1],
                ],
                vec![
                    object(&proof, 0, FragmentObjectShape::Tuple),
                    object(&proof, 3, FragmentObjectShape::FlatMap),
                ],
                0,
            )],
            vec![root(&proof, 1, 3, FragmentRootShape::Boxed)],
        )
        .seal()
        .unwrap();
        assert_eq!(success.report().objects_indexed, 2);
        assert_eq!(success.report().fields_decoded, 5);
        let (storage, _) = success.into_parts();
        let parts = storage.into_fragment_backing().unwrap();
        let (backing, roots) = parts.into_parts();
        let resolved = backing
            .resolve_location(roots.location(NonZeroU32::new(1).unwrap()).unwrap())
            .unwrap();
        let projection = backing.structural_map_projection(resolved).unwrap();
        assert_eq!(projection.pair_count(), 2);
        assert_eq!(projection.pair(0), Some((keys[0], values[0])));
        assert_eq!(projection.pair(1), Some((keys[1], values[1])));

        let malformed = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![
                    proof.fragment_header(ObjectKind::FlatMap, 3).unwrap(),
                    FragmentStorageWord::from_region_set_scalar(1),
                    proof.fragment_small(10).unwrap(),
                    proof.fragment_small(2).unwrap(),
                ],
                vec![object(&proof, 0, FragmentObjectShape::FlatMap)],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );
        assert_rejection(malformed, StructuralFragmentSealRejection::MalformedWord);

        let mismatched = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
                    proof.fragment_small(1).unwrap(),
                    proof.fragment_small(10).unwrap(),
                ],
                vec![object(&proof, 0, FragmentObjectShape::FlatMap)],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );
        assert_rejection(
            mismatched,
            StructuralFragmentSealRejection::UnsupportedObjectKind,
        );
    }

    #[test]
    fn legacy_alternating_hamt_payload_is_rejected() {
        let proof = super::super::execution_word_proof();
        let fields = [2_i64, 20, 1, 10].map(|value| proof.fragment_small(value).unwrap());
        let legacy = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                std::iter::once(proof.fragment_header(ObjectKind::HamtMap, 4).unwrap())
                    .chain(fields)
                    .collect(),
                vec![object(&proof, 0, FragmentObjectShape::HamtMap)],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );
        assert_rejection(legacy, StructuralFragmentSealRejection::MalformedWord);

        let odd = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![
                    proof.fragment_header(ObjectKind::HamtMap, 3).unwrap(),
                    proof.fragment_small(1).unwrap(),
                    proof.fragment_small(10).unwrap(),
                    proof.fragment_small(2).unwrap(),
                ],
                vec![object(&proof, 0, FragmentObjectShape::HamtMap)],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );
        assert_rejection(odd, StructuralFragmentSealRejection::MalformedWord);

        for (kind, shape, expected) in [
            (
                ObjectKind::FlatMap,
                FragmentObjectShape::HamtMap,
                StructuralFragmentSealRejection::MalformedWord,
            ),
            (
                ObjectKind::HamtMap,
                FragmentObjectShape::FlatMap,
                StructuralFragmentSealRejection::UnsupportedObjectKind,
            ),
        ] {
            let (words, starts) = match kind {
                ObjectKind::FlatMap => (
                    vec![
                        proof.fragment_header(ObjectKind::FlatMap, 2).unwrap(),
                        FragmentStorageWord::from_region_set_scalar(0),
                        proof.fragment_empty_tuple(),
                    ],
                    vec![object(&proof, 0, shape)],
                ),
                ObjectKind::HamtMap => (
                    vec![
                        proof.fragment_header(ObjectKind::HamtMap, 3).unwrap(),
                        proof.fragment_small(1).unwrap(),
                        proof.fragment_small(1).unwrap(),
                        local(&proof, 1, 4, FragmentRootShape::Cons),
                        proof.fragment_small(10).unwrap(),
                        proof.fragment_small(20).unwrap(),
                    ],
                    vec![
                        object(&proof, 0, shape),
                        FragmentObjectStart::private_map_allocation(
                            offset(4),
                            FragmentObjectShape::Cons,
                        ),
                    ],
                ),
                _ => unreachable!(),
            };
            let mismatched = candidate(
                &proof,
                vec![segment(&proof, 1, words, starts, 0)],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            );
            assert_rejection_case(
                mismatched,
                expected,
                &format!("header kind {kind:?}, declared shape {shape:?}"),
            );
        }
    }

    #[test]
    fn typed_hamt_projection_walks_bitmap_children_and_private_leaves() {
        let proof = super::super::execution_word_proof();
        let words = vec![
            proof.fragment_header(ObjectKind::HamtMap, 4).unwrap(),
            FragmentStorageWord::from_region_set_scalar(3),
            FragmentStorageWord::from_region_set_scalar(2),
            local(&proof, 1, 5, FragmentRootShape::Boxed),
            local(&proof, 1, 10, FragmentRootShape::Cons),
            proof.fragment_header(ObjectKind::HamtMap, 2).unwrap(),
            FragmentStorageWord::from_region_set_scalar(1),
            local(&proof, 1, 8, FragmentRootShape::Cons),
            proof.fragment_small(11).unwrap(),
            proof.fragment_small(111).unwrap(),
            proof.fragment_small(22).unwrap(),
            proof.fragment_small(222).unwrap(),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::HamtMap),
            FragmentObjectStart::private_map_allocation(offset(5), FragmentObjectShape::HamtMap),
            FragmentObjectStart::private_map_allocation(offset(8), FragmentObjectShape::Cons),
            FragmentObjectStart::private_map_allocation(offset(10), FragmentObjectShape::Cons),
        ];
        let sealed = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        )
        .seal()
        .expect("typed HAMT nodes have exact checked roles");
        let (backing, roots) = sealed
            .into_parts()
            .0
            .into_fragment_backing()
            .unwrap()
            .into_parts();
        let root = backing
            .resolve_location(roots.location(NonZeroU32::MIN).unwrap())
            .unwrap();
        let head_links = backing.object_fields(root).unwrap();
        assert_eq!(head_links.len(), 2);
        let DecodedFragmentStorageWord::Local(bitmap_reference) = head_links[0].decode().unwrap()
        else {
            panic!("the HAMT head must retain a bitmap link");
        };
        let bitmap = backing.resolve_reference(bitmap_reference).unwrap();
        assert_eq!(backing.object_fields(bitmap).unwrap().len(), 1);
        let projection = backing.structural_map_projection(root).unwrap();
        assert_eq!(projection.pair_count(), 2);
        assert_eq!(
            projection.pair(0),
            Some((
                proof.fragment_small(11).unwrap(),
                proof.fragment_small(111).unwrap()
            ))
        );
        assert_eq!(
            projection.pair(1),
            Some((
                proof.fragment_small(22).unwrap(),
                proof.fragment_small(222).unwrap()
            ))
        );
        assert_eq!(projection.pair(2), None);
        let mut cursor = projection.cursor().unwrap();
        assert_eq!(cursor.pair_count(), 2);
        assert_eq!(cursor.next_pair(&backing).unwrap(), projection.pair(0));
        assert_eq!(cursor.next_pair(&backing).unwrap(), projection.pair(1));
        assert_eq!(cursor.next_pair(&backing).unwrap(), None);
    }

    #[test]
    fn typed_hamt_node_projection_preserves_odd_collision_count() {
        let proof = super::super::execution_word_proof();
        let words = vec![
            proof.fragment_header(ObjectKind::HamtMap, 3).unwrap(),
            FragmentStorageWord::from_region_set_scalar(1),
            FragmentStorageWord::from_region_set_scalar(3),
            local(&proof, 1, 4, FragmentRootShape::Boxed),
            proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
            local(&proof, 1, 8, FragmentRootShape::Cons),
            local(&proof, 1, 10, FragmentRootShape::Cons),
            local(&proof, 1, 12, FragmentRootShape::Cons),
            proof.fragment_small(1).unwrap(),
            proof.fragment_small(11).unwrap(),
            proof.fragment_small(2).unwrap(),
            proof.fragment_small(22).unwrap(),
            proof.fragment_small(3).unwrap(),
            proof.fragment_small(33).unwrap(),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::HamtMap),
            FragmentObjectStart::private_map_allocation(offset(4), FragmentObjectShape::Tuple),
            FragmentObjectStart::private_map_allocation(offset(8), FragmentObjectShape::Cons),
            FragmentObjectStart::private_map_allocation(offset(10), FragmentObjectShape::Cons),
            FragmentObjectStart::private_map_allocation(offset(12), FragmentObjectShape::Cons),
        ];
        let sealed = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        )
        .seal()
        .expect("three collision leaves have a valid typed count");
        let (backing, roots) = sealed
            .into_parts()
            .0
            .into_fragment_backing()
            .unwrap()
            .into_parts();
        let root = backing
            .resolve_location(roots.location(NonZeroU32::MIN).unwrap())
            .unwrap();
        let head = backing.structural_hamt_node(root).unwrap();
        assert_eq!(
            head.kind,
            FragmentStructuralHamtNodeKind::Head {
                bitmap: 1,
                map_size: 3,
            }
        );
        assert_eq!(head.children.len(), 1);
        let collision_root = backing.structural_hamt_child(root, 0).unwrap().unwrap();
        let collision = backing.structural_hamt_node(collision_root).unwrap();
        assert_eq!(
            collision.kind,
            FragmentStructuralHamtNodeKind::Collision { pair_count: 3 }
        );
        assert_eq!(collision.children.len(), 3);
        for index in 0..3 {
            assert!(
                backing
                    .structural_hamt_child(collision_root, index)
                    .unwrap()
                    .is_some()
            );
        }
        let leaf_root = backing
            .structural_hamt_child(collision_root, 0)
            .unwrap()
            .unwrap();
        let leaf = backing.structural_hamt_node(leaf_root).unwrap();
        assert_eq!(leaf.kind, FragmentStructuralHamtNodeKind::Leaf);
        assert_eq!(leaf.children.len(), 2);
        assert!(
            backing
                .structural_hamt_child(leaf_root, 0)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn fun_carrier_seals_local_metadata_and_ordered_environment() {
        let proof = super::super::execution_word_proof();
        let module = registered_atom("fragment_fun_module");
        let function = registered_atom("fragment_fun_function");
        let words = vec![
            proof.fragment_header(ObjectKind::Fun, 16).unwrap(),
            proof.fragment_bigint_limb(0),
            proof.fragment_atom(module).unwrap(),
            proof.fragment_atom(function).unwrap(),
            proof.fragment_bigint_limb(2),
            proof.fragment_bigint_limb(17),
            proof.fragment_bigint_limb(3),
            proof.fragment_bigint_limb(u64::from((-8_i32) as u32)),
            proof.fragment_bigint_limb(91),
            proof.fragment_bigint_limb(1),
            proof.fragment_bigint_limb(0x0706_0504_0302_0100),
            proof.fragment_bigint_limb(0x0f0e_0d0c_0b0a_0908),
            proof.fragment_bigint_limb(1),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(0),
            proof.fragment_small(41).unwrap(),
            proof.fragment_atom(module).unwrap(),
        ];
        let success = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                words,
                vec![object(&proof, 0, FragmentObjectShape::Fun)],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        )
        .seal()
        .expect("a value-only local Fun carrier with an ordered environment must seal");
        assert_eq!(success.report().objects_indexed, 1);
        assert_eq!(success.report().fields_decoded, 2);
        let (backing, roots) = success
            .into_parts()
            .0
            .into_fragment_backing()
            .unwrap()
            .into_parts();
        let root = backing
            .resolve_location(roots.location(NonZeroU32::MIN).unwrap())
            .unwrap();
        let fun = backing.fun_projection(root).unwrap();
        assert_eq!(fun.carrier.kind(), FunKind::Local);
        assert_eq!(fun.module.index(), module);
        assert_eq!(fun.function.index(), function);
        assert_eq!(fun.arity, 2);
        assert_eq!(fun.fun_label, 17);
        assert_eq!(fun.index, 3);
        assert_eq!(fun.old_index, -8);
        assert_eq!(fun.old_uniq, 91);
        assert_eq!(
            fun.new_uniq,
            Some(core::array::from_fn(|index| index as u8))
        );
        assert_eq!(
            fun.creator,
            Some(ValidatedLocalIdentityPayload::Pid { id: 0, serial: 0 })
        );
        assert_eq!(fun.env.len(), 2);
        assert_eq!(
            fun.env[0].decode().unwrap(),
            DecodedFragmentStorageWord::Small(41)
        );
        assert_eq!(
            fun.env[1].decode().unwrap(),
            DecodedFragmentStorageWord::Atom(module)
        );
    }

    #[test]
    #[allow(
        clippy::result_large_err,
        reason = "the fixture closure exercises exact typed seal failures without boxing"
    )]
    fn fun_carrier_enforces_local_width_creator_and_external_canonicality() {
        let proof = super::super::execution_word_proof();
        let module = registered_atom("fragment_fun_boundary_module");
        let function = registered_atom("fragment_fun_boundary_function");
        let fun_words = |kind: u64,
                         arity: u32,
                         fun_label: u32,
                         index: u32,
                         old_index: i32,
                         old_uniq: u32,
                         new_uniq: bool,
                         creator: Option<(u32, u32)>,
                         env_len: usize| {
            let mut words = vec![
                proof
                    .fragment_header(
                        ObjectKind::Fun,
                        u64::try_from(FRAGMENT_FUN_METADATA_WORDS + env_len).unwrap(),
                    )
                    .unwrap(),
                proof.fragment_bigint_limb(kind),
                proof.fragment_atom(module).unwrap(),
                proof.fragment_atom(function).unwrap(),
                proof.fragment_bigint_limb(u64::from(arity)),
                proof.fragment_bigint_limb(u64::from(fun_label)),
                proof.fragment_bigint_limb(u64::from(index)),
                proof.fragment_bigint_limb(u64::from(old_index as u32)),
                proof.fragment_bigint_limb(u64::from(old_uniq)),
                proof.fragment_bigint_limb(u64::from(new_uniq)),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(u64::from(creator.is_some())),
                proof.fragment_bigint_limb(u64::from(creator.unwrap_or((0, 0)).0)),
                proof.fragment_bigint_limb(u64::from(creator.unwrap_or((0, 0)).1)),
            ];
            words.extend(
                (0..env_len)
                    .map(|index| proof.fragment_small(i64::try_from(index).unwrap()).unwrap()),
            );
            words
        };
        let seal = |words| {
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    words,
                    vec![object(&proof, 0, FragmentObjectShape::Fun)],
                    0,
                )],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            )
            .seal()
        };

        assert!(seal(fun_words(0, 255, 1, 1, -1, 1, false, Some((0, 0)), 255)).is_ok());
        for words in [
            fun_words(0, 256, 1, 1, -1, 1, false, Some((0, 0)), 0),
            fun_words(0, 1, 1, 1, -1, 1, false, Some((0, 0)), 256),
            fun_words(0, 1, 1, 1, -1, 1, false, Some((1, 0)), 0),
        ] {
            assert_rejection(
                candidate(
                    &proof,
                    vec![segment(
                        &proof,
                        1,
                        words,
                        vec![object(&proof, 0, FragmentObjectShape::Fun)],
                        0,
                    )],
                    vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
                ),
                StructuralFragmentSealRejection::MalformedWord,
            );
        }

        let external = seal(fun_words(1, u32::MAX, u32::MAX, 0, 0, 0, false, None, 0))
            .expect("canonical external Fun metadata must seal");
        assert_eq!(external.report().fields_decoded, 0);
        for words in [
            fun_words(1, 1, 0, 0, 0, 0, false, None, 0),
            fun_words(1, 1, u32::MAX, 1, 0, 0, false, None, 0),
            fun_words(1, 1, u32::MAX, 0, 1, 0, false, None, 0),
            fun_words(1, 1, u32::MAX, 0, 0, 1, false, None, 0),
            fun_words(1, 1, u32::MAX, 0, 0, 0, true, None, 0),
            fun_words(1, 1, u32::MAX, 0, 0, 0, false, Some((0, 0)), 0),
            fun_words(1, 1, u32::MAX, 0, 0, 0, false, None, 1),
        ] {
            assert_rejection(
                candidate(
                    &proof,
                    vec![segment(
                        &proof,
                        1,
                        words,
                        vec![object(&proof, 0, FragmentObjectShape::Fun)],
                        0,
                    )],
                    vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
                ),
                StructuralFragmentSealRejection::MalformedWord,
            );
        }
    }

    #[test]
    fn every_term_atom_and_native_record_metadata_atom_must_be_registered() {
        const UNUSED_INDEX: u32 = (1 << 24) - 1;
        assert!(atom_registry::resolve(UNUSED_INDEX).is_none());
        let proof = super::super::execution_word_proof();
        let module = registered_atom("fragment_native_record_atom_module");
        let name = registered_atom("fragment_native_record_atom_name");
        let field = registered_atom("fragment_native_record_atom_field");
        let fun_module = registered_atom("fragment_fun_atom_module");
        let fun_function = registered_atom("fragment_fun_atom_function");
        let unknown = proof.fragment_atom(UNUSED_INDEX).unwrap();
        let rejection = StructuralFragmentSealRejection::UnknownCanonicalAtom {
            index: UNUSED_INDEX,
        };

        let tuple = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    unknown,
                ],
                vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );
        assert_rejection(tuple, rejection);

        let cons = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![unknown, proof.fragment_nil()],
                vec![object(&proof, 0, FragmentObjectShape::Cons)],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Cons)],
        );
        assert_rejection(cons, rejection);

        for index in [8, 9, 11, 2] {
            let mut malformed = native_record_candidate(
                &proof,
                module,
                name,
                false,
                &[(field, proof.fragment_nil())],
            );
            malformed.segments[0].words[index] = unknown;
            assert_rejection(malformed, rejection);
        }

        let fun_candidate = |module_word, function_word| {
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    vec![
                        proof.fragment_header(ObjectKind::Fun, 14).unwrap(),
                        proof.fragment_bigint_limb(1),
                        module_word,
                        function_word,
                        proof.fragment_bigint_limb(300),
                        proof.fragment_bigint_limb(u64::from(u32::MAX)),
                        proof.fragment_bigint_limb(0),
                        proof.fragment_bigint_limb(0),
                        proof.fragment_bigint_limb(0),
                        proof.fragment_bigint_limb(0),
                        proof.fragment_bigint_limb(0),
                        proof.fragment_bigint_limb(0),
                        proof.fragment_bigint_limb(0),
                        proof.fragment_bigint_limb(0),
                        proof.fragment_bigint_limb(0),
                    ],
                    vec![object(&proof, 0, FragmentObjectShape::Fun)],
                    0,
                )],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            )
        };
        assert_rejection(
            fun_candidate(unknown, proof.fragment_atom(fun_function).unwrap()),
            rejection,
        );
        assert_rejection(
            fun_candidate(proof.fragment_atom(fun_module).unwrap(), unknown),
            rejection,
        );
    }

    #[test]
    fn boxed_numeric_scanners_reject_every_noncanonical_layout() {
        let proof = super::super::execution_word_proof();
        assert_eq!(
            proof.fragment_float_payload(f64::INFINITY),
            Err(FragmentNumericPayloadRejection::NonFiniteFloat)
        );
        assert_eq!(
            proof.fragment_float_payload(f64::NAN),
            Err(FragmentNumericPayloadRejection::NonFiniteFloat)
        );

        let malformed_float = |payload: Vec<FragmentStorageWord>, payload_words: u64| {
            let mut words = vec![
                proof
                    .fragment_header(ObjectKind::Float, payload_words)
                    .unwrap(),
            ];
            words.extend(payload);
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    words,
                    vec![object(&proof, 0, FragmentObjectShape::Float)],
                    0,
                )],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            )
        };
        assert_rejection(
            malformed_float(vec![], 0),
            StructuralFragmentSealRejection::MalformedWord,
        );
        assert_rejection(
            malformed_float(
                vec![FragmentStorageWord::from_test_bits(
                    f64::NEG_INFINITY.to_bits(),
                )],
                1,
            ),
            StructuralFragmentSealRejection::MalformedWord,
        );
        assert_rejection(
            malformed_float(
                vec![FragmentStorageWord::from_test_bits(f64::NAN.to_bits())],
                1,
            ),
            StructuralFragmentSealRejection::MalformedWord,
        );

        let malformed_bigint = |payload: Vec<FragmentStorageWord>| {
            let mut words = vec![
                proof
                    .fragment_header(ObjectKind::BigInt, payload.len() as u64)
                    .unwrap(),
            ];
            words.extend(payload);
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    words,
                    vec![object(&proof, 0, FragmentObjectShape::BigInt)],
                    0,
                )],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            )
        };
        for payload in [
            vec![],
            vec![proof.fragment_bigint_sign(FragmentBigIntSign::Positive)],
            vec![
                proof.fragment_bigint_sign(FragmentBigIntSign::Positive),
                proof.fragment_bigint_limb(0),
            ],
            vec![
                FragmentStorageWord::from_test_bits(2),
                proof.fragment_bigint_limb(1_u64 << 61),
            ],
            vec![
                proof.fragment_bigint_sign(FragmentBigIntSign::Positive),
                proof.fragment_bigint_limb(SMALL_MAX as u64),
            ],
            vec![
                proof.fragment_bigint_sign(FragmentBigIntSign::Negative),
                proof.fragment_bigint_limb(SMALL_MIN.unsigned_abs()),
            ],
            vec![
                proof.fragment_bigint_sign(FragmentBigIntSign::Positive),
                proof.fragment_bigint_limb(1_u64 << 61),
                proof.fragment_bigint_limb(0),
            ],
        ] {
            assert_rejection(
                malformed_bigint(payload),
                StructuralFragmentSealRejection::MalformedWord,
            );
        }

        let ambiguous = vec![
            proof.fragment_header(ObjectKind::BigInt, 2).unwrap(),
            proof.fragment_bigint_sign(FragmentBigIntSign::Positive),
            proof.fragment_bigint_limb(1_u64 << 61),
        ];
        assert_rejection(
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    ambiguous,
                    vec![object(&proof, 0, FragmentObjectShape::Float)],
                    0,
                )],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            ),
            StructuralFragmentSealRejection::MalformedWord,
        );
    }

    fn local_identity_candidate(
        proof: &ExecutionWordProof,
        kind: ObjectKind,
        shape: FragmentObjectShape,
        payload: &[u64],
    ) -> FragmentStorageSealCandidate {
        let mut words = vec![proof.fragment_header(kind, payload.len() as u64).unwrap()];
        words.extend(
            payload
                .iter()
                .copied()
                .map(|word| proof.fragment_bigint_limb(word)),
        );
        candidate(
            proof,
            vec![segment(proof, 1, words, vec![object(proof, 0, shape)], 0)],
            vec![root(proof, 1, 0, FragmentRootShape::Boxed)],
        )
    }

    #[test]
    fn identity_scanners_reject_every_malformed_scalar_layout() {
        let proof = super::super::execution_word_proof();
        for payload in [vec![], vec![0; erly_symbols::REF_MAX_IDS + 1]] {
            assert_rejection(
                local_identity_candidate(
                    &proof,
                    ObjectKind::Ref,
                    FragmentObjectShape::Ref,
                    &payload,
                ),
                StructuralFragmentSealRejection::MalformedWord,
            );
        }
        for payload in [
            vec![1_u64 << 32],
            vec![1 << 18],
            vec![1, 1 << 16],
            vec![1, 1 << 17, 3, 4, 5],
            vec![1, 1 << 16, 3, 0, 0],
        ] {
            assert_rejection(
                local_identity_candidate(
                    &proof,
                    ObjectKind::Ref,
                    FragmentObjectShape::Ref,
                    &payload,
                ),
                StructuralFragmentSealRejection::MalformedWord,
            );
        }
        for (kind, shape, payload) in [
            (ObjectKind::Port, FragmentObjectShape::Port, vec![]),
            (ObjectKind::Port, FragmentObjectShape::Port, vec![1 << 60]),
            (ObjectKind::Pid, FragmentObjectShape::Pid, vec![0]),
            (ObjectKind::Pid, FragmentObjectShape::Pid, vec![1 << 28, 0]),
            (
                ObjectKind::Pid,
                FragmentObjectShape::Pid,
                vec![0, 1_u64 << 32],
            ),
        ] {
            assert_rejection(
                local_identity_candidate(&proof, kind, shape, &payload),
                StructuralFragmentSealRejection::MalformedWord,
            );
        }
        assert_rejection(
            local_identity_candidate(&proof, ObjectKind::Port, FragmentObjectShape::Pid, &[7]),
            StructuralFragmentSealRejection::MalformedWord,
        );
        assert_rejection(
            local_identity_candidate(
                &proof,
                ObjectKind::MagicRef,
                FragmentObjectShape::Ref,
                &[1, 1 << 17, 3],
            ),
            StructuralFragmentSealRejection::MalformedWord,
        );

        for (kind, shape) in [
            (ObjectKind::Ref, FragmentObjectShape::Ref),
            (ObjectKind::Port, FragmentObjectShape::Port),
            (ObjectKind::Pid, FragmentObjectShape::Pid),
        ] {
            for payload in [
                vec![FRAGMENT_EXTERNAL_IDENTITY_MARKER],
                vec![FRAGMENT_EXTERNAL_IDENTITY_MARKER, 0],
                vec![FRAGMENT_EXTERNAL_IDENTITY_MARKER, 1_u64 << 32],
                vec![FRAGMENT_EXTERNAL_IDENTITY_MARKER, 1, 2],
            ] {
                assert_rejection(
                    local_identity_candidate(&proof, kind, shape, &payload),
                    StructuralFragmentSealRejection::MalformedWord,
                );
            }
        }
    }

    #[test]
    fn local_identity_scanners_preserve_exact_shells() {
        let proof = super::super::execution_word_proof();
        let cases = [
            (
                ObjectKind::Ref,
                FragmentObjectShape::Ref,
                vec![7, 1 << 16, 3],
            ),
            (
                ObjectKind::Ref,
                FragmentObjectShape::Ref,
                vec![7, 1 << 17, 3],
            ),
            (
                ObjectKind::Ref,
                FragmentObjectShape::Ref,
                vec![7, (1 << 16) | (1 << 17), 3],
            ),
            (
                ObjectKind::Ref,
                FragmentObjectShape::Ref,
                vec![1, (1 << 16) | (1 << 17), 3, 0x43, 0],
            ),
            (
                ObjectKind::Port,
                FragmentObjectShape::Port,
                vec![(1 << 60) - 1],
            ),
            (
                ObjectKind::Pid,
                FragmentObjectShape::Pid,
                vec![(1 << 28) - 1, u64::from(u32::MAX)],
            ),
        ];
        for (kind, shape, payload) in cases {
            let success = local_identity_candidate(&proof, kind, shape, &payload)
                .seal()
                .unwrap();
            let (backing, roots) = success
                .into_parts()
                .0
                .into_fragment_backing()
                .unwrap()
                .into_parts();
            let root = backing
                .resolve_location(roots.location(NonZeroU32::new(1).unwrap()).unwrap())
                .unwrap();
            assert_eq!(root.shape(), shape);
            assert!(backing.identity_projection(root).is_ok());
            assert!(matches!(
                backing.object_fields(root),
                Err(FragmentProjectionRejection::NotTermContainer)
            ));
            assert!(matches!(
                backing.numeric_projection(root),
                Err(FragmentProjectionRejection::NotBoxedNumeric)
            ));
        }
    }

    #[test]
    fn backing_preparation_and_manifest_walk_resume_without_directory_replay() {
        const SEGMENTS: usize = 64;
        let proof = super::super::execution_word_proof();
        let make = || {
            candidate(
                &proof,
                (1..=SEGMENTS)
                    .map(|index| {
                        let (words, shape) = if index % 2 == 0 {
                            (
                                vec![
                                    proof.fragment_header(ObjectKind::Binary, 2).unwrap(),
                                    FragmentStorageWord::scalar_payload(BINARY_WINDOW_INLINE),
                                    FragmentStorageWord::scalar_payload(0),
                                ],
                                FragmentObjectShape::Binary,
                            )
                        } else {
                            (
                                vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
                                FragmentObjectShape::Tuple,
                            )
                        };
                        segment(
                            &proof,
                            index as u32,
                            words,
                            vec![object(&proof, 0, shape)],
                            0,
                        )
                    })
                    .collect(),
                (1..=SEGMENTS)
                    .map(|index| root(&proof, index as u32, 0, FragmentRootShape::Boxed))
                    .collect(),
            )
            .seal()
            .unwrap()
            .into_parts()
            .0
        };
        let expected_bytes = make().retained_requested_bytes().unwrap();
        let expected_allocations = make().retained_requested_allocations().unwrap();
        let mut totals = Vec::new();
        for budget in [1, 13] {
            let mut session = make().start_fragment_backing();
            let zero = session.advance(0);
            assert_eq!(zero.work_performed, 0);
            assert!(matches!(
                zero.result,
                Ok(FragmentBackingPreparationProgress::Pending)
            ));
            let mut total = 0;
            let parts = loop {
                let step = session.advance(budget);
                assert!(step.work_performed > 0 && step.work_performed <= budget);
                total += step.work_performed;
                match step.result.unwrap() {
                    FragmentBackingPreparationProgress::Pending => {}
                    FragmentBackingPreparationProgress::Ready(parts) => break parts,
                }
            };
            assert_eq!(parts.retained_requested_bytes(), Some(expected_bytes));
            assert_eq!(
                parts.retained_requested_allocations(),
                Some(expected_allocations)
            );
            totals.push(total);
            let (backing, _) = parts.into_parts();
            let mut expected = Vec::new();
            backing
                .visit_manifest_projections(|root, projection| {
                    assert!(matches!(projection, FragmentManifestProjection::Binary(_)));
                    expected.push(root.segment());
                    Ok(())
                })
                .unwrap();
            let mut cursor = backing.manifest_cursor();
            let zero = cursor.advance(&backing, 0);
            assert_eq!(zero.work_performed, 0);
            assert!(matches!(zero.result, Ok(FragmentManifestProgress::Pending)));
            let mut actual = Vec::new();
            let mut manifest_work = 0;
            loop {
                let step = cursor.advance(&backing, 1);
                assert_eq!(step.work_performed, 1);
                manifest_work += step.work_performed;
                match step.result.unwrap() {
                    FragmentManifestProgress::Pending => {}
                    FragmentManifestProgress::Projection(root, projection) => {
                        assert!(matches!(projection, FragmentManifestProjection::Binary(_)));
                        actual.push(root.segment());
                    }
                    FragmentManifestProgress::Done => break,
                }
            }
            assert_eq!(actual, expected);
            assert_eq!(actual, (2..=SEGMENTS as u32).step_by(2).collect::<Vec<_>>());
            assert_eq!(manifest_work, SEGMENTS * 2 + 1);
        }
        assert!(totals.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn fragment_storage_preserves_full_locus_and_rejects_forged_proof_parts() {
        fn sealed_segment(
            proof: &ExecutionWordProof,
            id: u32,
            extent: WordCount,
        ) -> SealedFragmentSegment {
            let mut start_index =
                PackedFragmentStartIndex::new(1, dreamvm_alloc::capture_allocator()).unwrap();
            start_index
                .record(
                    1,
                    0,
                    &FragmentObjectStart::new(offset(0), FragmentObjectShape::Tuple),
                )
                .unwrap();
            SealedFragmentSegment {
                _id: sid(id),
                _extent: extent,
                words: vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()].into(),
                start_index,
            }
        }

        let proof = super::super::execution_word_proof();
        let first_root = root(&proof, 1, 0, FragmentRootShape::Boxed);
        let far_root = root(&proof, 513, 0, FragmentRootShape::Boxed);
        let segments = (1..=513)
            .map(|id| sealed_segment(&proof, id, count(1)))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let storage_proof = ValidatedFragmentStorageProof {
            _segments: segments.into(),
            _roots: vec![first_root, far_root].into_boxed_slice().into(),
            _drop_probe: None,
        };
        let (backing, roots) = storage_proof.into_fragment_backing().unwrap().into_parts();
        let resolved = backing
            .resolve_location(roots.location(NonZeroU32::new(2).unwrap()).unwrap())
            .unwrap();
        assert_eq!(resolved.segment(), 513);
        assert_eq!(resolved.word_offset(), 0);
        assert_eq!(resolved.shape(), FragmentObjectShape::Tuple);
        assert_eq!(
            resolved.compact_coordinate(),
            Err(FragmentProjectionRejection::CoordinateOutsideBacking)
        );

        let storage_proof = ValidatedFragmentStorageProof {
            _segments: vec![sealed_segment(
                &proof,
                1,
                WordCount::new(COMPACT_SEGMENT_WORDS + 1).unwrap(),
            )]
            .into_boxed_slice()
            .into(),
            _roots: vec![first_root].into_boxed_slice().into(),
            _drop_probe: None,
        };
        assert_eq!(
            storage_proof.into_fragment_backing().err(),
            Some(FragmentBackingRejection::SegmentDirectory)
        );

        let mut forged = sealed_segment(&proof, 1, count(1));
        forged.words[0] = proof.fragment_nil();
        let storage_proof = ValidatedFragmentStorageProof {
            _segments: vec![forged].into_boxed_slice().into(),
            _roots: vec![first_root].into_boxed_slice().into(),
            _drop_probe: None,
        };
        assert_eq!(
            storage_proof.into_fragment_backing().err(),
            Some(FragmentBackingRejection::RootTarget)
        );
    }

    #[test]
    fn one_empty_tuple_reports_exact_work_storage_and_zero_rewrite() {
        let proof = super::super::execution_word_proof();
        let sealed = empty_tuple_candidate(&proof, 7).seal().unwrap();
        let report = sealed.report();

        assert_eq!(report.seal_attempts, 1);
        assert_eq!(report.seal_successes, 1);
        assert_eq!(report.seal_rejections, 0);
        assert_eq!(
            report.seal_attempts,
            report.seal_successes + report.seal_rejections
        );
        assert_eq!(report.segments_checked, 1);
        assert_eq!(report.roots_checked, 1);
        assert_eq!(report.published_words_scanned, 1);
        assert_eq!(report.objects_indexed, 1);
        assert_eq!(report.tuple_objects, 1);
        assert_eq!(report.cons_objects, 0);
        assert_eq!(report.fields_decoded, 0);
        assert_eq!(report.layout_edges_examined, 0);
        assert_eq!(report.traversal_objects_entered, 1);
        assert_eq!(report.traversal_edges_examined, 0);
        assert_eq!(report.worklist_pushes, 1);
        assert_eq!(report.worklist_pops, 1);
        assert_eq!(report.worklist_peak_len, 1);
        assert_eq!(report.segment_live_words, 1);
        assert!(report.segment_capacity_words >= 8);
        assert_eq!(
            report.segment_slack_words,
            report.segment_capacity_words - report.segment_live_words
        );
        assert_eq!(report.segment_live_requested_bytes, 8);
        assert_eq!(
            report.segment_capacity_requested_bytes,
            report.segment_capacity_words * 8
        );
        assert_eq!(report.root_count, 1);
        assert_eq!(report.root_requested_bytes, 8);
        assert_eq!(report.retained_root_requested_bytes, 8);
        assert_eq!(report.start_index_word_len, 1);
        assert_eq!(report.start_index_capacity_words, 4);
        assert_eq!(report.start_index_logical_bits, 2);
        assert_eq!(report.start_index_requested_bytes, 1);
        assert_eq!(
            report.temporary_requested_bytes_peak,
            report.object_ledger_requested_bytes
                + report.color_state_requested_bytes
                + report.worklist_requested_bytes
                + report.adjacency_requested_bytes
                + report.auxiliary_temporary_requested_bytes
        );
        assert_eq!(report.retained_temporary_requested_bytes, 0);
        assert_eq!(report.payload_words_copied, 0);
        assert_eq!(report.references_swizzled, 0);
        assert_eq!(report.candidates_consumed_into_success, 1);
        assert_eq!(report.traversal_objects_entered, report.objects_indexed);

        let expected_backing_bytes = report.segment_capacity_requested_bytes
            + report.retained_root_requested_bytes
            + report.start_index_requested_bytes
            + size_of::<SealedFragmentSegment>() as u64;
        let expected_report = report.clone();
        let (storage_proof, returned_report) = sealed.into_parts();
        assert_eq!(returned_report, expected_report);
        assert_eq!(
            storage_proof.retained_requested_bytes().unwrap(),
            expected_backing_bytes
        );
    }

    #[test]
    fn proper_and_improper_lists_use_the_exact_two_field_cons_scanner() {
        let proof = super::super::execution_word_proof();
        let nil = proof.fragment_nil();
        let one = proof.fragment_small(1).unwrap();
        let words = vec![
            one,
            local(&proof, 1, 2, FragmentRootShape::Cons),
            one,
            nil,
            one,
            proof.fragment_small(2).unwrap(),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::Cons),
            object(&proof, 2, FragmentObjectShape::Cons),
            object(&proof, 4, FragmentObjectShape::Cons),
        ];
        let sealed = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![
                root(&proof, 1, 0, FragmentRootShape::Cons),
                root(&proof, 1, 4, FragmentRootShape::Cons),
            ],
        )
        .seal()
        .unwrap();

        let report = sealed.report();
        assert_eq!(report.cons_objects, 3);
        assert_eq!(report.fields_decoded, 6);
        assert_eq!(report.layout_edges_examined, 1);
        assert_eq!(report.local_edges_validated, 1);
        assert_eq!(report.traversal_objects_entered, 3);
    }

    #[test]
    fn repeated_roots_shared_diamond_and_cross_segment_edges_preserve_dag_sharing() {
        let proof = super::super::execution_word_proof();
        let h2 = proof.fragment_header(ObjectKind::Tuple, 2).unwrap();
        let h1 = proof.fragment_header(ObjectKind::Tuple, 1).unwrap();
        let h0 = proof.fragment_header(ObjectKind::Tuple, 0).unwrap();
        let words = vec![
            h2,
            local(&proof, 1, 3, FragmentRootShape::Boxed),
            local(&proof, 1, 5, FragmentRootShape::Boxed),
            h1,
            local(&proof, 2, 0, FragmentRootShape::Cons),
            h1,
            local(&proof, 2, 0, FragmentRootShape::Cons),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::Tuple),
            object(&proof, 3, FragmentObjectShape::Tuple),
            object(&proof, 5, FragmentObjectShape::Tuple),
        ];
        let second_words = vec![proof.fragment_nil(), proof.fragment_nil(), h0];
        let second_starts = vec![
            object(&proof, 0, FragmentObjectShape::Cons),
            object(&proof, 2, FragmentObjectShape::Tuple),
        ];
        let roots = vec![
            root(&proof, 1, 0, FragmentRootShape::Boxed),
            root(&proof, 1, 0, FragmentRootShape::Boxed),
            root(&proof, 2, 2, FragmentRootShape::Boxed),
        ];
        let sealed = candidate(
            &proof,
            vec![
                segment(&proof, 1, words, starts, 0),
                segment(&proof, 2, second_words, second_starts, 3),
            ],
            roots,
        )
        .seal()
        .unwrap();

        let report = sealed.report();
        assert_eq!(report.root_count, 3);
        assert_eq!(report.roots_checked, 3);
        assert_eq!(report.objects_indexed, 5);
        assert_eq!(report.traversal_objects_entered, 5);
        assert!(report.shared_black_edges >= 1);
        assert_eq!(report.unreachable_objects, 0);
        assert_eq!(report.retained_root_requested_bytes, 24);
        assert!(report.segment_slack_words >= 3);
    }

    #[test]
    fn zero_roots_always_reject_and_consume_empty_or_initialized_storage() {
        let proof = super::super::execution_word_proof();
        assert_rejection(
            candidate(&proof, Vec::new(), Vec::new()),
            StructuralFragmentSealRejection::ZeroRoots,
        );

        let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = vec![object(&proof, 0, FragmentObjectShape::Tuple)];
        assert_rejection(
            candidate(
                &proof,
                vec![segment(&proof, 1, words, starts, 4)],
                Vec::new(),
            ),
            StructuralFragmentSealRejection::ZeroRoots,
        );
    }

    #[test]
    fn segment_identity_extent_and_initialized_length_fail_closed() {
        let proof = super::super::execution_word_proof();
        let dangling_root = root(&proof, 1, 0, FragmentRootShape::Boxed);
        assert_rejection(
            candidate(&proof, Vec::new(), vec![dangling_root]),
            StructuralFragmentSealRejection::SegmentOrExtent,
        );

        let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = vec![object(&proof, 0, FragmentObjectShape::Tuple)];
        let mismatched =
            proof.structural_fragment_segment(sid(1), WordCount::new(0).unwrap(), words, starts);
        assert_rejection(
            candidate(&proof, vec![mismatched], vec![dangling_root]),
            StructuralFragmentSealRejection::SegmentOrExtent,
        );

        let first = segment(
            &proof,
            1,
            vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
            vec![object(&proof, 0, FragmentObjectShape::Tuple)],
            0,
        );
        let duplicate = segment(
            &proof,
            1,
            vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
            vec![object(&proof, 0, FragmentObjectShape::Tuple)],
            0,
        );
        assert_rejection(
            candidate(&proof, vec![first, duplicate], vec![dangling_root]),
            StructuralFragmentSealRejection::SegmentOrExtent,
        );

        let gap = segment(
            &proof,
            2,
            vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
            vec![object(&proof, 0, FragmentObjectShape::Tuple)],
            0,
        );
        assert_rejection(
            candidate(&proof, vec![gap], vec![dangling_root]),
            StructuralFragmentSealRejection::SegmentOrExtent,
        );
    }

    #[test]
    fn unsorted_dense_segments_normalize_into_constant_time_identity_lookup() {
        let proof = super::super::execution_word_proof();
        let tuple = || vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = || vec![object(&proof, 0, FragmentObjectShape::Tuple)];
        let success = candidate(
            &proof,
            vec![
                segment(&proof, 3, tuple(), starts(), 0),
                segment(&proof, 1, tuple(), starts(), 0),
                segment(&proof, 2, tuple(), starts(), 0),
            ],
            vec![
                root(&proof, 3, 0, FragmentRootShape::Boxed),
                root(&proof, 1, 0, FragmentRootShape::Boxed),
                root(&proof, 2, 0, FragmentRootShape::Boxed),
            ],
        )
        .seal()
        .unwrap();
        let report = success.report();
        assert_eq!(report.start_index_word_len, 3);
        assert_eq!(report.start_index_logical_bits, 6);
        assert_eq!(report.start_index_capacity_words, 12);
        assert_eq!(report.start_index_requested_bytes, 3);

        let (storage_proof, _report) = success.into_parts();
        assert_eq!(storage_proof._segments[0]._id, sid(1));
        assert_eq!(storage_proof._segments[1]._id, sid(2));
        assert_eq!(storage_proof._segments[2]._id, sid(3));
        for segment_id in [sid(1), sid(2), sid(3)] {
            assert_eq!(
                storage_proof.exact_start_shape(segment_id, offset(0)),
                Some(FragmentObjectShape::Tuple)
            );
        }
    }

    #[test]
    fn packed_start_kind_rejects_forged_headers_and_cons_interiors_first() {
        let proof = super::super::execution_word_proof();
        let mut start_index =
            PackedFragmentStartIndex::new(4, dreamvm_alloc::capture_allocator()).unwrap();
        let cons_start = FragmentObjectStart::new(offset(0), FragmentObjectShape::Cons);
        let tuple_start = FragmentObjectStart::new(offset(2), FragmentObjectShape::Tuple);
        start_index.record(4, 0, &cons_start).unwrap();
        start_index.record(4, 2, &tuple_start).unwrap();
        let mut storage_proof = ValidatedFragmentStorageProof {
            _segments: vec![SealedFragmentSegment {
                _id: sid(1),
                _extent: count(4),
                words: vec![
                    proof.fragment_nil(),
                    proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    proof.fragment_nil(),
                ]
                .into(),
                start_index,
            }]
            .into_boxed_slice()
            .into(),
            _roots: Vec::new().into_boxed_slice().into(),
            _drop_probe: None,
        };

        assert_eq!(
            storage_proof.exact_start_shape(sid(1), offset(0)),
            Some(FragmentObjectShape::Cons)
        );
        assert_eq!(storage_proof.exact_start_shape(sid(1), offset(1)), None);
        assert_eq!(
            storage_proof.exact_start_shape(sid(1), offset(2)),
            Some(FragmentObjectShape::Tuple)
        );
        assert_eq!(storage_proof.exact_start_shape(sid(1), offset(3)), None);

        storage_proof._segments[0].words[2] = proof.fragment_header(ObjectKind::Tuple, 8).unwrap();
        assert_eq!(storage_proof.exact_start_shape(sid(1), offset(2)), None);
    }

    #[test]
    fn overlap_gap_truncation_and_unclaimed_words_reject_exact_coverage() {
        let proof = super::super::execution_word_proof();
        let nil = proof.fragment_nil();
        let root = root(&proof, 1, 0, FragmentRootShape::Cons);

        let fixtures = vec![
            segment(
                &proof,
                1,
                vec![nil, nil],
                vec![object(&proof, 1, FragmentObjectShape::Cons)],
                0,
            ),
            segment(
                &proof,
                1,
                vec![nil, nil, nil, nil],
                vec![
                    object(&proof, 0, FragmentObjectShape::Cons),
                    object(&proof, 1, FragmentObjectShape::Cons),
                ],
                0,
            ),
            segment(
                &proof,
                1,
                vec![nil],
                vec![object(&proof, 0, FragmentObjectShape::Cons)],
                0,
            ),
            segment(
                &proof,
                1,
                vec![nil, nil, nil],
                vec![object(&proof, 0, FragmentObjectShape::Cons)],
                0,
            ),
        ];
        for fixture in fixtures {
            assert_rejection(
                candidate(&proof, vec![fixture], vec![root]),
                StructuralFragmentSealRejection::ObjectCoverage,
            );
        }
    }

    #[test]
    fn tuple_ledger_rejects_every_other_header_kind() {
        let proof = super::super::execution_word_proof();
        for kind in ObjectKind::ALL
            .into_iter()
            .filter(|kind| *kind != ObjectKind::Tuple)
        {
            let words = vec![proof.fragment_header(kind, 0).unwrap()];
            let starts = vec![object(&proof, 0, FragmentObjectShape::Tuple)];
            let error = assert_rejection(
                candidate(
                    &proof,
                    vec![segment(&proof, 1, words, starts, 0)],
                    vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
                ),
                StructuralFragmentSealRejection::UnsupportedObjectKind,
            );
            assert_eq!(error.report().unsupported_objects, 1);
        }
    }

    #[test]
    fn malformed_term_and_control_word_classes_fail_closed() {
        let proof = super::super::execution_word_proof();
        let nil = proof.fragment_nil();
        let malformed = [
            FragmentStorageWord::from_test_bits(ExecutionPrimaryTag::DirectBoxed.bits()),
            FragmentStorageWord::from_test_bits(ExecutionWord::non_value().raw()),
            FragmentStorageWord::from_test_bits(ObjectStorageWord::forwarding(0).unwrap().raw()),
            FragmentStorageWord::from_test_bits(ObjectStorageWord::uninitialized().raw()),
            FragmentStorageWord::from_test_bits(ObjectStorageWord::free().raw()),
            FragmentStorageWord::from_test_bits(
                (3 << TAG_BITS) | ExecutionPrimaryTag::Special.bits(),
            ),
            FragmentStorageWord::from_test_bits(
                (0x80 << HEADER_KIND_SHIFT) | ExecutionPrimaryTag::HeapControl.bits(),
            ),
            FragmentStorageWord::from_test_bits((1_u64 << 40) | ExecutionPrimaryTag::Atom.bits()),
            proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
        ];

        for word in malformed {
            let words = vec![word, nil];
            let starts = vec![object(&proof, 0, FragmentObjectShape::Cons)];
            assert_rejection(
                candidate(
                    &proof,
                    vec![segment(&proof, 1, words, starts, 0)],
                    vec![root(&proof, 1, 0, FragmentRootShape::Cons)],
                ),
                StructuralFragmentSealRejection::MalformedWord,
            );
        }
    }

    #[test]
    fn root_targets_require_exact_starts_bounds_and_shapes() {
        let proof = super::super::execution_word_proof();
        let segment_factory = || {
            segment(
                &proof,
                1,
                vec![proof.fragment_nil(), proof.fragment_nil()],
                vec![object(&proof, 0, FragmentObjectShape::Cons)],
                0,
            )
        };
        for invalid_root in [
            root(&proof, 1, 1, FragmentRootShape::Cons),
            root(&proof, 1, 7, FragmentRootShape::Cons),
            root(&proof, 2, 0, FragmentRootShape::Cons),
            root(&proof, 1, 0, FragmentRootShape::Boxed),
        ] {
            assert_rejection(
                candidate(&proof, vec![segment_factory()], vec![invalid_root]),
                StructuralFragmentSealRejection::RootTarget,
            );
        }
    }

    #[test]
    fn local_edges_require_exact_starts_bounds_and_shapes() {
        let proof = super::super::execution_word_proof();
        for invalid_edge in [
            local(&proof, 1, 1, FragmentRootShape::Cons),
            local(&proof, 1, 7, FragmentRootShape::Cons),
            local(&proof, 2, 0, FragmentRootShape::Cons),
            local(&proof, 1, 2, FragmentRootShape::Boxed),
        ] {
            let words = vec![
                invalid_edge,
                proof.fragment_nil(),
                proof.fragment_nil(),
                proof.fragment_nil(),
            ];
            let starts = vec![
                object(&proof, 0, FragmentObjectShape::Cons),
                object(&proof, 2, FragmentObjectShape::Cons),
            ];
            assert_rejection(
                candidate(
                    &proof,
                    vec![segment(&proof, 1, words, starts, 0)],
                    vec![root(&proof, 1, 0, FragmentRootShape::Cons)],
                ),
                StructuralFragmentSealRejection::EdgeTarget,
            );
        }
    }

    #[test]
    fn orphan_objects_report_exact_object_and_word_totals() {
        let proof = super::super::execution_word_proof();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
            proof.fragment_nil(),
            proof.fragment_nil(),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::Tuple),
            object(&proof, 1, FragmentObjectShape::Cons),
        ];
        let error = assert_rejection(
            candidate(
                &proof,
                vec![segment(&proof, 1, words, starts, 0)],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            ),
            StructuralFragmentSealRejection::UnreachableObject,
        );
        assert_eq!(error.report().unreachable_objects, 1);
        assert_eq!(error.report().unreachable_words, 2);
    }

    #[test]
    fn self_same_segment_and_cross_segment_cycles_are_rejected_iteratively() {
        let proof = super::super::execution_word_proof();
        let self_cycle = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    local(&proof, 1, 0, FragmentRootShape::Boxed),
                ],
                vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );

        let same_segment = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    local(&proof, 1, 2, FragmentRootShape::Boxed),
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    local(&proof, 1, 0, FragmentRootShape::Boxed),
                ],
                vec![
                    object(&proof, 0, FragmentObjectShape::Tuple),
                    object(&proof, 2, FragmentObjectShape::Tuple),
                ],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );

        let cross_segment = candidate(
            &proof,
            vec![
                segment(
                    &proof,
                    1,
                    vec![
                        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                        local(&proof, 2, 0, FragmentRootShape::Boxed),
                    ],
                    vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                    0,
                ),
                segment(
                    &proof,
                    2,
                    vec![
                        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                        local(&proof, 1, 0, FragmentRootShape::Boxed),
                    ],
                    vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                    0,
                ),
            ],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );

        for cycle in [self_cycle, same_segment, cross_segment] {
            let error = assert_rejection(cycle, StructuralFragmentSealRejection::Cycle);
            assert_eq!(error.report().gray_cycle_edges, 1);
        }
    }

    #[test]
    fn native_record_value_cycles_reject_and_deep_chains_remain_iterative() {
        let proof = super::super::execution_word_proof();
        let module = registered_atom("fragment_cycle_record_module");
        let name = registered_atom("fragment_cycle_record_name");
        let field = registered_atom("fragment_cycle_record_field");
        let record = |segment_id: u32, target_segment: u32, target_offset: usize| {
            let mut words = Vec::new();
            let mut starts = Vec::new();
            proof.append_native_record_fixture(
                sid(segment_id),
                &mut words,
                &mut starts,
                module,
                name,
                false,
                &[(
                    field,
                    local(
                        &proof,
                        target_segment,
                        target_offset,
                        FragmentRootShape::Boxed,
                    ),
                )],
            );
            segment(&proof, segment_id, words, starts, 0)
        };
        let self_cycle = candidate(
            &proof,
            vec![record(1, 1, 0)],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );
        let mut same_words = Vec::new();
        let mut same_starts = Vec::new();
        for target in [12, 0] {
            proof.append_native_record_fixture(
                sid(1),
                &mut same_words,
                &mut same_starts,
                module,
                name,
                false,
                &[(field, local(&proof, 1, target, FragmentRootShape::Boxed))],
            );
        }
        let same_segment = candidate(
            &proof,
            vec![segment(&proof, 1, same_words, same_starts, 0)],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );
        let cross_segment = candidate(
            &proof,
            vec![record(1, 2, 0), record(2, 1, 0)],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );
        for cycle in [self_cycle, same_segment, cross_segment] {
            assert_rejection(cycle, StructuralFragmentSealRejection::Cycle);
        }

        const OBJECTS: usize = 4_096;
        let mut words = Vec::with_capacity(OBJECTS * 12);
        let mut starts = Vec::with_capacity(OBJECTS * 3);
        for index in 0..OBJECTS {
            let child = if index + 1 == OBJECTS {
                proof.fragment_nil()
            } else {
                local(&proof, 1, (index + 1) * 12, FragmentRootShape::Boxed)
            };
            proof.append_native_record_fixture(
                sid(1),
                &mut words,
                &mut starts,
                module,
                name,
                false,
                &[(field, child)],
            );
        }
        let sealed = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        )
        .seal()
        .unwrap();
        assert_eq!(
            sealed.report().traversal_objects_entered,
            (OBJECTS * 3) as u64
        );
        assert_eq!(sealed.report().worklist_peak_len, (OBJECTS + 2) as u64);
    }

    #[test]
    fn deep_chain_uses_a_heap_worklist_without_native_recursion() {
        const OBJECTS: usize = 16_384;

        let proof = super::super::execution_word_proof();
        let mut words = Vec::with_capacity(OBJECTS * 2);
        let mut starts = Vec::with_capacity(OBJECTS);
        for index in 0..OBJECTS {
            starts.push(object(&proof, index * 2, FragmentObjectShape::Cons));
            words.push(proof.fragment_small(i64::try_from(index).unwrap()).unwrap());
            if index + 1 == OBJECTS {
                words.push(proof.fragment_nil());
            } else {
                words.push(local(&proof, 1, (index + 1) * 2, FragmentRootShape::Cons));
            }
        }
        let sealed = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![root(&proof, 1, 0, FragmentRootShape::Cons)],
        )
        .seal()
        .unwrap();
        let report = sealed.report();
        assert_eq!(report.traversal_objects_entered, OBJECTS as u64);
        assert_eq!(report.worklist_peak_len, OBJECTS as u64);
        assert_eq!(report.worklist_pushes, OBJECTS as u64);
        assert_eq!(report.worklist_pops, OBJECTS as u64);
    }

    #[test]
    fn wide_tuple_and_many_roots_scale_only_named_dimensions() {
        const WIDTH: usize = 2_048;
        const ROOTS: usize = 1_024;

        let proof = super::super::execution_word_proof();
        let mut words = Vec::with_capacity(WIDTH + 1);
        words.push(
            proof
                .fragment_header(ObjectKind::Tuple, WIDTH as u64)
                .unwrap(),
        );
        words.resize(WIDTH + 1, proof.fragment_nil());
        let roots = (0..ROOTS)
            .map(|_| root(&proof, 1, 0, FragmentRootShape::Boxed))
            .collect();
        let sealed = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                words,
                vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                0,
            )],
            roots,
        )
        .seal()
        .unwrap();
        let report = sealed.report();
        assert_eq!(report.fields_decoded, WIDTH as u64);
        assert_eq!(report.root_count, ROOTS as u64);
        assert_eq!(report.retained_root_requested_bytes, (ROOTS * 8) as u64);
        assert_eq!(report.traversal_objects_entered, 1);
    }

    #[test]
    fn seal_cursor_bounds_wide_words_fields_roots_and_start_initialization() {
        fn assert_send<T: Send>() {}
        assert_send::<FragmentStorageSealSessionStorage>();
        const WIDTH: usize = 257;
        const ROOTS: usize = 73;
        let proof = super::super::execution_word_proof();
        let make = || {
            let mut words = vec![
                proof
                    .fragment_header(ObjectKind::Tuple, WIDTH as u64)
                    .unwrap(),
            ];
            words.resize(WIDTH + 1, proof.fragment_nil());
            let bigint_start = words.len();
            words.push(
                proof
                    .fragment_header(ObjectKind::BigInt, (WIDTH + 1) as u64)
                    .unwrap(),
            );
            words.push(proof.fragment_bigint_limb(FragmentBigIntSign::Positive as u64));
            words.resize(words.len() + WIDTH, proof.fragment_bigint_limb(u64::MAX));
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    words,
                    vec![
                        object(&proof, 0, FragmentObjectShape::Tuple),
                        object(&proof, bigint_start, FragmentObjectShape::BigInt),
                    ],
                    0,
                )],
                (0..ROOTS)
                    .map(|index| {
                        root(
                            &proof,
                            1,
                            if index % 2 == 0 { 0 } else { bigint_start },
                            FragmentRootShape::Boxed,
                        )
                    })
                    .collect(),
            )
        };
        let expected = make().seal().unwrap().report().clone();
        let mut totals = Vec::new();
        for budget in [1, 7, 31] {
            let mut session = make().start_seal();
            let cursor = session.cursor.as_ref().unwrap();
            assert!(cursor.start_lookup.is_empty());
            assert_eq!(cursor.report.segment_live_words, 0);
            let zero = session.advance(0);
            assert_eq!(zero.work_performed, 0);
            assert!(matches!(
                zero.result,
                Ok(FragmentStorageSealProgress::Pending)
            ));
            let mut total = 0;
            loop {
                let before = session.cursor.as_ref().unwrap();
                let scanned = before.report.published_words_scanned;
                let fields = before.report.fields_decoded;
                let roots = before.report.roots_checked;
                let starts = before.start_lookup.len();
                let fill = before
                    .sealing
                    .as_ref()
                    .map_or(0, |segment| segment.bytes.len());
                let step = session.advance(budget);
                assert!(step.work_performed > 0 && step.work_performed <= budget);
                total += step.work_performed;
                match step.result.unwrap() {
                    FragmentStorageSealProgress::Pending => {
                        let after = session.cursor.as_ref().unwrap();
                        assert!(after.report.published_words_scanned - scanned <= budget as u64);
                        assert!(after.report.fields_decoded - fields <= budget as u64);
                        assert!(after.report.roots_checked - roots <= budget as u64);
                        assert!(after.start_lookup.len().saturating_sub(starts) <= budget);
                        let next_fill = after
                            .sealing
                            .as_ref()
                            .map_or(0, |segment| segment.bytes.len());
                        assert!(next_fill.saturating_sub(fill) <= budget);
                        session = FragmentStorageSealSession::from_storage(session.into_storage());
                    }
                    FragmentStorageSealProgress::Ready => {
                        let success = session.take_ready();
                        assert_eq!(success.report(), &expected);
                        break;
                    }
                }
            }
            totals.push(total);
        }
        assert!(totals.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn seal_cursor_retains_failure_work_and_matches_synchronous_faults() {
        let proof = super::super::execution_word_proof();
        for fault in [
            SealFault::ObjectIndexAllocation,
            SealFault::ColorAllocation,
            SealFault::WorklistAllocation,
            SealFault::SealedSegmentAllocation,
            SealFault::StartIndexAllocation,
            SealFault::CounterOverflow,
        ] {
            let expected = empty_tuple_candidate(&proof, 3)
                .seal_with_fault(fault)
                .unwrap_err();
            for budget in [1, 11] {
                let (candidate, weak) = with_drop_probe(empty_tuple_candidate(&proof, 3));
                let mut session = candidate.start_seal_with_fault(fault);
                assert_eq!(session.advance(0).work_performed, 0);
                loop {
                    let step = session.advance(budget);
                    assert!(step.work_performed > 0 && step.work_performed <= budget);
                    match step.result {
                        Ok(FragmentStorageSealProgress::Pending) => {
                            assert!(weak.upgrade().is_some())
                        }
                        Ok(FragmentStorageSealProgress::Ready) => panic!("fault must reject"),
                        Err(error) => {
                            assert_eq!(error, expected);
                            assert!(weak.upgrade().is_none());
                            break;
                        }
                    }
                }
            }
        }

        let make_cycle = || {
            candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    vec![
                        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                        local(&proof, 1, 0, FragmentRootShape::Boxed),
                    ],
                    vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                    0,
                )],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            )
        };
        let expected = make_cycle().seal().unwrap_err();
        let mut session = make_cycle().start_seal();
        loop {
            let step = session.advance(1);
            assert_eq!(step.work_performed, 1);
            match step.result {
                Ok(FragmentStorageSealProgress::Pending) => {}
                Ok(FragmentStorageSealProgress::Ready) => panic!("cycle must reject"),
                Err(error) => {
                    assert_eq!(error, expected);
                    break;
                }
            }
        }
    }

    #[test]
    fn injected_allocation_and_counter_failures_consume_storage_once() {
        let proof = super::super::execution_word_proof();
        for fault in [
            SealFault::ObjectIndexAllocation,
            SealFault::ColorAllocation,
            SealFault::WorklistAllocation,
            SealFault::CounterOverflow,
        ] {
            let expected = if fault == SealFault::CounterOverflow {
                StructuralFragmentSealRejection::CounterOverflow
            } else {
                StructuralFragmentSealRejection::TemporaryAllocation
            };
            let (candidate, weak) = with_drop_probe(empty_tuple_candidate(&proof, 3));
            let error = candidate.seal_with_fault(fault).unwrap_err();
            assert_eq!(error.reason(), expected);
            assert_eq!(error.report().rejection_count(expected), 1);
            assert_eq!(error.report().structural_cleanup_attempts, 1);
            assert_eq!(error.report().structural_cleanup_successes, 1);
            assert_eq!(error.report().duplicate_structural_cleanup, 0);
            assert!(weak.upgrade().is_none());
        }
    }

    #[test]
    fn later_start_index_failure_releases_all_backing_and_reports_none_retained() {
        let proof = super::super::execution_word_proof();
        let tuple = || vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = || vec![object(&proof, 0, FragmentObjectShape::Tuple)];
        let candidate = candidate(
            &proof,
            vec![
                segment(&proof, 1, tuple(), starts(), 0),
                segment(&proof, 2, tuple(), starts(), 0),
            ],
            vec![
                root(&proof, 1, 0, FragmentRootShape::Boxed),
                root(&proof, 2, 0, FragmentRootShape::Boxed),
            ],
        );
        let (candidate, weak) = with_drop_probe(candidate);
        PACKED_START_INDEX_DROPS.with(|drops| drops.set(0));
        TRACK_PACKED_START_INDEX_DROPS.with(|tracking| tracking.set(true));
        let error = candidate
            .seal_with_fault(SealFault::SealedStartIndexAllocation)
            .unwrap_err();
        TRACK_PACKED_START_INDEX_DROPS.with(|tracking| tracking.set(false));
        let report = error.report();

        assert_eq!(
            error.reason(),
            StructuralFragmentSealRejection::TemporaryAllocation
        );
        assert_eq!(report.start_index_word_len, 0);
        assert_eq!(report.start_index_capacity_words, 0);
        assert_eq!(report.start_index_logical_bits, 0);
        assert_eq!(report.start_index_requested_bytes, 0);
        assert_eq!(report.segment_allocations_released_after_rejection, 2);
        assert_eq!(report.root_allocations_released_after_rejection, 1);
        assert_eq!(report.structural_cleanup_attempts, 1);
        assert_eq!(report.structural_cleanup_successes, 1);
        assert_eq!(report.duplicate_structural_cleanup, 0);
        PACKED_START_INDEX_DROPS.with(|drops| assert_eq!(drops.get(), 2));
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn report_drops_separately_while_the_immutable_proof_retains_storage() {
        let proof = super::super::execution_word_proof();
        let (candidate, weak) = with_drop_probe(empty_tuple_candidate(&proof, 2));
        let sealed = {
            let (sealed, report) = candidate.seal().unwrap().into_parts();
            assert_eq!(std::mem::size_of_val(&report), 592);
            sealed
        };
        assert!(weak.upgrade().is_some());
        assert_eq!(
            sealed.exact_start_shape(sid(1), offset(0)),
            Some(FragmentObjectShape::Tuple)
        );
        drop(sealed);
        assert!(weak.upgrade().is_none());
    }

    fn oracle_accepts(targets: &[Option<usize>], roots: &[usize]) -> bool {
        fn visit(node: usize, targets: &[Option<usize>], colors: &mut [u8]) -> bool {
            match colors[node] {
                1 => return false,
                2 => return true,
                _ => {}
            }
            colors[node] = 1;
            if let Some(target) = targets[node]
                && !visit(target, targets, colors)
            {
                return false;
            }
            colors[node] = 2;
            true
        }

        let mut colors = vec![0_u8; targets.len()];
        for &root in roots {
            if !visit(root, targets, &mut colors) {
                return false;
            }
        }
        colors.into_iter().all(|color| color == 2)
    }

    proptest! {
        #[test]
        fn arbitrary_small_candidates_match_an_independent_graph_oracle(
            raw_targets in prop::collection::vec(prop::option::of(0_usize..32), 1..16),
            raw_roots in prop::collection::vec(0_usize..32, 1..8),
        ) {
            let proof = super::super::execution_word_proof();
            let object_count = raw_targets.len();
            let targets = raw_targets
                .into_iter()
                .map(|target| target.map(|target| target % object_count))
                .collect::<Vec<_>>();
            let roots = raw_roots
                .into_iter()
                .map(|root| root % object_count)
                .collect::<Vec<_>>();

            let mut words = Vec::with_capacity(object_count * 2);
            let mut starts = Vec::with_capacity(object_count);
            for (index, target) in targets.iter().copied().enumerate() {
                starts.push(object(&proof, index * 2, FragmentObjectShape::Tuple));
                words.push(proof.fragment_header(ObjectKind::Tuple, 1).unwrap());
                words.push(match target {
                    Some(target) => local(
                        &proof,
                        1,
                        target * 2,
                        FragmentRootShape::Boxed,
                    ),
                    None => proof.fragment_nil(),
                });
            }
            let packed_roots = roots
                .iter()
                .copied()
                .map(|root_index| root(
                    &proof,
                    1,
                    root_index * 2,
                    FragmentRootShape::Boxed,
                ))
                .collect();
            let result = candidate(
                &proof,
                vec![segment(&proof, 1, words, starts, 0)],
                packed_roots,
            )
            .seal();

            prop_assert_eq!(result.is_ok(), oracle_accepts(&targets, &roots));
            if let Err(error) = result {
                prop_assert!(matches!(
                    error.reason(),
                    StructuralFragmentSealRejection::Cycle
                        | StructuralFragmentSealRejection::UnreachableObject
                ));
            }
        }

        #[test]
        fn canonical_bignum_limb_vectors_round_trip_without_owner_surrogates(
            negative in any::<bool>(),
            mut limbs in prop::collection::vec(any::<u64>(), 1..8),
        ) {
            let proof = super::super::execution_word_proof();
            *limbs.last_mut().unwrap() |= 1;
            if limbs.len() == 1 {
                let limit = if negative {
                    SMALL_MIN.unsigned_abs()
                } else {
                    SMALL_MAX as u64
                };
                limbs[0] = limbs[0].max(limit + 1);
            }
            let sign = if negative {
                FragmentBigIntSign::Negative
            } else {
                FragmentBigIntSign::Positive
            };
            let payload_words = u64::try_from(limbs.len() + 1).unwrap();
            let mut words = Vec::with_capacity(limbs.len() + 2);
            words.push(proof.fragment_header(ObjectKind::BigInt, payload_words).unwrap());
            words.push(proof.fragment_bigint_sign(sign));
            words.extend(
                limbs
                    .iter()
                    .copied()
                    .map(|limb| proof.fragment_bigint_limb(limb)),
            );
            let success = candidate(
                &proof,
                vec![segment(
                    &proof,
                    1,
                    words,
                    vec![object(&proof, 0, FragmentObjectShape::BigInt)],
                    0,
                )],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            )
            .seal()
            .unwrap();
            let (backing, roots) = success
                .into_parts()
                .0
                .into_fragment_backing()
                .unwrap()
                .into_parts();
            let resolved = backing
                .resolve_location(roots.location(NonZeroU32::new(1).unwrap()).unwrap())
                .unwrap();
            let FragmentNumericProjection::BigInt {
                sign: projected_sign,
                limbs: projected_limbs,
            } = backing.numeric_projection(resolved).unwrap()
            else {
                return Err(TestCaseError::fail("bignum projected as float"));
            };
            prop_assert_eq!(projected_sign, sign);
            prop_assert_eq!(projected_limbs.len(), limbs.len());
            for (index, limb) in limbs.iter().copied().enumerate() {
                prop_assert_eq!(projected_limbs.get(index), Some(limb));
            }
        }
    }
}
