//! Canonical source-free semantic terms for Rustler module-load callbacks.

pub use dreamvm_term::{FragmentBigIntSign, FunKind, OwnedTermFunHeader as NifLoadFunHeader};
use dreamvm_term::{MagicPayload, NativeResourceBinaryLease, Pid, Port, Ref, RetainedBinaryRange};
use dreamvm_term::{
    OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
    OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection,
};
use erly_symbols::Atom;
use num_bigint::BigInt;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

#[derive(Debug)]
enum OpenFrameKind {
    Compound {
        expected_children: usize,
    },
    BigInt {
        expected_limbs: usize,
    },
    Binary {
        bit_len: u64,
    },
    NativeRecord {
        expected_field_names: usize,
        expected_children: usize,
    },
}

#[derive(Debug)]
struct OpenFrame {
    node: NifLoadTermNodeId,
    kind: OpenFrameKind,
    observed_children: usize,
    scalar_start: usize,
}

#[derive(Debug, Default)]
struct NifLoadTermDocumentBuilder {
    nodes: Vec<NifLoadTermNode>,
    frames: Vec<OpenFrame>,
    root: Option<NifLoadTermNodeId>,
    limbs: Vec<u64>,
    bytes: Vec<u8>,
    native_field_names: Vec<Atom>,
    native_record_atom_indices: Vec<NativeRecordAtomIndices>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct NativeRecordAtomIndices {
    node: NifLoadTermNodeId,
    fields: Vec<u32>,
    values: Vec<u32>,
}

/// Structural failure while consuming one bounded semantic event stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum NifLoadTermDocumentRejection {
    /// An opaque native resource has no portable load-document representation.
    Resource,
    /// More than one top-level value was emitted.
    MultipleRoots,
    /// A closing event did not match the current open scalar or container.
    Unbalanced,
    /// A container emitted a different number of direct children than declared.
    ChildArity,
    /// A binary chunk exceeded the declared significant-bit length.
    BinaryLength,
    /// Exact output storage could not be reserved.
    Storage,
}

impl NifLoadTermDocumentBuilder {
    fn reserve_for_budget(
        &mut self,
        work_budget: usize,
    ) -> Result<(), NifLoadTermDocumentRejection> {
        let byte_budget = work_budget
            .checked_mul(8)
            .ok_or(NifLoadTermDocumentRejection::Storage)?;
        self.nodes
            .try_reserve(work_budget)
            .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
        self.frames
            .try_reserve(work_budget)
            .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
        self.limbs
            .try_reserve(work_budget)
            .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
        self.bytes
            .try_reserve(byte_budget)
            .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
        self.native_field_names
            .try_reserve(work_budget)
            .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
        self.native_record_atom_indices
            .try_reserve(work_budget)
            .map_err(|_| NifLoadTermDocumentRejection::Storage)
    }

    fn push_node(
        &mut self,
        kind: NifLoadTermNodeKind,
    ) -> Result<NifLoadTermNodeId, NifLoadTermDocumentRejection> {
        let parent = self.frames.last().map(|frame| frame.node);
        let node = NifLoadTermNodeId(self.nodes.len());
        self.nodes.push(NifLoadTermNode {
            kind,
            parent,
            first_child: None,
            last_child: None,
            next_sibling: None,
        });
        if let Some(parent) = parent {
            let last = self.nodes[parent.0].last_child;
            if let Some(last) = last {
                self.nodes[last.0].next_sibling = Some(node);
            } else {
                self.nodes[parent.0].first_child = Some(node);
            }
            self.nodes[parent.0].last_child = Some(node);
            self.frames
                .last_mut()
                .expect("a parent node has one open frame")
                .observed_children += 1;
        } else if self.root.replace(node).is_some() {
            return Err(NifLoadTermDocumentRejection::MultipleRoots);
        }
        Ok(node)
    }

    fn begin(
        &mut self,
        kind: NifLoadTermNodeKind,
        frame: OpenFrameKind,
    ) -> Result<(), NifLoadTermDocumentRejection> {
        let node = self.push_node(kind)?;
        let scalar_start = match frame {
            OpenFrameKind::BigInt { .. } => self.limbs.len(),
            OpenFrameKind::Binary { .. } => self.bytes.len(),
            OpenFrameKind::NativeRecord { .. } => self.native_field_names.len(),
            OpenFrameKind::Compound { .. } => 0,
        };
        self.frames.push(OpenFrame {
            node,
            kind: frame,
            observed_children: 0,
            scalar_start,
        });
        Ok(())
    }

    fn finish(mut self) -> Result<NifLoadTermDocument, NifLoadTermDocumentRejection> {
        if !self.frames.is_empty() {
            return Err(NifLoadTermDocumentRejection::Unbalanced);
        }
        let root = self.root.ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
        self.nodes.shrink_to_fit();
        self.limbs.shrink_to_fit();
        self.bytes.shrink_to_fit();
        self.native_field_names.shrink_to_fit();
        let mut document = NifLoadTermDocument::from_bounded_visit(NifLoadTermDocumentParts {
            nodes: self.nodes,
            root,
            limbs: self.limbs,
            bytes: self.bytes,
            native_field_names: self.native_field_names,
        });
        document.native_record_atom_indices = self.native_record_atom_indices;
        Ok(document)
    }
}

impl OwnedTermBoundedVisitor for NifLoadTermDocumentBuilder {
    type Error = NifLoadTermDocumentRejection;

    fn wants_retained_binary(&self) -> bool {
        true
    }

    fn retain_binary(&mut self, range: RetainedBinaryRange) -> Result<bool, Self::Error> {
        self.push_node(NifLoadTermNodeKind::RetainedBinary(range))?;
        Ok(true)
    }

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermBoundedVisitEvent::Resource => {
                return Err(NifLoadTermDocumentRejection::Resource);
            }
            OwnedTermBoundedVisitEvent::Small(value) => {
                self.push_node(NifLoadTermNodeKind::Small(value))?;
            }
            OwnedTermBoundedVisitEvent::Atom(atom) => {
                self.push_node(NifLoadTermNodeKind::Atom(atom))?;
            }
            OwnedTermBoundedVisitEvent::Nil => {
                self.push_node(NifLoadTermNodeKind::Nil)?;
            }
            OwnedTermBoundedVisitEvent::Float(value) => {
                self.push_node(NifLoadTermNodeKind::Float(value.to_bits()))?;
            }
            OwnedTermBoundedVisitEvent::BeginBigInt { sign, limb_count } => {
                let start = self.limbs.len();
                self.begin(
                    NifLoadTermNodeKind::BigInt {
                        sign,
                        limbs: NifLoadTermRange::new(start, start),
                    },
                    OpenFrameKind::BigInt {
                        expected_limbs: limb_count,
                    },
                )?;
            }
            OwnedTermBoundedVisitEvent::BigIntLimb(limb) => {
                let Some(frame) = self.frames.last() else {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::BigInt { .. }) {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                }
                self.limbs.push(limb);
            }
            OwnedTermBoundedVisitEvent::EndBigInt => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
                let OpenFrameKind::BigInt { expected_limbs } = frame.kind else {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                };
                let end = self.limbs.len();
                if end.saturating_sub(frame.scalar_start) != expected_limbs {
                    return Err(NifLoadTermDocumentRejection::ChildArity);
                }
                let NifLoadTermNodeKind::BigInt { limbs, .. } = &mut self.nodes[frame.node.0].kind
                else {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                };
                *limbs = NifLoadTermRange::new(frame.scalar_start, end);
            }
            OwnedTermBoundedVisitEvent::Reference(value) => {
                self.push_node(NifLoadTermNodeKind::Reference(value))?;
            }
            OwnedTermBoundedVisitEvent::Port(value) => {
                self.push_node(NifLoadTermNodeKind::Port(value))?;
            }
            OwnedTermBoundedVisitEvent::Pid(value) => {
                self.push_node(NifLoadTermNodeKind::Pid(value))?;
            }
            OwnedTermBoundedVisitEvent::BeginBinary { bit_len, .. } => {
                let start = self.bytes.len();
                self.begin(
                    NifLoadTermNodeKind::Binary {
                        bytes: NifLoadTermRange::new(start, start),
                        bit_len,
                    },
                    OpenFrameKind::Binary { bit_len },
                )?;
            }
            OwnedTermBoundedVisitEvent::BinaryChunk { bits, width } => {
                let Some(frame) = self.frames.last() else {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::Binary { .. }) || width == 0 || width > 64 {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                }
                let byte_count = usize::from(width).div_ceil(8);
                self.bytes
                    .extend_from_slice(&bits.to_be_bytes()[..byte_count]);
            }
            OwnedTermBoundedVisitEvent::EndBinary => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
                let OpenFrameKind::Binary { bit_len } = frame.kind else {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                };
                let byte_count = usize::try_from(bit_len.div_ceil(8))
                    .map_err(|_| NifLoadTermDocumentRejection::BinaryLength)?;
                let end = self.bytes.len();
                if end.saturating_sub(frame.scalar_start) != byte_count {
                    return Err(NifLoadTermDocumentRejection::BinaryLength);
                }
                let NifLoadTermNodeKind::Binary { bytes, .. } = &mut self.nodes[frame.node.0].kind
                else {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                };
                *bytes = NifLoadTermRange::new(frame.scalar_start, end);
            }
            OwnedTermBoundedVisitEvent::BeginTuple { arity } => self.begin(
                NifLoadTermNodeKind::Tuple { arity },
                OpenFrameKind::Compound {
                    expected_children: arity,
                },
            )?,
            OwnedTermBoundedVisitEvent::BeginCons => self.begin(
                NifLoadTermNodeKind::Cons,
                OpenFrameKind::Compound {
                    expected_children: 2,
                },
            )?,
            OwnedTermBoundedVisitEvent::BeginMap { pair_count } => self.begin(
                NifLoadTermNodeKind::Map { pair_count },
                OpenFrameKind::Compound {
                    expected_children: pair_count
                        .checked_mul(2)
                        .ok_or(NifLoadTermDocumentRejection::ChildArity)?,
                },
            )?,
            OwnedTermBoundedVisitEvent::BeginFun(header) => {
                let expected_children = header.env_len;
                self.begin(
                    NifLoadTermNodeKind::Fun(header),
                    OpenFrameKind::Compound { expected_children },
                )?;
            }
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => {
                let start = self.native_field_names.len();
                let mut fields = Vec::new();
                let mut values = Vec::new();
                fields
                    .try_reserve_exact(field_count)
                    .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
                values
                    .try_reserve_exact(field_count)
                    .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
                self.begin(
                    NifLoadTermNodeKind::NativeRecord {
                        module,
                        name,
                        is_exported,
                        field_names: NifLoadTermRange::new(start, start),
                    },
                    OpenFrameKind::NativeRecord {
                        expected_field_names: field_count,
                        expected_children: field_count,
                    },
                )?;
                self.native_record_atom_indices
                    .push(NativeRecordAtomIndices {
                        node: self
                            .frames
                            .last()
                            .ok_or(NifLoadTermDocumentRejection::Unbalanced)?
                            .node,
                        fields,
                        values,
                    });
            }
            OwnedTermBoundedVisitEvent::NativeRecordField {
                atom,
                atom_table_index,
            } => {
                let Some(frame) = self.frames.last() else {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::NativeRecord { .. }) {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                }
                self.native_field_names.push(atom);
                let indices = self
                    .native_record_atom_indices
                    .iter_mut()
                    .rev()
                    .find(|indices| indices.node == frame.node)
                    .ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
                if indices.fields.len() == indices.fields.capacity() {
                    return Err(NifLoadTermDocumentRejection::ChildArity);
                }
                indices.fields.push(atom_table_index);
            }
            OwnedTermBoundedVisitEvent::NativeRecordValue { atom_table_index } => {
                let frame = self
                    .frames
                    .last()
                    .ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
                let indices = self
                    .native_record_atom_indices
                    .iter_mut()
                    .rev()
                    .find(|indices| indices.node == frame.node)
                    .ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
                if indices.values.len() == indices.values.capacity() {
                    return Err(NifLoadTermDocumentRejection::ChildArity);
                }
                indices.values.push(atom_table_index);
            }
            OwnedTermBoundedVisitEvent::End => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
                let expected_children = match frame.kind {
                    OpenFrameKind::Compound { expected_children } => expected_children,
                    OpenFrameKind::NativeRecord {
                        expected_field_names,
                        expected_children,
                    } => {
                        let end = frame
                            .scalar_start
                            .checked_add(expected_field_names)
                            .ok_or(NifLoadTermDocumentRejection::Storage)?;
                        let indices = self
                            .native_record_atom_indices
                            .iter_mut()
                            .find(|indices| indices.node == frame.node)
                            .ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
                        // Ordinary cursors emit definition-order children
                        // without value announcements. Their field indices
                        // already describe those children exactly.
                        if indices.values.is_empty() {
                            indices.values.extend_from_slice(&indices.fields);
                        }
                        if end > self.native_field_names.len()
                            || indices.fields.len() != expected_field_names
                            || indices.values.len() != expected_children
                        {
                            return Err(NifLoadTermDocumentRejection::ChildArity);
                        }
                        // The source visitor emits values by VM atom index.
                        // Canonical document children follow field definition
                        // order, as comparison and destination encoding do.
                        let mut emitted = Vec::new();
                        let mut ordered = Vec::new();
                        emitted
                            .try_reserve_exact(expected_children)
                            .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
                        ordered
                            .try_reserve_exact(expected_children)
                            .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
                        let mut child = self.nodes[frame.node.0].first_child;
                        while let Some(node) = child {
                            emitted.push(node);
                            child = self.nodes[node.0].next_sibling;
                        }
                        if emitted.len() != expected_children {
                            return Err(NifLoadTermDocumentRejection::ChildArity);
                        }
                        for field in &indices.fields {
                            let ordinal = indices
                                .values
                                .iter()
                                .position(|value| value == field)
                                .ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
                            ordered.push(emitted[ordinal]);
                        }
                        for (ordinal, node) in ordered.iter().enumerate() {
                            self.nodes[node.0].next_sibling = ordered.get(ordinal + 1).copied();
                        }
                        self.nodes[frame.node.0].first_child = ordered.first().copied();
                        self.nodes[frame.node.0].last_child = ordered.last().copied();
                        indices.values.copy_from_slice(&indices.fields);
                        let NifLoadTermNodeKind::NativeRecord { field_names, .. } =
                            &mut self.nodes[frame.node.0].kind
                        else {
                            return Err(NifLoadTermDocumentRejection::Unbalanced);
                        };
                        *field_names = NifLoadTermRange::new(frame.scalar_start, end);
                        expected_children
                    }
                    OpenFrameKind::BigInt { .. } | OpenFrameKind::Binary { .. } => {
                        return Err(NifLoadTermDocumentRejection::Unbalanced);
                    }
                };
                if frame.observed_children != expected_children {
                    return Err(NifLoadTermDocumentRejection::ChildArity);
                }
            }
        }
        Ok(())
    }
}

