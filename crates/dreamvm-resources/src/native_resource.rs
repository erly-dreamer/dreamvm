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

use std::any::TypeId;
use std::marker::PhantomData;
use std::ops::Deref;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use crate::native_panic::CaughtDispatch;
use crate::native_registration::{
    NativeResourceFinalizer, NativeResourceFinalizerAdmissionError, NativeResourceFinalizerPermit,
    NativeResourceMonitor, NativeResourceTypeLease,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NativeResourceAllocationKey(usize);

pub(crate) trait ErasedNativeResourceAllocation: Send + Sync {
    fn lease(&self) -> &NativeResourceTypeLease;
    fn reference(&self) -> &dreamvm_term::Ref;
    fn value(&self) -> &dyn std::any::Any;
    fn value_type_id(&self) -> TypeId;
    fn allocation_key(&self) -> NativeResourceAllocationKey;
}

struct NativeResourceAllocation<T: Send + Sync + 'static> {
    // `Option` exists only so `Drop` can move the pre-boxed value into a
    // scheduler job without allocating.
    // It is always `Some` while any handle can observe this allocation.
    value: Option<Box<T>>,
    lease: NativeResourceTypeLease,
    reference: dreamvm_term::Ref,
    finalizer_permit: Option<NativeResourceFinalizerPermit>,
}

impl<T: Send + Sync + 'static> ErasedNativeResourceAllocation for NativeResourceAllocation<T> {
    fn lease(&self) -> &NativeResourceTypeLease {
        &self.lease
    }

    fn reference(&self) -> &dreamvm_term::Ref {
        &self.reference
    }

    fn value(&self) -> &dyn std::any::Any {
        &**self
            .value
            .as_ref()
            .expect("live native resource allocation must retain its value")
    }

    fn value_type_id(&self) -> TypeId {
        TypeId::of::<T>()
    }

    fn allocation_key(&self) -> NativeResourceAllocationKey {
        NativeResourceAllocationKey(self as *const Self as usize)
    }
}

impl<T: Send + Sync + 'static> Drop for NativeResourceAllocation<T> {
    fn drop(&mut self) {
        // Once Arc's strong count reaches zero, a racing target exit can no
        // longer upgrade this allocation's monitor weak pointer. Remove every
        // still-active monitor before transferring the payload to its
        // destructor; an already-queued down job necessarily owns a strong Arc
        // and therefore prevents this Drop from starting.
        self.lease
            .domain()
            .cancel_allocation_monitors(NativeResourceAllocationKey(self as *const Self as usize));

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
    allocation: Arc<dyn ErasedNativeResourceAllocation>,
    target: erly_symbols::Pid,
    pid_domain: dreamvm_bif_traits::LocalPidDomain,
    monitor: NativeResourceMonitor,
}

