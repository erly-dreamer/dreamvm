//! Adapt a stackful coroutine to DREAM's trap-future interface.
//!
//! # Safety
//!
//! A corosensei [`Coroutine`] is not `Send`, while the scheduler's trap slot
//! requires `Send + 'static`. [`FiberFuture`] supplies a narrow `Send`
//! implementation under these invariants:
//!
//! - The first poll records the owning thread. Every later poll happens on that
//!   thread because a scheduler does not migrate a process carrying a fiber.
//! - Runtime assembly moves the complete unclaimed scheduler to its final owner
//!   thread before any slot can poll a fiber.
//! - Process exit and VM teardown normally drop a started fiber on its owning
//!   scheduler thread.
//! - Values held across a suspension are owned; no process-heap borrow enters
//!   the coroutine stack.
//!
//! Poll performs a release-build thread check before touching a started
//! coroutine. If safe external code nevertheless moves a started future and
//! drops it on another thread, [`Drop`] deliberately leaks the coroutine stack
//! instead of running thread-affine destructors there. This containment makes
//! the `Send` implementation sound for all safe callers; the scheduler's normal
//! same-thread teardown still runs those destructors. An unpolled coroutine has
//! no live user stack and records its thread when first polled.
//! Thread pinning is required because a stackful body may hold `!Send` values,
//! such as `Rc`, across a suspension.
//!
//! The `unsafe_code` relaxation this module needs is written on its declaration
//! in `lib.rs`, so the crate root stays the ledger of which modules may contain
//! unsafe.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::thread::ThreadId;

use corosensei::stack::DefaultStack;
use corosensei::{Coroutine, CoroutineResult};

use dreamvm_error::{
    Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe, TrapCompletion,
};

use dreamvm_term::OwnedBinaryBytes;

use dreamvm_term::VmIdentityDomain;

use crate::channel;
use crate::handle::Fiber;

/// The default fiber stack size: 1 MiB.
///
/// `ProcessSpec::fiber` uses this value unless its `stack_size` builder
/// overrides it.
pub const DEFAULT_STACK_BYTES: usize = 1024 * 1024;

/// Maximum number of `DEFAULT_STACK_BYTES` stacks cached per scheduler thread.
const DEFAULT_STACK_POOL_CAP: usize = 8;

thread_local! {
    // Stack mappings are reusable, but the cache metadata must not retain a
    // Vec allocation charged to whichever VM first recycled a stack here.
    static DEFAULT_STACK_POOL: std::cell::RefCell<[Option<DefaultStack>; DEFAULT_STACK_POOL_CAP]> =
        const { std::cell::RefCell::new([const { None }; DEFAULT_STACK_POOL_CAP]) };
}

fn take_or_alloc_stack(stack_bytes: usize) -> std::io::Result<DefaultStack> {
    if stack_bytes == DEFAULT_STACK_BYTES
        && let Some(stack) = DEFAULT_STACK_POOL
            .with(|pool| pool.borrow_mut().iter_mut().rev().find_map(Option::take))
    {
        return Ok(stack);
    }
    DefaultStack::new(stack_bytes)
}

fn recycle_stack(stack_bytes: usize, stack: DefaultStack) {
    if stack_bytes != DEFAULT_STACK_BYTES {
        drop(stack);
        return;
    }
    let _ = DEFAULT_STACK_POOL.try_with(|pool| {
        if let Ok(mut pool) = pool.try_borrow_mut()
            && let Some(slot) = pool.iter_mut().find(|slot| slot.is_none())
        {
            *slot = Some(stack);
        }
    });
}

/// Pre-initialization panic callback carrying bounded reason bytes for later
/// destination construction.
pub type FiberPreAckFault = Box<dyn FnOnce(Vec<u8>) + Send>;

pub(crate) type FiberFutureOutput = TrapCompletion;

enum FiberResumeResult {
    ReturnNormal,
    RaiseRustPanic(Vec<u8>),
}

struct FiberResumeRecipe {
    result: FiberResumeResult,
}

impl FiberResumeRecipe {
    fn rust_panic(message: &str) -> Self {
        Self {
            result: FiberResumeResult::RaiseRustPanic(
                dreamvm_resources::native_panic::truncate_panic_message(message)
                    .as_bytes()
                    .to_vec(),
            ),
        }
    }
}

