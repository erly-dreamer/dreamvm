//! Immutable allocations for linked native compatibility resources.
//!
//! This substrate is intentionally separate from [`crate::Resource`]. Rustler
//! resources expose stable shared `&T` access and have no explicit-close or
//! tombstone state. Typed and erased handles below therefore own the same
//! immutable `Arc` allocation. The payload leaves that allocation only from
//! its final `Drop`, after every kind of handle has gone away, and non-trivial
//! destruction is then transferred to the owning VM's scheduler queue.
//!
//! # Rustler compatibility only
//!
//! Every public item in this module supports Rustler's `ResourceArc` contract.
//! The module is public only because the shim and interpreter live in separate
//! crates. DREAM-native code should use [`crate::Resource<T>`] and
//! [`crate::ResourceRef`], which provide DREAM's canonical lifecycle.

use std::any::{Any, TypeId};
use std::marker::PhantomData;
use std::ops::Deref;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use crate::native_domain::{
    NativeResourceFinalizer, NativeResourceFinalizerAdmissionError, NativeResourceFinalizerPermit,
};
use crate::native_panic::CaughtDispatch;
use crate::native_registration::{NativeResourceMonitor, NativeResourceTypeLease};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NativeResourceAllocationKey(usize);

impl NativeResourceAllocationKey {
    pub(crate) fn from_lease(lease: &dreamvm_term::NativeResourceAllocationLease) -> Self {
        Self(lease.allocation_id())
    }
}

struct NativeResourceAllocation {
    // `Option` exists only so `Drop` can move the pre-boxed value into a
    // scheduler job without allocating.
    // It is always `Some` while any handle can observe this allocation.
    value: Option<Box<dyn Any + Send + Sync>>,
    value_type_id: TypeId,
    orig_size_bytes: usize,
    lease: NativeResourceTypeLease,
    reference: dreamvm_term::Ref,
    finalizer_permit: Option<NativeResourceFinalizerPermit>,
}

impl dreamvm_term::NativeResourceAllocationManifest for NativeResourceAllocation {
    fn reference(&self) -> &dreamvm_term::Ref {
        &self.reference
    }

    fn orig_size_bytes(&self) -> usize {
        self.orig_size_bytes
    }

    fn value_type_id(&self) -> TypeId {
        self.value_type_id
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl NativeResourceAllocation {
    fn value(&self) -> &(dyn Any + Send + Sync) {
        &**self
            .value
            .as_ref()
            .expect("live native resource allocation must retain its value")
    }

    fn allocation_key(&self) -> NativeResourceAllocationKey {
        NativeResourceAllocationKey(self as *const Self as usize)
    }
}

fn native_allocation(
    lease: &dreamvm_term::NativeResourceAllocationLease,
) -> &NativeResourceAllocation {
    lease
        .recover_manifest::<NativeResourceAllocation>()
        .expect("native allocation lease must retain the sole concrete manifest")
}

fn publish_native_allocation(
    value: Box<dyn Any + Send + Sync>,
    value_type_id: TypeId,
    orig_size_bytes: usize,
    lease: NativeResourceTypeLease,
    reference: dreamvm_term::Ref,
    finalizer_permit: Option<NativeResourceFinalizerPermit>,
) -> dreamvm_term::NativeResourceAllocationLease {
    dreamvm_term::NativeResourceAllocationLease::from_manifest(Arc::new(NativeResourceAllocation {
        value: Some(value),
        value_type_id,
        orig_size_bytes,
        lease,
        reference,
        finalizer_permit,
    }))
}

// Rustler requests size_of::<T>() + align_of::<T>() before type erasure.
// The normal OTP 64-bit resource profile adds its magic and resource headers,
// and reserves a monitor trailer whenever the registered type has DOWN.
fn native_orig_size<T>(has_down: bool) -> Option<usize> {
    if usize::BITS != 64 {
        return None;
    }
    let request = std::mem::size_of::<T>().checked_add(std::mem::align_of::<T>())?;
    if !has_down {
        return 40_usize.checked_add(request);
    }
    let (alignment, monitor_size) = monitor_geometry()?;
    let aligned = request.checked_add(alignment - 1)? & !(alignment - 1);
    40_usize.checked_add(aligned)?.checked_add(monitor_size)
}

#[cfg(unix)]
fn monitor_geometry() -> Option<(usize, usize)> {
    use std::alloc::Layout;
    let (monitor, _) = Layout::new::<libc::pthread_mutex_t>()
        .extend(Layout::new::<[usize; 3]>())
        .ok()?;
    Some((8, monitor.pad_to_align().size()))
}

#[cfg(windows)]
fn monitor_geometry() -> Option<(usize, usize)> {
    use std::alloc::Layout;
    use windows_sys::Win32::System::Threading::CRITICAL_SECTION;
    let (mutex, _) = Layout::new::<i32>()
        .extend(Layout::new::<CRITICAL_SECTION>())
        .ok()?;
    let (mutex, _) = mutex.extend(Layout::new::<usize>()).ok()?;
    let (mutex, _) = mutex.extend(Layout::new::<[i32; 3]>()).ok()?;
    let (monitor, _) = mutex
        .pad_to_align()
        .extend(Layout::new::<[usize; 3]>())
        .ok()?;
    Some((16, monitor.pad_to_align().size()))
}

#[cfg(not(any(unix, windows)))]
fn monitor_geometry() -> Option<(usize, usize)> {
    None
}

impl Drop for NativeResourceAllocation {
    fn drop(&mut self) {
        self.lease
            .domain()
            .remove_magic_reference(&self.reference, self.allocation_key());

        // Once Arc's strong count reaches zero, a racing target exit can no
        // longer upgrade this allocation's monitor weak pointer. Remove every
        // still-active monitor before transferring the payload to its
        // destructor; an already-queued down job necessarily owns a strong Arc
        // and therefore prevents this Drop from starting.
        // The allocation's immutable registration must have a DOWN callback
        // before monitor admission can publish any entry for it.
        if self.lease.down_callback().is_some() {
            self.lease
                .domain()
                .cancel_allocation_monitors(self.allocation_key());
        }

        let value = self
            .value
            .take()
            .expect("native resource allocation value can only be dropped once");

        if self.finalizer_permit.take().is_some() {
            let lease = self.lease.clone();
            let domain = Arc::clone(lease.domain());
            domain.enqueue_finalizer(NativeResourceFinalizer { value, lease });
        } else {
            // Trivial callback-free values require no scheduler work. The
            // generic catch remains defensive for direct fallback paths.
            let _caught_dispatch = CaughtDispatch::new();
            if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(value))) {
                std::mem::forget(payload);
            }
        }
    }
}

