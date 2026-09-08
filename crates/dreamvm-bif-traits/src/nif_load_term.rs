//! Canonical source-free semantic terms for Rustler module-load callbacks.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
    OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection,
};
use dreamvm_term::{Pid, Port, Ref};
use erly_symbols::Atom;
use num_bigint::BigInt;
use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct OpenFrame {
    node: NifLoadTermNodeId,
    kind: OpenFrameKind,
    observed_children: usize,
    scalar_start: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Default)]
struct NifLoadTermDocumentBuilder {
    nodes: Vec<NifLoadTermNode>,
    frames: Vec<OpenFrame>,
    root: Option<NifLoadTermNodeId>,
    limbs: Vec<u64>,
    bytes: Vec<u8>,
    native_field_names: Vec<Atom>,
}

/// Structural failure while consuming one bounded semantic event stream.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum NifLoadTermDocumentRejection {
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        if self.nodes.iter().any(|node| {
            node.parent
                .is_some_and(|parent| parent.0 >= self.nodes.len())
        }) {
            return Err(NifLoadTermDocumentRejection::Unbalanced);
        }
        self.nodes.shrink_to_fit();
        self.limbs.shrink_to_fit();
        self.bytes.shrink_to_fit();
        self.native_field_names.shrink_to_fit();
        Ok(NifLoadTermDocument::from_bounded_visit(
            NifLoadTermDocumentParts {
                nodes: self.nodes,
                root,
                limbs: self.limbs,
                bytes: self.bytes,
                native_field_names: self.native_field_names,
            },
        ))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedTermBoundedVisitor for NifLoadTermDocumentBuilder {
    type Error = NifLoadTermDocumentRejection;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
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
                        sign: match sign {
                            dreamvm_term::FragmentBigIntSign::Positive => {
                                NifLoadBigIntSign::Positive
                            }
                            dreamvm_term::FragmentBigIntSign::Negative => {
                                NifLoadBigIntSign::Negative
                            }
                        },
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
                    NifLoadTermNodeKind::Fun(NifLoadFunHeader {
                        kind: match header.kind {
                            dreamvm_term::FunKind::Local => NifLoadFunKind::Local,
                            dreamvm_term::FunKind::External => NifLoadFunKind::External,
                        },
                        module: header.module,
                        function: header.function,
                        arity: header.arity,
                        fun_label: header.fun_label,
                        index: header.index,
                        old_index: header.old_index,
                        old_uniq: header.old_uniq,
                        new_uniq: header.new_uniq,
                        creator: header.creator,
                        env_len: header.env_len,
                    }),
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
            }
            OwnedTermBoundedVisitEvent::NativeRecordField { atom, .. } => {
                let Some(frame) = self.frames.last() else {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::NativeRecord { .. }) {
                    return Err(NifLoadTermDocumentRejection::Unbalanced);
                }
                self.native_field_names.push(atom);
            }
            OwnedTermBoundedVisitEvent::NativeRecordValue { .. } => {}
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
                        let end = self.native_field_names.len();
                        if end.saturating_sub(frame.scalar_start) != expected_field_names {
                            return Err(NifLoadTermDocumentRejection::ChildArity);
                        }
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

/// Signed magnitude for one arbitrary-precision integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NifLoadBigIntSign {
    /// Strictly positive magnitude.
    Positive,
    /// Strictly negative magnitude.
    Negative,
}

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

/// Complete metadata for one source-free fun node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NifLoadFunKind {
    /// Local closure.
    Local,
    /// External export.
    External,
}

/// Complete metadata for one source-free fun node.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NifLoadFunHeader {
    /// Local closure or external export.
    pub kind: NifLoadFunKind,
    /// Defining module.
    pub module: Atom,
    /// Function name retained by the VM representation.
    pub function: Atom,
    /// Declared arity.
    pub arity: u32,
    /// Loader-local label.
    pub fun_label: u32,
    /// ETF fun index.
    pub index: u32,
    /// Legacy fun index.
    pub old_index: i32,
    /// Legacy uniq value.
    pub old_uniq: u32,
    /// OTP MD5 uniq for a local closure.
    pub new_uniq: Option<[u8; 16]>,
    /// Creator for a local closure.
    pub creator: Option<Pid>,
    /// Exact environment value count.
    pub env_len: usize,
}

/// Scalar or compound family retained in a source-free semantic document.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NifLoadTermNodeKind {
    /// Canonical signed i61 integer.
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
        sign: NifLoadBigIntSign,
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
    /// Tuple with `arity` direct children.
    Tuple {
        /// Exact direct-child count.
        arity: usize,
    },
    /// Cons cell with exactly two direct children.
    Cons,
    /// Map with key and value children in canonical pair order.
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
/// Construction is restricted to the bounded semantic visitor, which checks
/// topology and scalar extents before it seals these parts.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NifLoadTermDocument {
    nodes: Vec<NifLoadTermNode>,
    root: NifLoadTermNodeId,
    limbs: Vec<u64>,
    bytes: Vec<u8>,
    native_field_names: Vec<Atom>,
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
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[doc(hidden)]
pub enum NifCallTermDocument {
    /// Arbitrary-precision integer.
    Integer(BigInt),
    /// Canonical atom identity.
    Atom(Atom),
    /// Tuple fields in source order.
    Tuple(Vec<Arc<Self>>),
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
        }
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
            Some(NifLoadTermNodeKind::Binary { .. }) => "binary",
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum NifLoadTermDocumentCapacityRequest {
    /// The source cursor needs this total opaque traversal-stack capacity.
    CursorWork(usize),
    /// Destination semantic storage must reserve for this work slice.
    DocumentWork(usize),
}

/// Progress from one bounded source-free semantic document build.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use = "a semantic document session must resume, finish, or recover its source"]
#[doc(hidden)]
pub struct NifLoadTermDocumentSession {
    cursor: OwnedTermVisitCursor,
    document: NifLoadTermDocumentBuilder,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl NifLoadTermDocumentSession {
    /// Retain `source` without reading it or allocating traversal storage.
    #[must_use]
    pub fn new(source: OwnedTerm) -> Self {
        Self {
            cursor: OwnedTermVisitCursor::new(source),
            document: NifLoadTermDocumentBuilder::default(),
        }
    }

    /// Recover the exact source retained by this session.
    #[must_use]
    pub fn into_source(self) -> OwnedTerm {
        self.cursor.into_source()
    }

    /// Grow the opaque traversal stack between source-read continuations.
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
        if work_budget == 0 {
            return NifLoadTermDocumentProgress::Failed {
                source: self.into_source(),
                rejection: NifLoadTermDocumentSessionRejection::EmptyWorkBudget,
                work_charged: 0,
            };
        }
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct NifLoadTermDocumentCapacityFailure {
    /// Move-only continuation.
    pub session: NifLoadTermDocumentSession,
    /// Exact cursor rejection.
    pub rejection: OwnedTermVisitCursorCapacityRejection,
}
