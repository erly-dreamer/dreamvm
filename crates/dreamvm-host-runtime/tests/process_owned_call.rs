//! Cancellable typed requests and registry callbacks under the original Rust pid.
#![cfg(feature = "beam")]
mod common;

use dreamvm_atom_table::AtomTable;
use dreamvm_host_runtime::raw_gen_server::{Action, Call, CallReply, Context, GenServer, ReplyTo};
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime, ServiceSpec};
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{
    Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession, OwnedTerm,
};
use dreamvm_term::Pid;
use erly_etf::Term;
use erly_symbols::Atom;
use std::{sync::Arc, time::Duration};

fn call_result<T>(result: Result<T, dreamvm_messaging::ProcessCallError>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("original call failed: {error:?}"),
    }
}
const TIMEOUT: Duration = Duration::from_secs(5);
fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).unwrap()
}
fn decode_owned<T: Decode>(source: OwnedTerm) -> T {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        session = match session.resume(256) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve result cursor")),
            OwnedDecodeProgress::Ready { value, .. } => return value,
            _ => panic!("decode original owned call result"),
        };
    }
}
fn runtime() -> SchedulerRuntime {
    runtime_with_user_slots(None)
}
fn runtime_with_user_slots(user_slots: Option<u32>) -> SchedulerRuntime {
    let table = dreamvm::build_bif_table();
    let mut scheduler = common::scheduler_on_node(AtomTable::default(), table.clone(), None);
    for bytes in [
        "fiber_via_registry",
        "global",
        "convergence_apply_pdict",
        "convergence_apply_identity",
        "convergence_apply_mailbox",
        "convergence_mixed_target",
    ]
    .into_iter()
    .map(dreamvm_test_fixtures::fixture_bytes)
    .chain(
        ["gen_server", "gen", "erlang", "lists", "proc_lib"]
            .into_iter()
            .map(|name| dreamvm_test_fixtures::otp_fixture_bytes(name).unwrap()),
    ) {
        let module =
            dreamvm_ir::lower(&dreamvm_loader::parse_beam(bytes).unwrap(), &table).unwrap();
        let activated = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        scheduler.register_module(activated);
    }
    if let Some(user_slots) = user_slots {
        let baseline = u32::try_from(scheduler.test_resident_count()).unwrap();
        scheduler.set_max_processes(baseline + user_slots);
    }
    SchedulerRuntime::spawn(scheduler).unwrap()
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct Inspect {
    values: Vec<u64>,
}
impl Request for Inspect {
    type Reply = (Pid, u64);
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct Release;
impl Request for Release {
    type Reply = u64;
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct TargetCalls;
impl Request for TargetCalls {
    type Reply = u64;
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct TargetPending;
impl Request for TargetPending {
    type Reply = u64;
}
#[derive(Default)]
struct EchoState {
    pending: Vec<ReplyTo>,
    calls: u64,
}
struct Echo;
impl GenServer for Echo {
    type State = EchoState;
    fn init(_: Term) -> Result<Self::State, Term> {
        Ok(EchoState::default())
    }
    fn handle_cast(state: Self::State, _: Term, _: &mut Context<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
    fn handle_info(state: Self::State, _: Term, _: &mut Context<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
    fn handle_call(
        mut state: Self::State,
        call: Call,
        _: &mut Context<'_>,
    ) -> CallReply<Self::State> {
        let Term::Tuple(fields) = &call.request else {
            panic!("typed request tuple");
        };
        if fields == &[Term::Atom(atom("target_pending"))] {
            return call.reply(
                Term::Integer(i32::try_from(state.pending.len()).unwrap()),
                state,
            );
        }
        if fields == &[Term::Atom(atom("target_calls"))] {
            return call.reply(Term::Integer(i32::try_from(state.calls).unwrap()), state);
        }
        if fields == &[Term::Atom(atom("release"))] {
            let count = state.pending.len();
            for reply in state.pending.drain(..) {
                reply.reply(Term::SmallInteger(99)).unwrap();
            }
            return call.reply(Term::Integer(i32::try_from(count).unwrap()), state);
        }
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0], Term::Atom(atom("inspect")));
        if fields[1] == Term::Nil {
            state.pending.push(call.reply_to);
            return CallReply::Defer { state };
        }
        let Term::List { elements, tail } = &fields[1] else {
            panic!("typed values list");
        };
        assert_eq!(tail.as_ref(), &Term::Nil);
        state.calls += 1;
        let sum: i64 = elements
            .iter()
            .map(|value| erly_etf::term_to_i64(value).unwrap())
            .sum();
        let reply = Term::Tuple(vec![
            Term::Pid(call.caller.clone()),
            Term::Integer(i32::try_from(sum).unwrap()),
        ]);
        call.reply(reply, state)
    }
}
fn registry_destination(target: Pid) -> dreamvm_messaging::Dest {
    dreamvm_messaging::Dest::via(
        atom("fiber_via_registry"),
        (target, (atom("resolver_probe"), atom("caller_state"))),
    )
    .unwrap_or_else(|_| panic!("seal process request registry destination"))
}

#[test]
fn async_call_preserves_original_identity_dictionary_registry_mail_and_gc() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let original = context.self_pid();
        // The first call also establishes this real home's startup readiness.
        let (caller, sum) = call_result(context.call(target_pid.clone(), Inspect { values: vec![20, 22] }, TIMEOUT).await);
        assert_eq!(caller, original);
        assert_eq!(sum, 42);
        let list = context.apply(atom("lists"), atom("seq"), vec![OwnedTerm::portable_small(1).unwrap(), OwnedTerm::portable_small(256).unwrap()]).await.unwrap();
        let _ = context.apply(atom("convergence_apply_pdict"), atom("write"), vec![OwnedTerm::portable_atom(atom("caller_state")), list]).await.unwrap();
        context.send(original.clone(), atom("before_call")).unwrap();
        let _ = context.apply(atom("convergence_mixed_target"), atom("gc_then_self"), vec![]).await.unwrap();
        let (caller, sum) = context.call(registry_destination(target_pid), Inspect { values: (1..=512).collect() }, TIMEOUT).await.unwrap();
        assert_eq!(caller, original);
        assert_eq!(sum, 131328);
        assert!(matches!(context.recv::<Atom>().await, Some(Delivery::Info(value)) if value == atom("before_call")));
        let Some(Delivery::Info((tag, caller, value))) = context.recv::<(Atom, Pid, Vec<u64>)>().await else { panic!("original registry mailbox probe"); };
        assert_eq!(tag, atom("resolver_probe"));
        assert_eq!(caller, original);
        assert_eq!(value, (1..=256).collect::<Vec<_>>());
        let retained = context.apply(atom("convergence_apply_pdict"), atom("read"), vec![OwnedTerm::portable_atom(atom("caller_state"))]).await.unwrap();
        assert_eq!(decode_owned::<Vec<u64>>(retained), (1..=256).collect::<Vec<_>>());
        let invalid_result = dreamvm_messaging::Dest::via(
            atom("fiber_via_registry"),
            atom("invalid_pid_result"),
        )
        .unwrap_or_else(|_| panic!("seal non-pid resolver result"));
        let error = context
            .call(invalid_result, Inspect { values: vec![1] }, TIMEOUT)
            .await
            .unwrap_err();
        let dreamvm_messaging::ProcessCallError::InvalidResolverResult(source) = error else {
            panic!("resolver's non-pid result must remain inspectable: {error:?}");
        };
        assert_eq!(decode_owned::<Atom>(source), atom("not_a_pid"));
        let undefined = dreamvm_messaging::Dest::via(
            atom("fiber_via_registry"),
            atom("undefined_name"),
        )
        .unwrap_or_else(|_| panic!("seal absent registry name"));
        let error = context
            .call(undefined, Inspect { values: vec![1] }, TIMEOUT)
            .await
            .unwrap_err();
        let dreamvm_messaging::ProcessCallError::ServerDown(reason) = error else {
            panic!("undefined resolver result must remain noproc: {error:?}");
        };
        assert_eq!(decode_owned::<Atom>(reason), atom("noproc"));
        done.send(original).unwrap();
        Ok(())
    })).unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[test]
fn thread_call_uses_original_pid_registry_and_os_thread() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
            let original = context.self_pid();
            let thread = std::thread::current().id();
            let values = vec![20, 22];
            let (caller, sum) = context
                .call(
                    target_pid.clone(),
                    BorrowedInspect {
                        values: &values,
                        local: std::rc::Rc::new(()),
                    },
                    TIMEOUT,
                )
                .unwrap();
            assert_eq!(caller, original);
            assert_eq!(sum, 42);
            let _ = context
                .apply(
                    atom("convergence_apply_pdict"),
                    atom("write"),
                    vec![
                        OwnedTerm::portable_atom(atom("caller_state")),
                        OwnedTerm::portable_small(71).unwrap(),
                    ],
                )
                .unwrap();
            let destination = registry_destination(target_pid);
            let values = vec![17, 25];
            let (caller, sum) = context
                .call(
                    destination,
                    BorrowedInspect {
                        values: &values,
                        local: std::rc::Rc::new(()),
                    },
                    TIMEOUT,
                )
                .unwrap();
            assert_eq!(caller, original);
            assert_eq!(sum, 42);
            assert_eq!(std::thread::current().id(), thread);
            let scalar_name = dreamvm_messaging::Dest::via(
                atom("fiber_via_registry"),
                atom("invalid_pid_result"),
            )
            .unwrap_or_else(|_| panic!("seal scalar registry name"));
            let error = context
                .call(scalar_name, Inspect { values: vec![1] }, TIMEOUT)
                .unwrap_err();
            let dreamvm_messaging::ProcessCallError::InvalidResolverResult(source) = error else {
                panic!("scalar registry name preserves its non-pid result: {error:?}");
            };
            assert_eq!(decode_owned::<Atom>(source), atom("not_a_pid"));
            assert_eq!(std::thread::current().id(), thread);
            let Some(Delivery::Info((tag, caller, value))) = context.recv::<(Atom, Pid, u64)>()
            else {
                panic!("thread registry probe");
            };
            assert_eq!(tag, atom("resolver_probe"));
            assert_eq!(caller, original);
            assert_eq!(value, 71);
            done.send(original).unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[test]
fn call_timeout_retires_late_reply_and_self_call_preserves_context() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let original = context.self_pid();
            let error = context
                .call(original.clone(), Inspect { values: vec![1] }, TIMEOUT)
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                dreamvm_messaging::ProcessCallError::CallingSelf
            ));
            let error = context
                .call(
                    target_pid.clone(),
                    Inspect { values: vec![] },
                    Duration::from_millis(20),
                )
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                dreamvm_messaging::ProcessCallError::Timeout
            ));
            assert_eq!(
                context
                    .call(target_pid.clone(), Release, TIMEOUT)
                    .await
                    .unwrap(),
                1
            );
            assert!(
                matches!(
                    context.probe::<u64>().await,
                    Err(dreamvm_host_runtime::TryRecvError::Empty)
                ),
                "expired alias cannot publish late reply"
            );
            assert_eq!(
                context
                    .call(target_pid, Inspect { values: vec![42] }, TIMEOUT)
                    .await
                    .unwrap(),
                (original.clone(), 42)
            );
            done.send(original).unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct HoldReply;