/// One stable node identity in a [`NifLoadTermDocument`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NifLoadTermNodeId(pub usize);

/// One checked half-open range into document-owned scalar storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NifLoadTermRange {
    /// Inclusive start index.
    pub start: usize,
    /// Exclusive end index.
    pub end: usize,
}

impl NifLoadTermRange {
    /// Construct one half-open range.
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    fn into_range(self) -> std::ops::Range<usize> {
        self.start..self.end
    }
}

/// Scalar or compound family retained in a source-free semantic document.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NifLoadTermNodeKind {
    /// Canonical signed i60 integer.
    Small(i64),
    /// Canonical atom identity.
    Atom(Atom),
    /// Empty list.
    Nil,
    /// Canonical finite float.
    Float(u64),
    /// Signed-magnitude bignum.
    BigInt {
        /// Magnitude sign.
        sign: FragmentBigIntSign,
        /// Range in the document's limb storage.
        limbs: NifLoadTermRange,
    },
    /// Exact reference identity.
    Reference(Ref),
    /// Exact port identity.
    Port(Port),
    /// Exact process identity.
    Pid(Pid),
    /// Canonical binary or partial bitstring.
    Binary {
        /// Range in the document's byte storage.
        bytes: NifLoadTermRange,
        /// Exact significant-bit count.
        bit_len: u64,
    },
    /// Exact immutable binary window retaining its original allocation.
    RetainedBinary(RetainedBinaryRange),
    /// Tuple with `arity` direct children.
    Tuple {
        /// Exact direct-child count.
        arity: usize,
    },
    /// Cons cell with exactly two direct children.
    Cons,
    /// Map with key and value children in source pair order.
    ///
    /// Semantic comparison, hashing, and destination materialization derive
    /// canonical exact-key order before observing or publishing the map.
    Map {
        /// Exact key-value pair count.
        pair_count: usize,
    },
    /// Fun with environment children.
    Fun(NifLoadFunHeader),
    /// Native record with definition-order field children.
    NativeRecord {
        /// Defining module.
        module: Atom,
        /// Record name.
        name: Atom,
        /// Whether the record is exported.
        is_exported: bool,
        /// Range in the document's definition-order field-name storage.
        field_names: NifLoadTermRange,
    },
}

/// One node and its source-free wire-order links.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NifLoadTermNode {
    /// Semantic family and scalar metadata.
    pub kind: NifLoadTermNodeKind,
    /// Enclosing compound, when present.
    pub parent: Option<NifLoadTermNodeId>,
    /// First direct child in wire order.
    pub first_child: Option<NifLoadTermNodeId>,
    /// Last direct child in wire order.
    pub last_child: Option<NifLoadTermNodeId>,
    /// Next child of the same parent.
    pub next_sibling: Option<NifLoadTermNodeId>,
}

/// Complete output of one validated bounded semantic visit.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NifLoadTermDocumentParts {
    /// Dense preorder node storage.
    pub nodes: Vec<NifLoadTermNode>,
    /// Sole graph root.
    pub root: NifLoadTermNodeId,
    /// Shared bignum limb storage.
    pub limbs: Vec<u64>,
    /// Shared binary byte storage.
    pub bytes: Vec<u8>,
    /// Definition-order native-record field names.
    pub native_field_names: Vec<Atom>,
}

/// Immutable, source-free load-info graph for one Rustler init callback.
///
/// The document contains semantic identities and host storage only. It owns no
/// process word, RegionSet, Fragment, Store, module owner, or callback borrow.
/// The bounded semantic visitor checks topology and scalar extents before it
/// seals its parts. [`Self::from_bounded_visit`] itself performs no check
/// beyond a debug assertion on the root: a caller assembling parts by hand
/// owns their validity, and [`Self::scalar`] covers the one-node case.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NifLoadTermDocument {
    nodes: Vec<NifLoadTermNode>,
    root: NifLoadTermNodeId,
    limbs: Vec<u64>,
    bytes: Vec<u8>,
    native_field_names: Vec<Atom>,
    native_record_atom_indices: Vec<NativeRecordAtomIndices>,
}

/// One source-free semantic term rooted in a Rustler call arena.
///
/// A selected call never materializes an owning DREAM term. Instead every
/// call-scoped handle names one immutable node in this host-only graph. A node
/// projected from callback input retains the canonical bounded document and
/// its validated node ordinal; callback constructors add immutable scalar or
/// tuple nodes around those projections without copying the input graph.
///
/// The graph is `Send + Sync` and contains no process word, heap owner, module
/// owner, or runtime capability. A scheduler may therefore retain an exact
/// root across a deferred NIF effect and build it into the destination process
/// only after the effect reaches the caller's owner.
#[derive(Clone)]
#[doc(hidden)]
pub enum NifCallTermDocument {
    /// Arbitrary-precision integer.
    Integer(BigInt),
    /// Canonical atom identity.
    Atom(Atom),
    /// Canonical finite float bits.
    Float(u64),
    /// Whole-byte immutable binary storage.
    Binary(Arc<[u8]>),
    /// Whole-byte binary retaining one exact native-resource allocation.
    NativeResourceBinary(NativeResourceBinaryLease),
    /// Exact immutable binary window retaining its original allocation.
    RetainedBinary(RetainedBinaryRange),
    /// Canonical process identity.
    Pid(Pid),
    /// Canonical Port identity retained as the actual callback subject.
    Port(Port),
    /// Canonical ordinary reference identity.
    Reference(Ref),
    /// Canonical reference identity retaining one exact native resource edge.
    MagicReference {
        /// Identity compared with ordinary BEAM references.
        identity: Ref,
        /// Resource edge retained until selected destination installation.
        payload: MagicPayload,
    },
    /// Tuple fields in source order.
    Tuple(Vec<Arc<Self>>),
    /// One list cell with its exact head and tail.
    Cons(Arc<Self>, Arc<Self>),
    /// A flat list spine with an exact final tail.
    FlatList(NifCallFlatList),
    /// Map pairs; exact duplicates retain the last supplied value.
    Map(Vec<(Arc<Self>, Arc<Self>)>),
    /// Empty list.
    Nil,
    /// Validated root in the canonical bounded semantic document.
    Bounded {
        /// Immutable semantic document.
        document: Arc<NifLoadTermDocument>,
        /// Exact node in `document`.
        node: NifLoadTermNodeId,
    },
}

/// Dropping owned children recursively would overflow the native stack on a
/// long `Cons` chain or deep nesting, so a node hands its composite children
/// to a heap worklist and leaves placeholders behind. Each node then drops
/// with at most one level of recursion.
impl Drop for NifCallTermDocument {
    fn drop(&mut self) {
        let mut pending = Vec::new();
        let mut placeholder = None;
        self.detach_composite_children(&mut pending, &mut placeholder);
        while let Some(mut node) = pending.pop() {
            if let Some(owned) = Arc::get_mut(&mut node) {
                owned.detach_composite_children(&mut pending, &mut placeholder);
            }
        }
    }
}

impl NifCallTermDocument {
    fn detach_composite_children(
        &mut self,
        pending: &mut Vec<Arc<Self>>,
        placeholder: &mut Option<Arc<Self>>,
    ) {
        let mut detach = |child: &mut Arc<Self>| {
            if matches!(
                **child,
                Self::Tuple(_) | Self::Cons(..) | Self::FlatList(_) | Self::Map(_)
            ) {
                let nil = placeholder.get_or_insert_with(|| Arc::new(Self::Nil));
                pending.push(std::mem::replace(child, Arc::clone(nil)));
            }
        };
        match self {
            Self::Tuple(fields) => fields.iter_mut().for_each(&mut detach),
            Self::Cons(head, tail) => {
                detach(head);
                detach(tail);
            }
            Self::FlatList(list) => {
                detach(&mut list.tail);
                if let Some(heads) = Arc::get_mut(&mut list.heads) {
                    heads.iter_mut().for_each(&mut detach);
                }
            }
            Self::Map(pairs) => {
                for (key, value) in pairs {
                    detach(key);
                    detach(value);
                }
            }
            _ => {}
        }
    }
}

/// One opaque flat list view; only document constructors choose its offset.
#[derive(Clone)]
#[doc(hidden)]
pub struct NifCallFlatList {
    heads: Arc<[Arc<NifCallTermDocument>]>,
    offset: usize,
    tail: Arc<NifCallTermDocument>,
}

impl NifCallFlatList {
    /// Heads remaining in this view, in source order.
    #[must_use]
    pub fn remaining_heads(&self) -> &[Arc<NifCallTermDocument>] {
        &self.heads[self.offset..]
    }

    /// Exact final tail after the remaining heads.
    #[must_use]
    pub fn final_tail(&self) -> &NifCallTermDocument {
        &self.tail
    }
}

impl NifCallTermDocument {
    /// Construct one list cell without projecting a process-owned term.
    #[must_use]
    pub fn cons(head: Arc<Self>, tail: Arc<Self>) -> Self {
        Self::Cons(head, tail)
    }

    /// Construct a list without a recursive allocation or drop chain.
    #[must_use]
    pub fn flat_list(heads: Vec<Arc<Self>>, tail: Arc<Self>) -> Self {
        Self::FlatList(NifCallFlatList {
            heads: Arc::from(heads),
            offset: 0,
            tail,
        })
    }

    /// Construct a map without projecting a process-owned term.
    ///
    /// Keys are compared by exact BEAM term identity. Repeated keys retain
    /// the last supplied value, as map construction does in the VM.
    #[must_use]
    pub fn map(mut pairs: Vec<(Arc<Self>, Arc<Self>)>) -> Self {
        pairs.sort_by(|left, right| left.0.cmp(&right.0));
        pairs.dedup_by(|right, left| {
            if left.0 == right.0 {
                left.1 = Arc::clone(&right.1);
                true
            } else {
                false
            }
        });
        Self::Map(pairs)
    }

    /// An empty flat list is its tail; every projection reads through it.
    fn normalized(&self) -> &Self {
        let mut current = self;
        while let Self::FlatList(list) = current {
            if !list.remaining_heads().is_empty() {
                break;
            }
            current = &list.tail;
        }
        current
    }

