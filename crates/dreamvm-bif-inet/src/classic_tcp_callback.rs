//! The original canonical TCP driver alarm, shared across backing changes.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, Waker};

/// One canonical descriptor's callback state, retained through backing changes.
/// The original Port bank remains its only alarm poller.
#[doc(hidden)]
#[derive(Default)]
pub struct ClassicTcpCallback {
    state: Mutex<CallbackState>,
}

#[derive(Default)]
struct CallbackState {
    alarm: Option<Pin<Box<tokio::time::Sleep>>>,
    multi: Vec<Arc<tokio::time::Instant>>,
    wake: Option<Waker>,
    runtime: Option<tokio::runtime::Handle>,
    caller: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
}

/// The original request's unique timer receipt, independent of its wire ref.
/// The shared callback owns the actual multi-timer entry until cancellation.
#[doc(hidden)]
pub struct ClassicTcpTimer {
    deadline: Arc<tokio::time::Instant>,
    callback: Weak<ClassicTcpCallback>,
    multi: bool,
}

impl ClassicTcpTimer {
    /// Observe the same deadline retained by the actual timer entry.
    #[must_use]
    pub fn deadline(&self) -> tokio::time::Instant {
        *self.deadline
    }
}

impl Drop for ClassicTcpTimer {
    fn drop(&mut self) {
        let Some(callback) = self.callback.upgrade() else {
            return;
        };
        let wake = {
            let mut state = callback.state.lock().expect("TCP callback mutex poisoned");
            if self.multi {
                let Some(index) = state
                    .multi
                    .iter()
                    .position(|entry| Arc::ptr_eq(entry, &self.deadline))
                else {
                    return;
                };
                state.multi.remove(index);
                if index != 0 {
                    return;
                }
                let next = state.multi.first().map(|entry| **entry);
                reset_alarm(&mut state, next);
            } else {
                state.alarm = None;
            }
            state.wake.clone()
        };
        // A replacement Sleep has not registered its timer waker yet. Use
        // the original bank nomination after releasing the callback guard.
        if let Some(wake) = wake {
            wake.wake()
        }
    }
}

fn reset_alarm(state: &mut CallbackState, deadline: Option<tokio::time::Instant>) {
    if deadline.is_some() && state.runtime.is_none() {
        state.runtime = Some(tokio::runtime::Handle::current());
    }
    match (state.alarm.as_mut(), deadline) {
        (Some(alarm), Some(deadline)) => alarm.as_mut().reset(deadline),
        (None, Some(deadline)) => {
            let runtime = state
                .runtime
                .as_ref()
                .expect("original timer runtime")
                .clone();
            let _runtime = runtime.enter();
            state.alarm = Some(Box::pin(tokio::time::sleep_until(deadline)));
        }
        (_, None) => state.alarm = None,
    }
}

impl ClassicTcpCallback {
    /// Prepare the original descriptor's callback owner before publication.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    // Both operations run under the original output-history loan. This
    // serializes init_caller with queue admission and low-water callbacks.
    pub(crate) fn replace_caller(
        &self,
        caller: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    ) -> Option<dreamvm_resources::socket_delivery::PreparedSocketNotice> {
        std::mem::replace(
            &mut self
                .state
                .lock()
                .expect("TCP callback mutex poisoned")
                .caller,
            caller,
        )
    }

    pub(crate) fn take_caller(
        &self,
    ) -> Option<dreamvm_resources::socket_delivery::PreparedSocketNotice> {
        self.state
            .lock()
            .expect("TCP callback mutex poisoned")
            .caller
            .take()
    }

    /// Set or cancel the actual driver alarm without copying its deadline.
    ///
    /// # Panics
    /// Panics if the original callback mutex is poisoned.
    pub fn set_alarm(&self, alarm: Option<Pin<Box<tokio::time::Sleep>>>) {
        let old = std::mem::replace(
            &mut self
                .state
                .lock()
                .expect("TCP callback mutex poisoned")
                .alarm,
            alarm,
        );
        drop(old);
    }

    /// Reserve actual multi-timer storage before accepting another request.
    ///
    /// # Errors
    /// Returns allocation refusal without changing admitted timers.
    ///
    /// # Panics
    /// Panics if the original callback mutex is poisoned.
    pub fn reserve_timers(
        &self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.state
            .lock()
            .expect("TCP callback mutex poisoned")
            .multi
            .try_reserve(additional)
    }

    /// Retain the original bank wake before publishing this callback owner.
    ///
    /// # Panics
    /// Panics if the original callback mutex is poisoned.
    pub fn bind_wake(&self, wake: Waker) {
        let old = self
            .state
            .lock()
            .expect("TCP callback mutex poisoned")
            .wake
            .replace(wake);
        drop(old);
    }