impl Request for HoldReply {
    type Reply = u64;
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct CheckReady;
impl Request for CheckReady {
    type Reply = u64;
}

struct HeldReplyTarget {
    admitted: Option<std::sync::mpsc::Sender<()>>,
    release: Option<tokio::sync::oneshot::Receiver<()>>,
}
impl dreamvm_host_runtime::TypedGenServer for HeldReplyTarget {
    type Calls = dreamvm_host_runtime::calls![HoldReply, CheckReady];
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;
}
impl dreamvm_host_runtime::HandleCall<HoldReply> for HeldReplyTarget {
    fn handle_call(
        &mut self,
        _: HoldReply,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedCallReply<u64, Self> {
        self.admitted
            .take()
            .expect("one held request")
            .send(())
            .expect("the request test observes server admission");
        let release = self.release.take().expect("one held reply");
        dreamvm_host_runtime::TypedCallReply::defer(async move {
            release
                .await
                .expect("the test releases the accepted request");
            99
        })
    }
}
impl dreamvm_host_runtime::HandleCall<CheckReady> for HeldReplyTarget {
    fn handle_call(
        &mut self,
        _: CheckReady,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedCallReply<u64, Self> {
        dreamvm_host_runtime::TypedCallReply::Reply(7)
    }
}

#[test]
fn dropping_admitted_async_request_cleans_late_reply_before_reusing_home() {
    let runtime = runtime();
    let (admitted, admitted_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    let target_state = std::sync::Mutex::new(Some(HeldReplyTarget {
        admitted: Some(admitted),
        release: Some(release_rx),
    }));
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(move || {
            target_state
                .lock()
                .expect("fixture target state is available")
                .take()
                .expect("the held-reply fixture starts once")
        }))
        .unwrap();
    let target_pid = target.pid().clone();
    let (cancel, cancel_rx) = tokio::sync::oneshot::channel();
    let (continue_home, continue_home_rx) = tokio::sync::oneshot::channel();
    let (abandoned, abandoned_rx) = std::sync::mpsc::channel();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let original = context.self_pid();
            let mut pending = Box::pin(context.call(target_pid.clone(), HoldReply, TIMEOUT));
            tokio::select! {
                result = &mut pending => panic!("held request completed before cancellation: {result:?}"),
                _ = cancel_rx => {}
            }
            drop(pending);
            abandoned.send(original.clone()).unwrap();
            continue_home_rx
                .await
                .expect("the test releases the caller after the late reply");

            context.send(original.clone(), 61_u64).unwrap();
            assert!(matches!(context.recv::<u64>().await, Some(Delivery::Info(61))));
            assert_eq!(
                decode_owned::<Atom>(
                    context
                        .apply(
                            atom("convergence_apply_pdict"),
                            atom("write"),
                            vec![
                                OwnedTerm::portable_atom(atom("caller_state")),
                                OwnedTerm::portable_small(73).unwrap(),
                            ],
                        )
                        .await
                        .unwrap()
                ),
                atom("undefined"),
                "the first dictionary write returns its previous value"
            );
            let value = context
                .apply(
                    atom("convergence_apply_pdict"),
                    atom("read"),
                    vec![OwnedTerm::portable_atom(atom("caller_state"))],
                )
                .await
                .unwrap();
            assert_eq!(decode_owned::<u64>(value), 73);
            assert_eq!(context.call(target_pid, CheckReady, TIMEOUT).await.unwrap(), 7);
            done.send(original).unwrap();
            Ok(())
        }))
        .unwrap();

    admitted_rx
        .recv_timeout(TIMEOUT)
        .expect("server admitted the request");
    cancel.send(()).unwrap();
    assert_eq!(abandoned_rx.recv_timeout(TIMEOUT).unwrap(), *process.pid());
    release.send(()).unwrap();
    assert_eq!(target.call_blocking(CheckReady, TIMEOUT).unwrap(), 7);
    continue_home.send(()).unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[test]
fn timed_out_admitted_thread_request_cleans_late_reply_before_reusing_home() {
    let runtime = runtime();
    let (admitted, admitted_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    let target_state = std::sync::Mutex::new(Some(HeldReplyTarget {
        admitted: Some(admitted),
        release: Some(release_rx),
    }));
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(move || {
            target_state
                .lock()
                .expect("fixture target state is available")
                .take()
                .expect("the held-reply fixture starts once")
        }))
        .unwrap();
    let target_pid = target.pid().clone();
    let (continue_home, continue_home_rx) = std::sync::mpsc::channel();
    let (timed_out, timed_out_rx) = std::sync::mpsc::channel();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
            let original = context.self_pid();
            let original_thread = std::thread::current().id();
            let error = context
                .call(target_pid.clone(), HoldReply, Duration::from_millis(500))
                .unwrap_err();
            assert!(matches!(
                error,
                dreamvm_messaging::ProcessCallError::Timeout
            ));
            timed_out.send(original.clone()).unwrap();
            continue_home_rx
                .recv()
                .expect("the test releases the caller after the late reply");

            context.send(original.clone(), 62_u64).unwrap();
            assert!(matches!(context.recv::<u64>(), Some(Delivery::Info(62))));
            assert_eq!(
                decode_owned::<Atom>(
                    context
                        .apply(
                            atom("convergence_apply_pdict"),
                            atom("write"),
                            vec![
                                OwnedTerm::portable_atom(atom("caller_state")),
                                OwnedTerm::portable_small(74).unwrap(),
                            ],
                        )
                        .unwrap()
                ),
                atom("undefined"),
                "the first dictionary write returns its previous value"
            );
            let value = context
                .apply(
                    atom("convergence_apply_pdict"),
                    atom("read"),
                    vec![OwnedTerm::portable_atom(atom("caller_state"))],
                )
                .unwrap();
            assert_eq!(decode_owned::<u64>(value), 74);
            assert_eq!(context.call(target_pid, CheckReady, TIMEOUT).unwrap(), 7);
            assert_eq!(std::thread::current().id(), original_thread);
            done.send(original).unwrap();
            Ok(())
        }))
        .unwrap();

    admitted_rx
        .recv_timeout(TIMEOUT)
        .expect("server admitted the request");
    assert_eq!(timed_out_rx.recv_timeout(TIMEOUT).unwrap(), *process.pid());
    release.send(()).unwrap();
    assert_eq!(target.call_blocking(CheckReady, TIMEOUT).unwrap(), 7);
    continue_home.send(()).unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[test]
