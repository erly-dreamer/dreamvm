//! A Rust raw gen_server driven by stock OTP `gen_server` and `sys` calls.
//!
//! The committed `raw_gen_server_contract` bytecode calls the service; the
//! pinned OTP installation supplies `gen_server`, `sys`, and `timer`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dreamvm_host_runtime::raw_gen_server::{Action, Call, CallReply, Context, EtfTerm, GenServer};
use dreamvm_host_runtime::{ServiceSpec, ShutdownOutcome, SpawnError, Vm, VmConfig, atom};
use erly_symbols::Atom;

static TERMINATED_WITH_SHUTDOWN: AtomicBool = AtomicBool::new(false);

struct Counter {
    count: i64,
    warmed: bool,
    timed_out: bool,
}

struct CounterServer;

fn term_atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::known(name))
}

fn int(value: i64) -> EtfTerm {
    EtfTerm::Integer(i32::try_from(value).expect("small test values"))
}

impl GenServer for CounterServer {
    type State = Counter;

    fn init(args: EtfTerm) -> Result<Counter, EtfTerm> {
        match args {
            EtfTerm::SmallInteger(n) => Ok(Counter {
                count: i64::from(n),
                warmed: false,
                timed_out: false,
            }),
            ref other => Err(EtfTerm::Tuple(vec![term_atom("bad_init"), other.clone()])),
        }
    }

    fn init_continue(_state: &Counter) -> Option<EtfTerm> {
        Some(term_atom("warm"))
    }

    fn handle_continue(
        mut state: Counter,
        _continue_term: EtfTerm,
        _context: &mut Context<'_>,
    ) -> Action<Counter> {
        state.warmed = true;
        Action::Continue { state }
    }

    fn handle_call(state: Counter, call: Call, _context: &mut Context<'_>) -> CallReply<Counter> {
        match &call.request {
            EtfTerm::Atom(a) if a.as_str() == "get" => {
                let reply = EtfTerm::Tuple(vec![
                    int(state.count),
                    term_atom(if state.warmed { "true" } else { "false" }),
                ]);
                call.reply(reply, state)
            }
            EtfTerm::Atom(a) if a.as_str() == "arm_timeout" => {
                call.reply_timeout(term_atom("armed"), state, 20)
            }
            EtfTerm::Atom(a) if a.as_str() == "timed_out" => {
                let reply = term_atom(if state.timed_out { "true" } else { "false" });
                call.reply(reply, state)
            }
            EtfTerm::Atom(a) if a.as_str() == "stop" => call.stop(
                term_atom("stopped"),
                EtfTerm::Tuple(vec![term_atom("shutdown"), term_atom("done")]),
                state,
            ),
            _ => call.reply(term_atom("unknown"), state),
        }
    }

    fn handle_cast(
        mut state: Counter,
        message: EtfTerm,
        _context: &mut Context<'_>,
    ) -> Action<Counter> {
        if let EtfTerm::Tuple(elems) = &message
            && let [EtfTerm::Atom(tag), EtfTerm::SmallInteger(n)] = elems.as_slice()
            && tag.as_str() == "add"
        {
            state.count += i64::from(*n);
        }
        Action::Continue { state }
    }

    fn handle_info(
        mut state: Counter,
        message: EtfTerm,
        _context: &mut Context<'_>,
    ) -> Action<Counter> {
        if matches!(&message, EtfTerm::Atom(a) if a.as_str() == "timeout") {
            state.timed_out = true;
        }
        Action::Continue { state }
    }

    fn terminate(reason: &EtfTerm, _state: Counter, _context: &mut Context<'_>) {
        // The stop constructs the full reason `{shutdown, done}`; require both.
        if let EtfTerm::Tuple(elems) = reason
            && let [EtfTerm::Atom(a), EtfTerm::Atom(done)] = elems.as_slice()
            && a.as_str() == "shutdown"
            && done.as_str() == "done"
        {
            TERMINATED_WITH_SHUTDOWN.store(true, Ordering::SeqCst);
        }
    }
}

