//! `counters:` module BIFs.
//!
//! Phoenix LiveView's HEEx engine calls `counters:new/2`, `counters:get/2`,
//! and `counters:add/3` on every template-compile and diff pass
//! (`phoenix_live_view/engine.ex`). Without them no LiveView `render`
//! completes. This module implements the six local `counters` BIF operations.
//!
//! ## OTP semantics
//!
//! `counters` is a fixed-size array of 64-bit signed counters:
//!
//! - Counters are 64-bit signed integers, initialised to zero.
//! - `add` and `sub` wrap around at overflow or underflow (two's-complement
//!   modulo 2^64). `put` accepts only signed 64-bit values and stores the
//!   supplied value exactly.
//! - Indexes are one-based; a counter array of size N holds counters 1..N.
//! - `new(Size, Opts)` returns an opaque `counters_ref()`:
//!   `{atomics, reference()}` or `{write_concurrency, reference()}`.
//!   The valid `Opts` are `[atomics]` (default, also `[]`) or
//!   `[write_concurrency]`. Any other option shape raises `badarg` with
//!   `error_info` cause `badopt`. Options are validated before `Size`.
//! - A nonpositive or noninteger valid-option size raises `badarg`. A positive
//!   size beyond the supported allocation domain raises `system_limit`.
//!
//! ## DREAM representation
//!
//! OTP's two backends (`atomics` and `write_concurrency`) differ only in their
//! concurrency and read-consistency tradeoffs; the value semantics are
//! identical (a counters object is a counters object). DREAM retains base cells
//! in a private `CountersAllocation`. A multi-home `write_concurrency` object
//! also has cache-line-separated home cells, summed by reads. `put/3` adjusts
//! the base against those cells, as in OTP `erl_bif_counters.c`. The opaque tuple
//! contains a canonical VM-minted magic reference whose payload retains that
//! allocation; its physical descriptor is not part of the public contract.
//!
//! The return value therefore follows OTP's local tag and reference contract:
//! `{atomics, Ref}` or `{write_concurrency, Ref}`. Erlang code can
//! pattern-match the tag and pass the ref between local processes. Direct ETF
//! encoding saves a weak, VM-local recovery association. Decoding while the
//! allocation remains live recovers equal identity and the same mutable state;
//! after it dies, the bytes decode as an ordinary reference which counters
//! operations reject with `badarg`. The selected runtime has the same codec
//! recipe, although its BEAM `term_to_binary` and `binary_to_term` BIF routes
//! are not yet available.
//!
//! Atomic cells prevent lost updates when the opaque counter reference is
//! shared by processes running on different physical schedulers or by host
//! threads. No `unsafe` here; the crate is
//! `unsafe_code = "deny"` and opens that only for the two audited FFI modules
//! (`zlib_deflate_ffi` and `wcwidth_ffi`), neither of which is this one.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetIntegerSignMagnitude, TermRef,
};
use dreamvm_term::{LocalRefIdentityKey, MagicPayload, MagicReferenceRecovery, Ref};
use erly_symbols::Atom;

// Reuse the immutable fixed return identity instead of allocating its name
// for every mutation. This contains no VM or counter resource state.
fn ok_atom_ref() -> &'static Atom {
    static OK: OnceLock<Atom> = OnceLock::new();
    OK.get_or_init(|| Atom::known("ok"))
}

#[cfg(feature = "test-observability")]
thread_local! {
    static SELECTED_COUNTERS_TEST_OBSERVATION: std::cell::RefCell<([u64; 6], [u64; 6], u64, u64)> =
        const { std::cell::RefCell::new(([0; 6], [0; 6], 0, 0)) };
}

#[cfg(feature = "test-observability")]
fn selected_test_row(function: &str, arity: u32) -> Option<usize> {
    match (function, arity) {
        ("new", 2) => Some(0),
        ("get", 2) => Some(1),
        ("add", 3) => Some(2),
        ("sub", 3) => Some(3),
        ("put", 3) => Some(4),
        ("info", 1) => Some(5),
        _ => None,
    }
}

#[cfg(feature = "test-observability")]
pub(crate) fn record_selected_counters_cost(module: &str, function: &str, arity: u32) {
    if module != "counters" {
        return;
    }
    if let Some(row) = selected_test_row(function, arity) {
        SELECTED_COUNTERS_TEST_OBSERVATION.with(|observation| {
            observation.borrow_mut().0[row] += 1;
        });
    }
}

#[cfg(feature = "test-observability")]
fn record_selected_counters_body(row: usize) {
    SELECTED_COUNTERS_TEST_OBSERVATION.with(|observation| {
        observation.borrow_mut().1[row] += 1;
    });
}

#[cfg(feature = "test-observability")]
fn record_selected_counters_construction() {
    SELECTED_COUNTERS_TEST_OBSERVATION.with(|observation| {
        observation.borrow_mut().2 += 1;
    });
}

#[cfg(feature = "test-observability")]
fn record_selected_counters_retirement() {
    SELECTED_COUNTERS_TEST_OBSERVATION.with(|observation| {
        observation.borrow_mut().3 += 1;
    });
}

/// Take selected counters cost, body, allocation-construction, and retirement
/// counts.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn test_take_selected_counters_observation() -> ([u64; 6], [u64; 6], u64, u64) {
    SELECTED_COUNTERS_TEST_OBSERVATION
        .with(|observation| std::mem::take(&mut *observation.borrow_mut()))
}

/// Exercise exact fixed-`ok` admission against every selected counters mutator.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn test_selected_fixed_ok_mutation_admission() {
    selected_test_support::fixed_ok_admission_precedes_every_selected_counter_mutation();
}

// ---------------------------------------------------------------------------
// CountersAllocation: the backing array retained by one canonical magic ref.
// ---------------------------------------------------------------------------

/// A fixed-size array of 64-bit signed counters.
///
/// There is no explicit-close path: counters are plain memory, automatically
/// reclaimed when the last payload-bearing reference is dropped (OTP:
/// "automatically garbage collected when they are no longer referenced").
struct CountersAllocation {
    /// Exact canonical reference shell exposed to BEAM code.
    reference: Ref,
    /// Recovery owner retained until this allocation's final drop.
    recovery: Arc<CountersMagicReferenceDomain>,
    /// Backend selected by `new/2`, retained to reject forged tag swaps.
    backend: Backend,
    /// Pinned OTP magic binary size, captured at allocation.
    orig_size_bytes: usize,
    /// One atomic per logical counter. `cells.len()` is the array size.
    cells: Vec<AtomicI64>,
    stripes: Vec<CounterStripe>,
    homes: usize,
}

