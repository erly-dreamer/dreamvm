//! Rustler resource values backed by DREAM's immutable native allocations.

use std::ops::Deref;
use std::sync::Arc;

use dreamvm_resources::{
    ErasedNativeResource, LoadedResourceCallCapability, NativeResourceArc,
    current_loaded_resource_call,
};
use dreamvm_term::{MagicPayload, Term as RawTerm};

use crate::{Decoder, Encoder, Env, Error, NifResult, Resource, Term};

/// A shared Rust resource that can also be owned by BEAM terms.
///
/// `ResourceArc<T>` behaves like an immutable [`Arc`]: cloning the handle does
/// not clone `T`, and [`Deref`] lends `&T`. Put a `Mutex`, `RwLock`, or atomic
/// inside `T` when the resource needs mutation.
///
/// Construction is available while a normal or admitted dirty NIF call from
/// the resource's registered module generation is running. A resource
/// destructor may also construct a resource while its retained exact generation
/// remains searchable and the VM is running. ERTS defines no supported resource
/// allocation behavior in its load/upgrade contexts; DREAM vetoes an attempted
/// allocation in its Rustler load callback. Encoding may occur from any later
/// loaded-resource call in the same DREAM VM. Decoding is stricter: the current
/// module generation must own the exact registered resource type.
///
/// After the final Rust or BEAM owner releases the allocation, DREAM queues a
/// custom destructor or non-trivial ordinary Rust `Drop` as scheduler
/// auxiliary work. A custom destructor receives a fresh no-caller [`Env`]
/// immediately before ordinary `Drop`.
///
/// # Panics
///
/// [`new`](Self::new) panics outside a scoped loaded-resource NIF call or
/// destructor (including during DREAM's Rustler module-load callback), or when
/// `T` was not registered by that exact module generation. Destructor-time
/// construction also panics after that callback's generation is unlinked. It
/// panics when the VM is stopping or its finalizer admission/storage bound is
/// exhausted. Encoding panics outside such a scoped call or when the
/// destination belongs to another DREAM VM.
pub struct ResourceArc<T>
where
    T: Resource,
{
    allocation: NativeResourceArc<T>,
}

// Upstream Rustler's raw resource pointer is `RefUnwindSafe`, which lets a
// `ResourceArc` use the ordinary blanket NIF return conversion even when `T`
// contains a mutex or atomics. DREAM's handle is an immutable Arc owner: an
// unwind cannot invalidate the allocation or its exact type lease, and any
// interior-mutability poison semantics remain owned by `T` itself.
impl<T> std::panic::RefUnwindSafe for ResourceArc<T> where T: Resource {}

impl<T> ResourceArc<T>
where
    T: Resource,
{
    /// Store `data` in a new resource allocation owned by the current module
    /// generation.
    ///
    /// Types with a custom destructor or ordinary Rust drop glue reserve one
    /// of this VM's 1,048,576 finalizer permits. Exhaustion or VM shutdown panics,
    /// matching this high-level constructor's existing fail-loud contract.
    pub fn new(data: T) -> Self {
        if crate::init_resource_allocation::mark_attempt() {
            panic!("rustler::ResourceArc::new is not allowed during a NIF load callback");
        }
        let capability = current_capability("rustler::ResourceArc::new");
        let lease = capability.resources().lease_for::<T>().unwrap_or_else(|| {
            panic!(
                "rustler::ResourceArc::new requires its Rust type to be registered in the current module generation"
            )
        });
        let counter = dreamvm_term::next_ref_counter();
        let (low, high) = dreamvm_term::ref_counter_words(counter);
        let reference = erly_symbols::Ref::new(capability.local_node().clone(), 0, &[low, high, 0])
            .expect("three reference words are always valid");
        let reference = dreamvm_term::Ref::new(reference);
        let allocation = if let Some(callback_gate) = capability.callback_allocation_gate() {
            NativeResourceArc::new_from_callback(data, lease, callback_gate, reference)
        } else {
            NativeResourceArc::new(data, lease, reference)
        }
        .unwrap_or_else(|error| panic!("rustler::ResourceArc allocation failed: {error}"));
        Self { allocation }
    }

    fn from_term(term: Term<'_>) -> NifResult<Self> {
        matching_resource::<T>(term)
            .and_then(|allocation| allocation.downcast::<T>().ok())
            .map(|allocation| Self { allocation })
            .ok_or(Error::BadArg)
    }

    fn as_term<'call>(&self, env: Env<'call>) -> Term<'call> {
        let capability = current_capability("rustler::ResourceArc encoding");
        assert!(
            self.allocation
                .lease()
                .belongs_to_domain(capability.resources()),
            "rustler::ResourceArc cannot be encoded into another DREAM VM"
        );
        let owner = Arc::new(NativeResourceTermOwner(self.allocation.erase()));
        Term::from_raw(
            env,
            RawTerm::magic_reference(
                self.allocation.reference().clone(),
                MagicPayload::new(owner),
            ),
        )
    }
}

