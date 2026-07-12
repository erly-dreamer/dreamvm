//! `FiberFuture` -- the corosensei coroutine wrapped as the shipped trap
//! future, and the crate's ONE `unsafe impl Send` (ADR 0032).
//!
//! # The Send assertion and why it is sound
//!
//! A corosensei [`Coroutine`] is `!Send` BY CONSTRUCTION -- the design leans
//! on that (thread migration of a running stack is type-forbidden). The
//! shipped trap slot (`Process.pending_trap`) requires `Send + 'static`.
//! This module asserts `Send` over the wrapper, sound under two invariants:
//!
//! 1. **Polls happen on the pinned thread.** The R5 non-stealable pin keeps
//!    a fiber-carrying process on its owning scheduler: the fiber pin joins
//!    the scheduler-bound-I/O pin at BOTH migration exits
//!    (`grant_migration` pull + `try_push_rebalance` push).
//! 2. **Drops happen on the pinned thread.** Exits route through the owning
//!    scheduler's drain (`exit_process` runs under that scheduler's
//!    `&mut`); the VM-halt teardown is the one documented exception, after
//!    sibling schedulers are joined.
//!
//! Both invariants carry DEBUG thread-identity assertions: the owning
//! thread is stamped at first poll and asserted on every poll and in
//! `Drop`. A violated assertion is an invariant break in the scheduler, not
//! user error -- it must panic loudly in debug and is unreachable when the
//! two invariants hold.
#![allow(unsafe_code)]

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::thread::ThreadId;

use corosensei::{Coroutine, CoroutineResult};
use dreamvm_error::Exception;
use dreamvm_term::Term;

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
    /// The pinned thread, stamped at first poll. `None` until then (the
    /// future is CREATED on the spawn factory's thread, which is already
    /// the owning scheduler thread, but the stamp waits for the first poll
    /// so the invariant is anchored where it matters).
    pinned_to: Option<ThreadId>,
    /// The process label, for assertion messages only.
    label: String,
}

// THE ONE UNSAFE (ADR 0032): sound under the R5 pin (polls) + the
// home-thread exit routing (drops), both debug-asserted below. See the
// module docs for the full audit shape.
unsafe impl Send for FiberFuture {}

impl FiberFuture {
    /// Wrap a built coroutine as the trap future. `label` names the process
    /// in assertion messages (the spec name).
    pub fn new(coroutine: FiberCoroutine, label: String) -> Self {
        Self {
            coroutine,
            pinned_to: None,
            label,
        }
    }

    #[inline]
    fn assert_pinned_thread(&mut self, site: &str) {
        let here = std::thread::current().id();
        match self.pinned_to {
            None => self.pinned_to = Some(here),
            Some(pinned) => debug_assert!(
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
                Poll::Ready(Err(rust_panic_exception(&msg)))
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

/// Build the `{rust_panic, Msg}`-shaped exception for a body panic, with the
/// message bounded (the same cap discipline as the host-runtime watcher --
/// every linked process receives the reason).
fn rust_panic_exception(msg: &str) -> Exception {
    let tag = Term::atom(
        erly_symbols::Atom::from_utf8(b"rust_panic").expect("rust_panic is a valid atom"),
    );
    let capped: String = msg.chars().take(256).collect();
    let reason = Term::tuple(vec![tag, Term::binary(capped.into_bytes())]);
    Exception::error(reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{self, Desire, Resume};
    use futures_util::task::noop_waker_ref;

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
            channel::record_desire(Desire::MailboxAny);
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
