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
    on_cancel: Option<Box<dyn FnOnce() + Send>>,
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

#[derive(Debug)]
pub(crate) enum SpawnBlockingError {
    #[cfg_attr(feature = "tokio", allow(dead_code))]
    SpawnFailed(std::io::Error),
    Panicked,
}

impl std::fmt::Display for SpawnBlockingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SpawnFailed(io) => write!(f, "blocking worker thread failed to start: {io}"),
            Self::Panicked => f.write_str("blocking worker panicked before publishing a result"),
        }
    }
}

pub(crate) fn channel<T>() -> (OneshotSender<T>, OneshotReceiver<T>) {
    channel_with_cancel(None)
}

fn channel_with_cancel<T>(
    on_cancel: Option<Box<dyn FnOnce() + Send>>,
) -> (OneshotSender<T>, OneshotReceiver<T>) {
    let inner = Arc::new(Inner {
        state: Mutex::new(State {
            value: None,
            sender_dropped: false,
            receiver_dropped: false,
            waker: None,
            on_cancel,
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

    /// [`Self::blocking_recv`] that gives up at `deadline`, returning `Ok(None)`.
    /// A value still queued once the deadline has passed is not taken.
    pub(crate) fn recv_until(
        mut self,
        deadline: std::time::Instant,
    ) -> Result<Option<T>, RecvClosed> {
        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            if let Some(val) = guard.value.take() {
                self.done = true;
                return Ok(Some(val));
            }
            if guard.sender_dropped {
                self.done = true;
                return Err(RecvClosed);
            }
            guard = self
                .inner
                .cv
                .wait_timeout(guard, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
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
        // The task that polled this receiver is gone: release its waker too,
        // so the sender neither keeps it alive nor wakes it.
        let (on_cancel, waker) = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.receiver_dropped = true;
            (guard.on_cancel.take(), guard.waker.take())
        };
        drop(waker);
        if let Some(cb) = on_cancel {
            cb();
        }
    }
}

/// Runs `f` off the calling async task: on Tokio's `spawn_blocking` pool when
/// `feature = "tokio"` is enabled, or on a short-lived OS thread otherwise.
pub(crate) async fn spawn_blocking_async<R: Send + 'static>(
    f: impl FnOnce() -> R + Send + 'static,
) -> Result<R, SpawnBlockingError> {
    #[cfg(feature = "tokio")]
    {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|_| SpawnBlockingError::Panicked)
    }
    #[cfg(not(feature = "tokio"))]
    {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("dream-blocking".to_owned())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
                if let Ok(val) = res {
                    let _ = tx.send(val);
                }
            })
            .map_err(SpawnBlockingError::SpawnFailed)?;
        rx.await.map_err(|_| SpawnBlockingError::Panicked)
    }
}

/// Starts `f` on a short-lived OS thread now, rather than when the result is
/// first awaited, so several such jobs run while the caller awaits each in
/// turn. Returns `Err(SpawnBlockingError::SpawnFailed)` if no OS thread can be
/// started; the receiver reports a closed channel if `f` panics.
#[cfg(not(feature = "tokio"))]
pub(crate) fn spawn_blocking_started<R: Send + 'static>(
    f: impl FnOnce() -> R + Send + 'static,
) -> Result<OneshotReceiver<R>, SpawnBlockingError> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("dream-blocking".to_owned())
        .spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            if let Ok(val) = res {
                let _ = tx.send(val);
            }
        })
        .map_err(SpawnBlockingError::SpawnFailed)?;
    Ok(rx)
}

/// Runs `f` on the blocking worker pool and calls `on_cancel` if the waiting
/// future is dropped. A worker that finishes later drops its result.
pub(crate) async fn spawn_blocking_cancellable<R: Send + 'static>(
    on_cancel: impl FnOnce() + Send + 'static,
    f: impl FnOnce() -> R + Send + 'static,
) -> Result<R, SpawnBlockingError> {
    let (tx, rx) = channel_with_cancel(Some(Box::new(on_cancel)));
    let work = move || {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        if let Ok(val) = res {
            let _ = tx.send(val);
        }
    };
    #[cfg(feature = "tokio")]
    drop(tokio::task::spawn_blocking(work));
    #[cfg(not(feature = "tokio"))]
    std::thread::Builder::new()
        .name("dream-blocking".to_owned())
        .spawn(work)
        .map_err(SpawnBlockingError::SpawnFailed)?;
    rx.await.map_err(|_| SpawnBlockingError::Panicked)
}

#[cfg(test)]
mod tests {
    use core::future::Future;
    use core::pin::pin;
    use core::task::{Context, Poll, Waker};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

    #[cfg(feature = "tokio")]
    #[tokio::test]
    async fn cancellation_releases_a_worker_result_that_arrives_after_drop() {
        use std::time::Duration;

        struct LateReply(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for LateReply {
            fn drop(&mut self) {
                let _ = self.0.take().expect("one reply").send(());
            }
        }

        let (entered_tx, entered) = tokio::sync::oneshot::channel();
        let (cancelled_tx, cancelled) = tokio::sync::oneshot::channel();
        let (released_tx, released) = std::sync::mpsc::channel();
        let (disposed_tx, disposed) = tokio::sync::oneshot::channel();
        let timeout = Duration::from_secs(3);
        let mut future = Box::pin(super::spawn_blocking_cancellable(
            move || {
                let _ = cancelled_tx.send(());
            },
            move || {
                entered_tx.send(()).expect("worker started");
                released
                    .recv_timeout(timeout)
                    .expect("driver released the worker after dropping the future");
                LateReply(Some(disposed_tx))
            },
        ));
        tokio::select! {
            result = tokio::time::timeout(timeout, entered) => result.unwrap().unwrap(),
            _ = &mut future => panic!("work waits to be released"),
        }
        drop(future);
        cancelled.await.expect("drop called the cancellation hook");
        released_tx.send(()).expect("worker still waiting");
        tokio::time::timeout(timeout, disposed)
            .await
            .unwrap()
            .expect("late reply disposed");
    }

    struct CountingWaker(AtomicUsize);

    impl Wake for CountingWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_dropped_receiver_releases_its_waker() {
        let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&counter));
        let (tx, rx) = super::channel::<u8>();
        {
            let mut rx = pin!(rx);
            let mut cx = Context::from_waker(&waker);
            assert!(rx.as_mut().poll(&mut cx).is_pending());
        }
        // Only the test's own waker and the counter remain.
        assert_eq!(Arc::strong_count(&counter), 2);
        drop(tx);
        assert_eq!(
            counter.0.load(Ordering::SeqCst),
            0,
            "no wake for a gone receiver"
        );
    }

    #[test]
    fn a_send_wakes_a_pending_receiver() {
        let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&counter));
        let (tx, rx) = super::channel::<u8>();
        let mut rx = pin!(rx);
        let mut cx = Context::from_waker(&waker);
        assert!(rx.as_mut().poll(&mut cx).is_pending());
        tx.send(7).expect("receiver is alive");
        assert_eq!(counter.0.load(Ordering::SeqCst), 1);
        assert_eq!(rx.as_mut().poll(&mut cx), Poll::Ready(Ok(7)));
    }
}
