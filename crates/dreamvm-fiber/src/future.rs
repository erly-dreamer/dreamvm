//! `FiberFuture` -- the corosensei coroutine wrapped as the shipped trap
//! future, and the crate's ONE `unsafe impl Send` (ADR 0033).
//!
//! # The Send assertion and why it is sound
//!
//! A corosensei [`Coroutine`] is `!Send` BY CONSTRUCTION -- the design leans
//! on that (thread migration of a running stack is type-forbidden). The
//! shipped trap slot (`Process.pending_trap`) requires `Send + 'static`.
//! This module asserts `Send` over the wrapper, sound under two invariants:
//!
//! 1. **Polls happen on the pinned thread.** The thread is stamped at the
//!    FIRST poll. Two mechanisms keep every later poll on it:
//!    - The R5 non-stealable pin keeps a fiber-carrying process on its owning
//!      scheduler: the fiber pin joins the scheduler-bound-I/O pin at BOTH
//!      migration exits (`grant_migration` pull + `try_push_rebalance` push).
//!    - `Scheduler::set_defer_fiber_polls` keeps that scheduler-affinity from
//!      diverging from THREAD-affinity. R5 pins a fiber to a *`Scheduler`*,
//!      which is the same claim only if a `Scheduler` never changes OS thread
//!      -- and the daemon's does (it drives boot inline on the `block_on`
//!      thread, then moves the scheduler by value onto `dreamvm-scheduler`).
//!      A host that relocates its scheduler defers fiber polling until it is
//!      on its final thread, so the FIRST poll -- and therefore the pin --
//!      lands there. An un-started coroutine has an empty stack, so the move
//!      itself is trivially safe.
//! 2. **Drops happen on the pinned thread.** Exits route through the owning
//!    scheduler's drain (`exit_process` runs under that scheduler's
//!    `&mut`); the VM-halt teardown is the one documented exception, after
//!    sibling schedulers are joined. A fiber that was deferred and never
//!    polled has no pin at all, so its drop stamps rather than asserts --
//!    which is correct: an un-started coroutine is thread-agnostic.
//!
//! Both invariants carry thread-identity assertions: the owning thread is
//! stamped at first poll and asserted on every poll and in `Drop`. A violated
//! assertion is an invariant break in the scheduler, not user error.
//!
//! # Why the pin at all, when corosensei says a suspended stack can move?
//!
//! corosensei documents (`src/coroutine.rs`) that a `Coroutine` may be sent to
//! another thread IF every value live on its stack at the suspend point is
//! `Send` -- there is just no way to express that in the type system, which is
//! why `Coroutine` is `!Send` by construction. We do NOT lean on that weaker
//! rule, because a STACKFUL coroutine erases the check that makes async Rust's
//! `Send` inference work: if a user's fiber body holds an `Rc` across a park,
//! nothing catches it, and a relocation becomes genuine UB. So the tier takes
//! the STRONG, machine-checkable invariant (thread-pinning, asserted) over the
//! WEAK, unenforceable one (all live stack data is `Send`). See ADR 0033.
#![allow(unsafe_code)]

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::thread::ThreadId;

use corosensei::stack::DefaultStack;
use corosensei::{Coroutine, CoroutineResult};
use dreamvm_error::Exception;
use dreamvm_nif::OwnedTerm;
use dreamvm_term::Term;

use crate::channel;
use crate::handle::Fiber;

/// The default fiber stack: 1 MiB, corosensei's own `DefaultStack` default
/// (`spikes/fiber-corosensei` claim 4). `ProcessSpec::fiber`'s `stack_size`
/// builder overrides it.
pub const DEFAULT_STACK_BYTES: usize = 1024 * 1024;

/// What a fiber body's completion hands the trap seam: the ordinary trap
/// outcome (`resolve_ready_trap` consumes it). `Ok(term)` is the fiber's
/// result term; `Err(exception)` is its abnormal exit (a body error or a
/// caught panic).
pub type FiberOutcome = Result<Term, Exception>;

/// The coroutine shape: resume/yield payloads travel over the ambient
/// per-poll channel (`crate::channel`), so the corosensei generics stay
/// unit -- the yield is just "I parked; the desire is in the channel".
type FiberCoroutine = Coroutine<(), (), FiberOutcome>;

