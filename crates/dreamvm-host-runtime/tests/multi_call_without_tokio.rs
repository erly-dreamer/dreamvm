//! Without Tokio, `Node::multi_call` still calls every destination at once.

#![cfg(all(feature = "beam-core", not(feature = "tokio")))]

use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{Delivery, NodeDest, ProcessSpec, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{BeamEncode, CoreEncodeError, OwnedTerm, TermSink};
use erly_symbols::Atom;

struct Ping;

impl BeamEncode for Ping {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("ping").encode_beam(sink)
    }
}

impl Request for Ping {
    type Reply = Atom;
}

/// Answers each call `pong` after `delay`.
fn slow_responder(delay: Duration) -> ProcessSpec<dreamvm_host_runtime::home::AsyncTask> {
    ProcessSpec::async_task(move |mut ctx| async move {
        ctx.ready();
        while let Some(delivery) = ctx.recv::<OwnedTerm>().await {
            if let Delivery::Call { from, .. } = delivery {
                ctx.sleep(delay).await;
                let _ = ctx.reply(from, atom("pong"));
            }
        }
        Ok(())
    })
}

#[test]
fn multi_call_without_tokio_calls_every_destination_at_once() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let responders: Vec<_> = (0..2)
        .map(|_| {
            node.spawn_process_blocking(slow_responder(Duration::from_millis(300)))
                .expect("responder starts")
        })
        .collect();
    // Called one after another, the second reply would come at 600 ms.
    let outcomes = futures_lite_block_on(node.multi_call(
        responders.iter().cloned().map(NodeDest::process),
        Ping,
        Duration::from_millis(500),
    ));
    for outcome in outcomes {
        let (_destination, result) = outcome.into_parts();
        assert_eq!(result.expect("each destination answers"), atom("pong"));
    }
    drop(responders);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Drives `fut` to completion on this thread.
fn futures_lite_block_on<F: std::future::Future>(fut: F) -> F::Output {
    struct ThreadWaker(std::thread::Thread);
    impl std::task::Wake for ThreadWaker {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::task::Waker::from(std::sync::Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = std::task::Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        if let std::task::Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
        std::thread::park();
    }
}
