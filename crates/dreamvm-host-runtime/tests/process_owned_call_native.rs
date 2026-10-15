//! Borrowed typed-call admission without a BEAM engine.
#![cfg(not(feature = "beam"))]

use dreamvm_host_runtime::{
    CallError, HandleCall, NoMessage, ProcessSpec, ServiceContext, ServiceSpec, TypedCallReply,
    TypedGenServer, Vm, VmConfig,
};
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{Decode, Encode};
use std::{
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(5);
struct Borrowed<'a> {
    values: &'a Vec<u64>,
    local: Rc<()>,
    drops: Arc<AtomicUsize>,
}
impl Encode for Borrowed<'_> {
    fn encode_selected<'build>(
        &self,
        _: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        panic!("native-only call admission must not encode its source")
    }
}
impl Request for Borrowed<'_> {
    type Reply = u64;
}
impl Drop for Borrowed<'_> {
    fn drop(&mut self) {
        assert_eq!(self.values, &[20, 22]);
        assert_eq!(Rc::strong_count(&self.local), 1);
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct Value;
impl Request for Value {
    type Reply = u64;
}
struct NativeState;
impl TypedGenServer for NativeState {
    type Calls = Value;
    type Cast = NoMessage;
    type Info = NoMessage;
}
impl HandleCall<Value> for NativeState {
    fn handle_call(&mut self, _: Value, _: &mut ServiceContext<'_>) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(42)
    }
}
fn unavailable(result: Result<u64, CallError>) {
    assert!(
        matches!(
            result,
            Err(CallError::Apply(
                dreamvm_host_runtime::ProcessApplyError::Unavailable
            ))
        ),
        "exact native-only admission: {result:?}"
    );
}
#[test]
fn native_thread_and_init_calls_retire_borrowed_sources_without_encoding() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let (done, completed) = std::sync::mpsc::channel();
    let worker = vm
        .node()
        .spawn_process_blocking(ProcessSpec::thread({
            let drops = drops.clone();
            move |mut context| {
                let thread = std::thread::current().id();
                let values = vec![20, 22];
                unavailable(context.call(
                    context.self_pid(),
                    Borrowed {
                        values: &values,
                        local: Rc::new(()),
                        drops,
                    },
                    TIMEOUT,
                ));
                context.send(context.self_pid(), 7_u64).unwrap();
                assert!(matches!(context.recv::<u64>(), Some(Delivery::Info(7))));
                assert_eq!(thread, std::thread::current().id());
                done.send(context.self_pid()).unwrap();
                Ok(())
            }
        }))
        .unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *worker.pid());
    let service = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed_async({
            let drops = drops.clone();
            move |context| {
                let values = vec![20, 22];
                let call = context.call(
                    context.self_pid().clone(),
                    Borrowed {
                        values: &values,
                        local: Rc::new(()),
                        drops: drops.clone(),
                    },
                    TIMEOUT,
                );
                drop(values);
                Box::pin(async move {
                    unavailable(call.await);
                    NativeState
                })
            }
        }))
        .unwrap();
    assert_eq!(service.call_blocking(Value, TIMEOUT).unwrap(), 42);
    assert_eq!(drops.load(Ordering::SeqCst), 2);
    assert_eq!(
        vm.stop_blocking(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
}