impl ResumeRecipe for FiberResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.result {
            FiberResumeResult::ReturnNormal => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                let normal = builder.atom(erly_symbols::Atom::known("normal"))?;
                builder.select_result(normal)
            }),
            FiberResumeResult::RaiseRustPanic(message) => {
                context.raise_term(Class::Exit, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let tag = builder.atom(erly_symbols::Atom::known("rust_panic"))?;
                    let message = builder.binary(OwnedBinaryBytes::from_vec(message))?;
                    let reason = builder.tuple(&[tag, message])?;
                    builder.select_result(reason)
                })
            }
        }
    }
}

/// Construct the selected normal fiber terminal without a resident word.
#[doc(hidden)]
pub fn selected_normal_completion() -> TrapCompletion {
    TrapCompletion::Resume(Box::new(FiberResumeRecipe {
        result: FiberResumeResult::ReturnNormal,
    }))
}

/// Construct the scheduler terminal for a coroutine suspension without a desire.
#[doc(hidden)]
pub fn selected_protocol_fault_completion() -> TrapCompletion {
    TrapCompletion::Resume(Box::new(FiberResumeRecipe::rust_panic(
        "fiber suspended without a park desire",
    )))
}

type FiberCoroutine = Coroutine<(), (), TrapCompletion>;

/// A yielder wrapper for scheduler integration tests that unwinds when cancelled.
#[doc(hidden)]
pub struct TestYielder<'y>(&'y corosensei::Yielder<(), ()>);

impl TestYielder<'_> {
    /// Yield execution back to the caller.
    ///
    /// If resumed during teardown outside an installed channel, this unwinds the
    /// coroutine stack.
    pub fn suspend(&self, (): ()) {
        self.0.suspend(());
        if !channel::is_installed() {
            crate::handle::unwind_cancelled();
        }
    }
}

/// A raw coroutine body for scheduler integration tests.
///
/// The private inner type keeps corosensei out of the public process facade,
/// while the `Send` bound proves every pre-poll capture may follow an unstarted
/// scheduler to its final thread. Application code should use `ProcessSpec`'s
/// fiber constructor instead. A raw body that yields without first recording a
/// park desire violates the scheduler protocol and exits as an isolated native
/// process fault; it does not panic the scheduler thread.
#[doc(hidden)]
pub struct TestCoroutine(FiberCoroutine);