#[repr(align(64))]
struct CounterStripe(AtomicI64);

/// Lifetime brand for one nonescaping prepared counters-add invocation.
///
/// Values are created only by [`with_prepared_counters_add_scope`]. The
/// higher-ranked callback prevents a prepared capability from being returned
/// or stored beyond that invocation.
#[doc(hidden)]
pub struct PreparedCountersAddScope<'scope> {
    _scope: std::marker::PhantomData<fn(&'scope mut ()) -> &'scope mut ()>,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Run `callback` inside one generative counters-add scope.
///
/// The scope brand is invariant and cannot escape through `R`. The interpreter
/// uses it to keep the prepared capability inside the same borrowed loop
/// invocation that holds the canonical reference roots.
#[doc(hidden)]
pub fn with_prepared_counters_add_scope<R>(
    callback: impl for<'scope> FnOnce(PreparedCountersAddScope<'scope>) -> R,
) -> R {
    callback(PreparedCountersAddScope {
        _scope: std::marker::PhantomData,
        _thread_bound: std::marker::PhantomData,
    })
}

/// Result of one exact selected `counters:add/3` prepared call.
#[doc(hidden)]
pub enum PreparedCountersAddAttempt<'call> {
    /// Preparation declined before any return or resource effect was staged.
    Declined,
    /// The ordinary fixed result was staged and one atomic update completed.
    Applied(NativeOutcome<'call>),
    /// Result staging failed before this call's atomic update.
    StagedFailure(NativeOutcome<'call>),
}

/// Invocation-local capability for one selected `counters:add/3` target.
///
/// The token owns the allocation descriptor and checked scalar operands. It
/// does not own a BEAM term or root, so callers must keep the original
/// reference rooted and retire this token before its last canonical root is
/// lost. Its invariant lifetime is bound to the generative invocation scope;
/// it is deliberately thread-bound and non-cloneable.
#[doc(hidden)]
pub struct PreparedCountersAddEffect<'scope> {
    allocation: Arc<CountersAllocation>,
    backend: Backend,
    index: usize,
    delta: i64,
    stripe: Option<usize>,
    _scope: std::marker::PhantomData<&'scope PreparedCountersAddScope<'scope>>,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl PreparedCountersAddEffect<'_> {
    #[inline]
    fn apply_one(&self) {
        self.allocation
            .add_at(self.index, self.delta, self.backend, self.stripe);
    }

    #[doc(hidden)]
    #[inline]
    pub fn apply_retained(&self) {
        #[cfg(feature = "test-observability")]
        record_selected_counters_body(2);
        self.apply_one();
    }
}

impl Drop for CountersAllocation {
    fn drop(&mut self) {
        self.recovery
            .remove_magic_reference(&self.reference, self.allocation_key());
        #[cfg(feature = "test-observability")]
        record_selected_counters_retirement();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CountersAllocationKey(usize);

// OTP 29's erl_bif_counters.c::erts_internal_counters_new_1 computes the
// CountersRef size and guard; erl_binary.h::erts_create_magic_binary_x adds
// the magic prefix. Release geometry has 64-byte cache lines, eight atomics
// per line, a 24-byte magic prefix and an 8-byte CountersRef header.
fn counters_orig_size(size: usize, backend: Backend, schedulers: usize) -> Option<usize> {
    if backend == Backend::Atomics {
        return crate::erts_internal::atomics_orig_size(size);
    }
    let atomics_per_counter = schedulers.checked_add(1)?;
    let guard = 8_usize.checked_mul(2)?.checked_mul(atomics_per_counter)?;
    if size > usize::MAX / guard {
        return None;
    }
    let lines = size.checked_add(7)? / 8;
    lines
        .checked_mul(atomics_per_counter)?
        .checked_mul(64)?
        .checked_add(32)
}

impl CountersAllocation {
    /// Allocate a zero-initialised counters array of `size` cells.
    fn try_new(
        recovery: Arc<CountersMagicReferenceDomain>,
        size: usize,
        backend: Backend,
        schedulers: usize,
    ) -> Result<Arc<Self>, ()> {
        let orig_size_bytes = counters_orig_size(size, backend, schedulers).ok_or(())?;
        let mut cells = Vec::new();
        cells.try_reserve_exact(size).map_err(|_| ())?;
        cells.resize_with(size, || AtomicI64::new(0));
        let homes = if backend == Backend::WriteConcurrency && schedulers > 1 {
            schedulers
        } else {
            0
        };
        let mut stripes = Vec::new();
        let stripe_count = size.saturating_mul(homes);
        stripes.try_reserve_exact(stripe_count).map_err(|_| ())?;
        stripes.resize_with(stripe_count, || CounterStripe(AtomicI64::new(0)));
        let reference = recovery
            .identity_domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(
                dreamvm_term::next_ref_counter(),
            ))
            .expect("a running counters registry retains an active VM identity");
        Ok(Arc::new(Self {
            reference,
            recovery,
            backend,
            orig_size_bytes,
            cells,
            stripes,
            homes,
        }))
    }

    fn allocation_key(&self) -> CountersAllocationKey {
        CountersAllocationKey(self as *const Self as usize)
    }

    fn magic_payload(self: &Arc<Self>) -> MagicPayload {
        MagicPayload::with_save_hook_and_orig_size(
            Arc::clone(self),
            save_counters_magic_reference,
            self.orig_size_bytes,
        )
    }
}

struct CountersMagicReferenceEntry {
    allocation: Weak<CountersAllocation>,
    allocation_key: CountersAllocationKey,
}

/// Per-VM weak recovery authority for serialized counters references.
pub(crate) struct CountersMagicReferenceDomain {
    identity_domain: dreamvm_term::VmIdentityDomain,
    entries: Mutex<HashMap<LocalRefIdentityKey, CountersMagicReferenceEntry>>,
}

impl CountersMagicReferenceDomain {
    pub(crate) fn new(identity_domain: dreamvm_term::VmIdentityDomain) -> Arc<Self> {
        let domain = Arc::new(Self {
            identity_domain: identity_domain.clone(),
            entries: Mutex::new(HashMap::new()),
        });
        let recovery: Arc<dyn MagicReferenceRecovery> = domain.clone();
        identity_domain.bind_magic_reference_recovery(Arc::downgrade(&recovery));
        domain
    }

