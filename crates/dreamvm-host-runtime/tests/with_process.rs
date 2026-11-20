//! `Node::with_process` lends a real process to a body polled on the caller's
//! executor, and ends it as OTP would end the process the body stands for.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;

use dreamvm_host_runtime::{AsyncCtx, Delivery, DownObject, ProcessScopeError, Vm, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Pid;

const TIMEOUT: Duration = Duration::from_secs(5);

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

/// Polls `inner` from the watcher's task until `done` holds.
async fn drive_until(inner: &mut Pin<Box<impl Future>>, done: impl Fn() -> bool) {
    std::future::poll_fn(|cx| {
        if inner.as_mut().poll(cx).is_ready() {
            panic!("the inner body was not expected to finish");
        }
        if done() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// The reason atom of the next `DOWN` for `pid`.
async fn down_reason(watcher: &mut AsyncCtx, pid: &Pid) -> String {
    match watcher.recv_timeout::<OwnedTerm>(TIMEOUT).await {
        Ok(Delivery::Down {
            object: DownObject::Pid(down),
            reason,
            ..
        }) if &down == pid => reason.as_atom().expect("atom reason").as_str().to_owned(),
        other => panic!("expected DOWN for {pid:?}, got {other:?}"),
    }
}

#[test]
fn dropping_the_body_kills_the_process() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let pid = RefCell::new(None::<Pid>);
    let received = Rc::new(Cell::new(false));
    runtime().block_on(async {
        node.clone()
            .with_process(async |watcher| {
                let mut inner = Box::pin(node.with_process(async |ctx| {
                    *pid.borrow_mut() = Some(ctx.self_pid());
                    let _ = ctx.recv::<i64>().await;
                    received.set(true);
                    let _ = ctx.recv::<i64>().await;
                }));
                drive_until(&mut inner, || pid.borrow().is_some()).await;
                let target = pid.borrow().clone().expect("inner pid");
                watcher.monitor(&target).expect("monitor inner");
                // The monitor reaches the inner process before this message does.
                watcher.send(&target, 1_i64).await.expect("send");
                drive_until(&mut inner, || received.get()).await;
                drop(inner);
                assert_eq!(down_reason(watcher, &target).await, "killed");
            })
            .await
            .expect("watcher body returns");
    });
    let _ = vm.stop_blocking();
}

#[test]
fn an_exit_signal_closes_the_body() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let pid = RefCell::new(None::<Pid>);
    runtime().block_on(async {
        node.clone()
            .with_process(async |watcher| {
                let mut inner = Box::pin(node.with_process(async |ctx| {
                    *pid.borrow_mut() = Some(ctx.self_pid());
                    let _ = ctx.recv::<i64>().await;
                }));
                drive_until(&mut inner, || pid.borrow().is_some()).await;
                let target = pid.borrow().clone().expect("inner pid");
                watcher.monitor(&target).expect("monitor inner");
                watcher.exit(&target, "shutdown").expect("exit signal");
                assert!(matches!(inner.await, Err(ProcessScopeError::Closed)));
                assert_eq!(down_reason(watcher, &target).await, "shutdown");
            })
            .await
            .expect("watcher body returns");
    });
    let _ = vm.stop_blocking();
}

#[test]
fn a_returning_body_exits_normal_and_a_panicking_one_is_killed() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    for panics in [false, true] {
        let pid = RefCell::new(None::<Pid>);
        runtime().block_on(async {
            node.clone()
                .with_process(async |watcher| {
                    let mut inner = Box::pin(node.with_process(async |ctx| {
                        *pid.borrow_mut() = Some(ctx.self_pid());
                        let _ = ctx.recv::<i64>().await;
                        ctx.pdict_put::<_, OwnedTerm>("answer", &42_i64)
                            .await
                            .expect("put");
                        assert!(!panics, "body failed");
                        ctx.pdict_get::<i64>("answer").await.expect("get")
                    }));
                    drive_until(&mut inner, || pid.borrow().is_some()).await;
                    let target = pid.borrow().clone().expect("inner pid");
                    watcher.monitor(&target).expect("monitor inner");
                    watcher.send(&target, 1_i64).await.expect("send");
                    match (panics, inner.await) {
                        (false, Ok(answer)) => assert_eq!(answer, Some(42)),
                        (true, Err(ProcessScopeError::Panicked(message))) => {
                            assert!(message.contains("body failed"), "{message}");
                        }
                        (_, other) => panic!("unexpected outcome {other:?}"),
                    }
                    let expected = if panics { "killed" } else { "normal" };
                    assert_eq!(down_reason(watcher, &target).await, expected);
                })
                .await
                .expect("watcher body returns");
        });
    }
    let _ = vm.stop_blocking();
}