impl TestCoroutine {
    /// Build a selected raw test coroutine returning one direct terminal.
    pub fn new<F>(body: F) -> Self
    where
        F: FnOnce(&TestYielder<'_>, ()) -> TrapCompletion + Send + 'static,
    {
        Self(Coroutine::new(move |yielder, ()| {
            let test_yielder = TestYielder(yielder);
            body(&test_yielder, ())
        }))
    }
}

/// A fiber body adapted to the scheduler's trap-future interface.
///
/// Runtime code installs this value as a process's pending trap. The scheduler
/// polls it with the ambient resume channel installed.
///
/// # Cancellation
///
/// Dropping a parked `FiberFuture` is the cancellation path. On its owning
/// scheduler thread, drop drives cancellation by resuming the parked
/// coroutine outside an installed channel so Rust destructors run, and any
/// in-flight remote call is removed from the distribution monitor and request
/// queues; once a call has been sent, ordinary process-exit cleanup demonitors
/// the target. A wrong-thread drop (a safe-caller lifecycle violation)
/// deliberately leaks the coroutine stack rather than run thread-affine
/// destructors on the wrong thread.
///
/// A destructor that calls a fiber verb during that unwind has no scheduler
/// poll to park on. A verb returning `Result` reports its closed-process
/// refusal; a verb with no refusal to return continues the unwind. If a fiber
/// body catches cancellation in a loop and repeatedly calls verbs,
/// `Fiber::check_live` bounds the teardown verb calls and suspends to leak the
/// coroutine stack (`std::mem::forget`), keeping the scheduler thread alive.
pub struct FiberFuture {
    /// `Option` lets `Drop` take and leak a suspended coroutine if a safe caller
    /// violates the runtime's thread-home lifecycle. It is `Some` for every
    /// live future and becomes `None` only during that containment path.
    coroutine: Option<FiberCoroutine>,
    /// Requested coroutine stack byte size; only `DEFAULT_STACK_BYTES` stacks
    /// participate in the thread-local pool.
    stack_bytes: usize,
    /// The owning thread, recorded on first poll. An unstarted coroutine has no
    /// live user stack and may move before this value is set.
    pinned_to: Option<ThreadId>,
    /// The process label, for assertion messages only.
    label: String,
    /// Called when the body panics so the spawn handshake can report a failure
    /// before initialization. `None` for a fiber created without a handshake.
    on_pre_ack_fault: Option<FiberPreAckFault>,
    /// Filled by runtime assembly after the process pid is live and before the
    /// coroutine's first poll constructs its public `Fiber` handle.
    resource_owner: Arc<OnceLock<dreamvm_resources::ResourceOwner>>,
    /// Filled by runtime assembly before the first poll. The coroutine uses it
    /// to mint local timer and monitor references without recovering authority
    /// from its public process identity.
    identity_domain: Arc<OnceLock<VmIdentityDomain>>,
}

/// The knobs `ProcessSpec::fiber`'s spawn factory sets when it wraps a body as a
/// [`FiberFuture`] (via [`FiberFuture::from_body`]).
pub struct FiberBuild {
    /// The process label (the spec name), for panic/assertion messages.
    pub label: String,
    /// The coroutine stack size in bytes ([`DEFAULT_STACK_BYTES`] unless the
    /// `stack_size` builder overrode it).
    pub stack_bytes: usize,
    /// Fired at the body's first receive verb (the init-done ack). See
    /// [`Fiber`].
    pub on_init_ack: Option<Box<dyn FnOnce() + Send>>,
    /// Fired if the body ends by a caught panic before initialization is
    /// acknowledged.
    pub on_pre_ack_fault: Option<FiberPreAckFault>,
}

// SAFETY: the module-level safety section states the lifecycle invariants.
// `assert_pinned_thread` protects polling in release builds, and `Drop`
// contains a wrong-thread teardown without touching the suspended stack.
unsafe impl Send for FiberFuture {}

/// `Future::poll` projects `Pin<&mut FiberFuture>` with the safe
/// [`Pin::get_mut`], which requires `FiberFuture: Unpin`. That holds by
/// auto-derivation today because no field is address-sensitive; a field that
/// stopped being `Unpin` would silently make the projection unavailable, so
/// pin the requirement here rather than discover it as a compile error inside
/// `poll`.
const _: () = {
    const fn assert_unpin<T: Unpin>() {}
    assert_unpin::<FiberFuture>();
};

impl FiberFuture {
    /// Wrap an already-built coroutine as the trap future (the raw scheduler
    /// test path, with no initialization handshake). `label` names the process
    /// in assertion messages. Production spawns go through
    /// [`from_body`](Self::from_body).
    ///
    #[doc(hidden)]
    pub fn new(coroutine: TestCoroutine, label: String) -> Self {
        Self {
            coroutine: Some(coroutine.0),
            stack_bytes: 0,
            pinned_to: None,
            label,
            on_pre_ack_fault: None,
            resource_owner: Arc::new(OnceLock::new()),
            identity_domain: Arc::new(OnceLock::new()),
        }
    }

    /// Wrap a selected fiber body which returns its scheduler terminal
    /// directly, without a compatibility term or exception projection.
    ///
    /// # Errors
    ///
    /// Returns `Err` only if the coroutine stack allocation fails.
    pub fn from_body<F>(build: FiberBuild, body: F) -> std::io::Result<Self>
    where
        F: FnOnce(&mut Fiber) -> TrapCompletion + Send + 'static,
    {
        let FiberBuild {
            label,
            stack_bytes,
            on_init_ack,
            on_pre_ack_fault,
        } = build;
        let stack = take_or_alloc_stack(stack_bytes)?;
        let resource_owner = Arc::new(OnceLock::new());
        let body_resource_owner = Arc::clone(&resource_owner);
        let identity_domain = Arc::new(OnceLock::new());
        let body_identity_domain = Arc::clone(&identity_domain);
        let coroutine = Coroutine::with_stack(stack, move |yielder, ()| {
            let _ = channel::take_resume();
            let mut fiber = Fiber::new(
                yielder,
                on_init_ack,
                body_resource_owner,
                body_identity_domain,
            );
            body(&mut fiber)
        });
        Ok(Self {
            coroutine: Some(coroutine),
            stack_bytes,
            pinned_to: None,
            label,
            on_pre_ack_fault,
            resource_owner,
            identity_domain,
        })
    }