    fn try_new(
        self: &Arc<Self>,
        size: usize,
        backend: Backend,
        schedulers: usize,
    ) -> Result<Arc<CountersAllocation>, ()> {
        CountersAllocation::try_new(Arc::clone(self), size, backend, schedulers)
    }

    fn save_magic_reference(
        &self,
        allocation: &Arc<CountersAllocation>,
        reference: &Ref,
    ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
        let Some(key) = reference.exact_local_identity_key() else {
            return Err(dreamvm_term::MagicReferenceSaveError::IdentityMismatch);
        };
        if allocation.reference.exact_local_identity_key().as_ref() != Some(&key) {
            return Err(dreamvm_term::MagicReferenceSaveError::IdentityMismatch);
        }

        let allocation_key = CountersAllocationKey(Arc::as_ptr(allocation) as usize);
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = entries.get(&key)
            && let Some(existing_allocation) = existing.allocation.upgrade()
        {
            if Arc::ptr_eq(&existing_allocation, allocation) {
                return Ok(());
            }
            return Err(dreamvm_term::MagicReferenceSaveError::IdentityCollision);
        }
        entries.insert(
            key,
            CountersMagicReferenceEntry {
                allocation: Arc::downgrade(allocation),
                allocation_key,
            },
        );
        Ok(())
    }

    fn remove_magic_reference(&self, reference: &Ref, allocation_key: CountersAllocationKey) {
        let Some(key) = reference.exact_local_identity_key() else {
            return;
        };
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries
            .get(&key)
            .is_some_and(|entry| entry.allocation_key == allocation_key)
        {
            entries.remove(&key);
        }
    }
}

impl MagicReferenceRecovery for CountersMagicReferenceDomain {
    fn recover_magic_reference(&self, reference: &Ref) -> Option<MagicPayload> {
        let key = reference.exact_local_identity_key()?;
        let allocation = {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let allocation = entries.get(&key)?.allocation.upgrade();
            if allocation.is_none() {
                entries.remove(&key);
            }
            allocation
        }?;
        Some(allocation.magic_payload())
    }
}

fn save_counters_magic_reference(
    opaque: &Arc<dyn Any + Send + Sync>,
    reference: &Ref,
) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
    let allocation = Arc::clone(opaque)
        .downcast::<CountersAllocation>()
        .expect("a counters magic payload retains its exact allocation");
    allocation
        .recovery
        .save_magic_reference(&allocation, reference)
}

// ---------------------------------------------------------------------------
// Argument extraction
// ---------------------------------------------------------------------------

/// The two OTP counters backends. They share value semantics, but retain
/// distinct opaque resource identities and `info/1` map shapes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Atomics,
    WriteConcurrency,
}

