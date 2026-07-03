//! `ErasedResource` and `ResourceRef` -- the term-layer resource types.
//!
//! These types live here (layer 4, `dreamvm-term`) so that `Repr::Resource(ResourceRef)`
//! can be added to the `Repr` enum without inverting the crate layering. The alternative
//! -- leaving `ResourceRef` in `dreamvm-resources` (layer 5) and depending on it from
//! `dreamvm-term` (layer 4) -- would create an upward dependency that violates ADR 0001.
//!
//! ## Architecture decision (P1, v0.4)
//!
//! `ErasedResource` is the minimal type-erased view that the term layer needs to
//! GC-trace resources: two methods (`is_closed` / `force_close`). Implementors live
//! in `dreamvm-resources`; that crate adds `dreamvm-term` as a dependency and
//! implements `ErasedResource` on its `ResourceInner<T>` from outside this crate.
//!
//! `ResourceRef` wraps an `Arc<dyn ErasedResource>` and is the handle stored in
//! `Repr::Resource`. The `from_erased` constructor is `pub` so `dreamvm-resources`
//! can call it from `Resource<T>::as_resource_ref()`.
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
/// `Arc::downcast`-ed to the concrete backing type -- the mechanism behind
/// `ResourceRef::clone_any_arc` and the typed `Resource<T>` decode (NIF-3). The
/// bound is free: every resource state is `'static`, so `Any` is already
/// auto-implemented for every existing implementor -- no implementor changes.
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
    /// OTP analog: `enif_get_resource` in `erl_nif.c` -- typed downcast from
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

/// A type-erased, reference-counted resource handle stored in `Repr::Resource`.
///
/// `ResourceRef` is the handle stored in `dreamvm_term::Repr::Resource`. It
/// erases the type `T` so that term-layer code (GC, distribution, BIF dispatch)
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
/// ## GC interaction
///
/// When the GC collects a `Term::Resource(ref)`:
///
/// 1. It calls the `ResourceDropHook::on_term_dropped` callback (if any),
///    which should call `ref.close()` to run the explicit-close path.
/// 2. It drops the `ResourceRef`, decrementing the `Arc` strong count.
/// 3. When the count reaches zero, `ResourceInner<T>`'s `Drop` runs.
///
/// ## Thread safety
///
/// `ResourceRef` is `Send + Sync` because `ErasedResource: Send + Sync`.
/// It can be cloned and sent across process boundaries.
///
/// ## BEAM semantics
///
/// Resources are opaque in BEAM: they compare by identity only (`=:=` is
/// pointer-equality on the underlying `Arc`). They are never serialised
/// through ETF; attempts to encode a `Resource` term raise an error.
/// OTP source: `enif_is_identical` in `erl_nif.c`.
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

    /// Arc pointer equality -- two `ResourceRef`s are identity-equal iff
    /// they point to the same `Arc` allocation.
    ///
    /// Used by `Term`'s `Eq` impl for `Repr::Resource`: BEAM resources
    /// compare equal iff they are the same resource instance.
    /// OTP source: `enif_is_identical` in `erl_nif.c` (pointer comparison).
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Return the inner Arc's pointer address as a thin `*const ()`.
    ///
    /// Used by `Term`'s `Ord` and `Hash` impls to give resources a
    /// deterministic total order / hash based on Arc identity. Avoids
    /// `Arc::clone` on the hot path (was a pair of atomic ref-count
    /// increments per cmp / hash; identity-only comparison doesn't
    /// need the inner alive any longer than `&self` already keeps it).
    #[doc(hidden)]
    pub fn as_ptr(&self) -> *const () {
        Arc::as_ptr(&self.inner) as *const ()
    }

    /// Return the inner `ErasedResource` as `&dyn Any` for typed downcast.
    ///
    /// Delegates to `ErasedResource::as_any`. BIF implementations use this to
    /// downcast a `Repr::Resource` term back to their concrete state type.
    ///
    /// OTP analog: `enif_get_resource` in `erl_nif.c`.
    pub fn as_erased_any(&self) -> &dyn Any {
        self.inner.as_any()
    }

    /// Clone the backing `Arc` upcast to `Arc<dyn Any + Send + Sync>`.
    ///
    /// Unlike [`as_erased_any`](Self::as_erased_any) (a borrow), this yields an
    /// **owned** `Arc` that can be `Arc::downcast`-ed to the concrete backing
    /// type, recovering a typed owning handle that shares this allocation.
    /// `dreamvm_resources::Resource::<T>::from_resource_ref` uses it to rebuild
    /// a `Resource<T>` from a resource term (the typed-decode path, NIF-3).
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
}
