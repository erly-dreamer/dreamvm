//! Exact loaded-resource state for one linked-native call.
//!
//! The state here is workspace-internal plumbing. A linked Rustler call
//! needs the immutable resource registrations committed with its exact module
//! generation plus the VM's exact identity domain. Future resource allocation
//! and codecs can consult that capability without teaching the public BIF
//! environment about code-server ownership.
//!
//! Every relevant normal or admitted dirty boundary installs one logical frame. A
//! Rustler resource call pushes `Some(capability)`; a boundary without resource
//! authority pushes `None` when it must mask an active outer call. With no
//! active authority the `None` path stays direct, avoiding TLS writes for
//! ordinary native BIF traffic.
//!
//! # Rustler compatibility only
//!
//! Every public item in this module is interpreter/shim plumbing for Rustler
//! resources. It is not an ambient VM API. DREAM-native code should pass
//! [`crate::Resource<T>`], [`crate::ResourceRef`], or an explicit
//! [`crate::ResourceOwner`] through its own call context.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

use dreamvm_term::{Ref, VmIdentityDomain, VmIdentityError};

use crate::{NativeResourceSet, NativeResourceTypeLease};

thread_local! {
    static CALL_FRAMES: RefCell<Vec<Option<LoadedResourceCallCapability>>> =
        const { RefCell::new(Vec::new()) };
}

/// Immutable resource authority installed for one linked native call.
///
/// The module and set identify one committed code generation. The identity
/// domain is cloned from the same VM's ProcessState before the native body
/// receives its mutable environment. Retaining the domain, rather than only
/// its current wire atom, preserves exact same-VM minting authority across
/// distribution identity transitions.
/// Rustler compatibility capability; DREAM-native code should pass its
/// resource or owner capability explicitly.
#[doc(hidden)]
#[derive(Clone)]
pub struct LoadedResourceCallCapability {
    module: &'static str,
    resources: Arc<NativeResourceSet>,
    identity_domain: VmIdentityDomain,
    callback_allocation_gate: Option<NativeResourceTypeLease>,
}

impl LoadedResourceCallCapability {
    /// Build the Rustler resource capability resolved by the interpreter for
    /// an exact call.
    ///
    /// Compatibility-only constructor. Only interpreter dispatch should call
    /// it; DREAM-native code should pass resource capabilities explicitly.
    pub fn new(
        module: &'static str,
        resources: Arc<NativeResourceSet>,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        resources.domain().bind_identity_domain(&identity_domain);
        Self {
            module,
            resources,
            identity_domain,
            callback_allocation_gate: None,
        }
    }

    /// Build a destructor callback capability whose every resource allocation
    /// must revalidate one retained exact-generation lease.
    #[doc(hidden)]
    pub fn for_resource_callback(
        module: &'static str,
        resources: Arc<NativeResourceSet>,
        identity_domain: VmIdentityDomain,
        allocation_gate: NativeResourceTypeLease,
    ) -> Self {
        debug_assert!(Arc::ptr_eq(allocation_gate.resource_set(), &resources));
        resources.domain().bind_identity_domain(&identity_domain);
        Self {
            module,
            resources,
            identity_domain,
            callback_allocation_gate: Some(allocation_gate),
        }
    }

    /// Linked BEAM module whose exact generation owns this set.
    #[doc(hidden)]
    pub fn module(&self) -> &'static str {
        self.module
    }

    /// Exact committed generation set available to this call.
    pub fn resources(&self) -> &Arc<NativeResourceSet> {
        &self.resources
    }

    /// Exact VM identity domain used for resource-reference classification.
    #[doc(hidden)]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Mint one resource magic reference owned by this exact VM.
    ///
    /// The compatibility shim supplies the encoded magic-reference words, but
    /// cannot reconstruct VM ownership from a wire node name.
    #[doc(hidden)]
    pub fn mint_magic_ref(&self, words: [u32; 3]) -> Result<Ref, VmIdentityError> {
        self.identity_domain.mint_magic_ref(words)
    }

    /// Exact destructor generation that must admit each callback allocation.
    #[doc(hidden)]
    pub fn callback_allocation_gate(&self) -> Option<&NativeResourceTypeLease> {
        self.callback_allocation_gate.as_ref()
    }
}

