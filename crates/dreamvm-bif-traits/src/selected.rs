//! Selected lexical stateless-BIF call boundary.

use core::{any::Any, cmp::Ordering, marker::PhantomData};

use crate::cost::{
    BifCostMetadata, BifCostPole, BifVisibility, EmbeddedBifCostOverlay, ResolvedBifCostProvenance,
};
use dreamvm_error::{Class, TrapFuture, YieldingBifStart};
use dreamvm_term::{
    BuiltTerm, LexicalFunctionArityArgument, MagicPayload, OwnedBinaryBytes, Pid, Port,
    PreparedResidentBinaryMatchSource, PreparedResidentBinaryMatchValue, PreparedTermBuildPlan,
    Ref, RegionSetListItem, RegionSetNumber, RegionSetPinnedTerm, RegionSetTermBuildRejection,
    RegionSetTermProjectionRejection, RegionSetTermRef, RegionSetTermRefRejection,
    RegionSetTermWalkEvent, RegionSetTupleRef, ResourceRef, TermBuildRootCohort, TermBuilder,
};
use erly_symbols::Atom;
use num_bigint::BigInt as NumBigInt;

pub use dreamvm_term::{
    LexicalBoundedMapField, RegionSetBoundedMapProjection, RegionSetIntegerSignMagnitude,
    RegionSetListVisit, RegionSetTermWalkControl, RegionSetTermWalkEdge, RegionSetTermWalkVisit,
};