fn fiber_single_and_fanout_self_calls_leave_no_correlated_mail() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let original = fiber.self_pid();
            let error = fiber
                .call(original.clone(), Inspect { values: vec![1] }, TIMEOUT)
                .unwrap_err();
            assert!(matches!(error, dreamvm_fiber::CallError::CallingSelf));

            let outcomes = fiber.multi_call(
                &[original.clone(), target_pid.clone()],
                Inspect {
                    values: vec![40, 2],
                },
                TIMEOUT,
            );
            assert_eq!(outcomes.len(), 2);
            assert_eq!(outcomes[0].destination(), &original);
            assert!(matches!(
                outcomes[0].result(),
                Err(dreamvm_fiber::CallError::CallingSelf)
            ));
            assert_eq!(outcomes[1].destination(), &target_pid);
            assert!(matches!(
                outcomes[1].result(),
                Ok((caller, value)) if caller == &original && *value == 42
            ));

            fiber
                .send(original.clone(), atom("after_self_call"))
                .unwrap();
            assert!(matches!(
                fiber.recv::<Atom>(),
                Delivery::Info(value) if value == atom("after_self_call")
            ));
            done.send(original).unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct Forward;
impl Request for Forward {
    type Reply = (Pid, u64);
}
struct Relay {
    target: Pid,
    resumed: u64,
}
impl dreamvm_host_runtime::HandleCall<Forward> for Relay {
    fn handle_call(
        &mut self,
        _: Forward,
        context: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedCallReply<(Pid, u64), Self> {
        let original = context.self_pid().clone();
        dreamvm_host_runtime::TypedCallReply::<_, Self>::call(
            context,
            self.target.clone(),
            Inspect {
                values: vec![40, 2],
            },
            TIMEOUT,
            move |state, result, context| {
                assert_eq!(context.self_pid(), &original);
                let reply = call_result(result);
                assert_eq!(reply, (original, 42));
                state.resumed += 1;
                assert_eq!(state.resumed, 1);
                dreamvm_host_runtime::TypedCallReply::Reply(reply)
            },
        )
    }
}
impl dreamvm_host_runtime::TypedGenServer for Relay {
    type Calls = dreamvm_host_runtime::calls![Forward];
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;
}
#[test]
fn service_call_restores_original_state_and_reply_capability() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target = target.pid().clone();
    let relay = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(move || Relay {
            target: target.clone(),
            resumed: 0,
        }))
        .unwrap();
    assert_eq!(
        relay.call_blocking(Forward, TIMEOUT).unwrap(),
        (relay.pid().clone(), 42)
    );
}

struct PanicAfterEncoding {
    drops: Arc<std::sync::atomic::AtomicUsize>,
}
impl Encode for PanicAfterEncoding {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        Inspect { values: vec![42] }.encode(context)
    }
}
impl Request for PanicAfterEncoding {
    type Reply = (Pid, u64);
}
impl Drop for PanicAfterEncoding {
    fn drop(&mut self) {
        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        panic!("formed request source retirement");
    }
}
struct PoisonRelay {
    target: Pid,
    source_drops: Arc<std::sync::atomic::AtomicUsize>,
    state_drops: Arc<std::sync::atomic::AtomicUsize>,
    resumed: Arc<std::sync::atomic::AtomicUsize>,
    terminated: std::sync::mpsc::Sender<Term>,
}
impl Drop for PoisonRelay {
    fn drop(&mut self) {
        self.state_drops
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
impl dreamvm_host_runtime::HandleCall<Forward> for PoisonRelay {
    fn handle_call(
        &mut self,
        _: Forward,
        context: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedCallReply<(Pid, u64), Self> {
        dreamvm_host_runtime::TypedCallReply::<_, Self>::call(
            context,
            self.target.clone(),
            PanicAfterEncoding {
                drops: self.source_drops.clone(),
            },
            TIMEOUT,
            |state, result, _| {
                state
                    .resumed
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                dreamvm_host_runtime::TypedCallReply::Reply(call_result(result))
            },
        )
    }
}
impl dreamvm_host_runtime::TypedGenServer for PoisonRelay {
    type Calls = dreamvm_host_runtime::calls![Forward];
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;
    fn terminate(self, reason: OwnedTerm, _: &mut dreamvm_host_runtime::ServiceContext<'_>) {
        self.terminated
            .send(dreamvm_etf::owned_to_etf(reason).unwrap())
            .unwrap();
    }
}
#[test]
fn formed_request_drop_panic_selects_original_orderly_exit_without_call_resume() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let source_drops = Arc::new(AtomicUsize::new(0));
    let state_drops = Arc::new(AtomicUsize::new(0));
    let resumed = Arc::new(AtomicUsize::new(0));
    let (terminated, reason) = std::sync::mpsc::channel();
    let relay = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed({
            let source_drops = source_drops.clone();
            let state_drops = state_drops.clone();
            let resumed = resumed.clone();
            move || PoisonRelay {
                target: target_pid.clone(),
                source_drops: source_drops.clone(),
                state_drops: state_drops.clone(),
                resumed: resumed.clone(),
                terminated: terminated.clone(),
            }
        }))
        .unwrap();
    assert!(relay.call_blocking(Forward, TIMEOUT).is_err());
    assert_eq!(
        reason.recv_timeout(TIMEOUT).unwrap(),
        Term::Atom(atom("system_limit"))
    );
    assert_eq!(source_drops.load(Ordering::SeqCst), 1);
    assert_eq!(resumed.load(Ordering::SeqCst), 0);
    // A subsequent target call proves the failed source never ran its callback.
    assert_eq!(target.call_blocking(TargetCalls, TIMEOUT).unwrap(), 0);
    let _ = runtime.shutdown();
    assert_eq!(state_drops.load(Ordering::SeqCst), 1);
    assert!(reason.try_recv().is_err());
}

struct RawRelay;
impl GenServer for RawRelay {
    type State = (Atom, u64);
    fn init(args: Term) -> Result<Self::State, Term> {
        match &args {
            Term::Atom(target) => Ok((target.clone(), 0)),
            _ => Err(args),
        }
    }
    fn handle_cast(state: Self::State, _: Term, _: &mut Context<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
    fn handle_info(state: Self::State, _: Term, _: &mut Context<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
    fn handle_call(
        state: Self::State,
        call: Call,
        context: &mut Context<'_>,
    ) -> CallReply<Self::State> {
        let original = context.self_pid();
        CallReply::call(
            state.clone(),
            context,
            state.0,
            Inspect {
                values: vec![40, 2],
            },
            TIMEOUT,
            move |mut state, result, context| {
                assert_eq!(context.self_pid(), original);
                let (caller, value) = call_result(result);
                assert_eq!(caller.to_erly(), original);
                assert_eq!(value, 42);
                state.1 += 1;
                assert_eq!(state.1, 1);
                call.reply(
                    Term::Tuple(vec![Term::Pid(original), Term::SmallInteger(42)]),
                    state,
                )
            },
        )
    }
}
#[test]
fn raw_call_retains_consuming_state_and_original_reply_capability() {
    let runtime = runtime();
    let _target = runtime
        .node()
        .spawn_service_blocking(
            ServiceSpec::gen_server::<Echo>(Term::Nil).registered(atom("echo_target")),
        )
        .unwrap();
    let relay = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawRelay>(Term::Atom(atom(
            "echo_target",
        ))))
        .unwrap();
    assert_eq!(
        relay.call_blocking(Forward, TIMEOUT).unwrap(),
        (relay.pid().clone(), 42)
    );
}
#[test]
fn initialization_call_uses_reserved_service_pid_before_returning_state() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target = target.pid().clone();
    let (done, completed) = std::sync::mpsc::channel();
    let relay = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed_async(move |context| {
            let target = target.clone();
            let done = done.clone();
            let original = context.self_pid().clone();
            let values = vec![40, 2];
            let destination = target.clone();
            let call = context.call(
                &destination,
                BorrowedInspect {
                    values: &values,
                    local: std::rc::Rc::new(()),
                },
                TIMEOUT,
            );
            drop(values);
            drop(destination);
            Box::pin(async move {
                assert_eq!(call.await.unwrap(), (original.clone(), 42));
                done.send(original).unwrap();
                Ok::<_, String>(Relay { target, resumed: 0 })
            })
        }))
        .unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *relay.pid());
    assert_eq!(
        relay.call_blocking(Forward, TIMEOUT).unwrap(),
        (relay.pid().clone(), 42)
    );
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct InitDropProbe;
impl Request for InitDropProbe {
    type Reply = usize;
}

struct InitDropState(Arc<std::sync::atomic::AtomicUsize>);
impl dreamvm_host_runtime::TypedGenServer for InitDropState {
    type Calls = InitDropProbe;
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;