impl std::fmt::Debug for LoadedResourceCallCapability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedResourceCallCapability")
            .field("module", &self.module)
            .field("resources", &self.resources)
            .field("wire_identity", &self.identity_domain.wire_identity())
            .field("callback_allocation_gate", &self.callback_allocation_gate)
            .finish()
    }
}

/// Clone the innermost loaded-resource call capability on this thread.
///
/// Returning an owned clone prevents a `RefCell` borrow from crossing into
/// native code or another lookup. A masking `None` frame is observed as no
/// capability; the search never falls through to an older outer frame.
/// Rustler compatibility seam; native code should use explicit resource
/// handles rather than query thread-local authority.
#[doc(hidden)]
pub fn current_loaded_resource_call() -> Option<LoadedResourceCallCapability> {
    CALL_FRAMES.with(|stack| stack.borrow().last().and_then(Clone::clone))
}

/// Run `body` with one explicit resource-authority frame installed.
///
/// `None` masks an active outer capability. When the top frame already has no
/// authority, no push/pop is necessary: that keeps unrelated ordinary native
/// calls off the TLS mutation path while preserving the same observation.
/// Rustler compatibility seam. Only interpreter dispatch should install this
/// scope; DREAM-native code should pass capabilities explicitly.
#[doc(hidden)]
pub fn with_loaded_resource_call<R>(
    frame: Option<LoadedResourceCallCapability>,
    body: impl FnOnce() -> R,
) -> R {
    let needs_frame = frame.is_some()
        || CALL_FRAMES.with(|stack| stack.borrow().last().is_some_and(Option::is_some));
    if !needs_frame {
        return body();
    }

    let guard = LoadedResourceCallGuard::install(frame);
    let result = body();
    drop(guard);
    result
}

struct LoadedResourceCallGuard {
    depth: usize,
    // A guard must be dropped on the thread whose TLS stack it modified.
    _thread_bound: PhantomData<Rc<()>>,
}

impl LoadedResourceCallGuard {
    fn install(frame: Option<LoadedResourceCallCapability>) -> Self {
        let depth = CALL_FRAMES.with(|stack| {
            let mut stack = stack.borrow_mut();
            let depth = stack.len();
            stack.push(frame);
            depth
        });
        Self {
            depth,
            _thread_bound: PhantomData,
        }
    }
}

