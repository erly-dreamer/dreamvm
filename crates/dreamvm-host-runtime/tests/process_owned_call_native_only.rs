//! Process-owned service calls refuse without BEAM execution and keep the home live.
#![cfg(not(feature = "beam"))]

use dreamvm_host_runtime::{CallError, ProcessApplyError, ProcessSpec, SchedulerRuntime};
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{Decode, Encode};
use erly_symbols::Atom;
use std::time::Duration;

#[derive(Decode, Encode)]
#[term(tuple)]
struct Query;
impl Request for Query {
    type Reply = u64;
}
fn destination() -> Atom {
    Atom::from_utf8(b"unavailable_service").unwrap()
}
const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn async_call_refusal_preserves_the_native_only_process() {
    let runtime = SchedulerRuntime::spawn(dreamvm_sched::Scheduler::new()).unwrap();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            assert!(matches!(
                context.call(destination(), Query, TIMEOUT).await,
                Err(CallError::Apply(ProcessApplyError::Unavailable))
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
fn thread_call_refusal_preserves_the_native_only_process() {
    let runtime = SchedulerRuntime::spawn(dreamvm_sched::Scheduler::new()).unwrap();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
            assert!(matches!(
                context.call(destination(), Query, TIMEOUT),
                Err(CallError::Apply(ProcessApplyError::Unavailable))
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
