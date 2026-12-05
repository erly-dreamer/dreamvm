//! `erlang:trace/3` on a Rust process home emits the trace messages a BEAM
//! process would.
//!
//! The committed `native_trace_contract` bytecode traces each home with
//! `'receive'` or `send` and checks the events it collects, in order, against
//! what pinned OTP emits for a stock gen_server. `otp_reference_passes_the_
//! trace_contract` runs the same checks under pinned `erl`.

#[cfg(feature = "tokio")]
use std::sync::mpsc;
use std::time::Duration;

#[cfg(feature = "fiber")]
use dreamvm_host_runtime::Dest;
use dreamvm_host_runtime::raw_gen_server::{Action, Call, CallReply, Context, EtfTerm, GenServer};
use dreamvm_host_runtime::{
    Delivery, EvalError, HandleCall, NoMessage, ProcessDest, ProcessHandle, ProcessSpec,
    ServiceContext, ServiceSpec, ShutdownOutcome, TypedCallReply, TypedGenServer, Vm, VmConfig,
    atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_nif::{Atom, BeamDecode as Decode, BeamEncode as Encode, Pid, Request};

const MODULE: &str = "native_trace_contract";
const TIMEOUT: Duration = Duration::from_secs(10);

/// `{trace_req, N, Caller}`: send `{before_reply, N}` to `Caller`, a pid or a
/// registered name, then reply `N`.
#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct TraceReq {
    sequence: i64,
    caller: OwnedTerm,
}

impl TraceReq {
    fn before_reply(&self) -> (Atom, i64) {
        (atom("before_reply"), self.sequence)
    }

    /// Where `{before_reply, N}` goes.
    fn caller(&self) -> ProcessDest {
        match self.caller.as_atom() {
            Some(name) => ProcessDest::from(name),
            None => ProcessDest::from(self.caller.decode::<Pid>().expect("a pid or a name")),
        }
    }

    /// [`Self::caller`] for a fiber.
    #[cfg(feature = "fiber")]
    fn fiber_caller(&self) -> Dest {
        match self.caller.as_atom() {
            Some(name) => Dest::from(name.as_str()),
            None => Dest::from(self.caller.decode::<Pid>().expect("a pid or a name")),
        }
    }
}

fn boot() -> Vm {
    Vm::start_blocking(
        VmConfig::new()
            .with_beam_bytes(dreamvm_test_support::fixtures::fixture_bytes(MODULE).to_vec()),
    )
    .expect("VM boots with the trace contract")
}

/// Runs `check` against `target` and asserts the contract's `ok`.
fn assert_contract(vm: &Vm, check: &str, target: &ProcessHandle) {
    let outcome: OwnedTerm = match vm
        .node()
        .eval_blocking(MODULE, check, &[target.pid()], TIMEOUT)
    {
        Ok(outcome) => outcome,
        Err(EvalError::Raised { class, reason, .. }) => {
            panic!(
                "{MODULE}:{check} raised {class:?}:{:?}",
                readable(vm, reason)
            )
        }
        Err(error) => panic!("{MODULE}:{check} fails: {error:?}"),
    };
    if outcome.as_atom() != Some(atom("ok")) {
        panic!(
            "{MODULE}:{check} on {target:?} returned {:?}",
            readable(vm, outcome)
        );
    }
}

/// `term` as an ETF value, for a failure message.
fn readable(vm: &Vm, term: OwnedTerm) -> EtfTerm {
    let node = vm.node();
    let binary: OwnedTerm = node
        .eval_blocking("erlang", "term_to_binary", &[term], TIMEOUT)
        .expect("term_to_binary/1");
    let bytes: Vec<u8> = node
        .eval_blocking("erlang", "binary_to_list", &[binary], TIMEOUT)
        .expect("binary_to_list/1");
    erly_etf::decode_with_prefix(&bytes).expect("external term format")
}

/// The receive and send checks, for a home that answers `TraceReq`.
fn assert_traced_like_beam(vm: Vm, target: &ProcessHandle) {
    assert_contract(&vm, "receive_events", target);
    assert_contract(&vm, "send_events", target);
    assert_contract(&vm, "named_send_events", target);
    assert!(target.exit("kill"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn otp_reference_passes_the_trace_contract() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let code_dir = tempfile::tempdir().expect("scratch code directory");
    std::fs::write(
        code_dir.path().join(format!("{MODULE}.beam")),
        dreamvm_test_support::fixtures::fixture_bytes(MODULE),
    )
    .expect("write the contract module");
    let oracle = std::process::Command::new(otp.executable("erl").expect("pinned erl"))
        .arg("-noshell")
        .arg("-pa")
        .arg(code_dir.path())
        .arg("-eval")
        .arg(format!("io:format(\"~0p\", [{MODULE}:oracle()]), halt()."))
        .output()
        .expect("run the OTP reference");
    assert_eq!(
        String::from_utf8_lossy(&oracle.stdout),
        "{ok,ok,ok,ok}",
        "stderr: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
}

#[test]
#[cfg(feature = "tokio")]
fn async_home_is_traced_like_a_beam_process() {
    let vm = boot();
    let target = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            while let Some(delivery) = ctx.recv::<TraceReq>().await {
                if let Delivery::Call { msg, from } = delivery {
                    ctx.send(msg.caller(), msg.before_reply()).ok();
                    ctx.reply(from, msg.sequence).ok();
                }
            }
            Ok(())
        }))
        .expect("async home starts");
    assert_traced_like_beam(vm, &target);
}

#[test]
fn thread_home_is_traced_like_a_beam_process() {
    let vm = boot();
    let target = vm
        .node()
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            while let Some(delivery) = ctx.recv::<TraceReq>() {
                if let Delivery::Call { msg, from } = delivery {
                    ctx.send(msg.caller(), msg.before_reply()).ok();
                    ctx.reply(from, msg.sequence).ok();
                }
            }
            Ok(())
        }))
        .expect("thread home starts");
    assert_traced_like_beam(vm, &target);
}

