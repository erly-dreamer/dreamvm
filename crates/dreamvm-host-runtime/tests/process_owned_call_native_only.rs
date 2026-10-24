//! Registry-backed process calls report unavailable without BEAM and keep the home live.
#![cfg(not(feature = "beam"))]

use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime};
use dreamvm_messaging::{Delivery, Dest, ProcessCallError, Request};
use dreamvm_nif::{Decode, Encode};
use erly_symbols::Atom;
use std::time::Duration;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).unwrap()
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct Query;
impl Request for Query {
    type Reply = u64;
}
fn destination() -> Dest {
    Dest::global(atom("unavailable_service"))
        .unwrap_or_else(|_| panic!("global destination encodes"))
}
const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn async_registry_request_refusal_preserves_the_native_only_process() {
    let runtime = SchedulerRuntime::spawn(dreamvm_sched::Scheduler::new()).unwrap();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            assert!(matches!(
                context.call(destination(), Query, TIMEOUT).await,
                Err(ProcessCallError::Unavailable)
            ));
            let pid = context.self_pid();
            context.send(pid.clone(), 42_u64).unwrap();
            assert!(matches!(
                context.recv::<u64>().await,
                Some(Delivery::Info(42))
            ));
            done.send(pid).unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[test]
fn thread_registry_request_refusal_preserves_the_native_only_process() {
    let runtime = SchedulerRuntime::spawn(dreamvm_sched::Scheduler::new()).unwrap();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
            assert!(matches!(
                context.call(destination(), Query, TIMEOUT),
                Err(ProcessCallError::Unavailable)
            ));
            let pid = context.self_pid();
            context.send(pid.clone(), 43_u64).unwrap();
            assert!(matches!(context.recv::<u64>(), Some(Delivery::Info(43))));
            done.send(pid).unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[test]
fn native_only_direct_pid_requests_work_for_async_and_thread_homes() {
    let runtime = SchedulerRuntime::spawn(dreamvm_sched::Scheduler::new()).unwrap();
    let target = runtime
        .node()
        .spawn_service_blocking(
            dreamvm_host_runtime::ServiceSpec::typed(|| {
                struct Replies;
                impl dreamvm_host_runtime::TypedGenServer for Replies {
                    type Calls = Query;
                    type Cast = dreamvm_host_runtime::NoMessage;
                    type Info = dreamvm_host_runtime::NoMessage;
                }
                impl dreamvm_host_runtime::HandleCall<Query> for Replies {
                    fn handle_call(
                        &mut self,
                        _: Query,
                        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
                    ) -> dreamvm_host_runtime::TypedCallReply<u64, Self> {
                        dreamvm_host_runtime::TypedCallReply::Reply(44)
                    }
                }
                Replies
            })
            .registered(atom("native_only_request_target")),
        )
        .unwrap();
    let target_pid = target.pid().clone();
    let (async_done, async_completed) = std::sync::mpsc::channel();
    let async_process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            assert_eq!(context.call(target_pid, Query, TIMEOUT).await.unwrap(), 44);
            assert_eq!(
                context
                    .call(atom("native_only_request_target"), Query, TIMEOUT)
                    .await
                    .unwrap(),
                44
            );
            let pid = context.self_pid();
            context.send(pid.clone(), 51_u64).unwrap();
            assert!(matches!(
                context.recv::<u64>().await,
                Some(Delivery::Info(51))
            ));
            async_done.send(pid).unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(
        async_completed.recv_timeout(TIMEOUT).unwrap(),
        *async_process.pid()
    );

    let target_pid = target.pid().clone();
    let (thread_done, thread_completed) = std::sync::mpsc::channel();
    let thread_process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
            let thread = std::thread::current().id();
            assert_eq!(context.call(target_pid, Query, TIMEOUT).unwrap(), 44);
            assert_eq!(
                context
                    .call(atom("native_only_request_target"), Query, TIMEOUT)
                    .unwrap(),
                44
            );
            let pid = context.self_pid();
            context.send(pid.clone(), 52_u64).unwrap();
            assert!(matches!(context.recv::<u64>(), Some(Delivery::Info(52))));
            assert_eq!(thread, std::thread::current().id());
            thread_done.send(pid).unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(
        thread_completed.recv_timeout(TIMEOUT).unwrap(),
        *thread_process.pid()
    );
}

struct NoReplyService;
impl dreamvm_host_runtime::TypedGenServer for NoReplyService {
    type Calls = Query;
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;
}
impl dreamvm_host_runtime::HandleCall<Query> for NoReplyService {
    fn handle_call(
        &mut self,
        _: Query,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedCallReply<u64, Self> {
        dreamvm_host_runtime::TypedCallReply::defer(std::future::pending::<u64>())
    }
}

#[test]
fn native_only_fiber_call_and_multicall_timeouts_preserve_the_caller() {
    let runtime = SchedulerRuntime::spawn(dreamvm_sched::Scheduler::new()).unwrap();
    let target = runtime
        .node()
        .spawn_service_blocking(dreamvm_host_runtime::ServiceSpec::typed(|| NoReplyService))
        .unwrap();
    let target_pid = target.pid().clone();
    let (completed, completed_rx) = std::sync::mpsc::sync_channel(1);
    let _process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            assert!(matches!(
                fiber.call(target_pid.clone(), Query, Duration::from_millis(50)),
                Err(ProcessCallError::Timeout)
            ));
            let destinations = [target_pid.clone(), target_pid.clone()];
            let outcomes = fiber.multi_call(&destinations, Query, Duration::from_millis(50));
            assert_eq!(outcomes.len(), 2);
            assert!(outcomes.iter().all(|outcome| {
                outcome.destination() == &target_pid
                    && matches!(outcome.result(), Err(ProcessCallError::Timeout))
            }));
            let self_pid = fiber.self_pid();
            fiber.send(self_pid, 91_u64).unwrap();
            assert!(matches!(fiber.recv::<u64>(), Delivery::Info(91)));
            completed
                .send(())
                .expect("test observes Fiber request completion");
            Ok(())
        }))
        .unwrap();
    completed_rx
        .recv_timeout(TIMEOUT)
        .expect("Fiber settles single and grouped timeout requests");
}