    /// Semantic family name independent of the document representation.
    #[must_use]
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Integer(_) => "integer",
            Self::Atom(_) => "atom",
            Self::Float(_) => "float",
            Self::Binary(_) | Self::NativeResourceBinary(_) | Self::RetainedBinary(_) => "binary",
            Self::Pid(_) => "pid",
            Self::Port(_) => "port",
            Self::Reference(_) | Self::MagicReference { .. } => "reference",
            Self::Tuple(_) => "tuple",
            Self::Cons(_, _) => "cons",
            Self::FlatList(list) => {
                if !list.remaining_heads().is_empty() {
                    "cons"
                } else {
                    list.tail.kind_name()
                }
            }
            Self::Map(_) => "map",
            Self::Nil => "nil",
            Self::Bounded { document, node } => document.kind_name(*node),
        }
    }

    /// Project an integer independent of the document representation.
    #[must_use]
    pub fn integer_value(&self) -> Option<BigInt> {
        match self.normalized() {
            Self::Integer(value) => Some(value.clone()),
            Self::Bounded { document, node } => match document.kind(*node)? {
                NifLoadTermNodeKind::Small(value) => Some(BigInt::from(*value)),
                NifLoadTermNodeKind::BigInt { sign, limbs } => {
                    Some(bigint_from_limbs(*sign, document.limbs(*limbs)?))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Project a canonical atom independent of the document representation.
    #[must_use]
    pub fn atom(&self) -> Option<&Atom> {
        match self.normalized() {
            Self::Atom(atom) => Some(atom),
            Self::Bounded { document, node } => match document.kind(*node)? {
                NifLoadTermNodeKind::Atom(atom) => Some(atom),
                _ => None,
            },
            _ => None,
        }
    }

    /// Project a whole-byte binary independent of backing ownership.
    #[must_use]
    pub fn binary_bytes(&self) -> Option<&[u8]> {
        match self.normalized() {
            Self::Binary(bytes) => Some(bytes),
            Self::NativeResourceBinary(lease) => Some(lease.as_slice()),
            Self::RetainedBinary(range) if range.bit_len().is_multiple_of(8) => Some(range.bytes()),
            Self::Bounded { document, node } => match document.kind(*node)? {
                NifLoadTermNodeKind::Binary { bytes, bit_len } if bit_len.is_multiple_of(8) => {
                    document.bytes(*bytes)
                }
                NifLoadTermNodeKind::RetainedBinary(range) if range.bit_len().is_multiple_of(8) => {
                    Some(range.bytes())
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Borrow the resource association retained by this binary value.
    ///
    /// Checked small subranges have ordinary copied-binary semantics and do
    /// not expose their parent's resource association.
    #[must_use]
    pub fn native_resource_binary_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self.normalized() {
            Self::NativeResourceBinary(lease) => Some(lease),
            Self::RetainedBinary(range) => range.native_resource_lease(),
            Self::Bounded { document, node } => match document.kind(*node)? {
                NifLoadTermNodeKind::RetainedBinary(range) => range.native_resource_lease(),
                _ => None,
            },
            _ => None,
        }
    }

    /// Project a canonical local or remote pid.
    #[must_use]
    pub fn pid(&self) -> Option<&Pid> {
        match self.normalized() {
            Self::Pid(pid) => Some(pid),
            Self::Bounded { document, node } => match document.kind(*node)? {
                NifLoadTermNodeKind::Pid(pid) => Some(pid),
                _ => None,
            },
            _ => None,
        }
    }

    /// Project a canonical ordinary reference.
    #[must_use]
    pub fn reference(&self) -> Option<&Ref> {
        match self.normalized() {
            Self::Reference(reference) => Some(reference),
            Self::MagicReference { identity, .. } => Some(identity),
            Self::Bounded { document, node } => match document.kind(*node)? {
                NifLoadTermNodeKind::Reference(reference) => Some(reference),
                _ => None,
            },
            _ => None,
        }
    }

    /// Project tuple arity independent of the document representation.
    #[must_use]
    pub fn tuple_arity(&self) -> Option<usize> {
        match self.normalized() {
            Self::Tuple(fields) => Some(fields.len()),
            Self::Bounded { document, node } => match document.kind(*node)? {
                NifLoadTermNodeKind::Tuple { arity } => Some(*arity),
                _ => None,
            },
            _ => None,
        }
    }

    /// Project one tuple field as another immutable call document.
    #[must_use]
    pub fn tuple_field(&self, index: usize) -> Option<Arc<Self>> {
        match self.normalized() {
            Self::Tuple(fields) => fields.get(index).cloned(),
            Self::Bounded { document, node }
                if matches!(document.kind(*node)?, NifLoadTermNodeKind::Tuple { .. }) =>
            {
                Some(Arc::new(Self::Bounded {
                    document: Arc::clone(document),
                    node: document.child_at(*node, index)?,
                }))
            }
            _ => None,
        }
    }

    /// Project one list cell as immutable call documents.
    #[must_use]
    pub fn cons_head_tail(&self) -> Option<(Arc<Self>, Arc<Self>)> {
        match self {
            Self::Cons(head, tail) => Some((Arc::clone(head), Arc::clone(tail))),
            Self::FlatList(list) => {
                let Some(head) = list.heads.get(list.offset) else {
                    return list.tail.cons_head_tail();
                };
                let head = Arc::clone(head);
                let next = list.offset.checked_add(1)?;
                let tail = if next == list.heads.len() {
                    Arc::clone(&list.tail)
                } else {
                    Arc::new(Self::FlatList(NifCallFlatList {
                        heads: Arc::clone(&list.heads),
                        offset: next,
                        tail: Arc::clone(&list.tail),
                    }))
                };
                Some((head, tail))
            }
            Self::Bounded { document, node }
                if matches!(document.kind(*node)?, NifLoadTermNodeKind::Cons) =>
            {
                let child = |index| {
                    Some(Arc::new(Self::Bounded {
                        document: Arc::clone(document),
                        node: document.child_at(*node, index)?,
                    }))
                };
                Some((child(0)?, child(1)?))
            }
            _ => None,
        }
    }

    /// Project the number of exact map pairs.
    #[must_use]
    pub fn map_pair_count(&self) -> Option<usize> {
        match self.normalized() {
            Self::Map(pairs) => Some(pairs.len()),
            Self::Bounded { document, node } => document.map_pair_count(*node),
            _ => None,
        }
    }

    /// Lend all pairs of one validated immutable map in original wire order.
    ///
    /// An empty map yields an empty iterator; a non-map returns `None`.
    /// Each item is one original ordinal projection attempt: malformed child
    /// links yield `None` without truncating the remaining attempts. A valid
    /// pair retains the same two child document owners as [`Self::map_pair`].
    /// Iteration does not sort or collapse duplicate keys, and an early-stopped
    /// iterator does not project later pairs.
    #[doc(hidden)]
    #[inline]
    pub fn map_pairs(
        &self,
    ) -> Option<impl ExactSizeIterator<Item = Option<(Arc<Self>, Arc<Self>)>> + '_> {
        #[cfg(not(feature = "bounded-sibling-cursors"))]
        {
            Some((0..self.map_pair_count()?).map(move |index| self.map_pair(index)))
        }
        #[cfg(feature = "bounded-sibling-cursors")]
        {
            match self {
                Self::Map(pairs) => Some(NifCallMapPairs::Constructed(pairs.iter())),
                Self::Bounded { document, node } => Some(NifCallMapPairs::Bounded {
                    document,
                    next: document.first_child(*node),
                    remaining: document.map_pair_count(*node)?,
                }),
                _ => None,
            }
        }
    }

    /// Project one map pair as immutable call documents.
    #[must_use]
    pub fn map_pair(&self, index: usize) -> Option<(Arc<Self>, Arc<Self>)> {
        match self.normalized() {
            Self::Map(pairs) => pairs.get(index).cloned(),
            Self::Bounded { document, node } if index < document.map_pair_count(*node)? => {
                let key_index = index.checked_mul(2)?;
                let child = |index| {
                    Some(Arc::new(Self::Bounded {
                        document: Arc::clone(document),
                        node: document.child_at(*node, index)?,
                    }))
                };
                Some((child(key_index)?, child(key_index.checked_add(1)?)?))
            }
            _ => None,
        }
    }
}

#[cfg(feature = "bounded-sibling-cursors")]
enum NifCallMapPairs<'a> {
    Constructed(std::slice::Iter<'a, (Arc<NifCallTermDocument>, Arc<NifCallTermDocument>)>),
    Bounded {
        document: &'a Arc<NifLoadTermDocument>,
        next: Option<NifLoadTermNodeId>,
        remaining: usize,
    },
}

#[cfg(feature = "bounded-sibling-cursors")]
impl Iterator for NifCallMapPairs<'_> {
    type Item = Option<(Arc<NifCallTermDocument>, Arc<NifCallTermDocument>)>;

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = match self {
            Self::Constructed(pairs) => pairs.len(),
            Self::Bounded { remaining, .. } => *remaining,
        };
        (remaining, Some(remaining))
    }

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Constructed(pairs) => pairs.next().cloned().map(Some),
            Self::Bounded {
                document,
                next,
                remaining,
            } => {
                if *remaining == 0 {
                    return None;
                }
                let key = *next;
                let value = key.and_then(|key| document.next_sibling(key));
                *next = value.and_then(|value| document.next_sibling(value));
                *remaining -= 1;
                Some(key.zip(value).map(|(key, value)| {
                    (
                        Arc::new(NifCallTermDocument::Bounded {
                            document: Arc::clone(document),
                            node: key,
                        }),
                        Arc::new(NifCallTermDocument::Bounded {
                            document: Arc::clone(document),
                            node: value,
                        }),
                    )
                }))
            }
        }
    }
}

#[cfg(feature = "bounded-sibling-cursors")]
impl ExactSizeIterator for NifCallMapPairs<'_> {}

/// Assemble one signed integer from little-endian 64-bit limbs.
#[doc(hidden)]
pub fn bigint_from_limbs(sign: FragmentBigIntSign, limbs: &[u64]) -> BigInt {
    let mut value = BigInt::from(0_u8);
    for limb in limbs.iter().rev() {
        value = (value << 64) + BigInt::from(*limb);
    }
    if matches!(sign, FragmentBigIntSign::Negative) {
        value = -value;
    }
    value
}

/// Normalized structural view over a NIF call term document.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum NifCallDocumentView<'a> {
    Call(&'a NifCallTermDocument),
    FlatList(&'a [Arc<NifCallTermDocument>], &'a NifCallTermDocument),
    Bounded(&'a NifLoadTermDocument, NifLoadTermNodeId),
}

pub(crate) type NifCallSemanticRef<'a> = NifCallDocumentView<'a>;

enum NifCallSemanticKind<'a> {
    Integer(Cow<'a, BigInt>),
    Float(u64),
    Atom(&'a Atom),
    Reference(&'a Ref),
    Fun(&'a NifLoadFunHeader),
    Port(&'a Port),
    Pid(&'a Pid),
    Tuple(usize),
    NativeRecord {
        module: &'a Atom,
        name: &'a Atom,
        is_exported: bool,
        field_names: &'a [Atom],
    },
    Map(usize),
    Nil,
    Cons,
    Binary {
        bytes: &'a [u8],
        bit_len: u64,
    },
}

impl NifCallSemanticKind<'_> {
    fn rank(&self) -> u8 {
        match self {
            Self::Integer(_) | Self::Float(_) => 0,
            Self::Atom(_) => 1,
            Self::Reference(_) => 2,
            Self::Fun(_) => 3,
            Self::Port(_) => 4,
            Self::Pid(_) => 5,
            Self::Tuple(_) => 6,
            Self::NativeRecord { .. } => 7,
            Self::Map(_) => 8,
            Self::Nil => 9,
            Self::Cons => 10,
            Self::Binary { .. } => 11,
        }
    }
}

impl<'a> NifCallDocumentView<'a> {
    pub fn normalize(mut self) -> Self {
        loop {
            match self {
                Self::Call(NifCallTermDocument::Bounded { document, node }) => {
                    return Self::Bounded(document, *node);
                }
                Self::Call(NifCallTermDocument::FlatList(list))
                    if list.remaining_heads().is_empty() =>
                {
                    self = Self::Call(list.final_tail());
                }
                Self::FlatList([], tail) => self = Self::Call(tail),
                _ => return self,
            }
        }
    }

    pub fn bounded(self) -> Option<(&'a NifLoadTermDocument, NifLoadTermNodeId)> {
        match self {
            Self::Call(NifCallTermDocument::Bounded { document, node }) => Some((document, *node)),
            Self::Bounded(document, node) => Some((document, node)),
            _ => None,
        }
    }

    pub fn child_count(self) -> Option<usize> {
        if let Self::Call(document) = self {
            match document {
                NifCallTermDocument::Tuple(fields) => {
                    return Some(fields.len());
                }
                NifCallTermDocument::Cons(_, _) => return Some(2),
                NifCallTermDocument::FlatList(list) if !list.remaining_heads().is_empty() => {
                    return Some(2);
                }
                NifCallTermDocument::Map(pairs) => {
                    return pairs.len().checked_mul(2);
                }
                _ => {}
            }
        }
        if matches!(self, Self::FlatList(heads, _) if !heads.is_empty()) {
            return Some(2);
        }
        let (document, node) = self.bounded()?;
        match document.kind(node)? {
            NifLoadTermNodeKind::Tuple { arity } => Some(*arity),
            NifLoadTermNodeKind::Cons => Some(2),
            NifLoadTermNodeKind::Map { pair_count } => pair_count.checked_mul(2),
            NifLoadTermNodeKind::Fun(header) => Some(header.env_len),
            NifLoadTermNodeKind::NativeRecord { field_names, .. } => {
                Some(document.native_field_names(*field_names)?.len())
            }
            _ => None,
        }
    }

    fn kind(self) -> NifCallSemanticKind<'a> {
        match self {
            Self::Call(document) => match document {
                NifCallTermDocument::Integer(value) => {
                    NifCallSemanticKind::Integer(Cow::Borrowed(value))
                }
                NifCallTermDocument::Atom(atom) => NifCallSemanticKind::Atom(atom),
                NifCallTermDocument::Float(bits) => NifCallSemanticKind::Float(*bits),
                NifCallTermDocument::Binary(bytes) => NifCallSemanticKind::Binary {
                    bytes,
                    bit_len: u64::try_from(bytes.len())
                        .unwrap_or(u64::MAX)
                        .saturating_mul(8),
                },
                NifCallTermDocument::NativeResourceBinary(lease) => NifCallSemanticKind::Binary {
                    bytes: lease.as_slice(),
                    bit_len: u64::try_from(lease.as_slice().len())
                        .unwrap_or(u64::MAX)
                        .saturating_mul(8),
                },
                NifCallTermDocument::RetainedBinary(range) => NifCallSemanticKind::Binary {
                    bytes: range.bytes(),
                    bit_len: range.bit_len(),
                },
                NifCallTermDocument::Pid(pid) => NifCallSemanticKind::Pid(pid),
                NifCallTermDocument::Port(port) => NifCallSemanticKind::Port(port),
                NifCallTermDocument::Reference(reference) => {
                    NifCallSemanticKind::Reference(reference)
                }
                NifCallTermDocument::MagicReference { identity, .. } => {
                    NifCallSemanticKind::Reference(identity)
                }
                NifCallTermDocument::Tuple(fields) => NifCallSemanticKind::Tuple(fields.len()),
                NifCallTermDocument::Cons(_, _) => NifCallSemanticKind::Cons,
                NifCallTermDocument::FlatList(list) => {
                    Self::FlatList(list.remaining_heads(), list.final_tail()).kind()
                }
                NifCallTermDocument::Map(pairs) => NifCallSemanticKind::Map(pairs.len()),
                NifCallTermDocument::Nil => NifCallSemanticKind::Nil,
                NifCallTermDocument::Bounded { document, node } => {
                    Self::Bounded(document, *node).kind()
                }
            },
            Self::FlatList(heads, tail) => {
                if heads.is_empty() {
                    Self::Call(tail).kind()
                } else {
                    NifCallSemanticKind::Cons
                }
            }
            Self::Bounded(document, node) => match document
                .kind(node)
                .expect("a bounded callback node belongs to its validated document")
            {
                NifLoadTermNodeKind::Small(value) => {
                    NifCallSemanticKind::Integer(Cow::Owned(BigInt::from(*value)))
                }
                NifLoadTermNodeKind::Atom(atom) => NifCallSemanticKind::Atom(atom),
                NifLoadTermNodeKind::Nil => NifCallSemanticKind::Nil,
                NifLoadTermNodeKind::Float(bits) => NifCallSemanticKind::Float(*bits),
                NifLoadTermNodeKind::BigInt { sign, limbs } => {
                    NifCallSemanticKind::Integer(Cow::Owned(bigint_from_limbs(
                        *sign,
                        document
                            .limbs(*limbs)
                            .expect("a validated bignum range belongs to its document"),
                    )))
                }
                NifLoadTermNodeKind::Reference(reference) => {
                    NifCallSemanticKind::Reference(reference)
                }
                NifLoadTermNodeKind::Port(port) => NifCallSemanticKind::Port(port),
                NifLoadTermNodeKind::Pid(pid) => NifCallSemanticKind::Pid(pid),
                NifLoadTermNodeKind::Binary { bytes, bit_len } => NifCallSemanticKind::Binary {
                    bytes: document
                        .bytes(*bytes)
                        .expect("a validated binary range belongs to its document"),
                    bit_len: *bit_len,
                },
                NifLoadTermNodeKind::RetainedBinary(range) => NifCallSemanticKind::Binary {
                    bytes: range.bytes(),
                    bit_len: range.bit_len(),
                },
                NifLoadTermNodeKind::Tuple { arity } => NifCallSemanticKind::Tuple(*arity),
                NifLoadTermNodeKind::Cons => NifCallSemanticKind::Cons,
                NifLoadTermNodeKind::Map { pair_count } => NifCallSemanticKind::Map(*pair_count),
                NifLoadTermNodeKind::Fun(header) => NifCallSemanticKind::Fun(header),
                NifLoadTermNodeKind::NativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                } => NifCallSemanticKind::NativeRecord {
                    module,
                    name,
                    is_exported: *is_exported,
                    field_names: document
                        .native_field_names(*field_names)
                        .expect("validated record field names belong to their document"),
                },
            },
        }
    }

    pub fn child(self, index: usize) -> Option<Self> {
        match self {
            Self::Call(NifCallTermDocument::Tuple(fields)) => {
                fields.get(index).map(|field| Self::Call(field))
            }
            Self::Call(NifCallTermDocument::Cons(head, tail)) => match index {
                0 => Some(Self::Call(head)),
                1 => Some(Self::Call(tail)),
                _ => None,
            },
            Self::Call(NifCallTermDocument::FlatList(list)) => {
                Self::FlatList(list.remaining_heads(), list.final_tail()).child(index)
            }
            Self::FlatList(heads, tail) => {
                if let Some((head, rest)) = heads.split_first() {
                    match index {
                        0 => Some(Self::Call(head)),
                        1 if rest.is_empty() => Some(Self::Call(tail)),
                        1 => Some(Self::FlatList(rest, tail)),
                        _ => None,
                    }
                } else {
                    Self::Call(tail).child(index)
                }
            }
            Self::Call(NifCallTermDocument::Map(pairs)) => {
                let (key, value) = pairs.get(index / 2)?;
                Some(Self::Call(if index.is_multiple_of(2) {
                    key
                } else {
                    value
                }))
            }
            Self::Call(NifCallTermDocument::Bounded { document, node }) => {
                Some(Self::Bounded(document, document.child_at(*node, index)?))
            }
            Self::Bounded(document, node) => {
                Some(Self::Bounded(document, document.child_at(node, index)?))
            }
            _ => None,
        }
    }
}

// Sequential children remain tied to the original immutable document.
// Constructed documents retain their existing indexed child projection.
#[cfg(feature = "bounded-sibling-cursors")]
enum NifCallChildCursor<'a> {
    Bounded {
        document: &'a NifLoadTermDocument,
        next: Option<NifLoadTermNodeId>,
        remaining: usize,
    },
    Indexed {
        source: NifCallSemanticRef<'a>,
        next: usize,
        count: usize,
    },
}

#[cfg(feature = "bounded-sibling-cursors")]
impl<'a> NifCallChildCursor<'a> {
    fn new(source: NifCallSemanticRef<'a>, count: usize) -> Self {
        match source {
            NifCallSemanticRef::Call(NifCallTermDocument::Bounded { document, node }) => {
                Self::Bounded {
                    document,
                    next: document.first_child(*node),
                    remaining: count,
                }
            }
            NifCallSemanticRef::Bounded(document, node) => Self::Bounded {
                document,
                next: document.first_child(node),
                remaining: count,
            },
            _ => Self::Indexed {
                source,
                next: 0,
                count,
            },
        }
    }

    fn next(&mut self) -> Option<NifCallSemanticRef<'a>> {
        match self {
            Self::Bounded {
                document,
                next,
                remaining,
            } => {
                if *remaining == 0 {
                    return None;
                }
                let node = next.expect("validated compound has every child");
                *next = document.next_sibling(node);
                *remaining -= 1;
                Some(NifCallSemanticRef::Bounded(document, node))
            }
            Self::Indexed {
                source,
                next,
                count,
            } => {
                if *next == *count {
                    return None;
                }
                let child = source
                    .child(*next)
                    .expect("validated compound has every child");
                *next += 1;
                Some(child)
            }
        }
    }
}

type NifCallSemanticPair<'a> = (NifCallSemanticRef<'a>, NifCallSemanticRef<'a>);

fn canonical_map_pairs(
    value: NifCallSemanticRef<'_>,
    pair_count: usize,
) -> Vec<NifCallSemanticPair<'_>> {
    let mut pairs = Vec::with_capacity(pair_count);
    #[cfg(not(feature = "bounded-sibling-cursors"))]
    for index in 0..pair_count {
        pairs.push((
            value
                .child(index.saturating_mul(2))
                .expect("a validated map has every key child"),
            value
                .child(index.saturating_mul(2).saturating_add(1))
                .expect("a validated map has every value child"),
        ));
    }
    #[cfg(feature = "bounded-sibling-cursors")]
    {
        let mut children = NifCallChildCursor::new(value, pair_count.saturating_mul(2));
        for _ in 0..pair_count {
            pairs.push((
                children
                    .next()
                    .expect("a validated map has every key child"),
                children
                    .next()
                    .expect("a validated map has every value child"),
            ));
        }
    }
    pairs.sort_by(|left, right| compare_nif_call_semantics(left.0, right.0));
    let mut read = 0usize;
    let mut write = 0usize;
    while read < pairs.len() {
        let mut last = read;
        while last + 1 < pairs.len()
            && compare_nif_call_semantics(pairs[last].0, pairs[last + 1].0) == Ordering::Equal
        {
            last += 1;
        }
        pairs[write] = pairs[last];
        write += 1;
        read = last + 1;
    }
    pairs.truncate(write);
    pairs
}

fn compare_float_bits(left: u64, right: u64) -> Ordering {
    const SIGN_BIT: u64 = 1 << 63;
    let sortable = |bits: u64| {
        if bits & SIGN_BIT != 0 {
            !bits
        } else {
            bits ^ SIGN_BIT
        }
    };
    sortable(left).cmp(&sortable(right))
}

fn compare_binary_bits(
    left: &[u8],
    left_bit_len: u64,
    right: &[u8],
    right_bit_len: u64,
) -> Ordering {
    let common = left_bit_len.min(right_bit_len);
    for bit in 0..common {
        let byte = usize::try_from(bit / 8).expect("a slice bit index fits usize");
        let shift = 7 - (bit % 8) as u8;
        let ordering = ((left[byte] >> shift) & 1).cmp(&((right[byte] >> shift) & 1));
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left_bit_len.cmp(&right_bit_len)
}

enum NifCallCompareTask<'a> {
    Terms(NifCallSemanticRef<'a>, NifCallSemanticRef<'a>),
    #[cfg(not(feature = "bounded-sibling-cursors"))]
    Children {
        left: NifCallSemanticRef<'a>,
        right: NifCallSemanticRef<'a>,
        next: usize,
        count: usize,
    },
    #[cfg(feature = "bounded-sibling-cursors")]
    Children {
        left: NifCallChildCursor<'a>,
        right: NifCallChildCursor<'a>,
    },
    MapPairs {
        left: Vec<NifCallSemanticPair<'a>>,
        right: Vec<NifCallSemanticPair<'a>>,
        next: usize,
        values: bool,
    },
}

impl<'a> NifCallCompareTask<'a> {
    #[inline]
    fn children(left: NifCallSemanticRef<'a>, right: NifCallSemanticRef<'a>, count: usize) -> Self {
        #[cfg(not(feature = "bounded-sibling-cursors"))]
        {
            Self::Children {
                left,
                right,
                next: 0,
                count,
            }
        }
        #[cfg(feature = "bounded-sibling-cursors")]
        {
            Self::Children {
                left: NifCallChildCursor::new(left, count),
                right: NifCallChildCursor::new(right, count),
            }
        }
    }
}

fn compare_nif_call_semantics(
    left: NifCallSemanticRef<'_>,
    right: NifCallSemanticRef<'_>,
) -> Ordering {
    let mut pending = vec![NifCallCompareTask::Terms(left, right)];
    while let Some(task) = pending.pop() {
        match task {
            NifCallCompareTask::Terms(left, right) => {
                let left_kind = left.kind();
                let right_kind = right.kind();
                let rank = left_kind.rank().cmp(&right_kind.rank());
                if rank != Ordering::Equal {
                    return rank;
                }
                let ordering = match (left_kind, right_kind) {
                    (NifCallSemanticKind::Integer(left), NifCallSemanticKind::Integer(right)) => {
                        left.cmp(&right)
                    }
                    (NifCallSemanticKind::Integer(_), NifCallSemanticKind::Float(_)) => {
                        Ordering::Less
                    }
                    (NifCallSemanticKind::Float(_), NifCallSemanticKind::Integer(_)) => {
                        Ordering::Greater
                    }
                    (NifCallSemanticKind::Float(left), NifCallSemanticKind::Float(right)) => {
                        compare_float_bits(left, right)
                    }
                    (NifCallSemanticKind::Atom(left), NifCallSemanticKind::Atom(right)) => {
                        left.cmp(right)
                    }
                    (
                        NifCallSemanticKind::Reference(left),
                        NifCallSemanticKind::Reference(right),
                    ) => left.cmp(right),
                    (
                        NifCallSemanticKind::Fun(left_header),
                        NifCallSemanticKind::Fun(right_header),
                    ) => {
                        let ordering = match (left_header.kind, right_header.kind) {
                            (FunKind::Local, FunKind::Local) => left_header
                                .module
                                .cmp(&right_header.module)
                                .then_with(|| left_header.index.cmp(&right_header.index))
                                .then_with(|| left_header.old_uniq.cmp(&right_header.old_uniq))
                                .then_with(|| left_header.env_len.cmp(&right_header.env_len)),
                            (FunKind::External, FunKind::External) => left_header
                                .module
                                .cmp(&right_header.module)
                                .then_with(|| left_header.function.cmp(&right_header.function))
                                .then_with(|| left_header.arity.cmp(&right_header.arity)),
                            (FunKind::Local, FunKind::External) => Ordering::Less,
                            (FunKind::External, FunKind::Local) => Ordering::Greater,
                        };
                        if ordering == Ordering::Equal && left_header.kind == FunKind::Local {
                            pending.push(NifCallCompareTask::children(
                                left,
                                right,
                                left_header.env_len,
                            ));
                        }
                        ordering
                    }
                    (NifCallSemanticKind::Port(left), NifCallSemanticKind::Port(right)) => {
                        left.cmp(right)
                    }
                    (NifCallSemanticKind::Pid(left), NifCallSemanticKind::Pid(right)) => {
                        left.cmp(right)
                    }
                    (
                        NifCallSemanticKind::Tuple(left_arity),
                        NifCallSemanticKind::Tuple(right_arity),
                    ) => {
                        let ordering = left_arity.cmp(&right_arity);
                        if ordering == Ordering::Equal {
                            pending.push(NifCallCompareTask::children(left, right, left_arity));
                        }
                        ordering
                    }
                    (
                        NifCallSemanticKind::NativeRecord {
                            module: left_module,
                            name: left_name,
                            is_exported: left_exported,
                            field_names: left_fields,
                        },
                        NifCallSemanticKind::NativeRecord {
                            module: right_module,
                            name: right_name,
                            is_exported: right_exported,
                            field_names: right_fields,
                        },
                    ) => {
                        let ordering = left_module
                            .cmp(right_module)
                            .then_with(|| left_name.cmp(right_name))
                            .then_with(|| left_exported.cmp(&right_exported))
                            .then_with(|| left_fields.len().cmp(&right_fields.len()))
                            .then_with(|| left_fields.cmp(right_fields));
                        if ordering == Ordering::Equal {
                            pending.push(NifCallCompareTask::children(
                                left,
                                right,
                                left_fields.len(),
                            ));
                        }
                        ordering
                    }
                    (
                        NifCallSemanticKind::Map(left_count),
                        NifCallSemanticKind::Map(right_count),
                    ) => {
                        let left_pairs = canonical_map_pairs(left, left_count);
                        let right_pairs = canonical_map_pairs(right, right_count);
                        let ordering = left_pairs.len().cmp(&right_pairs.len());
                        if ordering == Ordering::Equal {
                            pending.push(NifCallCompareTask::MapPairs {
                                left: left_pairs,
                                right: right_pairs,
                                next: 0,
                                values: false,
                            });
                        }
                        ordering
                    }
                    (NifCallSemanticKind::Nil, NifCallSemanticKind::Nil) => Ordering::Equal,
                    (NifCallSemanticKind::Cons, NifCallSemanticKind::Cons) => {
                        pending.push(NifCallCompareTask::children(left, right, 2));
                        Ordering::Equal
                    }
                    (
                        NifCallSemanticKind::Binary {
                            bytes: left,
                            bit_len: left_bit_len,
                        },
                        NifCallSemanticKind::Binary {
                            bytes: right,
                            bit_len: right_bit_len,
                        },
                    ) => compare_binary_bits(left, left_bit_len, right, right_bit_len),
                    _ => unreachable!("equal semantic ranks cover the same callback families"),
                };
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            #[cfg(not(feature = "bounded-sibling-cursors"))]
            NifCallCompareTask::Children {
                left,
                right,
                next,
                count,
            } => {
                if next < count {
                    pending.push(NifCallCompareTask::Children {
                        left,
                        right,
                        next: next + 1,
                        count,
                    });
                    pending.push(NifCallCompareTask::Terms(
                        left.child(next)
                            .expect("validated compound has every child"),
                        right
                            .child(next)
                            .expect("validated compound has every child"),
                    ));
                }
            }
            #[cfg(feature = "bounded-sibling-cursors")]
            NifCallCompareTask::Children {
                mut left,
                mut right,
            } => {
                if let Some(left_term) = left.next() {
                    let right_term = right
                        .next()
                        .expect("validated equal-arity compound has every child");
                    pending.push(NifCallCompareTask::Children { left, right });
                    pending.push(NifCallCompareTask::Terms(left_term, right_term));
                }
            }
            NifCallCompareTask::MapPairs {
                left,
                right,
                next,
                values,
            } => {
                if next == left.len() {
                    if !values {
                        pending.push(NifCallCompareTask::MapPairs {
                            left,
                            right,
                            next: 0,
                            values: true,
                        });
                    }
                } else {
                    let left_term = if values { left[next].1 } else { left[next].0 };
                    let right_term = if values { right[next].1 } else { right[next].0 };
                    pending.push(NifCallCompareTask::MapPairs {
                        left,
                        right,
                        next: next + 1,
                        values,
                    });
                    pending.push(NifCallCompareTask::Terms(left_term, right_term));
                }
            }
        }
    }
    Ordering::Equal
}

enum NifCallHashTask<'a> {
    Term(NifCallSemanticRef<'a>),
    #[cfg(not(feature = "bounded-sibling-cursors"))]
    Children {
        source: NifCallSemanticRef<'a>,
        next: usize,
        count: usize,
    },
    #[cfg(feature = "bounded-sibling-cursors")]
    Children {
        source: NifCallChildCursor<'a>,
    },
    MapPairs {
        pairs: Vec<NifCallSemanticPair<'a>>,
        next: usize,
    },
}

impl<'a> NifCallHashTask<'a> {
    #[inline]
    fn children(source: NifCallSemanticRef<'a>, count: usize) -> Self {
        #[cfg(not(feature = "bounded-sibling-cursors"))]
        {
            Self::Children {
                source,
                next: 0,
                count,
            }
        }
        #[cfg(feature = "bounded-sibling-cursors")]
        {
            Self::Children {
                source: NifCallChildCursor::new(source, count),
            }
        }
    }
}

fn hash_binary_bits<H: Hasher>(bytes: &[u8], bit_len: u64, state: &mut H) {
    bit_len.hash(state);
    let whole_bytes = usize::try_from(bit_len / 8).expect("binary byte count fits its slice");
    bytes[..whole_bytes].hash(state);
    let remaining = (bit_len % 8) as u8;
    if remaining != 0 {
        (bytes[whole_bytes] & (u8::MAX << (8 - remaining))).hash(state);
    }
}

fn hash_nif_call_semantics<H: Hasher>(root: NifCallSemanticRef<'_>, state: &mut H) {
    let mut pending = vec![NifCallHashTask::Term(root)];
    while let Some(task) = pending.pop() {
        match task {
            NifCallHashTask::Term(source) => match source.kind() {
                NifCallSemanticKind::Integer(value) => {
                    0u8.hash(state);
                    value.hash(state);
                }
                NifCallSemanticKind::Float(bits) => {
                    1u8.hash(state);
                    bits.hash(state);
                }
                NifCallSemanticKind::Atom(atom) => {
                    2u8.hash(state);
                    atom.hash(state);
                }
                NifCallSemanticKind::Reference(reference) => {
                    3u8.hash(state);
                    reference.hash(state);
                }
                NifCallSemanticKind::Fun(header) => {
                    13u8.hash(state);
                    match header.kind {
                        FunKind::Local => {
                            0u8.hash(state);
                            header.module.hash(state);
                            header.index.hash(state);
                            header.old_uniq.hash(state);
                            header.env_len.hash(state);
                            pending.push(NifCallHashTask::children(source, header.env_len));
                        }
                        FunKind::External => {
                            1u8.hash(state);
                            header.module.hash(state);
                            header.function.hash(state);
                            header.arity.hash(state);
                        }
                    }
                }
                NifCallSemanticKind::Port(port) => {
                    4u8.hash(state);
                    port.hash(state);
                }
                NifCallSemanticKind::Pid(pid) => {
                    5u8.hash(state);
                    pid.hash(state);
                }
                NifCallSemanticKind::Tuple(arity) => {
                    6u8.hash(state);
                    arity.hash(state);
                    pending.push(NifCallHashTask::children(source, arity));
                }
                NifCallSemanticKind::NativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                } => {
                    14u8.hash(state);
                    module.hash(state);
                    name.hash(state);
                    is_exported.hash(state);
                    field_names.hash(state);
                    pending.push(NifCallHashTask::children(source, field_names.len()));
                }
                NifCallSemanticKind::Map(pair_count) => {
                    7u8.hash(state);
                    let pairs = canonical_map_pairs(source, pair_count);
                    pairs.len().hash(state);
                    pending.push(NifCallHashTask::MapPairs { pairs, next: 0 });
                }
                NifCallSemanticKind::Nil => 8u8.hash(state),
                NifCallSemanticKind::Cons => {
                    9u8.hash(state);
                    pending.push(NifCallHashTask::children(source, 2));
                }
                NifCallSemanticKind::Binary { bytes, bit_len } => {
                    10u8.hash(state);
                    hash_binary_bits(bytes, bit_len, state);
                }
            },
            #[cfg(not(feature = "bounded-sibling-cursors"))]
            NifCallHashTask::Children {
                source,
                next,
                count,
            } => {
                if next < count {
                    pending.push(NifCallHashTask::Children {
                        source,
                        next: next + 1,
                        count,
                    });
                    pending.push(NifCallHashTask::Term(
                        source
                            .child(next)
                            .expect("validated compound has every child"),
                    ));
                }
            }
            #[cfg(feature = "bounded-sibling-cursors")]
            NifCallHashTask::Children { mut source } => {
                if let Some(child) = source.next() {
                    pending.push(NifCallHashTask::Children { source });
                    pending.push(NifCallHashTask::Term(child));
                }
            }
            NifCallHashTask::MapPairs { pairs, next } => {
                if next < pairs.len() {
                    let (key, value) = pairs[next];
                    pending.push(NifCallHashTask::MapPairs {
                        pairs,
                        next: next + 1,
                    });
                    pending.push(NifCallHashTask::Term(value));
                    pending.push(NifCallHashTask::Term(key));
                }
            }
        }
    }
}

impl core::fmt::Debug for NifCallTermDocument {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("NifCallTermDocument")
            .field("kind", &self.kind_name())
            .finish_non_exhaustive()
    }
}

