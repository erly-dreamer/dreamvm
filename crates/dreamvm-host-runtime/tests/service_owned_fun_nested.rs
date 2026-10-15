//! Serialized service-owned funs retain their code and roots through nested BEAM.
#![cfg(feature = "beam")]
mod common;

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use dreamvm_host_runtime::{
    CallError, HandleCall, NoMessage, ProcessHandle, SchedulerRuntime, ServiceContext, ServiceSpec,
    TypedAction, TypedCallReply, TypedGenServer,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_term::Pid;
use erly_etf::Term;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(5);
static TEST_LOCK: Mutex<()> = Mutex::new(());
static NATIVE_ENTERED: AtomicUsize = AtomicUsize::new(0);
static NATIVE_RESUMED: AtomicUsize = AtomicUsize::new(0);
static NATIVE_DROPPED: AtomicUsize = AtomicUsize::new(0);
static SERVICE_RESUMED: AtomicUsize = AtomicUsize::new(0);
static CONTINUATION_DROPPED: AtomicUsize = AtomicUsize::new(0);
static STATE_DROPPED: AtomicUsize = AtomicUsize::new(0);
static TERMINATED: AtomicUsize = AtomicUsize::new(0);
static WRONG_THREAD: AtomicBool = AtomicBool::new(false);
static EARLY_DROP: AtomicBool = AtomicBool::new(false);
static CALLBACK_PID: Mutex<Option<Pid>> = Mutex::new(None);
thread_local! { static IN_CALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).unwrap()
}
fn portable(value: OwnedTerm) -> Term {
    dreamvm_etf::owned_to_etf(value).unwrap()
}