impl Backend {
    fn tag(self) -> &'static str {
        match self {
            Self::Atomics => "atomics",
            Self::WriteConcurrency => "write_concurrency",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "atomics" => Some(Self::Atomics),
            "write_concurrency" => Some(Self::WriteConcurrency),
            _ => None,
        }
    }

    fn ordering(self) -> Ordering {
        match self {
            Self::Atomics => Ordering::SeqCst,
            Self::WriteConcurrency => Ordering::Relaxed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntegerSignMagnitude {
    Nonnegative(u64),
    Negative(u64),
    PositiveOverflow,
    NegativeOverflow,
    Float,
    NotInteger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArgumentRejection {
    Badarg,

    Badarith,

    BadOption,
    SystemLimit,

    Invariant,
}

fn size_arg(value: IntegerSignMagnitude) -> Result<usize, ArgumentRejection> {
    match value {
        IntegerSignMagnitude::Nonnegative(0)
        | IntegerSignMagnitude::Negative(_)
        | IntegerSignMagnitude::NegativeOverflow
        | IntegerSignMagnitude::Float
        | IntegerSignMagnitude::NotInteger => Err(ArgumentRejection::Badarg),
        IntegerSignMagnitude::Nonnegative(value) => {
            usize::try_from(value).map_err(|_| ArgumentRejection::SystemLimit)
        }
        IntegerSignMagnitude::PositiveOverflow => Err(ArgumentRejection::SystemLimit),
    }
}

fn cell_index_arg(value: IntegerSignMagnitude, len: usize) -> Result<usize, ArgumentRejection> {
    let IntegerSignMagnitude::Nonnegative(value) = value else {
        return Err(ArgumentRejection::Badarg);
    };
    let value = usize::try_from(value).map_err(|_| ArgumentRejection::Badarg)?;
    let index = value.checked_sub(1).ok_or(ArgumentRejection::Badarg)?;
    (index < len)
        .then_some(index)
        .ok_or(ArgumentRejection::Badarg)
}

fn increment_arg(value: IntegerSignMagnitude) -> Result<i64, ArgumentRejection> {
    match value {
        IntegerSignMagnitude::Nonnegative(value) => Ok(value as i64),
        IntegerSignMagnitude::Negative(value) if value <= (1_u64 << 63) => {
            Ok(value.wrapping_neg() as i64)
        }
        IntegerSignMagnitude::Negative(_)
        | IntegerSignMagnitude::PositiveOverflow
        | IntegerSignMagnitude::NegativeOverflow
        | IntegerSignMagnitude::Float
        | IntegerSignMagnitude::NotInteger => Err(ArgumentRejection::Badarg),
    }
}

fn decrement_arg(value: IntegerSignMagnitude) -> Result<i64, ArgumentRejection> {
    match value {
        IntegerSignMagnitude::Nonnegative(value) if value <= (1_u64 << 63) => {
            Ok(value.wrapping_neg() as i64)
        }
        IntegerSignMagnitude::Negative(value) => Ok(value as i64),
        IntegerSignMagnitude::Nonnegative(_)
        | IntegerSignMagnitude::PositiveOverflow
        | IntegerSignMagnitude::NegativeOverflow
        | IntegerSignMagnitude::Float
        | IntegerSignMagnitude::NotInteger => Err(ArgumentRejection::Badarg),
    }
}

fn put_arg(value: IntegerSignMagnitude) -> Result<i64, ArgumentRejection> {
    match value {
        IntegerSignMagnitude::Nonnegative(value) if value <= i64::MAX as u64 => Ok(value as i64),
        IntegerSignMagnitude::Negative(value) if value <= (1_u64 << 63) => {
            Ok(value.wrapping_neg() as i64)
        }
        IntegerSignMagnitude::Nonnegative(_)
        | IntegerSignMagnitude::Negative(_)
        | IntegerSignMagnitude::PositiveOverflow
        | IntegerSignMagnitude::NegativeOverflow
        | IntegerSignMagnitude::Float
        | IntegerSignMagnitude::NotInteger => Err(ArgumentRejection::Badarg),
    }
}

fn selected_projection_rejection(
    rejection: dreamvm_term::RegionSetTermProjectionRejection,
) -> ArgumentRejection {
    match rejection {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            ArgumentRejection::SystemLimit
        }
        _ => ArgumentRejection::Invariant,
    }
}

fn selected_access_rejection(rejection: BifArgAccessRejection) -> ArgumentRejection {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => selected_projection_rejection(rejection),
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::BackendInvariant => ArgumentRejection::Invariant,
    }
}

fn selected_integer(
    args: BifArgs<'_>,
    index: usize,
) -> Result<IntegerSignMagnitude, ArgumentRejection> {
    let value = args
        .with_term_ref(index, |value| value.integer_sign_magnitude())
        .map_err(selected_access_rejection)?
        .map_err(selected_projection_rejection)?;
    Ok(match value {
        RegionSetIntegerSignMagnitude::Nonnegative(value) => {
            IntegerSignMagnitude::Nonnegative(value)
        }
        RegionSetIntegerSignMagnitude::Negative(value) => IntegerSignMagnitude::Negative(value),
        RegionSetIntegerSignMagnitude::PositiveOverflow => IntegerSignMagnitude::PositiveOverflow,
        RegionSetIntegerSignMagnitude::NegativeOverflow => IntegerSignMagnitude::NegativeOverflow,
        RegionSetIntegerSignMagnitude::Float => IntegerSignMagnitude::Float,
        RegionSetIntegerSignMagnitude::NotInteger => IntegerSignMagnitude::NotInteger,
    })
}

fn selected_backend(term: TermRef<'_>) -> Result<Backend, ArgumentRejection> {
    let atom = term
        .as_atom()
        .map_err(selected_projection_rejection)?
        .ok_or(ArgumentRejection::Badarg)?;
    Backend::from_name(atom.as_str()).ok_or(ArgumentRejection::Badarg)
}

fn selected_options(args: BifArgs<'_>) -> Result<Backend, ArgumentRejection> {
    args.with_term_ref(1, |options| {
        if options.is_nil() {
            return Ok(Backend::Atomics);
        }
        options
            .with_cons(|head, tail| {
                if !tail.is_nil() {
                    return Err(ArgumentRejection::BadOption);
                }
                selected_backend(head).map_err(|rejection| match rejection {
                    ArgumentRejection::Badarg => ArgumentRejection::BadOption,
                    rejection => rejection,
                })
            })
            .map_err(selected_projection_rejection)?
            .ok_or(ArgumentRejection::BadOption)?
    })
    .map_err(selected_access_rejection)?
}

fn selected_magic_reference<R>(
    term: TermRef<'_>,
    backend: Backend,
    read: impl for<'allocation> FnOnce(&'allocation CountersAllocation) -> Result<R, ArgumentRejection>,
) -> Result<R, ArgumentRejection> {
    term.with_magic_ref(|reference| {
        reference
            .with_downcast::<CountersAllocation, _>(|allocation| {
                if !reference.identity_matches(&allocation.reference)
                    || allocation.backend != backend
                {
                    return Err(ArgumentRejection::Badarg);
                }
                read(allocation)
            })
            .unwrap_or(Err(ArgumentRejection::Badarg))
    })
    .map_err(selected_projection_rejection)?
    .ok_or(ArgumentRejection::Badarg)?
}

fn selected_magic_reference_owner(
    term: TermRef<'_>,
    backend: Backend,
) -> Result<Arc<CountersAllocation>, ArgumentRejection> {
    term.with_magic_ref(|reference| {
        reference
            .downcast_arc::<CountersAllocation>()
            .filter(|allocation| {
                reference.identity_matches(&allocation.reference) && allocation.backend == backend
            })
            .ok_or(ArgumentRejection::Badarg)
    })
    .map_err(selected_projection_rejection)?
    .ok_or(ArgumentRejection::Badarg)?
}

fn with_selected_counters<R>(
    args: BifArgs<'_>,
    read: impl for<'allocation> FnOnce(
        Backend,
        &'allocation CountersAllocation,
    ) -> Result<R, ArgumentRejection>,
) -> Result<R, ArgumentRejection> {
    args.with_term_ref(0, |reference| {
        if reference
            .tuple_arity()
            .map_err(selected_projection_rejection)?
            != Some(2)
        {
            return Err(ArgumentRejection::Badarg);
        }
        let backend = reference
            .with_tuple_element(0, selected_backend)
            .map_err(selected_projection_rejection)?
            .ok_or(ArgumentRejection::Badarg)??;
        reference
            .with_tuple_element(1, |reference| {
                selected_magic_reference(reference, backend, |allocation| read(backend, allocation))
            })
            .map_err(selected_projection_rejection)?
            .ok_or(ArgumentRejection::Badarg)?
    })
    .map_err(selected_access_rejection)?
}

