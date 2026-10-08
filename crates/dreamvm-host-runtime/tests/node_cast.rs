//! Rust-facing gen_server casts use the ordinary destination and ingress path.

use dreamvm_host_runtime::ServiceContext as SvcCtx;

use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    HandleCall, NodeDestError, SchedulerRuntime, SendError, ServiceSpec, TypedAction,
    TypedCallReply, TypedGenServer, calls,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_sched::Scheduler;
use erly_symbols::Atom;

const CALL_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Decode, Encode)]
#[term(tuple)]
struct Bump(i64);

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply((i64, i64, i64))]
struct ChannelCounts {}

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct StopChannelCounter {}

struct ChannelCounter {
    casts: i64,
    infos: i64,
    foreign_casts: i64,
}

impl ChannelCounter {
    fn new() -> Self {
        Self {
            casts: 0,
            infos: 0,
            foreign_casts: 0,
        }
    }
}

impl TypedGenServer for ChannelCounter {
    type Calls = calls![ChannelCounts, StopChannelCounter];
    type Cast = Bump;
    type Info = Bump;

    fn handle_cast(&mut self, message: Bump, _: &mut SvcCtx<'_>) -> TypedAction {
        self.casts += message.0;
        TypedAction::Continue
    }

    fn handle_info(&mut self, message: Bump, _: &mut SvcCtx<'_>) -> TypedAction {
        self.infos += message.0;
        TypedAction::Continue
    }

    fn handle_foreign_cast(&mut self, _term: OwnedTerm, _: &mut SvcCtx<'_>) -> TypedAction {
        self.foreign_casts += 1;
        TypedAction::Continue
    }
}

impl HandleCall<ChannelCounts> for ChannelCounter {
    fn handle_call(
        &mut self,
        _request: ChannelCounts,
        _: &mut SvcCtx<'_>,
    ) -> TypedCallReply<(i64, i64, i64)> {
        TypedCallReply::Reply((self.casts, self.infos, self.foreign_casts))
    }
}

impl HandleCall<StopChannelCounter> for ChannelCounter {
    fn handle_call(
        &mut self,
        _request: StopChannelCounter,
        _: &mut SvcCtx<'_>,
    ) -> TypedCallReply<i64> {
        TypedCallReply::stop(0, OwnedTerm::portable_atom(Atom::known("normal")))
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn runtime() -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new().expect("qualified test VM clock");
    SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn casts_and_bare_sends_reach_distinct_typed_callbacks() {
    let vm = runtime();
    let node = vm.node().clone();
    let name = atom("channel_counter_async");
    let process = node
        .spawn_service(ServiceSpec::typed(ChannelCounter::new).registered(name.clone()))
        .await
        .expect("spawn channel counter");

    node.cast(name, Bump(2)).await.expect("cast by name");
    process.cast(Bump(3)).await.expect("cast by process handle");
    node.send(&process, Bump(5))
        .await
        .expect("send bare info message");
    process
        .cast(Atom::known("not_a_bump"))
        .await
        .expect("cast malformed payload");

    assert_eq!(
        process
            .call(ChannelCounts {}, CALL_TIMEOUT)
            .await
            .expect("read channel counts"),
        (5, 5, 1),
        "cast, info, and foreign-cast callbacks retain their own protocols",
    );
}

#[test]
fn blocking_casts_share_send_destination_and_dead_pid_semantics() {
    let vm_a = runtime();
    let vm_b = runtime();
    let node_a = vm_a.node().clone();
    let name = atom("channel_counter_blocking");
    let process = node_a
        .spawn_service_blocking(ServiceSpec::typed(ChannelCounter::new).registered(name.clone()))
        .expect("spawn blocking channel counter");

    node_a
        .cast_blocking(name, Bump(7))
        .expect("blocking cast by name");
    process
        .cast_blocking(Bump(11))
        .expect("blocking cast by process handle");
    node_a
        .send_blocking(&process, Bump(13))
        .expect("blocking bare send");
    assert_eq!(
        process
            .call_blocking(ChannelCounts {}, CALL_TIMEOUT)
            .expect("read blocking channel counts"),
        (18, 13, 0),
    );

    assert!(matches!(
        vm_b.node().cast_blocking(&process, Bump(100)),
        Err(SendError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));

    #[cfg(feature = "beam")]
    assert!(matches!(
        node_a.cast_blocking(
            dreamvm_host_runtime::NodeDest::global(atom("channel_counter_global")),
            Bump(1),
        ),
        Err(SendError::Resolve(_))
    ));

    process
        .call_blocking(StopChannelCounter {}, CALL_TIMEOUT)
        .expect("stop channel counter");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while process
        .summary_blocking()
        .expect("read stopped process state")
        .is_some()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "channel counter did not stop"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    process
        .cast_blocking(Bump(1))
        .expect("a cast to a dead pid is accepted and dropped");
}
