//! `ErasedResource` and `ResourceRef`: the term-layer resource types.
//!
//! The term layer needs a type-erased resource handle but cannot depend on the
//! higher-level typed resource crate. [`ErasedResource`] is that narrow
//! boundary, and [`ResourceRef`] stores an `Arc` to an implementation.
//!
//! ## Implementors
//!
//! `ErasedResource` is implemented by `dreamvm_resources::ResourceInner<T>` for all
//! `T: ResourceState`. Callers that need the typed `T` hold a `Resource<T>` directly;
//! `ResourceRef` is for term-level storage only.

use std::any::Any;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// ErasedResource
// ---------------------------------------------------------------------------

/// Type-erased trait backing `ResourceRef`.
///
/// Implemented by `ResourceInner<T>` in `dreamvm-resources` for all
/// `T: ResourceState`. Not intended for use outside `dreamvm-resources`
/// and `dreamvm-term`; callers go through `Resource<T>` and `ResourceRef`.
///
/// ## Why public
///
/// The trait must be `pub` so `dreamvm-resources` can implement it on its
/// `ResourceInner<T>` from an external crate. The type is re-exported from
/// `dreamvm-resources` for that crate's internal use; direct downstream
/// consumers should not implement this trait themselves.
///
/// Implementors live in `dreamvm-resources`; this trait is the minimal
/// type-erased view DREAM's term layer needs to GC-trace resources without
/// depending on the typed-wrapper crate.
///
/// ## `Any` supertrait
///
/// `Any` is a supertrait so that a `ResourceRef`'s erased `Arc` can be
/// **upcast** to `Arc<dyn Any + Send + Sync>` (stable trait upcasting) and then
/// `Arc::downcast`-ed to the concrete backing type, the mechanism behind
/// `ResourceRef::clone_any_arc` and the typed `Resource<T>` decode. The bound
/// is free: every resource state is `'static`, so `Any` is already
/// auto-implemented for every existing implementor, with no implementor
/// changes.
pub trait ErasedResource: Any + Send + Sync {
    /// Returns `true` if the resource has been closed (the inner value was
    /// taken out and dropped).
    fn is_closed(&self) -> bool;

    /// Close the resource, dropping the inner value immediately.
    ///
    /// Idempotent: calling on an already-closed resource is a no-op.
    fn force_close(&self);

    /// Return `self` as `&dyn Any` for typed downcast.
    ///
    /// BIF implementations that store typed state in a `Repr::Resource` term
    /// need to downcast back to their concrete type after receiving the term as
    /// an argument. This method provides the `Any` view required by
    /// `Any::downcast_ref`.
    ///
    /// OTP analog: `enif_get_resource`, typed downcast from
    /// an opaque NIF resource term to the concrete resource type.
    ///
    /// ## Implementor note
    ///
    /// Every implementor should return `self`. The blanket impl on
    /// `ResourceInner<T>` in `dreamvm-resources` delegates to the inner value's
    /// `Any` impl. Custom implementors (like the streaming hash BIF) return
    /// `self` directly.
    fn as_any(&self) -> &dyn Any;
}

// ---------------------------------------------------------------------------
// ResourceRef
// ---------------------------------------------------------------------------

/// A type-erased, reference-counted resource handle stored in a resource term.
///
/// `ResourceRef` erases the type `T` so that term-layer code (GC,
/// distribution, BIF dispatch)
/// can interact with resources without depending on `dreamvm-resources` or the
/// concrete resource type.
///
/// ## Construction
///
/// Constructed exclusively by `dreamvm_resources::Resource<T>::as_resource_ref()`.
/// The `from_erased` constructor is `pub` for that crate's use only; direct
/// construction outside `dreamvm-resources` is an anti-pattern and will not work
/// correctly (the `Arc` must point to a correctly initialised `ResourceInner<T>`).
///
/// ## Owner interaction
///
/// A process or detached Fragment owner retains the resource manifest while
/// its value is live. Final owner retirement releases the `ResourceRef` and
/// decrements its `Arc` strong count. When the count reaches zero,
/// `ResourceInner<T>`'s `Drop` runs.
///
/// ## Thread safety
///
/// `ResourceRef` is `Send + Sync` because `ErasedResource: Send + Sync`.
/// It can be cloned and sent across process boundaries.
///
/// ## BEAM semantics
///
/// This legacy DREAM-only representation compares by underlying `Arc`
/// allocation identity and is never serialised through ETF. OTP and DREAM's
/// Rustler-compatible path expose NIF resources as magic references instead;
/// those compare by their minted reference identity. `ResourceRef` preserves
/// the same user-level opacity, but its pointer identity is an additive DREAM
/// implementation choice rather than OTP's term representation.
#[derive(Clone)]
pub struct ResourceRef {
    /// The type-erased `Arc` pointing to the shared `ResourceInner<T>`.
    inner: Arc<dyn ErasedResource>,
    /// Rust type name of `T`, stored for diagnostics and error messages.
    type_name: &'static str,
}