fn selected_counters_add_owner(
    args: BifArgs<'_>,
) -> Result<(Backend, Arc<CountersAllocation>), ArgumentRejection> {
    args.with_term_ref(0, |reference| {
        if reference
            .tuple_arity()
            .map_err(selected_projection_rejection)?
            != Some(2)
        {
            return Err(ArgumentRejection::Badarg);
        }
        let backend = reference
            .with_tuple_element(0, selected_backend)
            .map_err(selected_projection_rejection)?
            .ok_or(ArgumentRejection::Badarg)??;
        let allocation = reference
            .with_tuple_element(1, |reference| {
                selected_magic_reference_owner(reference, backend)
            })
            .map_err(selected_projection_rejection)?
            .ok_or(ArgumentRejection::Badarg)??;
        Ok((backend, allocation))
    })
    .map_err(selected_access_rejection)?
}

/// Prepare the checked resource and scalar operands for a scoped
/// `counters:add/3` effect.
///
/// The caller must already have selected the exact `counters:add/3` BIF after
/// canonical call routing. This function follows the ordinary BIF's argument
/// validation order. `None` means the caller must use ordinary BIF dispatch,
/// which preserves the exact exception and error cause. The returned token
/// retains only the typed counter allocation and scalar operands. It does not
/// root the BEAM reference.
/// Prepare the typed resource and operands for one exact `counters:add/3`
/// selection without staging a result or applying the atomic update.
///
/// The interpreter uses this only after canonical CallExt routing and cost
/// evaluation. `None` preserves the ordinary BIF body as the owner of the
/// argument error and exception path.
#[doc(hidden)]
pub fn prepare_counters_add_effect_for_scope<'scope>(
    _scope: &PreparedCountersAddScope<'scope>,
    args: BifArgs<'_>,
) -> Option<PreparedCountersAddEffect<'scope>> {
    let index = selected_integer(args, 1).ok()?;
    let delta = selected_integer(args, 2)
        .ok()
        .and_then(|value| increment_arg(value).ok())?;
    let (backend, allocation) = selected_counters_add_owner(args).ok()?;
    let index = cell_index_arg(index, allocation.cells.len()).ok()?;
    Some(PreparedCountersAddEffect {
        stripe: allocation.stripe_index(index),
        allocation,
        backend,
        index,
        delta,
        _scope: std::marker::PhantomData,
        _thread_bound: std::marker::PhantomData,
    })
}

/// Stage the ordinary fixed result and apply one exact selected
/// `counters:add/3` effect through the invocation-local capability.
///
/// The call route has already selected the registered BIF. A fresh capability
/// follows ordinary argument validation order; if validation declines, the
/// caller must use the ordinary BIF body at this source. For both fresh and
/// retained capabilities, the canonical `ok` result is staged before the
/// atomic update. A staged failure has no effect for this source and is
/// terminal to the caller because prior loop iterations may already have
/// completed effects.
#[doc(hidden)]
#[inline]
pub fn try_dispatch_prepared_counters_add_effect<'call, 'scope>(
    scope: &PreparedCountersAddScope<'scope>,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    prepared: &mut Option<PreparedCountersAddEffect<'scope>>,
) -> PreparedCountersAddAttempt<'call> {
    let fresh = if prepared.is_none() {
        let Some(effect) = prepare_counters_add_effect_for_scope(scope, args) else {
            return PreparedCountersAddAttempt::Declined;
        };
        Some(effect)
    } else {
        None
    };

    let outcome = match call.return_prepared_atom_ref(args, ok_atom_ref()) {
        Ok(outcome) => outcome,
        Err(_) => {
            return PreparedCountersAddAttempt::StagedFailure(selected_exception(
                call,
                ArgumentRejection::Invariant,
            ));
        }
    };

    if let Some(effect) = fresh {
        effect.apply_one();
        *prepared = Some(effect);
    } else {
        prepared
            .as_ref()
            .expect("a retained counters effect remains available")
            .apply_one();
    }
    PreparedCountersAddAttempt::Applied(outcome)
}

fn apply_counter_add(allocation: &CountersAllocation, index: usize, delta: i64, backend: Backend) {
    allocation.add_at(index, delta, backend, allocation.stripe_index(index));
}

impl CountersAllocation {
    fn stripe_index(&self, index: usize) -> Option<usize> {
        if self.homes == 0 {
            return None;
        }
        let home = crate::msacc::current_home_for(&self.recovery.identity_domain)?;
        (1..=self.homes)
            .contains(&home)
            .then_some(index * self.homes + home - 1)
    }

    #[inline]
    fn add_at(&self, index: usize, delta: i64, backend: Backend, stripe: Option<usize>) {
        if let Some(stripe) = stripe {
            self.stripes[stripe].0.fetch_add(delta, Ordering::Relaxed);
        } else {
            self.cells[index].fetch_add(delta, backend.ordering());
        }
    }

    fn stripe_sum(&self, index: usize) -> i64 {
        self.stripes[index * self.homes..(index + 1) * self.homes]
            .iter()
            .fold(0i64, |sum, cell| {
                sum.wrapping_add(cell.0.load(Ordering::Relaxed))
            })
    }
}

fn selected_exception<'call>(
    call: &mut NativeCall<'call>,
    rejection: ArgumentRejection,
) -> NativeOutcome<'call> {
    let exception = match rejection {
        ArgumentRejection::Badarg => ExceptionSpec::Badarg,
        ArgumentRejection::Badarith => ExceptionSpec::Badarith,
        ArgumentRejection::BadOption => ExceptionSpec::BadOption,
        ArgumentRejection::SystemLimit => ExceptionSpec::SystemLimit,
        ArgumentRejection::Invariant => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("counters validation leaves the exception terminal available")
}

fn selected_install_failure<'call>(
    call: &mut NativeCall<'call>,
    rejection: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
    let exception = match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("a rejected counters terminal leaves one exception terminal available")
}

fn try_new_counters(size: usize, backend: Backend) -> Result<Arc<CountersAllocation>, ()> {
    crate::vm_registries::with_current_or_fallback(|vm| {
        let schedulers = vm.total_schedulers.load(Ordering::Relaxed);
        vm.counters_magic_references
            .try_new(size, backend, schedulers)
    })
}

// ---------------------------------------------------------------------------
// counters:new/2
// ---------------------------------------------------------------------------

/// Selected lexical `counters:new/2` implementation.