pub(crate) struct NativeResourceDownJob {
    allocation: dreamvm_term::NativeResourceAllocationLease,
    target: dreamvm_term::Pid,
    pid_domain: dreamvm_bif_traits::LocalPidDomain,
    monitor: NativeResourceMonitor,
}

impl NativeResourceDownJob {
    pub(crate) fn new(
        allocation: dreamvm_term::NativeResourceAllocationLease,
        target: dreamvm_term::Pid,
        pid_domain: dreamvm_bif_traits::LocalPidDomain,
        monitor: NativeResourceMonitor,
    ) -> Self {
        Self {
            allocation,
            target,
            pid_domain,
            monitor,
        }
    }

    pub(crate) fn run(self, env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv) {
        let allocation = native_allocation(&self.allocation);
        let callback = allocation
            .lease
            .down_callback()
            .expect("a queued native resource monitor must retain its down callback");
        let lease = allocation.lease.clone();
        let _caught_dispatch = CaughtDispatch::new();
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| {
            callback(
                allocation.value(),
                env,
                lease,
                self.target,
                self.pid_domain,
                self.monitor,
            );
        })) {
            std::mem::forget(payload);
        }
    }
}

/// Allocation failure for a Rustler-compatible resource.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeResourceAllocationError {
    /// The selected OTP resource geometry is unavailable or overflows.
    UnsupportedGeometry,
    /// The requested Rust type does not match the exact registered lease.
    TypeMismatch(NativeResourceTypeMismatch),
    /// The VM is not accepting new finalizable allocations.
    FinalizerDomainNotRunning,
    /// The destructor's retained exact generation is no longer searchable.
    CallbackGenerationNotSearchable,
    /// The VM's hard finalizable-allocation correctness bound was reached.
    FinalizerCapacity,
    /// Queue storage could not be reserved before exposing the allocation.
    FinalizerReservation,
}

impl std::fmt::Display for NativeResourceAllocationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedGeometry => formatter
                .write_str("native resource allocation geometry is unavailable or overflows"),
            Self::TypeMismatch(mismatch) => mismatch.fmt(formatter),
            Self::FinalizerDomainNotRunning => {
                formatter.write_str("native resource finalizer domain is not running")
            }
            Self::CallbackGenerationNotSearchable => {
                formatter.write_str("native resource destructor generation is no longer searchable")
            }
            Self::FinalizerCapacity => formatter
                .write_str("native resource finalizable-allocation correctness bound was reached"),
            Self::FinalizerReservation => {
                formatter.write_str("native resource finalizer queue storage reservation failed")
            }
        }
    }
}

impl std::error::Error for NativeResourceAllocationError {}

/// Failure to construct a binary view over a Rustler-compatible resource.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeResourceBinaryError {
    /// The byte selector panicked before a binary could be exposed.
    SelectorPanicked,
}

impl std::fmt::Display for NativeResourceBinaryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("native resource binary selector panicked")
    }
}

impl std::error::Error for NativeResourceBinaryError {}

/// Type mismatch between a Rustler-compatible resource lease and a requested
/// Rust type.
///
/// Compatibility-only result; DREAM-native resources use
/// [`crate::ResourceError`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeResourceTypeMismatch {
    expected: TypeId,
    actual: TypeId,
}

impl NativeResourceTypeMismatch {
    fn new<T: 'static>(actual: TypeId) -> Self {
        Self {
            expected: TypeId::of::<T>(),
            actual,
        }
    }

    /// Rust type requested by the typed allocation or downcast.
    pub fn expected(&self) -> TypeId {
        self.expected
    }

    /// Rust type retained by the exact registered allocation.
    pub fn actual(&self) -> TypeId {
        self.actual
    }
}

impl std::fmt::Display for NativeResourceTypeMismatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "native resource type mismatch: expected {:?}, found {:?}",
            self.expected, self.actual
        )
    }
}

impl std::error::Error for NativeResourceTypeMismatch {}

/// Immutable typed handle to one linked native resource allocation.
///
/// Clones share stable allocation identity. [`Deref`] lends the resource as
/// `&T` for as long as this handle is borrowed; synchronization for mutation is
/// deliberately owned by `T` through ordinary Rust interior mutability.
///
/// Rustler compatibility handle. DREAM-native code should use
/// [`crate::Resource<T>`], which has DREAM's explicit-close and owner-down
/// lifecycle.
#[doc(hidden)]
pub struct NativeResourceArc<T: Send + Sync + 'static> {
    allocation: dreamvm_term::NativeResourceAllocationLease,
    _type: PhantomData<T>,
}