impl ResourceRef {
    /// Construct a `ResourceRef` from an erased `Arc`.
    ///
    /// This is `pub` for `dreamvm-resources::Resource<T>::as_resource_ref()`
    /// use only. Direct construction outside that crate is an anti-pattern;
    /// the `Arc` must point to a correctly initialised `ResourceInner<T>`.
    pub fn from_erased(inner: Arc<dyn ErasedResource>, type_name: &'static str) -> Self {
        Self { inner, type_name }
    }

    /// Returns `true` if the resource has been closed.
    ///
    /// A resource is closed when `Resource::close` (or `ResourceRef::close`)
    /// has been called on any clone that shares this allocation.
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// Explicitly close the resource, dropping the wrapped value immediately.
    ///
    /// Idempotent: if the resource is already closed, this is a no-op.
    pub fn close(&self) {
        self.inner.force_close();
    }

    /// Return the number of strong (`Arc`) references to the underlying
    /// resource allocation.
    ///
    /// Useful for debugging and tracing; not intended for synchronization.
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    /// Return the Rust type name of the wrapped `T`.
    pub fn type_name(&self) -> &'static str {
        self.type_name
    }

    /// Arc pointer equality: two `ResourceRef`s are identity-equal iff
    /// they point to the same `Arc` allocation.
    ///
    /// Exact resource identity in the selected map-key semantic source uses
    /// this DREAM allocation identity.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Return the inner Arc's pointer address as a thin `*const ()`.
    ///
    /// Selected map-key ordering and hashing use this address as a stable
    /// identity while a resource root retains the allocation.
    #[doc(hidden)]
    pub fn as_ptr(&self) -> *const () {
        Arc::as_ptr(&self.inner) as *const ()
    }

    /// Return the raw pointer address of the underlying resource allocation as `usize`.
    #[doc(hidden)]
    #[must_use]
    pub fn raw_ptr_address(&self) -> usize {
        self.as_ptr() as usize
    }

    /// Create an erased weak reference to the underlying resource allocation.
    #[doc(hidden)]
    #[must_use]
    pub fn downgrade_erased(&self) -> std::sync::Weak<dyn ErasedResource> {
        Arc::downgrade(&self.inner)
    }

    /// Reconstruct a `ResourceRef` from an erased weak reference if still alive.
    #[doc(hidden)]
    #[must_use]
    pub fn from_weak_erased(
        weak: &std::sync::Weak<dyn ErasedResource>,
        type_name: &'static str,
    ) -> Option<Self> {
        weak.upgrade().map(|inner| Self { inner, type_name })
    }

    /// Return the inner `ErasedResource` as `&dyn Any` for typed downcast.
    ///
    /// Delegates to `ErasedResource::as_any`. BIF implementations use this to
    /// downcast a `Repr::Resource` term back to their concrete state type.
    ///
    /// OTP analog: `enif_get_resource`.
    pub fn as_erased_any(&self) -> &dyn Any {
        self.inner.as_any()
    }

    /// Clone the backing `Arc` upcast to `Arc<dyn Any + Send + Sync>`.
    ///
    /// Unlike [`as_erased_any`](Self::as_erased_any) (a borrow), this yields an
    /// **owned** `Arc` that can be `Arc::downcast`-ed to the concrete backing
    /// type, recovering a typed owning handle that shares this allocation.
    /// `dreamvm_resources::Resource::<T>::from_resource_ref` uses it to rebuild
    /// a `Resource<T>` from a resource term (the typed-decode path).
    ///
    /// The upcast (`Arc<dyn ErasedResource>` -> `Arc<dyn Any + Send + Sync>`)
    /// relies on `ErasedResource: Any + Send + Sync` and stable trait
    /// upcasting; it is a pointer-metadata change, not a new allocation.
    pub fn clone_any_arc(&self) -> Arc<dyn Any + Send + Sync> {
        self.inner.clone()
    }
}