impl PartialEq for NifCallTermDocument {
    fn eq(&self, other: &Self) -> bool {
        compare_nif_call_semantics(
            NifCallSemanticRef::Call(self),
            NifCallSemanticRef::Call(other),
        ) == Ordering::Equal
    }
}

impl Eq for NifCallTermDocument {}

impl PartialOrd for NifCallTermDocument {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NifCallTermDocument {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_nif_call_semantics(
            NifCallSemanticRef::Call(self),
            NifCallSemanticRef::Call(other),
        )
    }
}

impl Hash for NifCallTermDocument {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_nif_call_semantics(NifCallSemanticRef::Call(self), state);
    }
}

impl NifLoadTermDocument {
    /// Seal the output of one complete bounded semantic visit.
    ///
    /// This constructor performs no second graph walk. Its caller must be the
    /// visitor that created all parts together and verified the exact root,
    /// child arities, scalar extents, and balanced topology as work was
    /// charged.
    #[doc(hidden)]
    #[must_use]
    pub fn from_bounded_visit(parts: NifLoadTermDocumentParts) -> Self {
        debug_assert!(parts.root.0 < parts.nodes.len());
        Self {
            nodes: parts.nodes,
            root: parts.root,
            limbs: parts.limbs,
            bytes: parts.bytes,
            native_field_names: parts.native_field_names,
            native_record_atom_indices: Vec::new(),
        }
    }