impl<T> Deref for ResourceArc<T>
where
    T: Resource,
{
    type Target = T;

    fn deref(&self) -> &T {
        &self.allocation
    }
}

impl<T> Clone for ResourceArc<T>
where
    T: Resource,
{
    fn clone(&self) -> Self {
        Self {
            allocation: self.allocation.clone(),
        }
    }
}

impl<T> From<T> for ResourceArc<T>
where
    T: Resource,
{
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> Encoder for ResourceArc<T>
where
    T: Resource,
{
    fn encode<'call>(&self, env: Env<'call>) -> Term<'call> {
        self.as_term(env)
    }
}

impl<'call, T> Decoder<'call> for ResourceArc<T>
where
    T: Resource + 'call,
{
    fn decode(term: Term<'call>) -> NifResult<Self> {
        Self::from_term(term)
    }
}

impl<'call, T> Decoder<'call> for &'call T
where
    T: Resource + 'call,
{
    fn decode(term: Term<'call>) -> NifResult<Self> {
        term.try_get_resource::<T>().ok_or(Error::BadArg)
    }
}

pub(crate) fn borrow_resource<'call, T>(term: Term<'call>) -> Option<&'call T>
where
    T: Resource + 'call,
{
    matching_resource::<T>(term)?.downcast_ref::<T>().ok()
}

fn matching_resource<'call, T>(term: Term<'call>) -> Option<&'call ErasedNativeResource>
where
    T: Resource + 'call,
{
    let capability = current_loaded_resource_call()?;
    let expected = capability.resources().lease_for::<T>()?;
    let owner = term
        .raw()
        .magic_payload()?
        .downcast_ref::<NativeResourceTermOwner>()?;
    expected.same_type(owner.0.lease()).then_some(&owner.0)
}

fn current_capability(operation: &str) -> LoadedResourceCallCapability {
    current_loaded_resource_call()
        .unwrap_or_else(|| panic!("{operation} requires a scoped loaded-resource NIF call"))
}