    fn handle_foreign_info(
        &mut self,
        _: OwnedTerm,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        dreamvm_host_runtime::TypedAction::Continue
    }
}
impl dreamvm_host_runtime::HandleCall<InitDropProbe> for InitDropState {
    fn handle_call(
        &mut self,
        _: InitDropProbe,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedCallReply<usize, Self> {
        dreamvm_host_runtime::TypedCallReply::Reply(
            self.0.load(std::sync::atomic::Ordering::SeqCst),
        )
    }
}

#[test]
fn initialization_waits_for_dropped_request_cleanup_before_publishing_state() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let cancel = Arc::new(tokio::sync::Notify::new());
    let foreign = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (started, ready) = std::sync::mpsc::channel();
    let node = runtime.node().clone();
    let init_cancel = Arc::clone(&cancel);
    let init_foreign = Arc::clone(&foreign);
    let init = std::thread::spawn(move || {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = executor.block_on(node.spawn_service(ServiceSpec::typed_async(
            move |context| {
                let pending = context.call(
                    target_pid.clone(),
                    Inspect { values: vec![] },
                    dreamvm_messaging::Timeout::infinity(),
                );
                let cancel = Arc::clone(&init_cancel);
                let foreign = Arc::clone(&init_foreign);
                Box::pin(async move {
                    tokio::select! {
                        result = pending => panic!("initializer request completed before cancellation: {result:?}"),
                        _ = cancel.notified() => {}
                    }
                    Ok::<_, String>(InitDropState(foreign))
                })
            },
        )));
        started.send(result).unwrap();
    });

    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        if target.call_blocking(TargetPending, TIMEOUT).unwrap() == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "initializer request never reached the target"
        );
        std::thread::yield_now();
    }
    cancel.notify_one();
    let relay = ready
        .recv_timeout(TIMEOUT)
        .expect("initializer state publication waited for request cleanup")
        .unwrap();
    init.join().unwrap();

    assert_eq!(target.call_blocking(Release, TIMEOUT).unwrap(), 1);
    assert_eq!(relay.call_blocking(InitDropProbe, TIMEOUT).unwrap(), 0);
    assert_eq!(foreign.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[test]
fn abandoning_a_waiting_call_retires_its_reply_without_stopping_caller_or_target() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let (done, completed) = std::sync::mpsc::channel();
    let process=runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let original=context.self_pid();
        context.ready();
        {
            let call = context.call(target_pid.clone(), Inspect { values: vec![] }, TIMEOUT);
            tokio::pin!(call);
            tokio::select! {
                result=&mut call => panic!("waiting call returned before abandonment: {result:?}"),
                _=stopped => {}
            }
        }
        assert_eq!(context.call(target_pid.clone(), Release, TIMEOUT).await.unwrap(), 1);
        assert!(matches!(context.probe::<u64>().await, Err(dreamvm_host_runtime::TryRecvError::Empty)));
        assert_eq!(context.call(target_pid, Inspect { values: vec![42] }, TIMEOUT).await.unwrap(), (original.clone(),42));
        done.send(original).unwrap();
        Ok(())
    })).unwrap();
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        if target.call_blocking(TargetPending, TIMEOUT).unwrap() == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "actual target never retained original call capability"
        );
    }
    stop.send(()).unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
    assert_eq!(target.call_blocking(TargetPending, TIMEOUT).unwrap(), 0);
}

// The borrowed request deliberately carries a thread-affine value. Only its
// sealed recipe may cross a process-owned suspension.
struct BorrowedInspect<'a> {
    values: &'a Vec<u64>,
    local: std::rc::Rc<()>,
}
impl Encode for BorrowedInspect<'_> {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        assert_eq!(std::rc::Rc::strong_count(&self.local), 1);
        (atom("inspect"), self.values).encode(context)
    }
}
impl Request for BorrowedInspect<'_> {
    type Reply = (Pid, u64);
}

#[test]
fn fiber_call_resolves_under_original_identity_with_borrowed_request_and_infinity() {
    use dreamvm_messaging::Dest;
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime.node().spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let thread = std::thread::current().id();
        let _ = fiber.try_recv::<u8>();
        let original = fiber.self_pid();
        let state = fiber.apply(atom("lists"), atom("seq"), vec![
            OwnedTerm::portable_small(1).unwrap(), OwnedTerm::portable_small(256).unwrap(),
        ]).unwrap();
        let _ = fiber.apply(atom("convergence_apply_pdict"), atom("write"), vec![
            OwnedTerm::portable_atom(atom("caller_state")), state,
        ]).unwrap();
        let values = (1..=512).collect::<Vec<u64>>();
        for module in ["fiber_via_registry", "global"] {
            fiber.send(original.clone(), atom("before_call")).unwrap();
            let name = (target_pid.clone(), (atom("resolver_gc_probe"), atom("caller_state")));
            let dest = if module == "global" {
                Dest::global(name).unwrap_or_else(|_| panic!("seal global name"))
            } else {
                Dest::via(atom(module), name).unwrap_or_else(|_| panic!("seal via name"))
            };
            let (caller, sum) = fiber.call(dest, BorrowedInspect {
                values: &values, local: std::rc::Rc::new(()),
            }, dreamvm_host_runtime::Timeout::infinity()).unwrap();
            assert_eq!(caller, original);
            assert_eq!(sum, 131328);
            assert!(matches!(fiber.recv::<Atom>(), Delivery::Info(value) if value == atom("before_call")));
            let Delivery::Info((tag, caller, retained)) = fiber.recv::<(Atom, Pid, Vec<u64>)>() else {
                panic!("original resolver mailbox probe");
            };
            assert_eq!(tag, atom("resolver_probe"));
            assert_eq!(caller, original);
            assert_eq!(retained, (1..=256).collect::<Vec<_>>());
            assert_eq!(std::thread::current().id(), thread);
        }
        let invalid = Dest::via(atom("fiber_via_registry"), atom("invalid_name"))
            .unwrap_or_else(|_| panic!("seal invalid resolver input"));
        let error = fiber.call(invalid, Inspect { values: vec![1] }, TIMEOUT).unwrap_err();
        let dreamvm_fiber::CallError::Resolve(dreamvm_messaging::ProcessApplyError::Exception {
            class, reason, ..
        }) = error else { panic!("caught original resolver exception: {error:?}"); };
        assert_eq!(class, atom("error"));
        assert_eq!(decode_owned::<Atom>(reason), atom("function_clause"));
        assert_eq!(std::thread::current().id(), thread);
        let invalid_result = Dest::via(atom("fiber_via_registry"), atom("invalid_pid_result"))
            .unwrap_or_else(|_| panic!("seal non-pid resolver result"));
        let error = fiber
            .call(invalid_result, Inspect { values: vec![1] }, TIMEOUT)
            .unwrap_err();
        let dreamvm_fiber::CallError::InvalidResolverResult(source) = error else {
            panic!("resolver's non-pid result must remain inspectable: {error:?}");
        };
        assert_eq!(decode_owned::<Atom>(source), atom("not_a_pid"));
        let missing = Dest::via(atom("fiber_via_registry"), atom("undefined_name"))
            .unwrap_or_else(|_| panic!("seal absent resolver input"));
        let error = fiber.call(missing, Inspect { values: vec![1] }, TIMEOUT).unwrap_err();
        let dreamvm_fiber::CallError::ServerDown(reason) = error else {
            panic!("undefined registry target retains noproc: {error:?}");
        };
        assert_eq!(decode_owned::<Atom>(reason), atom("noproc"));
        assert_eq!(fiber.call(target_pid, Inspect { values: vec![42] }, TIMEOUT).unwrap(),
            (original.clone(), 42));
        done.send(original).unwrap();
        Ok(())
    })).unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[test]
fn vm_close_drops_a_fiber_parked_in_its_registry_on_original_thread() {
    close_fiber_registry(false);
}

#[test]
fn vm_close_drops_a_fiber_parked_in_its_send_registry_on_original_thread() {
    close_fiber_registry(true);
}

