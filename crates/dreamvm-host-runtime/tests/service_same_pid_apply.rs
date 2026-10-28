//! Real loaded BEAM calls from serialized typed and raw service callbacks.
#![cfg(feature = "beam")]
mod common;

use std::{sync::Arc, time::Duration};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    HandleCall, NoMessage, SchedulerRuntime, ServiceContext, ServiceSpec, TypedAction,
    TypedCallReply, TypedGenServer,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{
    Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession, OwnedTerm,
};
use dreamvm_term::Pid;
use erly_etf::Term;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(5);

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).unwrap()
}

fn decode_owned<T: Decode>(source: OwnedTerm) -> T {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        session = match session.resume(128) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve result cursor")),
            OwnedDecodeProgress::Ready { value, .. } => return value,
            _ => panic!("decode actual owned result"),
        };
    }
}

fn runtime() -> SchedulerRuntime {
    runtime_with_modules(
        &[
            "convergence_apply_identity",
            "convergence_apply_exception",
            "convergence_apply_mailbox",
        ],
        &[],
    )
}

fn runtime_with_modules(local: &[&str], otp: &[&str]) -> SchedulerRuntime {
    let mut scheduler = common::scheduler_on_node(AtomTable::default(), BifTable::new(), None);
    for bytes in local
        .iter()
        .map(|name| dreamvm_test_fixtures::fixture_bytes(name))
        .chain(
            otp.iter()
                .map(|name| dreamvm_test_fixtures::otp_fixture_bytes(name).unwrap()),
        )
    {
        let repr = dreamvm_loader::parse_beam(bytes).unwrap();
        let module = dreamvm_ir::lower(&repr, &BifTable::new()).unwrap();
        scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
    }
    SchedulerRuntime::spawn(scheduler).unwrap()
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct ApplySelf;
impl Request for ApplySelf {
    type Reply = Pid;
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct Calls;
impl Request for Calls {
    type Reply = u64;
}

#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply(u64)]
struct EchoRequest(u64);

#[derive(Decode, Encode)]
#[term(tuple)]
struct StartTypedRequest;

#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply(u64)]
struct ReadRawRequest;

struct EchoService;
impl TypedGenServer for EchoService {
    type Calls = EchoRequest;
    type Cast = NoMessage;
    type Info = NoMessage;
}
impl HandleCall<EchoRequest> for EchoService {
    fn handle_call(
        &mut self,
        request: EchoRequest,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(request.0 + 1)
    }
}

struct TypedRequestAction {
    result: u64,
}
impl TypedGenServer for TypedRequestAction {
    type Calls = Calls;
    type Cast = NoMessage;
    type Info = StartTypedRequest;

    fn handle_info(
        &mut self,
        _: StartTypedRequest,
        context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        TypedAction::call(
            context,
            atom("resident_action_echo"),
            EchoRequest(40),
            TIMEOUT,
            |state: &mut Self, result, _| {
                state.result = result.expect("typed action request succeeds");
                TypedAction::Continue
            },
        )
    }
}
impl HandleCall<Calls> for TypedRequestAction {
    fn handle_call(&mut self, _: Calls, _: &mut ServiceContext<'_>) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(self.result)
    }
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct ImportedSelf;
impl Request for ImportedSelf {
    type Reply = Pid;
}

#[dreamvm_nif::beam_module("convergence_apply_identity")]
mod imported_identity {
    #[import(process)]
    pub(super) fn target_self() -> Pid;
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct ImportedError;
impl Request for ImportedError {
    type Reply = Pid;
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct ImportedCompound;
impl Request for ImportedCompound {
    type Reply = Pid;
}

#[dreamvm_nif::beam_module("convergence_apply_exception")]
mod imported_exception {
    #[import(process)]
    pub(super) fn raise_error() -> Pid;
}

struct BorrowedImportNumbers<'a>(&'a std::rc::Rc<Vec<u64>>);
impl Encode for BorrowedImportNumbers<'_> {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_nif::__private::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
    {
        Encode::encode(self.0.as_ref(), context)
    }
}
#[dreamvm_nif::beam_module("convergence_apply_pdict")]
mod imported_dictionary {
    #[import(process)]
    pub(super) fn write(key: Atom, value: BorrowedImportNumbers<'_>) -> Atom;
    #[import(process)]
    pub(super) fn read(key: Atom) -> Vec<u64>;
}
#[dreamvm_nif::beam_module("convergence_mixed_target")]
mod imported_gc {
    #[import(process)]
    pub(super) fn gc_then_self() -> Pid;
}
#[dreamvm_nif::beam_module("convergence_apply_mailbox")]
mod imported_mailbox {
    #[import(process)]
    pub(super) fn take(tag: Atom) -> u64;
    #[import(process)]
    pub(super) fn take_wait_started(tag: Atom) -> u64;
}

struct TypedService {
    calls: u64,
}

impl HandleCall<ApplySelf> for TypedService {
    fn handle_call(
        &mut self,
        _: ApplySelf,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Pid, Self> {
        TypedCallReply::<_, Self>::apply(
            atom("convergence_apply_identity"),
            atom("target_self"),
            vec![],
            |state, result, _| {
                state.calls += 1;
                TypedCallReply::Reply(decode_owned(result.unwrap()))
            },
        )
    }
}

impl HandleCall<ImportedSelf> for TypedService {
    fn handle_call(
        &mut self,
        _: ImportedSelf,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Pid, Self> {
        let call = imported_identity::target_self_prepare(context).unwrap();
        TypedCallReply::<_, Self>::import(call, |state, result, context| {
            let pid = result.unwrap();
            assert_eq!(&pid, context.self_pid());
            state.calls += 1;
            TypedCallReply::Reply(pid)
        })
    }
}

impl HandleCall<ImportedError> for TypedService {
    fn handle_call(
        &mut self,
        _: ImportedError,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Pid, Self> {
        let call = imported_exception::raise_error_prepare(context).unwrap();
        TypedCallReply::<_, Self>::import(call, |state, result, context| {
            let Err(dreamvm_nif::ImportError::Raised(exception)) = result else {
                panic!("exact caught import exception")
            };
            assert_eq!(exception.class, dreamvm_nif::ExceptionClass::Error);
            assert_eq!(decode_owned::<Atom>(exception.reason), atom("boom"));
            state.calls += 1;
            TypedCallReply::Reply(context.self_pid().clone())
        })
    }
}

impl HandleCall<ImportedCompound> for TypedService {
    fn handle_call(
        &mut self,
        _: ImportedCompound,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Pid, Self> {
        let numbers = std::rc::Rc::new((1..=256).collect::<Vec<u64>>());
        let call = imported_dictionary::write_prepare(
            context,
            atom("generated_values"),
            BorrowedImportNumbers(&numbers),
        )
        .unwrap();
        let expected = std::rc::Rc::try_unwrap(numbers).unwrap();
        context
            .send_self((atom("generated_unread"), 7_u64))
            .unwrap();
        TypedCallReply::<_, Self>::import(call, move |_, result, context| {
            assert_eq!(result.unwrap(), atom("undefined"));
            let call = imported_gc::gc_then_self_prepare(context).unwrap();
            TypedCallReply::<_, Self>::import(call, move |_, result, context| {
                assert_eq!(result.unwrap(), *context.self_pid());
                let call =
                    imported_dictionary::read_prepare(context, atom("generated_values")).unwrap();
                TypedCallReply::<_, Self>::import(call, move |_, result, context| {
                    assert_eq!(result.unwrap(), expected);
                    let call =
                        imported_mailbox::take_prepare(context, atom("generated_unread")).unwrap();
                    TypedCallReply::<_, Self>::import(call, |state, result, context| {
                        assert_eq!(result.unwrap(), 7);
                        state.calls += 1;
                        TypedCallReply::Reply(context.self_pid().clone())
                    })
                })
            })
        })
    }
}

impl HandleCall<Calls> for TypedService {
    fn handle_call(&mut self, _: Calls, _: &mut ServiceContext<'_>) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(self.calls)
    }
}

impl TypedGenServer for TypedService {
    type Calls = dreamvm_host_runtime::calls![
        ApplySelf,
        ImportedSelf,
        ImportedError,
        ImportedCompound,
        Calls
    ];
    type Cast = NoMessage;
    type Info = NoMessage;
}

#[test]
fn typed_call_applies_as_its_service_and_resumes_original_state() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| TypedService { calls: 0 }))
        .unwrap();
    for calls in 1..=2 {
        let returned = service.call_blocking(ApplySelf, TIMEOUT).unwrap();
        assert_eq!(returned, *service.pid());
        assert_eq!(service.call_blocking(Calls, TIMEOUT).unwrap(), calls);
    }
}

struct RawService;
impl dreamvm_host_runtime::raw_gen_server::GenServer for RawService {
    type State = u64;

    fn init(_: Term) -> Result<Self::State, Term> {
        Ok(0)
    }

    fn handle_call(
        state: Self::State,
        call: dreamvm_host_runtime::raw_gen_server::Call,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::CallReply<Self::State> {
        use dreamvm_host_runtime::raw_gen_server::CallReply;
        if matches!(&call.request, Term::Tuple(fields) if fields.first() == Some(&Term::Atom(atom("calls"))))
        {
            return call.reply(Term::SmallInteger(state as u8), state);
        }
        if matches!(&call.request, Term::Tuple(fields) if fields.first()==Some(&Term::Atom(atom("imported_self"))))
        {
            let prepared = imported_identity::target_self_prepare(context).unwrap();
            return CallReply::import(state, prepared, move |state, result, context| {
                let pid = result.unwrap();
                assert_eq!(pid.to_erly(), context.self_pid());
                call.reply(Term::Pid(pid.to_erly()), state + 1)
            });
        }
        if matches!(&call.request, Term::Tuple(fields) if fields.first()==Some(&Term::Atom(atom("imported_error"))))
        {
            let prepared = imported_exception::raise_error_prepare(context).unwrap();
            return CallReply::import(state, prepared, move |state, result, context| {
                let Err(dreamvm_nif::ImportError::Raised(exception)) = result else {
                    panic!("exact raw import exception")
                };
                assert_eq!(exception.class, dreamvm_nif::ExceptionClass::Error);
                assert_eq!(decode_owned::<Atom>(exception.reason), atom("boom"));
                call.reply(Term::Pid(context.self_pid()), state + 1)
            });
        }
        CallReply::apply(
            state,
            atom("convergence_apply_identity"),
            atom("target_self"),
            vec![],
            move |state, result, _| {
                call.reply(
                    dreamvm_etf::owned_to_etf(result.unwrap()).unwrap(),
                    state + 1,
                )
            },
        )
    }

    fn handle_cast(
        state: Self::State,
        _: Term,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        dreamvm_host_runtime::raw_gen_server::Action::Continue { state }
    }

    fn handle_info(
        state: Self::State,
        _: Term,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        dreamvm_host_runtime::raw_gen_server::Action::Continue { state }
    }
}

#[test]
fn raw_call_retains_its_reply_capability_across_same_pid_apply() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawService>(Term::Nil))
        .unwrap();
    for calls in 1..=2 {
        let returned = service.call_blocking(ApplySelf, TIMEOUT).unwrap();
        assert_eq!(returned, *service.pid());
        assert_eq!(service.call_blocking(Calls, TIMEOUT).unwrap(), calls);
    }
}

struct RawRequestAction;
impl dreamvm_host_runtime::raw_gen_server::GenServer for RawRequestAction {
    type State = u64;

    fn init(_: Term) -> Result<Self::State, Term> {
        Ok(0)
    }

    fn handle_call(
        state: Self::State,
        call: dreamvm_host_runtime::raw_gen_server::Call,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::CallReply<Self::State> {
        call.reply(
            Term::Integer(i32::try_from(state).expect("service counter fits an ETF integer")),
            state,
        )
    }

    fn handle_cast(
        state: Self::State,
        _: Term,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        dreamvm_host_runtime::raw_gen_server::Action::Continue { state }
    }

    fn handle_info(
        state: Self::State,
        message: Term,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        if message == Term::Atom(atom("start_request")) {
            dreamvm_host_runtime::raw_gen_server::Action::call(
                state,
                context,
                atom("resident_action_echo"),
                EchoRequest(51),
                TIMEOUT,
                |_, result, _| dreamvm_host_runtime::raw_gen_server::Action::Continue {
                    state: result.expect("raw action request succeeds"),
                },
            )
        } else {
            dreamvm_host_runtime::raw_gen_server::Action::Continue { state }
        }
    }
}

#[test]
fn typed_and_raw_service_actions_resume_after_same_pid_requests() {
    let runtime = runtime();
    runtime
        .node()
        .spawn_service_blocking(
            ServiceSpec::typed(|| EchoService).registered(atom("resident_action_echo")),
        )
        .unwrap();

    let typed = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| TypedRequestAction { result: 0 }))
        .unwrap();
    typed.send_blocking(StartTypedRequest).unwrap();
    assert_eq!(typed.call_blocking(Calls, TIMEOUT).unwrap(), 41);

    let raw = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawRequestAction>(Term::Nil))
        .unwrap();
    raw.send_blocking(atom("start_request")).unwrap();
    assert_eq!(raw.call_blocking(ReadRawRequest, TIMEOUT).unwrap(), 52);
}

#[test]
fn generated_service_imports_resume_typed_state_and_original_raw_reply() {
    let runtime = runtime();
    let typed = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| TypedService { calls: 0 }))
        .unwrap();
    let raw = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawService>(Term::Nil))
        .unwrap();
    for calls in 1..=2 {
        assert_eq!(
            typed.call_blocking(ImportedSelf, TIMEOUT).unwrap(),
            *typed.pid()
        );
        assert_eq!(typed.call_blocking(Calls, TIMEOUT).unwrap(), calls);
        assert_eq!(
            raw.call_blocking(ImportedSelf, TIMEOUT).unwrap(),
            *raw.pid()
        );
        assert_eq!(raw.call_blocking(Calls, TIMEOUT).unwrap(), calls);
    }
    assert_eq!(
        typed.call_blocking(ImportedError, TIMEOUT).unwrap(),
        *typed.pid()
    );
    assert_eq!(
        raw.call_blocking(ImportedError, TIMEOUT).unwrap(),
        *raw.pid()
    );
    assert_eq!(
        typed.call_blocking(ImportedSelf, TIMEOUT).unwrap(),
        *typed.pid()
    );
    assert_eq!(
        raw.call_blocking(ImportedSelf, TIMEOUT).unwrap(),
        *raw.pid()
    );
    assert_eq!(typed.call_blocking(Calls, TIMEOUT).unwrap(), 4);
    assert_eq!(raw.call_blocking(Calls, TIMEOUT).unwrap(), 4);
}

