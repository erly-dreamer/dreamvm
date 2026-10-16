//! Wake conservation for the trace lifecycle control.
use super::*;
use std::sync::Barrier;

#[test]
fn concurrent_restore_flush_conserves_enabled_waiters() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let control = Arc::new(TraceLifecycleControl::new(1));
    let start = Barrier::new(2);
    let restored = Barrier::new(2);
    let mut all_woken = true;
    std::thread::scope(|scope| {
        let producer = Arc::clone(&control);
        let start = &start;
        let restored = &restored;
        scope.spawn(move || {
            for _ in 0..2000 {
                let publication = producer.try_admit().unwrap();
                start.wait();
                drop(publication);
                producer.flush_wake_after_restore();
                restored.wait();
            }
        });
        for _ in 0..2000 {
            let mut notified = std::pin::pin!(control.wake().notified());
            notified.as_mut().enable();
            start.wait();
            // Race an ordinary empty slot's epilogue with the actual producer
            // retirement. Either flush may consume the conserved wake debt.
            control.flush_wake_after_restore();
            restored.wait();
            let mut context = Context::from_waker(Waker::noop());
            all_woken &= matches!(notified.as_mut().poll(&mut context), Poll::Ready(()));
        }
    });
    assert!(
        all_woken,
        "every enabled waiter observes restored publication progress"
    );
    assert!(!control.wake_pending.load(Ordering::Acquire));
}
