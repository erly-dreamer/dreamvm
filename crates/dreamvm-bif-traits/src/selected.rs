//! Selected lexical stateless-BIF call boundary.

use core::{any::Any, cmp::Ordering, marker::PhantomData};

use crate::cost::{
    BifCostMetadata, BifCostPole, BifVisibility, EmbeddedBifCostOverlay, ResolvedBifCostProvenance,
};
use dreamvm_error::{Class, TrapFuture, YieldingBifStart};
use dreamvm_term::{
    BuiltTerm, LexicalFunctionArityArgument, MagicPayload, OwnedBinaryBytes, Pid, Port,
    PreparedResidentBinaryMatchSource, PreparedResidentBinaryMatchValue, PreparedTermBuildPlan,
    Ref, RegionSetIntegerSignMagnitude, RegionSetListItem, RegionSetListVisit, RegionSetNumber,
    RegionSetPinnedTerm, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
    RegionSetTermRef, RegionSetTermRefRejection, RegionSetTermWalkControl, RegionSetTermWalkEdge,
    RegionSetTermWalkEvent, RegionSetTermWalkVisit, ResourceRef, TermBuildRootCohort, TermBuilder,
};
use erly_symbols::Atom;
use num_bigint::BigInt as NumBigInt;

pub use dreamvm_term::{LexicalBoundedMapField, RegionSetBoundedMapProjection};

/// Why one lexical BIF argument could not be projected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BifArgAccessRejection {
    /// The argument ordinal is outside the exact evaluated cohort.
    OutOfRange {
        /// Requested zero-based argument ordinal.
        index: usize,
        /// Exact argument count in the cohort.
        len: usize,
    },
    /// The destination owner rejected the resident value.
    Resident(RegionSetTermRefRejection),
    /// The resident graph could not answer a semantic projection.
    Projection(RegionSetTermProjectionRejection),
    /// The private backend violated its visitor protocol.
    BackendInvariant,
}

/// Higher-ranked visitor used by the private process-scope adapter.
///
/// The visitor receives an owner-joined lower view and cannot retain it. This
/// is an implementation seam, not a BIF authoring API.
#[doc(hidden)]
pub trait RegionTermRefVisitor {
    /// Visit one joined value.
    fn visit<'view>(&mut self, value: RegionSetTermRef<'view>);
}

/// Higher-ranked pair visitor used by exact equality and pair projections.
#[doc(hidden)]
pub trait RegionTermRefPairVisitor {
    /// Visit two values joined to the same destination owner.
    fn visit<'view>(&mut self, left: RegionSetTermRef<'view>, right: RegionSetTermRef<'view>);
}

/// Erased implementation seam behind one lexical [`TermScope`].
///
/// Implementations retain the exact process owner and argument holder. They
/// lend joined values only through higher-ranked visitors and never return an
/// execution word, owner, slot, or storage projection.
#[doc(hidden)]
pub trait TermScopeBackend {
    /// Exact number of values in the evaluated call cohort.
    fn argument_count(&self) -> usize;

    /// Lend one joined argument to `visitor`.
    fn with_argument(
        &self,
        index: usize,
        visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection>;

    /// Lend two joined arguments under one owner borrow.
    fn with_argument_pair(
        &self,
        left: usize,
        right: usize,
        visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection>;

    /// Return the bounded structural length used by the dynamic cost DSL.
    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection>;
}

/// Nonowning field view lent by exact lexical map lookup.
///
/// Resident and immutable Store-backed children share this read-only surface.
/// It grants no result installation, ownership conversion or thread transfer.
pub use dreamvm_term::{
    RegionSetMapLookupRejection as MapLookupRejection, RegionSetMapValueRef as MapValueRef,
};

/// Invariant identity shared by one call's arguments and installation target.
#[doc(hidden)]
pub struct NativeCallBrand {
    _private: u8,
}

impl NativeCallBrand {
    /// Mint a fresh lexical brand value on the caller's stack.
    #[must_use]
    pub const fn new() -> Self {
        Self { _private: 0 }
    }
}

impl Default for NativeCallBrand {
    fn default() -> Self {
        Self::new()
    }
}

/// One lexical, representation-neutral term access scope.
///
/// The scope is copyable because it carries only a shared call-local facade.
/// Its private brand and `Rc` marker keep projected handles inside one native
/// call and off other threads.
#[derive(Clone, Copy)]
pub struct TermScope<'call> {
    brand: &'call NativeCallBrand,
    backend: &'call dyn TermScopeBackend,
    _invariant: PhantomData<fn(&'call mut ()) -> &'call mut ()>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

impl<'call> TermScope<'call> {
    /// Join one private backend to a fresh call brand.
    #[doc(hidden)]
    #[must_use]
    pub fn from_backend(
        brand: &'call NativeCallBrand,
        backend: &'call dyn TermScopeBackend,
    ) -> Self {
        Self {
            brand,
            backend,
            _invariant: PhantomData,
            _thread_bound: PhantomData,
        }
    }
}

/// One copyable lexical BEAM term handle.
///
/// The joined lower view is borrowed rather than stored, so copying this
/// facade never copies an owner or execution word. Structural children are
/// lent through nested higher-ranked callbacks.
#[derive(Clone, Copy)]
pub struct TermRef<'view> {
    original_argument: Option<usize>,
    brand: &'view NativeCallBrand,
    joined: &'view RegionSetTermRef<'view>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Move-only prepared bitstring range for one return build.
///
/// The lower source authority and source-relative coordinates remain private.
/// The call brand prevents another native call from consuming the recipe,
/// while the invariant and thread-bound markers keep it inside the lexical
/// selected-call boundary.
#[doc(hidden)]
#[must_use = "a prepared binary-part range must be built or retired"]
pub struct NativeBinaryPartRange<'view> {
    original_argument: Option<usize>,
    brand: &'view NativeCallBrand,
    source: PreparedResidentBinaryMatchSource,
    bit_start: u64,
    bit_len: u64,
    _invariant: PhantomData<fn(&'view mut ()) -> &'view mut ()>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// One callback-scoped view of an opaque resident resource payload.
///
/// This view exposes neither the cloneable resource owner nor close authority.
/// Typed payload access remains inside a higher-ranked callback.
#[derive(Clone, Copy)]
pub struct LexicalResourceRef<'view> {
    type_name: &'static str,
    erased: &'view dyn Any,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// One callback-scoped view of a payload-bearing reference.
///
/// This view exposes neither the cloneable payload owner nor VM identity
/// authority. Typed payload access and identity inspection remain inside a
/// higher-ranked callback.
#[derive(Clone, Copy)]
pub struct LexicalMagicRef<'view> {
    identity: &'view Ref,
    payload: &'view MagicPayload,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Rootless node identity projected from an OTP node-container term.
///
/// Identity-bearing pids, ports, and references carry their canonical node
/// atom. DREAM-native resources are internal OTP references but deliberately
/// expose no identity owner, so their local node is supplied by the process
/// capability at the call site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexicalNodeContainer {
    /// The container carries its own internal or external node identity.
    IdentityNode(Atom),
    /// A DREAM-native resource whose node is the current VM's local node.
    LocalResource,
}

/// Allocation-free sign and magnitude classification of one BEAM integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermIntegerSignMagnitude {
    /// Zero or a positive integer representable by one machine word.
    Nonnegative(u64),
    /// A negative integer whose absolute magnitude fits one machine word.
    Negative(u64),
    /// A positive integer wider than one machine word.
    PositiveOverflow,
    /// A negative integer wider than one machine word.
    NegativeOverflow,
    /// A floating-point number.
    Float,
    /// Any nonnumeric term family.
    NotInteger,
}

impl LexicalResourceRef<'_> {
    /// Rust type name retained by the opaque resource descriptor.
    #[must_use]
    pub fn type_name(self) -> &'static str {
        self.type_name
    }

    /// Lend the payload when its concrete Rust type matches `T`.
    pub fn with_downcast<T: Any, R>(
        self,
        read: impl for<'resource> FnOnce(&'resource T) -> R,
    ) -> Option<R> {
        self.erased.downcast_ref::<T>().map(read)
    }
}

impl LexicalMagicRef<'_> {
    /// Publish this existing weak association before formatting its identity.
    ///
    /// Returns no payload owner or resident storage handle.
    ///
    /// # Errors
    ///
    /// Returns `IdentityMismatch` if the shell does not own this reference, or
    /// `IdentityCollision` if another live payload owns the same identity.
    pub fn save_text_identity(self) -> Result<Ref, dreamvm_term::MagicReferenceSaveError> {
        self.payload.save_reference(self.identity)?;
        Ok(self.identity.clone())
    }

    /// Whether this shell carries the exact expected reference identity.
    #[must_use]
    pub fn identity_matches(self, expected: &Ref) -> bool {
        self.identity == expected
    }

    /// Lend the opaque payload when its concrete Rust type matches `T`.
    pub fn with_downcast<T: Any, R>(
        self,
        read: impl for<'payload> FnOnce(&'payload T) -> R,
    ) -> Option<R> {
        self.payload.downcast_ref::<T>().map(read)
    }

    /// Clone a typed resource owner for a bounded BIF-owned operation.
    ///
    /// The returned `Arc` owns only the payload allocation. It does not make
    /// the canonical BEAM reference a GC root. Callers must keep the original
    /// lexical reference live for the whole operation and retire the clone
    /// before its last canonical root can be lost.
    #[doc(hidden)]
    pub fn downcast_arc<T: Any + Send + Sync>(self) -> Option<std::sync::Arc<T>> {
        self.payload.downcast_arc::<T>()
    }
}

/// One lexical item lent by a bounded selected list walk.
pub enum TermRefListItem<'view> {
    /// One proper-list spine element.
    Element(TermRef<'view>),
    /// The final non-list tail of an improper list.
    ImproperTail(TermRef<'view>),
}

/// How one bounded selected list walk ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermRefListVisit {
    /// The list ended at nil.
    Proper {
        /// Number of proper-list elements lent.
        elements: usize,
    },
    /// The list ended at a non-list tail, which was lent once.
    Improper {
        /// Number of proper-list elements lent before the tail.
        elements: usize,
    },
    /// The visitor requested an early stop.
    Stopped {
        /// Number of proper-list elements lent before the stop.
        elements: usize,
    },
    /// The caller-requested element bound was reached first.
    Limit {
        /// Number of proper-list elements lent before the bound.
        elements: usize,
    },
    /// One owner-validated cons cell repeated in this spine.
    Cycle {
        /// Number of distinct proper-list elements lent first.
        elements: usize,
    },
}

/// Structural role through which a lexical walk reached one value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermRefWalkEdge {
    /// The selected root.
    Root,
    /// One selected tuple element.
    TupleElement {
        /// Zero-based tuple element ordinal.
        index: usize,
    },
    /// The head of one selected cons cell.
    ListHead,
    /// The tail of one selected cons cell.
    ListTail,
}

/// One non-escaping event in a depth-first lexical term walk.
pub enum TermRefWalkEvent<'view> {
    /// A value is entering the active path.
    Enter {
        /// Structural role from its parent.
        edge: TermRefWalkEdge,
        /// Value lent only for this callback invocation.
        value: TermRef<'view>,
    },
    /// A descended value and its selected children have completed.
    Leave {
        /// Structural role from its parent.
        edge: TermRefWalkEdge,
    },
}

/// Closed child-selection vocabulary for a lexical term walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermRefWalkControl {
    /// Do not inspect children of this value.
    Skip,
    /// Descend into one tuple element.
    TupleElement {
        /// Zero-based tuple element ordinal.
        index: usize,
    },
    /// Descend into the head and then tail of one cons cell.
    ListCell,
    /// Stop without inspecting another value.
    Stop,
}

/// How one lexical depth-first walk ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermRefWalkVisit {
    /// Every selected child completed.
    Complete {
        /// Number of values that entered the walk.
        entered: usize,
    },
    /// The callback stopped the walk.
    Stopped {
        /// Number of values that entered before the stop.
        entered: usize,
    },
    /// A compound value repeated on its own active path.
    Cycle {
        /// Number of values that entered before the repeated edge.
        entered: usize,
    },
}

impl<'view> TermRef<'view> {
    /// Lend the exact owner-joined lower view to one lexical consumer.
    ///
    /// The higher-ranked callback cannot retain the view or extract its
    /// resident word. This joins BIF and interpreter readers at one lower
    /// validation authority without constructing a second term owner.
    #[doc(hidden)]
    pub fn with_joined<R>(
        self,
        read: impl for<'joined> FnOnce(&'joined RegionSetTermRef<'joined>) -> R,
    ) -> R {
        read(self.joined)
    }

    /// Compare two values' physical BEAM word identity within one lexical call.
    ///
    /// Equal heap terms with distinct cells return false. This exposes only a
    /// boolean; neither execution word nor owner coordinate leaves the call.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the two views have different call
    /// brands or resident owners.
    pub fn same_tagged_word(
        self,
        other: TermRef<'_>,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        if !core::ptr::eq(self.brand, other.brand) {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        self.joined.same_tagged_word(other.joined)
    }

    /// Project the BEAM-visible family without exposing resident storage.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined source is malformed
    /// or semantic projection scratch cannot be allocated.
    pub fn class(self) -> Result<dreamvm_term::LexicalTermClass, RegionSetTermProjectionRejection> {
        self.joined.class()
    }