#[test]
fn generated_service_imports_seal_non_send_sources_and_keep_roots_through_gc() {
    let runtime = runtime_with_modules(
        &[
            "convergence_apply_pdict",
            "convergence_mixed_target",
            "convergence_apply_mailbox",
        ],
        &["erlang"],
    );
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| TypedService { calls: 0 }))
        .unwrap();
    assert_eq!(
        service.call_blocking(ImportedCompound, TIMEOUT).unwrap(),
        *service.pid()
    );
    assert_eq!(service.call_blocking(Calls, TIMEOUT).unwrap(), 1);
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct ImportProgress;
impl Request for ImportProgress {
    type Reply = u64;
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct ImportedReceive;
impl Request for ImportedReceive {
    type Reply = u64;
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct Wait;
impl Request for Wait {
    type Reply = Pid;
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct Caught;
impl Request for Caught {
    type Reply = Pid;
}

struct SerializedService {
    resumed: u64,
    seen: Vec<Atom>,
}
impl HandleCall<Wait> for SerializedService {
    fn handle_call(
        &mut self,
        _: Wait,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Pid, Self> {
        context.send_self(atom("left_first")).unwrap();
        context.send_self(atom("left_second")).unwrap();
        TypedCallReply::<_, Self>::apply(
            atom("convergence_apply_identity"),
            atom("receiving_fun"),
            vec![],
            |_, result, _| {
                TypedCallReply::<_, Self>::apply_fun(result.unwrap(), vec![], |state, result, _| {
                    state.resumed += 1;
                    TypedCallReply::Reply(decode_owned(result.unwrap()))
                })
            },
        )
    }
}
impl HandleCall<ImportProgress> for SerializedService {
    fn handle_call(
        &mut self,
        _: ImportProgress,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(self.resumed)
    }
}

impl HandleCall<ImportedReceive> for SerializedService {
    fn handle_call(
        &mut self,
        _: ImportedReceive,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        let call = imported_mailbox::take_wait_started_prepare(context, atom("generated_release"))
            .unwrap();
        TypedCallReply::<_, Self>::import(call, |state, result, _| {
            state.resumed += 1;
            TypedCallReply::Reply(result.unwrap())
        })
    }
}

impl HandleCall<Caught> for SerializedService {
    fn handle_call(&mut self, _: Caught, _: &mut ServiceContext<'_>) -> TypedCallReply<Pid, Self> {
        TypedCallReply::<_, Self>::apply_caught(
            atom("convergence_apply_exception"),
            atom("raise_error"),
            vec![],
            |state, result, context| {
                match result {
                    Err(dreamvm_host_runtime::ProcessApplyError::Exception {
                        class,
                        reason,
                        stacktrace,
                    }) => {
                        assert_eq!(class, atom("error"));
                        assert_eq!(decode_owned::<Atom>(reason), atom("boom"));
                        assert!(
                            matches!(dreamvm_etf::owned_to_etf(stacktrace).unwrap(),Term::List { ref elements, .. } if !elements.is_empty())
                        );
                    }
                    other => panic!("expected actual BEAM exception: {other:?}"),
                }
                state.resumed += 1;
                TypedCallReply::Reply(context.self_pid().clone())
            },
        )
    }
}
impl HandleCall<Calls> for SerializedService {
    fn handle_call(&mut self, _: Calls, _: &mut ServiceContext<'_>) -> TypedCallReply<u64, Self> {
        assert_eq!(
            self.seen,
            [atom("left_first"), atom("left_second"), atom("fun_started")]
        );
        TypedCallReply::Reply(self.resumed)
    }
}
impl TypedGenServer for SerializedService {
    type Calls = dreamvm_host_runtime::calls![Wait, Caught, Calls, ImportedReceive, ImportProgress];
    type Cast = NoMessage;
    type Info = Atom;
    fn handle_info(
        &mut self,
        value: Atom,
        _: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        self.seen.push(value);
        dreamvm_host_runtime::TypedAction::Continue
    }
}

#[test]
fn service_serializes_queued_call_and_mail_while_applied_fun_receives() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| SerializedService {
            resumed: 0,
            seen: vec![],
        }))
        .unwrap();
    let calling = service.clone();
    let first = std::thread::spawn(move || calling.call_blocking(Wait, TIMEOUT).unwrap());
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let summary = service.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 3 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "applied receive did not start: {summary:?}"
        );
        std::thread::yield_now();
    }
    let queued = service.clone();
    let second = std::thread::spawn(move || queued.call_blocking(Calls, TIMEOUT).unwrap());
    loop {
        let summary = service.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 4 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "second call was not queued: {summary:?}"
        );
        std::thread::yield_now();
    }
    runtime
        .node()
        .send_blocking(&service, atom("fun_release"))
        .unwrap();
    assert_eq!(first.join().unwrap(), *service.pid());
    assert_eq!(second.join().unwrap(), 1);
    assert_eq!(
        service.call_blocking(Caught, TIMEOUT).unwrap(),
        *service.pid()
    );
    assert_eq!(service.call_blocking(Calls, TIMEOUT).unwrap(), 2);
}

