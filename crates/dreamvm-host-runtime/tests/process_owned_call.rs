//! Ordinary gen_server calls and registry callbacks under the original Rust pid.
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

fn call_result<T>(result: Result<T, dreamvm_host_runtime::CallError>) -> T {
    match result {
        Ok(value) => value,
        Err(dreamvm_host_runtime::CallError::Apply(
            dreamvm_messaging::ProcessApplyError::Exception {
                class,
                reason,
                stacktrace,
            },
        )) => panic!(
            "original call exception {class:?}: {:?}, {:?}",
            dreamvm_etf::owned_to_etf(reason),
            dreamvm_etf::owned_to_etf(stacktrace)
        ),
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
    let table = dreamvm::build_bif_table();
    let mut scheduler = common::scheduler_on_node(AtomTable::default(), table.clone(), None);
    for bytes in [
        "fiber_via_registry",
        "global",
        "convergence_apply_pdict",
        "convergence_mixed_target",
    ]
    .into_iter()
    .map(dreamvm_test_fixtures::fixture_bytes)
    .chain(
        [
            "gen_server",
            "gen",
            "erlang",
            "erts_internal",
            "lists",
            "proc_lib",
        ]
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
fn registry_destination(target: Pid) -> (Atom, Atom, (Pid, (Atom, Atom))) {
    (
        atom("via"),
        atom("fiber_via_registry"),
        (target, (atom("resolver_probe"), atom("caller_state"))),
    )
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
            let (caller, sum) = context
                .call(
                    target_pid.clone(),
                    Inspect {
                        values: vec![20, 22],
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
            let (caller, sum) = context
                .call(
                    registry_destination(target_pid),
                    Inspect {
                        values: vec![17, 25],
                    },
                    TIMEOUT,
                )
                .unwrap();
            assert_eq!(caller, original);
            assert_eq!(sum, 42);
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
fn call_timeout_removes_alias_and_self_call_is_caught_without_losing_context() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let (done, completed) = std::sync::mpsc::channel();
    let process = runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let original = context.self_pid();
        let error = context.call(original.clone(), Inspect { values: vec![1] }, TIMEOUT).await.unwrap_err();
        let dreamvm_host_runtime::CallError::Apply(dreamvm_messaging::ProcessApplyError::Exception { class, reason, .. }) = error else { panic!("ordinary self-call exception"); };
        assert_eq!(class, atom("exit"));
        let reason = dreamvm_etf::owned_to_etf(reason).unwrap();
        assert!(matches!(&reason, Term::Tuple(fields) if fields[0] == Term::Atom(atom("calling_self"))), "{reason:?}");
        let error = context.call(target_pid.clone(), Inspect { values: vec![] }, Duration::from_millis(20)).await.unwrap_err();
        let dreamvm_host_runtime::CallError::Apply(dreamvm_messaging::ProcessApplyError::Exception { class, reason, .. }) = error else { panic!("ordinary reply timeout"); };
        assert_eq!(class, atom("exit"));
        let reason = dreamvm_etf::owned_to_etf(reason).unwrap();
        assert!(matches!(&reason, Term::Tuple(fields) if fields[0] == Term::Atom(atom("timeout"))), "{reason:?}");
        assert_eq!(context.call(target_pid.clone(), Release, TIMEOUT).await.unwrap(), 1);
        assert!(matches!(context.probe::<u64>().await, Err(dreamvm_host_runtime::TryRecvError::Empty)), "expired alias cannot publish late reply");
        assert_eq!(context.call(target_pid, Inspect { values: vec![42] }, TIMEOUT).await.unwrap(), (original.clone(),42));
        done.send(original).unwrap();
        Ok(())
    })).unwrap();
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
    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        Inspect { values: vec![42] }.encode_selected(context)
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
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedCallReply<(Pid, u64), Self> {
        dreamvm_host_runtime::TypedCallReply::<_, Self>::call(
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
            Box::pin(async move {
                let original = context.self_pid().clone();
                assert_eq!(
                    context
                        .call(
                            target.clone(),
                            Inspect {
                                values: vec![40, 2]
                            },
                            TIMEOUT
                        )
                        .await
                        .unwrap(),
                    (original.clone(), 42)
                );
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

#[test]
fn abandoning_a_waiting_call_closes_the_original_caller_without_stopping_target() {
    let runtime = runtime();
    let target = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<Echo>(Term::Nil))
        .unwrap();
    let target_pid = target.pid().clone();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let (done, completed) = std::sync::mpsc::channel();
    let _process=runtime.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
        let original=context.self_pid();
        context.ready();
        {
            let call=context.call(target_pid,Inspect {values:vec![]},TIMEOUT);
            tokio::pin!(call);
            tokio::select! {
                result=&mut call => panic!("waiting call returned before abandonment: {result:?}"),
                _=stopped => {}
            }
        }
        assert!(context.send(original,42_u64).is_err());
        done.send(()).unwrap();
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
    completed.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(target.call_blocking(Release, TIMEOUT).unwrap(), 1);
    assert_eq!(target.call_blocking(TargetPending, TIMEOUT).unwrap(), 0);
}

// The borrowed request deliberately carries a thread-affine value. Only its
// sealed recipe may cross a Fiber suspension.
struct BorrowedInspect<'a> {
    values: &'a Vec<u64>,
    local: std::rc::Rc<()>,
}
impl Encode for BorrowedInspect<'_> {
    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        assert_eq!(std::rc::Rc::strong_count(&self.local), 1);
        (atom("inspect"), self.values).encode_selected(context)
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