    /// Project one exact atom-keyed map value as an atom or small integer.
    ///
    /// The nested option distinguishes a missing key from a present value
    /// outside those scalar families. `pair_limit` bounds the semantic map
    /// walk before any key is inspected.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined map is malformed or
    /// semantic projection scratch cannot be allocated.
    #[allow(
        clippy::type_complexity,
        reason = "nested options distinguish absent key, atom value, small integer and other scalar families"
    )]
    pub fn atom_map_scalar(
        self,
        key: &Atom,
        pair_limit: usize,
    ) -> Result<Option<(Option<Atom>, Option<i64>)>, RegionSetTermProjectionRejection> {
        self.joined.atom_map_scalar(key, pair_limit)
    }

    /// Project one bounded map into source-free scalar and small-tuple roles.
    /// Hybrid Store entries and resident overlay entries are joined by the
    /// term owner; this lexical handle never exports a word or Fragment root.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the map or a selected field is
    /// malformed, or projection storage cannot be allocated. Exceeding the
    /// pair bound returns `Limit` instead.
    pub fn bounded_map_pairs(
        self,
        pair_limit: usize,
        tuple_small_limit: usize,
    ) -> Result<RegionSetBoundedMapProjection, RegionSetTermProjectionRejection> {
        self.joined.bounded_map_pairs(pair_limit, tuple_small_limit)
    }

    /// Visit an atom-keyed map list without detaching its nested value.
    /// Each callback receives a source-free scalar or small-tuple projection
    /// while the complete map remains borrowed through this exact call.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed storage or allocation
    /// failure. Missing keys and non-map inputs return `None`.
    pub fn visit_atom_map_list(
        self,
        key: &Atom,
        tuple_limit: usize,
        visit: impl FnMut(LexicalBoundedMapField) -> bool,
    ) -> Result<Option<RegionSetListVisit>, RegionSetTermProjectionRejection> {
        self.joined.visit_atom_map_list(key, tuple_limit, visit)
    }

    /// Copy a named map value's iodata into initialized bytes.
    ///
    /// Missing keys, non-map inputs, invalid iodata, and cyclic list paths
    /// return `None`. Only bytes leave the lexical owner borrow.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed owner storage or failure
    /// to allocate traversal scratch or output bytes.
    pub fn atom_map_iodata(
        self,
        key: &Atom,
    ) -> Result<Option<Vec<u8>>, RegionSetTermProjectionRejection> {
        self.joined.atom_map_iodata(key)
    }

    /// Project a socket send message's optional destination into host facts.
    ///
    /// Absent and invalid fields remain distinct; no nested owner is lent.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed storage or manifest
    /// joins, or failure to allocate output and traversal scratch.
    pub fn socket_message_address(
        self,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketAddress>,
        RegionSetTermProjectionRejection,
    > {
        self.joined.socket_message_address()
    }

    /// Project a socket send message's ordered control list into host facts.
    ///
    /// Invalid list grammar and active cycles remain distinct from absence.
    /// No nested owner is lent, and signed integers retain all 64 bits.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed storage or manifest
    /// joins, or failure to allocate output and traversal scratch.
    pub fn socket_message_controls(
        self,
    ) -> Result<
        dreamvm_term::LexicalSocketField<Vec<dreamvm_term::LexicalSocketControlMessage>>,
        RegionSetTermProjectionRejection,
    > {
        self.joined.socket_message_controls()
    }

    /// Project a signed small integer.
    #[must_use]
    pub fn as_small(self) -> Option<i64> {
        self.joined.as_small()
    }

    /// Project canonical atom identity.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for an invalid resident atom.
    pub fn as_atom(self) -> Result<Option<Atom>, RegionSetTermProjectionRejection> {
        self.joined.as_atom()
    }

    /// Project the canonical module and name of one native record.
    ///
    /// Non-record values return `Ok(None)`. The result carries only cloned
    /// atom identities and exposes no field, resident owner, or storage
    /// coordinate.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn native_record_identity(
        self,
    ) -> Result<Option<(Atom, Atom)>, RegionSetTermProjectionRejection> {
        self.joined
            .with_native_record(|record| (record.module().clone(), record.name().clone()))
    }

    /// Inspect native-record metadata while the exact owner is borrowed.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the resident descriptor is invalid
    /// for this exact owner.
    pub fn with_native_record<R>(
        self,
        read: impl for<'record> FnOnce(dreamvm_term::RegionSetNativeRecordRef<'record>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_native_record(read)
    }

    /// Lend one native-record field through the source's exact lexical owner.
    ///
    /// A non-record or absent field returns `None`. The child cannot escape
    /// the callback as an execution word or owner coordinate.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the resident record descriptor or
    /// selected child word is invalid for this exact owner.
    pub fn with_native_record_field<R>(
        self,
        field: &Atom,
        read: impl for<'child> FnOnce(TermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_native_record_field(field, |child| {
            read(TermRef {
                original_argument: None,
                brand: self.brand,
                joined: &child,
                _thread_bound: PhantomData,
            })
        })
    }

    /// Project one finite number into owned scalar vocabulary.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage or an
    /// allocation failure while copying a bignum.
    pub fn as_number(self) -> Result<Option<TermNumber>, RegionSetTermProjectionRejection> {
        self.joined.as_number().map(|number| {
            number.map(|number| match number {
                RegionSetNumber::Small(value) => TermNumber::Integer(NumBigInt::from(value)),
                RegionSetNumber::BigInt(value) => TermNumber::Integer(value),
                RegionSetNumber::Float(value) => TermNumber::Float(value),
            })
        })
    }

    /// Classify one integer without allocating an owned bignum.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn integer_sign_magnitude(
        self,
    ) -> Result<TermIntegerSignMagnitude, RegionSetTermProjectionRejection> {
        self.joined
            .integer_sign_magnitude()
            .map(|value| match value {
                RegionSetIntegerSignMagnitude::Nonnegative(value) => {
                    TermIntegerSignMagnitude::Nonnegative(value)
                }
                RegionSetIntegerSignMagnitude::Negative(value) => {
                    TermIntegerSignMagnitude::Negative(value)
                }
                RegionSetIntegerSignMagnitude::PositiveOverflow => {
                    TermIntegerSignMagnitude::PositiveOverflow
                }
                RegionSetIntegerSignMagnitude::NegativeOverflow => {
                    TermIntegerSignMagnitude::NegativeOverflow
                }
                RegionSetIntegerSignMagnitude::Float => TermIntegerSignMagnitude::Float,
                RegionSetIntegerSignMagnitude::NotInteger => TermIntegerSignMagnitude::NotInteger,
            })
    }

    /// Classify one `is_function/2` arity operand without retaining it.
    ///
    /// The result distinguishes an exact callable arity from a nonnegative
    /// integer that can never match and an invalid negative or noninteger
    /// operand. It exposes no resident owner or storage coordinate.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn function_arity_argument(
        self,
    ) -> Result<LexicalFunctionArityArgument, RegionSetTermProjectionRejection> {
        self.joined.function_arity_argument()
    }

    /// Project the callable arity of one function value.
    ///
    /// Nonfunction values return `Ok(None)`. The result exposes only scalar
    /// arity metadata, never the function environment or resident owner.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn callable_arity(self) -> Result<Option<u32>, RegionSetTermProjectionRejection> {
        self.joined.callable_arity()
    }

    /// Lend one canonical PID identity for this callback invocation.
    ///
    /// Ports, references (including aliases), and non-PID values return
    /// `Ok(None)` without invoking `read`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection before invoking `read` when resident
    /// storage is malformed.
    pub fn with_pid<R>(
        self,
        read: impl for<'identity> FnOnce(&'identity Pid) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_pid(read)
    }

    /// Project one canonical port identity.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn as_port(self) -> Result<Option<Port>, RegionSetTermProjectionRejection> {
        self.joined.as_port()
    }

    /// Lend one opaque resource payload from this exact resident owner.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn with_resource<R>(
        self,
        read: impl for<'resource> FnOnce(LexicalResourceRef<'resource>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_resource_view(|type_name, erased| {
            read(LexicalResourceRef {
                type_name,
                erased,
                _thread_bound: PhantomData,
            })
        })
    }

    /// Retain one opaque native resource for an operation that outlives this
    /// lexical read, such as a socket I/O trap.
    ///
    /// The returned handle retains the resource allocation and closed state;
    /// it carries no process word or RegionSet owner. Callers must validate
    /// its concrete payload type before performing a resource operation.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn retain_resource(self) -> Result<Option<ResourceRef>, RegionSetTermProjectionRejection> {
        self.joined.as_resource_ref()
    }

    /// Project rootless function identity and scalar metadata.
    ///
    /// Captured terms remain in the resident owner and cannot escape this view.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn fun_metadata(
        self,
    ) -> Result<Option<dreamvm_term::RegionSetFunMetadata>, RegionSetTermProjectionRejection> {
        self.joined.fun_metadata()
    }

    /// Lend one payload-bearing reference from this exact resident owner.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn with_magic_ref<R>(
        self,
        read: impl for<'reference> FnOnce(LexicalMagicRef<'reference>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_magic_ref(|identity, payload| {
            read(LexicalMagicRef {
                identity,
                payload,
                _thread_bound: PhantomData,
            })
        })
    }

    /// Lend one ordinary reference identity for this callback invocation.
    ///
    /// Payload-bearing magic references and every non-reference family return
    /// `Ok(None)` without invoking `read`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn with_ordinary_ref<R>(
        self,
        read: impl for<'identity> FnOnce(&'identity Ref) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_ordinary_ref(read)
    }

    /// Project the node role of one OTP node container.
    ///
    /// This returns only a canonical atom or the scalar local-resource role.
    /// It exposes no identity, resource handle, owner, or storage coordinate.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn node_container_node(
        self,
    ) -> Result<Option<LexicalNodeContainer>, RegionSetTermProjectionRejection> {
        match self.class()? {
            dreamvm_term::LexicalTermClass::Pid => self
                .joined
                .with_pid(|pid| LexicalNodeContainer::IdentityNode(pid.node_atom()))
                .and_then(|node| {
                    node.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                        .map(Some)
                }),
            dreamvm_term::LexicalTermClass::Port => self
                .joined
                .as_port()
                .and_then(|port| {
                    port.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                })
                .map(|port| Some(LexicalNodeContainer::IdentityNode(port.node_atom()))),
            dreamvm_term::LexicalTermClass::Reference => {
                if let Some(node) = self.joined.with_ordinary_ref(|reference| {
                    LexicalNodeContainer::IdentityNode(reference.node_atom())
                })? {
                    return Ok(Some(node));
                }
                self.joined
                    .with_magic_ref(|reference, _| {
                        LexicalNodeContainer::IdentityNode(reference.node_atom())
                    })
                    .and_then(|node| {
                        node.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                            .map(Some)
                    })
            }
            dreamvm_term::LexicalTermClass::Resource => self
                .joined
                .with_resource_view(|_, _| LexicalNodeContainer::LocalResource)
                .and_then(|role| {
                    role.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                        .map(Some)
                }),
            _ => Ok(None),
        }
    }

    /// Lend one whole-byte resident binary for this callback invocation.
    ///
    /// Leased storage is borrowed directly. Inline storage uses bounded
    /// call-local fallback bytes. Whole-byte match-context views are copied
    /// into aligned call-local storage. Partial bitstrings and non-binary
    /// values return `Ok(None)` without invoking `read`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection before invoking `read` when resident
    /// storage is malformed.
    pub fn with_binary_bytes<R>(
        self,
        read: impl for<'bytes> FnOnce(&'bytes [u8]) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_binary_bytes(read)
    }

    /// Lend one exact resident binary byte window.
    ///
    /// Invalid windows and non-binary values return `Ok(None)` without
    /// invoking `read`. A valid zero-length window invokes `read` once.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection before invoking `read` when resident
    /// storage is malformed.
    pub fn with_binary_window<R>(
        self,
        start: usize,
        len: usize,
        read: impl for<'bytes> FnOnce(&'bytes [u8]) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_binary_window(start, len, read)
    }

    /// Copy one whole-byte resident binary into owned bytes.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed storage or allocation
    /// failure.
    pub fn as_binary_bytes(self) -> Result<Option<Vec<u8>>, RegionSetTermProjectionRejection> {
        self.joined.as_binary_bytes()
    }

    /// Copy whole-byte bitstrings into aligned bytes, including views whose
    /// backing storage begins at an unaligned bit offset.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed storage or allocation
    /// failure.
    pub fn copy_aligned_bitstring_bytes(
        self,
    ) -> Result<Option<Vec<u8>>, RegionSetTermProjectionRejection> {
        self.joined.copy_aligned_bitstring_bytes()
    }

    /// Return the exact bit extent of a binary, bitstring, or match context's
    /// remaining window.
    ///
    /// This sizing-only projection copies no payload and exposes no owner or
    /// storage coordinate.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn bitstring_bit_len(self) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        self.joined.bitstring_bit_len()
    }

    /// Observe whether a bitstring uses inline heap storage.
    ///
    /// Qualified inline storage corresponds to OTP heap binaries. Leased
    /// windows and match contexts correspond to sub binaries, regardless of
    /// visible length. Non-bitstrings return `None`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn bitstring_is_inline(self) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        self.joined.bitstring_is_inline()
    }

    /// Return OTP's referenced allocation size for one bitstring.
    ///
    /// Inline values report complete bytes in their visible bit extent;
    /// leased windows report their retained allocation, without exposing it.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the binary window, match context, or
    /// retained lease does not satisfy this owner's projection contract.
    pub fn bitstring_referenced_byte_size(
        self,
    ) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        self.joined.bitstring_referenced_byte_size()
    }

    /// Prepare one checked whole-byte binary range for a destination build.
    ///
    /// The byte extent is validated before the lower match source is
    /// prepared. A live match context addresses its remaining window, so the
    /// recipe adds the current cursor without exposing it to the provider.
    /// Partial bitstrings, non-bitstrings, and invalid ranges return
    /// `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage or when
    /// the lower source authority cannot be prepared.
    pub fn prepare_binary_part_range(
        self,
        byte_start: u64,
        byte_len: u64,
    ) -> Result<Option<NativeBinaryPartRange<'view>>, RegionSetTermProjectionRejection> {
        let Some(subject_bit_len) = self.joined.bitstring_bit_len()? else {
            return Ok(None);
        };
        if !subject_bit_len.is_multiple_of(8) {
            return Ok(None);
        }
        let Some(byte_end) = byte_start.checked_add(byte_len) else {
            return Ok(None);
        };
        if byte_end > subject_bit_len / 8 {
            return Ok(None);
        }
        let Some(relative_bit_start) = byte_start.checked_mul(8) else {
            return Ok(None);
        };
        let Some(bit_len) = byte_len.checked_mul(8) else {
            return Ok(None);
        };
        self.prepare_range_with_bit_len(subject_bit_len, relative_bit_start, bit_len)
    }

    /// Prepare a checked bit range from a bitstring for one destination build.
    /// The range is relative to the visible subject, including match cursors.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn prepare_bitstring_range(
        self,
        relative_bit_start: u64,
        bit_len: u64,
    ) -> Result<Option<NativeBinaryPartRange<'view>>, RegionSetTermProjectionRejection> {
        let Some(subject_bit_len) = self.joined.bitstring_bit_len()? else {
            return Ok(None);
        };
        self.prepare_range_with_bit_len(subject_bit_len, relative_bit_start, bit_len)
    }

    fn prepare_range_with_bit_len(
        self,
        subject_bit_len: u64,
        relative_bit_start: u64,
        bit_len: u64,
    ) -> Result<Option<NativeBinaryPartRange<'view>>, RegionSetTermProjectionRejection> {
        let Some(relative_end) = relative_bit_start.checked_add(bit_len) else {
            return Ok(None);
        };
        if relative_end > subject_bit_len {
            return Ok(None);
        }
        let Some(source) = self.joined.prepare_binary_match_source()? else {
            return Ok(None);
        };
        if source.bits_remaining() != subject_bit_len {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        let bit_start = source
            .bit_position()
            .checked_add(relative_bit_start)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let bit_end = bit_start
            .checked_add(bit_len)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if bit_end > source.bit_end() {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        Ok(Some(NativeBinaryPartRange {
            original_argument: self.original_argument,
            brand: self.brand,
            source,
            bit_start,
            bit_len,
            _invariant: PhantomData,
            _thread_bound: PhantomData,
        }))
    }

    /// Whether this value is the empty list.
    #[must_use]
    pub fn is_nil(self) -> bool {
        self.joined.is_nil()
    }

    /// Compare two values with BEAM exact equality.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either resident graph is invalid.
    pub fn exact_equal(self, other: Self) -> Result<bool, RegionSetTermProjectionRejection> {
        self.joined.exact_equal(other.joined)
    }

    /// Compare two values with BEAM numeric-equivalence equality.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either resident graph is invalid.
    pub fn equivalent_equal(self, other: Self) -> Result<bool, RegionSetTermProjectionRejection> {
        self.joined.equivalent_equal(other.joined)
    }

    /// Compare two values under the BEAM total-term order.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either resident graph is invalid.
    pub fn total_cmp(self, other: Self) -> Result<Ordering, RegionSetTermProjectionRejection> {
        self.joined.total_cmp(other.joined)
    }

    /// Hash this value under the resident exact-equality law.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the resident graph is invalid.
    pub fn exact_hash(self) -> Result<u64, RegionSetTermProjectionRejection> {
        self.joined.exact_hash()
    }

    /// Project one direct tuple's arity.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the resident graph is invalid.
    pub fn tuple_arity(self) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        self.joined.tuple_arity()
    }

    /// Lend one exact atom-keyed map field within a synchronous work bound.
    ///
    /// # Errors
    /// Returns a projection rejection for malformed storage or excess candidates.
    ///
    /// A field cannot escape the original lexical read:
    ///
    /// ```compile_fail
    /// use dreamvm_bif_traits::{MapValueRef, TermRef};
    /// fn escape<'call>(map: TermRef<'call>) -> MapValueRef<'call> {
    ///     map.with_atom_map_value(&erly_symbols::Atom::known("field"), 8, |value| value)
    ///         .unwrap().unwrap()
    /// }
    /// ```
    pub fn with_atom_map_value<R>(
        self,
        key: &Atom,
        pair_limit: usize,
        read: impl for<'child> FnOnce(MapValueRef<'child>) -> R,
    ) -> Result<Option<R>, MapLookupRejection> {
        self.joined.with_atom_map_value(key, pair_limit, read)
    }

    /// Lend one exact binary-keyed map field within a synchronous work bound.
    ///
    /// # Errors
    /// Returns a projection rejection for malformed storage or excess candidates.
    pub fn with_binary_map_value<R>(
        self,
        key: &[u8],
        pair_limit: usize,
        read: impl for<'child> FnOnce(MapValueRef<'child>) -> R,
    ) -> Result<Option<R>, MapLookupRejection> {
        self.joined.with_binary_map_value(key, pair_limit, read)
    }

    /// Lend one direct tuple element.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the resident graph is invalid.
    pub fn with_tuple_element<R>(
        self,
        index: usize,
        read: impl for<'child> FnOnce(TermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_tuple_element(index, |child| {
            read(TermRef {
                original_argument: None,
                brand: self.brand,
                joined: &child,
                _thread_bound: PhantomData,
            })
        })
    }

    /// Lend the head and tail of one direct cons cell.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the resident graph is invalid.
    pub fn with_cons<R>(
        self,
        read: impl for<'child> FnOnce(TermRef<'child>, TermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_cons(|head, tail| {
            read(
                TermRef {
                    original_argument: None,
                    brand: self.brand,
                    joined: &head,
                    _thread_bound: PhantomData,
                },
                TermRef {
                    original_argument: None,
                    brand: self.brand,
                    joined: &tail,
                    _thread_bound: PhantomData,
                },
            )
        })
    }

    /// Lend one list spine sequentially without exposing resident storage.
    ///
    /// The callback receives each element and an optional improper tail under
    /// a fresh higher-ranked borrow. The walk is iterative, detects an actual
    /// repeated cons coordinate, and stops at `element_limit`. A `false`
    /// callback result stops before another cell is inspected.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when a traversed resident cons cell is
    /// malformed for the exact owner.
    pub fn visit_list(
        self,
        element_limit: usize,
        mut visit: impl for<'child> FnMut(TermRefListItem<'child>) -> bool,
    ) -> Result<TermRefListVisit, RegionSetTermProjectionRejection> {
        let result = self.joined.visit_list(element_limit, |item| match item {
            RegionSetListItem::Element(value) => visit(TermRefListItem::Element(TermRef {
                original_argument: None,
                brand: self.brand,
                joined: &value,
                _thread_bound: PhantomData,
            })),
            RegionSetListItem::ImproperTail(value) => {
                visit(TermRefListItem::ImproperTail(TermRef {
                    original_argument: None,
                    brand: self.brand,
                    joined: &value,
                    _thread_bound: PhantomData,
                }))
            }
        })?;
        Ok(match result {
            RegionSetListVisit::Proper { elements } => TermRefListVisit::Proper { elements },
            RegionSetListVisit::Improper { elements } => TermRefListVisit::Improper { elements },
            RegionSetListVisit::Stopped { elements } => TermRefListVisit::Stopped { elements },
            RegionSetListVisit::Limit { elements } => TermRefListVisit::Limit { elements },
            RegionSetListVisit::Cycle { elements } => TermRefListVisit::Cycle { elements },
        })
    }

    /// Walk caller-selected tuple and list edges without a semantic depth cap.
    ///
    /// Entered values are lent under a fresh higher-ranked callback borrow.
    /// The owner, work stack, active-path coordinates, and execution words
    /// remain below this facade. Shared acyclic descendants may be visited on
    /// more than one completed path; an actual active-path repeat reports
    /// [`TermRefWalkVisit::Cycle`].
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed owner storage, allocation
    /// failure, an invalid tuple ordinal, or a child directive that does not
    /// match the current value.
    pub fn walk_selected(
        self,
        mut visit: impl for<'child> FnMut(TermRefWalkEvent<'child>) -> TermRefWalkControl,
    ) -> Result<TermRefWalkVisit, RegionSetTermProjectionRejection> {
        let result = self.joined.walk_selected(|event| match event {
            RegionSetTermWalkEvent::Enter { edge, value } => {
                let control = visit(TermRefWalkEvent::Enter {
                    edge: term_ref_walk_edge(edge),
                    value: TermRef {
                        original_argument: None,
                        brand: self.brand,
                        joined: &value,
                        _thread_bound: PhantomData,
                    },
                });
                region_set_walk_control(control)
            }
            RegionSetTermWalkEvent::Leave { edge } => {
                region_set_walk_control(visit(TermRefWalkEvent::Leave {
                    edge: term_ref_walk_edge(edge),
                }))
            }
        })?;
        Ok(match result {
            RegionSetTermWalkVisit::Complete { entered } => TermRefWalkVisit::Complete { entered },
            RegionSetTermWalkVisit::Stopped { entered } => TermRefWalkVisit::Stopped { entered },
            RegionSetTermWalkVisit::Cycle { entered } => TermRefWalkVisit::Cycle { entered },
        })
    }
}