    /// Build the document of one childless node, such as a small integer, atom,
    /// or nil.
    #[must_use]
    pub fn scalar(kind: NifLoadTermNodeKind) -> Self {
        Self::from_bounded_visit(NifLoadTermDocumentParts {
            nodes: vec![NifLoadTermNode {
                kind,
                parent: None,
                first_child: None,
                last_child: None,
                next_sibling: None,
            }],
            root: NifLoadTermNodeId(0),
            limbs: Vec::new(),
            bytes: Vec::new(),
            native_field_names: Vec::new(),
        })
    }

    /// Root of the projected value.
    #[must_use]
    pub const fn root(&self) -> NifLoadTermNodeId {
        self.root
    }

    /// Semantic family at `node`.
    #[must_use]
    pub fn kind(&self, node: NifLoadTermNodeId) -> Option<&NifLoadTermNodeKind> {
        self.nodes.get(node.0).map(|node| &node.kind)
    }

    /// Borrow the exact MSB-first bytes and significant bit count of a binary.
    #[must_use]
    pub fn binary_parts(&self, node: NifLoadTermNodeId) -> Option<(&[u8], u64)> {
        match self.kind(node)? {
            NifLoadTermNodeKind::Binary { bytes, bit_len } => Some((self.bytes(*bytes)?, *bit_len)),
            NifLoadTermNodeKind::RetainedBinary(range) => Some((range.bytes(), range.bit_len())),
            _ => None,
        }
    }

    /// Original VM atom indices for definition-order fields and emitted values.
    ///
    /// Documents constructed without a VM record observation have no indices.
    #[doc(hidden)]
    #[must_use]
    pub fn native_record_atom_indices(&self, node: NifLoadTermNodeId) -> Option<(&[u32], &[u32])> {
        let indices = self
            .native_record_atom_indices
            .iter()
            .find(|indices| indices.node == node)?;
        Some((&indices.fields, &indices.values))
    }