impl<T: Send + Sync + 'static> NativeResourceArc<T> {
    /// Allocate `value` under its exact committed VM/generation/type lease.
    ///
    /// `reference` is the caller-minted stable identity reused by every typed,
    /// erased, and future term owner of this allocation.
    ///
    /// # Errors
    ///
    /// - `UnsupportedGeometry`: the target profile is unavailable or the
    ///   allocation size overflows. The value follows the native drop path.
    /// - `TypeMismatch`: `T` is not the Rust type the lease was registered
    ///   for. `value` is dropped through the native drop path before the error
    ///   returns, so it is not leaked.
    /// - `FinalizerDomainNotRunning`: the VM has begun stopping and no longer
    ///   admits allocations that need finalization.
    /// - `CallbackGenerationNotSearchable`: the destructor's code generation
    ///   was purged, so the allocation would have no reachable destructor.
    /// - `FinalizerCapacity`: the VM is already at its hard bound on live
    ///   finalizable allocations.
    /// - `FinalizerReservation`: the destructor queue could not reserve
    ///   storage, so the allocation is refused rather than exposed without a
    ///   guaranteed slot to be finalized in.
    ///
    /// Finalizer admission errors apply only when finalization is required.
    pub fn new(
        value: T,
        lease: NativeResourceTypeLease,
        reference: dreamvm_term::Ref,
    ) -> Result<Self, NativeResourceAllocationError> {
        if lease.type_id() != TypeId::of::<T>() {
            let mismatch = NativeResourceTypeMismatch::new::<T>(lease.type_id());
            crate::native_domain::drop_native_value(Box::new(value));
            return Err(NativeResourceAllocationError::TypeMismatch(mismatch));
        }
        let Some(orig_size_bytes) = native_orig_size::<T>(lease.down_callback().is_some()) else {
            crate::native_domain::drop_native_value(Box::new(value));
            return Err(NativeResourceAllocationError::UnsupportedGeometry);
        };
        let finalizer_permit = if lease.requires_finalization() {
            match lease
                .domain()
                .reserve_finalizer(lease.has_custom_destructor())
            {
                Ok(permit) => Some(permit),
                Err(error) => {
                    crate::native_domain::drop_native_value(Box::new(value));
                    return Err(match error {
                        NativeResourceFinalizerAdmissionError::NotRunning => {
                            NativeResourceAllocationError::FinalizerDomainNotRunning
                        }
                        NativeResourceFinalizerAdmissionError::GenerationNotSearchable => {
                            NativeResourceAllocationError::CallbackGenerationNotSearchable
                        }
                        NativeResourceFinalizerAdmissionError::Capacity => {
                            NativeResourceAllocationError::FinalizerCapacity
                        }
                        NativeResourceFinalizerAdmissionError::Storage => {
                            NativeResourceAllocationError::FinalizerReservation
                        }
                    });
                }
            }
        } else {
            None
        };
        Ok(Self {
            allocation: publish_native_allocation(
                Box::new(value),
                TypeId::of::<T>(),
                orig_size_bytes,
                lease,
                reference,
                finalizer_permit,
            ),
            _type: PhantomData,
        })
    }

    /// Allocate from a destructor callback after atomically revalidating its
    /// retained exact generation and the VM lifecycle.
    #[doc(hidden)]
    pub fn new_from_callback(
        value: T,
        lease: NativeResourceTypeLease,
        callback_gate: &NativeResourceTypeLease,
        reference: dreamvm_term::Ref,
    ) -> Result<Self, NativeResourceAllocationError> {
        if lease.type_id() != TypeId::of::<T>() {
            let mismatch = NativeResourceTypeMismatch::new::<T>(lease.type_id());
            crate::native_domain::drop_native_value(Box::new(value));
            return Err(NativeResourceAllocationError::TypeMismatch(mismatch));
        }
        let Some(orig_size_bytes) = native_orig_size::<T>(lease.down_callback().is_some()) else {
            crate::native_domain::drop_native_value(Box::new(value));
            return Err(NativeResourceAllocationError::UnsupportedGeometry);
        };
        let finalizer_permit = match callback_gate
            .domain()
            .reserve_callback_finalizer(callback_gate, &lease)
        {
            Ok(permit) => permit,
            Err(error) => {
                crate::native_domain::drop_native_value(Box::new(value));
                return Err(match error {
                    NativeResourceFinalizerAdmissionError::NotRunning => {
                        NativeResourceAllocationError::FinalizerDomainNotRunning
                    }
                    NativeResourceFinalizerAdmissionError::GenerationNotSearchable => {
                        NativeResourceAllocationError::CallbackGenerationNotSearchable
                    }
                    NativeResourceFinalizerAdmissionError::Capacity => {
                        NativeResourceAllocationError::FinalizerCapacity
                    }
                    NativeResourceFinalizerAdmissionError::Storage => {
                        NativeResourceAllocationError::FinalizerReservation
                    }
                });
            }
        };
        Ok(Self {
            allocation: publish_native_allocation(
                Box::new(value),
                TypeId::of::<T>(),
                orig_size_bytes,
                lease,
                reference,
                finalizer_permit,
            ),
            _type: PhantomData,
        })
    }

    /// Exact committed resource-type lease retained by this allocation.
    pub fn lease(&self) -> &NativeResourceTypeLease {
        &native_allocation(&self.allocation).lease
    }

    /// Stable BEAM reference identity retained by this allocation.
    pub fn reference(&self) -> &dreamvm_term::Ref {
        self.allocation.reference()
    }

    /// Clone this allocation into the type-erased form intended for term owners.
    pub fn erase(&self) -> ErasedNativeResource {
        ErasedNativeResource {
            allocation: self.allocation.clone(),
        }
    }

    /// Whether two typed handles own the same allocation.
    #[doc(hidden)]
    pub fn same_allocation(&self, other: &Self) -> bool {
        self.allocation.same_allocation(&other.allocation)
    }

    /// Whether this typed handle and an erased handle own the same allocation.
    pub fn same_erased_allocation(&self, other: &ErasedNativeResource) -> bool {
        self.allocation.same_allocation(&other.allocation)
    }

    /// Whether this allocation belongs to one exact VM resource domain.
    #[doc(hidden)]
    pub fn belongs_to_domain(&self, domain: &Arc<crate::NativeResourceDomain>) -> bool {
        Arc::ptr_eq(native_allocation(&self.allocation).lease.domain(), domain)
    }

    /// Select bytes while retaining this exact native-resource allocation.
    ///
    /// The selector must return bytes borrowed from `T` (or static bytes), so
    /// the type system rejects unrelated captured storage. The returned lease
    /// retains the exact allocation and selected byte window for installation
    /// by the destination's resident term owner.
    #[doc(hidden)]
    pub fn compat_binary_lease_from_selector<F>(
        &self,
        selector: F,
    ) -> Result<dreamvm_term::NativeResourceBinaryLease, NativeResourceBinaryError>
    where
        F: for<'a> FnOnce(&'a T) -> &'a [u8],
    {
        let allocation = self.allocation.clone();
        let lease = catch_unwind(AssertUnwindSafe(|| {
            dreamvm_term::NativeResourceBinaryLease::from_selector(allocation, move |manifest| {
                let allocation = manifest
                    .as_any()
                    .downcast_ref::<NativeResourceAllocation>()
                    .expect("native binary lease must retain the concrete allocation");
                let value = allocation
                    .value()
                    .downcast_ref::<T>()
                    .expect("typed native resource handle must retain its allocation type");
                selector(value)
            })
        }))
        .map_err(|payload| {
            // Panic payload destruction is untrusted native code too.
            std::mem::forget(payload);
            NativeResourceBinaryError::SelectorPanicked
        })?;
        Ok(lease)
    }

    /// Monitor one live local process from this resource allocation.
    #[doc(hidden)]
    pub fn monitor_process(&self, pid: &dreamvm_term::Pid) -> Option<NativeResourceMonitor> {
        native_allocation(&self.allocation)
            .lease
            .domain()
            .monitor_process(&self.allocation, self.lease(), pid)
    }

    /// Remove one exact monitor created by this resource allocation.
    #[doc(hidden)]
    pub fn demonitor_process(
        &self,
        monitor: NativeResourceMonitor,
        caller_domain: Option<&dreamvm_bif_traits::LocalPidDomain>,
    ) -> bool {
        native_allocation(&self.allocation)
            .lease
            .domain()
            .demonitor_process(
                native_allocation(&self.allocation).allocation_key(),
                monitor,
                caller_domain,
            )
    }
}

