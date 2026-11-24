#![forbid(unsafe_code)]

//! Runtime-agnostic one-shot channel supporting both synchronous `blocking_recv` and `Future` `.await`
//! without requiring a Tokio dependency.

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll, Waker};
use std::sync::{Arc, Condvar, Mutex};

struct Inner<T> {
    state: Mutex<State<T>>,
    cv: Condvar,
}

struct State<T> {
    value: Option<T>,
    sender_dropped: bool,
    receiver_dropped: bool,
    waker: Option<Waker>,
}

pub(crate) struct OneshotSender<T> {
    inner: Arc<Inner<T>>,
    sent: bool,
}

pub(crate) struct OneshotReceiver<T> {
    inner: Arc<Inner<T>>,
    done: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecvClosed;

pub(crate) fn channel<T>() -> (OneshotSender<T>, OneshotReceiver<T>) {
    let inner = Arc::new(Inner {
        state: Mutex::new(State {
            value: None,
            sender_dropped: false,
            receiver_dropped: false,
            waker: None,
        }),
        cv: Condvar::new(),
    });
    (
        OneshotSender {
            inner: Arc::clone(&inner),
            sent: false,
        },
        OneshotReceiver { inner, done: false },
    )
}

impl<T> OneshotSender<T> {
    pub(crate) fn send(mut self, value: T) -> Result<(), T> {
        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        self.sent = true;
        if guard.receiver_dropped {
            return Err(value);
        }
        guard.value = Some(value);
        let waker = guard.waker.take();
        drop(guard);
        self.inner.cv.notify_all();
        if let Some(w) = waker {
            w.wake();
        }
        Ok(())
    }
}

impl<T> Drop for OneshotSender<T> {
    fn drop(&mut self) {
        if self.sent {
            return;
        }
        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.sender_dropped = true;
        let waker = guard.waker.take();
        drop(guard);
        self.inner.cv.notify_all();
        if let Some(w) = waker {
            w.wake();
        }
    }
}

impl<T> OneshotReceiver<T> {
    pub(crate) fn blocking_recv(mut self) -> Result<T, RecvClosed> {
        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(val) = guard.value.take() {
                self.done = true;
                return Ok(val);
            }
            if guard.sender_dropped {
                self.done = true;
                return Err(RecvClosed);
            }
            guard = self.inner.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl<T> Future for OneshotReceiver<T> {
    type Output = Result<T, RecvClosed>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(val) = guard.value.take() {
            drop(guard);
            self.done = true;
            return Poll::Ready(Ok(val));
        }
        if guard.sender_dropped {
            drop(guard);
            self.done = true;
            return Poll::Ready(Err(RecvClosed));
        }
        if !guard
            .waker
            .as_ref()
            .is_some_and(|w| w.will_wake(cx.waker()))
        {
            guard.waker = Some(cx.waker().clone());
        }
        Poll::Pending
    }
}

impl<T> Drop for OneshotReceiver<T> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.receiver_dropped = true;
    }
}

/// Runs `f` off the calling async task: on Tokio's `spawn_blocking` pool when
/// `feature = "tokio"` is enabled, or on a short-lived OS thread otherwise.
pub(crate) async fn spawn_blocking_async<R: Send + 'static>(
    f: impl FnOnce() -> R + Send + 'static,
) -> Result<R, RecvClosed> {
    #[cfg(feature = "tokio")]
    {
        tokio::task::spawn_blocking(f).await.map_err(|_| RecvClosed)
    }
    #[cfg(not(feature = "tokio"))]
    {
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("dream-blocking".to_owned())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
                if let Ok(val) = res {
                    let _ = tx.send(val);
                }
            });
        if spawned.is_err() {
            return Err(RecvClosed);
        }
        rx.await
    }
}