fn term_ref_walk_edge(edge: RegionSetTermWalkEdge) -> TermRefWalkEdge {
    match edge {
        RegionSetTermWalkEdge::Root => TermRefWalkEdge::Root,
        RegionSetTermWalkEdge::TupleElement { index } => TermRefWalkEdge::TupleElement { index },
        RegionSetTermWalkEdge::ListHead => TermRefWalkEdge::ListHead,
        RegionSetTermWalkEdge::ListTail => TermRefWalkEdge::ListTail,
    }
}

fn region_set_walk_control(control: TermRefWalkControl) -> RegionSetTermWalkControl {
    match control {
        TermRefWalkControl::Skip => RegionSetTermWalkControl::Skip,
        TermRefWalkControl::TupleElement { index } => {
            RegionSetTermWalkControl::TupleElement { index }
        }
        TermRefWalkControl::ListCell => RegionSetTermWalkControl::ListCell,
        TermRefWalkControl::Stop => RegionSetTermWalkControl::Stop,
    }
}

/// One finite BEAM number projected into owned scalar vocabulary.
#[derive(Clone, Debug, PartialEq)]
pub enum TermNumber {
    /// Arbitrary-precision integer, including resident small integers.
    Integer(NumBigInt),
    /// Finite floating-point value.
    Float(f64),
}

/// One exact evaluated stateless-BIF argument cohort.
///
/// This facade retains only the branded lexical scope. It projects values
/// lazily through the destination's complete-root holder and may be copied
/// for cost evaluation without duplicating a root.
#[derive(Clone, Copy)]
pub struct BifArgs<'call> {
    scope: TermScope<'call>,
}

impl<'call> BifArgs<'call> {
    /// Construct the argument facade from the exact lexical scope.
    #[doc(hidden)]
    #[must_use]
    pub const fn from_scope(scope: TermScope<'call>) -> Self {
        Self { scope }
    }

    /// Exact argument count.
    #[must_use]
    pub fn len(self) -> usize {
        self.scope.backend.argument_count()
    }

    /// Whether the cohort contains no arguments.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// Lend one argument as a lexical term handle.
    ///
    /// # Errors
    ///
    /// Returns [`BifArgAccessRejection`] when the ordinal, resident owner, or
    /// private backend protocol is invalid.
    pub fn with_term_ref<R>(
        self,
        index: usize,
        read: impl for<'view> FnOnce(TermRef<'view>) -> R,
    ) -> Result<R, BifArgAccessRejection> {
        struct Bridge<'brand, F, R> {
            brand: &'brand NativeCallBrand,
            original_argument: usize,
            read: Option<F>,
            result: Option<R>,
            invalid: bool,
        }
        impl<F, R> RegionTermRefVisitor for Bridge<'_, F, R>
        where
            F: for<'view> FnOnce(TermRef<'view>) -> R,
        {
            fn visit<'view>(&mut self, joined: RegionSetTermRef<'view>) {
                if let Some(read) = self.read.take() {
                    self.result = Some(read(TermRef {
                        original_argument: Some(self.original_argument),
                        brand: self.brand,
                        joined: &joined,
                        _thread_bound: PhantomData,
                    }));
                } else {
                    self.invalid = true;
                }
            }
        }

        if index >= self.len() {
            return Err(BifArgAccessRejection::OutOfRange {
                index,
                len: self.len(),
            });
        }
        let mut bridge = Bridge {
            brand: self.scope.brand,
            original_argument: index,
            read: Some(read),
            result: None,
            invalid: false,
        };
        self.scope.backend.with_argument(index, &mut bridge)?;
        if bridge.invalid {
            return Err(BifArgAccessRejection::BackendInvariant);
        }
        bridge.result.ok_or(BifArgAccessRejection::BackendInvariant)
    }

    /// Lend two arguments through one exact owner borrow.
    ///
    /// # Errors
    ///
    /// Returns [`BifArgAccessRejection`] when either ordinal, resident owner,
    /// or private backend protocol is invalid.
    pub fn with_term_ref_pair<R>(
        self,
        left: usize,
        right: usize,
        read: impl for<'view> FnOnce(TermRef<'view>, TermRef<'view>) -> R,
    ) -> Result<R, BifArgAccessRejection> {
        struct Bridge<'brand, F, R> {
            brand: &'brand NativeCallBrand,
            left_argument: usize,
            right_argument: usize,
            read: Option<F>,
            result: Option<R>,
            invalid: bool,
        }
        impl<F, R> RegionTermRefPairVisitor for Bridge<'_, F, R>
        where
            F: for<'view> FnOnce(TermRef<'view>, TermRef<'view>) -> R,
        {
            fn visit<'view>(
                &mut self,
                left: RegionSetTermRef<'view>,
                right: RegionSetTermRef<'view>,
            ) {
                if let Some(read) = self.read.take() {
                    self.result = Some(read(
                        TermRef {
                            original_argument: Some(self.left_argument),
                            brand: self.brand,
                            joined: &left,
                            _thread_bound: PhantomData,
                        },
                        TermRef {
                            original_argument: Some(self.right_argument),
                            brand: self.brand,
                            joined: &right,
                            _thread_bound: PhantomData,
                        },
                    ));
                } else {
                    self.invalid = true;
                }
            }
        }

        let len = self.len();
        if left >= len {
            return Err(BifArgAccessRejection::OutOfRange { index: left, len });
        }
        if right >= len {
            return Err(BifArgAccessRejection::OutOfRange { index: right, len });
        }
        let mut bridge = Bridge {
            brand: self.scope.brand,
            left_argument: left,
            right_argument: right,
            read: Some(read),
            result: None,
            invalid: false,
        };
        self.scope
            .backend
            .with_argument_pair(left, right, &mut bridge)?;
        if bridge.invalid {
            return Err(BifArgAccessRejection::BackendInvariant);
        }
        bridge.result.ok_or(BifArgAccessRejection::BackendInvariant)
    }

    /// Return the bounded structural length used by the dynamic cost DSL.
    ///
    /// # Errors
    ///
    /// Returns [`BifArgAccessRejection`] when the ordinal or resident graph is
    /// invalid.
    pub fn structural_len(self, index: usize) -> Result<u32, BifArgAccessRejection> {
        if index >= self.len() {
            return Err(BifArgAccessRejection::OutOfRange {
                index,
                len: self.len(),
            });
        }
        self.scope.backend.argument_structural_len(index)
    }
}

/// Why a pre-reserved native terminal rejected installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeCallInstallRejection {
    /// The value belongs to another lexical call.
    ForeignCall,
    /// The argument ordinal is outside the evaluated cohort.
    ArgumentOutOfRange,
    /// A terminal was already installed for this call.
    TerminalAlreadyInstalled,
    /// Private storage required to retain or install the terminal was exhausted.
    Allocation,
    /// The implementation seam rejected a supposedly pre-reserved terminal.
    BackendInvariant,
    /// A destination-scoped semantic term recipe rejected before installation.
    Build(RegionSetTermBuildRejection),
}

/// Why a private selected-call backend rejected an allocation-bearing step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum NativeCallBackendRejection {
    /// Private storage could not be reserved.
    Allocation,
    /// The backend's call-local protocol or state was invalid.
    Invariant,
}

/// OTP's `register/2` extended error-info cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterCause {
    /// Invalid arguments, a dead port, or an occupied name.
    None,
    /// The process or port already holds a registered name.
    RegisteredName,
    /// The local process is no longer alive.
    NotAlive,
}

impl RegisterCause {
    /// The exact atom stored in OTP's `error_info.cause`.
    #[must_use]
    pub const fn atom_name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::RegisteredName => "registered_name",
            Self::NotAlive => "notalive",
        }
    }
}

/// Named exception terminal available to stateless selected BIFs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExceptionSpec {
    /// `badarg` with the current call arguments.
    Badarg,
    /// `badarg` with OTP's bad-option error-info cause.
    BadOption,
    /// `badarg` with the timer arming BIFs' time error-info cause.
    TimerTime,
    /// `badarg` with the name registration BIF's exact error-info cause.
    RegisterCause(RegisterCause),
    /// `badarg` with the trace-session error-info cause from OTP's
    /// `erts_internal:trace/4` session validation.
    Session,
    /// `badarith` with the current call arguments.
    Badarith,
    /// Function-clause failure with the current call arguments.
    FunctionClause,
    /// System resource limit with the current call arguments.
    SystemLimit,
    /// No async runtime is available to drive this native operation.
    NoRuntime,
    /// Error-class exception with one static named reason atom.
    ErrorName(&'static str),
    /// `auth:set_cookie/1,2` rejected a call before distribution started.
    /// The source function's frame has a pinned OTP location, not a BIF frame.
    CookieDistributionNotStarted,
    /// `erlang:nif_error/1,2` raises its original first argument while keeping
    /// a genuine BIF frame over all evaluated arguments.
    NifError,
    /// OTP socket accept rejects a second pending request from one process
    /// with the structured reason `{invalid, state}`.
    SocketInvalidState,
    /// OTP socket shutdown rejects an invalid how value with the structured
    /// reason `{invalid, {how, How}}`.
    SocketInvalidHow,
    /// OTP socket registry control rejects invalid data with the structured
    /// reason `{invalid, {data, Value}}`.
    SocketInvalidData,
    /// Structured OTP crypto private-NIF reason with C source metadata.
    CryptoNifError {
        /// OTP C source basename.
        file: &'static str,
        /// Reason atom named by the pinned OTP source.
        kind: &'static str,
        /// OTP C source line.
        line: i64,
        /// Zero-based C NIF argument ordinal.
        argument: i64,
        /// OTP diagnostic text.
        message: &'static str,
    },
    /// Exit-class `badarg` from a native socket option boundary.
    ExitBadarg,
    /// A Rust panic isolated at the stateless dispatch boundary.
    RustPanic,
    /// Case-clause failure carrying one lexical resident value.
    CaseClause,
    /// OTP `badmap` failure carrying the exact offending lexical value.
    Badmap,
    /// OTP `pg` locality failure carrying the first offending lexical value.
    PgNotLocal,
}

/// One opaque value staged inside a destination-scoped native build.
#[derive(Clone, Copy)]
pub struct NativeBuilt<'build> {
    inner: BuiltTerm<'build>,
}

