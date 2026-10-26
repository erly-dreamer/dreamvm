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
    fn handle_call(&mut self, _request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<i64, Self> {
        self.entered.send(()).expect("test observes callback entry");
        let (released, ready) = &*self.release;
        let mut released = released.lock().expect("release mutex poisoned");
        while !*released {
            released = ready.wait(released).expect("release mutex poisoned");
        }
        TypedCallReply::Reply(42)
    }
}

#[cfg(not(feature = "beam"))]
struct NativeOnlyNoReply {
    admitted: std::sync::mpsc::SyncSender<()>,
}

#[cfg(not(feature = "beam"))]
impl TypedGenServer for NativeOnlyNoReply {
    type Calls = Ping;
    type Cast = NoMessage;
    type Info = NoMessage;
}

#[cfg(not(feature = "beam"))]
impl HandleCall<Ping> for NativeOnlyNoReply {
    fn handle_call(&mut self, _: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<i64, Self> {
        self.admitted
            .send(())
            .expect("test observes the native request admission");
        TypedCallReply::defer(std::future::pending::<i64>())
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
    entered_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("service receives the call");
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
#[cfg(not(feature = "beam"))]
fn native_only_fiber_request_deadlines_wake_before_the_idle_backstop() {
    const IDLE_BACKSTOP: Duration = Duration::from_secs(10);
    const REQUEST_DEADLINE: Duration = Duration::from_millis(500);
    const WAKE_DEADLINE: Duration = Duration::from_secs(3);
    const PROGRESS_DEADLINE: Duration = Duration::from_secs(2);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds");
    let (park_tx, park_rx) = std::sync::mpsc::channel();
    let (target_tx, target_rx) = std::sync::mpsc::sync_channel(1);
    let (admitted_tx, admitted_rx) = std::sync::mpsc::sync_channel(3);
    let vm = SchedulerRuntime::try_spawn_inner_with_idle_park(
        vec![Scheduler::new()],
        runtime.handle().clone(),
        None,
        crate::process_tier::DEFAULT_THREAD_CEILING,
        IDLE_BACKSTOP.as_millis() as u64,
        Some(park_tx),
        move |scheduler, handle| {
            let target = spawn_typed_gen_server(
                scheduler,
                atom("native_no_reply"),
                NativeOnlyNoReply {
                    admitted: admitted_tx,
                },
                handle,
            )
            .expect("native-only typed server starts");
            target_tx
                .send(target)
                .expect("test receives the native target pid");
            Ok::<_, std::convert::Infallible>(None)
        },
    )
    .expect("native-only scheduler runtime starts");
    let target = target_rx
        .recv_timeout(PROGRESS_DEADLINE)
        .expect("boot publishes the no-reply target");
    park_rx
        .recv_timeout(PROGRESS_DEADLINE)
        .expect("scheduler reaches its long idle park");
    let quiesce_started = std::time::Instant::now();
    assert!(
        vm.quiesce(),
        "quiescence control reaches the idle scheduler"
    );
    assert!(
        quiesce_started.elapsed() < PROGRESS_DEADLINE,
        "quiescence wakes the scheduler before the long idle backstop"
    );

    let (single_done_tx, single_done_rx) = std::sync::mpsc::sync_channel(1);
    let (group_started_tx, group_started_rx) = std::sync::mpsc::sync_channel(1);
    let (group_done_tx, group_done_rx) = std::sync::mpsc::sync_channel(1);
    let spawn_started = std::time::Instant::now();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            assert!(matches!(
                fiber.call(target.clone(), Ping, REQUEST_DEADLINE),
                Err(dreamvm_messaging::ProcessCallError::Timeout)
            ));
            single_done_tx
                .send(())
                .expect("test observes the single request timeout");

            group_started_tx
                .send(())
                .expect("test observes multi_call start");
            let destinations = [target.clone(), target.clone()];
            let outcomes = fiber.multi_call(&destinations, Ping, REQUEST_DEADLINE);
            assert_eq!(outcomes.len(), 2);
            assert!(outcomes.iter().all(|outcome| {
                outcome.destination() == &target
                    && matches!(
                        outcome.result(),
                        Err(dreamvm_messaging::ProcessCallError::Timeout)
                    )
            }));

            let self_pid = fiber.self_pid();
            fiber.send(self_pid, atom("request_owner_reused")).unwrap();
            assert!(matches!(
                fiber.recv::<Atom>(),
                Delivery::Info(value) if value == atom("request_owner_reused")
            ));
            group_done_tx
                .send(())
                .expect("test observes grouped request cleanup");
            Ok(())
        }))
        .expect("Fiber starts");
    assert!(
        spawn_started.elapsed() < PROGRESS_DEADLINE,
        "child admission, activation and readiness wake the idle scheduler before the backstop"
    );