/// The fiber-as-trap-future. Install into `Process.pending_trap`; the
/// scheduler's `resume_completed_traps` polls it each slot with the ambient
/// channel installed around the poll.
pub struct FiberFuture {
    coroutine: FiberCoroutine,
    /// The pinned thread, stamped at FIRST POLL. `None` until then -- and that
    /// is load-bearing, not incidental: the future is created on whatever thread
    /// the spawn factory ran on, which is NOT necessarily the thread that will
    /// poll it (the daemon builds fibers during boot, on a scheduler it then
    /// moves onto its own OS thread). Until the first poll the coroutine is
    /// un-started -- an empty stack -- so it may be created, deposited, and
    /// moved freely. The pin is anchored where it actually matters: the moment
    /// the stack acquires content.
    pinned_to: Option<ThreadId>,
    /// The process label, for assertion messages only.
    label: String,
    /// Fired ONCE if the body ends by a CAUGHT PANIC (the `poll` catch_unwind
    /// arm): the init-handshake's pre-ack-fault hook. A pre-ack panic then
    /// surfaces as a typed `InitFailed` to the spawner rather than a lost
    /// child, mirroring the async home's drive-boundary catch. Idempotent by the
    /// latch it drives, so firing it on a POST-ack panic is a harmless no-op
    /// (the abnormal exit reaches links/monitors regardless). `None` for a
    /// fiber spawned without a handshake (the raw scheduler-test path).
    on_pre_ack_fault: Option<Box<dyn FnOnce(OwnedTerm) + Send>>,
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
    /// Fired if the body ends by a caught panic (the pre-ack-fault hook). See
    /// [`FiberFuture::on_pre_ack_fault`].
    pub on_pre_ack_fault: Option<Box<dyn FnOnce(OwnedTerm) + Send>>,
}

// THE ONE UNSAFE (ADR 0033): sound under the R5 pin (polls) + the
// home-thread exit routing (drops), both debug-asserted below. See the
// module docs for the full audit shape.
unsafe impl Send for FiberFuture {}

impl FiberFuture {
    /// Wrap an already-built coroutine as the trap future (the raw
    /// scheduler-test path: no init handshake). `label` names the process in
    /// assertion messages. Production spawns go through [`from_body`](Self::from_body).
    pub fn new(coroutine: FiberCoroutine, label: String) -> Self {
        Self {
            coroutine,
            pinned_to: None,
            label,
            on_pre_ack_fault: None,
        }
    }

