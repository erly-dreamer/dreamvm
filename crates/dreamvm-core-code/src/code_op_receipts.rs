//! The answers the code coordinator owes, and who waits for them.

use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::{CodeOpOutcome, CodeOpReceiptKey, CodeOpResult};

/// Runs once with an operation's outcome, on the thread that decided it or stopped the VM.
/// It must not block.
pub type CodeOpWatch = Box<dyn FnOnce(CodeOpOutcome) + Send>;

enum Waiter {
    /// A caller that asks for the answer, with the answer once there is one.
    Poll(Option<CodeOpResult>),
    /// A caller that is told.
    Watch(CodeOpWatch),
}

#[derive(Default)]
struct Receipts {
    waiters: HashMap<CodeOpReceiptKey, Waiter>,
    /// The VM has halted or shuts down, so no operation would be answered.
    stopped: bool,
    /// Watches to run once their coordinator has let go of its locks.
    settled: Vec<(CodeOpWatch, CodeOpOutcome)>,
}

#[derive(Default)]
pub(crate) struct CodeOpReceipts {
    receipts: Mutex<Receipts>,
    /// Whether `settled` has entries.
    has_settled: AtomicBool,
}

impl CodeOpReceipts {
    fn lock(&self) -> MutexGuard<'_, Receipts> {
        self.receipts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes room for an answer, unless a watch waits for it already.
    pub(crate) fn expect(&self, key: CodeOpReceiptKey) {
        self.lock().waiters.entry(key).or_insert(Waiter::Poll(None));
    }

    /// Has `watch` told the answer. In a stopped VM it runs now, and this returns `false`.
    pub(crate) fn watch(&self, key: CodeOpReceiptKey, watch: CodeOpWatch) -> bool {
        let mut receipts = self.lock();
        if receipts.stopped {
            drop(receipts);
            watch(CodeOpOutcome::VmStopped);
            return false;
        }
        receipts.waiters.insert(key, Waiter::Watch(watch));
        true
    }

    /// Keeps the answer for a polling caller, or settles the caller's watch. Drops an
    /// answer nobody waits for.
    pub(crate) fn record(&self, key: CodeOpReceiptKey, result: CodeOpResult) {
        let mut receipts = self.lock();
        match receipts.waiters.remove(&key) {
            Some(Waiter::Poll(_)) => {
                receipts.waiters.insert(key, Waiter::Poll(Some(result)));
            }
            Some(Waiter::Watch(watch)) => {
                receipts.settled.push((watch, result.outcome));
                self.has_settled.store(true, Ordering::Release);
            }
            None => {}
        }
    }

    pub(crate) fn peek(&self, key: CodeOpReceiptKey) -> Option<CodeOpResult> {
        match self.lock().waiters.get(&key)? {
            Waiter::Poll(answer) => *answer,
            Waiter::Watch(_) => None,
        }
    }

    pub(crate) fn take(&self, key: CodeOpReceiptKey) -> Option<CodeOpResult> {
        let mut receipts = self.lock();
        let Waiter::Poll(Some(result)) = *receipts.waiters.get(&key)? else {
            return None;
        };
        receipts.waiters.remove(&key);
        Some(result)
    }

    pub(crate) fn discard(&self, key: CodeOpReceiptKey) {
        let waiter = self.lock().waiters.remove(&key);
        // Outside the lock: a watch's captures have destructors of their own.
        drop(waiter);
    }

    /// Settles every watch with [`CodeOpOutcome::VmStopped`], and later ones at once.
    pub(crate) fn stop(&self) {
        let mut receipts = self.lock();
        receipts.stopped = true;
        let Receipts {
            waiters, settled, ..
        } = &mut *receipts;
        for (_, waiter) in waiters.extract_if(|_, waiter| matches!(waiter, Waiter::Watch(_))) {
            if let Waiter::Watch(watch) = waiter {
                settled.push((watch, CodeOpOutcome::VmStopped));
            }
        }
        self.has_settled
            .store(!settled.is_empty(), Ordering::Release);
    }

    pub(crate) fn resume(&self) {
        self.lock().stopped = false;
    }

    /// Runs the settled watches.
    pub(crate) fn run_settled(&self) {
        if !self.has_settled.load(Ordering::Acquire) {
            return;
        }
        let mut receipts = self.lock();
        self.has_settled.store(false, Ordering::Release);
        let settled = core::mem::take(&mut receipts.settled);
        drop(receipts);
        for (watch, outcome) in settled {
            watch(outcome);
        }
    }
}

/// Blocks a thread until its [`CodeOpWatch`] has run.
pub struct CodeOpWait(Arc<(Mutex<Option<CodeOpOutcome>>, Condvar)>);

impl CodeOpWait {
    /// A wait, and the watch that ends it.
    pub fn new() -> (CodeOpWatch, Self) {
        let slot = Arc::new((Mutex::new(None), Condvar::new()));
        let wait = Self(Arc::clone(&slot));
        let watch = move |outcome| {
            *slot.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
            slot.1.notify_one();
        };
        (Box::new(watch), wait)
    }

    /// The operation's outcome, or `None` if it takes longer than `timeout`.
    #[must_use]
    pub fn wait(&self, timeout: Duration) -> Option<CodeOpOutcome> {
        let (slot, settled) = &*self.0;
        let outcome = slot.lock().unwrap_or_else(PoisonError::into_inner);
        let (outcome, _) = settled
            .wait_timeout_while(outcome, timeout, |outcome| outcome.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        *outcome
    }
}
