//! The answers the code coordinator owes, and who waits for them.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::{CodeOpKind, CodeOpOutcome, CodeOpReceiptKey, CodeOpResult};

/// Full receipt combining the operation's identity and its result.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CodeOpReceipt {
    pub key: CodeOpReceiptKey,
    pub result: CodeOpResult,
}

impl CodeOpReceipt {
    fn vm_stopped(key: CodeOpReceiptKey) -> Self {
        Self {
            key,
            result: CodeOpResult {
                module: 0,
                expected_gen: None,
                published_cs_ver: 0,
                outcome: CodeOpOutcome::VmStopped,
            },
        }
    }
}

/// Told the full receipt once the code view that holds the result is published.
/// Must not block.
pub type CodeOpWatch = Box<dyn FnOnce(CodeOpReceipt) + Send>;

/// A settled watch the caller invokes after publishing the code view and
/// releasing the coordinator's locks.
pub struct SettledCodeOpWatch {
    watch: CodeOpWatch,
    receipt: CodeOpReceipt,
}

impl SettledCodeOpWatch {
    pub fn invoke(self) {
        (self.watch)(self.receipt);
    }
}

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
}

#[derive(Default)]
pub(crate) struct CodeOpReceipts {
    receipts: Mutex<Receipts>,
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
            watch(CodeOpReceipt::vm_stopped(key));
            return false;
        }
        receipts.waiters.insert(key, Waiter::Watch(watch));
        true
    }

    /// Keeps the answer for a polling caller, or returns the settled watch for the caller
    /// to invoke after publishing. Drops an answer nobody waits for.
    pub(crate) fn record(
        &self,
        key: CodeOpReceiptKey,
        result: CodeOpResult,
    ) -> Option<SettledCodeOpWatch> {
        let mut receipts = self.lock();
        match receipts.waiters.remove(&key) {
            Some(Waiter::Poll(_)) => {
                receipts.waiters.insert(key, Waiter::Poll(Some(result)));
                None
            }
            Some(Waiter::Watch(watch)) => Some(SettledCodeOpWatch {
                watch,
                receipt: CodeOpReceipt { key, result },
            }),
            None => None,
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
    /// Returns the settled watches for the caller to invoke after publishing.
    pub(crate) fn stop(&self) -> Vec<SettledCodeOpWatch> {
        let mut receipts = self.lock();
        receipts.stopped = true;
        let mut settled = Vec::new();
        for (key, waiter) in receipts
            .waiters
            .extract_if(|_, waiter| matches!(waiter, Waiter::Watch(_)))
        {
            if let Waiter::Watch(watch) = waiter {
                settled.push(SettledCodeOpWatch {
                    watch,
                    receipt: CodeOpReceipt::vm_stopped(key),
                });
            }
        }
        settled
    }

    pub(crate) fn resume(&self) {
        self.lock().stopped = false;
    }
}

/// Blocks a thread until its [`CodeOpWatch`] has run.
pub struct CodeOpWait(Arc<(Mutex<Option<CodeOpReceipt>>, Condvar)>);

impl CodeOpWait {
    /// A wait, and the watch that ends it.
    pub fn new() -> (CodeOpWatch, Self) {
        let slot = Arc::new((Mutex::new(None), Condvar::new()));
        let wait = Self(Arc::clone(&slot));
        let watch = move |receipt: CodeOpReceipt| {
            *slot.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(receipt);
            slot.1.notify_one();
        };
        (Box::new(watch), wait)
    }

    /// A handle that wakes the blocked thread on cancellation, so it exits
    /// immediately instead of parking for the full timeout.
    #[must_use]
    pub fn canceller(&self) -> CodeOpWaitCanceller {
        CodeOpWaitCanceller(Arc::clone(&self.0))
    }

    /// The operation's receipt, or `None` if it takes longer than `timeout`.
    #[must_use]
    pub fn wait(&self, timeout: Duration) -> Option<CodeOpReceipt> {
        let (slot, settled) = &*self.0;
        let guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        let (guard, _) = settled
            .wait_timeout_while(guard, timeout, |receipt| receipt.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        *guard
    }
}

/// Wakes a blocked [`CodeOpWait::wait`] call when the caller drops its future,
/// so the OS thread exits immediately instead of parking for the full timeout.
pub struct CodeOpWaitCanceller(Arc<(Mutex<Option<CodeOpReceipt>>, Condvar)>);

impl CodeOpWaitCanceller {
    /// Wakes the blocked thread with a synthetic `VmStopped` receipt.
    pub fn cancel(self) {
        let key = CodeOpReceiptKey {
            caller: CodeOpReceiptKey::RUST_CALLER,
            op_id: 0,
            kind: CodeOpKind::LoadBinary,
        };
        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(CodeOpReceipt {
            key,
            result: CodeOpResult {
                module: 0,
                expected_gen: None,
                published_cs_ver: 0,
                outcome: CodeOpOutcome::VmStopped,
            },
        });
        self.0.1.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key(op_id: u64) -> CodeOpReceiptKey {
        CodeOpReceiptKey {
            caller: CodeOpReceiptKey::RUST_CALLER,
            op_id,
            kind: CodeOpKind::LoadBinary,
        }
    }

    fn test_result(module: u32) -> CodeOpResult {
        CodeOpResult {
            module,
            expected_gen: None,
            published_cs_ver: 1,
            outcome: CodeOpOutcome::Loaded,
        }
    }

    #[test]
    fn record_returns_settled_watch_to_caller() {
        let receipts = CodeOpReceipts::default();
        let key = test_key(1);
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired_clone = Arc::clone(&fired);
        let watch: CodeOpWatch = Box::new(move |_receipt| {
            fired_clone.store(true, std::sync::atomic::Ordering::Release);
        });
        receipts.watch(key, watch);
        let settled = receipts.record(key, test_result(42));
        assert!(!fired.load(std::sync::atomic::Ordering::Acquire));
        assert!(settled.is_some(), "record must return the settled watch");
        settled.unwrap().invoke();
        assert!(fired.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn stop_returns_settled_watches_to_caller() {
        let receipts = CodeOpReceipts::default();
        let count = Arc::new(std::sync::atomic::AtomicU32::new(0));
        for i in 0..3 {
            let c = Arc::clone(&count);
            receipts.watch(
                test_key(i),
                Box::new(move |_| {
                    c.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                }),
            );
        }
        let settled = receipts.stop();
        assert_eq!(count.load(std::sync::atomic::Ordering::Acquire), 0);
        assert_eq!(settled.len(), 3);
        for s in settled {
            s.invoke();
        }
        assert_eq!(count.load(std::sync::atomic::Ordering::Acquire), 3);
    }

    #[test]
    fn canceller_wakes_blocked_wait_immediately() {
        let (watch, wait) = CodeOpWait::new();
        let canceller = wait.canceller();
        let handle = std::thread::spawn(move || wait.wait(Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(20));
        canceller.cancel();
        let receipt = handle.join().expect("thread panicked");
        assert!(receipt.is_some(), "canceller must wake the waiter");
        assert_eq!(receipt.unwrap().result.outcome, CodeOpOutcome::VmStopped);
        drop(watch);
    }

    #[test]
    fn receipt_key_mismatch_is_detectable() {
        let key_a = test_key(1);
        let key_b = CodeOpReceiptKey {
            caller: CodeOpReceiptKey::RUST_CALLER,
            op_id: 2,
            kind: CodeOpKind::LoadBinary,
        };
        let receipt_a = CodeOpReceipt {
            key: key_a,
            result: test_result(10),
        };
        let receipt_b = CodeOpReceipt {
            key: key_b,
            result: test_result(10),
        };
        assert_eq!(receipt_a.key, key_a);
        assert_ne!(receipt_a.key, key_b);
        assert_ne!(receipt_b.key, key_a);
    }

    #[test]
    fn stop_after_record_delivers_watches_in_order() {
        let receipts = CodeOpReceipts::default();
        let key = test_key(10);
        let result = test_result(55);
        let order = Arc::new(std::sync::Mutex::new(Vec::<&str>::new()));
        let order_w = Arc::clone(&order);
        let watch: CodeOpWatch = Box::new(move |_receipt| {
            order_w.lock().unwrap().push("watch");
        });
        receipts.watch(key, watch);
        let settled = receipts.record(key, result);
        assert!(settled.is_some());
        settled.unwrap().invoke();
        let stop_settled = receipts.stop();
        for s in stop_settled {
            s.invoke();
        }
        let log = order.lock().unwrap();
        assert_eq!(&*log, &["watch"]);
        let late_fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lf = Arc::clone(&late_fired);
        let was_live = receipts.watch(
            test_key(11),
            Box::new(move |r| {
                assert_eq!(r.result.outcome, CodeOpOutcome::VmStopped);
                lf.store(true, std::sync::atomic::Ordering::Release);
            }),
        );
        assert!(!was_live, "watch after stop must fire immediately");
        assert!(late_fired.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn wait_receives_receipt_from_watch() {
        let (watch, wait) = CodeOpWait::new();
        let key = test_key(7);
        let result = test_result(99);
        let receipt = CodeOpReceipt { key, result };
        let handle = std::thread::spawn(move || wait.wait(Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(20));
        watch(receipt);
        let got = handle.join().expect("thread panicked");
        assert!(got.is_some());
        let got = got.unwrap();
        assert_eq!(got.key, key);
        assert_eq!(got.result.module, 99);
        assert_eq!(got.result.outcome, CodeOpOutcome::Loaded);
    }
}