fn close_fiber_registry(send: bool) {
    struct Witness(
        std::thread::ThreadId,
        std::sync::mpsc::Sender<std::thread::ThreadId>,
    );
    impl Drop for Witness {
        fn drop(&mut self) {
            assert_eq!(self.0, std::thread::current().id());
            self.1.send(std::thread::current().id()).unwrap();
        }
    }
    let runtime = runtime();
    let (dropped, received) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _witness = Witness(std::thread::current().id(), dropped);
            let _ = fiber.try_recv::<u8>();
            let values = vec![42];
            let dest = dreamvm_messaging::Dest::via(
                atom("fiber_via_registry"),
                atom("block_with_witness"),
            )
            .unwrap_or_else(|_| panic!("seal blocking resolver input"));
            let message = BorrowedInspect {
                values: &values,
                local: std::rc::Rc::new(()),
            };
            if send {
                let _ = fiber.send(dest, message);
            } else {
                let _ = fiber.call(dest, message, dreamvm_host_runtime::Timeout::infinity());
            }
            panic!("VM close cannot resume the canceled original coroutine");
        }))
        .unwrap();
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let summary = process.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "original resolver did not reach receive: {summary:?}"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        runtime.shutdown(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
    received.recv_timeout(TIMEOUT).unwrap();
    assert!(matches!(
        received.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn fiber_send_resolves_under_original_identity_with_borrowed_message() {
    let runtime = runtime();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime.node().spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let thread = std::thread::current().id();
        let _ = fiber.try_recv::<u8>();
        let original = fiber.self_pid();
        let state = fiber.apply(atom("lists"), atom("seq"), vec![
            OwnedTerm::portable_small(1).unwrap(), OwnedTerm::portable_small(256).unwrap(),
        ]).unwrap();
        let _ = fiber.apply(atom("convergence_apply_pdict"), atom("write"), vec![
            OwnedTerm::portable_atom(atom("caller_state")), state,
        ]).unwrap();
        let values = (1..=512).collect::<Vec<u64>>();
        for module in ["fiber_via_registry", "global"] {
            fiber.send(original.clone(), atom("before_send")).unwrap();
            let name = (original.clone(), (atom("resolver_gc_probe"), atom("caller_state")));
            let dest = if module == "global" {
                dreamvm_messaging::Dest::global(name).unwrap_or_else(|_| panic!("seal global name"))
            } else {
                dreamvm_messaging::Dest::via(atom(module), name).unwrap_or_else(|_| panic!("seal via name"))
            };
            fiber.send(dest, BorrowedInspect {
                values: &values, local: std::rc::Rc::new(()),
            }).unwrap();
            assert_eq!(std::thread::current().id(), thread);
            assert!(matches!(fiber.recv::<Atom>(), Delivery::Info(value) if value == atom("before_send")));
            let Delivery::Info((tag, caller, retained)) = fiber.recv::<(Atom, Pid, Vec<u64>)>() else {
                panic!("original resolver mailbox probe");
            };
            assert_eq!(tag, atom("resolver_probe"));
            assert_eq!(caller, original);
            assert_eq!(retained, (1..=256).collect::<Vec<_>>());
            let Delivery::Info((tag, message)) = fiber.recv::<(Atom, Vec<u64>)>() else {
                panic!("committed borrowed message");
            };
            assert_eq!(tag, atom("inspect"));
            assert_eq!(message, values);
            assert!(fiber.try_recv::<u8>().is_none());
        }
        for name in ["invalid_name", "undefined_name"] {
            let dest = dreamvm_messaging::Dest::via(atom("fiber_via_registry"), atom(name))
                .unwrap_or_else(|_| panic!("seal refused resolver name"));
            assert_eq!(fiber.send(dest, &values), Err(dreamvm_messaging::ProcessEffectError::UnroutableDestination));
            assert_eq!(std::thread::current().id(), thread);
        }
        fiber.send(original.clone(), 42_u64).unwrap();
        assert!(matches!(fiber.recv::<u64>(), Delivery::Info(42)));
        done.send(original).unwrap();
        Ok(())
    })).unwrap();
    assert_eq!(completed.recv_timeout(TIMEOUT).unwrap(), *process.pid());
}

#[test]
fn external_scope_borrows_local_inputs_across_mfa_fun_and_registry_call() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let thread = std::thread::current().id();
    let request_text = String::from("borrowed request");
    let local = std::rc::Rc::new(request_text);
    let values = vec![20, 22];
    let node = runtime.node();
    let result = executor.block_on(node.with_process(async |context| {
        assert_eq!(std::thread::current().id(), thread);
        let original = context.self_pid();
        let list = context.apply(atom("lists"), atom("seq"), vec![OwnedTerm::portable_small(1).unwrap(), OwnedTerm::portable_small(256).unwrap()]).await.unwrap();
        let _ = context.apply(atom("convergence_apply_pdict"), atom("write"), vec![OwnedTerm::portable_atom(atom("caller_state")), list]).await.unwrap();
        context.send(original.clone(), atom("before_scope_call")).unwrap();
        let fun = context.apply(atom("convergence_apply_identity"), atom("external_fun"), vec![]).await.unwrap();
        let _ = context.apply(atom("convergence_mixed_target"), atom("gc_then_self"), vec![]).await.unwrap();
        assert_eq!(decode_owned::<Pid>(context.apply_fun(fun, vec![]).await.unwrap()), original);
        let (caller, sum) = call_result(context.call(registry_destination(target_pid.clone()), BorrowedInspect { values: &values, local: std::rc::Rc::new(()) }, TIMEOUT).await);
        assert_eq!(caller, original);
        assert_eq!(sum, 42);
        assert!(matches!(context.recv::<Atom>().await, Some(Delivery::Info(tag)) if tag == atom("before_scope_call")));
        let Some(Delivery::Info((tag, caller, state))) = context.recv::<(Atom, Pid, Vec<u64>)>().await else { panic!("original scope registry mail"); };
        assert_eq!(tag, atom("resolver_probe"));
        assert_eq!(caller, original);
        assert_eq!(state, (1..=256).collect::<Vec<_>>());
        assert_eq!(std::thread::current().id(), thread);
        assert_eq!(std::rc::Rc::strong_count(&local), 1);
        (original, local.as_str())
    })).unwrap();
    assert_eq!(result.1, "borrowed request");
    let address = node.try_assume_pid_scope(result.0.to_erly()).unwrap();
    assert!(address.summary_blocking().unwrap().is_none());
}