struct NativeResourceTermOwner(ErasedNativeResource);

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::cell::RefCell;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use dreamvm_resources::{
        NativeResourceDomain, NativeResourceRegistration, NativeResourceSet,
        NativeResourceTransaction, with_loaded_resource_call,
    };

    use super::*;
    use crate::{TermType, TimesliceCapability, with_term_call};

    struct TestTimeslice;

    impl TimesliceCapability for TestTimeslice {
        fn consume_timeslice(&self, _percent: i32) -> bool {
            false
        }
    }

    #[derive(Debug)]
    struct Counter {
        value: AtomicUsize,
    }

    impl Resource for Counter {}

    struct Other;

    impl Resource for Other {}

    struct DropProbe {
        drops: Arc<AtomicUsize>,
    }

    impl Resource for DropProbe {}

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn bound_set<T: Resource>(
        domain: &Arc<NativeResourceDomain>,
        module: &'static str,
        name: &'static str,
    ) -> Arc<NativeResourceSet> {
        let mut transaction = NativeResourceTransaction::new(module, "resource-tests");
        transaction
            .register(NativeResourceRegistration::new::<T>().with_name(name))
            .unwrap();
        Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(domain), module),
        )
    }

    fn bound_pair(
        domain: &Arc<NativeResourceDomain>,
        module: &'static str,
    ) -> Arc<NativeResourceSet> {
        let mut transaction = NativeResourceTransaction::new(module, "resource-tests");
        transaction
            .register(NativeResourceRegistration::new::<Counter>().with_name("counter"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<Other>().with_name("other"))
            .unwrap();
        Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(domain), module),
        )
    }

    fn capability(
        module: &'static str,
        resources: Arc<NativeResourceSet>,
    ) -> LoadedResourceCallCapability {
        LoadedResourceCallCapability::new(
            module,
            resources,
            erly_symbols::Atom::known("resource-tests@localhost"),
        )
    }

    fn encode<T: Resource>(
        capability: &LoadedResourceCallCapability,
        resource: &ResourceArc<T>,
    ) -> RawTerm {
        with_loaded_resource_call(Some(capability.clone()), || {
            with_term_call(&TestTimeslice, |env| resource.encode(env))
        })
    }

    fn inspect(
        capability: &LoadedResourceCallCapability,
        raw: RawTerm,
        body: impl for<'call> FnOnce(Term<'call>),
    ) {
        with_loaded_resource_call(Some(capability.clone()), || inspect_current(raw, body));
    }

    fn inspect_current(raw: RawTerm, body: impl for<'call> FnOnce(Term<'call>)) {
        with_term_call(&TestTimeslice, |env| {
            let term = Term::from_raw(env, raw);
            body(term);
            term
        });
    }

    #[test]
    fn new_from_clone_and_deref_share_one_allocation() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );

        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::from(Counter {
                value: AtomicUsize::new(7),
            })
        });
        let cloned = resource.clone();

        assert_eq!(resource.value.load(Ordering::SeqCst), 7);
        assert!(resource.allocation.same_allocation(&cloned.allocation));
        assert_eq!(
            resource.allocation.reference(),
            cloned.allocation.reference()
        );
    }

    #[test]
    fn resource_terms_keep_stable_reference_identity_and_safe_classification() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(11),
            })
        });
        let distinct = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(11),
            })
        });

        let first = encode(&call, &resource);
        let second = encode(&call, &resource.clone());
        let distinct_term = encode(&call, &distinct);
        assert_eq!(first, second);
        assert_ne!(first, distinct_term);
        let mut first_hash = DefaultHasher::new();
        first.hash(&mut first_hash);
        let mut second_hash = DefaultHasher::new();
        second.hash(&mut second_hash);
        assert_eq!(first_hash.finish(), second_hash.finish());
        let mut keys = std::collections::HashMap::new();
        keys.insert(first.clone(), "shared");
        assert_eq!(keys.get(&second), Some(&"shared"));
        assert!(!keys.contains_key(&distinct_term));

        inspect(&call, first, |term| {
            assert!(term.is_ref());
            assert_eq!(term.get_type(), TermType::Ref);
            assert_eq!(
                term.try_get_resource::<Counter>()
                    .unwrap()
                    .value
                    .load(Ordering::SeqCst),
                11
            );
        });
    }

    #[test]
    fn owned_and_borrowed_decoders_enforce_the_exact_registered_type() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability("resource_mod", bound_pair(&domain, "resource_mod"));
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(3),
            })
        });
        let raw = encode(&call, &resource);
        let decoded = RefCell::new(None);

        inspect(&call, raw, |term| {
            let borrowed = <&Counter>::decode(term).unwrap();
            borrowed.value.fetch_add(4, Ordering::SeqCst);
            assert!(term.try_get_resource::<Other>().is_none());
            assert!(matches!(
                ResourceArc::<Other>::decode(term),
                Err(Error::BadArg)
            ));
            decoded.replace(Some(ResourceArc::<Counter>::decode(term).unwrap()));
        });

        let decoded = decoded.into_inner().unwrap();
        assert_eq!(decoded.value.load(Ordering::SeqCst), 7);
        assert!(resource.allocation.same_allocation(&decoded.allocation));
    }

    #[test]
    fn decoding_rejects_ordinary_magic_and_legacy_resource_terms() {
        struct Unrelated;

        struct Legacy {
            closed: AtomicBool,
        }

        impl dreamvm_term::ErasedResource for Legacy {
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

        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );
        let node = erly_symbols::Atom::known("resource-tests@localhost");
        let reference =
            dreamvm_term::Ref::new(erly_symbols::Ref::new(node.clone(), 0, &[1, 2, 3]).unwrap());
        let ordinary = RawTerm::reference(reference.clone());
        let unrelated = RawTerm::magic_reference(reference, MagicPayload::new(Arc::new(Unrelated)));
        let legacy = RawTerm::resource(dreamvm_term::ResourceRef::from_erased(
            Arc::new(Legacy {
                closed: AtomicBool::new(false),
            }),
            "legacy",
        ));

        for raw in [ordinary, unrelated] {
            inspect(&call, raw, |term| {
                assert!(term.try_get_resource::<Counter>().is_none());
                assert!(matches!(
                    ResourceArc::<Counter>::decode(term),
                    Err(Error::BadArg)
                ));
            });
        }

        inspect(&call, legacy, |term| {
            assert!(term.is_ref());
            assert_eq!(term.get_type(), TermType::Ref);
            assert!(term.try_get_resource::<Counter>().is_none());
            assert!(matches!(
                ResourceArc::<Counter>::decode(term),
                Err(Error::BadArg)
            ));
        });
    }

    #[test]
    fn generation_and_vm_rules_match_allocation_encode_and_decode_contracts() {
        let first_domain = Arc::new(NativeResourceDomain::new());
        let second_domain = Arc::new(NativeResourceDomain::new());
        let old = capability(
            "resource_mod",
            bound_set::<Counter>(&first_domain, "resource_mod", "counter"),
        );
        let replacement = capability(
            "resource_mod",
            bound_set::<Counter>(&first_domain, "resource_mod", "counter"),
        );
        let foreign = capability(
            "resource_mod",
            bound_set::<Counter>(&second_domain, "resource_mod", "counter"),
        );
        let resource = with_loaded_resource_call(Some(old.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(5),
            })
        });
        let raw = encode(&old, &resource);

        inspect(&old, raw.clone(), |term| {
            assert!(ResourceArc::<Counter>::decode(term).is_ok());
        });
        let reencoded = encode(&replacement, &resource);
        inspect(&replacement, reencoded, |term| {
            assert!(ResourceArc::<Counter>::decode(term).is_err());
        });
        inspect(&foreign, raw, |term| {
            assert!(ResourceArc::<Counter>::decode(term).is_err());
        });
        let foreign_encode =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| encode(&foreign, &resource)));
        assert!(foreign_encode.is_err());
    }

    #[test]
    fn nested_resource_call_scopes_mask_and_restore_exact_authority() {
        let first_domain = Arc::new(NativeResourceDomain::new());
        let second_domain = Arc::new(NativeResourceDomain::new());
        let old = capability(
            "resource_mod",
            bound_set::<Counter>(&first_domain, "resource_mod", "counter"),
        );
        let replacement = capability(
            "resource_mod",
            bound_set::<Counter>(&first_domain, "resource_mod", "counter"),
        );
        let foreign = capability(
            "other_mod",
            bound_set::<Counter>(&second_domain, "other_mod", "counter"),
        );
        let resource = with_loaded_resource_call(Some(old.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(9),
            })
        });
        let raw = encode(&old, &resource);

        with_loaded_resource_call(Some(old.clone()), || {
            inspect_current(raw.clone(), |term| {
                assert!(term.try_get_resource::<Counter>().is_some())
            });
            with_loaded_resource_call(Some(foreign.clone()), || {
                inspect_current(raw.clone(), |term| {
                    assert!(term.try_get_resource::<Counter>().is_none())
                });
            });
            with_loaded_resource_call(Some(replacement.clone()), || {
                inspect_current(raw.clone(), |term| {
                    assert!(term.try_get_resource::<Counter>().is_none())
                });
            });
            with_loaded_resource_call(None, || {
                inspect_current(raw.clone(), |term| {
                    assert!(term.try_get_resource::<Counter>().is_none())
                });
            });
            inspect_current(raw, |term| {
                assert!(term.try_get_resource::<Counter>().is_some())
            });
        });
    }

    #[test]
    fn final_typed_or_term_owner_drops_the_payload_exactly_once() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<DropProbe>(&domain, "resource_mod", "drop-probe"),
        );
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(DropProbe {
                drops: Arc::clone(&drops),
            })
        });
        let raw = encode(&call, &resource);
        let decoded = RefCell::new(None);
        inspect(&call, raw.clone(), |term| {
            decoded.replace(Some(ResourceArc::<DropProbe>::decode(term).unwrap()));
        });
        let decoded = decoded.into_inner().unwrap();

        drop(resource);
        drop(raw);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(decoded);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn construction_requires_exact_scoped_registration() {
        assert!(std::panic::catch_unwind(|| ResourceArc::new(Other)).is_err());

        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );
        assert!(
            std::panic::catch_unwind(|| {
                with_loaded_resource_call(Some(call), || ResourceArc::new(Other))
            })
            .is_err()
        );
    }
}