struct DropWitness(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for DropWitness {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
struct UncaughtService {
    continuation_drops: Arc<std::sync::atomic::AtomicUsize>,
    resumes: Arc<std::sync::atomic::AtomicUsize>,
    state_drop: DropWitness,
    terminated: std::sync::mpsc::Sender<Term>,
}
impl HandleCall<Calls> for UncaughtService {
    fn handle_call(&mut self, _: Calls, _: &mut ServiceContext<'_>) -> TypedCallReply<u64, Self> {
        let witness = DropWitness(self.continuation_drops.clone());
        let resumes = self.resumes.clone();
        TypedCallReply::apply(
            atom("convergence_apply_exception"),
            atom("raise_error"),
            vec![],
            move |_, _, _| {
                drop(witness);
                resumes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                TypedCallReply::Reply(0)
            },
        )
    }
}
impl HandleCall<ImportedReceive> for UncaughtService {
    fn handle_call(
        &mut self,
        _: ImportedReceive,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        let call = imported_mailbox::take_wait_started_prepare(context, atom("generated_release"))
            .unwrap();
        let witness = DropWitness(self.continuation_drops.clone());
        let resumes = self.resumes.clone();
        TypedCallReply::<_, Self>::import(call, move |_, result, _| {
            drop(witness);
            resumes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            TypedCallReply::Reply(result.unwrap())
        })
    }
}

impl TypedGenServer for UncaughtService {
    type Calls = dreamvm_host_runtime::calls![Calls, Wait, MaxHeapKill, ImportedReceive];
    type Cast = NoMessage;
    type Info = NoMessage;
    fn terminate(self, reason: OwnedTerm, _: &mut ServiceContext<'_>) {
        self.terminated
            .send(dreamvm_etf::owned_to_etf(reason).unwrap())
            .unwrap();
        // The witness belongs to this original service state throughout the child.
        let _ = &self.state_drop;
    }
}
#[test]
fn uncaught_service_apply_retires_continuation_without_reply_or_resume() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let continuation_drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let state_drops = Arc::new(AtomicUsize::new(0));
    let (terminated, termination) = std::sync::mpsc::channel();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed({
            let continuation_drops = continuation_drops.clone();
            let resumes = resumes.clone();
            let state_drops = state_drops.clone();
            move || UncaughtService {
                continuation_drops: continuation_drops.clone(),
                resumes: resumes.clone(),
                state_drop: DropWitness(state_drops.clone()),
                terminated: terminated.clone(),
            }
        }))
        .unwrap();
    assert!(service.call_blocking(Calls, TIMEOUT).is_err());
    let reason = termination
        .recv_timeout(TIMEOUT)
        .expect("uncaught child terminates original service");
    assert!(
        matches!(reason,Term::Tuple(ref fields) if fields.first() == Some(&Term::Atom(atom("boom")))),
        "original service received {reason:?}"
    );
    let deadline = std::time::Instant::now() + TIMEOUT;
    while state_drops.load(Ordering::SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "original state was not retired after terminate"
        );
        std::thread::yield_now();
    }
    assert_eq!(resumes.load(Ordering::SeqCst), 0);
    assert_eq!(continuation_drops.load(Ordering::SeqCst), 1);
    assert_eq!(state_drops.load(Ordering::SeqCst), 1);
    assert!(termination.try_recv().is_err());
}

impl HandleCall<Wait> for UncaughtService {
    fn handle_call(&mut self, _: Wait, _: &mut ServiceContext<'_>) -> TypedCallReply<Pid, Self> {
        let witness = DropWitness(self.continuation_drops.clone());
        let resumes = self.resumes.clone();
        TypedCallReply::<_, Self>::apply(
            atom("convergence_apply_identity"),
            atom("receiving_fun"),
            vec![],
            move |_, result, _| {
                TypedCallReply::<_, Self>::apply_fun(
                    result.unwrap(),
                    vec![],
                    move |_, result, _| {
                        drop(witness);
                        resumes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        TypedCallReply::Reply(decode_owned(result.unwrap()))
                    },
                )
            },
        )
    }
}

#[test]
fn untrappable_kill_retires_suspended_service_without_terminate_or_resume() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let continuation_drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let state_drops = Arc::new(AtomicUsize::new(0));
    let (terminated, termination) = std::sync::mpsc::channel();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed({
            let continuation_drops = continuation_drops.clone();
            let resumes = resumes.clone();
            let state_drops = state_drops.clone();
            move || UncaughtService {
                continuation_drops: continuation_drops.clone(),
                resumes: resumes.clone(),
                state_drop: DropWitness(state_drops.clone()),
                terminated: terminated.clone(),
            }
        }))
        .unwrap();
    let calling = service.clone();
    let waiting = std::thread::spawn(move || calling.call_blocking(Wait, TIMEOUT));
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let summary = service.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "applied receive did not start: {summary:?}"
        );
        std::thread::yield_now();
    }
    let target = service.pid().clone();
    runtime
        .node()
        .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::async_task(
            move |mut context| async move {
                context
                    .exit(target, OwnedTerm::portable_atom(atom("kill")))
                    .await
                    .unwrap();
                Ok(())
            },
        ))
        .unwrap();
    assert!(waiting.join().unwrap().is_err());
    while state_drops.load(Ordering::SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "original service state was not retired"
        );
        std::thread::yield_now();
    }
    assert_eq!(state_drops.load(Ordering::SeqCst), 1);
    assert_eq!(continuation_drops.load(Ordering::SeqCst), 1);
    assert_eq!(resumes.load(Ordering::SeqCst), 0);
    assert!(
        termination.try_recv().is_err(),
        "untrappable kill invoked terminate"
    );
}