static LIVE_SCOPE_OWNER_PROBES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
struct ScopeOwnerProbe {
    down: std::sync::mpsc::Sender<Pid>,
    drops: Arc<std::sync::atomic::AtomicUsize>,
}
impl dreamvm_resources::NifResource for ScopeOwnerProbe {
    const RESOURCE_NAME: &'static str = "external_scope_owner_probe";
    fn live_count() -> &'static std::sync::atomic::AtomicUsize {
        &LIVE_SCOPE_OWNER_PROBES
    }
}
impl dreamvm_resources::OnOwnerDown for ScopeOwnerProbe {
    fn on_owner_down(&self, owner: &Pid) {
        self.down.send(owner.clone()).unwrap();
    }
}
impl Drop for ScopeOwnerProbe {
    fn drop(&mut self) {
        self.drops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}
struct ScopeBodyDrop {
    thread: std::thread::ThreadId,
    local: std::rc::Rc<()>,
    drops: Arc<std::sync::atomic::AtomicUsize>,
    wrong_thread: Arc<std::sync::atomic::AtomicBool>,
    panic_drop: bool,
}
impl Drop for ScopeBodyDrop {
    fn drop(&mut self) {
        assert_eq!(std::rc::Rc::strong_count(&self.local), 1);
        self.wrong_thread.store(
            std::thread::current().id() != self.thread,
            std::sync::atomic::Ordering::Relaxed,
        );
        self.drops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.panic_drop {
            panic!("external scope body retirement");
        }
    }
}
#[derive(Clone, Copy)]
enum ScopeTerminal {
    Return,
    Panic,
    PanicPayload,
    Drop,
    DropPanic,
    DropPrepared,
    VmStop,
    VmStopPrepared,
}
fn assert_external_scope_terminal(mode: ScopeTerminal) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let mut runtime = Some(runtime());
    let node = runtime.as_ref().unwrap().node().clone();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let thread = std::thread::current().id();
    let body_drops = Arc::new(AtomicUsize::new(0));
    let wrong_thread = Arc::new(AtomicBool::new(false));
    let resource_drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let payload_drops = Arc::new(AtomicUsize::new(0));
    let source_drops = Arc::new(AtomicUsize::new(0));
    let (created, created_rx) = std::sync::mpsc::channel();
    let (down, down_rx) = std::sync::mpsc::channel();
    let (pid, resource, owner, shutdown) = executor.block_on(async {
        let mut scope = Box::pin(node.with_process(async |context| {
            let body = ScopeBodyDrop { thread, local: std::rc::Rc::new(()), drops: body_drops.clone(), wrong_thread: wrong_thread.clone(), panic_drop: matches!(mode, ScopeTerminal::DropPanic) };
            let owner = context.resource_owner().clone();
            let resource = dreamvm_resources::Resource::new_owned(ScopeOwnerProbe { down, drops: resource_drops.clone() }, &owner).unwrap();
            created.send((context.self_pid(), resource, owner)).unwrap();
            match mode {
                ScopeTerminal::Return => { drop(body); return 17; }
                ScopeTerminal::Panic => panic!("external scope panic"),
                ScopeTerminal::PanicPayload => std::panic::panic_any(ScopePanicPayload(payload_drops.clone())),
                ScopeTerminal::Drop | ScopeTerminal::DropPanic | ScopeTerminal::DropPrepared | ScopeTerminal::VmStop | ScopeTerminal::VmStopPrepared => {}
            }
            if matches!(mode, ScopeTerminal::DropPrepared | ScopeTerminal::VmStopPrepared) {
                let values = vec![42];
                let _ = context.call(
                    dreamvm_messaging::Dest::via(
                        atom("fiber_via_registry"),
                        atom("block_with_witness"),
                    )
                    .unwrap_or_else(|_| panic!("seal scope registry destination")),
                    ScopePreparedRequest { values: &values, local: std::rc::Rc::new(()), thread, drops: source_drops.clone() },
                    TIMEOUT,
                ).await;
            } else {
                let _ = context.apply(atom("convergence_apply_mailbox"), atom("take_wait"), vec![OwnedTerm::portable_atom(atom("scope_release"))]).await;
            }
            resumes.fetch_add(1, Ordering::Relaxed);
            drop(body);
            18
        }));
        if matches!(mode, ScopeTerminal::Return | ScopeTerminal::Panic | ScopeTerminal::PanicPayload) {
            let outcome = tokio::time::timeout(TIMEOUT, &mut scope).await.unwrap();
            match mode {
                ScopeTerminal::Return => assert_eq!(outcome.unwrap(), 17),
                ScopeTerminal::Panic => assert!(matches!(outcome, Err(dreamvm_host_runtime::ProcessScopeError::Panicked(message)) if message == "external scope panic")),
                ScopeTerminal::PanicPayload => assert!(matches!(outcome, Err(dreamvm_host_runtime::ProcessScopeError::Panicked(message)) if message == "<non-string panic payload>")),
                _ => unreachable!(),
            }
            let (pid, resource, owner) = created_rx.try_recv().unwrap();
            return (pid, resource, owner, None);
        }
        let waiting = async {
            let created = loop {
                if let Ok(created) = created_rx.try_recv() { break created; }
                tokio::task::yield_now().await;
            };
            let address = node.try_assume_pid_scope(created.0.to_erly()).unwrap();
            loop {
                let summary = address.summary().await.unwrap().unwrap();
                let prepared = matches!(mode, ScopeTerminal::DropPrepared | ScopeTerminal::VmStopPrepared);
                if summary.status == "waiting" && (!prepared || summary.message_queue_len == 1) { break; }
                tokio::task::yield_now().await;
            }
            created
        };
        let (pid, resource, owner) = tokio::select! {
            result = tokio::time::timeout(TIMEOUT, waiting) => result.unwrap(),
            _ = &mut scope => panic!("scope child cannot return before release"),
        };
        let shutdown = match mode {
            ScopeTerminal::Drop | ScopeTerminal::DropPanic | ScopeTerminal::DropPrepared => {
                let address = node.try_assume_pid_scope(pid.to_erly()).unwrap();
                let (reason, ()) = tokio::time::timeout(TIMEOUT, async {
                    tokio::join!(address.wait(), async {
                        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(scope))).is_ok());
                    })
                }).await.unwrap();
                assert_eq!(decode_owned::<Atom>(reason.unwrap()), atom("killed"));
                None
            }
            ScopeTerminal::VmStop | ScopeTerminal::VmStopPrepared => {
                let stopped = runtime.take().unwrap();
                let shutdown = std::thread::spawn(move || stopped.shutdown());
                assert!(matches!(tokio::time::timeout(TIMEOUT, scope).await.unwrap(), Err(dreamvm_host_runtime::ProcessScopeError::Closed)));
                Some(shutdown)
            }
            _ => unreachable!(),
        };
        (pid, resource, owner, shutdown)
    });
    assert_eq!(down_rx.recv_timeout(TIMEOUT).unwrap(), pid);
    assert!(down_rx.try_recv().is_err());
    assert_eq!(body_drops.load(Ordering::Relaxed), 1);
    assert_eq!(
        source_drops.load(Ordering::Relaxed),
        usize::from(matches!(
            mode,
            ScopeTerminal::DropPrepared | ScopeTerminal::VmStopPrepared
        ))
    );
    assert!(!wrong_thread.load(Ordering::Relaxed));
    assert_eq!(resumes.load(Ordering::Relaxed), 0);
    assert_eq!(
        payload_drops.load(Ordering::Relaxed),
        usize::from(matches!(mode, ScopeTerminal::PanicPayload))
    );
    if let Some(shutdown) = shutdown {
        assert_eq!(
            shutdown.join().unwrap(),
            dreamvm_host_runtime::ShutdownOutcome::Drained
        );
    }
    assert_eq!(
        resource.track_owner(&owner),
        Err(
            if matches!(mode, ScopeTerminal::VmStop | ScopeTerminal::VmStopPrepared) {
                dreamvm_resources::ResourceOwnerError::VmStopped
            } else {
                dreamvm_resources::ResourceOwnerError::OwnerExited
            }
        )
    );
    if !matches!(mode, ScopeTerminal::VmStop | ScopeTerminal::VmStopPrepared) {
        assert!(
            node.try_assume_pid_scope(pid.to_erly())
                .unwrap()
                .summary_blocking()
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(resource_drops.load(Ordering::Relaxed), 0);
    drop(resource);
    assert_eq!(resource_drops.load(Ordering::Relaxed), 1);
}
#[test]
fn external_scope_return_retires_original_process_and_resources() {
    assert_external_scope_terminal(ScopeTerminal::Return);
}
#[test]
fn external_scope_panic_selects_original_process_terminal() {
    assert_external_scope_terminal(ScopeTerminal::Panic);
}
#[test]
fn dropping_external_scope_retires_original_child_body_and_resources() {
    assert_external_scope_terminal(ScopeTerminal::Drop);
}
struct ScopePanicPayload(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for ScopePanicPayload {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        panic!("external scope panic payload retirement");
    }
}
#[test]
fn dropping_external_scope_contains_panicking_body_capture() {
    assert_external_scope_terminal(ScopeTerminal::DropPanic);
}
#[test]
fn external_scope_contains_panicking_panic_payload_retirement() {
    assert_external_scope_terminal(ScopeTerminal::PanicPayload);
}
#[test]
fn vm_stop_retires_external_scope_body_on_the_external_executor() {
    assert_external_scope_terminal(ScopeTerminal::VmStop);
}

#[derive(Clone, Copy)]
enum ScopeSourceFault {
    Encode,
    Drop,
    Capacity,
}
struct ScopeSourceIncident(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for ScopeSourceIncident {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}
struct ScopeSource<'a> {
    values: &'a Vec<u64>,
    local: std::rc::Rc<()>,
    fault: ScopeSourceFault,
    thread: std::thread::ThreadId,
    source_drops: Arc<std::sync::atomic::AtomicUsize>,
    incident_drops: Arc<std::sync::atomic::AtomicUsize>,
}
impl Encode for ScopeSource<'_> {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        assert_eq!(std::thread::current().id(), self.thread);
        assert_eq!(std::rc::Rc::strong_count(&self.local), 1);
        match self.fault {
            ScopeSourceFault::Encode => {
                std::panic::panic_any(ScopeSourceIncident(self.incident_drops.clone()))
            }
            ScopeSourceFault::Capacity => Err(dreamvm_term::RegionSetTermBuildRejection::Capacity),
            ScopeSourceFault::Drop => (atom("inspect"), self.values).encode(context),
        }
    }
}
impl Request for ScopeSource<'_> {
    type Reply = (Pid, u64);
}
impl Drop for ScopeSource<'_> {
    fn drop(&mut self) {
        assert_eq!(std::thread::current().id(), self.thread);
        self.source_drops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if matches!(
            self.fault,
            ScopeSourceFault::Drop | ScopeSourceFault::Encode
        ) {
            panic!("scope request retirement");
        }
    }
}
fn assert_external_scope_source_fault(fault: ScopeSourceFault) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let source_drops = Arc::new(AtomicUsize::new(0));
    let incident_drops = Arc::new(AtomicUsize::new(0));
    let thread = std::thread::current().id();
    let values = vec![20, 22];
    let (started, started_rx) = tokio::sync::oneshot::channel();
    let (outcome, reason) = executor.block_on(async {
        tokio::join!(
            runtime.node().with_process(async |context| {
                started.send(context.self_pid()).unwrap();
                assert!(matches!(context.recv::<Atom>().await, Some(Delivery::Info(tag)) if tag == atom("start_scope_source")));
                let error = context.call(target.pid().clone(), ScopeSource { values: &values, local: std::rc::Rc::new(()), fault, thread, source_drops: source_drops.clone(), incident_drops: incident_drops.clone() }, TIMEOUT).await.unwrap_err();
                if matches!(fault, ScopeSourceFault::Capacity) {
                    assert!(matches!(
                        error,
                        dreamvm_messaging::ProcessCallError::EncodeRejected(
                            dreamvm_nif::EncodeRejection::Plan(
                                dreamvm_nif::__private::RegionSetTermBuildRejection::Capacity
                            )
                        )
                    ));
                    let value = context.apply(atom("convergence_apply_identity"), atom("target_self"), vec![]).await.unwrap();
                    assert_eq!(decode_owned::<Pid>(value), context.self_pid());
                } else {
                    assert!(matches!(error, dreamvm_messaging::ProcessCallError::Closed));
                    assert_eq!(context.send(context.self_pid(), atom("forbidden_after_source_failure")), Err(dreamvm_messaging::ProcessEffectError::ProcessGone));
                }
            }),
            async {
                let pid = started_rx.await.unwrap();
                let address = runtime.node().try_assume_pid_scope(pid.to_erly()).unwrap();
                let (reason, sent) = tokio::join!(address.wait(), address.send(atom("start_scope_source")));
                sent.unwrap();
                decode_owned::<Atom>(reason.unwrap())
            },
        )
    });
    assert_eq!(
        reason,
        atom(if matches!(fault, ScopeSourceFault::Capacity) {
            "normal"
        } else {
            "system_limit"
        })
    );
    if matches!(fault, ScopeSourceFault::Capacity) {
        outcome.unwrap();
    } else {
        assert!(matches!(
            outcome,
            Err(dreamvm_host_runtime::ProcessScopeError::Closed)
        ));
    }
    assert_eq!(source_drops.load(Ordering::Relaxed), 1);
    assert_eq!(
        incident_drops.load(Ordering::Relaxed),
        usize::from(matches!(fault, ScopeSourceFault::Encode))
    );
    assert_eq!(target.call_blocking(TargetCalls, TIMEOUT).unwrap(), 0);
}
#[test]
fn external_scope_contains_encoding_and_source_drop_panics_before_import() {
    assert_external_scope_source_fault(ScopeSourceFault::Encode);
}
#[test]
fn external_scope_contains_completed_recipe_source_drop_panic() {
    assert_external_scope_source_fault(ScopeSourceFault::Drop);
}
#[test]
fn external_scope_capacity_refusal_preserves_original_context() {
    assert_external_scope_source_fault(ScopeSourceFault::Capacity);
}