thread_local! {
    static PENDING_BADFIELD_RECORD: std::cell::RefCell<Option<(Atom, Atom)>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn set_pending_badfield_record(record: (Atom, Atom)) {
    PENDING_BADFIELD_RECORD.with(|cell| {
        *cell.borrow_mut() = Some(record);
    });
}

/// Take the pending record identity (module, name) for a `badfield` exception.
#[must_use]
pub fn take_pending_badfield_record() -> Option<(Atom, Atom)> {
    PENDING_BADFIELD_RECORD.with(|cell| cell.borrow_mut().take())
}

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

/// One callback-scoped tuple view borrowed through a lexical BIF argument.
///
/// The view retains the call brand for every child, so a selected BIF may
/// inspect several fields and pin them for one destination build without
/// requalifying the tuple root for each field.
pub struct TupleRef<'view> {
    brand: &'view NativeCallBrand,
    joined: RegionSetTupleRef<'view>,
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

/// One non-escaping event in a depth-first lexical term walk.
pub enum TermRefWalkEvent<'view> {
    /// A value is entering the active path.
    Enter {
        /// Structural role from its parent.
        edge: RegionSetTermWalkEdge,
        /// Value lent only for this callback invocation.
        value: TermRef<'view>,
    },
    /// A descended value and its selected children have completed.
    Leave {
        /// Structural role from its parent.
        edge: RegionSetTermWalkEdge,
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

    /// Run synchronous external-size traversal under the argument's original
    /// immutable owner reader. No projection borrow survives the callback.
    ///
    /// # Errors
    /// Rejects malformed source storage before traversal.
    #[doc(hidden)]
    pub fn with_etf_encode_reader<R>(
        self,
        read: impl for<'loan> FnOnce(
            &dreamvm_term::RegionSetTermReadLoan<'loan>,
            dreamvm_term::RegionSetEtfEncodeValue,
        ) -> R,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        self.joined.with_etf_encode_reader(read)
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

    /// Lend one native-record field at a zero-based declaration index.
    ///
    /// A non-record or out-of-bounds index returns `None`.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the resident record descriptor or
    /// selected child word is invalid for this exact owner.
    pub fn with_native_record_field_at<R>(
        self,
        index: usize,
        read: impl for<'child> FnOnce(TermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_native_record_field_at(index, |child| {
            read(TermRef {
                original_argument: None,
                brand: self.brand,
                joined: &child,
                _thread_bound: PhantomData,
            })
        })
    }

    /// Test whether this term is a map without enumerating its fields.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner storage is malformed.
    pub fn is_map(self) -> Result<bool, RegionSetTermProjectionRejection> {
        Ok(matches!(
            self.joined.class()?,
            dreamvm_term::LexicalTermClass::Map { .. }
        ))
    }

    /// Visit every key-value entry in one map.
    ///
    /// Non-map values return `None`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if owner storage is malformed.
    pub fn visit_map_entries(
        self,
        mut visit: impl for<'child> FnMut(TermRef<'child>, TermRef<'child>) -> bool,
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        self.joined.visit_map_entries(|k, v| {
            visit(
                TermRef {
                    original_argument: None,
                    brand: self.brand,
                    joined: &k,
                    _thread_bound: PhantomData,
                },
                TermRef {
                    original_argument: None,
                    brand: self.brand,
                    joined: &v,
                    _thread_bound: PhantomData,
                },
            )
        })
    }

    /// Visit a resident Flat map of at most 32 pairs in exact key order.
    ///
    /// Other values return `None`. Returning `false` stops after the current
    /// pair; the result counts the pairs visited. The reader allocates no
    /// scratch or cold records.
    ///
    /// # Errors
    /// Returns a projection rejection if owner storage is malformed.
    pub fn visit_flat_map_exact_entries(
        self,
        mut visit: impl for<'child> FnMut(TermRef<'child>, TermRef<'child>) -> bool,
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        self.joined.visit_flat_map_exact_entries(|key, value| {
            visit(
                TermRef {
                    original_argument: None,
                    brand: self.brand,
                    joined: &key,
                    _thread_bound: PhantomData,
                },
                TermRef {
                    original_argument: None,
                    brand: self.brand,
                    joined: &value,
                    _thread_bound: PhantomData,
                },
            )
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

    /// Evaluate binary `+`, `-`, or `*` over borrowed scalar/limb views without
    /// constructing `NumBigInt` on bounded inputs.
    ///
    /// # Errors
    /// Returns a projection rejection on malformed resident storage or scratch
    /// allocation failure.
    #[doc(hidden)]
    pub fn eval_binary_arithmetic(
        self,
        other: Self,
        op: dreamvm_term::DirectBinaryArithOp,
    ) -> Result<dreamvm_term::FastBinaryArithResult, RegionSetTermProjectionRejection> {
        self.joined.eval_binary_arithmetic(other.joined, op)
    }

    /// Classify one integer without allocating an owned bignum.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn integer_sign_magnitude(
        self,
    ) -> Result<RegionSetIntegerSignMagnitude, RegionSetTermProjectionRejection> {
        self.joined.integer_sign_magnitude()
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

    /// Retain aligned input bytes without retaining a resident heap view.
    /// Inline bytes use fixed storage; leased bytes keep the exact owner.
    /// Unsupported alignment or the byte envelope returns no input.
    /// # Errors
    /// Rejects malformed source storage or failed backing admission.
    #[doc(hidden)]
    pub fn retain_binary_input(
        self,
        maximum_bytes: usize,
    ) -> Result<Option<dreamvm_term::RegionSetBinaryInput>, RegionSetTermProjectionRejection> {
        self.joined.retain_binary_input(maximum_bytes)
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

    /// Compare values with BEAM arithmetic numeric ties.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed storage or stack refusal.
    pub fn arithmetic_cmp(self, other: Self) -> Result<Ordering, RegionSetTermProjectionRejection> {
        self.joined.arithmetic_cmp(other.joined)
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

    /// Lend one exact tuple's arity and children under the same source read.
    ///
    /// Non-tuples return `Ok(None)`. The tuple coordinate and immutable term
    /// source stay inside the higher-ranked callback; a child view keeps this
    /// call's brand for operations such as [`NativeCall::pin`].
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed resident storage.
    pub fn with_tuple<R>(
        self,
        read: impl for<'tuple> FnOnce(TupleRef<'tuple>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.joined.with_tuple(|joined| {
            read(TupleRef {
                brand: self.brand,
                joined,
                _thread_bound: PhantomData,
            })
        })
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
        self.with_tuple(|tuple| tuple.with_element(index, read))?
            .transpose()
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
    ) -> Result<RegionSetListVisit, RegionSetTermProjectionRejection> {
        self.joined.visit_list(element_limit, |item| match item {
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
        })
    }

    /// Walk caller-selected tuple and list edges without a semantic depth cap.
    ///
    /// Entered values are lent under a fresh higher-ranked callback borrow.
    /// The owner, work stack, active-path coordinates, and execution words
    /// remain below this facade. Shared acyclic descendants may be visited on
    /// more than one completed path; an actual active-path repeat reports
    /// [`RegionSetTermWalkVisit::Cycle`].
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed owner storage, allocation
    /// failure, an invalid tuple ordinal, or a child directive that does not
    /// match the current value.
    pub fn walk_selected(
        self,
        mut visit: impl for<'child> FnMut(TermRefWalkEvent<'child>) -> RegionSetTermWalkControl,
    ) -> Result<RegionSetTermWalkVisit, RegionSetTermProjectionRejection> {
        self.joined.walk_selected(|event| match event {
            RegionSetTermWalkEvent::Enter { edge, value } => visit(TermRefWalkEvent::Enter {
                edge,
                value: TermRef {
                    original_argument: None,
                    brand: self.brand,
                    joined: &value,
                    _thread_bound: PhantomData,
                },
            }),
            RegionSetTermWalkEvent::Leave { edge } => visit(TermRefWalkEvent::Leave { edge }),
        })
    }
}

impl TupleRef<'_> {
    /// Arity qualified by this tuple's exact source coordinate.
    #[must_use]
    pub const fn arity(&self) -> usize {
        self.joined.arity()
    }

    /// Lend one child under the same immutable source read.
    ///
    /// The child remains branded to the lexical BIF call and cannot outlive
    /// this callback. Indices outside the tuple's exact arity are rejected.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for an invalid index or malformed
    /// resident storage.
    pub fn with_element<R>(
        &self,
        index: usize,
        read: impl for<'child> FnOnce(TermRef<'child>) -> R,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        let brand = self.brand;
        self.joined.with_element(index, |child| {
            read(TermRef {
                original_argument: None,
                brand,
                joined: &child,
                _thread_bound: PhantomData,
            })
        })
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
    pub(crate) fn structural_len(self, index: usize) -> Result<u32, BifArgAccessRejection> {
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
    /// `badarg` with OTP's invalid-monitor-type error-info cause.
    BadType,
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
    /// OTP `badmap` failure carrying the exact offending lexical value.
    Badmap,
    /// OTP `badrecord` failure carrying the offending lexical value.
    Badrecord,
    /// OTP `badfield` failure carrying the module, record name, and offending field.
    Badfield,
    /// OTP `pg` locality failure carrying the first offending lexical value.
    PgNotLocal,
}

impl From<RegionSetTermProjectionRejection> for ExceptionSpec {
    fn from(rejection: RegionSetTermProjectionRejection) -> Self {
        match rejection {
            RegionSetTermProjectionRejection::Allocation => Self::SystemLimit,
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch => Self::RustPanic,
        }
    }
}

impl From<BifArgAccessRejection> for ExceptionSpec {
    fn from(rejection: BifArgAccessRejection) -> Self {
        match rejection {
            BifArgAccessRejection::Projection(rejection) => Self::from(rejection),
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::BackendInvariant => Self::RustPanic,
        }
    }
}

impl From<NativeCallInstallRejection> for ExceptionSpec {
    fn from(rejection: NativeCallInstallRejection) -> Self {
        match rejection {
            NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ) => Self::SystemLimit,
            NativeCallInstallRejection::ForeignCall
            | NativeCallInstallRejection::ArgumentOutOfRange
            | NativeCallInstallRejection::TerminalAlreadyInstalled
            | NativeCallInstallRejection::BackendInvariant
            | NativeCallInstallRejection::Build(_) => Self::RustPanic,
        }
    }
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

    /// Stage one arbitrary-precision integer from little-endian limbs.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for invalid geometry or allocation failure.
    pub fn integer_from_magnitude(
        &mut self,
        negative: bool,
        limbs: &[u64],
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .integer_from_magnitude(negative, limbs)
            .map(|inner| NativeBuilt { inner })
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

    /// Stage one OTP-compatible magic reference holding an opaque native resource.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when recipe storage cannot be allocated.
    pub fn resource_magic_reference(
        &mut self,
        resource: ResourceRef,
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        self.inner
            .resource_magic_reference(resource)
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
        self.inner
            .tuple_projected(fields, |field| field.inner)
            .map(|inner| NativeBuilt { inner })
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
        self.inner
            .ordered_atom_map_projected(pairs, |value| value.inner)
            .map(|inner| NativeBuilt { inner })
    }

    /// Stage one native record from module, name, export flag, and field pairs.
    ///
    /// Declaration order is preserved.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact plan storage cannot be allocated.
    pub fn native_record(
        &mut self,
        module: Atom,
        name: Atom,
        is_exported: bool,
        fields: &[(Atom, NativeBuilt<'build>)],
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        let module = self.inner.atom(module)?;
        let name = self.inner.atom(name)?;
        let mut field_pairs = Vec::new();
        field_pairs
            .try_reserve_exact(fields.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (field_name, field_value) in fields {
            let field_name = self.inner.atom(field_name.clone())?;
            field_pairs.push((field_name, field_value.inner));
        }
        self.inner
            .native_record(module, name, is_exported, &field_pairs)
            .map(|inner| NativeBuilt { inner })
    }

    /// Copy a native record while retaining its exact original definition.
    ///
    /// # Errors
    /// Rejects invalid field indices, foreign build handles or refused storage.
    #[doc(hidden)]
    pub fn native_record_update(
        &mut self,
        source: NativeBuilt<'build>,
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_count: usize,
        updates: &[(usize, NativeBuilt<'build>)],
    ) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(updates.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        fields.extend(updates.iter().map(|(index, value)| (*index, value.inner)));
        self.inner
            .native_record_update(
                source.inner,
                module,
                name,
                is_exported,
                field_count,
                &fields,
            )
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

/// Loan-free preparation and publication of one socket registry notification.
/// Preparation reserves the original destination before socket mutation. Commit
/// admits the prepared message into Arrival before the caller can resume.
#[doc(hidden)]
pub trait NativeSocketRegistrySender {
    /// Prepare one add (`true`) or delete (`false`) notification.
    ///
    /// # Errors
    /// Refusal leaves the socket unchanged and publishes no notification.
    fn prepare(
        &mut self,
        add: bool,
        socket: dreamvm_term::Ref,
    ) -> Result<(), NativeCallBackendRejection>;
    /// Publish the original allocation-complete notification exactly once.
    ///
    /// # Errors
    /// Returns an exact publication incident for the original call's existing
    /// postlease containment seat, without replacing its staged result.
    fn commit(&mut self) -> std::thread::Result<()>;
}

/// Outcome returned by a [`NativeYoungCursorWriter`] inside the post-read
/// `YoungCursor` transaction.
#[doc(hidden)]
pub enum NativeYoungCursorOutcome {
    /// Constructed a return word directly on the young heap.
    Return {
        word: dreamvm_term::ExecutionWord,
        extra_reductions: u32,
    },
    /// Raise an exception without constructing a return term.
    Exception {
        spec: ExceptionSpec,
        extra_reductions: u32,
    },
    /// The writer declined or ran out of capacity; invoke `into_fallback`.
    Fallback,
}

/// Fallback terminal produced when a [`NativeYoungCursorWriter`] cannot finish
/// synchronously inside the post-read `YoungCursor` loan.
#[doc(hidden)]
pub enum NativeYoungCursorFallback {
    Yielding(YieldingBifStart),
    Build(PreparedTermBuildPlan),
    Exception(ExceptionSpec),
}

type FlatMapEntriesReader<'a> = &'a mut dyn FnMut(
    dreamvm_term::ExecutionWord,
    &mut [dreamvm_term::ExecutionWord; 32],
    &mut [dreamvm_term::ExecutionWord; 32],
) -> Option<usize>;

/// Read-only resident inspection context available before opening `YoungCursor`.
#[doc(hidden)]
pub struct NativeYoungCursorPrepare<'a> {
    pub args: &'a [dreamvm_term::ExecutionWord],
    pub nil: dreamvm_term::ExecutionWord,
    pub flat_map_entries: FlatMapEntriesReader<'a>,
    /// Read paired words in exact key order, including boxed keys and values.
    pub flat_map_exact_entries: FlatMapEntriesReader<'a>,
}

/// Mutable `YoungCursor` context passed to [`NativeYoungCursorWriter::write`]
/// after the `BifArgs` read loan closes.
#[doc(hidden)]
pub struct NativeYoungCursorContext<'a, 'seg> {
    pub cursor: &'a mut dreamvm_term::YoungCursor<'seg>,
    pub args: &'a [dreamvm_term::ExecutionWord],
    pub nil: dreamvm_term::ExecutionWord,
    pub empty_tuple: dreamvm_term::ExecutionWord,
    pub intern_atom:
        &'a mut dyn FnMut(&str) -> Result<dreamvm_term::AtomIndex, RegionSetTermBuildRejection>,
}

impl NativeYoungCursorContext<'_, '_> {
    /// Intern and materialize an atom word directly on `YoungCursor`.
    ///
    /// # Errors
    /// Returns [`dreamvm_term::YoungAllocError`] if atom admission or cursor
    /// construction fails.
    pub fn atom(
        &mut self,
        name: &str,
    ) -> Result<dreamvm_term::ExecutionWord, dreamvm_term::YoungAllocError> {
        let idx = (self.intern_atom)(name)?;
        struct SingleAtom<'a>(&'a dreamvm_term::AtomIndex);
        impl dreamvm_term::YoungBuildSource for SingleAtom<'_> {
            fn next(
                &mut self,
                _depth: u32,
            ) -> Result<dreamvm_term::YoungBuildEvent<'_>, dreamvm_term::YoungAllocError>
            {
                Ok(dreamvm_term::YoungBuildEvent::Atom(self.0))
            }
        }
        self.cursor.build_from_source(&mut SingleAtom(&idx))
    }

    /// Construct an empty map directly on `YoungCursor`.
    ///
    /// # Errors
    /// Returns [`dreamvm_term::YoungAllocError`] if young capacity is exhausted.
    pub fn empty_map(
        &mut self,
    ) -> Result<dreamvm_term::ExecutionWord, dreamvm_term::YoungAllocError> {
        self.cursor
            .alloc_flat_map(self.empty_tuple, 0, |_, _| unreachable!())
    }

    /// Whether `word` is a canonical immediate with value-identity equality
    /// (`Small`, `Atom`, `Nil`, `EmptyTuple`).
    pub fn is_immediate_exact_key(&self, word: dreamvm_term::ExecutionWord) -> bool {
        if word == self.nil || word == self.empty_tuple {
            return true;
        }
        self.cursor
            .with_term_ref(word, |term| {
                term.as_small().is_some() || term.atom_registry_index().is_some()
            })
            .unwrap_or(false)
    }
}

/// Post-read `YoungCursor` writer staged by a stateless BIF body and settled
/// once the `BifArgs` read loan closes.
#[doc(hidden)]
pub trait NativeYoungCursorWriter {
    /// Minimum direct young words and cold slots needed (hint for preflight).
    fn capacity_hint(&self) -> (usize, usize) {
        (0, 0)
    }

    /// Optional read-only preparation before opening `YoungCursor`.
    /// Returning `false` aborts to `into_fallback`.
    fn prepare(&mut self, _prep: &mut NativeYoungCursorPrepare<'_>) -> bool {
        true
    }

    /// Materialize the result directly on `YoungCursor`.
    /// On `OutOfSpace`, leave the recipe intact for capacity service followed
    /// by another `prepare` and `write`, or for `into_fallback`. An explicit
    /// `Fallback` selects `into_fallback` without retrying the writer.
    /// `prepare` must replace any argument coordinates retained before a
    /// relocation; they are not roots while the recipe awaits capacity.
    fn write(
        &mut self,
        ctx: &mut NativeYoungCursorContext<'_, '_>,
    ) -> Result<NativeYoungCursorOutcome, dreamvm_term::YoungAllocError>;

    /// Produce a fallback when `prepare` returns `false` or `write` returns
    /// `Fallback` / `OutOfSpace`.
    fn into_fallback(self: Box<Self>) -> NativeYoungCursorFallback;
}

struct FloatYoungCursorWriter {
    value: f64,
}

impl NativeYoungCursorWriter for FloatYoungCursorWriter {
    fn capacity_hint(&self) -> (usize, usize) {
        (2, 0)
    }

    fn write(
        &mut self,
        ctx: &mut NativeYoungCursorContext<'_, '_>,
    ) -> Result<NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        let word = ctx.cursor.alloc_float(self.value)?;
        Ok(NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: 0,
        })
    }

    fn into_fallback(self: Box<Self>) -> NativeYoungCursorFallback {
        let val = self.value;
        match PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.float(val)?;
            builder.select_result(value)
        }) {
            Ok(plan) => NativeYoungCursorFallback::Build(plan),
            Err(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ) => NativeYoungCursorFallback::Exception(ExceptionSpec::SystemLimit),
            Err(_) => NativeYoungCursorFallback::Exception(ExceptionSpec::RustPanic),
        }
    }
}

struct StackBigIntYoungCursorWriter {
    negative: bool,
    len: u8,
    limbs: [u64; 8],
}

impl NativeYoungCursorWriter for StackBigIntYoungCursorWriter {
    fn capacity_hint(&self) -> (usize, usize) {
        (usize::from(self.len) + 2, 0)
    }

    fn write(
        &mut self,
        ctx: &mut NativeYoungCursorContext<'_, '_>,
    ) -> Result<NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        let word = ctx
            .cursor
            .alloc_integer_from_magnitude(self.negative, &self.limbs[..usize::from(self.len)])?;
        Ok(NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: 0,
        })
    }

    fn into_fallback(self: Box<Self>) -> NativeYoungCursorFallback {
        let negative = self.negative;
        let len = usize::from(self.len);
        let limbs = self.limbs;
        match PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.integer_from_magnitude(negative, &limbs[..len])?;
            builder.select_result(value)
        }) {
            Ok(plan) => NativeYoungCursorFallback::Build(plan),
            Err(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ) => NativeYoungCursorFallback::Exception(ExceptionSpec::SystemLimit),
            Err(_) => NativeYoungCursorFallback::Exception(ExceptionSpec::RustPanic),
        }
    }
}

