//! Pure Rust system requests use the actual native service inbox and metadata.
#![cfg(not(feature = "beam"))]

use dreamvm_host_runtime::raw_gen_server as raw;
use dreamvm_host_runtime::{
    AsyncCtx, HandleCall, ServiceContext, ServiceSpec, TypedAction, TypedCallReply, TypedGenServer,
    Vm, VmConfig,
};
use dreamvm_messaging::{Delivery, DownObject, Request};
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_term::{Pid, Ref};
use erly_etf::Term;
use erly_symbols::Atom;
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(5);
static DROPS: AtomicUsize = AtomicUsize::new(0);
static TERMINATES: AtomicUsize = AtomicUsize::new(0);

#[derive(Decode, Encode)]
enum CounterCall {
    Push,
    Inspect,
}
impl Request for CounterCall {
    type Reply = u64;
}

#[derive(Default)]
struct Counter {
    trace: u64,
}
impl Drop for Counter {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
impl HandleCall<CounterCall> for Counter {
    fn handle_call(
        &mut self,
        call: CounterCall,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        if matches!(call, CounterCall::Push) {
            self.trace = self.trace * 10 + 1;
        }
        TypedCallReply::Reply(self.trace)
    }
}
impl TypedGenServer for Counter {
    type Calls = CounterCall;
    type Cast = Atom;
    type Info = Atom;
    fn handle_cast(&mut self, msg: Atom, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        assert_eq!(msg, Atom::known("cast"));
        self.trace = self.trace * 10 + 2;
        TypedAction::Continue
    }
    fn handle_info(&mut self, msg: Atom, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        assert_eq!(msg, Atom::known("info"));
        self.trace = self.trace * 10 + 3;
        TypedAction::Continue
    }
    fn inspect_state(&self) -> Option<OwnedTerm> {
        Some(OwnedTerm::portable_small(self.trace as i64).unwrap())
    }
    fn terminate(self, _: OwnedTerm, _: &mut ServiceContext<'_>) {
        TERMINATES.fetch_add(1, Ordering::SeqCst);
    }
}
struct RawCounter;
impl raw::GenServer for RawCounter {
    type State = Counter;
    fn init(_: Term) -> Result<Counter, Term> {
        Ok(Counter::default())
    }
    fn handle_call(
        mut state: Counter,
        call: raw::Call,
        _: &mut raw::Context<'_>,
    ) -> raw::CallReply<Counter> {
        if call.request == Term::Atom(Atom::known("push")) {
            state.trace = state.trace * 10 + 1;
        } else {
            assert_eq!(call.request, Term::Atom(Atom::known("inspect")));
        }
        call.reply(Term::SmallInteger(state.trace as u8), state)
    }
    fn handle_cast(
        mut state: Counter,
        msg: Term,
        _: &mut raw::Context<'_>,
    ) -> raw::Action<Counter> {
        assert_eq!(msg, Term::Atom(Atom::known("cast")));
        state.trace = state.trace * 10 + 2;
        raw::Action::Continue { state }
    }
    fn handle_info(
        mut state: Counter,
        msg: Term,
        _: &mut raw::Context<'_>,
    ) -> raw::Action<Counter> {
        assert_eq!(msg, Term::Atom(Atom::known("info")));
        state.trace = state.trace * 10 + 3;
        raw::Action::Continue { state }
    }
    fn terminate(_: Term, _: Counter, _: &mut raw::Context<'_>) {
        TERMINATES.fetch_add(1, Ordering::SeqCst);
    }
}

async fn receive<T: Decode>(peer: &mut AsyncCtx, tag: &Ref) -> T {
    let (received, value) = match peer.recv::<(Ref, T)>().await {
        Some(Delivery::Info(reply)) => reply,
        Some(Delivery::Foreign(source)) => {
            panic!("reply decode: {:?}", dreamvm_etf::owned_to_etf(source))
        }
        _ => panic!("original tagged system or call reply"),
    };
    assert_eq!(&received, tag);
    value
}
async fn system<T: Decode>(peer: &mut AsyncCtx, pid: &Pid, tag: &Ref, request: &str) -> T {
    peer.send(
        pid.clone(),
        (
            Atom::known("system"),
            (peer.self_pid(), tag.clone()),
            Atom::from_utf8(request.as_bytes()).unwrap(),
        ),
    )
    .unwrap();
    receive(peer, tag).await
}
async fn check_status(
    peer: &mut AsyncCtx,
    pid: &Pid,
    tag: &Ref,
    mode: &str,
    raw: bool,
    trace: u64,
) {
    peer.send(
        pid.clone(),
        (
            Atom::known("system"),
            (peer.self_pid(), tag.clone()),
            Atom::known("get_status"),
        ),
    )
    .unwrap();
    // Status is an open diagnostic value. An atom reply view retains that
    // nonmatching envelope as its original Foreign owner for inspection.
    let Some(Delivery::Foreign(source)) = peer.recv::<(Ref, Atom)>().await else {
        panic!("original open status envelope");
    };
    let actual = dreamvm_etf::owned_to_etf(source).unwrap();
    let dictionary = Term::List {
        elements: vec![
            Term::Tuple(vec![Term::Atom(Atom::known("$ancestors")), Term::Nil]),
            Term::Tuple(vec![
                Term::Atom(Atom::known("$initial_call")),
                Term::Tuple(vec![
                    Term::Atom(Atom::known("dreamvm_native")),
                    Term::Atom(Atom::known("gen_server")),
                    Term::SmallInteger(0),
                ]),
            ]),
        ],
        tail: Box::new(Term::Nil),
    };
    let formatted = if raw {
        Term::Atom(Atom::known("$opaque"))
    } else {
        Term::SmallInteger(trace as u8)
    };
    assert_eq!(
        actual,
        Term::Tuple(vec![
            Term::Reference(tag.to_erly()),
            Term::Tuple(vec![
                Term::Atom(Atom::known("status")),
                Term::Pid(pid.to_erly()),
                Term::Tuple(vec![
                    Term::Atom(Atom::known("module")),
                    Term::Atom(Atom::known("dreamvm_native_service"))
                ]),
                Term::List {
                    elements: vec![
                        dictionary,
                        Term::Atom(Atom::from_utf8(mode.as_bytes()).unwrap()),
                        Term::Atom(Atom::known("undefined")),
                        Term::Nil,
                        formatted
                    ],
                    tail: Box::new(Term::Nil)
                },
            ]),
        ])
    );
}

#[test]
fn native_only_sys_preserves_original_mail_metadata_and_terminal() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for raw in [false, true] {
        DROPS.store(0, Ordering::SeqCst);
        TERMINATES.store(0, Ordering::SeqCst);
        let service = vm
            .node()
            .spawn_service_blocking(if raw {
                ServiceSpec::gen_server::<RawCounter>(Term::Nil)
            } else {
                ServiceSpec::typed(Counter::default)
            })
            .unwrap();
        executor.block_on(async {
            tokio::time::timeout(
                TIMEOUT,
                vm.node().with_process(async |peer| {
                    let monitor = peer.monitor(service.pid().clone()).await.unwrap();
                    let tag = monitor.reference().clone();
                    assert_eq!(
                        system::<Atom>(peer, service.pid(), &tag, "suspend").await,
                        Atom::known("ok")
                    );
                    assert_eq!(
                        system::<Atom>(peer, service.pid(), &tag, "suspend").await,
                        Atom::known("ok")
                    );
                    peer.send(
                        service.pid().clone(),
                        (
                            Atom::known("$gen_call"),
                            (peer.self_pid(), tag.clone()),
                            CounterCall::Push,
                        ),
                    )
                    .unwrap();
                    peer.send(
                        service.pid().clone(),
                        (Atom::known("$gen_cast"), Atom::known("cast")),
                    )
                    .unwrap();
                    peer.send(service.pid().clone(), Atom::known("info"))
                        .unwrap();
                    check_status(peer, service.pid(), &tag, "suspended", raw, 0).await;
                    assert_eq!(
                        service.summary().await.unwrap().unwrap().message_queue_len,
                        3
                    );
                    assert_eq!(
                        system::<Atom>(peer, service.pid(), &tag, "resume").await,
                        Atom::known("ok")
                    );
                    assert_eq!(receive::<u64>(peer, &tag).await, 1);
                    peer.send(
                        service.pid().clone(),
                        (
                            Atom::known("$gen_call"),
                            (peer.self_pid(), tag.clone()),
                            CounterCall::Inspect,
                        ),
                    )
                    .unwrap();
                    assert_eq!(receive::<u64>(peer, &tag).await, 123);
                    check_status(peer, service.pid(), &tag, "running", raw, 123).await;
                    assert_eq!(
                        system::<Atom>(peer, service.pid(), &tag, "resume").await,
                        Atom::known("ok")
                    );
                    assert_eq!(
                        system::<Atom>(peer, service.pid(), &tag, "suspend").await,
                        Atom::known("ok")
                    );
                    peer.exit(service.pid().clone(), Atom::known("kill"))
                        .await
                        .unwrap();
                    let Some(Delivery::Down {
                        mref,
                        object,
                        reason,
                    }) = peer.recv::<Atom>().await
                    else {
                        panic!("original monitored kill");
                    };
                    assert_eq!(mref, tag);
                    assert!(matches!(object, DownObject::Pid(pid) if pid == *service.pid()));
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(reason).unwrap(),
                        Term::Atom(Atom::known("killed"))
                    );
                }),
            )
            .await
            .expect("bounded native system protocol")
            .unwrap();
        });
        assert_eq!(DROPS.load(Ordering::SeqCst), 1);
        assert_eq!(TERMINATES.load(Ordering::SeqCst), 0);
    }
    assert_eq!(
        vm.stop_blocking(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
}