    /// Attach admitted VM atom indices to definition-order record children.
    ///
    /// The caller obtains these indices from the same VM that admitted the
    /// document's field names. This records ordering evidence without
    /// admitting atoms or changing the document's values.
    ///
    /// # Errors
    ///
    /// Returns a shape rejection for a non-record, mismatched field count,
    /// repeated indices, or repeated attachment, and `Storage` if the exact
    /// index vectors cannot be retained.
    #[doc(hidden)]
    pub fn attach_native_record_atom_indices(
        &mut self,
        node: NifLoadTermNodeId,
        fields: Vec<u32>,
    ) -> Result<(), NifLoadTermDocumentRejection> {
        let Some(NifLoadTermNodeKind::NativeRecord { field_names, .. }) = self.kind(node) else {
            return Err(NifLoadTermDocumentRejection::Unbalanced);
        };
        let names = self
            .native_field_names(*field_names)
            .ok_or(NifLoadTermDocumentRejection::Unbalanced)?;
        let mut child_count = 0;
        self.for_each_child(node, |_| child_count += 1);
        if names.len() != fields.len()
            || child_count != fields.len()
            || self
                .native_record_atom_indices
                .iter()
                .any(|indices| indices.node == node)
            || fields
                .iter()
                .enumerate()
                .any(|(ordinal, index)| fields[..ordinal].contains(index))
        {
            return Err(NifLoadTermDocumentRejection::ChildArity);
        }
        let mut values = Vec::new();
        values
            .try_reserve_exact(fields.len())
            .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
        values.extend_from_slice(&fields);
        self.native_record_atom_indices
            .try_reserve(1)
            .map_err(|_| NifLoadTermDocumentRejection::Storage)?;
        self.native_record_atom_indices
            .push(NativeRecordAtomIndices {
                node,
                fields,
                values,
            });
        Ok(())
    }

    /// Visit direct children in wire order without allocating.
    pub fn for_each_child(
        &self,
        node: NifLoadTermNodeId,
        mut visit: impl FnMut(NifLoadTermNodeId),
    ) {
        let mut child = self.nodes.get(node.0).and_then(|node| node.first_child);
        while let Some(current) = child {
            visit(current);
            child = self.nodes.get(current.0).and_then(|node| node.next_sibling);
        }
    }

    /// Borrow the exact bignum limbs retained for `range`.
    #[must_use]
    pub fn limbs(&self, range: NifLoadTermRange) -> Option<&[u64]> {
        self.limbs.get(range.into_range())
    }

    /// Borrow the exact binary bytes retained for `range`.
    #[must_use]
    pub fn bytes(&self, range: NifLoadTermRange) -> Option<&[u8]> {
        self.bytes.get(range.into_range())
    }

    /// Borrow definition-order native-record field names.
    #[must_use]
    pub fn native_field_names(&self, range: NifLoadTermRange) -> Option<&[Atom]> {
        self.native_field_names.get(range.into_range())
    }

    /// Return the first direct child with one constant-size document lookup.
    ///
    /// Bounded decoders charge one work unit when advancing this link. Invalid
    /// node IDs return `None`; no node storage or resident authority is lent.
    #[must_use]
    pub fn first_child(&self, node: NifLoadTermNodeId) -> Option<NifLoadTermNodeId> {
        self.nodes.get(node.0)?.first_child
    }

    /// Return the next sibling with one constant-size document lookup.
    ///
    /// The caller retains this exact immutable document and charges one work
    /// unit per link advancement rather than rescanning child ordinals.
    #[must_use]
    pub fn next_sibling(&self, node: NifLoadTermNodeId) -> Option<NifLoadTermNodeId> {
        self.nodes.get(node.0)?.next_sibling
    }

    /// Return one direct child by wire-order ordinal.
    #[must_use]
    pub fn child_at(&self, node: NifLoadTermNodeId, index: usize) -> Option<NifLoadTermNodeId> {
        let mut child = self.nodes.get(node.0)?.first_child;
        for _ in 0..index {
            child = self.nodes.get(child?.0)?.next_sibling;
        }
        child
    }

    /// Exact pair count for one map node.
    #[must_use]
    pub fn map_pair_count(&self, node: NifLoadTermNodeId) -> Option<usize> {
        match self.kind(node)? {
            NifLoadTermNodeKind::Map { pair_count } => Some(*pair_count),
            _ => None,
        }
    }

    /// Canonical atom name at one node.
    #[must_use]
    pub fn atom_name(&self, node: NifLoadTermNodeId) -> Option<&str> {
        match self.kind(node)? {
            NifLoadTermNodeKind::Atom(atom) => Some(atom.as_str()),
            _ => None,
        }
    }

    /// Semantic family name used by typed conversion errors.
    #[doc(hidden)]
    #[must_use]
    pub fn kind_name(&self, node: NifLoadTermNodeId) -> &'static str {
        match self.kind(node) {
            Some(NifLoadTermNodeKind::Small(_) | NifLoadTermNodeKind::BigInt { .. }) => "integer",
            Some(NifLoadTermNodeKind::Atom(_)) => "atom",
            Some(NifLoadTermNodeKind::Nil) => "nil",
            Some(NifLoadTermNodeKind::Float(_)) => "float",
            Some(NifLoadTermNodeKind::Reference(_)) => "reference",
            Some(NifLoadTermNodeKind::Port(_)) => "port",
            Some(NifLoadTermNodeKind::Pid(_)) => "pid",
            Some(NifLoadTermNodeKind::Binary { .. } | NifLoadTermNodeKind::RetainedBinary(_)) => {
                "binary"
            }
            Some(NifLoadTermNodeKind::Tuple { .. }) => "tuple",
            Some(NifLoadTermNodeKind::Cons) => "cons",
            Some(NifLoadTermNodeKind::Map { .. }) => "map",
            Some(NifLoadTermNodeKind::Fun(_)) => "fun",
            Some(NifLoadTermNodeKind::NativeRecord { .. }) => "native record",
            None => "invalid node",
        }
    }
}

/// Structural or source-projection failure from a bounded document session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum NifLoadTermDocumentSessionRejection {
    /// The caller supplied no work budget.
    EmptyWorkBudget,
    /// The destination semantic document rejected the event stream.
    Document(NifLoadTermDocumentRejection),
    /// Host-only traversal or semantic output storage was unavailable.
    Storage,
    /// The immutable source failed its sealed projection contract.
    Projection,
    /// A resource cannot be represented by the selected callback carrier.
    Resource,
    /// An internal-only term family reached the callback boundary.
    PrivateTerm,
    /// A magic reference could not preserve its recovery association.
    MagicReference,
    /// A completed or rejected session was resumed.
    Terminal,
}

/// Capacity required before a bounded document session can continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum NifLoadTermDocumentCapacityRequest {
    /// The source cursor needs this total opaque traversal-stack capacity.
    CursorWork(usize),
    /// Destination semantic storage must reserve for this work slice.
    DocumentWork(usize),
}

/// Progress from one bounded source-free semantic document build.
#[must_use = "a semantic document build must be resumed or settled"]
#[doc(hidden)]
pub enum NifLoadTermDocumentProgress {
    /// More source projection work remains.
    Pending {
        /// Move-only continuation.
        session: NifLoadTermDocumentSession,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Host-only traversal or document storage must grow before retry.
    NeedCapacity {
        /// Move-only continuation.
        session: NifLoadTermDocumentSession,
        /// Exact capacity request.
        request: NifLoadTermDocumentCapacityRequest,
        /// Work charged before the request.
        work_charged: usize,
    },
    /// The source-free document is complete.
    Ready {
        /// Exact retained source.
        source: OwnedTerm,
        /// Canonical source-free semantic carrier.
        document: NifLoadTermDocument,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Source projection or document construction failed.
    Failed {
        /// Exact retained source.
        source: OwnedTerm,
        /// Typed rejection.
        rejection: NifLoadTermDocumentSessionRejection,
        /// Work charged before rejection.
        work_charged: usize,
    },
}

/// Move-only bounded construction of the canonical source-free document.
#[must_use = "a semantic document session must resume, finish, or recover its source"]
#[doc(hidden)]
pub struct NifLoadTermDocumentSession {
    cursor: OwnedTermVisitCursor,
    document: NifLoadTermDocumentBuilder,
}

impl NifLoadTermDocumentSession {
    /// Retain `source` without reading it or allocating traversal storage.
    pub fn new(source: OwnedTerm) -> Self {
        Self {
            cursor: OwnedTermVisitCursor::new(source),
            document: NifLoadTermDocumentBuilder::default(),
        }
    }

    /// Borrow the exact source retained by this session.
    pub fn source(&self) -> &OwnedTerm {
        self.cursor.source()
    }

    /// Recover the exact source retained by this session.
    pub fn into_source(self) -> OwnedTerm {
        self.cursor.into_source()
    }

    /// Grow the opaque traversal stack between source-read continuations.
    ///
    /// # Errors
    ///
    /// Returns the unchanged session if the traversal stack cannot grow,
    /// the requested capacity is below live work, or the cursor is terminal.
    #[allow(
        clippy::result_large_err,
        reason = "capacity rejection retains the exact move-only session and source without another allocation"
    )]
    pub fn reserve_cursor_capacity(
        mut self,
        required: usize,
    ) -> Result<Self, NifLoadTermDocumentCapacityFailure> {
        match self.cursor.reserve_work_capacity(required) {
            Ok(()) => Ok(self),
            Err(rejection) => Err(NifLoadTermDocumentCapacityFailure {
                session: self,
                rejection,
            }),
        }
    }

    /// Advance source projection under one positive work budget.
    pub fn resume(mut self, work_budget: usize) -> NifLoadTermDocumentProgress {
        if self.document.reserve_for_budget(work_budget).is_err() {
            return NifLoadTermDocumentProgress::NeedCapacity {
                session: self,
                request: NifLoadTermDocumentCapacityRequest::DocumentWork(work_budget),
                work_charged: 0,
            };
        }
        match self.cursor.resume(&mut self.document, work_budget) {
            Ok(OwnedTermVisitCursorProgress::Pending { work_charged }) => {
                NifLoadTermDocumentProgress::Pending {
                    session: self,
                    work_charged,
                }
            }
            Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                work_charged,
                required,
            }) => NifLoadTermDocumentProgress::NeedCapacity {
                session: self,
                request: NifLoadTermDocumentCapacityRequest::CursorWork(required),
                work_charged,
            },
            Ok(OwnedTermVisitCursorProgress::Ready { work_charged }) => {
                let source = self.cursor.into_source();
                match self.document.finish() {
                    Ok(document) => NifLoadTermDocumentProgress::Ready {
                        source,
                        document,
                        work_charged,
                    },
                    Err(rejection) => NifLoadTermDocumentProgress::Failed {
                        source,
                        rejection: NifLoadTermDocumentSessionRejection::Document(rejection),
                        work_charged,
                    },
                }
            }
            Err(failure) => {
                let rejection = match failure.rejection {
                    OwnedTermVisitCursorRejection::EmptyWorkBudget => {
                        NifLoadTermDocumentSessionRejection::EmptyWorkBudget
                    }
                    OwnedTermVisitCursorRejection::Visitor(rejection) => {
                        NifLoadTermDocumentSessionRejection::Document(rejection)
                    }
                    OwnedTermVisitCursorRejection::Storage => {
                        NifLoadTermDocumentSessionRejection::Storage
                    }
                    OwnedTermVisitCursorRejection::Projection => {
                        NifLoadTermDocumentSessionRejection::Projection
                    }
                    OwnedTermVisitCursorRejection::Resource => {
                        NifLoadTermDocumentSessionRejection::Resource
                    }
                    OwnedTermVisitCursorRejection::PrivateTerm => {
                        NifLoadTermDocumentSessionRejection::PrivateTerm
                    }
                    OwnedTermVisitCursorRejection::MagicReferenceSave(_) => {
                        NifLoadTermDocumentSessionRejection::MagicReference
                    }
                    OwnedTermVisitCursorRejection::Terminal => {
                        NifLoadTermDocumentSessionRejection::Terminal
                    }
                };
                NifLoadTermDocumentProgress::Failed {
                    source: self.cursor.into_source(),
                    rejection,
                    work_charged: failure.work_charged,
                }
            }
        }
    }
}

/// Failed capacity growth retaining the exact document session.
#[doc(hidden)]
pub struct NifLoadTermDocumentCapacityFailure {
    /// Move-only continuation.
    pub session: NifLoadTermDocumentSession,
    /// Exact cursor rejection.
    pub rejection: OwnedTermVisitCursorCapacityRejection,
}

#[cfg(test)]
mod call_document_tests {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    use super::*;

    fn semantic_hash(document: &NifCallTermDocument) -> u64 {
        let mut hasher = DefaultHasher::new();
        document.hash(&mut hasher);
        hasher.finish()
    }

    fn bounded_root(
        nodes: Vec<NifLoadTermNode>,
        native_field_names: Vec<Atom>,
    ) -> NifCallTermDocument {
        let document = Arc::new(NifLoadTermDocument::from_bounded_visit(
            NifLoadTermDocumentParts {
                nodes,
                root: NifLoadTermNodeId(0),
                limbs: Vec::new(),
                bytes: Vec::new(),
                native_field_names,
            },
        ));
        NifCallTermDocument::Bounded {
            node: document.root(),
            document,
        }
    }

    /// Run `build_and_drop` on a thread whose stack is far too small for a
    /// recursive drop of the chain it builds.
    fn on_small_stack(build_and_drop: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(build_and_drop)
            .expect("spawn")
            .join()
            .expect("drop must not overflow the stack");
    }

    #[test]
    fn dropping_a_long_cons_chain_does_not_recurse() {
        on_small_stack(|| {
            let mut list = Arc::new(NifCallTermDocument::Nil);
            for _ in 0..1_000_000 {
                let head = Arc::new(NifCallTermDocument::Float(0));
                list = Arc::new(NifCallTermDocument::cons(head, list));
            }
            drop(list);
        });
    }

