use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, TermRef};
use dreamvm_sched::Scheduler;
use erly_symbols::Atom;

use super::SchedulerRuntime;
use crate::{
    HandleCall, NoMessage, TypedAction, TypedCallReply, TypedGenServer, spawn_typed_gen_server,
};

#[cfg(feature = "beam")]
const NODE: &str = "idle-wake@127.0.0.1";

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

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<Ping> for DelayedReply {
    fn handle_call(&mut self, _request: Ping) -> TypedCallReply<i64> {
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
    let mut scheduler = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    #[cfg(not(feature = "beam"))]
    let mut scheduler = Scheduler::new();
    spawn_typed_gen_server(
        &mut scheduler,
        atom("delayed_reply"),
        DelayedReply {
            entered: entered_tx,
            release: Arc::clone(&release),
        },
        runtime.handle(),
    )
    .expect("spawn delayed service");

    let (park_tx, park_rx) = std::sync::mpsc::channel();
    let vm = SchedulerRuntime::spawn_inner_with_idle_park(
        scheduler,
        runtime.handle().clone(),
        None,
        crate::process_tier::DEFAULT_THREAD_CEILING,
        LOST_WAKE_BACKSTOP.as_millis() as u64,
        Some(park_tx),
    );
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