fn boot() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(
                dreamvm_test_support::fixtures::fixture_bytes("raw_gen_server_contract").to_vec(),
            ),
    )
    .expect("VM boots with OTP on the code path")
}

#[test]
fn otp_gen_server_and_sys_drive_a_rust_raw_server() {
    let vm = boot();
    let node = vm.node();
    node.spawn_service_blocking(
        ServiceSpec::gen_server::<CounterServer>(EtfTerm::SmallInteger(5)).named("raw_counter"),
    )
    .expect("raw service starts");

    type Observed = ((i64, Atom), (i64, Atom), (i64, Atom), Atom, (Atom, Atom));
    let observed: Observed = node
        .eval_blocking(
            "raw_gen_server_contract",
            "run",
            &[atom("raw_counter")],
            Duration::from_secs(10),
        )
        .expect("contract runs");
    assert_eq!(
        observed,
        (
            (5, atom("true")),
            (7, atom("true")),
            (8, atom("true")),
            atom("true"),
            (atom("shutdown"), atom("done")),
        )
    );
    assert!(
        TERMINATED_WITH_SHUTDOWN.load(Ordering::SeqCst),
        "terminate ran with the stop reason"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn init_failure_returns_the_reason_term() {
    let vm = boot();
    let error = vm
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<CounterServer>(term_atom("bad")))
        .expect_err("init rejects the argument");
    let SpawnError::InitFailed { reason } = error else {
        panic!("expected InitFailed, got {error:?}");
    };
    let reason: (Atom, Atom) = reason.decode().expect("reason shape");
    assert_eq!(reason, (atom("bad_init"), atom("bad")));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

static HIBERNATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static RESUMES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct SleepyServer;

impl GenServer for SleepyServer {
    type State = Counter;

    fn init(args: EtfTerm) -> Result<Counter, EtfTerm> {
        CounterServer::init(args)
    }

    fn handle_call(state: Counter, call: Call, context: &mut Context<'_>) -> CallReply<Counter> {
        CounterServer::handle_call(state, call, context)
    }

    fn handle_cast(state: Counter, message: EtfTerm, context: &mut Context<'_>) -> Action<Counter> {
        CounterServer::handle_cast(state, message, context)
    }

    fn handle_info(state: Counter, message: EtfTerm, context: &mut Context<'_>) -> Action<Counter> {
        CounterServer::handle_info(state, message, context)
    }
}

impl dreamvm_host_runtime::raw_gen_server::Hibernate for SleepyServer {
    type Dormant = i64;

    fn hibernate(state: Counter) -> i64 {
        HIBERNATIONS.fetch_add(1, Ordering::SeqCst);
        state.count
    }

    fn resume(count: i64) -> Result<Counter, EtfTerm> {
        RESUMES.fetch_add(1, Ordering::SeqCst);
        Ok(Counter {
            count,
            warmed: false,
            timed_out: false,
        })
    }
}

#[test]
fn an_idle_raw_server_hibernates_and_resumes_on_the_next_message() {
    let vm = boot();
    let node = vm.node();
    node.spawn_service_blocking(
        ServiceSpec::gen_server_builder::<SleepyServer>(EtfTerm::SmallInteger(3))
            .hibernate(dreamvm_host_runtime::HibernateAfter::After(
                Duration::from_millis(10),
            ))
            .build()
            .named("sleepy_counter"),
    )
    .expect("hibernating service starts");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while HIBERNATIONS.load(Ordering::SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "idle service hibernates"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let count: (i64, Atom) = node
        .eval_blocking(
            "gen_server",
            "call",
            &[atom("sleepy_counter"), atom("get")],
            Duration::from_secs(5),
        )
        .expect("a hibernated service answers");
    assert_eq!(count, (3, atom("false")));
    assert_eq!(RESUMES.load(Ordering::SeqCst), 1);
    let sleepy = node.whereis("sleepy_counter").expect("still registered");
    assert!(sleepy.exit("shutdown"));
    drop(sleepy);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Answers `sys:terminate/2` with its own `ok`, and takes the default
/// answer for every other `sys` request.
struct CustomTerminateAck;

impl GenServer for CustomTerminateAck {
    type State = ();

    fn init(_args: EtfTerm) -> Result<(), EtfTerm> {
        Ok(())
    }

    fn handle_call(state: (), call: Call, _context: &mut Context<'_>) -> CallReply<()> {
        call.reply(term_atom("ok"), state)
    }

    fn handle_cast(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
        Action::Continue { state }
    }

    fn handle_info(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
        Action::Continue { state }
    }

    fn handle_sys(
        state: (),
        message: &dreamvm_host_runtime::raw_gen_server::SystemMessage,
        _context: &mut Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::SysReply<()> {
        match message {
            dreamvm_host_runtime::raw_gen_server::SystemMessage::Terminate { .. } => {
                dreamvm_host_runtime::raw_gen_server::SysReply::Reply {
                    reply_term: term_atom("ok"),
                    state,
                }
            }
            _ => dreamvm_host_runtime::raw_gen_server::SysReply::Ignore { state },
        }
    }
}

/// `sys:terminate/2` answers `ok` and then stops the server, whether the
/// driver or the callback gives the answer (`sys.erl` `handle_system_msg/8`).
#[test]
fn sys_terminate_answers_ok_and_stops_the_raw_server() {
    let vm = boot();
    let node = vm.node();
    node.spawn_service_blocking(
        ServiceSpec::gen_server::<CounterServer>(EtfTerm::SmallInteger(0)).named("default_ack"),
    )
    .expect("raw service starts");
    node.spawn_service_blocking(
        ServiceSpec::gen_server::<CustomTerminateAck>(EtfTerm::Nil).named("custom_ack"),
    )
    .expect("raw service starts");
    for name in ["default_ack", "custom_ack"] {
        let answer: Atom = node
            .eval_blocking(
                "sys",
                "terminate",
                &[atom(name), atom("normal")],
                Duration::from_secs(5),
            )
            .unwrap_or_else(|e| panic!("sys:terminate({name}) answers: {e}"));
        assert_eq!(answer, atom("ok"), "{name}");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while node.whereis(name).is_some() {
            assert!(std::time::Instant::now() < deadline, "{name} stops");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Records every info message; `log` answers them in arrival order.
struct Recorder;

impl GenServer for Recorder {
    type State = Vec<EtfTerm>;

    fn init(_args: EtfTerm) -> Result<Vec<EtfTerm>, EtfTerm> {
        Ok(Vec::new())
    }

    fn handle_call(
        log: Vec<EtfTerm>,
        call: Call,
        _context: &mut Context<'_>,
    ) -> CallReply<Vec<EtfTerm>> {
        let reply = EtfTerm::List {
            elements: log.clone(),
            tail: Box::new(EtfTerm::Nil),
        };
        call.reply(reply, log)
    }

    fn handle_cast(
        log: Vec<EtfTerm>,
        _message: EtfTerm,
        _context: &mut Context<'_>,
    ) -> Action<Vec<EtfTerm>> {
        Action::Continue { state: log }
    }

    fn handle_info(
        mut log: Vec<EtfTerm>,
        message: EtfTerm,
        _context: &mut Context<'_>,
    ) -> Action<Vec<EtfTerm>> {
        log.push(message);
        Action::Continue { state: log }
    }
}

/// Mail that arrives while a raw server is suspended is handled after
/// `sys:resume/1`, in arrival order and ahead of later mail, as OTP's
/// suspended loop leaves it in the mailbox.
#[test]
fn a_resumed_raw_server_handles_deferred_mail_first_in_order() {
    let vm = boot();
    let node = vm.node();
    let recorder = node
        .spawn_service_blocking(ServiceSpec::gen_server::<Recorder>(EtfTerm::Nil).named("recorder"))
        .expect("raw service starts");
    let sys = |function: &str| {
        let ok: Atom = node
            .eval_blocking("sys", function, &[atom("recorder")], Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("sys:{function} answers: {e}"));
        assert_eq!(ok, atom("ok"));
    };
    sys("suspend");
    for name in ["one", "two", "three"] {
        recorder.send_blocking(atom(name)).expect("send");
    }
    sys("resume");
    // No other mail arrives: the server wakes itself for each deferred message.
    let log: Vec<Atom> = node
        .eval_blocking(
            "gen_server",
            "call",
            &[atom("recorder"), atom("log")],
            Duration::from_secs(5),
        )
        .expect("the resumed server answers");
    assert_eq!(log, [atom("one"), atom("two"), atom("three")]);
    recorder.send_blocking(atom("four")).expect("send");
    let log: Vec<Atom> = node
        .eval_blocking(
            "gen_server",
            "call",
            &[atom("recorder"), atom("log")],
            Duration::from_secs(5),
        )
        .expect("the server answers");
    assert_eq!(log, [atom("one"), atom("two"), atom("three"), atom("four")]);
    drop(recorder);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[dreamvm_nif::beam_module("lists")]
mod lists {
    #[import(process)]
    pub fn seq(from: i64, to: i64) -> Vec<i64>;
}

/// Tells the test that the starting server is registered, then waits for it.
static INIT_REGISTERED: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>> =
    std::sync::Mutex::new(None);
static INIT_PROCEED: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>> =
    std::sync::Mutex::new(None);

/// A [`Recorder`] whose startup continuation runs a same-pid import.
struct ImportingStart;

impl GenServer for ImportingStart {
    type State = Vec<EtfTerm>;

    fn init(_args: EtfTerm) -> Result<Vec<EtfTerm>, EtfTerm> {
        let registered = INIT_REGISTERED.lock().unwrap().take().expect("test sender");
        let proceed = INIT_PROCEED.lock().unwrap().take().expect("test receiver");
        registered.send(()).expect("test waits");
        proceed.recv().expect("test lets init finish");
        Ok(Vec::new())
    }

    fn init_continue(_log: &Vec<EtfTerm>) -> Option<EtfTerm> {
        Some(term_atom("warm"))
    }

    fn handle_continue(
        log: Vec<EtfTerm>,
        _continue_term: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Vec<EtfTerm>> {
        let import = lists::seq_prepare(context, 1, 2).expect("lists:seq/2 prepares");
        Action::import(log, import, |log, _seq, _context| Action::Continue {
            state: log,
        })
    }

    fn handle_call(
        log: Vec<EtfTerm>,
        call: Call,
        context: &mut Context<'_>,
    ) -> CallReply<Vec<EtfTerm>> {
        Recorder::handle_call(log, call, context)
    }

    fn handle_cast(
        log: Vec<EtfTerm>,
        message: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Vec<EtfTerm>> {
        Recorder::handle_cast(log, message, context)
    }

    fn handle_info(
        log: Vec<EtfTerm>,
        message: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Vec<EtfTerm>> {
        Recorder::handle_info(log, message, context)
    }
}

/// Mail that reaches a registered server before its startup continuation
/// runs survives a continuation that runs a same-pid import.
#[test]
fn mail_sent_during_raw_startup_survives_an_importing_continuation() {
    let (registered_tx, registered) = std::sync::mpsc::channel();
    let (proceed, proceed_rx) = std::sync::mpsc::channel();
    *INIT_REGISTERED.lock().unwrap() = Some(registered_tx);
    *INIT_PROCEED.lock().unwrap() = Some(proceed_rx);
    let vm = boot();
    let starter = {
        let node = vm.node().clone();
        std::thread::spawn(move || {
            node.spawn_service_blocking(
                ServiceSpec::gen_server::<ImportingStart>(EtfTerm::Nil).named("early_mail"),
            )
        })
    };
    registered
        .recv_timeout(Duration::from_secs(5))
        .expect("init runs");
    vm.node()
        .send_blocking("early_mail", atom("early"))
        .expect("the name is registered before init");
    proceed.send(()).expect("init waits");
    starter
        .join()
        .expect("starter")
        .expect("raw service starts");
    let log: Vec<Atom> = vm
        .node()
        .eval_blocking(
            "gen_server",
            "call",
            &[atom("early_mail"), atom("log")],
            Duration::from_secs(5),
        )
        .expect("the server answers");
    assert_eq!(log, [atom("early")]);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[dreamvm_nif::beam_module("undef_inside")]
mod undef_inside {
    /// Calls a function of a module that does not exist.
    #[import(process)]
    pub fn call() -> Atom;
}

#[dreamvm_nif::beam_module("no_such_module_for_raw_import")]
mod missing_target {
    #[import(process)]
    pub fn call() -> Atom;
}

/// The missing function `undef_inside` itself calls, which loading that module
/// records as an export stub.
#[dreamvm_nif::beam_module("no_such_module_for_undef_inside")]
mod stubbed_target {
    #[import(process)]
    pub fn f() -> Atom;
}

/// `inner` imports a target that raises `undef` inside itself; `missing` and
/// `stubbed` import targets that do not exist, the second one known to the
/// loader as an export stub. Each replies with the error kind.
struct UndefClassifier;

impl GenServer for UndefClassifier {
    type State = ();

    fn init(_args: EtfTerm) -> Result<(), EtfTerm> {
        Ok(())
    }

    fn handle_call(state: (), call: Call, context: &mut Context<'_>) -> CallReply<()> {
        let import = match &call.request {
            EtfTerm::Atom(a) if a.as_str() == "inner" => undef_inside::call_prepare(context),
            EtfTerm::Atom(a) if a.as_str() == "stubbed" => stubbed_target::f_prepare(context),
            _ => missing_target::call_prepare(context),
        }
        .expect("the import prepares");
        let (_request, from) = call.into_parts();
        CallReply::import(state, import, move |state, result, _context| {
            let kind = match result {
                Err(dreamvm_nif::imports::ImportError::Undef { .. }) => "undef",
                Err(dreamvm_nif::imports::ImportError::Raised(_)) => "raised",
                _ => "other",
            };
            let _ = from.reply(term_atom(kind));
            CallReply::NoReply { state }
        })
    }

    fn handle_cast(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
        Action::Continue { state }
    }

    fn handle_info(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
        Action::Continue { state }
    }
}

/// An `undef` raised after entering an imported function is that call's
/// exception; only a target that does not exist is the import's `undef`.
#[test]
fn a_raw_import_tells_a_missing_target_from_an_undef_inside_it() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(include_bytes!("../../fixtures/undef_inside.beam").to_vec()),
    )
    .expect("VM boots");
    let node = vm.node();
    node.spawn_service_blocking(
        ServiceSpec::gen_server::<UndefClassifier>(EtfTerm::Nil).named("undef_classifier"),
    )
    .expect("raw service starts");
    for (request, kind) in [
        ("inner", "raised"),
        ("missing", "undef"),
        ("stubbed", "undef"),
    ] {
        let answer: Atom = node
            .eval_blocking(
                "gen_server",
                "call",
                &[atom("undef_classifier"), atom(request)],
                Duration::from_secs(5),
            )
            .expect("the server answers");
        assert_eq!(answer, atom(kind), "{request}");
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Atoms and tuples that look like the server's own internal messages are
/// ordinary mail when another process sends them.
#[test]
fn internal_looking_mail_reaches_a_raw_server() {
    let vm = boot();
    let node = vm.node();
    let recorder = node
        .spawn_service_blocking(
            ServiceSpec::gen_server::<Recorder>(EtfTerm::Nil).named("lookalike"),
        )
        .expect("raw service starts");
    for name in [
        "$dreamvm_gen_resume",
        "$dreamvm_gen_wake",
        "$dreamvm_gen_continue",
    ] {
        recorder.send_blocking(atom(name)).expect("send");
    }
    let log: Vec<Atom> = node
        .eval_blocking(
            "gen_server",
            "call",
            &[atom("lookalike"), atom("log")],
            Duration::from_secs(5),
        )
        .expect("the server answers");
    assert_eq!(
        log,
        [
            atom("$dreamvm_gen_resume"),
            atom("$dreamvm_gen_wake"),
            atom("$dreamvm_gen_continue")
        ]
    );
    drop(recorder);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