#[test]
#[cfg(feature = "fiber")]
fn fiber_home_is_traced_like_a_beam_process() {
    let vm = boot();
    let target = vm
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(|fiber| {
            loop {
                if let Delivery::Call { msg, from } = fiber.recv::<TraceReq>() {
                    fiber.send(msg.fiber_caller(), msg.before_reply()).ok();
                    fiber.reply(from, msg.sequence).ok();
                }
            }
        }))
        .expect("fiber home starts");
    assert_traced_like_beam(vm, &target);
}

struct Echo;

impl TypedGenServer for Echo {
    type Calls = TraceReq;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<TraceReq> for Echo {
    fn handle_call(
        &mut self,
        request: TraceReq,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        context.send(request.caller(), request.before_reply()).ok();
        TypedCallReply::Reply(request.sequence)
    }
}

#[test]
fn typed_service_is_traced_like_a_beam_process() {
    let vm = boot();
    let target = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| Echo))
        .expect("typed service starts");
    assert_traced_like_beam(vm, &target);
}

struct RawEcho;

impl GenServer for RawEcho {
    type State = ();

    fn init(_: EtfTerm) -> Result<(), EtfTerm> {
        Ok(())
    }

    fn handle_call(state: (), call: Call, context: &mut Context<'_>) -> CallReply<()> {
        let EtfTerm::Tuple(request) = &call.request else {
            panic!("a tagged trace request, got {:?}", call.request);
        };
        let [_, sequence, caller] = request.as_slice() else {
            panic!("{{trace_req, N, Caller}}, got {request:?}");
        };
        let before_reply =
            EtfTerm::Tuple(vec![EtfTerm::Atom(atom("before_reply")), sequence.clone()]);
        context.send(caller, &before_reply).ok();
        let sequence = sequence.clone();
        call.reply(sequence, state)
    }

    fn handle_cast(state: (), _: EtfTerm, _: &mut Context<'_>) -> Action<()> {
        Action::Continue { state }
    }

    fn handle_info(state: (), _: EtfTerm, _: &mut Context<'_>) -> Action<()> {
        Action::Continue { state }
    }
}

#[test]
fn raw_gen_server_is_traced_like_a_beam_process() {
    let vm = boot();
    let target = vm
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawEcho>(EtfTerm::Nil))
        .expect("raw gen_server starts");
    assert_traced_like_beam(vm, &target);
}

/// A body that never reads its mailbox until the test releases it.
#[test]
#[cfg(feature = "tokio")]
fn messages_to_a_home_that_is_not_receiving_are_traced_when_queued() {
    let vm = boot();
    let (release_async, async_released) = tokio::sync::oneshot::channel::<()>();
    let async_home = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = async_released.await;
            Ok(())
        }))
        .expect("async home starts");
    let (release_thread, thread_released) = mpsc::channel::<()>();
    let thread_home = vm
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let _ = thread_released.recv();
            Ok(())
        }))
        .expect("thread home starts");
    assert_contract(&vm, "parked_receive", &async_home);
    assert_contract(&vm, "parked_receive", &thread_home);
    release_async.send(()).expect("async home waits");
    release_thread.send(()).expect("thread home waits");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[cfg(feature = "tokio")]
const BUDGET_PROBE: &str = r#"-module(home_send_budget).
-export([check/1]).

%% Two sessions with room for one event each share a tracer of `Home`'s
%% sends. One send fills the tracer's queue for one session, so the other
%% session's event is dropped.
check(Home) ->
    Tracer = spawn(fun Sink() -> receive _ -> Sink() end end),
    Sessions = [erts_internal:trace_session_create(Name, Tracer,
                                                   #{budget => {max_queue, 1}})
                || Name <- [home_first, home_second]],
    [1 = erts_internal:trace(S, Home, true, [send]) || S <- Sessions],
    Home ! self(),
    receive pong -> ok after 5000 -> error(no_pong) end,
    [D1, D2] = [element(2, erts_internal:trace_info(S, trace, dropped)) || S <- Sessions],
    [true = erts_internal:trace_session_destroy(S) || S <- Sessions],
    exit(Tracer, kill),
    D1 + D2.
"#;

#[test]
#[cfg(feature = "tokio")]
fn home_send_budget_counts_each_session_event_of_one_send() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let dir = tempfile::tempdir().expect("scratch code directory");
    let source = dir.path().join("home_send_budget.erl");
    std::fs::write(&source, BUDGET_PROBE).expect("write the budget probe");
    let status = std::process::Command::new(otp.executable("erlc").expect("pinned erlc"))
        .arg("-o")
        .arg(dir.path())
        .arg(&source)
        .stdin(std::process::Stdio::null())
        .status()
        .expect("run erlc");
    assert!(status.success(), "erlc failed");
    let beam = std::fs::read(dir.path().join("home_send_budget.beam")).expect("read beam");
    let vm = Vm::start_blocking(VmConfig::new().with_beam_bytes(beam)).expect("VM boots");
    let home = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            while let Some(delivery) = ctx.recv::<Pid>().await {
                if let Delivery::Info(caller) = delivery {
                    ctx.send(ProcessDest::from(caller), atom("pong")).ok();
                }
            }
            Ok(())
        }))
        .expect("async home starts");
    let dropped: i64 = vm
        .node()
        .eval_blocking("home_send_budget", "check", &[home.pid()], TIMEOUT)
        .expect("check/1");
    assert_eq!(dropped, 1, "one of the two session events is over budget");
    assert!(home.exit("kill"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