struct CallbackGuard;
impl Drop for CallbackGuard {
    fn drop(&mut self) {
        IN_CALLBACK.with(|active| active.set(false));
    }
}
struct NativeFrame(std::thread::ThreadId);
impl Drop for NativeFrame {
    fn drop(&mut self) {
        WRONG_THREAD.fetch_or(self.0 != std::thread::current().id(), Ordering::SeqCst);
        EARLY_DROP.fetch_or(IN_CALLBACK.with(std::cell::Cell::get), Ordering::SeqCst);
        NATIVE_DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}
#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_fun_second_bridge",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn nested_service_fun_bridge<'call>(
    caller: &Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    assert!(!IN_CALLBACK.with(|active| active.replace(true)));
    let _callback = CallbackGuard;
    assert_eq!(
        args.with_term_ref(0, |term| term.as_atom().unwrap())
            .unwrap(),
        Some(atom("undefined"))
    );
    *CALLBACK_PID.lock().unwrap() = Some(caller.clone());
    NATIVE_ENTERED.fetch_add(1, Ordering::SeqCst);
    let frame = NativeFrame(std::thread::current().id());
    process
        .apply(
            call,
            args,
            atom("convergence_apply_mailbox"),
            atom("take_wait_started"),
            vec![OwnedTerm::portable_atom(atom("nested_fun_release"))],
            move |result| {
                NATIVE_RESUMED.fetch_add(1, Ordering::SeqCst);
                let reply =
                    dreamvm_error::resume::return_owned(result.expect("nested receiver returns"));
                drop(frame);
                reply
            },
        )
        .expect("one real nested BEAM receiver")
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct Prepare;
impl Request for Prepare {
    type Reply = Pid;
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct Invoke;
impl Request for Invoke {
    type Reply = Pid;
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct Status;
impl Request for Status {
    type Reply = u64;
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct Stop;
impl Request for Stop {
    type Reply = Pid;
}
#[derive(Debug, PartialEq, Eq, Decode)]
enum Info {
    UnreadBeforePolicy,
    Started(Atom),
}

#[derive(Default)]
struct State {
    fun: Option<OwnedTerm>,
    resumed: u64,
    seen: Vec<Info>,
}
impl State {
    fn assert_mail(&self) {
        assert_eq!(
            self.seen,
            [
                Info::UnreadBeforePolicy,
                Info::Started(atom("nested_fun_release"))
            ]
        );
    }
}
impl Drop for State {
    fn drop(&mut self) {
        STATE_DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}
struct Continuation;
impl Drop for Continuation {
    fn drop(&mut self) {
        CONTINUATION_DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}
fn check_fun_result(result: OwnedTerm, pid: erly_symbols::Pid) {
    assert_eq!(
        portable(result),
        Term::Tuple(vec![
            Term::Pid(pid),
            Term::SmallInteger(42),
            Term::Atom(atom("after_second")),
            Term::Tuple(vec![
                Term::Atom(atom("fun_capture")),
                Term::List {
                    elements: (1..=256)
                        .map(|n| if n < 256 {
                            Term::SmallInteger(n as u8)
                        } else {
                            Term::Integer(n)
                        })
                        .collect(),
                    tail: Box::new(Term::Nil),
                }
            ]),
        ])
    );
}
impl HandleCall<Prepare> for State {
    fn handle_call(&mut self, _: Prepare, _: &mut ServiceContext<'_>) -> TypedCallReply<Pid, Self> {
        TypedCallReply::<_, Self>::apply(
            atom("convergence_mixed_target"),
            atom("cached_policy_fun"),
            vec![],
            |state, result, context| {
                assert!(state.fun.replace(result.unwrap()).is_none());
                TypedCallReply::Reply(context.self_pid().clone())
            },
        )
    }
}
impl HandleCall<Invoke> for State {
    fn handle_call(
        &mut self,
        _: Invoke,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Pid, Self> {
        context.send_self(atom("unread_before_policy")).unwrap();
        let capture = Continuation;
        TypedCallReply::<_, Self>::apply_fun(
            self.fun.take().unwrap(),
            vec![],
            move |_, result, context| {
                check_fun_result(result.unwrap(), context.self_pid().to_erly());
                TypedCallReply::<_, Self>::apply(
                    atom("convergence_apply_pdict"),
                    atom("read"),
                    vec![OwnedTerm::portable_atom(atom("nested_fun_state"))],
                    move |state, result, context| {
                        assert_eq!(portable(result.unwrap()), Term::Atom(atom("after_second")));
                        SERVICE_RESUMED.fetch_add(1, Ordering::SeqCst);
                        state.resumed += 1;
                        drop(capture);
                        TypedCallReply::Reply(context.self_pid().clone())
                    },
                )
            },
        )
    }
}
impl HandleCall<Status> for State {
    fn handle_call(&mut self, _: Status, _: &mut ServiceContext<'_>) -> TypedCallReply<u64, Self> {
        self.assert_mail();
        TypedCallReply::Reply(self.resumed)
    }
}
impl HandleCall<Stop> for State {
    fn handle_call(
        &mut self,
        _: Stop,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Pid, Self> {
        TypedCallReply::stop(
            context.self_pid().clone(),
            OwnedTerm::portable_atom(atom("normal")),
        )
    }
}
impl TypedGenServer for State {
    type Calls = dreamvm_host_runtime::calls![Prepare, Invoke, Status, Stop];
    type Cast = NoMessage;
    type Info = Info;
    fn handle_info(&mut self, info: Info, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        self.seen.push(info);
        TypedAction::Continue
    }
    fn terminate(self, _: OwnedTerm, _: &mut ServiceContext<'_>) {
        TERMINATED.fetch_add(1, Ordering::SeqCst);
    }
}

struct Raw;
impl dreamvm_host_runtime::raw_gen_server::GenServer for Raw {
    type State = State;
    fn init(_: Term) -> Result<State, Term> {
        Ok(State::default())
    }
    fn handle_call(
        mut state: State,
        call: dreamvm_host_runtime::raw_gen_server::Call,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::CallReply<State> {
        use dreamvm_host_runtime::raw_gen_server::CallReply;
        let Term::Tuple(ref fields) = call.request else {
            panic!("tagged service request")
        };
        let Term::Atom(tag) = &fields[0] else {
            panic!("service request tag")
        };
        match tag.as_str() {
            "prepare" => CallReply::apply(
                state,
                atom("convergence_mixed_target"),
                atom("cached_policy_fun"),
                vec![],
                move |mut state, result, context| {
                    assert!(state.fun.replace(result.unwrap()).is_none());
                    call.reply(Term::Pid(context.self_pid()), state)
                },
            ),
            "invoke" => {
                context
                    .send_self(Term::Atom(atom("unread_before_policy")))
                    .unwrap();
                let capture = Continuation;
                let fun = state.fun.take().unwrap();
                CallReply::apply_fun(state, fun, vec![], move |state, result, context| {
                    check_fun_result(result.unwrap(), context.self_pid());
                    CallReply::apply(
                        state,
                        atom("convergence_apply_pdict"),
                        atom("read"),
                        vec![OwnedTerm::portable_atom(atom("nested_fun_state"))],
                        move |mut state, result, context| {
                            assert_eq!(portable(result.unwrap()), Term::Atom(atom("after_second")));
                            SERVICE_RESUMED.fetch_add(1, Ordering::SeqCst);
                            state.resumed += 1;
                            drop(capture);
                            call.reply(Term::Pid(context.self_pid()), state)
                        },
                    )
                })
            }
            "status" => {
                state.assert_mail();
                call.reply(Term::SmallInteger(state.resumed as u8), state)
            }
            "stop" => call.stop(
                Term::Pid(context.self_pid()),
                Term::Atom(atom("normal")),
                state,
            ),
            _ => panic!("unexpected request"),
        }
    }
    fn handle_cast(
        state: State,
        _: Term,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<State> {
        dreamvm_host_runtime::raw_gen_server::Action::Continue { state }
    }
    fn handle_info(
        mut state: State,
        info: Term,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<State> {
        state.seen.push(match &info {
            Term::Atom(tag) if *tag == atom("unread_before_policy") => Info::UnreadBeforePolicy,
            Term::Tuple(fields)
                if fields.as_slice()
                    == [
                        Term::Atom(atom("started")),
                        Term::Atom(atom("nested_fun_release")),
                    ] =>
            {
                Info::Started(atom("nested_fun_release"))
            }
            other => panic!("unexpected service mail: {other:?}"),
        });
        dreamvm_host_runtime::raw_gen_server::Action::Continue { state }
    }
    fn terminate(_: Term, _: State, _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>) {
        TERMINATED.fetch_add(1, Ordering::SeqCst);
    }
}

fn runtime() -> SchedulerRuntime {
    let mut scheduler = common::scheduler_on_node(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
        None,
    );
    for name in [
        "convergence_mixed_target",
        "convergence_apply_identity",
        "convergence_apply_mailbox",
        "convergence_apply_pdict",
        "otp/lists",
        "otp/erlang",
        "otp/erts_internal",
    ] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
        let module = dreamvm_ir::lower(&repr, &dreamvm_bif_erlang::BifTable::new()).unwrap();
        scheduler
            .activate_portable_module(std::sync::Arc::new(module))
            .unwrap();
    }
    SchedulerRuntime::spawn(scheduler).unwrap()
}
#[derive(Clone, Copy)]
enum Home {
    Typed,
    Raw,
}
#[derive(Clone, Copy)]
enum Finish {
    Return,
    CallerTimeout,
    Kill,
    VmClose,
}
fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "actual service transition did not complete"
        );
        std::thread::yield_now();
    }
}
fn run(home: Home, finish: Finish) {
    let _serial = TEST_LOCK.lock().unwrap();
    for counter in [
        &NATIVE_ENTERED,
        &NATIVE_RESUMED,
        &NATIVE_DROPPED,
        &SERVICE_RESUMED,
        &CONTINUATION_DROPPED,
        &STATE_DROPPED,
        &TERMINATED,
    ] {
        counter.store(0, Ordering::SeqCst);
    }
    WRONG_THREAD.store(false, Ordering::SeqCst);
    EARLY_DROP.store(false, Ordering::SeqCst);
    *CALLBACK_PID.lock().unwrap() = None;
    let mut runtime = Some(runtime());
    let node = runtime.as_ref().unwrap().node().clone();
    let spec = match home {
        Home::Typed => ServiceSpec::typed(State::default),
        Home::Raw => ServiceSpec::gen_server::<Raw>(Term::Nil),
    };
    let service: ProcessHandle = node.spawn_service_blocking(spec).unwrap();
    assert_eq!(
        service.call_blocking(Prepare, TIMEOUT).unwrap(),
        *service.pid()
    );
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    executor
        .block_on(node.with_process(async |controller| {
            controller
                .send(
                    controller.self_pid(),
                    dreamvm_nif::Bytes::copy_from_slice(dreamvm_test_fixtures::fixture_bytes(
                        "convergence_mixed_target_v2",
                    )),
                )
                .unwrap();
            let bytes = controller
                .apply(
                    atom("convergence_apply_identity"),
                    atom("binary_from_mail"),
                    vec![],
                )
                .await
                .unwrap();
            let loaded = controller
                .apply(
                    atom("convergence_apply_identity"),
                    atom("nested_load_binary"),
                    vec![bytes],
                )
                .await
                .unwrap();
            assert_eq!(
                portable(loaded),
                Term::Tuple(vec![
                    Term::Atom(atom("module")),
                    Term::Atom(atom("convergence_mixed_target"))
                ])
            );
        }))
        .unwrap();
    let calling = service.clone();
    let timeout = if matches!(finish, Finish::CallerTimeout) {
        Duration::from_millis(100)
    } else {
        TIMEOUT
    };
    let mut reply = Some(std::thread::spawn(move || {
        calling.call_blocking(Invoke, timeout)
    }));
    wait_until(|| {
        service
            .summary_blocking()
            .unwrap()
            .is_some_and(|summary| summary.status == "waiting" && summary.message_queue_len == 2)
            && NATIVE_ENTERED.load(Ordering::SeqCst) == 1
    });
    assert_eq!(*CALLBACK_PID.lock().unwrap(), Some(service.pid().clone()));
    assert_eq!(NATIVE_RESUMED.load(Ordering::SeqCst), 0);
    assert_eq!(SERVICE_RESUMED.load(Ordering::SeqCst), 0);
    assert_eq!(NATIVE_DROPPED.load(Ordering::SeqCst), 0);
    executor
        .block_on(node.with_process(async |controller| {
            controller
                .send(
                    controller.self_pid(),
                    (atom("service_gc_target"), service.pid().clone()),
                )
                .unwrap();
            let target = controller
                .apply(
                    atom("convergence_apply_mailbox"),
                    atom("take_wait"),
                    vec![OwnedTerm::portable_atom(atom("service_gc_target"))],
                )
                .await
                .unwrap();
            let collected = controller
                .apply(atom("erlang"), atom("garbage_collect"), vec![target])
                .await
                .unwrap();
            assert_eq!(portable(collected), Term::Atom(atom("true")));
            controller
                .send(controller.self_pid(), service.pid().clone())
                .unwrap();
            let old = controller
                .apply(
                    atom("convergence_apply_identity"),
                    atom("nested_check_process_code"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(portable(old), Term::Atom(atom("true")));
            let purge = controller
                .apply(
                    atom("convergence_apply_identity"),
                    atom("nested_soft_purge"),
                    vec![],
                )
                .await
                .unwrap();
            assert_eq!(portable(purge), Term::Atom(atom("false")));
        }))
        .unwrap();
    match finish {
        Finish::Return | Finish::CallerTimeout => {
            if matches!(finish, Finish::CallerTimeout) {
                assert!(matches!(
                    reply.take().unwrap().join().unwrap(),
                    Err(CallError::Timeout)
                ));
            }
            service
                .send_blocking((atom("nested_fun_release"), 42_u64))
                .unwrap();
            if matches!(finish, Finish::Return) {
                assert_eq!(
                    reply.take().unwrap().join().unwrap().unwrap(),
                    *service.pid()
                );
            }
            assert_eq!(service.call_blocking(Status, TIMEOUT).unwrap(), 1);
            assert_eq!(
                service
                    .summary_blocking()
                    .unwrap()
                    .unwrap()
                    .message_queue_len,
                0
            );
            executor
                .block_on(node.with_process(async |controller| {
                    let purge = controller
                        .apply(
                            atom("convergence_apply_identity"),
                            atom("nested_soft_purge"),
                            vec![],
                        )
                        .await
                        .unwrap();
                    assert_eq!(portable(purge), Term::Atom(atom("true")));
                }))
                .unwrap();
            assert_eq!(
                service.call_blocking(Stop, TIMEOUT).unwrap(),
                *service.pid()
            );
        }
        Finish::Kill => {
            executor
                .block_on(node.with_process(async |controller| {
                    let _monitor = controller.monitor(service.pid().clone()).await.unwrap();
                    controller
                        .exit(service.pid().clone(), atom("kill"))
                        .await
                        .unwrap();
                    let Some(dreamvm_messaging::Delivery::Down { object, reason, .. }) =
                        controller.recv::<Atom>().await
                    else {
                        panic!("original service monitor")
                    };
                    assert_eq!(
                        object,
                        dreamvm_messaging::DownObject::Pid(service.pid().clone())
                    );
                    assert_eq!(portable(reason), Term::Atom(atom("killed")));
                }))
                .unwrap();
            let Err(CallError::ServerDown(reason)) = reply.take().unwrap().join().unwrap() else {
                panic!("the original service call observes its kill reason");
            };
            assert_eq!(portable(reason), Term::Atom(atom("killed")));
        }
        Finish::VmClose => {
            assert_eq!(
                runtime.take().unwrap().shutdown(),
                dreamvm_host_runtime::ShutdownOutcome::Drained
            );
            assert!(matches!(
                reply.take().unwrap().join().unwrap(),
                Err(CallError::VmStopped | CallError::ServerDown(_))
            ));
        }
    }
    wait_until(|| {
        STATE_DROPPED.load(Ordering::SeqCst) == 1
            && NATIVE_DROPPED.load(Ordering::SeqCst) == 1
            && CONTINUATION_DROPPED.load(Ordering::SeqCst) == 1
    });
    let returned = usize::from(matches!(finish, Finish::Return | Finish::CallerTimeout));
    assert_eq!(NATIVE_RESUMED.load(Ordering::SeqCst), returned);
    assert_eq!(SERVICE_RESUMED.load(Ordering::SeqCst), returned);
    assert!(!WRONG_THREAD.load(Ordering::SeqCst));
    assert!(!EARLY_DROP.load(Ordering::SeqCst));
    if matches!(finish, Finish::Kill) {
        assert_eq!(TERMINATED.load(Ordering::SeqCst), 0);
    }
    if returned == 1 {
        assert_eq!(TERMINATED.load(Ordering::SeqCst), 1);
    }
    if let Some(runtime) = runtime {
        assert_eq!(
            runtime.shutdown(),
            dreamvm_host_runtime::ShutdownOutcome::Drained
        );
    }
    assert_eq!(STATE_DROPPED.load(Ordering::SeqCst), 1);
    assert_eq!(NATIVE_DROPPED.load(Ordering::SeqCst), 1);
    assert_eq!(CONTINUATION_DROPPED.load(Ordering::SeqCst), 1);
}
#[test]
fn typed_owned_fun_returns_through_nested_current_code() {
    run(Home::Typed, Finish::Return);
}
#[test]
fn raw_owned_fun_returns_through_nested_current_code() {
    run(Home::Raw, Finish::Return);
}
#[test]
fn typed_caller_timeout_keeps_nested_service_fun_alive() {
    run(Home::Typed, Finish::CallerTimeout);
}
#[test]
fn raw_caller_timeout_keeps_nested_service_fun_alive() {
    run(Home::Raw, Finish::CallerTimeout);
}
#[test]
fn typed_kill_retires_nested_service_fun_without_resume() {
    run(Home::Typed, Finish::Kill);
}
#[test]
fn raw_kill_retires_nested_service_fun_without_resume() {
    run(Home::Raw, Finish::Kill);
}
#[test]
fn typed_vm_close_retires_nested_service_fun_without_resume() {
    run(Home::Typed, Finish::VmClose);
}
#[test]
fn raw_vm_close_retires_nested_service_fun_without_resume() {
    run(Home::Raw, Finish::VmClose);
}
