//! The original canonical TCP driver alarm, shared across backing changes.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

/// One canonical descriptor's callback state, retained through backing changes.
/// The original Port bank remains its only alarm poller.
#[doc(hidden)]
#[derive(Default)]
pub struct ClassicTcpCallback {
    alarm: Mutex<Option<Pin<Box<tokio::time::Sleep>>>>,
}

impl ClassicTcpCallback {
    /// Prepare the original descriptor's callback owner before publication.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Set or cancel the actual driver alarm without copying its deadline.
    pub fn set_alarm(&self, alarm: Option<Pin<Box<tokio::time::Sleep>>>) {
        let old = std::mem::replace(
            &mut *self.alarm.lock().expect("TCP callback mutex poisoned"),
            alarm,
        );
        drop(old);
    }

    /// Rearm the actual alarm from the original retained multi-timer entries.
    pub fn reset_alarm(&self, deadline: Option<tokio::time::Instant>) {
        let mut alarm = self.alarm.lock().expect("TCP callback mutex poisoned");
        match (alarm.as_mut(), deadline) {
            (Some(alarm), Some(deadline)) => alarm.as_mut().reset(deadline),
            (None, Some(deadline)) => *alarm = Some(Box::pin(tokio::time::sleep_until(deadline))),
            (_, None) => *alarm = None,
        }
    }

    /// Observe whether the actual driver alarm is armed.
    #[must_use]
    pub fn alarm_deadline(&self) -> Option<tokio::time::Instant> {
        self.alarm
            .lock()
            .expect("TCP callback mutex poisoned")
            .as_ref()
            .map(|alarm| alarm.deadline())
    }

    /// Poll the sole alarm from the original operation bank.
    pub fn poll_alarm(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut alarm = self.alarm.lock().expect("TCP callback mutex poisoned");
        match alarm.as_mut() {
            Some(alarm) => alarm.as_mut().poll(cx),
            None => Poll::Pending,
        }
    }
}