    /// Return the runtime-only hook that installs this fiber's VM identity.
    ///
    /// The scheduler calls it before the first poll. The public fiber handle
    /// can then mint exact local references without recovering minting
    /// authority from `self_pid()`.
    #[doc(hidden)]
    pub fn identity_domain_setter(&self) -> impl FnOnce(VmIdentityDomain) + Send + 'static {
        let slot = Arc::clone(&self.identity_domain);
        move |domain| {
            assert!(
                slot.set(domain).is_ok(),
                "fiber identity domain installed more than once"
            );
        }
    }

    /// Return the runtime-only hook that installs this fiber's process owner.
    ///
    /// The scheduler calls it once after spawning the pid and before the first
    /// poll. Keeping the setter detached lets the future move into scheduler
    /// ownership before its pid exists without exposing a registry to the
    /// fiber body.
    #[doc(hidden)]
    pub fn resource_owner_setter(
        &self,
    ) -> impl FnOnce(dreamvm_resources::ResourceOwner) + Send + 'static {
        let slot = Arc::clone(&self.resource_owner);
        move |owner| {
            assert!(
                slot.set(owner).is_ok(),
                "fiber resource owner installed more than once"
            );
        }
    }

    #[inline]
    fn assert_pinned_thread(&mut self, site: &str) {
        let here = std::thread::current().id();
        match self.pinned_to {
            None => self.pinned_to = Some(here),
            // This must remain a release-build assertion: polling on another
            // thread could resume a stack containing unchecked `!Send` values.
            Some(pinned) => assert!(
                pinned == here,
                "fiber '{}' {} on thread {:?} but is pinned to {:?} -- an R5 \
                 invariant break in the scheduler (steal/migration/exit \
                 routing), not user error",
                self.label,
                site,
                here,
                pinned,
            ),
        }
    }
}

impl Future for FiberFuture {
    type Output = FiberFutureOutput;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        // `FiberFuture` is not self-referential AT THIS LEVEL (the coroutine's
        // stack is heap-allocated and address-stable regardless of where the
        // wrapper moves before its first poll; corosensei owns that guarantee),
        // so every field is `Unpin` and `Pin::get_mut` is the safe projection.
        // `assert_fiber_future_is_unpin` keeps that true as fields change.
        let this = Pin::get_mut(self);
        this.assert_pinned_thread("polled");

        // The body runs user code on the coroutine stack: a panic must cross
        // back as a caught outcome, not unwind into the scheduler slot
        // (`resume_completed_traps` carries no catch_unwind of its own).
        let resumed = std::panic::catch_unwind(AssertUnwindSafe(|| {
            this.coroutine
                .as_mut()
                .expect("live fiber retains its coroutine")
                .resume(())
        }));
        match resumed {
            Ok(CoroutineResult::Yield(())) => Poll::Pending,
            Ok(CoroutineResult::Return(outcome)) => Poll::Ready(outcome),
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                // Keep the bounded `{rust_panic, Message}` reason bare so links
                // and monitors observe the same exit shape as other Rust homes.

                {
                    if let Some(fault) = this.on_pre_ack_fault.take() {
                        fault(msg.as_bytes().to_vec());
                    }
                    Poll::Ready(TrapCompletion::Resume(Box::new(
                        FiberResumeRecipe::rust_panic(msg),
                    )))
                }
            }
        }
    }
}