struct CollectingService;
impl HandleCall<ApplySelf> for CollectingService {
    fn handle_call(
        &mut self,
        _: ApplySelf,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Pid, Self> {
        TypedCallReply::<_, Self>::apply(
            atom("lists"),
            atom("seq"),
            vec![
                OwnedTerm::portable_small(1).unwrap(),
                OwnedTerm::portable_small(256).unwrap(),
            ],
            |_, result, _| {
                let retained = result.unwrap();
                let key = OwnedTerm::portable_atom(atom("service_retained"));
                TypedCallReply::<_, Self>::apply(
                    atom("convergence_apply_pdict"),
                    atom("write"),
                    vec![key, retained.clone()],
                    move |_, result, _| {
                        assert_eq!(decode_owned::<Atom>(result.unwrap()), atom("undefined"));
                        TypedCallReply::<_, Self>::apply(
                            atom("convergence_mixed_target"),
                            atom("gc_then_self"),
                            vec![],
                            move |_, result, context| {
                                assert_eq!(
                                    decode_owned::<Pid>(result.unwrap()),
                                    *context.self_pid()
                                );
                                TypedCallReply::<_, Self>::apply(
                                    atom("convergence_apply_pdict"),
                                    atom("read"),
                                    vec![OwnedTerm::portable_atom(atom("service_retained"))],
                                    move |_, result, context| {
                                        let expected: Vec<u64> = (1..=256).collect();
                                        assert_eq!(decode_owned::<Vec<u64>>(retained), expected);
                                        assert_eq!(
                                            decode_owned::<Vec<u64>>(result.unwrap()),
                                            expected
                                        );
                                        TypedCallReply::Reply(context.self_pid().clone())
                                    },
                                )
                            },
                        )
                    },
                )
            },
        )
    }
}
impl TypedGenServer for CollectingService {
    type Calls = ApplySelf;
    type Cast = NoMessage;
    type Info = NoMessage;
}
#[test]
fn service_preserves_heap_dictionary_and_owned_continuation_value_across_gc() {
    let runtime = runtime_with_modules(
        &["convergence_apply_pdict", "convergence_mixed_target"],
        &["lists", "erlang"],
    );
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| CollectingService))
        .unwrap();
    assert_eq!(
        service.call_blocking(ApplySelf, TIMEOUT).unwrap(),
        *service.pid()
    );
}

#[test]
fn caller_timeout_drops_reply_alias_without_canceling_service_apply() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| SerializedService {
            resumed: 0,
            seen: vec![],
        }))
        .unwrap();
    let calling = service.clone();
    let waiting =
        std::thread::spawn(move || calling.call_blocking(Wait, Duration::from_millis(100)));
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let summary = service.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 3 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "applied receive did not start: {summary:?}"
        );
        std::thread::yield_now();
    }
    assert!(matches!(
        waiting.join().unwrap(),
        Err(dreamvm_host_runtime::CallError::Timeout)
    ));
    runtime
        .node()
        .send_blocking(&service, atom("fun_release"))
        .unwrap();
    assert_eq!(service.call_blocking(Calls, TIMEOUT).unwrap(), 1);
    assert!(service.summary_blocking().unwrap().is_some());
}

#[test]
fn vm_close_retires_original_service_and_suspended_continuation_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime();
    let continuation_drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let state_drops = Arc::new(AtomicUsize::new(0));
    let (terminated, _termination) = std::sync::mpsc::channel();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed({
            let continuation_drops = continuation_drops.clone();
            let resumes = resumes.clone();
            let state_drops = state_drops.clone();
            move || UncaughtService {
                continuation_drops: continuation_drops.clone(),
                resumes: resumes.clone(),
                state_drop: DropWitness(state_drops.clone()),
                terminated: terminated.clone(),
            }
        }))
        .unwrap();
    let calling = service.clone();
    let waiting = std::thread::spawn(move || calling.call_blocking(Wait, TIMEOUT));
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let summary = service.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "applied receive did not start: {summary:?}"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        runtime.shutdown(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
    assert!(matches!(
        waiting.join().unwrap(),
        Err(dreamvm_host_runtime::CallError::VmStopped
            | dreamvm_host_runtime::CallError::ServerDown(_))
    ));
    assert_eq!(state_drops.load(Ordering::SeqCst), 1);
    assert_eq!(continuation_drops.load(Ordering::SeqCst), 1);
    assert_eq!(resumes.load(Ordering::SeqCst), 0);
}

#[test]
fn async_init_uses_original_pid_and_mailbox_before_ready() {
    let runtime = runtime_with_modules(
        &[
            "convergence_apply_identity",
            "convergence_apply_pdict",
            "convergence_apply_exception",
        ],
        &[],
    );
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed_async(|context| {
            Box::pin(async move {
                let original = context.self_pid().clone();
                drop(
                    context
                        .apply(
                            atom("convergence_apply_pdict"),
                            atom("write"),
                            vec![
                                OwnedTerm::portable_atom(atom("service_init")),
                                OwnedTerm::portable_small(73).unwrap(),
                            ],
                        )
                        .await
                        .unwrap(),
                );
                let stored: u64 = decode_owned(
                    context
                        .apply(
                            atom("convergence_apply_pdict"),
                            atom("read"),
                            vec![OwnedTerm::portable_atom(atom("service_init"))],
                        )
                        .await
                        .unwrap(),
                );
                assert_eq!(stored, 73);
                match context
                    .apply_caught(
                        atom("convergence_apply_exception"),
                        atom("raise_exit"),
                        vec![],
                    )
                    .await
                {
                    Err(dreamvm_host_runtime::ProcessApplyError::Exception {
                        class,
                        reason,
                        stacktrace,
                    }) => {
                        assert_eq!(class, atom("exit"));
                        assert_eq!(decode_owned::<Atom>(reason), atom("exited"));
                        drop(stacktrace);
                    }
                    other => panic!("expected caught init exit, got {other:?}"),
                }
                context.send_self(73_u64).unwrap();
                let applied: Pid = decode_owned(
                    context
                        .apply(
                            atom("convergence_apply_identity"),
                            atom("target_self"),
                            vec![],
                        )
                        .await
                        .unwrap(),
                );
                assert_eq!(applied, original);
                let delivery = context.recv::<u64>().await.unwrap();
                let dreamvm_messaging::Delivery::Info(value) = delivery else {
                    panic!("initialization receives its own ordinary info message");
                };
                assert_eq!(value, 73);
                TypedService { calls: value }
            })
        }))
        .unwrap();
    assert_eq!(service.call_blocking(Calls, TIMEOUT).unwrap(), 73);
    assert_eq!(
        service.call_blocking(ApplySelf, TIMEOUT).unwrap(),
        *service.pid()
    );
}

#[test]
fn uncaught_init_apply_preserves_original_exit_in_start_failure() {
    let runtime = runtime();
    let error = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed_async(|context| {
            Box::pin(async move {
                let result = context
                    .apply(
                        atom("convergence_apply_exception"),
                        atom("raise_exit"),
                        vec![],
                    )
                    .await;
                assert!(matches!(
                    result,
                    Err(dreamvm_host_runtime::ProcessApplyError::Closed)
                ));
                Err::<TypedService, _>(atom("factory_fallback_must_not_replace_exit"))
            })
        }))
        .expect_err("uncaught applied exit prevents init ready");
    let dreamvm_host_runtime::SpawnError::InitFailed { reason } = error else {
        panic!("expected exact initialization failure, got {error:?}");
    };
    let reason: Atom = decode_owned(reason);
    assert_eq!(reason, atom("exited"));
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct MaxHeapKill;
impl Request for MaxHeapKill {
    type Reply = u64;
}
impl HandleCall<MaxHeapKill> for UncaughtService {
    fn handle_call(
        &mut self,
        _: MaxHeapKill,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        let witness = DropWitness(self.continuation_drops.clone());
        let resumes = self.resumes.clone();
        TypedCallReply::apply(
            atom("process_flag_heap_policy"),
            atom("include_shared_true"),
            vec![],
            move |_, _, _| {
                drop(witness);
                resumes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                TypedCallReply::Reply(0)
            },
        )
    }
}