/// Move-only call-branded reference to one backend-owned resident pin.
///
/// The ordinal has no public projection. It is meaningful only to the exact
/// [`NativeCall`] that captured it and one terminal build from that call.
pub struct NativePinned<'call> {
    brand: &'call NativeCallBrand,
    ordinal: usize,
    _invariant: PhantomData<fn(&'call mut ()) -> &'call mut ()>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Destination-scoped semantic term builder for one synchronous return.
pub struct NativeBuild<'borrow, 'build> {
    brand: &'borrow NativeCallBrand,
    inner: &'borrow mut TermBuilder<'build>,
    roots: TermBuildRootCohort<'build>,
    arguments: &'borrow [usize],
}

impl<'build> NativeBuild<'_, 'build> {
    /// Link one admitted argument root into the result graph.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for an invalid local argument ordinal or
    /// allocation failure.
    pub fn argument(
        &mut self,
        local_ordinal: usize,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        let root = self
            .roots
            .get(local_ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        self.inner.existing(root).map(|inner| NativeBuilt { inner })
    }

    /// Link one transaction-local resident pin into the result graph.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for an invalid local pin ordinal or
    /// allocation failure.
    pub fn pinned(
        &mut self,
        local_ordinal: usize,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        let root = self
            .arguments
            .len()
            .checked_add(local_ordinal)
            .and_then(|ordinal| self.roots.get(ordinal))
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        self.inner.existing(root).map(|inner| NativeBuilt { inner })
    }

    /// Stage one signed small integer.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for an out-of-range small or allocation
    /// failure.
    pub fn small(
        &mut self,
        value: i64,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner.small(value).map(|inner| NativeBuilt { inner })
    }

    /// Stage one exact signed machine integer.
    ///
    /// Values outside the immediate range become canonical resident bignums.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact recipe storage cannot be allocated.
    pub fn signed_integer(
        &mut self,
        value: i64,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .signed_integer(value)
            .map(|inner| NativeBuilt { inner })
    }

    /// Stage one canonical arbitrary-precision integer.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for invalid geometry or allocation failure.
    pub fn bigint(
        &mut self,
        value: NumBigInt,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner.bigint(value).map(|inner| NativeBuilt { inner })
    }

    /// Stage one finite floating-point value.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for a non-finite value or allocation failure.
    pub fn float(
        &mut self,
        value: f64,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner.float(value).map(|inner| NativeBuilt { inner })
    }

    /// Stage one canonical atom.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when recipe storage cannot be allocated.
    pub fn atom(
        &mut self,
        value: Atom,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner.atom(value).map(|inner| NativeBuilt { inner })
    }

    /// Stage one canonical process identity.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when identity storage or recipe allocation
    /// cannot be prepared for the destination transaction.
    pub fn pid(
        &mut self,
        value: dreamvm_term::Pid,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner.pid(value).map(|inner| NativeBuilt { inner })
    }

    /// Stage one nonnegative integer in the return transaction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when recipe storage cannot be allocated.
    pub fn unsigned_integer(
        &mut self,
        value: u64,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .unsigned_integer(value)
            .map(|inner| NativeBuilt { inner })
    }

    /// Stage one external `fun M:F/A` identity in the return transaction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when recipe storage cannot be allocated.
    pub fn external_fun(
        &mut self,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .external_fun(module, function, arity)
            .map(|inner| NativeBuilt { inner })
    }

    /// Stage one canonical reference identity.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when identity storage or recipe allocation
    /// cannot be prepared for the destination transaction.
    pub fn reference(
        &mut self,
        value: Ref,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .reference(value)
            .map(|inner| NativeBuilt { inner })
    }

    /// Stage one canonical port identity.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when identity storage or recipe allocation
    /// cannot be prepared for the destination transaction.
    pub fn port(
        &mut self,
        value: Port,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner.port(value).map(|inner| NativeBuilt { inner })
    }

    /// Stage one opaque DREAM-native resource identity.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when recipe storage cannot be allocated.
    pub fn resource(
        &mut self,
        value: ResourceRef,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .resource(value)
            .map(|inner| NativeBuilt { inner })
    }

    /// Stage one payload-bearing canonical reference.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when recipe storage cannot be allocated.
    pub fn magic_reference(
        &mut self,
        identity: Ref,
        payload: MagicPayload,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .magic_reference(identity, payload)
            .map(|inner| NativeBuilt { inner })
    }

    /// Stage canonical nil.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when recipe storage cannot be allocated.
    pub fn nil(&mut self) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner.nil().map(|inner| NativeBuilt { inner })
    }

    /// Stage one whole-byte binary from owned host bytes.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for a system-limit, storage, or allocation
    /// failure.
    pub fn binary(
        &mut self,
        bytes: Vec<u8>,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .binary(OwnedBinaryBytes::from_vec(bytes))
            .map(|inner| NativeBuilt { inner })
    }

    /// Stage one prepared bitstring range from this exact call.
    ///
    /// The lower builder applies OTP's small-copy versus retained-root
    /// boundary, including canonical repacking for an unaligned retained
    /// range. A top-level argument range reuses its exact admitted source
    /// root when present in this build. Nested views and ranges without an
    /// admitted source root retain the portable preparation path. The
    /// move-only recipe exposes neither its source owner nor bit coordinates.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for a foreign call brand, invalid range,
    /// malformed owner state, or allocation failure.
    pub fn binary_part_range(
        &mut self,
        range: NativeBinaryPartRange<'_>,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        if !core::ptr::eq(self.brand, range.brand) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let value = PreparedResidentBinaryMatchValue::Binary {
            bit_start: range.bit_start,
            bit_len: range.bit_len,
        };
        let source_root = range.original_argument.and_then(|original| {
            self.arguments
                .iter()
                .position(|argument| *argument == original)
                .and_then(|local| self.roots.get(local))
        });
        match source_root {
            Some(root) => self
                .inner
                .binary_match_value_from_root(root, &range.source, &value),
            None => self.inner.binary_match_value(&range.source, &value),
        }
        .map(|inner| NativeBuilt { inner })
    }

    /// Stage one cons cell.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for foreign operands or allocation failure.
    pub fn cons(
        &mut self,
        head: NativeBuilt<'build>,
        tail: NativeBuilt<'build>,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .cons(head.inner, tail.inner)
            .map(|inner| NativeBuilt { inner })
    }

    /// Stage one tuple.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for foreign fields, invalid geometry, or
    /// allocation failure.
    pub fn tuple(
        &mut self,
        fields: &[NativeBuilt<'build>],
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        let mut inner = Vec::new();
        inner
            .try_reserve_exact(fields.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        inner.extend(fields.iter().map(|field| field.inner));
        self.inner.tuple(&inner).map(|inner| NativeBuilt { inner })
    }

    /// Stage one canonical flat map with strictly ordered atom keys.
    ///
    /// This is the narrow map constructor needed by native resource metadata
    /// results. Keys must be unique and already follow BEAM total-term order.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for duplicate or descending keys, foreign
    /// values, invalid geometry, or allocation failure.
    pub fn ordered_atom_map(
        &mut self,
        pairs: &[(Atom, NativeBuilt<'build>)],
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        let mut inner = Vec::new();
        inner
            .try_reserve_exact(pairs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        inner.extend(pairs.iter().map(|(key, value)| (key.clone(), value.inner)));
        self.inner
            .ordered_atom_map(&inner)
            .map(|inner| NativeBuilt { inner })
    }

    /// Select the sole result of this return transaction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for a foreign value or duplicate selection.
    pub fn select(
        &mut self,
        value: NativeBuilt<'build>,
    ) -> Result<(), RegionSetTermBuildRejection> {
        self.inner.select_result(value.inner)
    }
}

/// Exact owned refusal of the private retirement-incident handoff.
#[doc(hidden)]
pub enum NativeCallRetirementIncidentRejection {
    /// This backend does not participate in postlease incident containment.
    Unsupported(Box<dyn core::any::Any + Send>),
    /// The original first incident is already retained by this backend.
    AlreadyRetained(Box<dyn core::any::Any + Send>),
}

/// Erased implementation seam for unpublished return and exception terminals.
///
/// Implementations stage into owner-minted private holders. Publication occurs
/// only after panic isolation and outcome validation complete. An `Err` from
/// either allocation-bearing method must leave the holder unchanged, so the
/// caller can install the mapped exception as the only terminal.
#[doc(hidden)]
pub trait NativeCallBackend {
    /// Admit one exact trace-session row into this call's original cleanup seat.
    ///
    /// # Errors
    ///
    /// Allocation refusal preserves the original cohort; an unsupported backend
    /// returns `Invariant`. Call this before removing the registry row.
    fn prepare_trace_session_retirement(&mut self) -> Result<(), NativeCallBackendRejection> {
        self.prepare_trace_session_retirements(1)
    }

    /// Admit the original canonical traversal's handle custody before upgrades.
    ///
    /// # Errors
    /// Returns allocation or unsupported-backend refusal before acquiring owners.
    fn prepare_trace_session_retirements(
        &mut self,
        _count: usize,
    ) -> Result<(), NativeCallBackendRejection> {
        Err(NativeCallBackendRejection::Invariant)
    }

    /// Validate a prepared pin seat before invoking the upgrade callback.
    ///
    /// # Errors
    /// Returns refusal before callback entry when no original free seat exists.
    fn retain_trace_session_handle_with(
        &mut self,
        _resolve: &mut dyn FnMut() -> Option<
            std::sync::Arc<dreamvm_trace::registry::SelectedTraceSessionHandle>,
        >,
    ) -> Result<(), NativeCallBackendRejection> {
        Err(NativeCallBackendRejection::Invariant)
    }

    /// Validate the original cleanup seat, then remove and retain one exact row.
    /// A refusal must not invoke the removal callback.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` before callback entry if no admitted free seat exists.
    fn retain_trace_session_retirement_with(
        &mut self,
        _remove: &mut dyn FnMut() -> Option<dreamvm_trace::registry::TraceRegistry>,
    ) -> Result<(), NativeCallBackendRejection> {
        Err(NativeCallBackendRejection::Invariant)
    }

    /// Retain the first owned retirement incident without changing the terminal.
    /// A declined handoff returns the exact payload to its original owner.
    ///
    /// # Errors
    ///
    /// Returns `Unsupported` or `AlreadyRetained` with the unchanged payload.
    fn retain_retirement_incident(
        &mut self,
        incident: Box<dyn core::any::Any + Send>,
    ) -> Result<(), NativeCallRetirementIncidentRejection> {
        Err(NativeCallRetirementIncidentRejection::Unsupported(incident))
    }

    /// Retain one already owner-qualified transaction-local pin.
    ///
    /// An error leaves the private pin cohort unchanged.
    fn retain_pin(
        &mut self,
        value: RegionSetPinnedTerm,
    ) -> Result<usize, NativeCallBackendRejection>;
    /// Stage one argument value as the synchronous return.
    fn install_return_argument(&mut self, index: usize) -> bool;
    /// Stage one already owner-qualified pin as the synchronous return.
    fn install_return_term(&mut self, value: RegionSetPinnedTerm) -> bool;
    /// Stage one canonical atom through an owner-local immediate terminal.
    ///
    /// Backends without an immediate path return the unchanged atom without
    /// mutation; [`NativeCall::return_atom`] moves it into the ordinary semantic
    /// build plan. Acceptance consumes the original owner.
    ///
    /// # Errors
    /// Returns the original atom when the immediate terminal is declined.
    fn install_return_atom(&mut self, value: Atom) -> Result<(), Atom> {
        Err(value)
    }
    /// Stage a representable small integer from this call's qualified term view
    /// or a brand-checked scalar return.
    /// Declining returns `false` without mutation and preserves the ordinary
    /// pinned or semantic-build return path.
    fn install_return_small(&mut self, _value: i64) -> bool {
        false
    }
    /// Stage nil from this call's qualified term view or brand-checked return.
    /// Declining returns `false` without mutation and preserves the ordinary
    /// pinned or semantic-build return path.
    fn install_return_nil(&mut self) -> bool {
        false
    }
    /// Stage one fixed atom whose destination was prepared before body entry.
    ///
    /// A backend without that exact preflight returns `false` without mutation.
    fn install_prepared_return_atom(&mut self, _value: Atom) -> bool {
        false
    }
    /// Stage the same fixed atom by consuming its already prepared owner.
    ///
    /// Backends may reuse that owner after checking the borrowed identity. The
    /// default retains the owned installer and never stores the borrowed view.
    fn install_prepared_return_atom_ref(&mut self, value: &Atom) -> bool {
        self.install_prepared_return_atom(value.clone())
    }
    /// Stage one destination-scoped semantic build plan.
    ///
    /// `pins` transfers already admitted scalar ordinals in exact local-root
    /// order. The backend's retained pin owners remain unchanged on refusal;
    /// it may discard this ordinal buffer without consuming those owners.
    ///
    /// An error leaves the terminal slot and both root cohorts unchanged.
    fn install_return_build(
        &mut self,
        arguments: &[usize],
        pins: Vec<usize>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), NativeCallBackendRejection>;
    /// Stage one named exception, optionally carrying an owner-qualified pin.
    fn install_exception(
        &mut self,
        exception: ExceptionSpec,
        value: Option<RegionSetPinnedTerm>,
    ) -> bool;
    /// Stage a caller-frame exception over exact call arguments and one
    /// optional pinned EEP-54 map. Backends without this BIF family reject it.
    fn install_user_raise(
        &mut self,
        _class: Class,
        _reason_argument: usize,
        _top_frame_args_argument: Option<usize>,
        _error_info_pin: Option<usize>,
        _has_arglist: bool,
    ) -> bool {
        false
    }
}

/// One call-scoped stateless native construction and terminal authority.
pub struct NativeCall<'call> {
    brand: &'call NativeCallBrand,
    backend: &'call mut dyn NativeCallBackend,
    terminal_installed: bool,
    extra_reductions: u32,
    _invariant: PhantomData<fn(&'call mut ()) -> &'call mut ()>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

impl<'call> NativeCall<'call> {
    /// Join one private terminal backend to the same brand as [`BifArgs`].
    #[doc(hidden)]
    #[must_use]
    pub fn from_backend(
        brand: &'call NativeCallBrand,
        backend: &'call mut dyn NativeCallBackend,
    ) -> Self {
        Self {
            brand,
            backend,
            terminal_installed: false,
            extra_reductions: 0,
            _invariant: PhantomData,
            _thread_bound: PhantomData,
        }
    }

    /// Reserve original-owner cleanup storage before removing a trace session.
    ///
    /// # Errors
    ///
    /// Returns allocation or unsupported-backend refusal without an effect.
    #[doc(hidden)]
    pub fn prepare_trace_session_retirement(&mut self) -> Result<(), NativeCallBackendRejection> {
        self.backend.prepare_trace_session_retirement()
    }

    /// Admit custody for the original traversal before any handle upgrades.
    ///
    /// # Errors
    /// Returns allocation or unsupported-backend refusal before acquiring owners.
    #[doc(hidden)]
    pub fn prepare_trace_session_retirements(
        &mut self,
        count: usize,
    ) -> Result<(), NativeCallBackendRejection> {
        self.backend.prepare_trace_session_retirements(count)
    }

    /// Retain an exact upgraded handle before returning its liveness observation.
    ///
    /// # Errors
    /// Returns refusal before invoking `resolve` if no admitted pin seat exists.
    ///
    /// # Panics
    /// Panics if the backend invokes the one-shot resolver more than once.
    #[doc(hidden)]
    pub fn retain_trace_session_handle_with(
        &mut self,
        resolve: impl FnOnce() -> Option<
            std::sync::Arc<dreamvm_trace::registry::SelectedTraceSessionHandle>,
        >,
    ) -> Result<(), NativeCallBackendRejection> {
        let mut resolve = Some(resolve);
        self.backend.retain_trace_session_handle_with(&mut || {
            resolve
                .take()
                .expect("the backend invokes one original upgrade")()
        })
    }

    /// Validate original-owner custody before invoking one destructive removal.
    /// The backend invokes `remove` once and retains its exact returned row for
    /// postlease retirement, without changing the staged terminal.
    ///
    /// # Errors
    ///
    /// Returns a refusal before invoking `remove` if preparation is invalid.
    ///
    /// # Panics
    /// Panics if a backend invokes the one-shot removal more than once.
    #[doc(hidden)]
    pub fn retain_trace_session_retirement_with(
        &mut self,
        remove: impl FnOnce() -> Option<dreamvm_trace::registry::TraceRegistry>,
    ) -> Result<(), NativeCallBackendRejection> {
        let mut remove = Some(remove);
        self.backend.retain_trace_session_retirement_with(&mut || {
            remove
                .take()
                .expect("the backend invokes one original removal")()
        })
    }

    /// Transfer an owned retirement incident after staging an accepted terminal.
    ///
    /// This does not replace the return or exception, repeat the body, or unwind
    /// through its argument lender. The runtime retains the first incident for
    /// its existing postlease containment boundary.
    ///
    /// # Errors
    ///
    /// Returns the exact incident when this backend declines the handoff or
    /// already retains one. The caller must independently contain that payload.
    #[doc(hidden)]
    pub fn retain_retirement_incident(
        &mut self,
        incident: Box<dyn core::any::Any + Send>,
    ) -> Result<(), NativeCallRetirementIncidentRejection> {
        self.backend.retain_retirement_incident(incident)
    }

    /// Record work beyond the dispatch descriptor's reduction charge.
    ///
    /// The receipt belongs to this exact call, including work performed before
    /// an exception or a caught native panic. The dispatch owner drains and
    /// scales it once; result installation retries do not charge it again.
    pub fn charge_extra_reductions(&mut self, reductions: u32) {
        self.extra_reductions = self.extra_reductions.saturating_add(reductions);
    }

    /// Drain this call's post-body reduction receipt.
    ///
    /// The runtime invokes this after panic-isolated dispatch and before
    /// propagating a refusal or publishing a terminal. Repeated drains are zero.
    #[doc(hidden)]
    #[must_use]
    pub fn take_extra_reductions(&mut self) -> u32 {
        core::mem::take(&mut self.extra_reductions)
    }

    fn begin_terminal(&mut self) -> Result<(), NativeCallInstallRejection> {
        if self.terminal_installed {
            return Err(NativeCallInstallRejection::TerminalAlreadyInstalled);
        }
        Ok(())
    }

    /// Capture one lexical value for this call's later terminal build.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign value, an already
    /// installed terminal, allocation exhaustion, or private backend invariant
    /// failure.
    pub fn pin(
        &mut self,
        value: TermRef<'_>,
    ) -> Result<NativePinned<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, value.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        let value = value.joined.pin().map_err(|failure| match failure {
            RegionSetTermProjectionRejection::Allocation => NativeCallInstallRejection::Allocation,
            _ => NativeCallInstallRejection::BackendInvariant,
        })?;
        let ordinal = self
            .backend
            .retain_pin(value)
            .map_err(|failure| match failure {
                NativeCallBackendRejection::Allocation => NativeCallInstallRejection::Allocation,
                NativeCallBackendRejection::Invariant => {
                    NativeCallInstallRejection::BackendInvariant
                }
            })?;
        Ok(NativePinned {
            brand: self.brand,
            ordinal,
            _invariant: PhantomData,
            _thread_bound: PhantomData,
        })
    }

    /// Install one argument as the synchronous result.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign cohort, invalid
    /// ordinal, duplicate terminal, or private backend invariant failure.
    pub fn return_argument(
        &mut self,
        args: BifArgs<'call>,
        index: usize,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if index >= args.len() {
            return Err(NativeCallInstallRejection::ArgumentOutOfRange);
        }
        if !self.backend.install_return_argument(index) {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Return(InstalledReturn {
            _brand: PhantomData,
        }))
    }

    /// Install one projected value as the synchronous result.
    ///
    /// Small integers and nil may use an owner-local immediate terminal.
    /// Other values and backends that decline it retain the qualified pin path.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign value, duplicate
    /// terminal, allocation exhaustion, or private backend invariant failure.
    pub fn return_term(
        &mut self,
        value: TermRef<'_>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, value.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        let immediate_installed = if let Some(small) = value.joined.as_small() {
            self.backend.install_return_small(small)
        } else if value.joined.is_nil() {
            self.backend.install_return_nil()
        } else {
            false
        };
        if immediate_installed {
            self.terminal_installed = true;
            return Ok(NativeOutcome::Return(InstalledReturn {
                _brand: PhantomData,
            }));
        }
        let value = value.joined.pin().map_err(|failure| match failure {
            RegionSetTermProjectionRejection::Allocation => NativeCallInstallRejection::Allocation,
            _ => NativeCallInstallRejection::BackendInvariant,
        })?;
        if !self.backend.install_return_term(value) {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Return(InstalledReturn {
            _brand: PhantomData,
        }))
    }

    /// Install one canonical atom as the synchronous result.
    ///
    /// An owner may opt into an immediate atom terminal. A backend that does
    /// not opt in falls back to the ordinary destination-scoped build path.
    ///
    /// # Errors
    ///
    /// Returns a rejection when a terminal is already installed, `args`
    /// belongs to another call, or the ordinary build fallback is rejected.
    /// Declining the optional immediate terminal is not an error.
    pub fn return_atom(
        &mut self,
        args: BifArgs<'call>,
        value: Atom,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        let value = match self.backend.install_return_atom(value) {
            Ok(()) => {
                self.terminal_installed = true;
                return Ok(NativeOutcome::Return(InstalledReturn {
                    _brand: PhantomData,
                }));
            }
            Err(value) => value,
        };
        self.return_built(args, &[], move |builder| {
            let value = builder.atom(value)?;
            builder.select(value)
        })
    }

    /// Install a fixed atom only through a preprepared, allocation-free path.
    ///
    /// This terminal is for a native body whose private infallible effect must
    /// occur after terminal preparation and must never be replayed. It has no
    /// semantic-build fallback.
    ///
    /// # Errors
    ///
    /// Returns a rejection when the cohort is foreign, a terminal is already
    /// installed, or the backend did not prepare this exact atom before body
    /// entry.
    pub fn return_prepared_atom(
        &mut self,
        args: BifArgs<'call>,
        value: Atom,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if !self.backend.install_prepared_return_atom(value) {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Return(InstalledReturn {
            _brand: PhantomData,
        }))
    }

    /// Return a fixed atom through an owner prepared before body entry.
    ///
    /// The backend checks the borrowed identity and may consume its existing
    /// owner. It never retains this reference. Ordinary backends clone the atom
    /// through their existing owned installer.
    ///
    /// # Errors
    /// Rejects a foreign call, an installed terminal or absent atom preparation.
    #[inline]
    pub fn return_prepared_atom_ref(
        &mut self,
        args: BifArgs<'call>,
        value: &Atom,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if !self.backend.install_prepared_return_atom_ref(value) {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Return(InstalledReturn {
            _brand: PhantomData,
        }))
    }

    /// Build and install one canonical process identity as the result.
    ///
    /// # Errors
    ///
    /// Returns the same brand, build, terminal-latch, and backend rejection as
    /// [`Self::return_built`].
    pub fn return_pid(
        &mut self,
        args: BifArgs<'call>,
        value: dreamvm_term::Pid,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.return_built(args, &[], move |builder| {
            let value = builder.pid(value)?;
            builder.select(value)
        })
    }

    /// Install one canonical boolean atom as the synchronous result.
    ///
    /// This delegates to [`Self::return_atom`], including its optional
    /// immediate terminal and ordinary build fallback.
    ///
    /// # Errors
    ///
    /// Returns the same terminal-latch, brand, and fallback-build rejections as
    /// [`Self::return_atom`].
    pub fn return_bool(
        &mut self,
        args: BifArgs<'call>,
        value: bool,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.return_atom(args, Atom::known(if value { "true" } else { "false" }))
    }

    /// Install one signed small integer as the synchronous result.
    ///
    /// A value in the canonical [`dreamvm_term::fixnum`] range uses the optional
    /// owner-local immediate terminal. Decline or an out-of-range value retains
    /// the ordinary build path.
    ///
    /// # Errors
    ///
    /// Returns the same brand, build, terminal-latch, and backend rejection as
    /// [`Self::return_built`].
    pub fn return_small(
        &mut self,
        args: BifArgs<'call>,
        value: i64,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if (dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX).contains(&value)
            && self.backend.install_return_small(value)
        {
            self.terminal_installed = true;
            return Ok(NativeOutcome::Return(InstalledReturn {
                _brand: PhantomData,
            }));
        }
        self.return_built(args, &[], move |builder| {
            let value = builder.small(value)?;
            builder.select(value)
        })
    }

    /// Install canonical nil as the synchronous result.
    ///
    /// The optional owner-local immediate terminal avoids building a recipe.
    /// A backend that declines retains the ordinary build path.
    ///
    /// # Errors
    ///
    /// Returns the same brand, build, terminal-latch, and backend rejection as
    /// [`Self::return_built`].
    pub fn return_nil(
        &mut self,
        args: BifArgs<'call>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if self.backend.install_return_nil() {
            self.terminal_installed = true;
            return Ok(NativeOutcome::Return(InstalledReturn {
                _brand: PhantomData,
            }));
        }
        self.return_built(args, &[], |builder| {
            let value = builder.nil()?;
            builder.select(value)
        })
    }

    /// Build and install one whole-byte binary as the synchronous result.
    ///
    /// # Errors
    ///
    /// Returns the same brand, build, terminal-latch, and backend rejection as
    /// [`Self::return_built`].
    pub fn return_binary(
        &mut self,
        args: BifArgs<'call>,
        bytes: Vec<u8>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.return_built(args, &[], move |builder| {
            let value = builder.binary(bytes)?;
            builder.select(value)
        })
    }

    /// Build and install one synchronous result against selected arguments.
    ///
    /// `arguments` names the top-level argument roots available to the build,
    /// in local builder order.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign cohort, invalid
    /// argument ordinal, rejected semantic recipe, duplicate terminal,
    /// allocation exhaustion, or private backend invariant failure.
    pub fn return_built(
        &mut self,
        args: BifArgs<'call>,
        arguments: &[usize],
        build: impl for<'build> FnOnce(
            &mut NativeBuild<'_, 'build>,
        ) -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.return_built_with_pins(args, arguments, &[], build)
    }

    /// Build and install one result over top-level arguments and resident pins.
    ///
    /// Builder argument roots precede pinned roots. Neither cohort escapes the
    /// single atomic installation.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for foreign inputs, invalid
    /// ordinals, rejected semantic recipe, duplicate terminal, allocation
    /// exhaustion, or private backend invariant failure.
    pub fn return_built_with_pins(
        &mut self,
        args: BifArgs<'call>,
        arguments: &[usize],
        pins: &[NativePinned<'call>],
        build: impl for<'build> FnOnce(
            &mut NativeBuild<'_, 'build>,
        ) -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if arguments.iter().any(|index| *index >= args.len()) {
            return Err(NativeCallInstallRejection::ArgumentOutOfRange);
        }
        if pins.iter().any(|pin| !core::ptr::eq(self.brand, pin.brand)) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        let local_root_count = arguments
            .len()
            .checked_add(pins.len())
            .ok_or(NativeCallInstallRejection::BackendInvariant)?;
        let plan = PreparedTermBuildPlan::build(local_root_count, |builder, roots| {
            build(&mut NativeBuild {
                brand: self.brand,
                inner: builder,
                roots,
                arguments,
            })
        })
        .map_err(NativeCallInstallRejection::Build)?;
        let mut pin_ordinals = Vec::new();
        pin_ordinals
            .try_reserve_exact(pins.len())
            .map_err(|_| NativeCallInstallRejection::Allocation)?;
        pin_ordinals.extend(pins.iter().map(|pin| pin.ordinal));
        self.backend
            .install_return_build(arguments, pin_ordinals, plan)
            .map_err(|failure| match failure {
                NativeCallBackendRejection::Allocation => NativeCallInstallRejection::Allocation,
                NativeCallBackendRejection::Invariant => {
                    NativeCallInstallRejection::BackendInvariant
                }
            })?;
        self.terminal_installed = true;
        Ok(NativeOutcome::Return(InstalledReturn {
            _brand: PhantomData,
        }))
    }

    /// Install one resident exception as the synchronous terminal.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a duplicate terminal or
    /// private backend invariant failure.
    pub fn raise(
        &mut self,
        exception: ExceptionSpec,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if matches!(
            exception,
            ExceptionSpec::CaseClause
                | ExceptionSpec::Badmap
                | ExceptionSpec::PgNotLocal
                | ExceptionSpec::SocketInvalidHow
                | ExceptionSpec::SocketInvalidData
        ) {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        if !self.backend.install_exception(exception, None) {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Except(InstalledException {
            _brand: PhantomData,
        }))
    }

    /// Install one OTP `error`, `throw`, or `exit` terminal over original
    /// argument roots. The live caller frame remains the raise site.
    ///
    /// `has_arglist` records OTP's `EXF_ARGLIST` even when a non-list Args
    /// value makes the displayed top frame fall back to its arity.
    ///
    /// # Errors
    ///
    /// Rejects a foreign or out-of-range root, an inconsistent role set, or
    /// a backend that cannot stage this terminal.
    pub fn raise_user(
        &mut self,
        args: BifArgs<'call>,
        class: Class,
        reason_argument: usize,
        top_frame_args_argument: Option<usize>,
        error_info_pin: Option<NativePinned<'call>>,
        has_arglist: bool,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand)
            || error_info_pin
                .as_ref()
                .is_some_and(|pin| !core::ptr::eq(self.brand, pin.brand))
        {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if reason_argument >= args.len()
            || top_frame_args_argument.is_some_and(|index| index >= args.len())
        {
            return Err(NativeCallInstallRejection::ArgumentOutOfRange);
        }
        if !has_arglist && (top_frame_args_argument.is_some() || error_info_pin.is_some()) {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        if !self.backend.install_user_raise(
            class,
            reason_argument,
            top_frame_args_argument,
            error_info_pin.map(|pin| pin.ordinal),
            has_arglist,
        ) {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Except(InstalledException {
            _brand: PhantomData,
        }))
    }

    /// Install a `case_clause` terminal carrying one lexical value.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign value, duplicate
    /// terminal, or private backend invariant failure.
    pub fn raise_case_clause(
        &mut self,
        value: TermRef<'_>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, value.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        let value = value.joined.pin().map_err(|failure| match failure {
            RegionSetTermProjectionRejection::Allocation => NativeCallInstallRejection::Allocation,
            _ => NativeCallInstallRejection::BackendInvariant,
        })?;
        if !self
            .backend
            .install_exception(ExceptionSpec::CaseClause, Some(value))
        {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Except(InstalledException {
            _brand: PhantomData,
        }))
    }

    /// Install `error:{badmap, Value}` for one lexical resident value.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign value, duplicate
    /// terminal, allocation exhaustion, or private backend invariant failure.
    pub fn raise_badmap(
        &mut self,
        value: TermRef<'_>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, value.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        let value = value.joined.pin().map_err(|failure| match failure {
            RegionSetTermProjectionRejection::Allocation => NativeCallInstallRejection::Allocation,
            _ => NativeCallInstallRejection::BackendInvariant,
        })?;
        if !self
            .backend
            .install_exception(ExceptionSpec::Badmap, Some(value))
        {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Except(InstalledException {
            _brand: PhantomData,
        }))
    }

    /// Install `error:{invalid, {how, How}}` for one lexical socket option.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign value, duplicate
    /// terminal, allocation exhaustion, or private backend invariant failure.
    pub fn raise_socket_invalid_how(
        &mut self,
        value: TermRef<'_>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, value.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        let value = value.joined.pin().map_err(|failure| match failure {
            RegionSetTermProjectionRejection::Allocation => NativeCallInstallRejection::Allocation,
            _ => NativeCallInstallRejection::BackendInvariant,
        })?;
        if !self
            .backend
            .install_exception(ExceptionSpec::SocketInvalidHow, Some(value))
        {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Except(InstalledException {
            _brand: PhantomData,
        }))
    }

    /// Install `error:{invalid, {data, Value}}` for one lexical socket control value.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign value, duplicate
    /// terminal, allocation exhaustion, or private backend invariant failure.
    pub fn raise_socket_invalid_data(
        &mut self,
        value: TermRef<'_>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, value.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        let value = value.joined.pin().map_err(|failure| match failure {
            RegionSetTermProjectionRejection::Allocation => NativeCallInstallRejection::Allocation,
            _ => NativeCallInstallRejection::BackendInvariant,
        })?;
        if !self
            .backend
            .install_exception(ExceptionSpec::SocketInvalidData, Some(value))
        {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Except(InstalledException {
            _brand: PhantomData,
        }))
    }

    /// Install `error:{nolocal, Value}` for one lexical `pg` PID role.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign value, duplicate
    /// terminal, or private backend invariant failure.
    pub fn raise_pg_not_local(
        &mut self,
        value: TermRef<'_>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, value.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        let value = value.joined.pin().map_err(|failure| match failure {
            RegionSetTermProjectionRejection::Allocation => NativeCallInstallRejection::Allocation,
            _ => NativeCallInstallRejection::BackendInvariant,
        })?;
        if !self
            .backend
            .install_exception(ExceptionSpec::PgNotLocal, Some(value))
        {
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.terminal_installed = true;
        Ok(NativeOutcome::Except(InstalledException {
            _brand: PhantomData,
        }))
    }

    /// Whether this call has staged exactly one synchronous terminal.
    #[doc(hidden)]
    #[must_use]
    pub const fn terminal_installed(&self) -> bool {
        self.terminal_installed
    }
}