#[dreamvm_bif_macro::bif(module = "counters", name = "new", arity = 2, cost = 1)]
pub fn bif_counters_new_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(0);
    let backend = match selected_options(args) {
        Ok(backend) => backend,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let size = match selected_integer(args, 0).and_then(size_arg) {
        Ok(size) => size,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let allocation = match try_new_counters(size, backend) {
        Ok(allocation) => allocation,
        Err(_) => return selected_exception(call, ArgumentRejection::SystemLimit),
    };
    let identity = allocation.reference.clone();
    let payload = allocation.magic_payload();
    #[cfg(feature = "test-observability")]
    record_selected_counters_construction();
    match call.return_built(args, &[], move |builder| {
        let tag = builder.atom(Atom::known(backend.tag()))?;
        let reference = builder.magic_reference(identity, payload)?;
        let reference = builder.tuple(&[tag, reference])?;
        builder.select(reference)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_install_failure(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// counters:get/2
// ---------------------------------------------------------------------------

/// Selected lexical `counters:get/2` implementation.

#[dreamvm_bif_macro::bif(module = "counters", name = "get", arity = 2, cost = 1)]
pub fn bif_counters_get_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(1);
    let index = match selected_integer(args, 1) {
        Ok(index) => index,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let value = match with_selected_counters(args, |backend, counters| {
        let index = cell_index_arg(index, counters.cells.len())?;
        Ok(counters.cells[index]
            .load(backend.ordering())
            .wrapping_add(counters.stripe_sum(index)))
    }) {
        Ok(value) => value,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match call.return_built(args, &[], move |builder| {
        let value = builder.signed_integer(value)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_install_failure(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// counters:add/3
// ---------------------------------------------------------------------------

/// Selected lexical `counters:add/3` implementation.

#[dreamvm_bif_macro::bif(module = "counters", name = "add", arity = 3, cost = 1)]
pub fn bif_counters_add_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(2);
    let index = match selected_integer(args, 1) {
        Ok(index) => index,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let delta = match selected_integer(args, 2).and_then(increment_arg) {
        Ok(delta) => delta,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match with_selected_counters(args, |backend, counters| {
        let index = cell_index_arg(index, counters.cells.len())?;
        let outcome = call
            .return_prepared_atom_ref(args, ok_atom_ref())
            .map_err(|_| ArgumentRejection::Invariant)?;
        apply_counter_add(counters, index, delta, backend);
        Ok(outcome)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_exception(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// counters:sub/3
// ---------------------------------------------------------------------------

/// Selected lexical `counters:sub/3` implementation.

#[dreamvm_bif_macro::bif(module = "counters", name = "sub", arity = 3, cost = 1)]
pub fn bif_counters_sub_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(3);
    let decrement = match selected_integer(args, 2) {
        Ok(IntegerSignMagnitude::NotInteger) => {
            return selected_exception(call, ArgumentRejection::Badarith);
        }
        Ok(value) => value,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let delta = match decrement_arg(decrement) {
        Ok(delta) => delta,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let index = match selected_integer(args, 1) {
        Ok(index) => index,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match with_selected_counters(args, |backend, counters| {
        let index = cell_index_arg(index, counters.cells.len())?;
        let outcome = call
            .return_prepared_atom_ref(args, ok_atom_ref())
            .map_err(|_| ArgumentRejection::Invariant)?;
        apply_counter_add(counters, index, delta, backend);
        Ok(outcome)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_exception(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// counters:put/3
// ---------------------------------------------------------------------------

/// Selected lexical `counters:put/3` implementation.

#[dreamvm_bif_macro::bif(module = "counters", name = "put", arity = 3, cost = 1)]
pub fn bif_counters_put_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(4);
    let index = match selected_integer(args, 1) {
        Ok(index) => index,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let value = match selected_integer(args, 2).and_then(put_arg) {
        Ok(value) => value,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match with_selected_counters(args, |backend, counters| {
        let index = cell_index_arg(index, counters.cells.len())?;
        let outcome = call
            .return_prepared_atom_ref(args, ok_atom_ref())
            .map_err(|_| ArgumentRejection::Invariant)?;
        let base = value.wrapping_sub(counters.stripe_sum(index));
        counters.cells[index].store(base, backend.ordering());
        Ok(outcome)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_exception(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// counters:info/1
// ---------------------------------------------------------------------------

/// Selected lexical `counters:info/1` implementation.

#[dreamvm_bif_macro::bif(module = "counters", name = "info", arity = 1, cost = 1)]
pub fn bif_counters_info_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(5);
    let (backend, size, memory) = match with_selected_counters(args, |backend, counters| {
        let size =
            i64::try_from(counters.cells.len()).map_err(|_| ArgumentRejection::SystemLimit)?;
        let memory =
            u64::try_from(counters.orig_size_bytes).map_err(|_| ArgumentRejection::SystemLimit)?;
        Ok((backend, size, memory))
    }) {
        Ok(info) => info,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match call.return_built(args, &[], move |builder| {
        let memory_value = builder.unsigned_integer(memory)?;
        let size_value = builder.signed_integer(size)?;
        let map = match backend {
            Backend::Atomics => {
                let max = builder.signed_integer(i64::MAX)?;
                let min = builder.signed_integer(i64::MIN)?;
                builder.ordered_atom_map(&[
                    (Atom::known("max"), max),
                    (Atom::known("memory"), memory_value),
                    (Atom::known("min"), min),
                    (Atom::known("size"), size_value),
                ])?
            }
            Backend::WriteConcurrency => builder.ordered_atom_map(&[
                (Atom::known("memory"), memory_value),
                (Atom::known("size"), size_value),
            ])?,
        };
        builder.select(map)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_install_failure(call, rejection),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otp_backing_size_uses_creation_scheduler_count() {
        assert_eq!(counters_orig_size(1, Backend::Atomics, 1), Some(48));
        assert_eq!(
            counters_orig_size(8, Backend::WriteConcurrency, 1),
            Some(160)
        );
        assert_eq!(
            counters_orig_size(9, Backend::WriteConcurrency, 3),
            Some(544)
        );
        assert_eq!(counters_orig_size(usize::MAX, Backend::Atomics, 1), None);
        assert_eq!(
            counters_orig_size(usize::MAX, Backend::WriteConcurrency, 1),
            None
        );

        let recovery = CountersMagicReferenceDomain::new(dreamvm_term::VmIdentityDomain::new());
        let allocation = recovery.try_new(9, Backend::WriteConcurrency, 3).unwrap();
        let payload = allocation.magic_payload();
        payload.save_reference(&allocation.reference).unwrap();
        let recovered = recovery
            .recover_magic_reference(&allocation.reference)
            .unwrap();
        assert_eq!(payload.orig_size_bytes(), 544);
        assert_eq!(recovered.orig_size_bytes(), 544);
    }

    #[test]
    fn recovery_is_idempotent_collision_safe_and_exact_on_drop() {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let recovery = CountersMagicReferenceDomain::new(identity_domain);
        let first = recovery.try_new(1, Backend::Atomics, 1).unwrap();
        let first_payload = first.magic_payload();
        first_payload.save_reference(&first.reference).unwrap();
        first_payload.save_reference(&first.reference).unwrap();

        let colliding = Arc::new(CountersAllocation {
            reference: first.reference.clone(),
            recovery: Arc::clone(&recovery),
            backend: Backend::Atomics,
            orig_size_bytes: 48,
            cells: vec![AtomicI64::new(0)],
            stripes: Vec::new(),
            homes: 0,
        });
        assert_eq!(
            colliding
                .magic_payload()
                .save_reference(&colliding.reference),
            Err(dreamvm_term::MagicReferenceSaveError::IdentityCollision)
        );
        drop(colliding);

        let recovered = recovery
            .recover_magic_reference(&first.reference)
            .expect("a mismatched drop cannot erase the live allocation");
        assert!(std::ptr::eq(
            recovered.downcast_ref::<CountersAllocation>().unwrap(),
            Arc::as_ptr(&first)
        ));
        drop(recovered);
        drop(first_payload);
        let identity = first.reference.clone();
        drop(first);
        assert!(recovery.recover_magic_reference(&identity).is_none());
    }

    #[test]
    fn recovery_replaces_expired_entries_without_accepting_a_stale_drop() {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let recovery = CountersMagicReferenceDomain::new(identity_domain.clone());
        let reference = identity_domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(
                dreamvm_term::next_ref_counter(),
            ))
            .unwrap();
        let stale = Arc::new(CountersAllocation {
            reference: reference.clone(),
            recovery: Arc::clone(&recovery),
            backend: Backend::Atomics,
            orig_size_bytes: 48,
            cells: vec![AtomicI64::new(0)],
            stripes: Vec::new(),
            homes: 0,
        });
        let replacement = Arc::new(CountersAllocation {
            reference: reference.clone(),
            recovery: Arc::clone(&recovery),
            backend: Backend::Atomics,
            orig_size_bytes: 48,
            cells: vec![AtomicI64::new(0)],
            stripes: Vec::new(),
            homes: 0,
        });
        let stale_key = stale.allocation_key();
        let stale_weak = Arc::downgrade(&stale);
        drop(stale);
        recovery.entries.lock().unwrap().insert(
            reference.exact_local_identity_key().unwrap(),
            CountersMagicReferenceEntry {
                allocation: stale_weak.clone(),
                allocation_key: stale_key,
            },
        );
        assert!(recovery.recover_magic_reference(&reference).is_none());
        assert!(recovery.entries.lock().unwrap().is_empty());
        recovery.entries.lock().unwrap().insert(
            reference.exact_local_identity_key().unwrap(),
            CountersMagicReferenceEntry {
                allocation: stale_weak,
                allocation_key: stale_key,
            },
        );

        replacement
            .magic_payload()
            .save_reference(&reference)
            .unwrap();
        recovery.remove_magic_reference(&reference, stale_key);
        let recovered = recovery
            .recover_magic_reference(&reference)
            .expect("the replacement survives retirement of the stale allocation");
        assert!(std::ptr::eq(
            recovered.downcast_ref::<CountersAllocation>().unwrap(),
            Arc::as_ptr(&replacement),
        ));
    }

    #[test]
    fn recovery_rejects_unknown_ordinary_and_foreign_identities() {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let recovery = CountersMagicReferenceDomain::new(identity_domain.clone());
        let unknown = identity_domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(
                dreamvm_term::next_ref_counter(),
            ))
            .unwrap();
        let ordinary = identity_domain.mint_ref([7, 0, 0]).unwrap();
        let foreign_domain = dreamvm_term::VmIdentityDomain::new();
        let foreign = foreign_domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(
                dreamvm_term::next_ref_counter(),
            ))
            .unwrap();

        assert!(identity_domain.recover_magic_reference(&unknown).is_none());
        assert!(identity_domain.recover_magic_reference(&ordinary).is_none());
        assert!(identity_domain.recover_magic_reference(&foreign).is_none());
        assert!(recovery.recover_magic_reference(&foreign).is_none());
    }
}

#[cfg(feature = "test-observability")]
mod selected_test_support {
    use super::*;
    use dreamvm_bif_traits::{
        BifArgAccessRejection, NativeCallBackend, NativeCallBackendRejection, NativeCallBrand,
        RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_term::{
        ExecutionWord, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
        RegionSetPinnedTerm, SchedulerTermLease, TermBuildRootMap, VmIdentityDomain,
        VmIdentityRuntimeOwner, atom_registry, execution_word_proof,
    };

    struct ResidentArgs {
        owner: RegionSetOwner,
        lease: SchedulerTermLease,
        words: Box<[ExecutionWord]>,
    }

    impl TermScopeBackend for ResidentArgs {
        fn argument_count(&self) -> usize {
            self.words.len()
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            left: usize,
            right: usize,
            visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let left_word = *self
                .words
                .get(left)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: left,
                    len: self.words.len(),
                })?;
            let right_word = *self
                .words
                .get(right)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: right,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, left_word, |left_value| {
                    self.owner
                        .with_term_ref(&self.lease, right_word, |right_value| {
                            visitor.visit(left_value, right_value)
                        })
                        .expect("the paired right argument remains resident")
                })
                .map_err(BifArgAccessRejection::Resident)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, word, |value| {
                    value.bounded_structural_len(dreamvm_bif_traits::BIF_COST_LIST_CELL_LIMIT)
                })
                .map_err(BifArgAccessRejection::Resident)?
                .map_err(|_| BifArgAccessRejection::BackendInvariant)
        }
    }

    #[derive(Clone, Copy)]
    enum PreparedOk {
        Exact,
        Missing,
        Wrong,
        Denied,
    }

    struct RecordingTerminal {
        prepared: PreparedOk,
        returned: bool,
        exception: Option<ExceptionSpec>,
    }

    impl NativeCallBackend for RecordingTerminal {
        fn retain_pin(
            &mut self,
            _value: RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }

        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }

        fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
            false
        }

        fn install_prepared_return_atom(&mut self, value: Atom) -> bool {
            let accepted = match self.prepared {
                PreparedOk::Exact => value == Atom::known("ok"),
                PreparedOk::Missing | PreparedOk::Denied => false,
                PreparedOk::Wrong => value == Atom::known("error"),
            };
            self.returned = accepted;
            accepted
        }

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: Vec<usize>,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }

        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            _value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            self.exception = Some(exception);
            true
        }
    }

    fn resident_mutation_args(value: i64) -> (ResidentArgs, Arc<CountersAllocation>) {
        let identity_domain = VmIdentityDomain::new();
        let recovery = CountersMagicReferenceDomain::new(identity_domain.clone());
        let runtime = VmIdentityRuntimeOwner::new(identity_domain);
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
        let counters = recovery.try_new(1, Backend::Atomics, 1).unwrap();
        let identity = counters.reference.clone();
        let payload = counters.magic_payload();
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let tag = builder.atom(Atom::known("atomics"))?;
            let magic_reference = builder.magic_reference(identity, payload)?;
            let reference = builder.tuple(&[tag, magic_reference])?;
            builder.select_result(reference)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let reference = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        let proof = execution_word_proof();
        let words = Box::new([
            reference,
            proof.small(1).unwrap(),
            proof.small(value).unwrap(),
        ]);
        (
            ResidentArgs {
                owner,
                lease,
                words,
            },
            counters,
        )
    }

    fn resident_forged_mutation_args() -> (
        ResidentArgs,
        Arc<CountersAllocation>,
        Arc<CountersAllocation>,
    ) {
        let identity_domain = VmIdentityDomain::new();
        let recovery = CountersMagicReferenceDomain::new(identity_domain.clone());
        let runtime = VmIdentityRuntimeOwner::new(identity_domain);
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
        let shell = recovery.try_new(1, Backend::Atomics, 1).unwrap();
        let payload = recovery.try_new(1, Backend::Atomics, 1).unwrap();
        let identity = shell.reference.clone();
        let magic_payload = payload.magic_payload();
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let tag = builder.atom(Atom::known("atomics"))?;
            let magic_reference = builder.magic_reference(identity, magic_payload)?;
            let reference = builder.tuple(&[tag, magic_reference])?;
            builder.select_result(reference)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let reference = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        let proof = execution_word_proof();
        (
            ResidentArgs {
                owner,
                lease,
                words: Box::new([reference, proof.small(1).unwrap(), proof.small(7).unwrap()]),
            },
            shell,
            payload,
        )
    }

    pub(super) fn fixed_ok_admission_precedes_every_selected_counter_mutation() {
        let bodies: [(dreamvm_bif_traits::BifFn, i64); 3] = [
            (bif_counters_add_selected_inner, 7),
            (bif_counters_sub_selected_inner, -7),
            (bif_counters_put_selected_inner, 7),
        ];

        for (body, expected) in bodies {
            for prepared in [
                PreparedOk::Missing,
                PreparedOk::Wrong,
                PreparedOk::Denied,
                PreparedOk::Exact,
            ] {
                let (resident, counters) = resident_mutation_args(7);
                let brand = NativeCallBrand::new();
                let scope = TermScope::from_backend(&brand, &resident);
                let args = BifArgs::from_scope(scope);
                let mut terminal = RecordingTerminal {
                    prepared,
                    returned: false,
                    exception: None,
                };
                let mut call = NativeCall::from_backend(&brand, &mut terminal);
                let _ = body(&mut call, args);

                if matches!(prepared, PreparedOk::Exact) {
                    assert!(terminal.returned);
                    assert!(terminal.exception.is_none());
                    assert_eq!(counters.cells[0].load(Ordering::SeqCst), expected);
                } else {
                    assert!(!terminal.returned);
                    assert_eq!(terminal.exception, Some(ExceptionSpec::RustPanic));
                    assert_eq!(counters.cells[0].load(Ordering::SeqCst), 0);
                }
            }
        }

        let (resident, shell, payload) = resident_forged_mutation_args();
        let brand = NativeCallBrand::new();
        let scope = TermScope::from_backend(&brand, &resident);
        let args = BifArgs::from_scope(scope);
        let mut terminal = RecordingTerminal {
            prepared: PreparedOk::Exact,
            returned: false,
            exception: None,
        };
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        let _ = bif_counters_add_selected_inner(&mut call, args);
        assert!(!terminal.returned);
        assert_eq!(terminal.exception, Some(ExceptionSpec::Badarg));
        assert_eq!(shell.cells[0].load(Ordering::SeqCst), 0);
        assert_eq!(payload.cells[0].load(Ordering::SeqCst), 0);
    }

    #[test]
    fn prepared_add_effect_reuses_the_canonical_atomic_cell() {
        let (resident, counters) = resident_mutation_args(7);
        assert_eq!(counters.cells[0].load(Ordering::SeqCst), 0);
        with_prepared_counters_add_scope(|scope| {
            let mut prepared = None;
            for expected in [7, 14] {
                let brand = NativeCallBrand::new();
                let term_scope = TermScope::from_backend(&brand, &resident);
                let args = BifArgs::from_scope(term_scope);
                let mut terminal = RecordingTerminal {
                    prepared: PreparedOk::Exact,
                    returned: false,
                    exception: None,
                };
                let mut call = NativeCall::from_backend(&brand, &mut terminal);
                let outcome = try_dispatch_prepared_counters_add_effect(
                    &scope,
                    &mut call,
                    args,
                    &mut prepared,
                );
                assert!(matches!(
                    outcome,
                    PreparedCountersAddAttempt::Applied(NativeOutcome::Return(_))
                ));
                assert!(terminal.returned);
                assert!(terminal.exception.is_none());
                assert_eq!(counters.cells[0].load(Ordering::SeqCst), expected);
            }
        });
    }
}