impl Drop for FiberFuture {
    fn drop(&mut self) {
        let Some(mut coroutine) = self.coroutine.take() else {
            return;
        };

        // A wrong-thread drop must not touch a stack containing arbitrary
        // `!Send` locals; leak it instead. This is an invariant-break fallback,
        // not the normal teardown path.
        if let Some(pinned) = self.pinned_to
            && pinned != std::thread::current().id()
        {
            std::mem::forget(coroutine);
            return;
        }

        // An unstarted coroutine has no live user stack frames to unwind.
        // Force-unwinding drops `drop_initial_obj` cleanly and marks it done
        // so its `DefaultStack` can be recycled on the pool without allocating
        // a fresh mapping for the next short-lived fiber.
        if !coroutine.started() {
            coroutine.force_unwind();
            recycle_stack(self.stack_bytes, coroutine.into_stack());
            return;
        }
        if coroutine.done() {
            recycle_stack(self.stack_bytes, coroutine.into_stack());
            return;
        }

        // The coroutine is suspended on its owning scheduler thread. Drive its
        // teardown by resuming it outside an installed channel.
        //
        // When the coroutine resumes, `Fiber::park` (or `TestYielder::suspend`)
        // observes `!channel::is_installed()` and initiates unwinding.
        // If the body catches cancellation in a loop and attempts to call verbs
        // repeatedly while tearing down, `Fiber::check_live` bounds the teardown verbs
        // (`channel::MAX_TEARDOWN_VERBS`) and suspends via `yielder.suspend(())`.
        // That yields control back here with `coroutine.done() == false`. In that
        // case, we leak the coroutine stack (`std::mem::forget`) rather than
        // delegating to corosensei's unbounded `force_unwind`, keeping the
        // scheduler thread alive.
        struct TeardownGuard(usize);
        impl Drop for TeardownGuard {
            fn drop(&mut self) {
                channel::replace_teardown_counter(self.0);
            }
        }
        let _guard = TeardownGuard(channel::replace_teardown_counter(0));

        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let result = coroutine.resume(());
            drop(result);
        }));

        if !coroutine.done() {
            std::mem::forget(coroutine);
        } else {
            recycle_stack(self.stack_bytes, coroutine.into_stack());
        }
    }
}

#[cfg(test)]
mod selected_tests {
    use super::*;
    use crate::channel::{self, Resume};
    use dreamvm_error::{ResumeContextTerminal, ResumeDestination, ResumeFailure, TrapCompletion};
    use futures_util::task::noop_waker_ref;

    #[derive(Default)]
    struct Destination {
        returns: usize,
        raises: usize,
    }

    impl ResumeDestination for Destination {
        fn install_return_term(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.returns += 1;
            Ok(())
        }

        fn install_raise_term(
            &mut self,
            _class: Class,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.raises += 1;
            Ok(())
        }

        fn install_raise_owned_exception(
            &mut self,
            _exception: dreamvm_error::OwnedException,
        ) -> Result<(), ResumeFailure> {
            self.raises += 1;
            Ok(())
        }
    }

    fn poll_once(future: &mut FiberFuture) -> TrapCompletion {
        channel::install(Resume::Start);
        let mut context = Context::from_waker(noop_waker_ref());
        let Poll::Ready(completion) = Pin::new(future).poll(&mut context) else {
            panic!("the selected test fiber must complete on its first poll")
        };
        assert!(channel::take_down().is_none());
        completion
    }

    fn settle(completion: TrapCompletion) -> (ResumeContextTerminal, usize, usize) {
        let TrapCompletion::Resume(recipe) = completion;
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        let _ = recipe
            .resume(&mut context)
            .expect("the selected fiber recipe commits");
        (
            context.into_terminal(),
            destination.returns,
            destination.raises,
        )
    }

    #[test]
    fn selected_coroutine_returns_its_completion_directly() {
        let coroutine = TestCoroutine::new(|_yielder, ()| {
            let _ = channel::take_resume();
            selected_normal_completion()
        });
        let mut future = FiberFuture::new(coroutine, "selected-direct".to_owned());

        assert_eq!(
            settle(poll_once(&mut future)),
            (ResumeContextTerminal::Returned, 1, 0)
        );
    }

    #[test]
    fn selected_poll_contains_a_panic_as_one_rootless_raise_recipe() {
        let build = FiberBuild {
            label: "selected-panic".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        };
        let mut future =
            FiberFuture::from_body(build, |_fiber| panic!("bounded selected fiber panic"))
                .expect("the selected test stack allocates");

        assert_eq!(
            settle(poll_once(&mut future)),
            (ResumeContextTerminal::Raised, 0, 1)
        );
    }