    #[test]
    fn dropping_deeply_nested_tuples_and_heads_does_not_recurse() {
        on_small_stack(|| {
            let mut nested = Arc::new(NifCallTermDocument::Nil);
            for round in 0..300_000 {
                nested = Arc::new(match round % 3 {
                    0 => NifCallTermDocument::Tuple(vec![nested]),
                    1 => NifCallTermDocument::cons(nested, Arc::new(NifCallTermDocument::Nil)),
                    _ => NifCallTermDocument::map(vec![(
                        Arc::new(NifCallTermDocument::Atom(Atom::known("k"))),
                        nested,
                    )]),
                });
            }
            drop(nested);
        });
    }

    fn bounded_map(entries: &[(&str, i64)]) -> NifCallTermDocument {
        let last = entries.len().checked_mul(2).expect("small test map");
        let mut nodes = Vec::with_capacity(last.saturating_add(1));
        nodes.push(NifLoadTermNode {
            kind: NifLoadTermNodeKind::Map {
                pair_count: entries.len(),
            },
            parent: None,
            first_child: (last != 0).then_some(NifLoadTermNodeId(1)),
            last_child: (last != 0).then_some(NifLoadTermNodeId(last)),
            next_sibling: None,
        });
        for (index, (key, value)) in entries.iter().enumerate() {
            let key_index = 1 + index * 2;
            let value_index = key_index + 1;
            nodes.push(NifLoadTermNode {
                kind: NifLoadTermNodeKind::Atom(Atom::known(key)),
                parent: Some(NifLoadTermNodeId(0)),
                first_child: None,
                last_child: None,
                next_sibling: Some(NifLoadTermNodeId(value_index)),
            });
            nodes.push(NifLoadTermNode {
                kind: NifLoadTermNodeKind::Small(*value),
                parent: Some(NifLoadTermNodeId(0)),
                first_child: None,
                last_child: None,
                next_sibling: (value_index < last).then_some(NifLoadTermNodeId(value_index + 1)),
            });
        }
        bounded_root(nodes, Vec::new())
    }

    fn bounded_tuple(values: &[i64]) -> NifCallTermDocument {
        let mut nodes = Vec::with_capacity(values.len() + 1);
        nodes.push(NifLoadTermNode {
            kind: NifLoadTermNodeKind::Tuple {
                arity: values.len(),
            },
            parent: None,
            first_child: (!values.is_empty()).then_some(NifLoadTermNodeId(1)),
            last_child: (!values.is_empty()).then_some(NifLoadTermNodeId(values.len())),
            next_sibling: None,
        });
        for (index, value) in values.iter().enumerate() {
            nodes.push(NifLoadTermNode {
                kind: NifLoadTermNodeKind::Small(*value),
                parent: Some(NifLoadTermNodeId(0)),
                first_child: None,
                last_child: None,
                next_sibling: (index + 1 < values.len()).then_some(NifLoadTermNodeId(index + 2)),
            });
        }
        bounded_root(nodes, Vec::new())
    }

    fn bounded_native_record(value: i64) -> NifCallTermDocument {
        bounded_root(
            vec![
                NifLoadTermNode {
                    kind: NifLoadTermNodeKind::NativeRecord {
                        module: Atom::known("callback_record_module"),
                        name: Atom::known("callback_record"),
                        is_exported: true,
                        field_names: NifLoadTermRange::new(0, 1),
                    },
                    parent: None,
                    first_child: Some(NifLoadTermNodeId(1)),
                    last_child: Some(NifLoadTermNodeId(1)),
                    next_sibling: None,
                },
                NifLoadTermNode {
                    kind: NifLoadTermNodeKind::Small(value),
                    parent: Some(NifLoadTermNodeId(0)),
                    first_child: None,
                    last_child: None,
                    next_sibling: None,
                },
            ],
            vec![Atom::known("field")],
        )
    }

