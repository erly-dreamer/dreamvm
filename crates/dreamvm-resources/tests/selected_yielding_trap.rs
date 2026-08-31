//! Real-thread lifecycle evidence for yielding-to-trap admission.

#![cfg(feature = "term-heap-kernel-migration")]

use std::sync::mpsc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use dreamvm_error::{ResumeRecipe, TrapCompletion};
use dreamvm_resources::async_bif;
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;

fn test_pid() -> dreamvm_term::Pid {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
    dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
}

fn return_ok() -> Box<dyn ResumeRecipe + Send> {
    dreamvm_error::resume::return_build(|builder| {
        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
        builder.select_result(ok)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admitted_worker_returns_one_destination_recipe() {
    async_bif::set_current_pid(test_pid());
    let mut future =
        trap_blocking_resume_future_with(|_cancel| 42_u32, |_value| return_ok(), return_ok)
            .expect("yielding worker is admitted");
    async_bif::clear_current_pid();

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let waker = std::task::Waker::noop();
        let mut context = Context::from_waker(waker);
        match future.as_mut().poll(&mut context) {
            Poll::Ready(TrapCompletion::Resume(_)) => break,
            Poll::Pending if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Poll::Pending => panic!("yielding worker did not publish its recipe"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_future_cancels_worker_without_materializing_a_term() {
    let (started_tx, started_rx) = mpsc::channel();
    let (cancelled_tx, cancelled_rx) = mpsc::channel();
    async_bif::set_current_pid(test_pid());
    let future = trap_blocking_resume_future_with(
        move |cancel| {
            started_tx.send(()).expect("announce start");
            while !cancel.is_cancelled() {
                std::thread::yield_now();
            }
            cancelled_tx.send(()).expect("announce cancellation");
        },
        |()| return_ok(),
        return_ok,
    )
    .expect("yielding worker is admitted");
    async_bif::clear_current_pid();

    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker starts");
    drop(future);
    cancelled_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("future drop reaches worker cancellation");
}