struct OwnedBigIntYoungCursorWriter {
    negative: bool,
    limbs: Vec<u64>,
}

impl NativeYoungCursorWriter for OwnedBigIntYoungCursorWriter {
    fn capacity_hint(&self) -> (usize, usize) {
        (self.limbs.len().saturating_add(2), 0)
    }

    fn write(
        &mut self,
        ctx: &mut NativeYoungCursorContext<'_, '_>,
    ) -> Result<NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        let word = ctx
            .cursor
            .alloc_integer_from_magnitude(self.negative, &self.limbs)?;
        Ok(NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: 0,
        })
    }

    fn into_fallback(self: Box<Self>) -> NativeYoungCursorFallback {
        let negative = self.negative;
        let limbs = self.limbs;
        match PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.integer_from_magnitude(negative, &limbs)?;
            builder.select_result(value)
        }) {
            Ok(plan) => NativeYoungCursorFallback::Build(plan),
            Err(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ) => NativeYoungCursorFallback::Exception(ExceptionSpec::SystemLimit),
            Err(_) => NativeYoungCursorFallback::Exception(ExceptionSpec::RustPanic),
        }
    }
}

struct InlineBinaryYoungCursorWriter {
    bytes: [u8; 64],
    len: usize,
}

impl NativeYoungCursorWriter for InlineBinaryYoungCursorWriter {
    fn capacity_hint(&self) -> (usize, usize) {
        (3 + self.len.div_ceil(8), 0)
    }

