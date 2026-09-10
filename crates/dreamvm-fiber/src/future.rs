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
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe, TrapCompletion,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::OwnedTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedBinaryBytes;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use dreamvm_term::VmIdentityDomain;

use crate::channel;
use crate::handle::Fiber;

/// The default fiber stack size: 1 MiB.
///
/// `ProcessSpec::fiber` uses this value unless its `stack_size` builder
/// overrides it.
pub const DEFAULT_STACK_BYTES: usize = 1024 * 1024;

#[cfg(not(feature = "term-heap-kernel-migration"))]
/// Pre-initialization panic callback carrying the default detached reason.
pub type FiberPreAckFault = Box<dyn FnOnce(OwnedTerm) + Send>;

#[cfg(feature = "term-heap-kernel-migration")]
/// Pre-initialization panic callback carrying bounded reason bytes for later
/// destination construction.
pub type FiberPreAckFault = Box<dyn FnOnce(Vec<u8>) + Send>;

/// The result produced when a fiber body finishes.
///
/// `Ok(term)` is the normal trap result. `Err(exception)` becomes the
/// process's abnormal exit.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type FiberOutcome = Result<Term, Exception>;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) type FiberFutureOutput = FiberOutcome;

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) type FiberFutureOutput = TrapCompletion;

#[cfg(feature = "term-heap-kernel-migration")]
enum FiberResumeResult {
    ReturnNormal,
    RaiseRustPanic(Vec<u8>),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct FiberResumeRecipe {
    result: FiberResumeResult,
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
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
}

#[cfg(feature = "term-heap-kernel-migration")]
impl FiberResumeRecipe {
    fn rust_panic(message: String) -> Self {
        Self {
            result: FiberResumeResult::RaiseRustPanic(message.into_bytes()),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn selected_normal_completion() -> TrapCompletion {
    TrapCompletion::Resume(Box::new(FiberResumeRecipe {
        result: FiberResumeResult::ReturnNormal,
    }))
}

/// The coroutine shape: resume/yield payloads travel over the ambient
/// per-poll channel (`crate::channel`), so the corosensei generics stay
/// unit; the yield is just "I parked; the desire is in the channel".
#[cfg(not(feature = "term-heap-kernel-migration"))]
type FiberCoroutine = Coroutine<(), (), FiberOutcome>;

#[cfg(feature = "term-heap-kernel-migration")]
type FiberCoroutine = Coroutine<(), (), TrapCompletion>;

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
    /// Build a raw test coroutine whose pre-poll captures are thread-safe.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn new<F>(body: F) -> Self
    where
        F: FnOnce(&corosensei::Yielder<(), ()>, ()) -> FiberOutcome + Send + 'static,
    {
        Self(Coroutine::new(body))
    }

    /// Build a selected raw test coroutine returning one direct terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn new<F>(body: F) -> Self
    where
        F: FnOnce(&corosensei::Yielder<(), ()>, ()) -> TrapCompletion + Send + 'static,
    {
        Self(Coroutine::new(body))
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
/// scheduler thread, drop force-unwinds the suspended coroutine so Rust
/// destructors run, and any in-flight remote call is removed from the
/// distribution monitor and request queues; once a call has been sent,
/// ordinary process-exit cleanup demonitors the target. A wrong-thread drop
/// (a safe-caller lifecycle violation) deliberately leaks the coroutine stack
/// rather than run thread-affine destructors on the wrong thread.
pub struct FiberFuture {
    /// `Option` lets `Drop` take and leak a suspended coroutine if a safe caller
    /// violates the runtime's thread-home lifecycle. It is `Some` for every
    /// live future and becomes `None` only during that containment path.
    coroutine: Option<FiberCoroutine>,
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
            pinned_to: None,
            label,
            on_pre_ack_fault: None,
            resource_owner: Arc::new(OnceLock::new()),
            identity_domain: Arc::new(OnceLock::new()),
        }
    }

    /// Wrap a fiber body (`FnOnce(&mut Fiber) -> FiberOutcome`) as the trap
    /// future: build its coroutine on a `stack_bytes` stack, and on the first
    /// resume construct the [`Fiber`] handle (carrying the init-ack hook) and
    /// run the body. This confines `corosensei` to the crate: the host tier
    /// hands in a plain body closure and never names the coroutine.
    ///
    /// The body itself maps its `Result<(), ExitReason>` onto a [`FiberOutcome`]
    /// (host-side, since `ExitReason` is above this layer): `Ok` -> a normal
    /// result term, `Err`/verb-error -> the exit exception. A panic inside the
    /// body is caught by [`poll`](Future::poll) as `{rust_panic, Msg}`, and
    /// invokes the configured pre-ack fault hook if initialization has not yet
    /// been acknowledged.
    ///
    /// # Errors
    ///
    /// Returns `Err` only if the coroutine stack allocation fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn from_body<F>(build: FiberBuild, body: F) -> std::io::Result<Self>
    where
        F: FnOnce(&mut Fiber) -> FiberOutcome + Send + 'static,
    {
        let FiberBuild {
            label,
            stack_bytes,
            on_init_ack,
            on_pre_ack_fault,
        } = build;
        let stack = DefaultStack::new(stack_bytes)?;
        let resource_owner = Arc::new(OnceLock::new());
        let body_resource_owner = Arc::clone(&resource_owner);
        let identity_domain = Arc::new(OnceLock::new());
        let body_identity_domain = Arc::clone(&identity_domain);
        let coroutine = Coroutine::with_stack(stack, move |yielder, ()| -> FiberOutcome {
            // The first resume carries `Resume::Start` (no verb parked yet):
            // consume it, then run the body with a Fiber over this yielder.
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
            pinned_to: None,
            label,
            on_pre_ack_fault,
            resource_owner,
            identity_domain,
        })
    }

    /// Wrap a selected fiber body which returns its scheduler terminal
    /// directly, without a compatibility term or exception projection.
    ///
    /// # Errors
    ///
    /// Returns `Err` only if the coroutine stack allocation fails.
    #[cfg(feature = "term-heap-kernel-migration")]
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
        let stack = DefaultStack::new(stack_bytes)?;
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
            Ok(CoroutineResult::Return(outcome)) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    Poll::Ready(outcome)
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    Poll::Ready(outcome)
                }
            }
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "non-string panic payload".to_owned());
                // Keep the bounded `{rust_panic, Message}` reason bare so links
                // and monitors observe the same exit shape as other Rust homes.
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let reason = OwnedTerm::from_raw(&dreamvm_resources::rust_panic_reason(&msg));
                    if let Some(fault) = this.on_pre_ack_fault.take() {
                        fault(reason.clone());
                    }
                    Poll::Ready(Err(Exception::exit(reason.into_raw())))
                }
                #[cfg(feature = "term-heap-kernel-migration")]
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
        // The runtime drops pending fibers on their owning scheduler thread,
        // where dropping the coroutine force-unwinds the suspended stack and
        // runs its destructors. `FiberFuture: Send` is also a public safe
        // capability, though, so memory safety cannot depend solely on that
        // lifecycle convention. A wrong-thread drop must not touch a stack
        // containing arbitrary `!Send` locals; leak it instead. This is an
        // invariant-break fallback, not the normal teardown path.
        if let Some(pinned) = self.pinned_to
            && pinned != std::thread::current().id()
            && let Some(coroutine) = self.coroutine.take()
        {
            std::mem::forget(coroutine);
        }
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use crate::channel::{self, Desire, Resume};
    use dreamvm_nif::{Bytes, Decode};
    use futures_util::task::noop_waker_ref;

    #[derive(Debug, PartialEq, Eq, Decode)]
    #[term(tuple)]
    struct RustPanic {
        message: Bytes,
    }

    fn poll_once(
        fut: &mut FiberFuture,
        resume: Resume,
    ) -> (Poll<FiberFutureOutput>, Option<Desire>) {
        channel::install(resume);
        let mut cx = Context::from_waker(noop_waker_ref());
        // SAFETY-free pin: the future lives on this stack for the whole test.
        let polled = Pin::new(fut).poll(&mut cx);
        let desire = channel::take_down();
        (polled, desire)
    }

    /// A body that parks once (writing a sleep desire) then completes with a
    /// term -- the yield/desire/resume round trip over the ambient channel.
    #[test]
    fn parks_with_a_desire_then_completes() {
        let coroutine = TestCoroutine::new(|yielder, ()| {
            let first = channel::take_resume();
            assert!(matches!(first, Resume::Start));
            channel::record_desire(Desire::SleepMs(1));
            yielder.suspend(());
            let second = channel::take_resume();
            assert!(matches!(second, Resume::TimerFired));
            Ok(Term::int(42))
        });
        let mut fut = FiberFuture::new(coroutine, "test_fiber".into());

        let (p1, d1) = poll_once(&mut fut, Resume::Start);
        assert!(matches!(p1, Poll::Pending));
        assert!(matches!(d1, Some(Desire::SleepMs(1))));

        let (p2, d2) = poll_once(&mut fut, Resume::TimerFired);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        match p2 {
            Poll::Ready(Ok(t)) => assert_eq!(t, Term::int(42)),
            other => panic!("expected Ready(Ok(42)), got {other:?}"),
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let Poll::Ready(completion) = p2 else {
                panic!("expected a ready selected completion");
            };
            let (terminal, returns, raises) = settle(completion);
            assert_eq!(terminal, dreamvm_error::ResumeContextTerminal::Returned);
            assert_eq!((returns, raises), (1, 0));
        }
        assert!(d2.is_none());
    }

    /// A body panic is caught AT the poll and becomes the bounded
    /// {rust_panic, Msg} exception -- never an unwind into the caller.
    #[test]
    fn a_body_panic_is_caught_as_rust_panic() {
        let coroutine = TestCoroutine::new(|_yielder, ()| {
            let _ = channel::take_resume();
            panic!("smoke me a kipper");
        });
        let mut fut = FiberFuture::new(coroutine, "panicky".into());

        let (polled, desire) = poll_once(&mut fut, Resume::Start);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        match polled {
            Poll::Ready(Err(exc)) => {
                let rendered = format!("{exc:?}");
                assert!(
                    rendered.contains("rust_panic"),
                    "expected a rust_panic-shaped exception, got {rendered}"
                );
            }
            other => panic!("expected Ready(Err(rust_panic)), got {other:?}"),
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let Poll::Ready(completion) = polled else {
                panic!("expected a ready selected panic completion");
            };
            let (terminal, returns, raises) = settle(completion);
            assert_eq!(terminal, dreamvm_error::ResumeContextTerminal::Raised);
            assert_eq!((returns, raises), (0, 1));
        }
        assert!(desire.is_none());
    }

    #[test]
    fn a_body_panic_sends_the_structured_reason_to_the_pre_ack_hook() {
        let (tx, rx) = std::sync::mpsc::channel();
        let build = FiberBuild {
            label: "panicky_init".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: Some(Box::new(move |reason| {
                tx.send(reason).expect("capture pre-ack reason");
            })),
        };
        let mut fut = FiberFuture::from_body(build, |_fiber| -> FiberOutcome {
            panic!("smoke me another kipper");
        })
        .expect("fiber stack");

        let (polled, desire) = poll_once(&mut fut, Resume::Start);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert!(matches!(polled, Poll::Ready(Err(_))));
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(matches!(polled, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());

        let reason = rx.recv().expect("pre-ack hook fired");
        assert_eq!(
            reason.decode::<RustPanic>(),
            Ok(RustPanic {
                message: Bytes::from(b"smoke me another kipper".to_vec())
            })
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_atom_exit_uses_one_owned_exception_publication() {
        let coroutine = TestCoroutine::new(|_yielder, ()| {
            let _ = channel::take_resume();
            Err(Exception::exit(Term::atom(erly_symbols::Atom::known(
                "shutdown",
            ))))
        });
        let mut future = FiberFuture::new(coroutine, "selected_atom_exit".into());

        let (polled, desire) = poll_once(&mut future, Resume::Start);
        let Poll::Ready(completion) = polled else {
            panic!("selected atom exit must complete");
        };
        let (terminal, returns, raises) = settle(completion);
        assert_eq!(terminal, dreamvm_error::ResumeContextTerminal::Raised);
        assert_eq!((returns, raises), (0, 1));
        assert!(desire.is_none());
    }

    /// Dropping a suspended fiber force-unwinds its stack: destructors run.
    #[test]
    fn dropping_a_suspended_fiber_runs_destructors() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        struct Probe;
        impl Drop for Probe {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::SeqCst);
            }
        }

        let coroutine = TestCoroutine::new(|yielder, ()| {
            let _probe = Probe;
            let _ = channel::take_resume();
            channel::record_desire(Desire::MailboxAny { deadline_ms: None });
            yielder.suspend(());
            unreachable!("the test drops the fiber while suspended");
        });
        let mut fut = FiberFuture::new(coroutine, "dropped_while_parked".into());
        let (polled, _) = poll_once(&mut fut, Resume::Start);
        assert!(matches!(polled, Poll::Pending));

        drop(fut);
        assert_eq!(
            DROPS.load(Ordering::SeqCst),
            1,
            "the suspended stack's destructors must run on drop"
        );
    }

    /// `FiberFuture: Send` is a safe public capability. If a caller moves a
    /// suspended fiber anyway, its wrong-thread drop must contain the lifecycle
    /// violation without touching thread-affine coroutine state.
    #[test]
    fn wrong_thread_drop_leaks_instead_of_unwinding_the_suspended_stack() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Probe(Arc<AtomicUsize>);
        impl Drop for Probe {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let probe_drops = Arc::clone(&drops);
        let coroutine = TestCoroutine::new(move |yielder, ()| {
            let _probe = Probe(probe_drops);
            let _ = channel::take_resume();
            channel::record_desire(Desire::MailboxAny { deadline_ms: None });
            yielder.suspend(());
            unreachable!("the test drops the fiber from another thread");
        });
        let mut fut = FiberFuture::new(coroutine, "moved_after_poll".into());
        let (polled, _) = poll_once(&mut fut, Resume::Start);
        assert!(matches!(polled, Poll::Pending));

        std::thread::spawn(move || drop(fut))
            .join()
            .expect("wrong-thread containment must not panic");
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "wrong-thread drop must not run destructors on the coroutine stack"
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn settle(completion: TrapCompletion) -> (dreamvm_error::ResumeContextTerminal, usize, usize) {
        #[derive(Default)]
        struct Destination {
            returns: usize,
            raises: usize,
        }

        impl dreamvm_error::ResumeDestination for Destination {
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
                _exception: OwnedException,
            ) -> Result<(), ResumeFailure> {
                self.raises += 1;
                Ok(())
            }
        }

        let TrapCompletion::Resume(recipe) = completion;
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        let _ = recipe.resume(&mut context).expect("fiber recipe commits");
        let terminal = context.into_terminal();
        (terminal, destination.returns, destination.raises)
    }
}