#[test]
fn active_child_max_heap_kill_skips_service_terminate_and_resume() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let runtime = runtime_with_modules(&["process_flag_heap_policy"], &["erlang"]);
    let continuation_drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let state_drops = Arc::new(AtomicUsize::new(0));
    let (terminated, termination) = std::sync::mpsc::channel();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed({
            let continuation_drops = continuation_drops.clone();
            let resumes = resumes.clone();
            let state_drops = state_drops.clone();
            move || UncaughtService {
                continuation_drops: continuation_drops.clone(),
                resumes: resumes.clone(),
                state_drop: DropWitness(state_drops.clone()),
                terminated: terminated.clone(),
            }
        }))
        .unwrap();
    let target = service.pid().clone();
    let (armed, arming) = std::sync::mpsc::channel();
    let (down, exited) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::async_task(
            move |mut context| async move {
                let monitor = context.monitor(target).await.unwrap();
                context.ready();
                armed.send(()).unwrap();
                let Some(dreamvm_messaging::Delivery::Down { mref, reason, .. }) =
                    context.recv::<u64>().await
                else {
                    panic!("expected original service max-heap DOWN");
                };
                assert_eq!(mref, *monitor.as_ref());
                down.send(decode_owned::<Atom>(reason)).unwrap();
                Ok(())
            },
        ))
        .unwrap();
    arming.recv_timeout(TIMEOUT).unwrap();
    assert!(service.call_blocking(MaxHeapKill, TIMEOUT).is_err());
    assert_eq!(exited.recv_timeout(TIMEOUT).unwrap(), atom("killed"));
    let deadline = std::time::Instant::now() + TIMEOUT;
    while state_drops.load(Ordering::SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "max-heap kill did not retire original state"
        );
        std::thread::yield_now();
    }
    assert_eq!(state_drops.load(Ordering::SeqCst), 1);
    assert_eq!(continuation_drops.load(Ordering::SeqCst), 1);
    assert_eq!(resumes.load(Ordering::SeqCst), 0);
    if let Ok(reason) = termination.try_recv() {
        panic!("max-heap kill invoked terminate with {reason:?}");
    }
}

