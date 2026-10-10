//! Opaque ownership boundary for one VM-local native-code service.
//!
//! The concrete text store stays in its backend crate. This module gives the
//! shared VM environment one move-only owner that can close that backend and
//! retain the exact finalized native-text plan without exposing lookup,
//! artifact, address, binding, publication, or invocation authority.

use std::fmt;
use std::sync::Arc;

use crate::VmNativeTextPlan;

/// Private provenance shared only by the two halves of one VM construction.
///
/// This is intentionally not a semantic VM identity. It has no equality,
/// hashing, display, serialization, or query surface. The two opaque wrappers
/// below can only be created together by [`NativeCodeServiceFactory::build`].
struct NativeCodeServicePairing;

/// Backend half of one native-code service/code-server pairing.
///
/// The value is move-only and grants no store or publication operation. A
/// concrete backend retains it solely so a future committed-generation
/// capability can prove that it came from this service's exact code server.
#[doc(hidden)]
pub struct NativeCodeBackendWitness {
    _pairing: Arc<NativeCodeServicePairing>,
}

/// One-shot owner-to-code-server construction grant for one VM.
///
/// The grant is not cloneable. Consuming it creates the code-server witness;
/// dropping it creates no generation or publication authority.
#[doc(hidden)]
pub struct NativeCodeCodeServerGrant {
    pairing: Arc<NativeCodeServicePairing>,
}

impl NativeCodeCodeServerGrant {
    /// Consume this one-shot grant into the code server's retained witness.
    #[doc(hidden)]
    pub fn into_witness(self) -> NativeCodeCodeServerWitness {
        NativeCodeCodeServerWitness {
            _pairing: self.pairing,
        }
    }
}

/// Move-only request for joining backend service provenance to a generation.
///
/// This retains construction provenance only. It authorizes no product,
/// semantic IR, module generation, binding publication or native invocation.
/// Refusal returns this exact request without allocating or cloning it.
#[doc(hidden)]
pub struct NativeCodeGenerationJoinRequest {
    pairing: Arc<NativeCodeServicePairing>,
}

impl NativeCodeBackendWitness {
    /// Prepare one provenance request from this backend's actual service half.
    /// The code server must join it again at final generation admission.
    #[doc(hidden)]
    pub fn prepare_generation_join(&self) -> NativeCodeGenerationJoinRequest {
        NativeCodeGenerationJoinRequest {
            pairing: Arc::clone(&self._pairing),
        }
    }
}

/// Code-server half of one native-code service construction pair.
///
/// This move-only value is construction provenance, not a VM identifier. It
/// has no equality, query, serialization, or reconstruction surface.
#[doc(hidden)]
pub struct NativeCodeCodeServerWitness {
    _pairing: Arc<NativeCodeServicePairing>,
}

impl NativeCodeCodeServerWitness {
    /// Join a move-only request to this exact construction's code-server half.
    ///
    /// # Errors
    /// Returns the original request when it belongs to another service.
    #[doc(hidden)]
    pub fn join_backend_request(
        &self,
        request: NativeCodeGenerationJoinRequest,
    ) -> Result<NativeCodeGenerationJoinRequest, NativeCodeGenerationJoinRequest> {
        if Arc::ptr_eq(&self._pairing, &request.pairing) {
            Ok(request)
        } else {
            Err(request)
        }
    }
}

/// Backend lifecycle hidden behind one VM-local native-code owner.
///
/// This is a composition seam, not a service API. Implementations can only
/// receive the one-way close notification used during VM teardown.
#[doc(hidden)]
pub trait NativeCodeServiceLifecycle: Send + Sync + 'static {
    /// Seal new work and terminalize work already admitted by this service.
    fn begin_close(&self);
}

/// Construction seam supplied by the selected native-code backend.
///
/// The factory is reusable because one application image may construct
/// multiple independent VMs. Every call must return a new backend lifetime.
#[doc(hidden)]
pub trait NativeCodeServiceBackendFactory: Send + Sync + 'static {
    /// Construct one concrete service around this VM's exact finalized plan.
    fn build(
        &self,
        plan: Arc<VmNativeTextPlan>,
        witness: NativeCodeBackendWitness,
    ) -> Box<dyn NativeCodeServiceLifecycle>;
}

/// Cloneable application-composition input for constructing per-VM services.
///
/// Cloning this value clones only the stateless construction policy. It never
/// clones a service, store, worker, artifact, or VM-local accounting scope.
#[derive(Clone)]
pub struct NativeCodeServiceFactory {
    backend: Arc<dyn NativeCodeServiceBackendFactory>,
}

impl NativeCodeServiceFactory {
    /// Erase one backend factory behind the lower-layer construction seam.
    #[doc(hidden)]
    pub fn new(backend: impl NativeCodeServiceBackendFactory) -> Self {
        Self {
            backend: Arc::new(backend),
        }
    }

    /// Construct the sole move-only owner for one VM.
    #[doc(hidden)]
    pub fn build(&self, plan: VmNativeTextPlan) -> NativeCodeServiceOwner {
        let plan = Arc::new(plan);
        let pairing = Arc::new(NativeCodeServicePairing);
        let lifecycle = self.backend.build(
            Arc::clone(&plan),
            NativeCodeBackendWitness {
                _pairing: Arc::clone(&pairing),
            },
        );
        NativeCodeServiceOwner {
            plan,
            lifecycle,
            code_server_grant: Some(NativeCodeCodeServerGrant { pairing }),
            close_started: false,
        }
    }
}

impl fmt::Debug for NativeCodeServiceFactory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeCodeServiceFactory")
            .finish_non_exhaustive()
    }
}

