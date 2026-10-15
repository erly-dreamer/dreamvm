//! Native services report BEAM availability through their call continuation.
#![cfg(not(feature = "beam"))]

use dreamvm_host_runtime::{
    HandleCall, NoMessage, ProcessApplyError, SchedulerRuntime, ServiceContext, ServiceSpec,
    TypedCallReply, TypedGenServer,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use dreamvm_term::Pid;
use erly_symbols::Atom;
use std::time::Duration;

#[derive(Decode, Encode)]
#[term(tuple)]
struct Apply;
impl Request for Apply {
    type Reply = Pid;
}
struct NativeService;
impl HandleCall<Apply> for NativeService {
    fn handle_call(&mut self, _: Apply, _: &mut ServiceContext<'_>) -> TypedCallReply<Pid, Self> {
        TypedCallReply::apply(
            Atom::known("no_beam"),
            Atom::known("target"),
            vec![],
            |_, result, context| {
                assert!(matches!(result, Err(ProcessApplyError::Unavailable)));
                assert_eq!(context.resource_owner().pid(), *context.self_pid());
                TypedCallReply::Reply(context.self_pid().clone())
            },
        )
    }
}
impl TypedGenServer for NativeService {
    type Calls = Apply;
    type Cast = NoMessage;
    type Info = NoMessage;
}
#[test]
fn native_only_service_keeps_its_pid_after_unavailable_beam_apply() {
    let scheduler = dreamvm_sched::Scheduler::new();
    let runtime = SchedulerRuntime::spawn(scheduler).unwrap();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| NativeService))
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            service
                .call_blocking(Apply, Duration::from_secs(5))
                .unwrap(),
            *service.pid()
        );
    }
}

#[test]
fn native_only_initializer_can_receive_without_publishing_early_ready() {
    let runtime = SchedulerRuntime::spawn(dreamvm_sched::Scheduler::new()).unwrap();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed_async(|context| {
            Box::pin(async move {
                assert_eq!(context.resource_owner().pid(), *context.self_pid());
                assert!(matches!(
                    context
                        .apply(Atom::known("no_beam"), Atom::known("target"), vec![])
                        .await,
                    Err(ProcessApplyError::Unavailable)
                ));
                context.send_self(73_u64).unwrap();
                let dreamvm_messaging::Delivery::Info(value) = context.recv::<u64>().await.unwrap()
                else {
                    panic!("original initializing mailbox info");
                };
                assert_eq!(value, 73);
                NativeService
            })
        }))
        .unwrap();
    assert_eq!(
        service
            .call_blocking(Apply, Duration::from_secs(5))
            .unwrap(),
        *service.pid()
    );
}
