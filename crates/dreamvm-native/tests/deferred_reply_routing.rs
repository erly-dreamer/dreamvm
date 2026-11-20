//! Deferred typed-call replies reach the caller the way `gen_server:reply/2`
//! does: a service takes the reply handle, returns `NoReply`, and answers
//! later from another thread.

#![cfg(feature = "beam")]

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_native::prelude::*;
use dreamvm_native::process::ProcessSpec;

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(u64)]
struct Ask {
    value: u64,
}

/// Answers every call from a helper thread after `delay`.
struct Deferring {
    delay: Duration,
}

impl TypedGenServer for Deferring {
    type Calls = calls![Ask];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ask> for Deferring {
    fn handle_call(
        &mut self,
        request: Ask,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        let reply_to = context.take_reply_to().expect("a call has a reply handle");
        let node = context.node().clone();
        let delay = self.delay;
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            node.reply(reply_to, request.value).ok();
        });
        TypedCallReply::NoReply
    }
}

#[test]
fn async_task_call_receives_a_deferred_reply_from_another_thread() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start VM");
    let node = vm.node();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(|| Deferring {
            delay: Duration::ZERO,
        }))
        .expect("spawn deferring service");
    let target = service.pid().clone();
    let (done, answered) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::async_task(move |ctx| async move {
        let reply = ctx.call(target, Ask { value: 42 }, TIMEOUT).await;
        done.send(reply.map_err(|error| error.to_string())).ok();
        Ok(())
    }))
    .expect("spawn caller");
    let reply = answered
        .recv_timeout(TIMEOUT * 2)
        .expect("the caller finishes");
    assert_eq!(reply, Ok(42));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn blocking_call_receives_a_deferred_reply_from_another_thread() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start VM");
    let service = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| Deferring {
            delay: Duration::ZERO,
        }))
        .expect("spawn deferring service");
    assert_eq!(
        service
            .call_blocking(Ask { value: 7 }, TIMEOUT)
            .expect("reply"),
        7
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