/// Proof that the synchronous return was staged before the call brand ended.
#[derive(Debug)]
pub struct InstalledReturn<'call> {
    _brand: PhantomData<fn(&'call mut ()) -> &'call mut ()>,
}

/// Proof that the synchronous exception was staged before the call brand ended.
#[derive(Debug)]
pub struct InstalledException<'call> {
    _brand: PhantomData<fn(&'call mut ()) -> &'call mut ()>,
}

/// Process-owned selected exception construction that requires the exact
/// lexical call arguments at scheduler settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum NativeExitBuild {
    /// Exit with `{calling_self, {Module, Function, Args}}`.
    CallingSelf,
}

/// Selected native outcome protocol.
///
/// Synchronous arms contain only installation proofs. Every value-bearing
/// terminal is already staged in an owner-minted private holder.
pub enum NativeOutcome<'call> {
    /// The optional provider is absent; resolve the original bytecode body.
    ///
    /// This arm carries no terminal proof and is valid only before argument
    /// mutation or effect selection.
    NotHandled,
    /// One synchronous return is staged.
    Return(InstalledReturn<'call>),
    /// One synchronous resident exception is staged.
    Except(InstalledException<'call>),
    /// Owned asynchronous completion recipe.
    TrapFuture(TrapFuture),
    /// Process-owned yielding admission recipe.
    YieldingBifStart(YieldingBifStart),
    /// Rootless selected native mailbox-await admission.
    MailboxAwaitStart(dreamvm_error::MailboxAwaitStart),
    /// Purpose-built exit construction over the exact lexical call roots.
    ExitBuild(NativeExitBuild),
}

impl core::fmt::Debug for NativeOutcome<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotHandled => formatter.write_str("NotHandled"),
            Self::Return(value) => formatter.debug_tuple("Return").field(value).finish(),
            Self::Except(value) => formatter.debug_tuple("Except").field(value).finish(),
            Self::TrapFuture(_) => formatter.write_str("TrapFuture(<future>)"),
            Self::YieldingBifStart(_) => formatter.write_str("YieldingBifStart(<start>)"),
            Self::MailboxAwaitStart(_) => formatter.write_str("MailboxAwaitStart(<start>)"),
            Self::ExitBuild(build) => formatter.debug_tuple("ExitBuild").field(build).finish(),
        }
    }
}

