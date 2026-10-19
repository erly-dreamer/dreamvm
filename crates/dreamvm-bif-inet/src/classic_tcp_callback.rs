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
    multi: Vec<MultiTimer>,
    reserved: usize,
    wake: Option<Waker>,
    runtime: Option<tokio::runtime::Handle>,
    caller: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    closed_sent: bool,
    linger_zero: bool,
}

struct MultiTimer {
    deadline: Arc<tokio::time::Instant>,
    send: Option<ClassicTcpSendTimeout>,
}

/// Identity of a popped original request timer, independent of wrapped refs.
#[doc(hidden)]
pub struct ClassicTcpTimerKey(Arc<tokio::time::Instant>);

/// The callback selected by the original driver alarm in a multi-timer role.
#[doc(hidden)]
pub enum ClassicTcpTimeout {
    /// Complete the request holding this exact timer receipt.
    Request(ClassicTcpTimerKey),
    /// Run the original busy-send callback with its preadmitted Home route.
    Send(ClassicTcpSendTimeout),
}

/// Preadmitted effects for the original busy-send callback.
/// It retains replacement queue storage, never the socket or callback owner.
#[doc(hidden)]
pub struct ClassicTcpSendTimeout {
    pub(crate) failure: dreamvm_resources::socket_delivery::PreparedSocketNotice,
    pub(crate) replacement: Arc<crate::resource::SocketOutputCohort>,
}

pub(crate) enum ClassicTcpMultiPoll {
    Expired(Option<ClassicTcpTimeout>),
    InputRequired(Option<Waker>),
}

// Storage custody only. Preparation can outlive another Home admission, so
// its actual vector slot stays reserved until commit or abandoned preparation.
pub(crate) struct PreparedClassicSendTimer {
    callback: Arc<ClassicTcpCallback>,
    timeout: Option<ClassicTcpSendTimeout>,
}

impl Drop for PreparedClassicSendTimer {
    fn drop(&mut self) {
        if self.timeout.is_some() {
            let mut state = self
                .callback
                .state
                .lock()
                .expect("TCP callback mutex poisoned");
            state.reserved -= 1;
        }
    }
}

impl PreparedClassicSendTimer {
    pub(crate) fn commit(mut self, milliseconds: u64) -> Option<Waker> {
        let deadline =
            Arc::new(tokio::time::Instant::now() + std::time::Duration::from_millis(milliseconds));
        {
            let mut state = self
                .callback
                .state
                .lock()
                .expect("TCP callback mutex poisoned");
            state.reserved -= 1;
            let index = state
                .multi
                .partition_point(|entry| *entry.deadline < *deadline);
            state.multi.insert(
                index,
                MultiTimer {
                    deadline: Arc::clone(&deadline),
                    send: self.timeout.take(),
                },
            );
            if index == 0 {
                reset_alarm(&mut state, Some(*deadline));
            }
            state.wake.clone()
        }
    }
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