    fn write(
        &mut self,
        ctx: &mut NativeYoungCursorContext<'_, '_>,
    ) -> Result<NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        let word = ctx.cursor.alloc_heap_binary(&self.bytes[..self.len])?;
        Ok(NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: 0,
        })
    }

    fn into_fallback(self: Box<Self>) -> NativeYoungCursorFallback {
        Box::new(OwnedBinaryYoungCursorWriter {
            bytes: Some(self.bytes[..self.len].to_vec()),
            retained: None,
        })
        .into_fallback()
    }
}

fn prepare_binary_return(
    bytes: &mut Option<Vec<u8>>,
    retained: &mut Option<dreamvm_term::RetainedBinaryRange>,
) -> Result<(), dreamvm_term::YoungAllocError> {
    if let Some(buffer) = bytes.as_mut()
        && buffer.len() > 64
    {
        *retained =
            Some(dreamvm_term::RetainedBinaryRange::try_from_prepared_bytes_in_place(buffer)?);
        *bytes = None;
    }
    Ok(())
}

fn write_binary_return(
    cursor: &mut dreamvm_term::YoungCursor<'_>,
    bytes: &Option<Vec<u8>>,
    retained: &Option<dreamvm_term::RetainedBinaryRange>,
) -> Result<dreamvm_term::ExecutionWord, dreamvm_term::YoungAllocError> {
    if let Some(range) = retained {
        cursor.alloc_retained_heap_binary(range)
    } else {
        cursor.alloc_heap_binary(
            bytes
                .as_ref()
                .expect("an unprepared binary retains its bytes"),
        )
    }
}