/// Higher-ranked selected stateless BIF callback.
pub type BifFn = for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>) -> NativeOutcome<'call>;

/// Higher-ranked dynamic reduction-cost callback.
pub type BifCostFn = for<'call> fn(BifArgs<'call>) -> u32;

/// Executable reduction-cost model for the selected stateless pole.
#[derive(Clone, Copy)]
pub enum BifCostModel {
    /// Flat reduction charge.
    Constant(u32),
    /// Argument-dependent lexical callback.
    NativeCallback {
        /// Callback evaluated against the exact argument cohort.
        callback: BifCostFn,
        /// Authored dynamic DSL expression.
        expression: &'static str,
    },
}

impl BifCostModel {
    /// Evaluate this model without constructing a second argument array.
    #[must_use]
    pub fn evaluate(self, args: BifArgs<'_>) -> u32 {
        match self {
            Self::Constant(cost) => cost,
            Self::NativeCallback { callback, .. } => callback(args),
        }
    }

    /// Return a constant model's value.
    #[must_use]
    pub const fn constant(self) -> Option<u32> {
        match self {
            Self::Constant(cost) => Some(cost),
            Self::NativeCallback { .. } => None,
        }
    }

    /// Return the authored dynamic expression.
    #[must_use]
    pub const fn expression(self) -> Option<&'static str> {
        match self {
            Self::Constant(_) => None,
            Self::NativeCallback { expression, .. } => Some(expression),
        }
    }
}

impl core::fmt::Debug for BifCostModel {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Constant(cost) => formatter.debug_tuple("Constant").field(cost).finish(),
            Self::NativeCallback { expression, .. } => formatter
                .debug_struct("NativeCallback")
                .field("expression", expression)
                .finish_non_exhaustive(),
        }
    }
}

/// Bounded dynamic-cost length with the DSL's non-zero fallback.
#[doc(hidden)]
#[must_use]
pub fn bif_cost_arg_len(args: BifArgs<'_>, index: usize) -> u32 {
    args.structural_len(index).unwrap_or(1).max(1)
}

/// Executable model and its construction-time provenance.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedBifCost {
    /// Model stored in the stateless table slot.
    pub model: BifCostModel,
    /// Why this model won.
    pub provenance: ResolvedBifCostProvenance,
}

/// Resolve one selected stateless cost from cold metadata and an embedded row.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn resolve_bif_cost(
    overlay: EmbeddedBifCostOverlay,
    module: &'static str,
    function: &'static str,
    arity: u32,
    native_impl: &'static str,
    origin: &'static str,
    source_model: BifCostModel,
    metadata: BifCostMetadata,
) -> ResolvedBifCost {
    resolve_bif_cost_for_pole(
        overlay,
        BifCostPole::Stateless,
        module,
        function,
        arity,
        native_impl,
        origin,
        source_model,
        metadata,
    )
}

/// Resolve one selected cost for an explicit registration pole.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
#[must_use]
pub fn resolve_bif_cost_for_pole(
    overlay: EmbeddedBifCostOverlay,
    pole: BifCostPole,
    module: &'static str,
    function: &'static str,
    arity: u32,
    native_impl: &'static str,
    origin: &'static str,
    source_model: BifCostModel,
    metadata: BifCostMetadata,
) -> ResolvedBifCost {
    overlay.resolve(
        pole,
        module,
        function,
        arity,
        native_impl,
        origin,
        source_model,
        metadata,
    )
}

/// Selected stateless BIF registration.
///
/// Process, environment, and dirty callbacks use separate inventories. This
/// registration carries only the selected lexical function pointer.
#[derive(Clone, Copy)]
pub struct BifRegistration {
    /// BEAM module.
    pub module: &'static str,
    /// BEAM function.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,
    /// Executable selected cost model.
    pub cost_model: BifCostModel,
    /// Higher-ranked selected body.
    pub func: BifFn,
    /// Cold cost metadata.
    pub cost_metadata: BifCostMetadata,
    /// Optional construction-time capability.
    pub capability: Option<&'static str>,
    /// BEAM lookup visibility.
    pub visibility: BifVisibility,
    /// Declaring Cargo package.
    pub native_impl: &'static str,
    /// Declaring Rust module path.
    pub origin: &'static str,
}

