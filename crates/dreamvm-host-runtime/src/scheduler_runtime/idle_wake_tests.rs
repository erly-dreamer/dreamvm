use crate::ServiceContext as SvcCtx;

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{Decode, Encode};
#[cfg(not(feature = "beam"))]
use dreamvm_sched::Scheduler;
use erly_symbols::Atom;

use super::SchedulerRuntime;
use crate::{
    HandleCall, NoMessage, ProcessSpec, TypedCallReply, TypedGenServer, spawn_typed_gen_server,
};

#[cfg(feature = "beam")]
const NODE_PREFIX: &str = "idle-wake";

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Ping;

struct DelayedReply {
    entered: std::sync::mpsc::SyncSender<()>,
    release: Arc<(Mutex<bool>, Condvar)>,
}

impl TypedGenServer for DelayedReply {
    type Calls = Ping;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ping> for DelayedReply {
    fn handle_call(&mut self, _request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<i64> {
        self.entered.send(()).expect("test observes callback entry");
        let (released, ready) = &*self.release;
        let mut released = released.lock().expect("release mutex poisoned");
        while !*released {
            released = ready.wait(released).expect("release mutex poisoned");
        }
        TypedCallReply::Reply(42)
    }
}

#[test]
fn typed_gen_server_reply_wakes_an_idle_scheduler() {
    const LOST_WAKE_BACKSTOP: Duration = Duration::from_secs(5);
    const WAKE_DEADLINE: Duration = Duration::from_millis(250);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds");
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    #[cfg(feature = "beam")]
    let scheduler =
        super::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE_PREFIX));
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new();

    let (park_tx, park_rx) = std::sync::mpsc::channel();
    let service_release = Arc::clone(&release);
    let vm = SchedulerRuntime::try_spawn_inner_with_idle_park(
        vec![scheduler],
        runtime.handle().clone(),
        None,
        crate::process_tier::DEFAULT_THREAD_CEILING,
        LOST_WAKE_BACKSTOP.as_millis() as u64,
        Some(park_tx),
        move |scheduler, handle| {
            spawn_typed_gen_server(
                scheduler,
                atom("delayed_reply"),
                DelayedReply {
                    entered: entered_tx,
                    release: service_release,
                },
                handle,
            )
            .expect("spawn delayed service");

            Ok::<_, std::convert::Infallible>(None)
        },
    )
    .expect("delayed service boots on its scheduler thread");
    park_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("scheduler reaches its initial idle park");

    let handle = vm.node().clone();
    let mut call = runtime.spawn(async move {
        handle
            .call(atom("delayed_reply"), Ping, Duration::from_secs(10))
            .await
    });
    let entered = entered_rx.recv_timeout(Duration::from_secs(1));
    if let Err(error) = &entered {
        if call.is_finished() {
            eprintln!(
                "IDLE_TYPED_CALL_ENTRY_FAILURE wait={error:?} original_task={:?}",
                runtime.block_on(&mut call),
            );
        } else {
            eprintln!("IDLE_TYPED_CALL_ENTRY_FAILURE wait={error:?} original_task=pending");
        }
    }
    entered.expect("service receives the call");
    park_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("scheduler parks while the callback is blocked");

    {
        let (released, ready) = &*release;
        *released.lock().expect("release mutex poisoned") = true;
        ready.notify_one();
    }

    let result = runtime
        .block_on(async { tokio::time::timeout(WAKE_DEADLINE, &mut call).await })
        .expect("the host reply must wake the scheduler before its idle backstop")
        .expect("call task completes")
        .expect("typed call succeeds");
    assert_eq!(result, 42);

    drop(vm);
    drop(runtime);
}

#[test]
fn fiber_reply_continuation_does_not_wait_for_the_idle_backstop() {
    const IDLE_BACKSTOP: Duration = Duration::from_millis(500);
    const CALL_DEADLINE: Duration = Duration::from_millis(250);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds");
    #[cfg(feature = "beam")]
    let scheduler =
        super::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE_PREFIX));
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new();
    let (park_tx, park_rx) = std::sync::mpsc::channel();
    let vm = SchedulerRuntime::spawn_inner_with_idle_park(
        scheduler,
        runtime.handle().clone(),
        None,
        crate::process_tier::DEFAULT_THREAD_CEILING,
        IDLE_BACKSTOP.as_millis() as u64,
        Some(park_tx),
    );
    park_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("scheduler reaches its initial idle park");

    let service = vm
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(|fiber| {
            loop {
                if let Delivery::Call { from, .. } = fiber.recv::<Ping>() {
                    fiber.reply(from, 42_i64).expect("fiber reply routes");
                }
            }
        }))
        .expect("fiber starts");
    park_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("fiber reaches its receive park");

    let mut call = runtime.spawn(async move { service.call(Ping, Duration::from_secs(1)).await });
    let reply = runtime
        .block_on(async { tokio::time::timeout(CALL_DEADLINE, &mut call).await })
        .expect("the fiber's scheduler-side reply continuation must run before the idle backstop")
        .expect("call task completes")
        .expect("fiber call succeeds");
    assert_eq!(reply, 42);

    drop(vm);
    drop(runtime);
}

#[test]
#[cfg(feature = "beam")]
fn fiber_receive_timeout_does_not_wait_for_the_idle_backstop() {
    const IDLE_BACKSTOP: Duration = Duration::from_secs(5);
    const RECEIVE_TIMEOUT: Duration = Duration::from_millis(25);
    const WAKE_DEADLINE: Duration = Duration::from_millis(500);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds");
    #[cfg(feature = "beam")]
    let scheduler =
        super::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE_PREFIX));
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new();
    let (park_tx, park_rx) = std::sync::mpsc::channel();
    let vm = SchedulerRuntime::spawn_inner_with_idle_park(
        scheduler,
        runtime.handle().clone(),
        None,
        crate::process_tier::DEFAULT_THREAD_CEILING,
        IDLE_BACKSTOP.as_millis() as u64,
        Some(park_tx),
    );
    park_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("scheduler reaches its initial idle park");

    let (timed_out_tx, timed_out_rx) = std::sync::mpsc::sync_channel(1);
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            assert!(
                fiber.recv_timeout::<Ping>(RECEIVE_TIMEOUT).is_err(),
                "an empty mailbox reaches its receive deadline"
            );
            timed_out_tx
                .send(())
                .expect("test observes the receive timeout");
            Ok(())
        }))
        .expect("fiber starts");

    timed_out_rx
        .recv_timeout(WAKE_DEADLINE)
        .expect("the fiber deadline must wake the scheduler before its idle backstop");

    drop(vm);
    drop(runtime);
}