fn build_binary_return<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: Option<Vec<u8>>,
    retained: Option<dreamvm_term::RetainedBinaryRange>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    if let Some(range) = retained {
        builder.prepared_binary_bytes(&range)
    } else {
        builder.binary(OwnedBinaryBytes::from_vec(
            bytes.expect("binary return retains its input"),
        ))
    }
}

struct OwnedBinaryYoungCursorWriter {
    bytes: Option<Vec<u8>>,
    retained: Option<dreamvm_term::RetainedBinaryRange>,
}

impl NativeYoungCursorWriter for OwnedBinaryYoungCursorWriter {
    fn capacity_hint(&self) -> (usize, usize) {
        let len = self.retained.as_ref().map_or_else(
            || self.bytes.as_ref().map_or(0, Vec::len),
            |range| range.bytes().len(),
        );
        if len <= 64 {
            (3 + len.div_ceil(8), 0)
        } else {
            (6, 1)
        }
    }

    fn write(
        &mut self,
        ctx: &mut NativeYoungCursorContext<'_, '_>,
    ) -> Result<NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        let (words, cold) = self.capacity_hint();
        ctx.cursor.ensure_capacity(words, cold)?;
        prepare_binary_return(&mut self.bytes, &mut self.retained)?;
        let word = write_binary_return(ctx.cursor, &self.bytes, &self.retained)?;
        Ok(NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: 0,
        })
    }

    fn into_fallback(mut self: Box<Self>) -> NativeYoungCursorFallback {
        match PreparedTermBuildPlan::build(0, |builder, _| {
            let value = build_binary_return(builder, self.bytes.take(), self.retained.take())?;
            builder.select_result(value)
        }) {
            Ok(plan) => NativeYoungCursorFallback::Build(plan),
            Err(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ) => NativeYoungCursorFallback::Exception(ExceptionSpec::SystemLimit),
            Err(_) => NativeYoungCursorFallback::Exception(ExceptionSpec::RustPanic),
        }
    }
}

struct OwnedBinaryPairYoungCursorWriter {
    first: Option<Vec<u8>>,
    second: Option<Vec<u8>>,
    retained_first: Option<dreamvm_term::RetainedBinaryRange>,
    retained_second: Option<dreamvm_term::RetainedBinaryRange>,
}

impl NativeYoungCursorWriter for OwnedBinaryPairYoungCursorWriter {
    fn capacity_hint(&self) -> (usize, usize) {
        let bin_cost = |len: usize| -> (usize, usize) {
            if len <= 64 {
                (3 + len.div_ceil(8), 0)
            } else {
                (6, 1)
            }
        };
        let (w1, c1) = bin_cost(self.retained_first.as_ref().map_or_else(
            || self.first.as_ref().map_or(0, Vec::len),
            |range| range.bytes().len(),
        ));
        let (w2, c2) = bin_cost(self.retained_second.as_ref().map_or_else(
            || self.second.as_ref().map_or(0, Vec::len),
            |range| range.bytes().len(),
        ));
        (w1 + w2 + 3, c1 + c2)
    }

    fn write(
        &mut self,
        ctx: &mut NativeYoungCursorContext<'_, '_>,
    ) -> Result<NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        let (words, cold) = self.capacity_hint();
        ctx.cursor.ensure_capacity(words, cold)?;
        prepare_binary_return(&mut self.first, &mut self.retained_first)?;
        prepare_binary_return(&mut self.second, &mut self.retained_second)?;
        let w1 = write_binary_return(ctx.cursor, &self.first, &self.retained_first)?;
        let w2 = write_binary_return(ctx.cursor, &self.second, &self.retained_second)?;
        let tuple = ctx.cursor.alloc_tuple_from_slice(&[w1, w2])?;
        Ok(NativeYoungCursorOutcome::Return {
            word: tuple,
            extra_reductions: 0,
        })
    }

    fn into_fallback(mut self: Box<Self>) -> NativeYoungCursorFallback {
        match PreparedTermBuildPlan::build(0, |builder, _| {
            let first =
                build_binary_return(builder, self.first.take(), self.retained_first.take())?;
            let second =
                build_binary_return(builder, self.second.take(), self.retained_second.take())?;
            let pair = builder.tuple(&[first, second])?;
            builder.select_result(pair)
        }) {
            Ok(plan) => NativeYoungCursorFallback::Build(plan),
            Err(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ) => NativeYoungCursorFallback::Exception(ExceptionSpec::SystemLimit),
            Err(_) => NativeYoungCursorFallback::Exception(ExceptionSpec::RustPanic),
        }
    }
}

/// Erased implementation seam for unpublished return and exception terminals.
///
/// Implementations stage into owner-minted private holders. Publication occurs
/// only after panic isolation and outcome validation complete. An `Err` from
/// either allocation-bearing method must leave the holder unchanged, so the
/// caller can install the mapped exception as the only terminal.
#[doc(hidden)]
pub trait NativeCallBackend {
    /// Original invocation allowance before callback-owned work is charged.
    fn reductions_remaining(&self) -> u32 {
        0
    }

    /// Stage aligned ETF bytes for the existing post-read cursor installer.
    /// A declined backend leaves the terminal available for the yielding route.
    fn install_return_etf_decode(
        &mut self,
        _input: dreamvm_term::RegionSetBinaryInput,
        _options: dreamvm_error::YieldingEtfDecodeOptions,
        _has_options: bool,
    ) -> bool {
        false
    }

    /// Whether this backend supports post-read `YoungCursor` construction.
    fn supports_young_cursor(&self) -> bool {
        false
    }

