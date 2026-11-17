//! One-shot handoff from fiber construction to the bootstrap BIF.
//!
//! A fiber is an ordinary BEAM process whose synthetic
//! `dreamvm_fiber:boot/1` entry calls [`fiber_bootstrap`]. The bootstrap removes
//! its prepared [`FiberFuture`] from this registry and returns it as a trap
//! future. Normal process return and exit handling then applies when the body
//! completes.
//!
//! # Why a token, not a pid
//!
//! A BIF function receives its arguments but not an ambient caller pid. The
//! spawn factory therefore deposits the prepared future under a one-shot token,
//! and the synthetic entry passes that token to the bootstrap BIF.
//!
//! # Thread confinement
//!
//! The registry is thread-local because a started [`FiberFuture`] is
//! thread-affine. Construction and bootstrap run on the owning scheduler
//! thread, making the handoff local without a shared mutex.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};

use crate::future::FiberFuture;

thread_local! {
    /// Built-but-not-yet-installed fibers, keyed by their one-shot deposit
    /// token. Populated by [`deposit_pending_fiber`], drained by
    /// [`fiber_bootstrap`] on the same scheduler thread.
    static PENDING_FIBERS: RefCell<HashMap<i64, FiberFuture>> =
        RefCell::new(HashMap::new());

    /// Per-thread monotonic token source. A fiber's deposit token only needs
    /// to be unique among the fibers pending on THIS thread (the map is
    /// thread-local), so a plain per-thread counter suffices.
    static NEXT_TOKEN: Cell<i64> = const { Cell::new(1) };
}

/// Highest deposit token issued before the counter restarts at `1`.
///
/// The token travels to [`fiber_bootstrap`] as an entry-point argument, so it
/// is installed as a resident small integer and read through the lexical
/// argument classifier. Values above the fixnum range are not small integers
/// as an `Int`, and the bootstrap would reject its own token. Bounding the
/// counter keeps the round trip total instead of relying on the counter never
/// getting there.
const MAX_TOKEN: i64 = dreamvm_term::fixnum::FIXNUM_MAX;

/// Deposit a built [`FiberFuture`] for the fiber process about to be spawned,
/// returning the one-shot `token` the synthetic entry (`dreamvm_fiber:boot/1`)
/// must pass as its argument so [`fiber_bootstrap`] can pop it.
///
/// Call on the owning scheduler thread before the fiber process runs its first
/// slot.
pub fn deposit_pending_fiber(fiber: FiberFuture) -> i64 {
    let token = NEXT_TOKEN.with(|c| {
        let t = c.get();
        // Restart at 1 rather than run past the fixnum range. Only uniqueness
        // among the fibers pending on THIS thread is required, and a pending
        // set that size cannot exist, so wrapping costs nothing.
        c.set(if t == MAX_TOKEN { 1 } else { t + 1 });
        t
    });
    PENDING_FIBERS.with(|m| {
        m.borrow_mut().insert(token, fiber);
    });
    token
}

/// Take (removing) the pending fiber deposited under `token`, or `None` if no
/// fiber is registered for it (a bootstrap-vs-spawn wiring bug).
pub fn take_pending_fiber(token: i64) -> Option<FiberFuture> {
    PENDING_FIBERS.with(|m| {
        let mut pending = m.borrow_mut();
        let fiber = pending.remove(&token);
        // The handoff is transient. Retaining an empty table would keep its
        // allocating VM charged until this scheduler thread exits.
        if pending.is_empty() {
            *pending = HashMap::new();
        }
        fiber
    })
}