impl Drop for LoadedResourceCallGuard {
    fn drop(&mut self) {
        CALL_FRAMES.with(|stack| {
            let mut stack = stack.borrow_mut();
            assert_eq!(
                stack.len(),
                self.depth + 1,
                "loaded-resource call scopes must leave in same-thread LIFO order"
            );
            let retired = stack.pop();
            if stack.is_empty() {
                *stack = Vec::new();
            }
            // Capability destruction can reenter native cleanup. Release the
            // TLS borrow before retiring its original generation and domain.
            drop(stack);
            drop(retired);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NativeResourceDomain, NativeResourceRegistration, NativeResourceTransaction};

    struct ResourceType;

    fn committed_set(module: &'static str, name: &'static str) -> Arc<NativeResourceSet> {
        let domain = Arc::new(NativeResourceDomain::new());
        let mut transaction = NativeResourceTransaction::new(module, "scope-test");
        transaction
            .register(NativeResourceRegistration::new::<ResourceType>().with_name(name))
            .expect("test registration");
        Arc::new(transaction.finish().bind_to_domain(domain, module))
    }

    fn capability(
        module: &'static str,
        resources: &Arc<NativeResourceSet>,
    ) -> LoadedResourceCallCapability {
        LoadedResourceCallCapability::new(module, Arc::clone(resources), VmIdentityDomain::new())
    }

    #[test]
    fn magic_reference_minting_retains_exact_vm_authority() {
        let resources = committed_set("mint", "mint-resource");
        let identity_domain = VmIdentityDomain::new();
        let foreign_domain = VmIdentityDomain::new();
        let capability =
            LoadedResourceCallCapability::new("mint", resources, identity_domain.clone());

        let reference = capability
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(91))
            .expect("active VM domain mints a resource reference");

        assert!(reference.local_parts(&identity_domain).is_some());
        assert!(reference.local_parts(&foreign_domain).is_none());
    }

    #[test]
    fn nested_frames_mask_and_restore_without_falling_through() {
        let old_a = committed_set("a", "a-old-resource");
        let current_a = committed_set("a", "a-current-resource");
        let current_b = committed_set("b", "b-current-resource");

        with_loaded_resource_call(Some(capability("a", &old_a)), || {
            let outer = current_loaded_resource_call().expect("outer old A");
            assert_eq!(outer.module(), "a");
            assert!(Arc::ptr_eq(outer.resources(), &old_a,));

            with_loaded_resource_call(Some(capability("b", &current_b)), || {
                let inner = current_loaded_resource_call().expect("inner B");
                assert_eq!(inner.module(), "b");
                assert!(Arc::ptr_eq(inner.resources(), &current_b,));

                // The interpreter resolves A-current before installing this
                // frame. TLS preserves only that exact call authority; it does
                // not search by module or choose code generations.
                with_loaded_resource_call(Some(capability("a", &current_a)), || {
                    let nested = current_loaded_resource_call().expect("nested current A");
                    assert_eq!(nested.module(), "a");
                    assert!(Arc::ptr_eq(nested.resources(), &current_a,));
                });

                with_loaded_resource_call(None, || {
                    assert!(current_loaded_resource_call().is_none());
                });
                assert_eq!(
                    current_loaded_resource_call().expect("B restored").module(),
                    "b"
                );
            });

            assert!(Arc::ptr_eq(
                current_loaded_resource_call()
                    .expect("old A restored")
                    .resources(),
                &old_a,
            ));
        });

        assert!(current_loaded_resource_call().is_none());
        CALL_FRAMES.with(|stack| assert_eq!(stack.borrow().capacity(), 0));
    }

    #[test]
    fn unwind_restores_outer_frame() {
        let outer = committed_set("outer-unwind", "outer-resource");
        let inner = committed_set("inner-unwind", "inner-resource");

        with_loaded_resource_call(Some(capability("outer-unwind", &outer)), || {
            let panic = std::panic::catch_unwind(|| {
                with_loaded_resource_call(Some(capability("inner-unwind", &inner)), || {
                    with_loaded_resource_call(None, || panic!("test unwind"))
                })
            });
            assert!(panic.is_err());
            assert!(Arc::ptr_eq(
                current_loaded_resource_call()
                    .expect("outer call restored")
                    .resources(),
                &outer,
            ));
        });
        assert!(current_loaded_resource_call().is_none());
        CALL_FRAMES.with(|stack| assert_eq!(stack.borrow().capacity(), 0));
    }

    #[test]
    fn frames_are_isolated_between_threads() {
        let main_set = committed_set("main-thread", "main-resource");
        let worker_set = committed_set("worker-thread", "worker-resource");

        with_loaded_resource_call(Some(capability("main-thread", &main_set)), || {
            let worker_set_for_thread = Arc::clone(&worker_set);
            std::thread::spawn(move || {
                assert!(current_loaded_resource_call().is_none());
                with_loaded_resource_call(
                    Some(capability("worker-thread", &worker_set_for_thread)),
                    || {
                        assert!(Arc::ptr_eq(
                            current_loaded_resource_call()
                                .expect("worker call")
                                .resources(),
                            &worker_set_for_thread,
                        ));
                    },
                );
                assert!(current_loaded_resource_call().is_none());
            })
            .join()
            .expect("worker thread");

            assert!(Arc::ptr_eq(
                current_loaded_resource_call()
                    .expect("main call remains installed")
                    .resources(),
                &main_set,
            ));
        });
    }
}