impl NativeResourceDownJob {
    pub(crate) fn new(
        allocation: Arc<dyn ErasedNativeResourceAllocation>,
        target: erly_symbols::Pid,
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
        let callback = self
            .allocation
            .lease()
            .down_callback()
            .expect("a queued native resource monitor must retain its down callback");
        let lease = self.allocation.lease().clone();
        let _caught_dispatch = CaughtDispatch::new();
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| {
            callback(
                self.allocation.value(),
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
    allocation: Arc<dyn ErasedNativeResourceAllocation>,
    _type: PhantomData<T>,
}

impl<T: Send + Sync + 'static> NativeResourceArc<T> {
    /// Allocate `value` under its exact committed VM/generation/type lease.
    ///
    /// `reference` is the caller-minted stable identity reused by every typed,
    /// erased, and future term owner of this allocation.
    pub fn new(
        value: T,
        lease: NativeResourceTypeLease,
        reference: dreamvm_term::Ref,
    ) -> Result<Self, NativeResourceAllocationError> {
        if lease.type_id() != TypeId::of::<T>() {
            let mismatch = NativeResourceTypeMismatch::new::<T>(lease.type_id());
            crate::native_registration::drop_native_value(Box::new(value));
            return Err(NativeResourceAllocationError::TypeMismatch(mismatch));
        }
        let finalizer_permit = if lease.requires_finalization() {
            match lease
                .domain()
                .reserve_finalizer(lease.has_custom_destructor())
            {
                Ok(permit) => Some(permit),
                Err(error) => {
                    crate::native_registration::drop_native_value(Box::new(value));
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
            allocation: Arc::new(NativeResourceAllocation {
                value: Some(Box::new(value)),
                lease,
                reference,
                finalizer_permit,
            }),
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
            crate::native_registration::drop_native_value(Box::new(value));
            return Err(NativeResourceAllocationError::TypeMismatch(mismatch));
        }
        let finalizer_permit = match callback_gate
            .domain()
            .reserve_callback_finalizer(callback_gate, &lease)
        {
            Ok(permit) => permit,
            Err(error) => {
                crate::native_registration::drop_native_value(Box::new(value));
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
            allocation: Arc::new(NativeResourceAllocation {
                value: Some(Box::new(value)),
                lease,
                reference,
                finalizer_permit,
            }),
            _type: PhantomData,
        })
    }

    /// Exact committed resource-type lease retained by this allocation.
    pub fn lease(&self) -> &NativeResourceTypeLease {
        self.allocation.lease()
    }

    /// Stable BEAM reference identity retained by this allocation.
    pub fn reference(&self) -> &dreamvm_term::Ref {
        self.allocation.reference()
    }

    /// Clone this allocation into the type-erased form intended for term owners.
    pub fn erase(&self) -> ErasedNativeResource {
        ErasedNativeResource {
            allocation: Arc::clone(&self.allocation),
        }
    }

    /// Whether two typed handles own the same allocation.
    pub fn same_allocation(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.allocation, &other.allocation)
    }

    /// Whether this typed handle and an erased handle own the same allocation.
    pub fn same_erased_allocation(&self, other: &ErasedNativeResource) -> bool {
        Arc::ptr_eq(&self.allocation, &other.allocation)
    }

    /// Monitor one live local process from this resource allocation.
    #[doc(hidden)]
    pub fn monitor_process(
        &self,
        pid: erly_symbols::Pid,
        pid_domain: &dreamvm_bif_traits::LocalPidDomain,
    ) -> Option<NativeResourceMonitor> {
        self.allocation
            .lease()
            .domain()
            .monitor_process(&self.allocation, pid, pid_domain)
    }

    /// Remove one exact monitor created by this resource allocation.
    #[doc(hidden)]
    pub fn demonitor_process(
        &self,
        monitor: NativeResourceMonitor,
        caller_domain: Option<&dreamvm_bif_traits::LocalPidDomain>,
    ) -> bool {
        self.allocation.lease().domain().demonitor_process(
            self.allocation.allocation_key(),
            monitor,
            caller_domain,
        )
    }
}

impl<T: Send + Sync + 'static> Clone for NativeResourceArc<T> {
    fn clone(&self) -> Self {
        Self {
            allocation: Arc::clone(&self.allocation),
            _type: PhantomData,
        }
    }
}

impl<T: Send + Sync + 'static> Deref for NativeResourceArc<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.allocation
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
    allocation: Arc<dyn ErasedNativeResourceAllocation>,
}

impl ErasedNativeResource {
    /// Exact committed resource-type lease retained by this allocation.
    pub fn lease(&self) -> &NativeResourceTypeLease {
        self.allocation.lease()
    }

    /// Stable BEAM reference identity retained by this allocation.
    pub fn reference(&self) -> &dreamvm_term::Ref {
        self.allocation.reference()
    }

    /// Borrow the allocation's value when its concrete Rust type matches `T`.
    pub fn downcast_ref<T: Send + Sync + 'static>(&self) -> Result<&T, NativeResourceTypeMismatch> {
        let actual = self.allocation.value_type_id();
        self.allocation
            .value()
            .downcast_ref::<T>()
            .ok_or_else(|| NativeResourceTypeMismatch::new::<T>(actual))
    }

    /// Reconstruct a typed handle when the allocation's Rust type matches `T`.
    pub fn downcast<T: Send + Sync + 'static>(
        &self,
    ) -> Result<NativeResourceArc<T>, NativeResourceTypeMismatch> {
        let actual = self.allocation.value_type_id();
        if actual != TypeId::of::<T>() {
            return Err(NativeResourceTypeMismatch::new::<T>(actual));
        }
        Ok(NativeResourceArc {
            allocation: Arc::clone(&self.allocation),
            _type: PhantomData,
        })
    }

    /// Whether two erased handles own the same allocation.
    pub fn same_allocation(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.allocation, &other.allocation)
    }
}

impl Clone for ErasedNativeResource {
    fn clone(&self) -> Self {
        Self {
            allocation: Arc::clone(&self.allocation),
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
        dreamvm_term::Ref::new(
            erly_symbols::Ref::new(erly_symbols::Atom::known("nonode@nohost"), 0, &[id, 0, 0])
                .unwrap(),
        )
    }

    fn allocation<T: Send + Sync + 'static>(value: T) -> NativeResourceArc<T> {
        let set = committed_set::<T>();
        NativeResourceArc::new(value, set.lease_for::<T>().unwrap(), reference(1)).unwrap()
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