    #[test]
    fn constructed_and_decoded_documents_share_semantic_equality_order_and_hash() {
        let bounded = Arc::new(NifLoadTermDocument::from_bounded_visit(
            NifLoadTermDocumentParts {
                nodes: vec![
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Tuple { arity: 2 },
                        parent: None,
                        first_child: Some(NifLoadTermNodeId(1)),
                        last_child: Some(NifLoadTermNodeId(2)),
                        next_sibling: None,
                    },
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Small(7),
                        parent: Some(NifLoadTermNodeId(0)),
                        first_child: None,
                        last_child: None,
                        next_sibling: Some(NifLoadTermNodeId(2)),
                    },
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Binary {
                            bytes: NifLoadTermRange::new(0, 3),
                            bit_len: 24,
                        },
                        parent: Some(NifLoadTermNodeId(0)),
                        first_child: None,
                        last_child: None,
                        next_sibling: None,
                    },
                ],
                root: NifLoadTermNodeId(0),
                limbs: Vec::new(),
                bytes: b"etf".to_vec(),
                native_field_names: Vec::new(),
            },
        ));
        let decoded = NifCallTermDocument::Bounded {
            node: bounded.root(),
            document: bounded,
        };
        let constructed = NifCallTermDocument::Tuple(vec![
            Arc::new(NifCallTermDocument::Integer(7_u8.into())),
            Arc::new(NifCallTermDocument::Binary(Arc::from(b"etf".as_slice()))),
        ]);

        assert_eq!(constructed, decoded);
        assert_eq!(constructed.cmp(&decoded), core::cmp::Ordering::Equal);
        assert_eq!(semantic_hash(&constructed), semantic_hash(&decoded));
        assert_eq!(decoded.tuple_arity(), Some(2));
        assert_eq!(
            decoded
                .tuple_field(1)
                .and_then(|field| field.binary_bytes().map(<[u8]>::to_vec)),
            Some(b"etf".to_vec())
        );
    }

    #[test]
    fn constructed_cons_and_map_project_like_bounded_documents() {
        let head = Arc::new(NifCallTermDocument::Integer(7_u8.into()));
        let tail = Arc::new(NifCallTermDocument::Nil);
        let cons = NifCallTermDocument::cons(Arc::clone(&head), Arc::clone(&tail));
        let bounded_cons = bounded_root(
            vec![
                NifLoadTermNode {
                    kind: NifLoadTermNodeKind::Cons,
                    parent: None,
                    first_child: Some(NifLoadTermNodeId(1)),
                    last_child: Some(NifLoadTermNodeId(2)),
                    next_sibling: None,
                },
                NifLoadTermNode {
                    kind: NifLoadTermNodeKind::Small(7),
                    parent: Some(NifLoadTermNodeId(0)),
                    first_child: None,
                    last_child: None,
                    next_sibling: Some(NifLoadTermNodeId(2)),
                },
                NifLoadTermNode {
                    kind: NifLoadTermNodeKind::Nil,
                    parent: Some(NifLoadTermNodeId(0)),
                    first_child: None,
                    last_child: None,
                    next_sibling: None,
                },
            ],
            Vec::new(),
        );
        assert_eq!(cons, bounded_cons);
        assert_eq!(semantic_hash(&cons), semantic_hash(&bounded_cons));
        for document in [&cons, &bounded_cons] {
            let (head, tail) = document.cons_head_tail().expect("one list cell");
            assert_eq!(head.integer_value(), Some(7_u8.into()));
            assert_eq!(tail.kind_name(), "nil");
            assert_eq!(document.tuple_field(0), None);
        }

        let atom = |name| Arc::new(NifCallTermDocument::Atom(Atom::known(name)));
        let integer = |value| Arc::new(NifCallTermDocument::Integer(BigInt::from(value)));
        let map = NifCallTermDocument::map(vec![
            (atom("z"), integer(1_u8)),
            (atom("a"), integer(2_u8)),
            (atom("z"), integer(3_u8)),
        ]);
        let bounded_map = bounded_map(&[("a", 2), ("z", 3)]);
        assert_eq!(map, bounded_map);
        assert_eq!(semantic_hash(&map), semantic_hash(&bounded_map));
        for document in [&map, &bounded_map] {
            assert_eq!(document.map_pair_count(), Some(2));
            let (key, value) = document.map_pair(1).expect("second map pair");
            assert_eq!(key.atom(), Some(&Atom::known("z")));
            assert_eq!(value.integer_value(), Some(3_u8.into()));
            assert!(document.map_pair(2).is_none());
            assert!(document.cons_head_tail().is_none());
        }
    }

    #[test]
    fn flat_list_shares_one_spine_and_matches_cons_semantics() {
        let first = Arc::new(NifCallTermDocument::Integer(7_u8.into()));
        let second = Arc::new(NifCallTermDocument::Integer(8_u8.into()));
        let nil = Arc::new(NifCallTermDocument::Nil);
        let flat = NifCallTermDocument::flat_list(
            vec![Arc::clone(&first), Arc::clone(&second)],
            Arc::clone(&nil),
        );
        let cons =
            NifCallTermDocument::cons(first, Arc::new(NifCallTermDocument::cons(second, nil)));
        assert_eq!(flat, cons);
        assert_eq!(flat.cmp(&cons), core::cmp::Ordering::Equal);
        assert_eq!(semantic_hash(&flat), semantic_hash(&cons));
        let (head, tail) = flat.cons_head_tail().expect("first flat cell");
        assert_eq!(head.integer_value(), Some(7_u8.into()));
        let (head, tail) = tail.cons_head_tail().expect("second flat cell");
        assert_eq!(head.integer_value(), Some(8_u8.into()));
        assert_eq!(tail.kind_name(), "nil");
        assert_eq!(
            NifCallTermDocument::flat_list(Vec::new(), tail).kind_name(),
            "nil"
        );
    }

    #[test]
    fn empty_flat_list_projects_as_its_tail_through_every_accessor() {
        let int = Arc::new(NifCallTermDocument::Integer(7_u8.into()));
        let empty = NifCallTermDocument::flat_list(Vec::new(), Arc::clone(&int));
        assert_eq!(empty.kind_name(), "integer");
        assert_eq!(empty.integer_value(), Some(7_u8.into()));

        let atom = Atom::from_utf8(b"ok").expect("atom");
        let empty = NifCallTermDocument::flat_list(
            Vec::new(),
            Arc::new(NifCallTermDocument::Atom(atom.clone())),
        );
        assert_eq!(empty.atom(), Some(&atom));

        let bytes = NifCallTermDocument::Binary(Arc::from(&b"abc"[..]));
        let empty = NifCallTermDocument::flat_list(Vec::new(), Arc::new(bytes));
        assert_eq!(empty.binary_bytes(), Some(&b"abc"[..]));

        let tuple = NifCallTermDocument::Tuple(vec![int]);
        let empty = NifCallTermDocument::flat_list(Vec::new(), Arc::new(tuple));
        assert_eq!(empty.tuple_arity(), Some(1));
        assert!(empty.tuple_field(0).is_some());
    }

    #[test]
    fn exact_order_uses_beam_ranks_and_sortable_float_bits() {
        let integer = NifCallTermDocument::Integer(9_999_u32.into());
        let negative_float = NifCallTermDocument::Float((-2.0_f64).to_bits());
        let lesser_negative_float = NifCallTermDocument::Float((-1.0_f64).to_bits());
        let negative_zero = NifCallTermDocument::Float((-0.0_f64).to_bits());
        let positive_zero = NifCallTermDocument::Float(0.0_f64.to_bits());
        let atom = NifCallTermDocument::Atom(Atom::known("a"));
        let tuple = NifCallTermDocument::Tuple(Vec::new());
        let nil = NifCallTermDocument::Nil;
        let binary = NifCallTermDocument::Binary(Arc::from([]));

        assert!(
            integer < negative_float,
            "every exact integer precedes floats"
        );
        assert!(negative_float < lesser_negative_float);
        assert!(negative_zero < positive_zero);
        assert!(lesser_negative_float < atom);
        assert!(atom < tuple);
        assert!(tuple < nil);
        assert!(nil < binary);
    }

    #[test]
    fn wide_bounded_children_keep_cross_representation_order_and_hash() {
        for count in [0_usize, 1, 16, 1024] {
            let values = (0..count).map(|index| index as i64).collect::<Vec<_>>();
            let bounded = bounded_tuple(&values);
            let constructed = NifCallTermDocument::Tuple(
                values
                    .iter()
                    .map(|value| Arc::new(NifCallTermDocument::Integer(BigInt::from(*value))))
                    .collect(),
            );
            assert_eq!(bounded, constructed);
            assert_eq!(bounded.cmp(&constructed), Ordering::Equal);
            assert_eq!(semantic_hash(&bounded), semantic_hash(&constructed));
            for index in [0, count / 2, count.saturating_sub(1)] {
                if index < count {
                    let mut changed = values.clone();
                    changed[index] += 1;
                    let right = bounded_tuple(&changed);
                    assert_eq!(bounded.cmp(&right), Ordering::Less);
                    assert_eq!(constructed.cmp(&right), Ordering::Less);
                    assert_eq!(right.cmp(&bounded), Ordering::Greater);
                }
            }
            // The public isolated ordinal projection retains the same values.
            for (index, value) in values.iter().enumerate() {
                assert_eq!(
                    bounded.tuple_field(index).unwrap().integer_value(),
                    Some(BigInt::from(*value))
                );
            }
            assert!(bounded.tuple_field(count).is_none());
        }
    }

    #[test]
    fn wide_bounded_maps_keep_last_duplicate_and_compare_keys_before_values() {
        for count in [0, 1, 64, 1024] {
            let entries = (0..count)
                .map(|index| (["z", "a", "m"][index % 3], index as i64))
                .collect::<Vec<_>>();
            let bounded = bounded_map(&entries);
            let mut expected = std::collections::BTreeMap::new();
            for &(key, value) in &entries {
                expected.insert(key, value);
            }
            let constructed = NifCallTermDocument::map(
                expected
                    .iter()
                    .map(|(&key, &value)| {
                        (
                            Arc::new(NifCallTermDocument::Atom(Atom::known(key))),
                            Arc::new(NifCallTermDocument::Integer(BigInt::from(value))),
                        )
                    })
                    .collect(),
            );
            assert_eq!(bounded, constructed);
            assert_eq!(semantic_hash(&bounded), semantic_hash(&constructed));
            let pairs = canonical_map_pairs(NifCallSemanticRef::Call(&bounded), count);
            assert_eq!(pairs.len(), expected.len());
            for ((key, value), (&expected_key, &expected_value)) in pairs.into_iter().zip(&expected)
            {
                let NifCallSemanticKind::Atom(key) = key.kind() else {
                    panic!("atom key")
                };
                let NifCallSemanticKind::Integer(value) = value.kind() else {
                    panic!("integer value")
                };
                assert_eq!(key.as_str(), expected_key);
                assert_eq!(value.as_ref(), &BigInt::from(expected_value));
            }
        }
        let left = bounded_map(&[("a", 999), ("z", 999)]);
        let right = bounded_map(&[("b", -999), ("z", -999)]);
        assert_eq!(
            left.cmp(&right),
            Ordering::Less,
            "all keys precede any value comparison"
        );
    }

    #[test]
    fn sequential_map_pairs_preserve_wire_order_and_early_lookup_custody() {
        assert!(NifCallTermDocument::Nil.map_pairs().is_none());
        for entries in [
            vec![],
            vec![("a", 1)],
            vec![("z", 1), ("a", 2), ("z", 3), ("m", 4)],
        ] {
            let constructed = NifCallTermDocument::Map(
                entries
                    .iter()
                    .map(|&(key, value)| {
                        (
                            Arc::new(NifCallTermDocument::Atom(Atom::known(key))),
                            Arc::new(NifCallTermDocument::Integer(BigInt::from(value))),
                        )
                    })
                    .collect(),
            );
            let bounded = bounded_map(&entries);
            for map in [&constructed, &bounded] {
                let mut pairs = map.map_pairs().unwrap();
                assert_eq!(pairs.size_hint(), (entries.len(), Some(entries.len())));
                for (index, &(key, value)) in entries.iter().enumerate() {
                    let (actual_key, actual_value) = pairs.next().unwrap().unwrap();
                    assert_eq!(actual_key.atom().unwrap().as_str(), key);
                    assert_eq!(actual_value.integer_value(), Some(BigInt::from(value)));
                    assert_eq!(
                        pairs.size_hint(),
                        (entries.len() - index - 1, Some(entries.len() - index - 1))
                    );
                }
                assert!(pairs.next().is_none());
                assert!(pairs.next().is_none());
                for wanted in ["z", "a", "m", "absent"] {
                    let expected = entries
                        .iter()
                        .find(|(key, _)| *key == wanted)
                        .map(|(_, value)| BigInt::from(*value));
                    let found = map.map_pairs().unwrap().find_map(|pair| {
                        let (key, value) = pair?;
                        (key.atom().unwrap().as_str() == wanted)
                            .then(|| value.integer_value().unwrap())
                    });
                    assert_eq!(
                        found, expected,
                        "first matching wire pair remains authoritative"
                    );
                }
            }
            let NifCallTermDocument::Bounded { document, .. } = &bounded else {
                unreachable!()
            };
            let before = Arc::strong_count(document);
            let mut pairs = bounded.map_pairs().unwrap();
            assert_eq!(
                Arc::strong_count(document),
                before,
                "iterator borrows the original document"
            );
            if let Some(Some((key, value))) = pairs.next() {
                for child in [&key, &value] {
                    let NifCallTermDocument::Bounded {
                        document: source, ..
                    } = child.as_ref()
                    else {
                        panic!("bounded child")
                    };
                    assert!(Arc::ptr_eq(source, document));
                }
                assert_eq!(Arc::strong_count(document), before + 2);
                drop((key, value));
            }
            drop(pairs);
            assert_eq!(
                Arc::strong_count(document),
                before,
                "early stop retains no unprojected child owners"
            );
        }
    }

    #[test]
    fn sequential_map_pair_attempts_preserve_truncated_projection_failures() {
        for cut in 0..=6 {
            let mut map = bounded_map(&[("z", 1), ("a", 2), ("m", 3)]);
            let NifCallTermDocument::Bounded { document, .. } = &mut map else {
                unreachable!()
            };
            let document = Arc::get_mut(document).unwrap();
            if cut == 0 {
                document.nodes[0].first_child = None;
            } else {
                document.nodes[cut].next_sibling = None;
            }
            let expected = (0..3).map(|index| map.map_pair(index)).collect::<Vec<_>>();
            let mut attempts = map.map_pairs().unwrap();
            assert_eq!(attempts.len(), 3);
            for pair in expected {
                assert_eq!(attempts.next(), Some(pair));
            }
            assert_eq!(attempts.len(), 0);
            assert!(attempts.next().is_none());
            assert_eq!(
                map.map_pairs()
                    .unwrap()
                    .collect::<Option<Vec<_>>>()
                    .is_some(),
                cut == 6,
                "snapshot collection keeps original first failed projection refusal"
            );
        }
    }

    #[test]
    fn nested_bounded_children_keep_iterative_parent_continuations() {
        let depth = 512;
        let mut nodes = Vec::with_capacity(depth + 1);
        for index in 0..=depth {
            nodes.push(NifLoadTermNode {
                kind: if index == depth {
                    NifLoadTermNodeKind::Small(17)
                } else {
                    NifLoadTermNodeKind::Tuple { arity: 1 }
                },
                parent: index.checked_sub(1).map(NifLoadTermNodeId),
                first_child: (index < depth).then_some(NifLoadTermNodeId(index + 1)),
                last_child: (index < depth).then_some(NifLoadTermNodeId(index + 1)),
                next_sibling: None,
            });
        }
        let bounded = bounded_root(nodes, Vec::new());
        let mut constructed = NifCallTermDocument::Integer(BigInt::from(17));
        for _ in 0..depth {
            constructed = NifCallTermDocument::Tuple(vec![Arc::new(constructed)]);
        }
        assert_eq!(bounded, constructed);
        assert_eq!(semantic_hash(&bounded), semantic_hash(&constructed));
    }

    #[test]
    fn map_equality_order_and_hash_ignore_wire_pair_order_and_collapse_last_value() {
        let first = bounded_map(&[("z", 1), ("a", 2)]);
        let reordered = bounded_map(&[("a", 2), ("z", 1)]);
        let duplicates = bounded_map(&[("z", 9), ("a", 2), ("z", 1)]);

        assert_eq!(first, reordered);
        assert_eq!(first.cmp(&reordered), Ordering::Equal);
        assert_eq!(semantic_hash(&first), semantic_hash(&reordered));
        assert_eq!(first, duplicates);
        assert_eq!(semantic_hash(&first), semantic_hash(&duplicates));
    }

    #[test]
    fn magic_reference_keeps_payload_but_compares_by_reference_identity() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let identity = domain.mint_ref([13, 0, 0]).expect("local reference");
        let program = Arc::new(29_u8);
        let observer = Arc::downgrade(&program);
        let magic = NifCallTermDocument::MagicReference {
            identity: identity.clone(),
            payload: MagicPayload::new(program),
        };
        let ordinary = NifCallTermDocument::Reference(identity.clone());
        assert_eq!(magic.reference(), Some(&identity));
        assert_eq!(magic.kind_name(), "reference");
        assert_eq!(magic, ordinary);
        assert_eq!(semantic_hash(&magic), semantic_hash(&ordinary));
        let retained = magic.clone();
        drop(magic);
        assert!(observer.upgrade().is_some());
        drop(retained);
        assert!(observer.upgrade().is_none());
    }

    #[test]
    fn local_fun_semantics_ignore_representation_only_header_fields() {
        let header = NifLoadFunHeader {
            kind: FunKind::Local,
            module: Atom::known("callback_fun"),
            function: Atom::known("first_name"),
            arity: 2,
            fun_label: 7,
            index: 11,
            old_index: 13,
            old_uniq: 17,
            new_uniq: Some([19; 16]),
            creator: None,
            env_len: 0,
        };
        let mut alternate = header.clone();
        alternate.function = Atom::known("representation_only_name");
        alternate.arity = 99;
        alternate.fun_label = 23;
        alternate.old_index = 29;
        alternate.new_uniq = Some([31; 16]);

        let first = bounded_root(
            vec![NifLoadTermNode {
                kind: NifLoadTermNodeKind::Fun(header),
                parent: None,
                first_child: None,
                last_child: None,
                next_sibling: None,
            }],
            Vec::new(),
        );
        let second = bounded_root(
            vec![NifLoadTermNode {
                kind: NifLoadTermNodeKind::Fun(alternate),
                parent: None,
                first_child: None,
                last_child: None,
                next_sibling: None,
            }],
            Vec::new(),
        );

        assert_eq!(first, second);
        assert_eq!(first.cmp(&second), Ordering::Equal);
        assert_eq!(semantic_hash(&first), semantic_hash(&second));
    }

    #[test]
    fn native_record_semantics_include_metadata_and_ordered_field_values() {
        let first = bounded_native_record(7);
        let same = bounded_native_record(7);
        let later = bounded_native_record(8);
        let tuple = NifCallTermDocument::Tuple(Vec::new());
        let map = bounded_map(&[]);

        assert_eq!(first, same);
        assert_eq!(semantic_hash(&first), semantic_hash(&same));
        assert!(first < later);
        assert!(tuple < first);
        assert!(first < map);

        let mut builder = NifLoadTermDocumentBuilder::default();
        builder.reserve_for_budget(32).unwrap();
        for event in [
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module: Atom::known("callback_record_module"),
                name: Atom::known("outer_record"),
                is_exported: true,
                field_count: 2,
            },
            OwnedTermBoundedVisitEvent::NativeRecordField {
                atom: Atom::known("a"),
                atom_table_index: 9,
            },
            OwnedTermBoundedVisitEvent::NativeRecordField {
                atom: Atom::known("b"),
                atom_table_index: 3,
            },
            OwnedTermBoundedVisitEvent::NativeRecordValue {
                atom_table_index: 3,
            },
            OwnedTermBoundedVisitEvent::Small(30),
            OwnedTermBoundedVisitEvent::NativeRecordValue {
                atom_table_index: 9,
            },
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module: Atom::known("callback_record_module"),
                name: Atom::known("inner_record"),
                is_exported: false,
                field_count: 1,
            },
            OwnedTermBoundedVisitEvent::NativeRecordField {
                atom: Atom::known("c"),
                atom_table_index: 4,
            },
            OwnedTermBoundedVisitEvent::NativeRecordValue {
                atom_table_index: 4,
            },
            OwnedTermBoundedVisitEvent::Small(40),
            OwnedTermBoundedVisitEvent::End,
            OwnedTermBoundedVisitEvent::End,
        ] {
            builder.visit(event).unwrap();
        }
        let document = builder.finish().unwrap();
        let root = document.root();
        let NifLoadTermNodeKind::NativeRecord { field_names, .. } = document.kind(root).unwrap()
        else {
            panic!("outer native record");
        };
        assert_eq!(
            document.native_field_names(*field_names).unwrap(),
            &[Atom::known("a"), Atom::known("b")]
        );
        assert_eq!(
            document.native_record_atom_indices(root),
            Some(([9, 3].as_slice(), [9, 3].as_slice()))
        );
        let inner = document.child_at(root, 0).unwrap();
        assert!(matches!(
            document.kind(inner),
            Some(NifLoadTermNodeKind::NativeRecord { .. })
        ));
        assert_eq!(
            document.kind(document.child_at(root, 1).unwrap()),
            Some(&NifLoadTermNodeKind::Small(30))
        );
        assert_eq!(
            document.kind(document.child_at(inner, 0).unwrap()),
            Some(&NifLoadTermNodeKind::Small(40))
        );
        let mut builder = NifLoadTermDocumentBuilder::default();
        builder.reserve_for_budget(16).unwrap();
        for event in [
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module: Atom::known("callback_record_module"),
                name: Atom::known("ordinary_record"),
                is_exported: true,
                field_count: 2,
            },
            OwnedTermBoundedVisitEvent::NativeRecordField {
                atom: Atom::known("a"),
                atom_table_index: 9,
            },
            OwnedTermBoundedVisitEvent::NativeRecordField {
                atom: Atom::known("b"),
                atom_table_index: 3,
            },
            OwnedTermBoundedVisitEvent::Small(90),
            OwnedTermBoundedVisitEvent::Small(30),
            OwnedTermBoundedVisitEvent::End,
        ] {
            builder.visit(event).unwrap();
        }
        let document = builder.finish().unwrap();
        let root = document.root();
        assert_eq!(
            document.native_record_atom_indices(root),
            Some(([9, 3].as_slice(), [9, 3].as_slice()))
        );
        assert_eq!(
            document.kind(document.child_at(root, 0).unwrap()),
            Some(&NifLoadTermNodeKind::Small(90))
        );
        assert_eq!(
            document.kind(document.child_at(root, 1).unwrap()),
            Some(&NifLoadTermNodeKind::Small(30))
        );
    }
}