impl<T: Send + Sync + 'static> Clone for NativeResourceArc<T> {
    fn clone(&self) -> Self {
        Self {
            allocation: self.allocation.clone(),
            _type: PhantomData,
        }
    }
}

impl<T: Send + Sync + 'static> Deref for NativeResourceArc<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        native_allocation(&self.allocation)
            .value()
            .downcast_ref::<T>()
            .expect("typed native resource handle must retain its allocation type")
    }
}

impl<T: Send + Sync + 'static> AsRef<T> for NativeResourceArc<T> {
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: Send + Sync + 'static> std::fmt::Debug for NativeResourceArc<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeResourceArc")
            .field("lease", self.lease())
            .field("reference", self.reference())
            .finish_non_exhaustive()
    }
}

/// Type-erased clone of one immutable linked native resource allocation.
///
/// Dropping this handle only releases its `Arc`. It has no close operation and
/// no tombstone state; the final typed or erased owner runs the payload's
/// ordinary Rust [`Drop`] exactly once.
///
/// Rustler compatibility term owner. DREAM-native code should use
/// [`crate::ResourceRef`].
#[doc(hidden)]
pub struct ErasedNativeResource {
    allocation: dreamvm_term::NativeResourceAllocationLease,
}

impl ErasedNativeResource {
    pub(crate) fn from_allocation(allocation: dreamvm_term::NativeResourceAllocationLease) -> Self {
        Self { allocation }
    }

    /// Recover one exact Rustler allocation retained by a selected binary.
    ///
    /// A binary backed by another manifest family cannot become a Rustler
    /// resource handle. The returned clone owns the same allocation as the
    /// byte lease, including its registered type and module generation.
    #[doc(hidden)]
    pub fn from_selected_binary_lease(
        binary: &dreamvm_term::NativeResourceBinaryLease,
    ) -> Option<Self> {
        binary.recover_manifest::<NativeResourceAllocation>()?;
        Some(Self {
            allocation: binary.allocation(),
        })
    }