struct ScopeReturnedValue {
    drops: Arc<std::sync::atomic::AtomicUsize>,
    local: std::rc::Rc<()>,
}
impl Drop for ScopeReturnedValue {
    fn drop(&mut self) {
        assert_eq!(std::rc::Rc::strong_count(&self.local), 1);
        self.drops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        panic!("closed scope returned value retirement");
    }
}
#[test]
fn external_scope_contains_returned_value_discard_after_original_exit() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let source_drops = Arc::new(AtomicUsize::new(0));
    let values = vec![20, 22];
    let outcome = executor.block_on(runtime.node().with_process(async |context| {
        let result = context
            .call(
                target.pid().clone(),
                ScopeSource {
                    values: &values,
                    local: std::rc::Rc::new(()),
                    fault: ScopeSourceFault::Drop,
                    thread: std::thread::current().id(),
                    source_drops: source_drops.clone(),
                    incident_drops: Arc::new(AtomicUsize::new(0)),
                },
                TIMEOUT,
            )
            .await;
        assert!(matches!(
            result,
            Err(dreamvm_messaging::ProcessCallError::Closed)
        ));
        ScopeReturnedValue {
            drops: drops.clone(),
            local: std::rc::Rc::new(()),
        }
    }));
    assert!(matches!(
        outcome,
        Err(dreamvm_host_runtime::ProcessScopeError::Closed)
    ));
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert_eq!(source_drops.load(Ordering::Relaxed), 1);
    assert_eq!(target.call_blocking(TargetCalls, TIMEOUT).unwrap(), 0);
}

struct ScopePreparedRequest<'a> {
    values: &'a Vec<u64>,
    local: std::rc::Rc<()>,
    thread: std::thread::ThreadId,
    drops: Arc<std::sync::atomic::AtomicUsize>,
}
impl Encode for ScopePreparedRequest<'_> {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        assert_eq!(self.thread, std::thread::current().id());
        assert_eq!(std::rc::Rc::strong_count(&self.local), 1);
        (atom("inspect"), self.values).encode(context)
    }
}
impl Request for ScopePreparedRequest<'_> {
    type Reply = (Pid, u64);
}
impl Drop for ScopePreparedRequest<'_> {
    fn drop(&mut self) {
        assert_eq!(self.thread, std::thread::current().id());
        self.drops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}
#[test]
fn dropping_external_scope_during_prepared_registry_call_retires_original_owner() {
    assert_external_scope_terminal(ScopeTerminal::DropPrepared);
}
#[test]
fn vm_stop_during_external_scope_prepared_call_retires_original_owner() {
    assert_external_scope_terminal(ScopeTerminal::VmStopPrepared);
}

#[test]
fn external_scope_unpolled_and_closed_calls_retire_their_request_source() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for closed in [false, true] {
        let runtime = runtime();
        let target = runtime
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
            .unwrap();
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let request_drops = Arc::new(AtomicUsize::new(0));
        let incidents = Arc::new(AtomicUsize::new(0));
        let values = vec![42];
        let thread = std::thread::current().id();
        let outcome = executor.block_on(runtime.node().with_process(async |context| {
            if closed {
                let error = context
                    .call(
                        target.pid().clone(),
                        ScopeSource {
                            values: &values,
                            local: std::rc::Rc::new(()),
                            fault: ScopeSourceFault::Drop,
                            thread,
                            source_drops: Arc::new(AtomicUsize::new(0)),
                            incident_drops: Arc::new(AtomicUsize::new(0)),
                        },
                        TIMEOUT,
                    )
                    .await
                    .unwrap_err();
                assert!(matches!(error, dreamvm_messaging::ProcessCallError::Closed));
            }
            let call = context.call(
                target.pid().clone(),
                ScopeSource {
                    values: &values,
                    local: std::rc::Rc::new(()),
                    fault: if closed {
                        ScopeSourceFault::Encode
                    } else {
                        ScopeSourceFault::Capacity
                    },
                    thread,
                    source_drops: request_drops.clone(),
                    incident_drops: incidents.clone(),
                },
                TIMEOUT,
            );
            if closed {
                assert!(matches!(
                    call.await,
                    Err(dreamvm_messaging::ProcessCallError::Closed)
                ));
            } else {
                assert!(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(call))).is_ok()
                );
                let value = context
                    .apply(
                        atom("convergence_apply_identity"),
                        atom("target_self"),
                        vec![],
                    )
                    .await
                    .unwrap();
                assert_eq!(decode_owned::<Pid>(value), context.self_pid());
            }
        }));
        if closed {
            assert!(matches!(
                outcome,
                Err(dreamvm_host_runtime::ProcessScopeError::Closed)
            ));
        } else {
            outcome.unwrap();
        }
        assert_eq!(request_drops.load(Ordering::Relaxed), 1);
        assert_eq!(
            incidents.load(Ordering::Relaxed),
            0,
            "closed and capacity-refused requests do not preserve a panic payload"
        );
        assert_eq!(target.call_blocking(TargetCalls, TIMEOUT).unwrap(), 0);
    }
}

#[test]
fn dropping_unpolled_external_scope_contains_original_body_capture() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let runtime = runtime();
    let drops = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(AtomicUsize::new(0));
    let wrong_thread = Arc::new(AtomicBool::new(false));
    let body = ScopeBodyDrop {
        thread: std::thread::current().id(),
        local: std::rc::Rc::new(()),
        drops: drops.clone(),
        wrong_thread: wrong_thread.clone(),
        panic_drop: true,
    };
    let body_entered = entered.clone();
    let scope = runtime.node().with_process(async move |_context| {
        std::hint::black_box(&body);
        body_entered.fetch_add(1, Ordering::Relaxed);
    });
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(scope))).is_ok());
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert_eq!(entered.load(Ordering::Relaxed), 0);
    assert!(!wrong_thread.load(Ordering::Relaxed));
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    assert_eq!(target.call_blocking(TargetCalls, TIMEOUT).unwrap(), 0);
}

#[test]
fn external_scope_admission_refusal_retires_original_body_without_entry() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let runtime = runtime_with_user_slots(Some(1));
    let keeper = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(AtomicUsize::new(0));
    let wrong_thread = Arc::new(AtomicBool::new(false));
    let body = ScopeBodyDrop {
        thread: std::thread::current().id(),
        local: std::rc::Rc::new(()),
        drops: drops.clone(),
        wrong_thread: wrong_thread.clone(),
        panic_drop: true,
    };
    let body_entered = entered.clone();
    let outcome = executor.block_on(runtime.node().with_process(async move |_context| {
        std::hint::black_box(&body);
        body_entered.fetch_add(1, Ordering::Relaxed);
    }));
    assert!(matches!(
        outcome,
        Err(dreamvm_host_runtime::ProcessScopeError::Spawn(
            dreamvm_host_runtime::SpawnError::ProcessLimitReached
        ))
    ));
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert_eq!(entered.load(Ordering::Relaxed), 0);
    assert!(!wrong_thread.load(Ordering::Relaxed));
    assert_eq!(keeper.call_blocking(TargetCalls, TIMEOUT).unwrap(), 0);
}

#[test]
fn external_scope_distinguishes_caught_exception_from_original_terminal() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for caught in [false, true] {
        let resumes = Arc::new(AtomicUsize::new(0));
        let outcome = executor.block_on(runtime.node().with_process(async |context| {
            let original = context.self_pid();
            let arguments = vec![OwnedTerm::portable_atom(atom("scope_error"))];
            let result = if caught {
                context
                    .apply_caught(atom("erlang"), atom("error"), arguments)
                    .await
            } else {
                context
                    .apply(atom("erlang"), atom("error"), arguments)
                    .await
            };
            resumes.fetch_add(1, Ordering::Relaxed);
            assert!(caught, "uncaught exception cannot resume the external body");
            let Err(dreamvm_messaging::ProcessApplyError::Exception { class, reason, .. }) = result
            else {
                panic!("caught scope exception retains its original reason");
            };
            assert_eq!(class, atom("error"));
            assert_eq!(decode_owned::<Atom>(reason), atom("scope_error"));
            let value = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(decode_owned::<Pid>(value), original);
        }));
        if caught {
            outcome.unwrap();
        } else {
            assert!(matches!(
                outcome,
                Err(dreamvm_host_runtime::ProcessScopeError::Closed)
            ));
        }
        assert_eq!(resumes.load(Ordering::Relaxed), usize::from(caught));
    }
}