    /// Wrap a fiber BODY (`FnOnce(&mut Fiber) -> FiberOutcome`) as the trap
    /// future: build its coroutine on a `stack_bytes` stack, and on the first
    /// resume construct the [`Fiber`] handle (carrying the init-ack hook) and
    /// run the body. Confines `corosensei` to this crate -- the host tier hands
    /// in a plain body closure and never names the coroutine.
    ///
    /// The body itself maps its `Result<(), ExitReason>` onto a [`FiberOutcome`]
    /// (host-side, since `ExitReason` is above this layer): `Ok` -> a normal
    /// result term, `Err`/verb-error -> the exit exception. A panic inside the
    /// body is caught by [`poll`](Future::poll) as `{rust_panic, Msg}` (and
    /// fires [`on_pre_ack_fault`](Self::on_pre_ack_fault) if the init ack had
    /// not yet fired).
    ///
    /// Fails only if the stack allocation fails (`DefaultStack::new`).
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
        let coroutine = Coroutine::with_stack(stack, move |yielder, ()| -> FiberOutcome {
            // The first resume carries `Resume::Start` (no verb parked yet):
            // consume it, then run the body with a Fiber over this yielder.
            let _ = channel::take_resume();
            let mut fiber = Fiber::new(yielder, on_init_ack);
            body(&mut fiber)
        });
        Ok(Self {
            coroutine,
            pinned_to: None,
            label,
            on_pre_ack_fault,
        })
    }

    #[inline]
    fn assert_pinned_thread(&mut self, site: &str) {
        let here = std::thread::current().id();
        match self.pinned_to {
            None => self.pinned_to = Some(here),
            // HARD assert, not `debug_assert`: this guards the soundness of the
            // crate's ONE `unsafe impl Send` (ADR 0033 invariant 1). A
            // wrong-thread poll resumes a coroutine stack whose live values were
            // never checked for `Send` -- and if it is compiled out, it does so
            // SILENTLY in release. A loud abort is strictly better. (E5 Stage 2
            // found the real breach this way: a fiber spawned during daemon BOOT
            // took its first poll on the boot thread and pinned there, then the
            // run loop polled it from the scheduler thread forever after. Fixed
            // by `Scheduler::set_defer_fiber_polls` -- the boot phase no longer
            // polls fibers at all, so the first poll lands on the scheduler's
            // final thread. This assert is the net under that mechanism, and
            // `dreamvm-sched`'s `fiber_thread_pin` tests hold both ends of it.)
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
    type Output = FiberOutcome;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        // Pin<&mut Self> -> &mut Self is safe here: FiberFuture is not
        // self-referential AT THIS LEVEL (the coroutine's stack is
        // heap-allocated and address-stable regardless of where the wrapper
        // moves before its first poll; corosensei owns that guarantee).
        let this = unsafe { self.get_unchecked_mut() };
        this.assert_pinned_thread("polled");

        // The body runs USER code on the coroutine stack: a panic must cross
        // back as a caught outcome, not unwind into the scheduler slot
        // (resume_completed_traps carries no catch_unwind of its own --
        // shipped trap futures panic on tokio workers, fibers panic IN the
        // poll; spike work item 2).
        let resumed = std::panic::catch_unwind(AssertUnwindSafe(|| this.coroutine.resume(())));
        match resumed {
            Ok(CoroutineResult::Yield(())) => Poll::Pending,
            Ok(CoroutineResult::Return(outcome)) => Poll::Ready(outcome),
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "non-string panic payload".to_owned());
                // Build the bounded reason once so the spawner and process exit
                // observe the exact same structured value.
                let reason = OwnedTerm::from_raw(&dreamvm_resources::rust_panic_reason(&msg));
                // A pre-ack panic becomes a typed InitFailed to the spawner
                // (idempotent by the latch, so a post-ack panic is a no-op here
                // and reaches links/monitors via the abnormal exit instead).
                if let Some(fault) = this.on_pre_ack_fault.take() {
                    fault(reason.clone());
                }
                // The SHIPPED bounded reason builder (256B cap -- every linked
                // process receives it) + exit class: the reason propagates
                // BARE ({rust_panic, Msg}, the host-watcher shape), where an
                // error-class exception would wrap it in a stacktrace tuple.
                Poll::Ready(Err(Exception::exit(reason.into_raw())))
            }
        }
    }
}

impl Drop for FiberFuture {
    fn drop(&mut self) {
        // Invariant (2): the drop runs on the pinned thread (the kill path
        // drops pending_trap under the owning scheduler's &mut). Dropping
        // the inner coroutine force-unwinds a suspended stack so its
        // destructors run (spike-verified).
        self.assert_pinned_thread("dropped");
    }
}

#[cfg(test)]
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

    fn poll_once(fut: &mut FiberFuture, resume: Resume) -> (Poll<FiberOutcome>, Option<Desire>) {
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
        let coroutine = FiberCoroutine::new(|yielder, ()| {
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
        match p2 {
            Poll::Ready(Ok(t)) => assert_eq!(t, Term::int(42)),
            other => panic!("expected Ready(Ok(42)), got {other:?}"),
        }
        assert!(d2.is_none());
    }

    /// A body panic is caught AT the poll and becomes the bounded
    /// {rust_panic, Msg} exception -- never an unwind into the caller.
    #[test]
    fn a_body_panic_is_caught_as_rust_panic() {
        let coroutine = FiberCoroutine::new(|_yielder, ()| {
            let _ = channel::take_resume();
            panic!("smoke me a kipper");
        });
        let mut fut = FiberFuture::new(coroutine, "panicky".into());

        let (polled, desire) = poll_once(&mut fut, Resume::Start);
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
        assert!(matches!(polled, Poll::Ready(Err(_))));
        assert!(desire.is_none());

        let reason = rx.recv().expect("pre-ack hook fired");
        assert_eq!(
            reason.decode::<RustPanic>(),
            Ok(RustPanic {
                message: Bytes(b"smoke me another kipper".to_vec())
            })
        );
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

        let coroutine = FiberCoroutine::new(|yielder, ()| {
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
}