    /// Retain a finite single request without adding it to the multi list.
    #[must_use]
    pub fn single_timer(self: &Arc<Self>, deadline: tokio::time::Instant) -> ClassicTcpTimer {
        ClassicTcpTimer {
            deadline: Arc::new(deadline),
            callback: Arc::downgrade(self),
            multi: false,
        }
    }

    /// Move an admitted deadline into the descriptor's actual multi list.
    ///
    /// # Panics
    /// Panics if storage was not reserved before admission, the callback mutex
    /// is poisoned, or the first timer has no admitting runtime.
    #[must_use]
    pub fn multi_timer(self: &Arc<Self>, deadline: tokio::time::Instant) -> ClassicTcpTimer {
        let deadline = Arc::new(deadline);
        let wake = {
            let mut state = self.state.lock().expect("TCP callback mutex poisoned");
            assert!(
                state.multi.len() < state.multi.capacity(),
                "timer storage precedes admission"
            );
            let index = state.multi.partition_point(|entry| **entry < *deadline);
            state.multi.insert(index, Arc::clone(&deadline));
            if index == 0 {
                reset_alarm(&mut state, Some(*deadline));
            }
            state.wake.clone()
        };
        if let Some(wake) = wake {
            wake.wake()
        }
        ClassicTcpTimer {
            deadline,
            callback: Arc::downgrade(self),
            multi: true,
        }
    }

    /// Rearm the actual alarm from the original retained multi-timer entries.
    ///
    /// # Panics
    /// Panics if the callback mutex is poisoned or its first timer has no
    /// admitting runtime. Later retirement uses that original runtime.
    pub fn reset_alarm(&self, deadline: Option<tokio::time::Instant>) {
        reset_alarm(
            &mut self.state.lock().expect("TCP callback mutex poisoned"),
            deadline,
        );
    }

    /// Observe whether the actual driver alarm is armed.
    ///
    /// # Panics
    /// Panics if the original callback mutex is poisoned.
    #[must_use]
    pub fn alarm_deadline(&self) -> Option<tokio::time::Instant> {
        self.state
            .lock()
            .expect("TCP callback mutex poisoned")
            .alarm
            .as_ref()
            .map(|alarm| alarm.deadline())
    }

    /// Poll the sole alarm from the original operation bank.
    ///
    /// # Panics
    /// Panics if the original callback mutex is poisoned.
    pub fn poll_alarm(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = self.state.lock().expect("TCP callback mutex poisoned");
        match state.alarm.as_mut() {
            Some(alarm) => alarm.as_mut().poll(cx),
            None => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct BankWake(std::sync::atomic::AtomicUsize);
    impl std::task::Wake for BankWake {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn original_multi_entries_rearm_after_overwritten_alarm_and_off_runtime_retirement() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let callback = ClassicTcpCallback::new();
        let bank_wake = Arc::new(BankWake::default());
        callback.bind_wake(Waker::from(Arc::clone(&bank_wake)));
        let now = tokio::time::Instant::now();
        let first_deadline = now - std::time::Duration::from_millis(2);
        let next_deadline = now - std::time::Duration::from_millis(1);
        let (first, next, equal) = {
            let _runtime = runtime.enter();
            callback.reserve_timers(3).unwrap();
            let first = callback.multi_timer(first_deadline);
            let next = callback.multi_timer(next_deadline);
            let equal = callback.multi_timer(next_deadline);
            callback.set_alarm(Some(Box::pin(tokio::time::sleep_until(
                now + std::time::Duration::from_secs(60),
            ))));
            (first, next, equal)
        };
        // Removing a non-head entry must not rebuild a CONNECT-overwritten
        // alarm. Equal deadlines still identify distinct original entries.
        drop(next);
        assert_eq!(
            callback.alarm_deadline(),
            Some(now + std::time::Duration::from_secs(60))
        );
        // The expired driver callback may already have consumed its Sleep.
        // Original off-runtime retirement still owns its admitting runtime.
        callback.set_alarm(None);
        let before = bank_wake.0.load(std::sync::atomic::Ordering::SeqCst);
        drop(first);
        assert_eq!(callback.alarm_deadline(), Some(next_deadline));
        assert_eq!(
            bank_wake.0.load(std::sync::atomic::Ordering::SeqCst),
            before + 1
        );
        runtime.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                std::future::poll_fn(|cx| callback.poll_alarm(cx)),
            )
            .await
            .expect("the original bank must service the remaining actual expiry");
        });
        drop(equal);
        assert_eq!(callback.alarm_deadline(), None);
    }
}