    /// Match the actual popped entry rather than its potentially wrapped wire ref.
    #[must_use]
    pub fn matches(&self, key: &ClassicTcpTimerKey) -> bool {
        Arc::ptr_eq(&self.deadline, &key.0)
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
                    .position(|entry| Arc::ptr_eq(&entry.deadline, &self.deadline))
                else {
                    return;
                };
                state.multi.remove(index);
                if index != 0 {
                    return;
                }
                let next = state.multi.first().map(|entry| *entry.deadline);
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

fn pop_multi(state: &mut CallbackState) -> Option<ClassicTcpTimeout> {
    if state.multi.is_empty() {
        return None;
    }
    let timer = state.multi.remove(0);
    Some(match timer.send {
        Some(notice) => ClassicTcpTimeout::Send(notice),
        None => ClassicTcpTimeout::Request(ClassicTcpTimerKey(timer.deadline)),
    })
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

    // inet_drv tcp_closed_message keeps CLOSE_SENT for this driver lifetime,
    // including descriptor replacement. Fresh accepted Ports get a new owner.
    pub(crate) fn claim_closed_notice(&self) -> bool {
        let mut state = self.state.lock().expect("TCP callback mutex poisoned");
        !std::mem::replace(&mut state.closed_sent, true)
    }

    // inet_set_opts authors LINGER_ZERO before setsockopt. FDOPEN does not
    // replace this driver flag with the newly borrowed socket's option.
    pub(crate) fn set_linger_zero(&self, enabled: bool) {
        self.state
            .lock()
            .expect("TCP callback mutex poisoned")
            .linger_zero = enabled;
    }

    pub(crate) fn linger_zero(&self) -> bool {
        self.state
            .lock()
            .expect("TCP callback mutex poisoned")
            .linger_zero
    }

    pub(crate) fn bind_runtime(&self, runtime: &tokio::runtime::Handle) {
        let mut state = self.state.lock().expect("TCP callback mutex poisoned");
        if state.runtime.is_none() {
            state.runtime = Some(runtime.clone());
        }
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
        let mut state = self.state.lock().expect("TCP callback mutex poisoned");
        let additional = additional.saturating_add(state.reserved);
        state.multi.try_reserve(additional)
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
                state.multi.len() + state.reserved < state.multi.capacity(),
                "timer storage precedes admission"
            );
            let index = state
                .multi
                .partition_point(|entry| *entry.deadline < *deadline);
            state.multi.insert(
                index,
                MultiTimer {
                    deadline: Arc::clone(&deadline),
                    send: None,
                },
            );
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

    pub(crate) fn prepare_send_timer(
        self: &Arc<Self>,
        notice: dreamvm_resources::socket_delivery::PreparedSocketNotice,
    ) -> Result<PreparedClassicSendTimer, ()> {
        let mut state = self.state.lock().expect("TCP callback mutex poisoned");
        let additional = state.reserved.checked_add(1).ok_or(())?;
        state.multi.try_reserve(additional).map_err(|_| ())?;
        state.reserved = additional;
        drop(state);
        Ok(PreparedClassicSendTimer {
            callback: Arc::clone(self),
            timeout: Some(ClassicTcpSendTimeout {
                failure: notice,
                replacement: Arc::new(crate::resource::SocketOutputCohort::default()),
            }),
        })
    }

    pub(crate) fn remove_send_timer(&self) -> Option<(ClassicTcpSendTimeout, Option<Waker>)> {
        let (notice, wake) = {
            let mut state = self.state.lock().expect("TCP callback mutex poisoned");
            let index = state.multi.iter().position(|entry| entry.send.is_some())?;
            let timer = state.multi.remove(index);
            let wake = if index == 0 {
                let next = state.multi.first().map(|entry| *entry.deadline);
                reset_alarm(&mut state, next);
                state.wake.clone()
            } else {
                None
            };
            (timer.send, wake)
        };
        notice.map(|notice| (notice, wake))
    }

    pub(crate) fn send_timer_at_head(&self) -> bool {
        self.state
            .lock()
            .expect("TCP callback mutex poisoned")
            .multi
            .first()
            .is_some_and(|timer| timer.send.is_some())
    }

    /// Poll and remove one original multi entry in the same callback loan.
    /// A concurrent low-water removal cannot replace the alarm between its
    /// readiness check and selection of the actual callback head.
    ///
    /// # Panics
    /// Panics if the callback mutex is poisoned.
    pub(crate) fn poll_multi(
        &self,
        cx: &mut Context<'_>,
        send_ready: bool,
    ) -> Poll<ClassicTcpMultiPoll> {
        let mut state = self.state.lock().expect("TCP callback mutex poisoned");
        match state.alarm.as_mut() {
            Some(alarm) => {
                std::task::ready!(alarm.as_mut().poll(cx));
            }
            None => return Poll::Pending,
        }
        if !send_ready
            && state
                .multi
                .first()
                .is_some_and(|timer| timer.send.is_some())
        {
            // A request head can retire after the lender's non-destructive
            // peek. Leave the actual alarm and closing Send untouched.
            return Poll::Ready(ClassicTcpMultiPoll::InputRequired(state.wake.clone()));
        }
        state.alarm = None;
        Poll::Ready(ClassicTcpMultiPoll::Expired(pop_multi(&mut state)))
    }

    #[cfg(test)]
    pub(crate) fn pop_multi(&self) -> Option<ClassicTcpTimeout> {
        pop_multi(&mut self.state.lock().expect("TCP callback mutex poisoned"))
    }

    /// Rearm and nominate the same bank after one bounded multi callback.
    ///
    /// # Panics
    /// Panics if the callback mutex is poisoned or its admitting runtime is absent.
    pub fn finish_multi(&self) {
        let wake = {
            let mut state = self.state.lock().expect("TCP callback mutex poisoned");
            let next = state.multi.first().map(|entry| *entry.deadline);
            reset_alarm(&mut state, next);
            state.wake.clone()
        };
        if let Some(wake) = wake {
            wake.wake();
        }
    }

    /// Retire the stopped driver's actual timers, wake and current caller.
    /// Independent sources retire after the callback loan ends.
    ///
    /// # Panics
    /// Resumes the first retirement incident after all original sources retire.
    pub fn retire(&self) {
        let (alarm, timers, caller, wake) = {
            let mut state = self.state.lock().expect("TCP callback mutex poisoned");
            (
                state.alarm.take(),
                std::mem::take(&mut state.multi),
                state.caller.take(),
                state.wake.take(),
            )
        };
        let mut incident = None;
        let mut retain = |result: std::thread::Result<()>| {
            if let Err(payload) = result {
                if incident.is_none() {
                    incident = Some(payload);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
                {
                    std::mem::forget(secondary);
                }
            }
        };
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(alarm),
        )));
        for timer in timers {
            retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(timer),
            )));
        }
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(caller),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(wake),
        )));
        if let Some(incident) = incident {
            std::panic::resume_unwind(incident);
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

    #[tokio::test]
    async fn retired_request_head_cannot_consume_a_send_without_its_input_loan() {
        let callback = ClassicTcpCallback::new();
        callback.bind_runtime(&tokio::runtime::Handle::current());
        let bank_wake = Arc::new(BankWake::default());
        callback.bind_wake(Waker::from(Arc::clone(&bank_wake)));
        let registry = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            ),
        );
        let owner = registry.identity_domain().mint_pid(1, 0).unwrap();
        let port = registry.identity_domain().mint_port(1).unwrap();
        let failure = registry
            .prepare_driver_failure_notice(owner, port, 0)
            .unwrap();
        let timer = callback.prepare_send_timer(failure).unwrap();
        if let Some(wake) = timer.commit(0) {
            wake.wake();
        }
        callback.reserve_timers(1).unwrap();
        let request =
            callback.multi_timer(tokio::time::Instant::now() - std::time::Duration::from_millis(1));
        assert!(!callback.send_timer_at_head());
        // This original receipt can retire offruntime after the lender peeks.
        drop(request);
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            std::future::poll_fn(|cx| callback.poll_alarm(cx)),
        )
        .await
        .unwrap();
        let deadline = callback.alarm_deadline();
        let mut cx = Context::from_waker(Waker::noop());
        let Poll::Ready(ClassicTcpMultiPoll::InputRequired(wake)) =
            callback.poll_multi(&mut cx, false)
        else {
            panic!("the newly revealed closing Send must wait for its input loan");
        };
        assert_eq!(callback.alarm_deadline(), deadline);
        assert!(callback.send_timer_at_head());
        let before = bank_wake.0.load(std::sync::atomic::Ordering::SeqCst);
        wake.expect("same original bank wake").wake();
        assert_eq!(
            bank_wake.0.load(std::sync::atomic::Ordering::SeqCst),
            before + 1
        );
        let Poll::Ready(ClassicTcpMultiPoll::Expired(Some(ClassicTcpTimeout::Send(timeout)))) =
            callback.poll_multi(&mut cx, true)
        else {
            panic!("the same original callback must complete after input admission");
        };
        assert!(callback.alarm_deadline().is_none());
        drop(timeout);
        callback.finish_multi();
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