/// The selected synthetic fiber-bootstrap BIF.
///
/// The argument stays in the running process's lexical BIF cohort. Only its
/// scalar deposit token crosses into the thread-local registry, and the
/// successful terminal transfers the already-owned future directly into the
/// scheduler trap holder. No resident word or compatibility `Term` is
/// projected from the call.
///
/// # Panics
///
/// Panics if the backend cannot install the bootstrap's reserved exception
/// terminal for a missing or invalid token, violating the admission contract.
pub fn fiber_bootstrap<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let token = match args.with_term_ref(0, |argument| argument.as_small()) {
        Ok(Some(token)) if args.len() == 1 => token,
        _ => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("the bootstrap installs one reserved exception terminal");
        }
    };
    match take_pending_fiber(token) {
        Some(fiber) => NativeOutcome::TrapFuture(Box::pin(fiber)),
        None => call
            .raise(ExceptionSpec::RustPanic)
            .expect("the bootstrap installs one reserved exception terminal"),
    }
}

const _: dreamvm_bif_traits::BifFn = fiber_bootstrap;

#[cfg(test)]
mod selected_tests {
    use super::*;
    use crate::channel;
    use dreamvm_bif_traits::{
        BifArgAccessRejection, NativeCallBackend, NativeCallBrand, RegionTermRefPairVisitor,
        RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_term::{
        PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
        RegionSetPinnedTerm, SchedulerTermLease, TermBuildRootMap, VmIdentityDomain,
        VmIdentityRuntimeOwner,
    };

    struct ResidentArg {
        owner: RegionSetOwner,
        lease: SchedulerTermLease,
        word: dreamvm_term::ExecutionWord,
    }

    impl TermScopeBackend for ResidentArg {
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
            _visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange {
                index: left.max(right),
                len: 1,
            })
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            if index == 0 {
                Ok(1)
            } else {
                Err(BifArgAccessRejection::OutOfRange { index, len: 1 })
            }
        }
    }

    #[derive(Default)]
    struct RecordingCall {
        exception: Option<ExceptionSpec>,
    }

    impl NativeCallBackend for RecordingCall {
        fn retain_pin(
            &mut self,
            _value: RegionSetPinnedTerm,
        ) -> Result<usize, dreamvm_bif_traits::NativeCallBackendRejection> {
            Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
        }

        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }

        fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
            false
        }

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: Vec<usize>,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), dreamvm_bif_traits::NativeCallBackendRejection> {
            Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
        }

        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            if value.is_some() || self.exception.is_some() {
                return false;
            }
            self.exception = Some(exception);
            true
        }
    }

    fn trivial_fiber() -> FiberFuture {
        let coroutine = crate::TestCoroutine::new(|_yielder, ()| {
            let _ = channel::take_resume();
            crate::future::selected_normal_completion()
        });
        FiberFuture::new(coroutine, "trivial".into())
    }

    fn small_arg(value: i64) -> ResidentArg {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.small(value)?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        ResidentArg { owner, lease, word }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum ObservedOutcome {
        Except,
        TrapFuture,
    }

    fn run(argument: &ResidentArg) -> (ObservedOutcome, Option<ExceptionSpec>) {
        let brand = NativeCallBrand::new();
        let mut backend = RecordingCall::default();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, argument));
        let outcome = {
            let mut call = NativeCall::from_backend(&brand, &mut backend);
            match fiber_bootstrap(&mut call, args) {
                NativeOutcome::Except(_) => ObservedOutcome::Except,
                NativeOutcome::TrapFuture(_) => ObservedOutcome::TrapFuture,
                NativeOutcome::Return(_)
                | NativeOutcome::YieldingBifStart(_)
                | NativeOutcome::MailboxAwaitStart(_)
                | NativeOutcome::ExitBuild(_)
                | NativeOutcome::NotHandled => {
                    panic!("the bootstrap returns only a trap or exception")
                }
            }
        };
        (outcome, backend.exception)
    }

    #[test]
    fn selected_bootstrap_transfers_the_future_once() {
        let token = deposit_pending_fiber(trivial_fiber());
        let argument = small_arg(token);
        let (outcome, exception) = run(&argument);
        assert_eq!(outcome, ObservedOutcome::TrapFuture);
        assert_eq!(exception, None);

        let (again, exception) = run(&argument);
        assert_eq!(again, ObservedOutcome::Except);
        assert_eq!(exception, Some(ExceptionSpec::RustPanic));
    }
}