struct InitRoleRequest {
    roles: (
        dreamvm_resources::Resource<ScopeOwnerProbe>,
        dreamvm_resources::Resource<ScopeOwnerProbe>,
    ),
}
impl Encode for InitRoleRequest {
    fn owned_role_count(&self) -> usize {
        self.roles.owned_role_count()
    }
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        (atom("inspect"), &self.roles).encode(context)
    }
}
impl Request for InitRoleRequest {
    type Reply = (Pid, u64);
}

#[test]
fn unpolled_init_call_retires_prepared_roles_without_dispatch_or_closing_context() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let roles = Arc::new(AtomicUsize::new(0));
    let target_pid = target.pid().clone();
    let relay = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed_async({
            let roles = roles.clone();
            move |context| {
                let (down, _never_owned) = std::sync::mpsc::channel();
                let role = || {
                    dreamvm_resources::Resource::new(ScopeOwnerProbe {
                        down: down.clone(),
                        drops: roles.clone(),
                    })
                };
                let call = context.call(
                    target_pid.clone(),
                    InitRoleRequest {
                        roles: (role(), role()),
                    },
                    TIMEOUT,
                );
                assert_eq!(
                    roles.load(Ordering::Relaxed),
                    0,
                    "prepared arguments retain both last references"
                );
                assert!(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(call))).is_ok()
                );
                assert_eq!(roles.load(Ordering::Relaxed), 2);
                let target = target_pid.clone();
                Box::pin(async move { Ok::<_, String>(Relay { target, resumed: 0 }) })
            }
        }))
        .unwrap();
    assert_eq!(target.call_blocking(TargetCalls, TIMEOUT).unwrap(), 0);
    assert_eq!(
        relay.call_blocking(Forward, TIMEOUT).unwrap(),
        (relay.pid().clone(), 42)
    );
    assert_eq!(roles.load(Ordering::Relaxed), 2);
}

#[test]
fn thread_borrowed_call_preserves_first_terminal_and_independent_source_retirement() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let request_drops = Arc::new(AtomicUsize::new(0));
    let incidents = Arc::new(AtomicUsize::new(0));
    let (release, released) = std::sync::mpsc::channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::thread({
            let target = target.pid().clone();
            let request_drops = request_drops.clone();
            let incidents = incidents.clone();
            move |mut context| {
                context.ready();
                released.recv_timeout(TIMEOUT).unwrap();
                let values = vec![20, 22];
                let result = context.call(
                    target,
                    ScopeSource {
                        values: &values,
                        local: std::rc::Rc::new(()),
                        fault: ScopeSourceFault::Drop,
                        thread: std::thread::current().id(),
                        source_drops: request_drops,
                        incident_drops: incidents,
                    },
                    TIMEOUT,
                );
                assert!(matches!(
                    result,
                    Err(dreamvm_messaging::ProcessCallError::Closed)
                ));
                assert!(context.send(context.self_pid(), 7_u64).is_err());
                Ok(())
            }
        }))
        .unwrap();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    executor
        .block_on(runtime.node().with_process(async |controller| {
            let _monitor = controller.monitor(process.pid().clone()).await.unwrap();
            release.send(()).unwrap();
            let Some(Delivery::Down { object, reason, .. }) = controller.recv::<()>().await else {
                panic!("original Thread terminal")
            };
            assert_eq!(
                object,
                dreamvm_messaging::DownObject::Pid(process.pid().clone())
            );
            assert_eq!(decode_owned::<Atom>(reason), atom("system_limit"));
        }))
        .unwrap();
    assert_eq!(request_drops.load(Ordering::Relaxed), 1);
    assert_eq!(incidents.load(Ordering::Relaxed), 0);
    assert_eq!(target.call_blocking(TargetCalls, TIMEOUT).unwrap(), 0);
}

struct DiscardedInitState(Arc<std::sync::atomic::AtomicUsize>);
impl dreamvm_host_runtime::TypedGenServer for DiscardedInitState {
    type Calls = dreamvm_host_runtime::NoMessage;
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;
}
impl Drop for DiscardedInitState {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        panic!("discarded completed initializer state");
    }
}

#[test]
fn init_call_preparation_preserves_original_source_cause_before_future_poll() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (fault, return_state) in [
        (ScopeSourceFault::Encode, false),
        (ScopeSourceFault::Drop, false),
        (ScopeSourceFault::Drop, true),
    ] {
        let runtime = runtime();
        let target = runtime
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
            .unwrap();
        let request_drops = Arc::new(AtomicUsize::new(0));
        let incidents = Arc::new(AtomicUsize::new(0));
        let states = Arc::new(AtomicUsize::new(0));
        let error = runtime
            .node()
            .spawn_service_blocking(ServiceSpec::typed_async({
                let target = target.pid().clone();
                let request_drops = request_drops.clone();
                let incidents = incidents.clone();
                let states = states.clone();
                move |context| {
                    let values = vec![20, 22];
                    let call = context.call(
                        target.clone(),
                        ScopeSource {
                            values: &values,
                            local: std::rc::Rc::new(()),
                            fault,
                            thread: std::thread::current().id(),
                            source_drops: request_drops.clone(),
                            incident_drops: incidents.clone(),
                        },
                        TIMEOUT,
                    );
                    assert_eq!(request_drops.load(Ordering::Relaxed), 1);
                    drop(values);
                    assert!(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(call)))
                            .is_ok()
                    );
                    let states = states.clone();
                    Box::pin(async move {
                        if return_state {
                            Ok(DiscardedInitState(states))
                        } else {
                            Err("later factory rejection must not replace source cause")
                        }
                    })
                }
            }))
            .unwrap_err();
        let dreamvm_host_runtime::SpawnError::InitFailed { reason } = error else {
            panic!("source cause must reach initialization: {error:?}")
        };
        assert_eq!(decode_owned::<Atom>(reason), atom("system_limit"));
        assert_eq!(request_drops.load(Ordering::Relaxed), 1);
        assert_eq!(
            incidents.load(Ordering::Relaxed),
            usize::from(matches!(fault, ScopeSourceFault::Encode))
        );
        assert_eq!(target.call_blocking(TargetCalls, TIMEOUT).unwrap(), 0);
        assert_eq!(states.load(Ordering::Relaxed), usize::from(return_state));
    }
}

struct InitCallFutureDrop(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for InitCallFutureDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
#[test]
fn borrowed_init_call_cancellation_and_vm_close_retire_the_original_future() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for vm_close in [false, true] {
        let mut runtime = Some(runtime());
        let node = runtime.as_ref().unwrap().node().clone();
        let target = node
            .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
            .unwrap();
        let sources = Arc::new(AtomicUsize::new(0));
        let bodies = Arc::new(AtomicUsize::new(0));
        let resumed = Arc::new(AtomicUsize::new(0));
        let mut spawn = Box::pin(node.spawn_service(ServiceSpec::typed_async({
            let target = target.pid().clone();
            let sources = sources.clone();
            let bodies = bodies.clone();
            let resumed = resumed.clone();
            move |context| {
                let values = vec![];
                let call = context.call(
                    target.clone(),
                    ScopePreparedRequest {
                        values: &values,
                        local: std::rc::Rc::new(()),
                        thread: std::thread::current().id(),
                        drops: sources.clone(),
                    },
                    TIMEOUT,
                );
                drop(values);
                let body = InitCallFutureDrop(bodies.clone());
                let resumed = resumed.clone();
                let target = target.clone();
                Box::pin(async move {
                    let _body = body;
                    let _ = call.await;
                    resumed.fetch_add(1, Ordering::SeqCst);
                    Relay { target, resumed: 0 }
                })
            }
        })));
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        executor.block_on(async {
            let deadline = std::time::Instant::now() + TIMEOUT;
            loop {
                tokio::select! {
                    result = &mut spawn => panic!("initialization published before waiting call: {result:?}"),
                    pending = target.call(TargetPending, TIMEOUT) => {
                        if pending.unwrap() == 1 { break; }
                    }
                }
                assert!(std::time::Instant::now() < deadline, "target never retained the original initializer alias");
                tokio::task::yield_now().await;
            }
        });
        assert_eq!(sources.load(Ordering::SeqCst), 1);
        assert_eq!(bodies.load(Ordering::SeqCst), 0);
        if vm_close {
            assert_eq!(
                runtime.take().unwrap().shutdown(),
                dreamvm_host_runtime::ShutdownOutcome::Drained
            );
            assert!(executor.block_on(spawn).is_err());
        } else {
            drop(spawn);
        }
        let deadline = std::time::Instant::now() + TIMEOUT;
        while bodies.load(Ordering::SeqCst) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "original init call future did not retire"
            );
            std::thread::yield_now();
        }
        assert_eq!(bodies.load(Ordering::SeqCst), 1);
        assert_eq!(resumed.load(Ordering::SeqCst), 0);
        if let Some(runtime) = runtime {
            assert_eq!(target.call_blocking(Release, TIMEOUT).unwrap(), 1);
            assert_eq!(target.call_blocking(TargetPending, TIMEOUT).unwrap(), 0);
            assert_eq!(
                runtime.shutdown(),
                dreamvm_host_runtime::ShutdownOutcome::Drained
            );
        }
    }
}