fn initializing_child_terminal(close_vm: bool) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct InitFutureDrop(Option<DropWitness>, std::sync::mpsc::Sender<()>);
    impl Drop for InitFutureDrop {
        fn drop(&mut self) {
            drop(self.0.take());
            let _ = self.1.send(());
        }
    }
    let runtime = runtime();
    let node = runtime.node().clone();
    let drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let (original, pid) = std::sync::mpsc::channel();
    let (drop_complete, dropped) = std::sync::mpsc::channel();
    let spawning = std::thread::spawn({
        let drops = drops.clone();
        let resumes = resumes.clone();
        let node = node.clone();
        move || {
            node.spawn_service_blocking(ServiceSpec::typed_async_with_init_timeout(
                move |context| {
                    let drops = drops.clone();
                    let resumes = resumes.clone();
                    let original = original.clone();
                    let drop_complete = drop_complete.clone();
                    Box::pin(async move {
                        let _local = InitFutureDrop(Some(DropWitness(drops)), drop_complete);
                        original.send(context.self_pid().clone()).unwrap();
                        let fun = context
                            .apply(
                                atom("convergence_apply_identity"),
                                atom("receiving_fun"),
                                vec![],
                            )
                            .await
                            .unwrap();
                        let result = context.apply_fun(fun, vec![]).await;
                        resumes.fetch_add(1, Ordering::SeqCst);
                        drop(result);
                        TypedService { calls: 0 }
                    })
                },
                Duration::from_secs(2),
            ))
        }
    });
    let original = pid.recv_timeout(TIMEOUT).unwrap();
    let original = node.try_assume_pid_scope(original.to_erly()).unwrap();
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let summary = original.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "init child did not enter actual receive: {summary:?}"
        );
        std::thread::yield_now();
    }
    if close_vm {
        assert_eq!(
            runtime.shutdown(),
            dreamvm_host_runtime::ShutdownOutcome::Drained
        );
    }
    let result = spawning.join().unwrap();
    if close_vm {
        assert!(
            result.is_err(),
            "shutdown must not publish ready init state"
        );
    } else {
        assert!(
            matches!(result, Err(dreamvm_host_runtime::SpawnError::InitTimeout { timeout }) if timeout == Duration::from_secs(2))
        );
    }
    // Directory retirement belongs to the VM owner. The initializer future
    // retires on its Tokio executor, so join that actual local before counting.
    dropped
        .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        .expect("original initializer local retires within the existing deadline");
    if !close_vm {
        while original.summary_blocking().unwrap().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed-out init original pid remains alive"
            );
            std::thread::yield_now();
        }
    }
    assert_eq!(resumes.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn init_timeout_retires_active_child_and_borrowed_future_once() {
    initializing_child_terminal(false);
}

#[test]
fn vm_close_retires_active_init_child_without_publishing_ready() {
    initializing_child_terminal(true);
}

static SUPERVISED_RESOURCE_LIVE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static SUPERVISED_NESTED_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static SUPERVISED_NESTED_RETURNS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct SupervisedResource {
    down: std::sync::mpsc::Sender<Pid>,
    drops: Arc<std::sync::atomic::AtomicUsize>,
}
impl dreamvm_resources::NifResource for SupervisedResource {
    const RESOURCE_NAME: &'static str = "supervised_nested_policy";
    fn live_count() -> &'static std::sync::atomic::AtomicUsize {
        &SUPERVISED_RESOURCE_LIVE
    }
}
impl dreamvm_resources::OnOwnerDown for SupervisedResource {
    fn on_owner_down(&self, pid: &Pid) {
        self.down.send(pid.clone()).unwrap();
    }
}
impl Drop for SupervisedResource {
    fn drop(&mut self) {
        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
struct SupervisedCapture(std::thread::ThreadId);
impl Drop for SupervisedCapture {
    fn drop(&mut self) {
        assert_eq!(self.0, std::thread::current().id());
        SUPERVISED_NESTED_DROPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn supervised_nested_bridge<'call>(
    _: &Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let capture = SupervisedCapture(std::thread::current().id());
    process
        .apply(
            call,
            args,
            atom("convergence_mixed_target"),
            atom("nested_inner"),
            vec![],
            move |result| {
                drop(capture);
                SUPERVISED_NESTED_RETURNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                dreamvm_error::resume::return_owned(result.unwrap())
            },
        )
        .unwrap()
}
#[dreamvm_bif_macro::bif(
    module = "convergence_mixed_target",
    name = "nested_error_bridge",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn supervised_nested_error_bridge<'call>(
    _: &Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let capture = SupervisedCapture(std::thread::current().id());
    process
        .apply(
            call,
            args,
            atom("convergence_mixed_target"),
            atom("nested_error_inner"),
            vec![],
            move |result| {
                drop(capture);
                let Err(dreamvm_host_runtime::ProcessApplyError::Exception {
                    class,
                    reason,
                    stacktrace,
                }) = result
                else {
                    panic!("actual nested child raises its BEAM error")
                };
                assert_eq!(class, atom("error"));
                let layout = dreamvm_error::OwnedExceptionTermLayout {
                    provided_stacktrace: true,
                    ..Default::default()
                }
                .validated()
                .unwrap();
                let exception = dreamvm_error::OwnedException::from_term_cohort(
                    dreamvm_error::Class::Error,
                    dreamvm_error::ExceptionFlags::new(),
                    dreamvm_error::StackTrace::empty(),
                    true,
                    layout,
                    dreamvm_term::OwnedTermCohort::new(vec![reason, stacktrace]).unwrap(),
                )
                .unwrap();
                dreamvm_error::resume::raise_owned(exception)
            },
        )
        .unwrap()
}
struct SupervisedPolicy {
    _resource: dreamvm_resources::Resource<SupervisedResource>,
    terminated: std::sync::mpsc::Sender<(Pid, Term)>,
    continuation_drops: Arc<std::sync::atomic::AtomicUsize>,
    _retirement: ServiceRetirement,
}
struct ServiceRetirement(std::sync::mpsc::Sender<()>);
impl Drop for ServiceRetirement {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}
impl HandleCall<ApplySelf> for SupervisedPolicy {
    fn handle_call(
        &mut self,
        _: ApplySelf,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Pid, Self> {
        let pid = context.self_pid().clone();
        assert_eq!(context.resource_owner().pid(), pid);
        TypedCallReply::apply(
            atom("convergence_mixed_target"),
            atom("nested_outer"),
            vec![],
            move |_, result, context| {
                assert_eq!(context.self_pid(), &pid);
                let Term::Tuple(ref fields) = dreamvm_etf::owned_to_etf(result.unwrap()).unwrap()
                else {
                    panic!("nested result")
                };
                assert_eq!(fields[0], Term::Pid(pid.to_erly()));
                assert_eq!(
                    fields[1],
                    Term::Tuple(vec![
                        Term::Pid(pid.to_erly()),
                        Term::Atom(atom("undefined"))
                    ])
                );
                assert_eq!(fields[2], Term::Atom(atom("after_inner")));
                TypedCallReply::Reply(pid)
            },
        )
    }
}
impl HandleCall<Calls> for SupervisedPolicy {
    fn handle_call(&mut self, _: Calls, _: &mut ServiceContext<'_>) -> TypedCallReply<u64, Self> {
        let capture = DropWitness(self.continuation_drops.clone());
        TypedCallReply::apply(
            atom("convergence_mixed_target"),
            atom("nested_error_outer"),
            vec![],
            move |_, _, _| {
                drop(capture);
                panic!("uncaught supervised child cannot resume the service continuation")
            },
        )
    }
}
impl TypedGenServer for SupervisedPolicy {
    type Calls = dreamvm_host_runtime::calls![ApplySelf, Calls];
    type Cast = NoMessage;
    type Info = NoMessage;
    fn terminate(self, reason: OwnedTerm, context: &mut ServiceContext<'_>) {
        self.terminated
            .send((
                context.self_pid().clone(),
                dreamvm_etf::owned_to_etf(reason).unwrap(),
            ))
            .unwrap();
    }
}

struct SupervisedStartupMetadata {
    resource: dreamvm_resources::Resource<SupervisedResource>,
    pid: Pid,
    group_leader: Pid,
    ancestors: Term,
    initial_call: Term,
    process_initial_call: Term,
}

#[test]
fn supervised_service_preserves_nested_identity_and_restarts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    SUPERVISED_NESTED_DROPS.store(0, Ordering::SeqCst);
    SUPERVISED_NESTED_RETURNS.store(0, Ordering::SeqCst);
    let runtime = runtime_with_modules(
        &["convergence_apply_identity", "convergence_mixed_target"],
        &["erlang", "lists"],
    );
    let node = runtime.node().clone();
    let (down, owner_down) = std::sync::mpsc::channel();
    let (terminated, termination) = std::sync::mpsc::channel();
    let resource_drops = Arc::new(AtomicUsize::new(0));
    let drops = resource_drops.clone();
    let continuation_drops = Arc::new(AtomicUsize::new(0));
    let continuations = continuation_drops.clone();
    let (state_retired, retired_states) = std::sync::mpsc::channel();
    let (observed, mut observations) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let gate = Arc::new(std::sync::Mutex::new(Some(released)));
    let service = ServiceSpec::typed_async(move |context| {
        let observed = observed.clone();
        let released = gate.lock().unwrap().take();
        let down = down.clone();
        let drops = drops.clone();
        let terminated = terminated.clone();
        let continuation_drops = continuations.clone();
        let state_retired = state_retired.clone();
        Box::pin(async move {
            assert_eq!(context.resource_owner().pid(), *context.self_pid());
            let resource = dreamvm_resources::Resource::new_owned(
                SupervisedResource { down, drops },
                context.resource_owner(),
            )
            .unwrap();
            let pid = context.self_pid().clone();
            let group_leader = decode_owned(
                context
                    .apply(
                        atom("convergence_apply_identity"),
                        atom("target_gl"),
                        vec![],
                    )
                    .await
                    .unwrap(),
            );
            let ancestors = dreamvm_etf::owned_to_etf(
                context
                    .apply(
                        atom("erlang"),
                        atom("get"),
                        vec![OwnedTerm::portable_atom(atom("$ancestors"))],
                    )
                    .await
                    .unwrap(),
            )
            .unwrap();
            let initial_call = dreamvm_etf::owned_to_etf(
                context
                    .apply(
                        atom("erlang"),
                        atom("get"),
                        vec![OwnedTerm::portable_atom(atom("$initial_call"))],
                    )
                    .await
                    .unwrap(),
            )
            .unwrap();
            let actual_pid = context
                .apply(
                    atom("convergence_apply_identity"),
                    atom("target_self"),
                    vec![],
                )
                .await
                .unwrap();
            let process_initial_call = dreamvm_etf::owned_to_etf(
                context
                    .apply(
                        atom("erlang"),
                        atom("process_info"),
                        vec![actual_pid, OwnedTerm::portable_atom(atom("initial_call"))],
                    )
                    .await
                    .unwrap(),
            )
            .unwrap();
            observed
                .send(SupervisedStartupMetadata {
                    resource: resource.clone(),
                    pid,
                    group_leader,
                    ancestors,
                    initial_call,
                    process_initial_call,
                })
                .unwrap();
            if let Some(released) = released {
                released.await.unwrap();
            }
            SupervisedPolicy {
                _resource: resource,
                terminated,
                continuation_drops,
                _retirement: ServiceRetirement(state_retired),
            }
        })
    })
    .registered(atom("supervised_policy"));
    let specification = dreamvm_host_runtime::SupervisorSpec::new()
        .named(atom("policy_supervisor"))
        .child(dreamvm_host_runtime::Child::service(
            atom("policy"),
            service,
        ));
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (supervisor, metadata) = executor.block_on(async {
        let start = node.spawn_supervisor(specification);
        tokio::pin!(start);
        let metadata = tokio::time::timeout(TIMEOUT, async {
            tokio::select! {
                metadata = observations.recv() => metadata.unwrap(),
                result = &mut start => panic!("tree acknowledged before the borrowed initializer completed: {result:?}"),
            }
        }).await.unwrap();
        assert!(futures_util::poll!(start.as_mut()).is_pending(), "initialization acknowledgment must remain gated");
        release.send(()).unwrap();
        let supervisor = tokio::time::timeout(TIMEOUT, start).await.unwrap().unwrap();
        (supervisor, metadata)
    });
    assert_eq!(
        metadata.group_leader,
        *supervisor.pid(),
        "observed startup metadata: ancestors={:?}, initial_call={:?}, process_initial_call={:?}",
        metadata.ancestors,
        metadata.initial_call,
        metadata.process_initial_call
    );
    assert_eq!(
        metadata.ancestors,
        Term::List {
            elements: vec![Term::Atom(atom("policy_supervisor"))],
            tail: Box::new(Term::Nil)
        }
    );
    let native_initial = Term::Tuple(vec![
        Term::Atom(atom("dreamvm_native")),
        Term::Atom(atom("gen_server")),
        Term::SmallInteger(0),
    ]);
    assert_eq!(metadata.initial_call, native_initial);
    assert_eq!(
        metadata.process_initial_call,
        Term::Tuple(vec![Term::Atom(atom("initial_call")), native_initial])
    );
    let children = supervisor.children_blocking().unwrap();
    assert!(
        matches!(&children[0].status, dreamvm_host_runtime::SupervisorChildStatus::Running(service) if service.pid() == &metadata.pid)
    );
    assert_eq!(
        node.call_blocking(atom("supervised_policy"), ApplySelf, TIMEOUT)
            .unwrap(),
        metadata.pid
    );
    assert_eq!(SUPERVISED_NESTED_RETURNS.load(Ordering::SeqCst), 1);
    assert_eq!(SUPERVISED_NESTED_DROPS.load(Ordering::SeqCst), 1);
    let Err(dreamvm_host_runtime::CallError::ServerDown(outward_reason)) =
        node.call_blocking(atom("supervised_policy"), Calls, TIMEOUT)
    else {
        panic!("the original monitored service exits without a reply")
    };
    let outward_reason = dreamvm_etf::owned_to_etf(outward_reason).unwrap();
    let (terminated_pid, reason) = termination.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(outward_reason, reason);
    let Term::Tuple(ref exception) = reason else {
        panic!("uncaught error reason and stack")
    };
    let Term::List {
        elements: ref stack,
        ..
    } = exception[1]
    else {
        panic!("original nested stack")
    };
    let Term::Tuple(ref frame) = stack[0] else {
        panic!("original nested frame")
    };
    assert_eq!(frame[0], Term::Atom(atom("convergence_mixed_target")));
    assert_eq!(frame[1], Term::Atom(atom("nested_error_inner")));
    assert_eq!(terminated_pid, metadata.pid);
    assert!(
        matches!(reason, Term::Tuple(ref fields) if fields.first() == Some(&Term::Atom(atom("nested_error")))),
        "actual original termination: {reason:?}"
    );
    assert_eq!(owner_down.recv_timeout(TIMEOUT).unwrap(), metadata.pid);
    retired_states.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(
        resource_drops.load(Ordering::SeqCst),
        0,
        "external resource reference remains valid after owner-down"
    );
    drop(metadata.resource);
    let replacement = executor.block_on(async {
        tokio::time::timeout(TIMEOUT, observations.recv())
            .await
            .unwrap()
            .unwrap()
    });
    assert_ne!(replacement.pid, metadata.pid);
    assert_eq!(replacement.group_leader, metadata.group_leader);
    assert_eq!(replacement.ancestors, metadata.ancestors);
    assert_eq!(replacement.initial_call, metadata.initial_call);
    assert_eq!(
        node.call_blocking(atom("supervised_policy"), ApplySelf, TIMEOUT)
            .unwrap(),
        replacement.pid
    );
    assert_eq!(SUPERVISED_NESTED_RETURNS.load(Ordering::SeqCst), 2);
    assert_eq!(SUPERVISED_NESTED_DROPS.load(Ordering::SeqCst), 3);
    assert_eq!(continuation_drops.load(Ordering::SeqCst), 1);
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert!(owner_down.try_recv().is_err());
    assert!(termination.try_recv().is_err());
    drop(runtime);
    assert_eq!(owner_down.recv_timeout(TIMEOUT).unwrap(), replacement.pid);
    // The witness follows the resource field, so this fences retirement of
    // the service's own handle without conflating it with owner-down.
    retired_states.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    drop(replacement.resource);
    assert_eq!(resource_drops.load(Ordering::SeqCst), 2);
}

#[test]
fn generated_service_import_retains_serialization_after_original_caller_timeout() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| SerializedService {
            resumed: 0,
            seen: vec![],
        }))
        .unwrap();
    let calling = service.clone();
    let first = std::thread::spawn(move || {
        calling.call_blocking(ImportedReceive, Duration::from_millis(25))
    });
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let summary = service.summary_blocking().unwrap().unwrap();
        // Only the actual BEAM target publishes its unmatched started tuple.
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "generated receive never started: {summary:?}"
        );
        std::thread::yield_now();
    }
    assert!(matches!(
        first.join().unwrap(),
        Err(dreamvm_host_runtime::CallError::Timeout)
    ));
    let queued = service.clone();
    let (done, received) = std::sync::mpsc::channel();
    let second = std::thread::spawn(move || {
        done.send(queued.call_blocking(ImportProgress, TIMEOUT))
            .unwrap()
    });
    loop {
        let summary = service.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "next callback was not retained: {summary:?}"
        );
        std::thread::yield_now();
    }
    assert!(matches!(
        received.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    service
        .send_blocking((atom("generated_release"), 41_u64))
        .unwrap();
    assert_eq!(received.recv_timeout(TIMEOUT).unwrap().unwrap(), 1);
    second.join().unwrap();
    assert_eq!(service.call_blocking(ImportProgress, TIMEOUT).unwrap(), 1);
}

#[test]
fn generated_service_import_terminal_retires_original_state_and_continuation_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for close_vm in [false, true] {
        let runtime = runtime();
        let continuation_drops = Arc::new(AtomicUsize::new(0));
        let resumes = Arc::new(AtomicUsize::new(0));
        let state_drops = Arc::new(AtomicUsize::new(0));
        let (terminated, termination) = std::sync::mpsc::channel();
        let service = runtime
            .node()
            .spawn_service_blocking(ServiceSpec::typed({
                let continuation_drops = continuation_drops.clone();
                let resumes = resumes.clone();
                let state_drops = state_drops.clone();
                move || UncaughtService {
                    continuation_drops: continuation_drops.clone(),
                    resumes: resumes.clone(),
                    state_drop: DropWitness(state_drops.clone()),
                    terminated: terminated.clone(),
                }
            }))
            .unwrap();
        let calling = service.clone();
        let waiting = std::thread::spawn(move || calling.call_blocking(ImportedReceive, TIMEOUT));
        let deadline = std::time::Instant::now() + TIMEOUT;
        loop {
            let summary = service.summary_blocking().unwrap().unwrap();
            if summary.status == "waiting" && summary.message_queue_len == 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "generated child never received: {summary:?}"
            );
            std::thread::yield_now();
        }
        if close_vm {
            assert_eq!(
                runtime.shutdown(),
                dreamvm_host_runtime::ShutdownOutcome::Drained
            );
        } else {
            let target = service.pid().clone();
            runtime
                .node()
                .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::async_task(
                    move |mut context| async move {
                        context
                            .exit(target, OwnedTerm::portable_atom(atom("kill")))
                            .await
                            .unwrap();
                        Ok(())
                    },
                ))
                .unwrap();
        }
        assert!(waiting.join().unwrap().is_err());
        while state_drops.load(Ordering::SeqCst) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "original state did not retire"
            );
            std::thread::yield_now();
        }
        assert_eq!(state_drops.load(Ordering::SeqCst), 1);
        assert_eq!(continuation_drops.load(Ordering::SeqCst), 1);
        assert_eq!(resumes.load(Ordering::SeqCst), 0);
        if !close_vm {
            assert!(termination.try_recv().is_err(), "kill invoked terminate");
        }
    }
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct UnusedImport;
impl Request for UnusedImport {
    type Reply = u64;
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct FaultedImport {
    panic_encode: bool,
}
impl Request for FaultedImport {
    type Reply = u64;
}

static LIVE_PREPARED_IMPORT_ROLES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
struct PreparedImportRole(DropWitness);
impl dreamvm_resources::NifResource for PreparedImportRole {
    const RESOURCE_NAME: &'static str = "prepared_service_import_role";
    fn live_count() -> &'static std::sync::atomic::AtomicUsize {
        &LIVE_PREPARED_IMPORT_ROLES
    }
}
impl Drop for PreparedImportRole {
    fn drop(&mut self) {
        let _ = &self.0;
        panic!("unused prepared import resource retirement");
    }
}
struct FaultyImportArgument {
    drops: Arc<std::sync::atomic::AtomicUsize>,
    panic_encode: bool,
}
impl Encode for FaultyImportArgument {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_nif::__private::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
    {
        assert!(!self.panic_encode, "service import encoding incident");
        Encode::encode(&7_u64, context)
    }
}
impl Drop for FaultyImportArgument {
    fn drop(&mut self) {
        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        panic!("service import source retirement incident");
    }
}
#[dreamvm_nif::beam_module("convergence_apply_identity")]
mod unused_resource_import {
    #[import(process)]
    pub(super) fn captured_fun(
        value: (
            dreamvm_resources::Resource<PreparedImportRole>,
            dreamvm_resources::Resource<PreparedImportRole>,
        ),
    ) -> Pid;
}
#[dreamvm_nif::beam_module("convergence_apply_pdict")]
mod faulted_import {
    #[import(process)]
    pub(super) fn write(key: FaultyImportArgument, value: FaultyImportArgument) -> Atom;
}
struct ImportRetirementService {
    roles: Arc<std::sync::atomic::AtomicUsize>,
    sources: Arc<std::sync::atomic::AtomicUsize>,
    state_drop: DropWitness,
    callbacks: u64,
    terminated: std::sync::mpsc::Sender<Atom>,
}
impl HandleCall<UnusedImport> for ImportRetirementService {
    fn handle_call(
        &mut self,
        _: UnusedImport,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        let a =
            dreamvm_resources::Resource::new(PreparedImportRole(DropWitness(self.roles.clone())));
        let b =
            dreamvm_resources::Resource::new(PreparedImportRole(DropWitness(self.roles.clone())));
        let call = unused_resource_import::captured_fun_prepare(context, (a, b)).unwrap();
        assert_eq!(self.roles.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(call))).is_ok());
        assert_eq!(self.roles.load(std::sync::atomic::Ordering::SeqCst), 2);
        TypedCallReply::Reply(2)
    }
}
impl HandleCall<FaultedImport> for ImportRetirementService {
    fn handle_call(
        &mut self,
        request: FaultedImport,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        self.callbacks += 1;
        let argument = || FaultyImportArgument {
            drops: self.sources.clone(),
            panic_encode: request.panic_encode,
        };
        assert!(matches!(
            faulted_import::write_prepare(context, argument(), argument()),
            Err(dreamvm_nif::ImportError::Dispatch { .. })
        ));
        TypedCallReply::Reply(0)
    }
}
impl TypedGenServer for ImportRetirementService {
    type Calls = dreamvm_host_runtime::calls![UnusedImport, FaultedImport];
    type Cast = FaultedImport;
    type Info = NoMessage;
    fn handle_cast(
        &mut self,
        request: FaultedImport,
        context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        self.callbacks += 1;
        let argument = || FaultyImportArgument {
            drops: self.sources.clone(),
            panic_encode: request.panic_encode,
        };
        assert!(faulted_import::write_prepare(context, argument(), argument()).is_err());
        let unpublished = argument();
        dreamvm_host_runtime::TypedAction::apply(
            atom("convergence_apply_identity"),
            atom("target_self"),
            vec![],
            move |_, _, _| {
                drop(unpublished);
                panic!("post-terminal action must not resume")
            },
        )
    }
    fn terminate(self, reason: OwnedTerm, _: &mut ServiceContext<'_>) {
        assert_eq!(self.callbacks, 1);
        self.terminated.send(decode_owned(reason)).unwrap();
        let _ = &self.state_drop;
    }
}
#[test]
fn generated_service_import_retires_unused_roles_and_preserves_source_first_cause() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (panic_encode, action) in [(false, false), (true, false), (false, true)] {
        let runtime = runtime_with_modules(
            &["convergence_apply_identity", "convergence_apply_pdict"],
            &[],
        );
        let roles = Arc::new(AtomicUsize::new(0));
        let sources = Arc::new(AtomicUsize::new(0));
        let states = Arc::new(AtomicUsize::new(0));
        let (terminated, termination) = std::sync::mpsc::channel();
        let service = runtime
            .node()
            .spawn_service_blocking(ServiceSpec::typed({
                let roles = roles.clone();
                let sources = sources.clone();
                let states = states.clone();
                move || ImportRetirementService {
                    roles: roles.clone(),
                    sources: sources.clone(),
                    state_drop: DropWitness(states.clone()),
                    callbacks: 0,
                    terminated: terminated.clone(),
                }
            }))
            .unwrap();
        assert_eq!(service.call_blocking(UnusedImport, TIMEOUT).unwrap(), 2);
        if action {
            service
                .cast_blocking(FaultedImport { panic_encode })
                .unwrap();
        } else {
            let error = service
                .call_blocking(FaultedImport { panic_encode }, TIMEOUT)
                .unwrap_err();
            let dreamvm_host_runtime::CallError::ServerDown(reason) = error else {
                panic!("failed source must not reply: {error:?}")
            };
            assert_eq!(decode_owned::<Atom>(reason), atom("system_limit"));
        }
        assert_eq!(
            termination.recv_timeout(TIMEOUT).unwrap(),
            atom("system_limit")
        );
        let deadline = std::time::Instant::now() + TIMEOUT;
        while states.load(Ordering::SeqCst) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "original service state did not retire"
            );
            std::thread::yield_now();
        }
        assert_eq!(roles.load(Ordering::SeqCst), 2);
        assert_eq!(sources.load(Ordering::SeqCst), if action { 3 } else { 2 });
        assert_eq!(states.load(Ordering::SeqCst), 1);
        assert!(termination.try_recv().is_err());
    }
}