    #[test]
    fn a_result_verb_called_from_a_destructor_during_cancellation_is_refused() {
        use dreamvm_messaging::ProcessEffectError;
        use std::sync::Mutex;

        struct Lease<'a, 'y> {
            fiber: &'a mut Fiber<'y>,
            to: dreamvm_term::Pid,
            outcome: Arc<Mutex<Option<Result<(), ProcessEffectError>>>>,
        }
        impl Drop for Lease<'_, '_> {
            fn drop(&mut self) {
                let outcome = self.fiber.send(self.to.clone(), 1_u64);
                *self.outcome.lock().unwrap() = Some(outcome);
            }
        }

        let domain = VmIdentityDomain::new();
        let to = domain.mint_pid(1, 0).unwrap();
        let outcome = Arc::new(Mutex::new(None));
        let body_outcome = Arc::clone(&outcome);
        let build = FiberBuild {
            label: "selected-cancel".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        };
        let mut future = FiberFuture::from_body(build, move |fiber| {
            let lease = Lease {
                fiber,
                to,
                outcome: body_outcome,
            };
            let _: dreamvm_messaging::Delivery<u64> = lease.fiber.recv();
            selected_normal_completion()
        })
        .expect("the selected test stack allocates");
        future.identity_domain_setter()(domain);

        channel::install(Resume::Start);
        let mut context = Context::from_waker(noop_waker_ref());
        assert!(Pin::new(&mut future).poll(&mut context).is_pending());
        assert!(channel::take_down().is_some(), "the fiber parks in recv");

        drop(future);

        assert!(matches!(
            outcome.lock().unwrap().take(),
            Some(Err(ProcessEffectError::ProcessGone))
        ));
    }

    #[test]
    fn fiber_body_that_catches_unwind_in_a_loop_terminates_drop_in_bounded_time() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let loop_entered = Arc::new(AtomicBool::new(false));
        let loop_iterations = Arc::new(AtomicUsize::new(0));
        let body_entered = Arc::clone(&loop_entered);
        let body_iterations = Arc::clone(&loop_iterations);