impl std::fmt::Debug for ResourceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResourceRef")
            .field("type", &self.type_name)
            .field("closed", &self.is_closed())
            .field("strong_count", &self.strong_count())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Minimal `ErasedResource` carrying a `u32` payload behind the `Any`
    /// view and a close flag, so the tests can exercise downcast and the
    /// close path without pulling in `dreamvm-resources`.
    struct TestResource {
        closed: AtomicBool,
        payload: u32,
    }

    impl ErasedResource for TestResource {
        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::Relaxed)
        }
        fn force_close(&self) {
            self.closed.store(true, Ordering::Relaxed);
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn make_ref(payload: u32) -> ResourceRef {
        let inner: Arc<dyn ErasedResource> = Arc::new(TestResource {
            closed: AtomicBool::new(false),
            payload,
        });
        ResourceRef::from_erased(inner, "test::TestResource")
    }

    /// `close()` is visible through every clone that shares the allocation,
    /// and is idempotent. This is the explicit-close contract the GC drop
    /// hook relies on.
    #[test]
    fn close_is_visible_across_clones_and_idempotent() {
        let a = make_ref(7);
        let b = a.clone();
        assert!(!a.is_closed());
        assert!(!b.is_closed());

        a.close();
        assert!(a.is_closed(), "closing one handle closes the allocation");
        assert!(b.is_closed(), "the close is visible through a clone");

        // Idempotent: a second close on either handle is a harmless no-op.
        b.close();
        assert!(a.is_closed());
    }

    /// `strong_count` tracks the live `Arc` handles to the allocation.
    #[test]
    fn strong_count_tracks_live_handles() {
        let a = make_ref(1);
        assert_eq!(a.strong_count(), 1);
        let b = a.clone();
        assert_eq!(a.strong_count(), 2);
        assert_eq!(b.strong_count(), 2);
        drop(b);
        assert_eq!(a.strong_count(), 1);
    }

    /// `ptr_eq` is true for clones of the same allocation and false for
    /// independently-constructed resources, even with identical payloads.
    /// This is the identity contract behind `Repr::Resource` `=:=`.
    #[test]
    fn ptr_eq_is_arc_identity_not_value_equality() {
        let a = make_ref(42);
        let same = a.clone();
        let other = make_ref(42);
        assert!(a.ptr_eq(&same), "clones share the allocation");
        assert!(
            !a.ptr_eq(&other),
            "distinct allocations are not identity-equal even with equal payloads"
        );
    }

    /// `as_erased_any` round-trips through a typed downcast, the path BIF
    /// bodies use to recover their concrete state from a `Repr::Resource`.
    #[test]
    fn as_erased_any_downcasts_to_concrete_type() {
        let a = make_ref(99);
        let concrete = a
            .as_erased_any()
            .downcast_ref::<TestResource>()
            .expect("downcast to the concrete resource type");
        assert_eq!(concrete.payload, 99);
    }

    /// `type_name` returns the name handed to `from_erased`.
    #[test]
    fn type_name_is_preserved() {
        let a = make_ref(0);
        assert_eq!(a.type_name(), "test::TestResource");
    }

    #[test]
    fn weak_erased_and_raw_ptr_round_trip() {
        let a = make_ref(123);
        assert_eq!(a.raw_ptr_address(), a.as_ptr() as usize);
        let weak = a.downgrade_erased();
        let upgraded =
            ResourceRef::from_weak_erased(&weak, a.type_name()).expect("upgrades while alive");
        assert!(a.ptr_eq(&upgraded));

        drop(a);
        drop(upgraded);
        assert!(ResourceRef::from_weak_erased(&weak, "test::TestResource").is_none());
    }
}