// The raw factory has no Rust capture input. Serialize the shared counters
// across direct test runners and reset them after each joined termination.
static RAW_IMPORT_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());
static RAW_IMPORT_SOURCES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static RAW_IMPORT_STATES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static RAW_IMPORT_TERMINATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
struct RawImportRetirement;
struct RawImportState {
    callbacks: u64,
}
impl Drop for RawImportState {
    fn drop(&mut self) {
        RAW_IMPORT_STATES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
struct RawImportArgument;
impl Encode for RawImportArgument {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_nif::__private::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
    {
        Encode::encode(&7_u64, context)
    }
}
impl Drop for RawImportArgument {
    fn drop(&mut self) {
        RAW_IMPORT_SOURCES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        panic!("raw import source or unpublished continuation retirement");
    }
}
#[dreamvm_nif::beam_module("convergence_apply_pdict")]
mod raw_faulted_import {
    #[import(process)]
    pub(super) fn write(key: RawImportArgument, value: RawImportArgument) -> Atom;
}
impl dreamvm_host_runtime::raw_gen_server::GenServer for RawImportRetirement {
    type State = RawImportState;
    fn init(_: Term) -> Result<Self::State, Term> {
        Ok(RawImportState { callbacks: 0 })
    }
    fn handle_call(
        mut state: Self::State,
        call: dreamvm_host_runtime::raw_gen_server::Call,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::CallReply<Self::State> {
        state.callbacks += 1;
        assert!(
            raw_faulted_import::write_prepare(context, RawImportArgument, RawImportArgument)
                .is_err()
        );
        call.reply(Term::SmallInteger(0), state)
    }
    fn handle_cast(
        mut state: Self::State,
        _: Term,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        state.callbacks += 1;
        assert!(
            raw_faulted_import::write_prepare(context, RawImportArgument, RawImportArgument)
                .is_err()
        );
        let unpublished = RawImportArgument;
        dreamvm_host_runtime::raw_gen_server::Action::apply(
            state,
            atom("convergence_apply_identity"),
            atom("target_self"),
            vec![],
            move |_, _, _| {
                drop(unpublished);
                panic!("post-terminal raw action must not resume")
            },
        )
    }
    fn handle_info(
        state: Self::State,
        _: Term,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        dreamvm_host_runtime::raw_gen_server::Action::Continue { state }
    }
    fn handle_sys(
        mut state: Self::State,
        message: dreamvm_host_runtime::raw_gen_server::SystemMessage,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::SysReply<Self::State> {
        assert!(matches!(
            message,
            dreamvm_host_runtime::raw_gen_server::SystemMessage::GetState
        ));
        state.callbacks += 1;
        assert!(
            raw_faulted_import::write_prepare(context, RawImportArgument, RawImportArgument)
                .is_err()
        );
        dreamvm_host_runtime::raw_gen_server::SysReply::Reply {
            reply_term: Term::SmallInteger(0),
            state,
        }
    }
    fn terminate(
        reason: Term,
        state: Self::State,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) {
        assert_eq!(reason, Term::Atom(atom("system_limit")));
        assert_eq!(state.callbacks, 1);
        RAW_IMPORT_TERMINATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
#[test]
fn raw_generated_import_failure_suppresses_initial_reply_and_action() {
    use std::sync::atomic::Ordering;
    let _guard = RAW_IMPORT_TEST.lock().unwrap();
    for action in [false, true] {
        let runtime = runtime_with_modules(
            &["convergence_apply_identity", "convergence_apply_pdict"],
            &[],
        );
        let service = runtime
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<RawImportRetirement>(Term::Nil))
            .unwrap();
        if action {
            service
                .cast_blocking(FaultedImport {
                    panic_encode: false,
                })
                .unwrap();
        } else {
            let error = service
                .call_blocking(
                    FaultedImport {
                        panic_encode: false,
                    },
                    TIMEOUT,
                )
                .unwrap_err();
            let dreamvm_host_runtime::CallError::ServerDown(reason) = error else {
                panic!("raw failed source must not reply: {error:?}")
            };
            assert_eq!(decode_owned::<Atom>(reason), atom("system_limit"));
        }
        let deadline = std::time::Instant::now() + TIMEOUT;
        while RAW_IMPORT_STATES.load(Ordering::SeqCst) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "original raw service state did not retire"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            RAW_IMPORT_SOURCES.swap(0, Ordering::SeqCst),
            if action { 3 } else { 2 }
        );
        assert_eq!(RAW_IMPORT_STATES.swap(0, Ordering::SeqCst), 1);
        assert_eq!(RAW_IMPORT_TERMINATIONS.swap(0, Ordering::SeqCst), 1);
    }
}

#[test]
fn raw_generated_import_failure_suppresses_custom_sys_reply() {
    use std::sync::atomic::Ordering;
    let _guard = RAW_IMPORT_TEST.lock().unwrap();
    let runtime = runtime_with_modules(&["convergence_apply_pdict"], &[]);
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawImportRetirement>(Term::Nil))
        .unwrap();
    let target = service.pid().clone();
    let (done, completed) = std::sync::mpsc::channel();
    let _peer = runtime
        .node()
        .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::thread(
            move |mut peer| {
                let monitor = peer.monitor(target.clone()).unwrap();
                peer.send(
                    target.clone(),
                    (
                        atom("system"),
                        (peer.self_pid(), monitor.as_ref().clone()),
                        atom("get_state"),
                    ),
                )
                .unwrap();
                let received = peer.recv_timeout::<u64>(TIMEOUT).unwrap();
                let dreamvm_messaging::Delivery::Down {
                    mref,
                    object,
                    reason,
                } = received
                else {
                    panic!("source-terminal sys hook must not publish a reply: {received:?}");
                };
                assert_eq!(mref, *monitor.as_ref());
                assert_eq!(object, dreamvm_messaging::DownObject::Pid(target));
                assert_eq!(decode_owned::<Atom>(reason), atom("system_limit"));
                assert!(
                    matches!(
                        peer.probe::<u64>(),
                        Err(dreamvm_host_runtime::TryRecvError::Empty)
                    ),
                    "a late custom sys reply survived the original terminal"
                );
                done.send(()).unwrap();
                Ok(())
            },
        ))
        .unwrap();
    completed.recv_timeout(TIMEOUT).unwrap();
    let deadline = std::time::Instant::now() + TIMEOUT;
    while RAW_IMPORT_STATES.load(Ordering::SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "original raw state did not retire"
        );
        std::thread::yield_now();
    }
    assert_eq!(RAW_IMPORT_SOURCES.swap(0, Ordering::SeqCst), 2);
    assert_eq!(RAW_IMPORT_STATES.swap(0, Ordering::SeqCst), 1);
    assert_eq!(RAW_IMPORT_TERMINATIONS.swap(0, Ordering::SeqCst), 1);
}