    /// Stage a post-read `YoungCursor` writer after the `BifArgs` read loan closes.
    /// A declined backend leaves the terminal untouched.
    fn install_return_young_cursor(&mut self, _writer: Box<dyn NativeYoungCursorWriter>) -> bool {
        false
    }

    /// The original scheduler's loan-free socket registry producer.
    #[doc(hidden)]
    fn socket_registry_sender(&mut self) -> Option<&mut dyn NativeSocketRegistrySender> {
        None
    }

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
    /// Recognize the borrowed current caller without retaining its identity.
    ///
    /// Acceptance stages a current-process recipe whose destination revalidates
    /// the same canonical PID under its actual heap. Decline changes nothing.
    fn install_return_current_pid(&mut self, _value: &Pid) -> bool {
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
    /// Borrow the current scheduler's source-free socket registry producer.
    #[doc(hidden)]
    pub fn socket_registry_sender(&mut self) -> Option<&mut dyn NativeSocketRegistrySender> {
        self.backend.socket_registry_sender()
    }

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

    /// Remaining caller allowance available to a bounded synchronous producer.
    #[doc(hidden)]
    pub fn reductions_remaining(&self) -> u32 {
        self.backend
            .reductions_remaining()
            .saturating_sub(self.extra_reductions)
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

    /// Install a borrowed canonical process identity as the result.
    ///
    /// The current process may recognize its own identity without cloning it.
    /// Other identities and backends retain the ordinary semantic build path.
    /// The borrowed reference is never retained in a terminal or build plan.
    ///
    /// # Errors
    /// Returns the same brand, build and terminal rejections as [`Self::return_pid`].
    pub fn return_pid_ref(
        &mut self,
        args: BifArgs<'call>,
        value: &Pid,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if self.backend.install_return_current_pid(value) {
            self.terminal_installed = true;
            return Ok(NativeOutcome::Return(InstalledReturn {
                _brand: PhantomData,
            }));
        }
        self.return_pid(args, value.clone())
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
        std::thread_local! {
            static BOOL_ATOMS: (Atom, Atom) = (Atom::known("false"), Atom::known("true"));
        }
        let atom = BOOL_ATOMS.with(|(f, t)| if value { t.clone() } else { f.clone() });
        self.return_atom(args, atom)
    }

    /// Install one signed small integer as the synchronous result.
    ///
    /// A value in the canonical [`dreamvm_term::fixnum`] range uses the optional
    /// owner-local immediate terminal. Decline or an out-of-range value takes the
    /// ordinary build path, where a value beyond the fixnum range becomes a
    /// canonical bignum.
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
            let value = builder.signed_integer(value)?;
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

    /// Stage a fitting decoder attempt after the original argument read ends.
    /// The runtime uses the same measured writer as its yielding destination;
    /// capacity or unsupported input can still select that original route.
    /// # Errors
    /// Rejects a foreign call brand or an already installed terminal.
    #[doc(hidden)]
    pub fn try_return_etf_decode(
        &mut self,
        args: BifArgs<'call>,
        input: dreamvm_term::RegionSetBinaryInput,
        options: dreamvm_error::YieldingEtfDecodeOptions,
        has_options: bool,
    ) -> Result<Option<NativeOutcome<'call>>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if !self
            .backend
            .install_return_etf_decode(input, options, has_options)
        {
            return Ok(None);
        }
        self.terminal_installed = true;
        Ok(Some(NativeOutcome::Return(InstalledReturn {
            _brand: PhantomData,
        })))
    }

    /// Whether this call's backend supports post-read `YoungCursor` writers.
    #[doc(hidden)]
    #[must_use]
    pub fn supports_young_cursor(&self) -> bool {
        self.backend.supports_young_cursor()
    }

    /// Stage a post-read `YoungCursor` writer if the backend supports it.
    ///
    /// Returns `Ok(None)` without invoking `make_writer` or mutating state
    /// when the backend declines `YoungCursor` (e.g., standalone mock tests).
    ///
    /// # Errors
    /// Rejects a foreign call brand or an already installed terminal.
    #[doc(hidden)]
    pub fn try_return_young_cursor(
        &mut self,
        args: BifArgs<'call>,
        make_writer: impl FnOnce() -> Box<dyn NativeYoungCursorWriter>,
    ) -> Result<Option<NativeOutcome<'call>>, NativeCallInstallRejection> {
        self.begin_terminal()?;
        if !core::ptr::eq(self.brand, args.scope.brand) {
            return Err(NativeCallInstallRejection::ForeignCall);
        }
        if !self.backend.supports_young_cursor() {
            return Ok(None);
        }
        let writer = make_writer();
        if !self.backend.install_return_young_cursor(writer) {
            return Ok(None);
        }
        self.terminal_installed = true;
        Ok(Some(NativeOutcome::Return(InstalledReturn {
            _brand: PhantomData,
        })))
    }

    /// Build and install one finite `f64` as the synchronous result, using
    /// `YoungCursor` directly when supported.
    ///
    /// # Errors
    /// Returns the same brand, build, terminal-latch, and backend rejection as
    /// [`Self::return_built`].
    #[doc(hidden)]
    pub fn return_float(
        &mut self,
        args: BifArgs<'call>,
        value: f64,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        if self.backend.supports_young_cursor()
            && let Some(outcome) =
                self.try_return_young_cursor(args, || Box::new(FloatYoungCursorWriter { value }))?
        {
            return Ok(outcome);
        }
        self.return_built(args, &[], move |builder| {
            let value = builder.float(value)?;
            builder.select(value)
        })
    }

    /// Build and install a stack-sized `BigInt` (`<= 8` `u64` limbs) via
    /// `YoungCursor` when supported, falling back to `return_built`.
    ///
    /// # Errors
    /// Returns the same brand, build, terminal-latch, and backend rejection as
    /// [`Self::return_built`].
    #[doc(hidden)]
    pub fn return_integer_stack(
        &mut self,
        args: BifArgs<'call>,
        negative: bool,
        len: u8,
        limbs: [u64; 8],
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        if self.backend.supports_young_cursor()
            && let Some(outcome) = self.try_return_young_cursor(args, || {
                Box::new(StackBigIntYoungCursorWriter {
                    negative,
                    len,
                    limbs,
                })
            })?
        {
            return Ok(outcome);
        }
        let slice_len = usize::from(len);
        self.return_built(args, &[], move |builder| {
            let value = builder
                .inner
                .integer_from_magnitude(negative, &limbs[..slice_len])?;
            builder.select(NativeBuilt { inner: value })
        })
    }