inventory::collect!(BifRegistration);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cost::{
        BifSchedule, DeclaredBifCostProvenance, NativeAuthoringSurface, ReductionChargeOwner,
    };
    use core::any::Any;
    use core::cell::Cell;
    use dreamvm_term as term_crate;
    use std::sync::Arc;

    struct TestResource;

    impl dreamvm_term::ErasedResource for TestResource {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    struct EmptyArgs;

    struct OneArg;

    struct ResidentArgs {
        owner: dreamvm_term::RegionSetOwner,
        lease: dreamvm_term::SchedulerTermLease,
        word: dreamvm_term::ExecutionWord,
    }

    #[derive(Default)]
    struct RecordingCall {
        immediate_returns: bool,
        returned_small: Option<i64>,
        returned_nil: bool,
        returned: bool,
        returned_terms: Vec<RegionSetPinnedTerm>,
        retained_pins: Vec<RegionSetPinnedTerm>,
        build_pin_ordinals: Vec<usize>,
        built: bool,
        retain_failure: Option<NativeCallBackendRejection>,
        build_failure: Option<NativeCallBackendRejection>,
        exception: Option<ExceptionSpec>,
        exception_values: Vec<RegionSetPinnedTerm>,
    }

    impl TermScopeBackend for EmptyArgs {
        fn argument_count(&self) -> usize {
            0
        }

        fn with_argument(
            &self,
            index: usize,
            _visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
        }

        fn with_argument_pair(
            &self,
            left: usize,
            _right: usize,
            _visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange {
                index: left,
                len: 0,
            })
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
        }
    }

    impl TermScopeBackend for OneArg {
        fn argument_count(&self) -> usize {
            1
        }

        fn with_argument(
            &self,
            _index: usize,
            _visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::BackendInvariant)
        }

        fn with_argument_pair(
            &self,
            _left: usize,
            _right: usize,
            _visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::BackendInvariant)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            if index == 0 {
                Ok(5)
            } else {
                Err(BifArgAccessRejection::OutOfRange { index, len: 1 })
            }
        }
    }

    impl TermScopeBackend for ResidentArgs {
        fn argument_count(&self) -> usize {
            1
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            if index != 0 {
                return Err(BifArgAccessRejection::OutOfRange { index, len: 1 });
            }
            self.owner
                .with_term_ref(&self.lease, self.word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            left: usize,
            right: usize,
            visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            if left != 0 || right != 0 {
                return Err(BifArgAccessRejection::OutOfRange {
                    index: left.max(right),
                    len: 1,
                });
            }
            self.owner
                .with_term_ref(&self.lease, self.word, |left| {
                    self.owner
                        .with_term_ref(&self.lease, self.word, |right| visitor.visit(left, right))
                        .expect("the same admitted root remains valid")
                })
                .map_err(BifArgAccessRejection::Resident)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            if index != 0 {
                return Err(BifArgAccessRejection::OutOfRange { index, len: 1 });
            }
            self.owner
                .with_term_ref(&self.lease, self.word, |value| {
                    value.bounded_structural_len(crate::cost::BIF_COST_LIST_CELL_LIMIT)
                })
                .map_err(BifArgAccessRejection::Resident)?
                .map_err(|_| BifArgAccessRejection::BackendInvariant)
        }
    }

    impl NativeCallBackend for RecordingCall {
        fn retain_pin(
            &mut self,
            value: RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            if let Some(failure) = self.retain_failure {
                return Err(failure);
            }
            let ordinal = self.retained_pins.len();
            self.retained_pins.push(value);
            Ok(ordinal)
        }

        fn install_return_argument(&mut self, index: usize) -> bool {
            self.returned = index == 0;
            self.returned
        }

        fn install_return_small(&mut self, value: i64) -> bool {
            if !self.immediate_returns {
                return false;
            }
            self.returned_small = Some(value);
            true
        }
        fn install_return_nil(&mut self) -> bool {
            if !self.immediate_returns {
                return false;
            }
            self.returned_nil = true;
            true
        }

        fn install_return_term(&mut self, value: RegionSetPinnedTerm) -> bool {
            self.returned_terms.push(value);
            true
        }

        fn install_return_build(
            &mut self,
            arguments: &[usize],
            pins: Vec<usize>,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            self.build_pin_ordinals = pins;
            if let Some(failure) = self.build_failure {
                return Err(failure);
            }
            self.built = (arguments == [0] && self.build_pin_ordinals.is_empty())
                || (arguments.is_empty()
                    && self.build_pin_ordinals.iter().all(|ordinal| *ordinal < self.retained_pins.len()));
            self.built
                .then_some(())
                .ok_or(NativeCallBackendRejection::Invariant)
        }

        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            self.exception = Some(exception);
            self.exception_values.extend(value);
            true
        }
    }

    fn echo_argument<'call>(
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        match call.return_argument(args, 0) {
            Ok(outcome) => outcome,
            Err(rejection) => panic!("reserved echo return rejected: {rejection:?}"),
        }
    }

    const _: BifFn = echo_argument;

    fn resident_binary(bytes: Vec<u8>) -> ResidentArgs {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
            builder.select_result(binary)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                .unwrap(),
        )
        .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        ResidentArgs { owner, lease, word }
    }

    fn resident_bitstring(bytes: Vec<u8>, bit_len: u64) -> ResidentArgs {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let payload = dreamvm_term::OwnedBitstringBytes::try_from_vec(bytes, bit_len)
                .expect("valid partial bitstring fixture");
            let bitstring = builder.bitstring(payload)?;
            builder.select_result(bitstring)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                .unwrap(),
        )
        .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        ResidentArgs { owner, lease, word }
    }

    #[test]
    fn prepared_bitstring_ranges_keep_partial_tail_for_split_binary() {
        let resident = resident_bitstring(vec![0xaa, 0xb8], 13);
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        args.with_term_ref(0, |value| {
            assert!(value.prepare_binary_part_range(0, 1).unwrap().is_none());
            assert!(value.prepare_bitstring_range(0, 8).unwrap().is_some());
            assert!(value.prepare_bitstring_range(8, 5).unwrap().is_some());
            assert!(value.prepare_bitstring_range(8, 6).unwrap().is_none());
        })
        .unwrap();
    }

    fn resident_pid() -> (ResidentArgs, Pid) {
        let identity = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let pid = identity.mint_pid(17, 3).expect("fixture PID");
        let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
        let expected = pid.clone();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.pid(expected)?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                .unwrap(),
        )
        .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        (ResidentArgs { owner, lease, word }, pid)
    }

    fn resident_port() -> (ResidentArgs, Port) {
        let identity = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let port = identity.mint_port(19).expect("fixture port");
        let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
        let expected = port.clone();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.port(expected)?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                .unwrap(),
        )
        .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        (ResidentArgs { owner, lease, word }, port)
    }

    fn resident_reference() -> (ResidentArgs, Ref) {
        let identity = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let reference = identity.mint_ref([23, 0, 0]).expect("fixture reference");
        let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
        let expected = reference.clone();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.reference(expected)?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                .unwrap(),
        )
        .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        (ResidentArgs { owner, lease, word }, reference)
    }

    fn resident_magic_reference() -> (ResidentArgs, Ref) {
        let identity = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let reference = identity
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(29))
            .expect("fixture magic reference");
        let payload = MagicPayload::new(Arc::new(31_u64));
        let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
        let expected = reference.clone();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.magic_reference(expected, payload)?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                .unwrap(),
        )
        .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        (ResidentArgs { owner, lease, word }, reference)
    }

    fn resident_resource() -> (ResidentArgs, dreamvm_term::ResourceRef) {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let resource = dreamvm_term::ResourceRef::from_erased(
            Arc::new(TestResource),
            core::any::type_name::<TestResource>(),
        );
        let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
        let expected = resource.clone();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.resource(expected)?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                .unwrap(),
        )
        .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        (ResidentArgs { owner, lease, word }, resource)
    }

    fn resident_list(elements: usize, improper_tail: Option<i64>) -> ResidentArgs {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let mut tail = match improper_tail {
                Some(value) => builder.small(value)?,
                None => builder.nil()?,
            };
            for value in (0..elements).rev() {
                let value = builder.small(i64::try_from(value).unwrap())?;
                tail = builder.cons(value, tail)?;
            }
            builder.select_result(tail)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                .unwrap(),
        )
        .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        ResidentArgs { owner, lease, word }
    }

    #[test]
    fn empty_argument_cohort_uses_lexical_scope() {
        let brand = NativeCallBrand::new();
        let backend = EmptyArgs;
        let scope = TermScope::from_backend(&brand, &backend);
        let args = BifArgs::from_scope(scope);

        assert!(args.is_empty());
        assert_eq!(bif_cost_arg_len(args, 0), 1);
    }

    #[test]
    fn term_ref_facade_lends_scoped_binary_bytes_and_windows() {
        let expected = (0_u8..65).collect::<Vec<_>>();
        let resident = resident_binary(expected.clone());
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let callbacks = Cell::new(0_usize);

        args.with_term_ref(0, |binary| {
            assert_eq!(binary.bitstring_bit_len().unwrap(), Some(520));
            assert_eq!(
                binary
                    .with_binary_bytes(|bytes| {
                        callbacks.set(callbacks.get() + 1);
                        bytes.to_vec()
                    })
                    .unwrap(),
                Some(expected.clone())
            );
            assert_eq!(
                binary
                    .with_binary_window(7, 4, |bytes| {
                        callbacks.set(callbacks.get() + 1);
                        bytes.to_vec()
                    })
                    .unwrap(),
                Some(expected[7..11].to_vec())
            );
            let before = callbacks.get();
            assert_eq!(
                binary
                    .with_binary_window(64, 2, |_| callbacks.set(callbacks.get() + 1))
                    .unwrap(),
                None
            );
            assert_eq!(callbacks.get(), before);
        })
        .unwrap();
        assert_eq!(callbacks.get(), 2);
    }

    #[test]
    fn prepared_binary_part_range_is_bound_to_its_native_call() {
        let resident = resident_binary((0_u8..65).collect());
        let source_brand = NativeCallBrand::new();
        let source_args = BifArgs::from_scope(TermScope::from_backend(&source_brand, &resident));
        let empty = EmptyArgs;
        let destination_args = BifArgs::from_scope(TermScope::from_backend(&source_brand, &empty));
        let mut recording = RecordingCall::default();
        {
            let mut call = NativeCall::from_backend(&source_brand, &mut recording);
            let outcome = source_args
                .with_term_ref(0, |binary| {
                    let range = binary
                        .prepare_binary_part_range(1, 2)
                        .expect("the resident binary source remains valid")
                        .expect("a whole-byte in-bounds range is accepted");
                    call.return_built(destination_args, &[], move |builder| {
                        let part = builder.binary_part_range(range)?;
                        builder.select(part)
                    })
                })
                .unwrap()
                .expect("the originating call accepts its prepared range");
            assert!(matches!(outcome, NativeOutcome::Return(_)));
        }
        assert!(recording.built);

        let foreign_brand = NativeCallBrand::new();
        let foreign_args = BifArgs::from_scope(TermScope::from_backend(&foreign_brand, &empty));
        let mut foreign_recording = RecordingCall::default();
        {
            let mut foreign_call = NativeCall::from_backend(&foreign_brand, &mut foreign_recording);
            let rejection = source_args
                .with_term_ref(0, |binary| {
                    let range = binary
                        .prepare_binary_part_range(1, 2)
                        .expect("the resident binary source remains valid")
                        .expect("a whole-byte in-bounds range is accepted");
                    foreign_call.return_built(foreign_args, &[], move |builder| {
                        let part = builder.binary_part_range(range)?;
                        builder.select(part)
                    })
                })
                .unwrap();
            assert!(matches!(
                rejection,
                Err(NativeCallInstallRejection::Build(
                    RegionSetTermBuildRejection::InvalidBuiltTerm
                ))
            ));
        }
        assert!(!foreign_recording.built);
        assert!(!foreign_recording.returned);
        assert!(foreign_recording.returned_terms.is_empty());
        assert!(foreign_recording.exception.is_none());
    }

    #[test]
    fn term_ref_facade_lends_canonical_pid_identity() {
        let (resident, expected) = resident_pid();
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let callbacks = Cell::new(0_usize);

        let projected = args
            .with_term_ref(0, |pid| {
                pid.with_pid(|actual| {
                    callbacks.set(callbacks.get() + 1);
                    actual.clone()
                })
            })
            .unwrap()
            .unwrap()
            .unwrap();

        assert_eq!(projected, expected);
        assert_eq!(callbacks.get(), 1);
    }

    #[test]
    fn term_ref_facade_projects_port_and_lends_ordinary_reference_identity() {
        let (resident, expected) = resident_port();
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        assert_eq!(
            args.with_term_ref(0, |port| port.as_port())
                .unwrap()
                .unwrap()
                .unwrap(),
            expected
        );

        let (resident, expected) = resident_reference();
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let callbacks = Cell::new(0_usize);
        let projected = args
            .with_term_ref(0, |reference| {
                reference.with_ordinary_ref(|actual| {
                    callbacks.set(callbacks.get() + 1);
                    actual.clone()
                })
            })
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(projected, expected);
        assert_eq!(callbacks.get(), 1);
    }

    #[test]
    fn node_container_projection_returns_only_identity_node_or_local_resource() {
        let (resident, expected) = resident_pid();
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        assert_eq!(
            args.with_term_ref(0, |value| value.node_container_node())
                .unwrap()
                .unwrap()
                .unwrap(),
            LexicalNodeContainer::IdentityNode(expected.node_atom())
        );

        let (resident, expected) = resident_port();
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        assert_eq!(
            args.with_term_ref(0, |value| value.node_container_node())
                .unwrap()
                .unwrap()
                .unwrap(),
            LexicalNodeContainer::IdentityNode(expected.node_atom())
        );

        for (resident, expected) in [resident_reference(), resident_magic_reference()] {
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
            assert_eq!(
                args.with_term_ref(0, |value| value.node_container_node())
                    .unwrap()
                    .unwrap()
                    .unwrap(),
                LexicalNodeContainer::IdentityNode(expected.node_atom())
            );
        }

        let (resident, _resource) = resident_resource();
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        assert_eq!(
            args.with_term_ref(0, |value| value.node_container_node())
                .unwrap()
                .unwrap()
                .unwrap(),
            LexicalNodeContainer::LocalResource
        );
    }

    #[test]
    fn resource_projection_borrows_payload_and_destination_build_owns_exact_arc() {
        let (resident, expected) = resident_resource();
        let strong_before = expected.strong_count();
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let projected_type = args
            .with_term_ref(0, |resource| {
                resource.with_resource(|resource| {
                    assert_eq!(resource.type_name(), core::any::type_name::<TestResource>());
                    resource.with_downcast::<TestResource, _>(|_| resource.type_name())
                })
            })
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(projected_type, core::any::type_name::<TestResource>());
        assert_eq!(expected.strong_count(), strong_before);

        let empty = EmptyArgs;
        let empty_args = BifArgs::from_scope(TermScope::from_backend(&brand, &empty));
        let mut recording = RecordingCall::default();
        let mut call = NativeCall::from_backend(&brand, &mut recording);
        let outcome = call
            .return_built(empty_args, &[], |builder| {
                let value = builder.resource(expected.clone())?;
                let size = builder.small(2)?;
                let map = builder.ordered_atom_map(&[
                    (Atom::known("memory"), value),
                    (Atom::known("size"), size),
                ])?;
                builder.select(map)
            })
            .unwrap();
        assert!(matches!(outcome, NativeOutcome::Return(_)));
        assert!(recording.built);
    }

    #[test]
    fn term_ref_list_walk_is_stackless_bounded_and_reports_improper_tail() {
        const DEEP: usize = 20_000;
        let resident = resident_list(DEEP, None);
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let mut expected = 0usize;
        let visit = args
            .with_term_ref(0, |list| {
                list.visit_list(DEEP + 1, |item| match item {
                    TermRefListItem::Element(value) => {
                        assert_eq!(value.as_small(), Some(i64::try_from(expected).unwrap()));
                        expected += 1;
                        true
                    }
                    TermRefListItem::ImproperTail(_) => panic!("proper fixture has no tail"),
                })
            })
            .unwrap()
            .unwrap();
        assert_eq!(visit, TermRefListVisit::Proper { elements: DEEP });
        assert_eq!(expected, DEEP);

        let resident = resident_list(4, Some(99));
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let mut tail = None;
        let visit = args
            .with_term_ref(0, |list| {
                list.visit_list(8, |item| {
                    if let TermRefListItem::ImproperTail(value) = item {
                        tail = value.as_small();
                    }
                    true
                })
            })
            .unwrap()
            .unwrap();
        assert_eq!(visit, TermRefListVisit::Improper { elements: 4 });
        assert_eq!(tail, Some(99));

        let visit = args
            .with_term_ref(0, |list| list.visit_list(2, |_| true))
            .unwrap()
            .unwrap();
        assert_eq!(visit, TermRefListVisit::Limit { elements: 2 });
    }

    #[test]
    fn selected_term_walk_crosses_a_deep_list_without_a_depth_cap() {
        const DEEP: usize = 20_000;
        let resident = resident_list(DEEP, None);
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let walk = args
            .with_term_ref(0, |list| {
                list.walk_selected(|event| match event {
                    TermRefWalkEvent::Enter { value, .. } => {
                        if value.with_cons(|_, _| ()).unwrap().is_some() {
                            TermRefWalkControl::ListCell
                        } else {
                            TermRefWalkControl::Skip
                        }
                    }
                    TermRefWalkEvent::Leave { .. } => TermRefWalkControl::Skip,
                })
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            walk,
            TermRefWalkVisit::Complete {
                entered: DEEP * 2 + 1
            }
        );
    }

    #[test]
    fn explicit_selected_cost_wins_over_overlay() {
        let metadata = BifCostMetadata::declared(
            DeclaredBifCostProvenance::Explicit,
            ReductionChargeOwner::DispatchDescriptor,
            BifSchedule::Normal,
            NativeAuthoringSurface::DreamBif,
            crate::cost::DeclaredBifCostKind::Literal,
            Some("7"),
        );
        let resolved = resolve_bif_cost(
            EmbeddedBifCostOverlay::EMPTY,
            "erlang",
            "abs",
            1,
            "dreamvm-bif-erlang",
            "dreamvm_bif_erlang::arith",
            BifCostModel::Constant(7),
            metadata,
        );

        assert_eq!(resolved.model.constant(), Some(7));
        assert_eq!(
            resolved.provenance,
            ResolvedBifCostProvenance::SourceExplicit
        );
    }

    #[test]
    fn lexical_facades_are_thread_bound() {
        trait AmbiguousIfSend<Marker> {
            fn check() {}
        }
        struct InvalidSend;
        impl<T: ?Sized> AmbiguousIfSend<()> for T {}
        impl<T: ?Sized + Send> AmbiguousIfSend<InvalidSend> for T {}

        let _ = <TermScope<'static> as AmbiguousIfSend<_>>::check;
        let _ = <TermRef<'static> as AmbiguousIfSend<_>>::check;
        let _ = <BifArgs<'static> as AmbiguousIfSend<_>>::check;
        let _ = <NativeCall<'static> as AmbiguousIfSend<_>>::check;
        let _ = <NativePinned<'static> as AmbiguousIfSend<_>>::check;

        trait AmbiguousIfClone<Marker> {
            fn check() {}
        }
        struct InvalidClone;
        impl<T: ?Sized> AmbiguousIfClone<()> for T {}
        impl<T: Clone> AmbiguousIfClone<InvalidClone> for T {}
        let _ = <NativePinned<'static> as AmbiguousIfClone<_>>::check;
    }

    #[test]
    fn native_call_accepts_only_its_exact_cohort_and_one_terminal() {
        let argument_brand = NativeCallBrand::new();
        let foreign_brand = NativeCallBrand::new();
        let arguments = OneArg;
        let args = BifArgs::from_scope(TermScope::from_backend(&argument_brand, &arguments));
        let mut recording = RecordingCall::default();
        let mut foreign_call = NativeCall::from_backend(&foreign_brand, &mut recording);

        assert!(matches!(
            foreign_call.return_argument(args, 0),
            Err(NativeCallInstallRejection::ForeignCall)
        ));

        let mut recording = RecordingCall::default();
        let mut call = NativeCall::from_backend(&argument_brand, &mut recording);
        call.charge_extra_reductions(7);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            call.charge_extra_reductions(11);
            panic!("native body fails after recording work");
        }));
        assert!(panic.is_err());
        assert_eq!(call.take_extra_reductions(), 18);
        assert_eq!(call.take_extra_reductions(), 0);
        call.charge_extra_reductions(u32::MAX);
        call.charge_extra_reductions(1);
        assert_eq!(call.take_extra_reductions(), u32::MAX);
        assert!(matches!(
            call.return_argument(args, 0),
            Ok(NativeOutcome::Return(_))
        ));
        assert!(matches!(
            call.return_argument(args, 0),
            Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
        ));
    }

    #[test]
    fn native_build_seals_before_backend_installation() {
        let brand = NativeCallBrand::new();
        let arguments = OneArg;
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        let mut recording = RecordingCall::default();
        let mut call = NativeCall::from_backend(&brand, &mut recording);

        let outcome = call
            .return_built(args, &[0], |builder| {
                let head = builder.argument(0)?;
                let tail = builder.nil()?;
                let result = builder.cons(head, tail)?;
                builder.select(result)
            })
            .expect("a selected argument root forms a valid list recipe");

        assert!(matches!(outcome, NativeOutcome::Return(_)));
        assert!(recording.built);
    }

    #[test]
    fn named_scalar_returns_use_the_existing_build_terminal() {
        fn assert_returned(outcome: NativeOutcome<'_>) {
            assert!(matches!(outcome, NativeOutcome::Return(_)));
        }

        let brand = NativeCallBrand::new();
        let arguments = EmptyArgs;
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));

        let mut atom = RecordingCall::default();
        let original = Atom::from_utf8(b"native_return_atom_owned_decline").unwrap();
        let original_bytes = original.as_str().as_ptr();
        let declined = atom.install_return_atom(original).unwrap_err();
        assert_eq!(declined.as_str().as_ptr(), original_bytes);
        assert_eq!(declined.as_str(), "native_return_atom_owned_decline");
        assert!(!atom.built);
        assert_returned(
            NativeCall::from_backend(&brand, &mut atom)
                .return_atom(args, declined)
                .unwrap(),
        );

        let mut pid = RecordingCall::default();
        assert_returned(
            NativeCall::from_backend(&brand, &mut pid)
                .return_pid(
                    args,
                    dreamvm_term::Pid::external(erly_symbols::Pid::new(
                        Atom::known("peer@127.0.0.1"),
                        19,
                        0,
                        23,
                    )),
                )
                .unwrap(),
        );

        let mut boolean = RecordingCall::default();
        assert_returned(
            NativeCall::from_backend(&brand, &mut boolean)
                .return_bool(args, true)
                .unwrap(),
        );

        let mut small = RecordingCall::default();
        assert_returned(
            NativeCall::from_backend(&brand, &mut small)
                .return_small(args, 17)
                .unwrap(),
        );

        let mut nil = RecordingCall::default();
        assert_returned(
            NativeCall::from_backend(&brand, &mut nil)
                .return_nil(args)
                .unwrap(),
        );

        let mut binary = RecordingCall::default();
        assert_returned(
            NativeCall::from_backend(&brand, &mut binary)
                .return_binary(args, vec![0xde, 0xad])
                .unwrap(),
        );
        assert!(atom.built);
        assert!(pid.built);
        assert!(boolean.built);
        assert!(small.built);
        assert!(nil.built);
        assert!(binary.built);
    }

    #[test]
    fn immediate_small_and_nil_returns_preserve_brand_latch_and_invalid_value() {
        for nil in [false, true] {
            let mut recording = RecordingCall {
                immediate_returns: true,
                build_failure: Some(NativeCallBackendRejection::Allocation),
                ..RecordingCall::default()
            };
            {
                let brand = NativeCallBrand::new();
                let foreign_brand = NativeCallBrand::new();
                let arguments = EmptyArgs;
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
                let mut foreign = NativeCall::from_backend(&foreign_brand, &mut recording);
                let refusal = if nil {
                    foreign.return_nil(args)
                } else {
                    foreign.return_small(args, -17)
                };
                assert!(matches!(
                    refusal,
                    Err(NativeCallInstallRejection::ForeignCall)
                ));
            }
            assert!(recording.returned_small.is_none());
            assert!(!recording.returned_nil);
            {
                let brand = NativeCallBrand::new();
                let arguments = EmptyArgs;
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
                let mut call = NativeCall::from_backend(&brand, &mut recording);
                let outcome = if nil {
                    call.return_nil(args)
                } else {
                    call.return_small(args, -17)
                };
                assert!(matches!(outcome, Ok(NativeOutcome::Return(_))));
                assert!(matches!(
                    call.return_nil(args),
                    Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
                ));
                assert!(matches!(
                    call.return_small(args, 1),
                    Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
                ));
            }
            assert_eq!(recording.returned_small, (!nil).then_some(-17));
            assert_eq!(recording.returned_nil, nil);
            assert!(!recording.built);
        }
        let mut recording = RecordingCall {
            immediate_returns: true,
            ..RecordingCall::default()
        };
        {
            let brand = NativeCallBrand::new();
            let arguments = EmptyArgs;
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
            let mut call = NativeCall::from_backend(&brand, &mut recording);
            assert!(matches!(
                call.return_small(args, i64::MAX),
                Err(NativeCallInstallRejection::Build(
                    RegionSetTermBuildRejection::Capacity
                ))
            ));
            assert!(matches!(
                call.return_nil(args),
                Ok(NativeOutcome::Return(_))
            ));
        }
        assert!(recording.returned_small.is_none());
        assert!(!recording.built);
    }

    #[test]
    fn named_scalar_returns_preserve_foreign_brand_and_latch_laws() {
        let brand = NativeCallBrand::new();
        let foreign_brand = NativeCallBrand::new();
        let arguments = EmptyArgs;
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));

        let mut foreign = RecordingCall::default();
        let mut call = NativeCall::from_backend(&foreign_brand, &mut foreign);
        assert!(matches!(
            call.return_atom(args, Atom::known("ok")),
            Err(NativeCallInstallRejection::ForeignCall)
        ));
        assert!(matches!(
            call.raise(ExceptionSpec::SystemLimit),
            Ok(NativeOutcome::Except(_))
        ));

        let mut latched = RecordingCall::default();
        let mut call = NativeCall::from_backend(&brand, &mut latched);
        assert!(matches!(
            call.return_nil(args),
            Ok(NativeOutcome::Return(_))
        ));
        assert!(matches!(
            call.return_bool(args, false),
            Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
        ));
    }

    #[test]
    fn named_scalar_destination_allocation_failure_does_not_latch() {
        let brand = NativeCallBrand::new();
        let arguments = EmptyArgs;
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        let mut rejected = RecordingCall {
            build_failure: Some(NativeCallBackendRejection::Allocation),
            ..RecordingCall::default()
        };
        let mut call = NativeCall::from_backend(&brand, &mut rejected);
        assert!(matches!(
            call.return_binary(args, vec![1, 2, 3]),
            Err(NativeCallInstallRejection::Allocation)
        ));
        assert!(matches!(
            call.raise(ExceptionSpec::SystemLimit),
            Ok(NativeOutcome::Except(_))
        ));
        assert!(!rejected.built);
    }

    #[test]
    fn backend_allocation_and_invariant_rejections_stay_distinct() {
        for (backend, expected) in [
            (
                NativeCallBackendRejection::Allocation,
                NativeCallInstallRejection::Allocation,
            ),
            (
                NativeCallBackendRejection::Invariant,
                NativeCallInstallRejection::BackendInvariant,
            ),
        ] {
            for atom_fallback in [false, true] {
                let brand = NativeCallBrand::new();
                let empty = EmptyArgs;
                let empty_args = BifArgs::from_scope(TermScope::from_backend(&brand, &empty));
                let mut rejected = RecordingCall {
                    build_failure: Some(backend),
                    ..RecordingCall::default()
                };
                let mut call = NativeCall::from_backend(&brand, &mut rejected);
                let rejection = if atom_fallback {
                    call.return_atom(empty_args, Atom::known("ok"))
                } else {
                    call.return_nil(empty_args)
                };
                assert_eq!(rejection.unwrap_err(), expected);
                assert!(matches!(
                    call.raise(ExceptionSpec::RustPanic),
                    Ok(NativeOutcome::Except(_))
                ));
            }
        }

        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let resident = ResidentArgs {
            owner: dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap(),
            lease,
            word: dreamvm_term::execution_word_proof().nil(),
        };
        for (backend, expected) in [
            (
                NativeCallBackendRejection::Allocation,
                NativeCallInstallRejection::Allocation,
            ),
            (
                NativeCallBackendRejection::Invariant,
                NativeCallInstallRejection::BackendInvariant,
            ),
        ] {
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
            let mut rejected = RecordingCall {
                retain_failure: Some(backend),
                ..RecordingCall::default()
            };
            let mut call = NativeCall::from_backend(&brand, &mut rejected);
            let failure = match args.with_term_ref(0, |value| call.pin(value)).unwrap() {
                Ok(_) => panic!("fault-injected pin unexpectedly succeeded"),
                Err(failure) => failure,
            };
            assert_eq!(failure, expected);
            assert!(matches!(
                call.raise(ExceptionSpec::RustPanic),
                Ok(NativeOutcome::Except(_))
            ));
        }
    }

    #[test]
    fn native_pin_is_brand_bound_and_builds_nested_aliases() {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let resident = ResidentArgs {
            owner: dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap(),
            lease,
            word: dreamvm_term::execution_word_proof().nil(),
        };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));

        let foreign_brand = NativeCallBrand::new();
        let mut foreign_recording = RecordingCall::default();
        {
            let mut foreign_call = NativeCall::from_backend(&foreign_brand, &mut foreign_recording);
            let rejection = args
                .with_term_ref(0, |value| foreign_call.pin(value))
                .unwrap();
            assert!(matches!(
                rejection,
                Err(NativeCallInstallRejection::ForeignCall)
            ));
        }

        let mut recording = RecordingCall::default();
        {
            let mut call = NativeCall::from_backend(&brand, &mut recording);
            let pin = args
                .with_term_ref(0, |value| call.pin(value))
                .unwrap()
                .unwrap();
            let outcome = call
                .return_built_with_pins(args, &[], &[pin], |builder| {
                    let value = builder.pinned(0)?;
                    let aliases = builder.tuple(&[value, value])?;
                    builder.select(aliases)
                })
                .unwrap();
            assert!(matches!(outcome, NativeOutcome::Return(_)));
        }

        assert_eq!(recording.retained_pins.len(), 1);
        let pin = recording.retained_pins.pop().unwrap();
        let identity = resident.owner.root_scan_identity(&resident.lease).unwrap();
        assert!(
            resident
                .owner
                .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), vec![pin],)
                .is_ok()
        );
        assert!(recording.built);
        drop(resident);
    }

    #[test]
    fn return_build_transfers_pin_order_without_consuming_source_owners_on_refusal() {
        let resident = resident_list(3, None);
        for failure in [
            None,
            Some(NativeCallBackendRejection::Allocation),
            Some(NativeCallBackendRejection::Invariant),
        ] {
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
            let mut recording = RecordingCall {
                build_failure: failure,
                ..RecordingCall::default()
            };
            {
                let mut call = NativeCall::from_backend(&brand, &mut recording);
                let first = args.with_term_ref(0, |value| call.pin(value)).unwrap().unwrap();
                let second = args.with_term_ref(0, |value| call.pin(value)).unwrap().unwrap();
                let third = args.with_term_ref(0, |value| call.pin(value)).unwrap().unwrap();
                let result = call.return_built_with_pins(
                    args,
                    &[],
                    &[third, first, second],
                    |builder| {
                        let third = builder.pinned(0)?;
                        let first = builder.pinned(1)?;
                        let second = builder.pinned(2)?;
                        let aliases = builder.tuple(&[third, first, third, second])?;
                        builder.select(aliases)
                    },
                );
                match failure {
                    None => {
                        assert!(matches!(result, Ok(NativeOutcome::Return(_))));
                        assert!(matches!(
                            call.return_nil(args),
                            Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
                        ));
                    }
                    Some(failure) => {
                        assert!(matches!(result, Err(actual) if actual == match failure {
                            NativeCallBackendRejection::Allocation => NativeCallInstallRejection::Allocation,
                            NativeCallBackendRejection::Invariant => NativeCallInstallRejection::BackendInvariant,
                        }));
                        assert!(matches!(
                            call.raise(ExceptionSpec::RustPanic),
                            Ok(NativeOutcome::Except(_))
                        ));
                    }
                }
            }
            assert_eq!(recording.build_pin_ordinals, [2, 0, 1]);
            assert_eq!(recording.built, failure.is_none());
            assert_eq!(recording.retained_pins.len(), 3);
            let identity = resident.owner.root_scan_identity(&resident.lease).unwrap();
            assert!(resident.owner.combine_complete_roots_and_pins(
                &identity,
                0,
                core::iter::empty(),
                recording.retained_pins,
            ).is_ok());
        }
    }

    #[test]
    fn direct_terminals_handoff_opaque_owner_qualified_pins() {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut resident = ResidentArgs {
            owner: dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap(),
            lease,
            word: dreamvm_term::execution_word_proof().nil(),
        };
        for scalar in [None, Some(17)] {
            resident.word = match scalar {
                Some(value) => dreamvm_term::execution_word_proof().small(value).unwrap(),
                None => dreamvm_term::execution_word_proof().nil(),
            };
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
            let mut returned = RecordingCall {
                immediate_returns: true,
                ..RecordingCall::default()
            };
            {
                let mut call = NativeCall::from_backend(&brand, &mut returned);
                args.with_term_ref(0, |value| {
                    assert!(matches!(
                        call.return_term(value),
                        Ok(NativeOutcome::Return(_))
                    ));
                    assert!(matches!(
                        call.return_term(value),
                        Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
                    ));
                })
                .unwrap();
            }
            assert_eq!(returned.returned_small, scalar);
            assert_eq!(returned.returned_nil, scalar.is_none());
            assert!(returned.returned_terms.is_empty());
            assert!(returned.retained_pins.is_empty());
        }
        resident.word = dreamvm_term::execution_word_proof().nil();
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));

        let mut returned = RecordingCall::default();
        {
            let mut call = NativeCall::from_backend(&brand, &mut returned);
            let outcome = args
                .with_term_ref(0, |value| call.return_term(value))
                .unwrap()
                .unwrap();
            assert!(matches!(outcome, NativeOutcome::Return(_)));
        }
        assert_eq!(returned.returned_terms.len(), 1);

        let foreign_runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_foreign_domain, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
        let foreign_owner = dreamvm_term::RegionSetOwner::new_empty(&foreign_lease).unwrap();
        let foreign_identity = foreign_owner.root_scan_identity(&foreign_lease).unwrap();
        assert!(matches!(
            foreign_owner.combine_complete_roots_and_pins(
                &foreign_identity,
                0,
                core::iter::empty(),
                vec![returned.returned_terms.pop().unwrap()],
            ),
            Err(dreamvm_term::RegionSetPinnedTermBatchRejection::Pin {
                rejection: dreamvm_term::RegionSetPinnedTermRejection::ForeignDomain,
                ..
            })
        ));

        let mut excepted = RecordingCall::default();
        {
            let mut call = NativeCall::from_backend(&brand, &mut excepted);
            let outcome = args
                .with_term_ref(0, |value| call.raise_case_clause(value))
                .unwrap()
                .unwrap();
            assert!(matches!(outcome, NativeOutcome::Except(_)));
        }
        assert_eq!(excepted.exception, Some(ExceptionSpec::CaseClause));
        assert_eq!(excepted.exception_values.len(), 1);
        let identity = resident.owner.root_scan_identity(&resident.lease).unwrap();
        assert!(
            resident
                .owner
                .combine_complete_roots_and_pins(
                    &identity,
                    0,
                    core::iter::empty(),
                    vec![excepted.exception_values.pop().unwrap()],
                )
                .is_ok()
        );

        let mut badmap = RecordingCall::default();
        {
            let mut call = NativeCall::from_backend(&brand, &mut badmap);
            let outcome = args
                .with_term_ref(0, |value| call.raise_badmap(value))
                .unwrap()
                .unwrap();
            assert!(matches!(outcome, NativeOutcome::Except(_)));
        }
        assert_eq!(badmap.exception, Some(ExceptionSpec::Badmap));
        assert_eq!(badmap.exception_values.len(), 1);
        let identity = resident.owner.root_scan_identity(&resident.lease).unwrap();
        assert!(
            resident
                .owner
                .combine_complete_roots_and_pins(
                    &identity,
                    0,
                    core::iter::empty(),
                    vec![badmap.exception_values.pop().unwrap()],
                )
                .is_ok()
        );
    }

    #[test]
    fn named_exception_installs_without_resident_exception_materialization() {
        let brand = NativeCallBrand::new();
        let mut recording = RecordingCall::default();
        let mut call = NativeCall::from_backend(&brand, &mut recording);

        let outcome = call
            .raise(ExceptionSpec::FunctionClause)
            .expect("a named exception is a complete terminal recipe");

        assert!(matches!(outcome, NativeOutcome::Except(_)));
        assert_eq!(recording.exception, Some(ExceptionSpec::FunctionClause));
    }

    #[test]
    fn selected_source_exposes_only_lexical_callbacks() {
        let source = include_str!("selected.rs");
        let owning_slice = ["&[", "Term", "]"].concat();
        let term_path = ["dreamvm_term::", "Term"].concat();
        let pin_clone = ["impl Clone for Native", "Pinned"].concat();

        assert!(!source.contains(&owning_slice));
        assert!(!source.contains(&term_path));
        let pin = source
            .split("pub struct NativePinned")
            .nth(1)
            .and_then(|tail| tail.split("}\n").next())
            .expect("the selected pin declaration remains present");
        assert!(!pin.contains("pub ordinal"));
        assert!(!pin.contains("pub brand"));
        assert!(!source.contains(&pin_clone));

        let backend = source
            .split("pub trait NativeCallBackend")
            .nth(1)
            .and_then(|tail| tail.split("\n}").next())
            .expect("the selected native call backend remains present");
        assert!(!backend.contains("TermRef"));
        assert!(backend.contains("RegionSetPinnedTerm"));

        let outcome = source
            .split("pub enum NativeOutcome")
            .nth(1)
            .and_then(|tail| tail.split("\n}").next())
            .expect("selected outcome declaration remains present");
        let variants = outcome
            .lines()
            .filter_map(|line| line.strip_prefix("    "))
            .filter(|line| !line.starts_with("///"))
            .filter_map(|line| {
                let name = line.split(['(', ',']).next()?;
                name.chars()
                    .all(|character| character.is_ascii_alphanumeric())
                    .then_some(name)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            variants,
            [
                "NotHandled",
                "Return",
                "Except",
                "TrapFuture",
                "YieldingBifStart",
                "MailboxAwaitStart",
                "ExitBuild",
            ],
        );
        for forbidden in ["ApplyFun", "AwaitMailbox(", "ExecutionWord", "TermRef"] {
            assert!(
                !outcome.contains(forbidden),
                "selected outcome contains forbidden family {forbidden}"
            );
        }
    }
}