/// Sole VM-local owner of one opaque native-code service lifetime.
///
/// This value is deliberately not `Clone`. Scheduler siblings share it only
/// by sharing their `Environment`. The only exposed data is the immutable
/// finalized plan retained for diagnostics and exact identity checks.
pub struct NativeCodeServiceOwner {
    plan: Arc<VmNativeTextPlan>,
    lifecycle: Box<dyn NativeCodeServiceLifecycle>,
    code_server_grant: Option<NativeCodeCodeServerGrant>,
    close_started: bool,
}

impl NativeCodeServiceOwner {
    /// Borrow the exact runtime identity and selected limits for this VM.
    #[doc(hidden)]
    pub fn plan(&self) -> &Arc<VmNativeTextPlan> {
        &self.plan
    }

    /// Take the sole code-server construction grant for this service.
    ///
    /// The shared VM environment calls this exactly once before storing the
    /// move-only owner. A repeated call returns `None`; it cannot create a
    /// second code-server witness for the same service.
    #[doc(hidden)]
    pub fn take_code_server_grant(&mut self) -> Option<NativeCodeCodeServerGrant> {
        self.code_server_grant.take()
    }

    /// Begin the one-way service close before other VM-owned domains close.
    ///
    /// Repeated calls are no-ops at this owner boundary. The concrete backend
    /// must independently preserve idempotence because its own `Drop` is also
    /// a fail-safe close path.
    #[doc(hidden)]
    pub fn begin_close(&mut self) {
        if self.close_started {
            return;
        }
        self.close_started = true;
        self.lifecycle.begin_close();
    }

    /// Consume and fully drop this service lifetime after sealing admission.
    ///
    /// Concrete backends use their `Drop` path to join bounded workers and
    /// release every store, artifact, waiter outcome, and accounting owner.
    #[doc(hidden)]
    pub fn close(mut self) {
        self.begin_close();
    }
}

impl fmt::Debug for NativeCodeServiceOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeCodeServiceOwner")
            .field("plan", &self.plan)
            .field("close_started", &self.close_started)
            .finish_non_exhaustive()
    }
}

impl Drop for NativeCodeServiceOwner {
    fn drop(&mut self) {
        self.begin_close();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::{Fingerprint, RuntimeIdentity, VmNativeTextPlanExpectation};

    #[derive(Clone)]
    struct CountingFactory {
        builds: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        witnesses: Arc<Mutex<Vec<NativeCodeBackendWitness>>>,
    }

    struct CountingLifecycle {
        closes: Arc<AtomicUsize>,
    }

    impl NativeCodeServiceBackendFactory for CountingFactory {
        fn build(
            &self,
            _plan: Arc<VmNativeTextPlan>,
            witness: NativeCodeBackendWitness,
        ) -> Box<dyn NativeCodeServiceLifecycle> {
            self.builds.fetch_add(1, Ordering::Relaxed);
            self.witnesses
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(witness);
            Box::new(CountingLifecycle {
                closes: Arc::clone(&self.closes),
            })
        }
    }

    impl NativeCodeServiceLifecycle for CountingLifecycle {
        fn begin_close(&self) {
            self.closes.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn plan() -> VmNativeTextPlan {
        let runtime = RuntimeIdentity {
            otp_release: "28".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: Fingerprint::new([1; 32]),
            bif_abi: Fingerprint::new([2; 32]),
        };
        VmNativeTextPlanExpectation::new(runtime.clone(), BTreeSet::new())
            .bind_runtime("28", "test", BTreeMap::new())
            .finalize(BTreeSet::new(), runtime.helper_abi, runtime.bif_abi)
            .expect("exact runtime produces a plan")
    }

    #[test]
    fn factory_builds_independent_move_only_owners_and_drop_closes_once() {
        let builds = Arc::new(AtomicUsize::new(0));
        let closes = Arc::new(AtomicUsize::new(0));
        let witnesses = Arc::new(Mutex::new(Vec::new()));
        let factory = NativeCodeServiceFactory::new(CountingFactory {
            builds: Arc::clone(&builds),
            closes: Arc::clone(&closes),
            witnesses: Arc::clone(&witnesses),
        });

        let mut first = factory.build(plan());
        let mut second = factory.build(plan());
        assert_eq!(builds.load(Ordering::Relaxed), 2);
        assert!(!Arc::ptr_eq(first.plan(), second.plan()));

        let first_grant = first
            .take_code_server_grant()
            .expect("first owner retains one construction grant");
        assert!(first.take_code_server_grant().is_none());
        let second_grant = second
            .take_code_server_grant()
            .expect("second owner retains a distinct construction grant");
        let first_code_server = first_grant.into_witness();
        let second_code_server = second_grant.into_witness();
        let witnesses = witnesses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(Arc::ptr_eq(
            &witnesses[0]._pairing,
            &first_code_server._pairing,
        ));
        assert!(!Arc::ptr_eq(
            &witnesses[0]._pairing,
            &second_code_server._pairing,
        ));
        assert!(Arc::ptr_eq(
            &witnesses[1]._pairing,
            &second_code_server._pairing,
        ));
        assert!(!Arc::ptr_eq(
            &witnesses[1]._pairing,
            &first_code_server._pairing,
        ));
        drop(witnesses);
        drop(first_code_server);
        drop(second_code_server);

        first.begin_close();
        first.begin_close();
        assert_eq!(closes.load(Ordering::Relaxed), 1);
        drop(first);
        assert_eq!(closes.load(Ordering::Relaxed), 1);
        drop(second);
        assert_eq!(closes.load(Ordering::Relaxed), 2);
    }
}