    /// Build and install an owned `Vec<u64>` magnitude integer via `YoungCursor`
    /// when supported, falling back to `return_built`.
    ///
    /// # Errors
    /// Returns the same brand, build, terminal-latch, and backend rejection as
    /// [`Self::return_built`].
    #[doc(hidden)]
    pub fn return_integer_owned(
        &mut self,
        args: BifArgs<'call>,
        negative: bool,
        limbs: Vec<u64>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        if self.backend.supports_young_cursor() {
            let mut limbs_opt = Some(limbs);
            if let Some(outcome) = self.try_return_young_cursor(args, || {
                Box::new(OwnedBigIntYoungCursorWriter {
                    negative,
                    limbs: limbs_opt.take().expect("invoked once"),
                })
            })? {
                return Ok(outcome);
            }
            if let Some(limbs) = limbs_opt {
                return self.return_built(args, &[], move |builder| {
                    let value = builder.inner.integer_from_magnitude(negative, &limbs)?;
                    builder.select(NativeBuilt { inner: value })
                });
            }
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.return_built(args, &[], move |builder| {
            let value = builder.inner.integer_from_magnitude(negative, &limbs)?;
            builder.select(NativeBuilt { inner: value })
        })
    }

    /// Install a binary through 64 bytes without allocating a payload vector
    /// on a fitting young-cursor return. Refused capacity keeps ordinary build
    /// fallback and call-brand validation.
    /// # Errors
    /// Returns the same installation errors as [`Self::return_built`], or a
    /// capacity rejection when the input exceeds the inline binary limit.
    #[doc(hidden)]
    pub fn return_inline_binary(
        &mut self,
        args: BifArgs<'call>,
        bytes: &[u8],
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        if bytes.len() > 64 {
            return Err(NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Capacity,
            ));
        }
        if self.backend.supports_young_cursor()
            && let Some(outcome) = self.try_return_young_cursor(args, || {
                let mut storage = [0; 64];
                storage[..bytes.len()].copy_from_slice(bytes);
                Box::new(InlineBinaryYoungCursorWriter {
                    bytes: storage,
                    len: bytes.len(),
                })
            })?
        {
            return Ok(outcome);
        }
        self.return_built(args, &[], |builder| {
            let value = builder.binary(bytes.to_vec())?;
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
        if self.backend.supports_young_cursor() {
            let mut bytes_opt = Some(bytes);
            if let Some(outcome) = self.try_return_young_cursor(args, || {
                Box::new(OwnedBinaryYoungCursorWriter {
                    bytes: bytes_opt.take(),
                    retained: None,
                })
            })? {
                return Ok(outcome);
            }
            if let Some(bytes) = bytes_opt {
                return self.return_built(args, &[], move |builder| {
                    let value = builder.binary(bytes)?;
                    builder.select(value)
                });
            }
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.return_built(args, &[], move |builder| {
            let value = builder.binary(bytes)?;
            builder.select(value)
        })
    }

    /// Build and install a 2-tuple of whole-byte binaries `{First, Second}` as
    /// the synchronous result, using `YoungCursor` directly when supported.
    ///
    /// # Errors
    ///
    /// Returns the same brand, build, terminal-latch, and backend rejection as
    /// [`Self::return_built`].
    #[doc(hidden)]
    pub fn return_binary_pair(
        &mut self,
        args: BifArgs<'call>,
        first: Vec<u8>,
        second: Vec<u8>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        if self.backend.supports_young_cursor() {
            let mut pair_opt = Some((first, second));
            if let Some(outcome) = self.try_return_young_cursor(args, || {
                let (first, second) = pair_opt.take().expect("invoked once");
                Box::new(OwnedBinaryPairYoungCursorWriter {
                    first: Some(first),
                    second: Some(second),
                    retained_first: None,
                    retained_second: None,
                })
            })? {
                return Ok(outcome);
            }
            if let Some((first, second)) = pair_opt {
                return self.return_built(args, &[], move |builder| {
                    let first = builder.binary(first)?;
                    let second = builder.binary(second)?;
                    let pair = builder.tuple(&[first, second])?;
                    builder.select(pair)
                });
            }
            return Err(NativeCallInstallRejection::BackendInvariant);
        }
        self.return_built(args, &[], move |builder| {
            let first = builder.binary(first)?;
            let second = builder.binary(second)?;
            let pair = builder.tuple(&[first, second])?;
            builder.select(pair)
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
            ExceptionSpec::Badmap
                | ExceptionSpec::Badrecord
                | ExceptionSpec::Badfield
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

    /// Install one value-carrying resident exception as the synchronous
    /// terminal: brand-check, pin the value, stage, latch.
    fn raise_pinned(
        &mut self,
        exception: ExceptionSpec,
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
        if !self.backend.install_exception(exception, Some(value)) {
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
        self.raise_pinned(ExceptionSpec::Badmap, value)
    }

    /// Install `error:{badrecord, Culprit}` for one lexical record or name value.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign value, duplicate
    /// terminal, allocation exhaustion, or private backend invariant failure.
    pub fn raise_badrecord(
        &mut self,
        value: TermRef<'_>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        self.raise_pinned(ExceptionSpec::Badrecord, value)
    }

    /// Install `error:{badfield, {{Module, Name}, Field}}` for one offending field.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallInstallRejection`] for a foreign value, duplicate
    /// terminal, allocation exhaustion, or private backend invariant failure.
    pub fn raise_badfield(
        &mut self,
        module: Atom,
        name: Atom,
        field: TermRef<'_>,
    ) -> Result<NativeOutcome<'call>, NativeCallInstallRejection> {
        set_pending_badfield_record((module, name));
        self.raise_pinned(ExceptionSpec::Badfield, field)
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
        self.raise_pinned(ExceptionSpec::SocketInvalidHow, value)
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
        self.raise_pinned(ExceptionSpec::SocketInvalidData, value)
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
        self.raise_pinned(ExceptionSpec::PgNotLocal, value)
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
    include!("selected_tests.rs");

    #[derive(Default)]
    struct CursorCall {
        writer: Option<Box<dyn NativeYoungCursorWriter>>,
    }

    impl NativeCallBackend for CursorCall {
        fn retain_pin(
            &mut self,
            _: RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }
        fn install_return_term(&mut self, _: RegionSetPinnedTerm) -> bool {
            false
        }
        fn install_return_argument(&mut self, _: usize) -> bool {
            false
        }
        fn install_return_build(
            &mut self,
            _: &[usize],
            _: Vec<usize>,
            _: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }
        fn install_exception(&mut self, _: ExceptionSpec, _: Option<RegionSetPinnedTerm>) -> bool {
            false
        }
        fn supports_young_cursor(&self) -> bool {
            self.writer.is_none()
        }
        fn install_return_young_cursor(
            &mut self,
            writer: Box<dyn NativeYoungCursorWriter>,
        ) -> bool {
            self.writer = Some(writer);
            true
        }
    }

    #[test]
    fn young_cursor_binary_returns_preserve_buffers_after_out_of_space() {
        use dreamvm_term::{
            RegionSetOwner, RegionSetSegmentState, VmIdentityDomain, VmIdentityRuntimeOwner,
        };
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        for lengths in [
            vec![0],
            vec![32],
            vec![64],
            vec![65],
            vec![64, 64],
            vec![65, 65],
            vec![64, 65],
            vec![65, 64],
        ] {
            for refusal in 0..5 {
                let mut backend = CursorCall::default();
                let expected: Vec<Vec<u8>> = lengths
                    .iter()
                    .enumerate()
                    .map(|(i, &len)| vec![i as u8 + 17; len])
                    .collect();
                let buffers = expected.clone();
                let pointers: Vec<_> = buffers.iter().map(|bytes| bytes.as_ptr()).collect();
                {
                    let brand = NativeCallBrand::new();
                    let scope = TermScope::from_backend(&brand, &EmptyArgs);
                    let args = BifArgs::from_scope(scope);
                    let mut call = NativeCall::from_backend(&brand, &mut backend);
                    let mut buffers = buffers.into_iter();
                    let first = buffers.next().unwrap();
                    if let Some(second) = buffers.next() {
                        call.return_binary_pair(args, first, second).unwrap();
                    } else if first.len() == 32 {
                        call.return_inline_binary(args, &first).unwrap();
                    } else {
                        call.return_binary(args, first).unwrap();
                    }
                }
                let mut writer = backend.writer.take().unwrap();
                let mut owner = RegionSetOwner::new_with_capacity(&lease, 4096, 64).unwrap();
                let nil = owner.nil_word();
                let empty_tuple = owner.empty_tuple_word();
                let mut state = RegionSetSegmentState::default();
                let mut segment = owner.open_segment(&mut state);
                let mut cursor = segment.open_young_cursor().unwrap().unwrap();
                let mut available = 0;
                while cursor.alloc_cons(nil, nil).is_ok() {
                    available += 2;
                }
                drop(cursor);
                let mut cursor = segment.open_young_cursor().unwrap().unwrap();
                if matches!(refusal, 1 | 2) {
                    // Leave enough room for both binary payloads, but refuse
                    // the final pair tuple after those allocations succeed.
                    let leave = if refusal == 1 {
                        writer.capacity_hint().0.saturating_sub(2)
                    } else {
                        writer.capacity_hint().0.saturating_sub(1).min(7)
                    };
                    for _ in 0..(available - leave).div_ceil(2) {
                        cursor.alloc_cons(nil, nil).unwrap();
                    }
                }
                if refusal >= 3 {
                    let mut cold_count = 0;
                    while cursor.alloc_heap_binary(&[0; 65]).is_ok() {
                        cold_count += 1;
                    }
                    drop(cursor);
                    cursor = segment.open_young_cursor().unwrap().unwrap();
                    let leave = usize::from(refusal == 4);
                    for _ in 0..cold_count - leave {
                        cursor.alloc_heap_binary(&[0; 65]).unwrap();
                    }
                }
                let needs_cold = writer.capacity_hint().1;
                let exhaust = matches!(refusal, 1 | 2)
                    || (refusal == 3 && needs_cold > 0)
                    || (refusal == 4 && needs_cold > 1);
                let mut intern = |_: &str| -> Result<
                    dreamvm_term::AtomIndex,
                    RegionSetTermBuildRejection,
                > { unreachable!() };
                let outcome = writer.write(&mut NativeYoungCursorContext {
                    cursor: &mut cursor,
                    args: &[],
                    nil,
                    empty_tuple,
                    intern_atom: &mut intern,
                });
                let word = if exhaust {
                    assert!(matches!(
                        outcome,
                        Err(dreamvm_term::YoungAllocError::OutOfSpace { .. })
                    ));
                    drop(cursor);
                    let NativeYoungCursorFallback::Build(plan) = writer.into_fallback() else {
                        panic!("a capacity miss retains both original byte buffers");
                    };
                    let prepared = plan
                        .prepare_same_vm_process_term_build(
                            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                                unreachable!()
                            },
                            dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                                0,
                                Box::new([]),
                            )
                            .unwrap(),
                        )
                        .unwrap();
                    owner
                        .install_prepared_term_build(
                            &lease,
                            Box::new([]),
                            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                            prepared,
                        )
                        .unwrap()
                        .exported_root
                } else {
                    let NativeYoungCursorOutcome::Return { word, .. } = outcome.unwrap() else {
                        panic!("fitting result")
                    };
                    cursor.commit().unwrap();
                    word
                };
                for (index, bytes) in expected.iter().enumerate() {
                    let mut binary = word;
                    if expected.len() == 2 {
                        assert!(
                            owner
                                .project_owner_tuple_element_into(word, index, &mut binary)
                                .unwrap()
                        );
                    }
                    owner
                        .with_term_ref(&lease, binary, |value| {
                            value
                                .with_binary_bytes(|actual| {
                                    assert_eq!(actual, bytes);
                                    if bytes.len() > 64 {
                                        assert_eq!(actual.as_ptr(), pointers[index]);
                                    }
                                })
                                .unwrap()
                                .unwrap();
                        })
                        .unwrap();
                }
            }
        }
    }
}