    admitted_rx
        .recv_timeout(PROGRESS_DEADLINE)
        .expect("server admits the single no-reply request");
    single_done_rx
        .recv_timeout(WAKE_DEADLINE)
        .expect("single request deadline wakes the long-idle scheduler");

    group_started_rx
        .recv_timeout(PROGRESS_DEADLINE)
        .expect("Fiber starts the grouped request");
    let group_cutoff = std::time::Instant::now() + WAKE_DEADLINE;
    for _ in 0..2 {
        admitted_rx
            .recv_timeout(group_cutoff.saturating_duration_since(std::time::Instant::now()))
            .expect("server admits both grouped no-reply requests");
    }
    group_done_rx
        .recv_timeout(group_cutoff.saturating_duration_since(std::time::Instant::now()))
        .expect("group deadline wakes the long-idle scheduler and cleans both requests");

    while park_rx.try_recv().is_ok() {}
    park_rx
        .recv_timeout(PROGRESS_DEADLINE)
        .expect("scheduler returns to the long idle park after request cleanup");
    let shutdown_started = std::time::Instant::now();
    drop(vm);
    assert!(
        shutdown_started.elapsed() < Duration::from_secs(5),
        "dropping the runtime wakes the primary scheduler before the 10s backstop"
    );
    drop(runtime);
}

#[test]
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
    let (refs_tx, refs_rx) = std::sync::mpsc::sync_channel(1);
    let (slept_tx, slept_rx) = std::sync::mpsc::sync_channel(1);
    let (timer_tx, timer_rx) = std::sync::mpsc::sync_channel(1);
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            assert!(
                fiber.recv_timeout::<Ping>(RECEIVE_TIMEOUT).is_err(),
                "an empty mailbox reaches its receive deadline"
            );
            timed_out_tx
                .send(())
                .expect("test observes the receive timeout");
            assert!(fiber.recv_refs::<Ping>(&[], RECEIVE_TIMEOUT).is_err());
            refs_tx
                .send(())
                .expect("test observes the selective receive deadline");
            fiber.sleep(RECEIVE_TIMEOUT);
            slept_tx.send(()).expect("test observes the sleep deadline");
            let self_pid = fiber.self_pid();
            fiber
                .send_after(self_pid, RECEIVE_TIMEOUT, atom("timer_message"))
                .expect("self timer is armed");
            assert!(matches!(
                fiber.recv::<Atom>(),
                Delivery::Info(value) if value == atom("timer_message")
            ));
            timer_tx.send(()).expect("test observes the timer delivery");
            Ok(())
        }))
        .expect("fiber starts");

    timed_out_rx
        .recv_timeout(WAKE_DEADLINE)
        .expect("the fiber deadline must wake the scheduler before its idle backstop");
    refs_rx
        .recv_timeout(WAKE_DEADLINE)
        .expect("the selective receive must wake the scheduler before its idle backstop");
    slept_rx
        .recv_timeout(WAKE_DEADLINE)
        .expect("the fiber sleep must wake the scheduler before its idle backstop");
    timer_rx
        .recv_timeout(WAKE_DEADLINE)
        .expect("the process timer must wake the scheduler before its idle backstop");

    drop(vm);
    drop(runtime);
}