    /// Borrow a typed Rustler value and its exact registration lease from a
    /// selected binary without constructing a second allocation owner.
    #[doc(hidden)]
    pub fn borrow_selected_binary<T: Send + Sync + 'static>(
        binary: &dreamvm_term::NativeResourceBinaryLease,
    ) -> Option<(&NativeResourceTypeLease, &T)> {
        let allocation = binary.recover_manifest::<NativeResourceAllocation>()?;
        Some((&allocation.lease, allocation.value().downcast_ref::<T>()?))
    }

    pub(crate) fn allocation(&self) -> &dreamvm_term::NativeResourceAllocationLease {
        &self.allocation
    }

    /// Build the magic payload carried by this allocation's BEAM reference.
    #[doc(hidden)]
    pub fn magic_payload(&self) -> dreamvm_term::MagicPayload {
        dreamvm_term::MagicPayload::with_save_hook_and_orig_size(
            Arc::new(self.clone()),
            save_native_resource_reference,
            self.allocation.orig_size_bytes(),
        )
    }

    /// Exact committed resource-type lease retained by this allocation.
    pub fn lease(&self) -> &NativeResourceTypeLease {
        &native_allocation(&self.allocation).lease
    }

    /// Stable BEAM reference identity retained by this allocation.
    pub fn reference(&self) -> &dreamvm_term::Ref {
        self.allocation.reference()
    }

    /// Borrow the allocation's value when its concrete Rust type matches `T`.
    ///
    /// # Errors
    ///
    /// Returns `NativeResourceTypeMismatch` naming the requested and actual
    /// types when the allocation holds some other Rust type. The check is on
    /// the concrete `TypeId`, so it never fabricates a cast.
    pub fn downcast_ref<T: Send + Sync + 'static>(&self) -> Result<&T, NativeResourceTypeMismatch> {
        let actual = self.allocation.value_type_id();
        native_allocation(&self.allocation)
            .value()
            .downcast_ref::<T>()
            .ok_or_else(|| NativeResourceTypeMismatch::new::<T>(actual))
    }

    /// Reconstruct a typed handle when the allocation's Rust type matches `T`.
    ///
    /// # Errors
    ///
    /// Returns `NativeResourceTypeMismatch` naming the requested and actual
    /// types when the allocation holds some other Rust type. See
    /// [`Self::downcast_ref`].
    pub fn downcast<T: Send + Sync + 'static>(
        &self,
    ) -> Result<NativeResourceArc<T>, NativeResourceTypeMismatch> {
        let actual = self.allocation.value_type_id();
        if actual != TypeId::of::<T>() {
            return Err(NativeResourceTypeMismatch::new::<T>(actual));
        }
        Ok(NativeResourceArc {
            allocation: self.allocation.clone(),
            _type: PhantomData,
        })
    }

    /// Whether two erased handles own the same allocation.
    #[doc(hidden)]
    pub fn same_allocation(&self, other: &Self) -> bool {
        self.allocation.same_allocation(&other.allocation)
    }
}

fn save_native_resource_reference(
    opaque: &Arc<dyn std::any::Any + Send + Sync>,
    reference: &dreamvm_term::Ref,
) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
    let resource = opaque
        .downcast_ref::<ErasedNativeResource>()
        .expect("native resource magic payload must retain its erased allocation");
    resource
        .lease()
        .domain()
        .save_magic_reference(resource, reference)
}

impl Clone for ErasedNativeResource {
    fn clone(&self) -> Self {
        Self {
            allocation: self.allocation.clone(),
        }
    }
}