        let build = FiberBuild {
            label: "catch-loop".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        };
        let mut future = FiberFuture::from_body(build, move |fiber| {
            body_entered.store(true, Ordering::SeqCst);
            loop {
                let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    let _: dreamvm_messaging::Delivery<u64> = fiber.recv();
                }));
                body_iterations.fetch_add(1, Ordering::SeqCst);
            }
        })
        .expect("the selected test stack allocates");

        channel::install(Resume::Start);
        let mut context = Context::from_waker(noop_waker_ref());
        assert!(Pin::new(&mut future).poll(&mut context).is_pending());
        assert!(channel::take_down().is_some(), "the fiber parks in recv");
        assert!(loop_entered.load(Ordering::SeqCst));

        // Dropping the future must complete in bounded time rather than spinning forever:
        // it bounds the re-park attempts and leaks the coroutine stack.
        drop(future);

        assert!(
            loop_iterations.load(Ordering::SeqCst) >= 1,
            "the catch loop must have re-entered at least once during teardown"
        );
    }

    #[test]
    fn dropping_a_fiber_parked_in_a_result_verb_unwinds_and_never_runs_code_after_verb() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Guard(Arc<AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let domain = VmIdentityDomain::new();
        let to = domain.mint_pid(1, 0).unwrap();
        let destructor_ran = Arc::new(AtomicBool::new(false));
        let code_after_ran = Arc::new(AtomicBool::new(false));
        let body_destructor = Arc::clone(&destructor_ran);
        let body_after = Arc::clone(&code_after_ran);

        let build = FiberBuild {
            label: "result-verb-cancel".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        };
        let mut future = FiberFuture::from_body(build, move |fiber| {
            let _guard = Guard(body_destructor);
            let _ = fiber.send(to, 42_u64);
            body_after.store(true, Ordering::SeqCst);
            selected_normal_completion()
        })
        .expect("stack allocates");
        future.identity_domain_setter()(domain);

        channel::install(Resume::Start);
        let mut context = Context::from_waker(noop_waker_ref());
        assert!(Pin::new(&mut future).poll(&mut context).is_pending());
        assert!(channel::take_down().is_some(), "fiber parked in send");

        drop(future);

        assert!(
            destructor_ran.load(Ordering::SeqCst),
            "destructors on the stack must run when cancelling a fiber parked in a Result verb"
        );
        assert!(
            !code_after_ran.load(Ordering::SeqCst),
            "code after a Result verb must never execute during cancellation"
        );
    }

    #[test]
    fn fiber_body_that_catches_unwind_around_send_in_a_loop_terminates_drop_in_bounded_time() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let domain = VmIdentityDomain::new();
        let to = domain.mint_pid(1, 0).unwrap();
        let loop_entered = Arc::new(AtomicBool::new(false));
        let loop_iterations = Arc::new(AtomicUsize::new(0));
        let body_entered = Arc::clone(&loop_entered);
        let body_iterations = Arc::clone(&loop_iterations);

        let build = FiberBuild {
            label: "catch-send-loop".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        };
        let mut future = FiberFuture::from_body(build, move |fiber| {
            body_entered.store(true, Ordering::SeqCst);
            loop {
                let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    let _ = fiber.send(to.clone(), 123_u64);
                }));
                body_iterations.fetch_add(1, Ordering::SeqCst);
            }
        })
        .expect("the selected test stack allocates");
        future.identity_domain_setter()(domain);

        channel::install(Resume::Start);
        let mut context = Context::from_waker(noop_waker_ref());
        assert!(Pin::new(&mut future).poll(&mut context).is_pending());
        assert!(channel::take_down().is_some(), "the fiber parks in send");
        assert!(loop_entered.load(Ordering::SeqCst));

        // Dropping the future must complete in bounded time:
        // after MAX_TEARDOWN_VERBS, park calls yielder.suspend(()) and the coroutine is leaked.
        drop(future);

        assert!(
            loop_iterations.load(Ordering::SeqCst) >= 1,
            "the catch loop must have re-entered during teardown"
        );
    }

    #[test]
    fn default_stack_pool_reuses_completed_stacks_and_caps_at_eight() {
        // Clear any leftover stacks from other tests on this thread first.
        DEFAULT_STACK_POOL.with(|pool| pool.borrow_mut().fill_with(|| None));

        let domain = VmIdentityDomain::new();
        let build = || FiberBuild {
            label: "pooled-stack".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        };

        let mut first = FiberFuture::from_body(build(), |_fiber| selected_normal_completion())
            .expect("stack allocates");
        first.identity_domain_setter()(domain.clone());
        channel::install(Resume::Start);
        let mut cx = Context::from_waker(noop_waker_ref());
        assert!(Pin::new(&mut first).poll(&mut cx).is_ready());
        let _ = channel::take_down();
        drop(first);

        let pooled_count = DEFAULT_STACK_POOL.with(|pool| pool.borrow().iter().flatten().count());
        assert_eq!(
            pooled_count, 1,
            "completed fiber returns its stack to TLS pool"
        );

        let mut second = FiberFuture::from_body(build(), |_fiber| selected_normal_completion())
            .expect("stack pops from pool");
        let after_pop = DEFAULT_STACK_POOL.with(|pool| pool.borrow().iter().flatten().count());
        assert_eq!(after_pop, 0, "new fiber reuses the pooled DefaultStack");
        drop(second.coroutine.take().map(|mut c| {
            c.force_unwind();
            c.into_stack()
        }));

        // Dropping more than DEFAULT_STACK_POOL_CAP fibers never exceeds 8 pooled stacks.
        let mut futures = Vec::new();
        for _ in 0..12 {
            futures.push(
                FiberFuture::from_body(build(), |_fiber| selected_normal_completion()).unwrap(),
            );
        }
        for f in &mut futures {
            f.identity_domain_setter()(domain.clone());
            channel::install(Resume::Start);
            assert!(Pin::new(f).poll(&mut cx).is_ready());
            let _ = channel::take_down();
        }
        drop(futures);
        let capped = DEFAULT_STACK_POOL.with(|pool| pool.borrow().iter().flatten().count());
        assert_eq!(capped, DEFAULT_STACK_POOL_CAP);

        // Clean up stacks allocated with non-default sizes do not enter the pool.
        DEFAULT_STACK_POOL.with(|pool| pool.borrow_mut().fill_with(|| None));
        let custom = FiberFuture::from_body(
            FiberBuild {
                label: "custom-stack".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES + 64 * 1024,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            |_fiber| selected_normal_completion(),
        )
        .unwrap();
        drop(custom);
        assert_eq!(
            DEFAULT_STACK_POOL.with(|pool| pool.borrow().iter().flatten().count()),
            0
        );
    }
}