impl std::fmt::Debug for ErasedNativeResource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ErasedNativeResource")
            .field("lease", self.lease())
            .field("reference", self.reference())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::native_registration::{
        NativeResourceDomain, NativeResourceRegistration, NativeResourceSet,
        NativeResourceTransaction,
    };

    fn committed_set<T: Send + Sync + 'static>() -> Arc<NativeResourceSet> {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<T>().with_name("resource"))
            .unwrap();
        Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::new(NativeResourceDomain::new()), "module"),
        )
    }

    fn reference(id: u32) -> dreamvm_term::Ref {
        dreamvm_term::Ref::external(
            erly_symbols::Ref::new(erly_symbols::Atom::known("nonode@nohost"), 0, &[id, 0, 0])
                .unwrap(),
        )
    }

    fn allocation<T: Send + Sync + 'static>(value: T) -> NativeResourceArc<T> {
        let set = committed_set::<T>();
        NativeResourceArc::new(value, set.lease_for::<T>().unwrap(), reference(1)).unwrap()
    }

    #[test]
    fn native_allocation_records_typed_request_and_reuses_it_for_views_and_magic() {
        struct Value {
            bytes: [u8; 128],
        }
        let resource = allocation(Value { bytes: [7; 128] });
        let expected = 40 + std::mem::size_of::<Value>() + std::mem::align_of::<Value>();
        assert_eq!(resource.allocation.orig_size_bytes(), expected);
        for binary in [
            resource
                .compat_binary_lease_from_selector(|value| &value.bytes)
                .unwrap(),
            resource
                .compat_binary_lease_from_selector(|value| &value.bytes[3..8])
                .unwrap(),
            resource.compat_binary_lease_from_selector(|_| &[]).unwrap(),
        ] {
            assert_eq!(binary.allocation().orig_size_bytes(), expected);
        }
        assert_eq!(resource.erase().magic_payload().orig_size_bytes(), expected);
        assert_eq!(
            resource
                .allocation
                .downgrade()
                .upgrade()
                .unwrap()
                .orig_size_bytes(),
            expected
        );
    }

    #[test]
    #[cfg(all(target_pointer_width = "64", any(unix, windows)))]
    fn native_down_geometry_reserves_monitor_even_without_active_monitors() {
        let (alignment, monitor) = monitor_geometry().unwrap();
        let request = std::mem::size_of::<u64>() + std::mem::align_of::<u64>();
        let aligned = (request + alignment - 1) & !(alignment - 1);
        assert_eq!(native_orig_size::<u64>(false), Some(40 + request));
        assert_eq!(native_orig_size::<u64>(true), Some(40 + aligned + monitor));
    }

    #[test]
    fn native_allocation_manifest_has_one_production_implementation_and_constructor() {
        fn rust_sources(directory: &Path, output: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(directory).expect("read workspace crate sources") {
                let entry = entry.expect("read workspace source entry");
                let path = entry.path();
                if path.is_dir() {
                    rust_sources(&path, output);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    output.push(path);
                }
            }
        }

        fn is_test_fixture(
            path: &Path,
            source: &str,
            offset: usize,
            binary_match_range_evidence: &Path,
        ) -> bool {
            if path == binary_match_range_evidence {
                return true;
            }
            if path
                .components()
                .any(|component| component.as_os_str() == "tests")
            {
                return true;
            }
            if path.file_name().is_some_and(|name| name == "tests.rs") {
                let directory = path.parent().expect("a source file has a parent");
                // Rust's conventional external test module is test-only when
                // its declaring parent gates it, not merely by its filename.
                for parent in [
                    directory.with_extension("rs"),
                    directory.join("mod.rs"),
                    directory.join("lib.rs"),
                    directory.join("main.rs"),
                ] {
                    if std::fs::read_to_string(parent)
                        .is_ok_and(|source| source.contains("#[cfg(test)]\nmod tests;"))
                    {
                        return true;
                    }
                }
            }
            source
                .find("#[cfg(test)]\nmod tests")
                .is_some_and(|test_module| offset > test_module)
        }

        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("resources crate lives under workspace/crates");
        let binary_match_range_evidence = workspace.join(
            "crates/dreamvm-term/src/execution_word/region_set/storage/binary_match_range_evidence.rs",
        );
        let binary_match_range_parent = std::fs::read_to_string(
            workspace.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"),
        )
        .expect("read B5 storage source");
        assert!(
            binary_match_range_parent.contains(
                "#[cfg(test)]\n#[path = \"storage/binary_match_range_evidence.rs\"]\nmod binary_match_range_evidence;"
            ),
            "binary-match range evidence must remain an exact cfg(test) sibling"
        );
        let mut sources = Vec::new();
        rust_sources(&workspace.join("crates"), &mut sources);

        let implementation_needle = ["NativeResourceAllocation", "Manifest for"].join("");
        let allocation_construction_needle =
            ["NativeResourceAllocationLease", "::from_manifest("].join("");
        let binary_construction_needle = ["NativeResourceBinaryLease", "::from_selector("].join("");
        let term_construction_needle = ["Term", "::native_resource_binary("].join("");
        let mut production_implementations = Vec::new();
        let mut production_allocation_constructors = Vec::new();
        let mut production_binary_constructors = Vec::new();
        let mut production_term_constructors = Vec::new();
        for path in sources {
            let source = std::fs::read_to_string(&path).expect("read Rust source");
            for (offset, _) in source.match_indices(&implementation_needle) {
                if !is_test_fixture(&path, &source, offset, &binary_match_range_evidence) {
                    production_implementations.push(path.clone());
                }
            }
            for (offset, _) in source.match_indices(&allocation_construction_needle) {
                if !is_test_fixture(&path, &source, offset, &binary_match_range_evidence) {
                    production_allocation_constructors.push(path.clone());
                }
            }
            for (offset, _) in source.match_indices(&binary_construction_needle) {
                if !is_test_fixture(&path, &source, offset, &binary_match_range_evidence) {
                    production_binary_constructors.push(path.clone());
                }
            }
            for (offset, _) in source.match_indices(&term_construction_needle) {
                if !is_test_fixture(&path, &source, offset, &binary_match_range_evidence) {
                    production_term_constructors.push(path.clone());
                }
            }
        }

        let expected = workspace.join("crates/dreamvm-resources/src/native_resource.rs");
        assert_eq!(production_implementations, std::slice::from_ref(&expected));
        assert_eq!(
            production_allocation_constructors,
            std::slice::from_ref(&expected)
        );
        assert_eq!(
            production_binary_constructors,
            std::slice::from_ref(&expected)
        );
        assert!(production_term_constructors.is_empty());
    }

    #[derive(Debug)]
    struct BinaryFields {
        prefix: [u8; 2],
        nested: Vec<u8>,
        suffix: [u8; 2],
    }

    #[test]
    fn selected_binary_lease_supports_field_interior_static_and_empty_windows() {
        let resource = allocation(BinaryFields {
            prefix: [1, 2],
            nested: vec![10, 20, 30, 40, 50],
            suffix: [8, 9],
        });
        let field = resource
            .compat_binary_lease_from_selector(|value| &value.prefix)
            .unwrap();
        let interior = resource
            .compat_binary_lease_from_selector(|value| &value.nested[1..4])
            .unwrap();
        let static_bytes = resource
            .compat_binary_lease_from_selector(|_| b"static")
            .unwrap();
        let empty = resource
            .compat_binary_lease_from_selector(|value| &value.suffix[..0])
            .unwrap();
        assert_eq!(field.as_slice(), &[1, 2]);
        assert_eq!(interior.as_slice(), &[20, 30, 40]);
        assert_eq!(static_bytes.as_slice(), b"static");
        assert!(empty.as_slice().is_empty());
        assert_eq!(field.retained_byte_size(), 2);
        assert_eq!(interior.retained_byte_size(), 3);
        assert!(!field.same_binary_lease(&interior));
        assert!(field.allocation().same_allocation(&interior.allocation()));
        for lease in [&field, &interior, &static_bytes, &empty] {
            let recovered = ErasedNativeResource::from_selected_binary_lease(lease)
                .expect("selected Rustler binary retains its exact allocation");
            assert!(resource.same_erased_allocation(&recovered));
            let (type_lease, value) =
                ErasedNativeResource::borrow_selected_binary::<BinaryFields>(lease)
                    .expect("typed selected binary borrow");
            assert!(resource.lease().same_type(type_lease));
            assert_eq!(value.prefix, [1, 2]);
            assert!(ErasedNativeResource::borrow_selected_binary::<u8>(lease).is_none());
        }
    }

    #[test]
    fn selected_binary_lease_retains_the_exact_allocation_without_a_term() {
        struct Value {
            bytes: Vec<u8>,
            drops: Arc<AtomicUsize>,
        }

        impl Drop for Value {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let generation = committed_set::<Value>();
        let weak_generation = Arc::downgrade(&generation);
        let resource = NativeResourceArc::new(
            Value {
                bytes: b"callback-binary".to_vec(),
                drops: Arc::clone(&drops),
            },
            generation.lease_for::<Value>().unwrap(),
            reference(24),
        )
        .unwrap();
        let lease = resource
            .compat_binary_lease_from_selector(|value| &value.bytes[9..])
            .unwrap();

        assert_eq!(lease.as_slice(), b"binary");
        assert_eq!(lease.retained_byte_size(), 6);
        drop(generation);
        drop(resource);
        assert!(weak_generation.upgrade().is_some());
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        drop(lease);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(weak_generation.upgrade().is_none());
    }

    #[test]
    fn panicking_selector_is_contained_and_releases_its_temporary_lease() {
        struct Value(Arc<AtomicUsize>);

        impl Drop for Value {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let resource = allocation(Value(Arc::clone(&drops)));
        let result = resource.compat_binary_lease_from_selector(|_| panic!("selector panic"));

        assert_eq!(
            result.unwrap_err(),
            NativeResourceBinaryError::SelectorPanicked
        );
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        assert_eq!(Arc::strong_count(&drops), 2);
        drop(resource);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(Arc::strong_count(&drops), 1);
    }

    #[test]
    fn resource_binary_lease_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<dreamvm_term::NativeResourceBinaryLease>();
    }

    pub(super) struct EmptyCallbackEnv {
        local_node: erly_symbols::Atom,
        identity_domain: dreamvm_term::VmIdentityDomain,
        pid_domain: dreamvm_bif_traits::LocalPidDomain,
    }

    impl Default for EmptyCallbackEnv {
        fn default() -> Self {
            let identity_domain = dreamvm_term::VmIdentityDomain::new();
            Self {
                local_node: erly_symbols::Atom::known("resource-binary@localhost"),
                pid_domain: dreamvm_bif_traits::LocalPidDomain::from_vm_domain(
                    identity_domain.clone(),
                ),
                identity_domain,
            }
        }
    }

    impl dreamvm_bif_traits::NifResourceCallbackEnv for EmptyCallbackEnv {
        fn make_ref(&mut self) -> dreamvm_term::Ref {
            self.identity_domain.mint_ref([1, 0, 0]).unwrap()
        }

        fn decode_nif_external_term_selected(
            &mut self,
            _data: &[u8],
            _safe: bool,
        ) -> Option<(
            std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
            usize,
        )> {
            None
        }
        fn local_node(&self) -> erly_symbols::Atom {
            self.local_node.clone()
        }

        fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
            self.pid_domain.clone()
        }

        fn resource_identity_domain(&mut self) -> dreamvm_term::VmIdentityDomain {
            self.identity_domain.clone()
        }

        fn intern_atom_utf8(
            &mut self,
            _name: &str,
        ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure>
        {
            panic!("unused test callback operation")
        }

        fn intern_atom_latin1(
            &mut self,
            _bytes: &[u8],
        ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure>
        {
            panic!("unused test callback operation")
        }

        fn existing_atom_latin1(&mut self, _bytes: &[u8]) -> Option<erly_symbols::Atom> {
            None
        }

        fn canonical_local_pid(&mut self, _pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
            None
        }

        fn is_process_alive(&mut self, _pid: &dreamvm_term::Pid) -> bool {
            false
        }

        fn whereis(&mut self, _name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
            None
        }

        fn nif_send_selected(
            &mut self,
            _target: &dreamvm_term::Pid,
            _msg: std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
        ) -> bool {
            false
        }
    }

    #[test]
    fn binary_lease_does_not_duplicate_resource_destructor_or_drop() {
        struct Value {
            bytes: Vec<u8>,
            callbacks: Arc<AtomicUsize>,
            drops: Arc<AtomicUsize>,
        }

        impl Drop for Value {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::Relaxed);
            }
        }

        fn destructor(
            value: Box<dyn Any + Send>,
            _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
            _lease: NativeResourceTypeLease,
        ) {
            let value = value
                .downcast::<Value>()
                .expect("destructor allocation type");
            value.callbacks.fetch_add(1, Ordering::Relaxed);
            drop(value);
        }

        let callbacks = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let domain = Arc::new(NativeResourceDomain::new());
        let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(
                NativeResourceRegistration::new::<Value>()
                    .with_name("binary-owner")
                    .with_destructor(Some(destructor)),
            )
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "module"),
        );
        set.open_resource_types().unwrap();
        let resource = NativeResourceArc::new(
            Value {
                bytes: vec![1, 2, 3, 4],
                callbacks: Arc::clone(&callbacks),
                drops: Arc::clone(&drops),
            },
            set.lease_for::<Value>().unwrap(),
            reference(22),
        )
        .unwrap();
        let binary = resource
            .compat_binary_lease_from_selector(|value| &value.bytes)
            .unwrap();

        drop(resource);
        assert_eq!(callbacks.load(Ordering::Relaxed), 0);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        assert!(!domain.has_pending_finalizers());
        drop(binary);
        assert_eq!(callbacks.load(Ordering::Relaxed), 0);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        assert!(domain.has_pending_finalizers());

        assert_eq!(
            domain.drain_finalizers(&mut EmptyCallbackEnv::default(), 8),
            1
        );
        assert_eq!(callbacks.load(Ordering::Relaxed), 1);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(!domain.has_pending_finalizers());
    }

    #[test]
    fn typed_and_erased_clones_keep_stable_allocation_identity() {
        let expected_reference = reference(17);
        let set = committed_set::<String>();
        let typed = NativeResourceArc::new(
            String::from("value"),
            set.lease_for::<String>().unwrap(),
            expected_reference.clone(),
        )
        .unwrap();
        let typed_clone = typed.clone();
        let erased = typed.erase();
        let erased_clone = erased.clone();
        let reconstructed = erased.downcast::<String>().unwrap();

        assert!(typed.same_allocation(&typed_clone));
        assert!(typed.same_allocation(&reconstructed));
        assert!(typed.same_erased_allocation(&erased));
        assert!(erased.same_allocation(&erased_clone));
        assert_eq!(typed.reference(), &expected_reference);
        assert_eq!(typed_clone.reference(), &expected_reference);
        assert_eq!(erased.reference(), &expected_reference);
        assert_eq!(erased_clone.reference(), &expected_reference);
        assert_eq!(reconstructed.reference(), &expected_reference);
        assert_eq!(&*reconstructed, "value");
    }

    #[test]
    fn erased_handle_borrows_the_correct_type_and_rejects_the_wrong_type() {
        let typed = allocation(String::from("value"));
        let erased = typed.erase();

        let borrowed = erased.downcast_ref::<String>().unwrap();
        assert!(std::ptr::eq::<String>(&*typed, borrowed));

        let mismatch = erased.downcast_ref::<Vec<u8>>().unwrap_err();
        assert_eq!(mismatch.expected(), TypeId::of::<Vec<u8>>());
        assert_eq!(mismatch.actual(), TypeId::of::<String>());
    }

    #[test]
    fn borrowed_value_supports_rust_interior_mutability() {
        let resource = allocation(AtomicUsize::new(4));
        resource.fetch_add(3, Ordering::Relaxed);
        assert_eq!(resource.load(Ordering::Relaxed), 7);
        assert!(std::ptr::eq::<AtomicUsize>(&*resource, resource.as_ref()));
    }

    #[test]
    fn final_mixed_typed_and_erased_owner_drops_value_exactly_once() {
        struct CountDrop(Arc<AtomicUsize>);

        impl Drop for CountDrop {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let typed = allocation(CountDrop(Arc::clone(&drops)));
        let typed_clone = typed.clone();
        let erased = typed.erase();
        let erased_clone = erased.clone();
        let reconstructed = erased.downcast::<CountDrop>().unwrap();

        assert!(std::ptr::eq::<CountDrop>(
            erased.downcast_ref::<CountDrop>().unwrap(),
            &*reconstructed,
        ));

        drop(typed);
        drop(erased);
        drop(typed_clone);
        drop(reconstructed);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        drop(erased_clone);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn allocation_retains_exact_lease_after_generation_binding_is_purged() {
        struct Value;

        let generation = committed_set::<Value>();
        let weak_generation = Arc::downgrade(&generation);
        let lease = generation.lease_for::<Value>().unwrap();
        let resource = NativeResourceArc::new(Value, lease, reference(2)).unwrap();
        let erased = resource.erase();

        drop(generation);
        drop(resource);
        assert!(weak_generation.upgrade().is_some());
        assert_eq!(erased.lease().name(), "resource");
        drop(erased);
        assert!(weak_generation.upgrade().is_none());
    }

    #[test]
    fn erased_handle_rejects_a_cross_type_downcast() {
        let erased = allocation(17_u64).erase();
        let mismatch = erased.downcast::<u32>().unwrap_err();

        assert_eq!(mismatch.expected(), TypeId::of::<u32>());
        assert_eq!(mismatch.actual(), TypeId::of::<u64>());
    }

    #[test]
    fn allocation_rejects_a_lease_for_another_rust_type() {
        let set = committed_set::<u64>();
        let mismatch = NativeResourceArc::new(3_u32, set.lease_for::<u64>().unwrap(), reference(3))
            .unwrap_err();
        let NativeResourceAllocationError::TypeMismatch(mismatch) = mismatch else {
            panic!("wrong allocation failure: {mismatch:?}");
        };

        assert_eq!(mismatch.expected(), TypeId::of::<u32>());
        assert_eq!(mismatch.actual(), TypeId::of::<u64>());
    }

    #[test]
    fn reference_identity_does_not_change_lease_type_or_domain_identity() {
        struct Value;

        let set = committed_set::<Value>();
        let first =
            NativeResourceArc::new(Value, set.lease_for::<Value>().unwrap(), reference(4)).unwrap();
        let second =
            NativeResourceArc::new(Value, set.lease_for::<Value>().unwrap(), reference(5)).unwrap();
        let other_set = committed_set::<Value>();
        let other =
            NativeResourceArc::new(Value, other_set.lease_for::<Value>().unwrap(), reference(4))
                .unwrap();

        assert!(first.lease().same_type(second.lease()));
        assert!(first.lease().same_domain(second.lease()));
        assert!(!first.lease().same_type(other.lease()));
        assert!(!first.lease().same_domain(other.lease()));
    }

    #[test]
    fn panicking_value_drop_is_contained_inside_the_native_boundary() {
        struct PanickingDrop(Arc<AtomicUsize>);

        impl Drop for PanickingDrop {
            fn drop(&mut self) {
                assert!(crate::native_panic::in_caught_dispatch());
                self.0.fetch_add(1, Ordering::Relaxed);
                panic!("resource drop panic");
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let resource = allocation(PanickingDrop(Arc::clone(&drops)));
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| drop(resource)));

        assert!(outcome.is_ok());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(!crate::native_panic::in_caught_dispatch());
    }

    #[test]
    fn panicking_panic_payload_drop_cannot_escape_the_native_boundary() {
        struct PanickingPayload(Arc<AtomicUsize>);

        impl Drop for PanickingPayload {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
                panic!("panic payload drop panic");
            }
        }

        struct PanicsWithPayload(Arc<AtomicUsize>);

        impl Drop for PanicsWithPayload {
            fn drop(&mut self) {
                std::panic::panic_any(PanickingPayload(Arc::clone(&self.0)));
            }
        }

        let payload_drops = Arc::new(AtomicUsize::new(0));
        let resource = allocation(PanicsWithPayload(Arc::clone(&payload_drops)));
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| drop(resource)));

        assert!(outcome.is_ok());
        assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
        assert!(!crate::native_panic::in_caught_dispatch());
    }
}

#[cfg(all(test, target_os = "linux", not(loom)))]
#[path = "native_resource_drop_perf.rs"]
mod drop_perf;

// Shared callback fixture boundary for owning resource lifecycle drivers.
#[cfg(test)]
pub(crate) fn callback_env_for_tests() -> impl dreamvm_bif_traits::NifResourceCallbackEnv {
    tests::EmptyCallbackEnv::default()
}
