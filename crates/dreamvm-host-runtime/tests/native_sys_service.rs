//! Actual OTP sys requests share a serialized native service's original inbox.
#![cfg(all(feature = "beam", unix))]

use dreamvm_host_runtime::raw_gen_server as raw;
use dreamvm_host_runtime::{
    HandleCall, ServiceContext, ServiceSpec, TypedAction, TypedCallReply, TypedGenServer, Vm,
    VmConfig,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_term::Pid;
use erly_etf::Term;
use erly_symbols::Atom;
use std::{
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(10);
static SERIAL: Mutex<()> = Mutex::new(());
static DROPS: AtomicUsize = AtomicUsize::new(0);
static TERMINATES: AtomicUsize = AtomicUsize::new(0);
static DROPPED_TRACE: AtomicUsize = AtomicUsize::new(0);
static HELD_DROPS: AtomicUsize = AtomicUsize::new(0);
static HELD_RESUMES: AtomicUsize = AtomicUsize::new(0);
static DEFERRED_DROPS: AtomicUsize = AtomicUsize::new(0);

#[dreamvm_nif::beam_module("native_sys_service")]
mod beam {
    #[import(process)]
    pub(super) fn held_callback(observer: erly_symbols::Atom) -> erly_symbols::Atom;
}
struct Held;
impl Drop for Held {
    fn drop(&mut self) {
        HELD_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
struct Deferred;
impl Drop for Deferred {
    fn drop(&mut self) {
        DEFERRED_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct Inspect;
impl Request for Inspect {
    type Reply = (Pid, u64);
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct PushCall;
impl Request for PushCall {
    type Reply = (Pid, u64);
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct ArmTimeout;
impl Request for ArmTimeout {
    type Reply = Atom;
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct Defer;
impl Request for Defer {
    type Reply = (Pid, u64);
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct ReleaseDeferred;
impl Request for ReleaseDeferred {
    type Reply = (Pid, u64);
}
#[derive(Decode, Encode)]
#[term(tuple)]
struct Hold {
    observer: Atom,
}
impl Request for Hold {
    type Reply = (Pid, u64);
}

#[derive(Default)]
struct State {
    trace: u64,
    deferred: Option<tokio::sync::oneshot::Sender<(Pid, u64)>>,
}
impl Drop for State {
    fn drop(&mut self) {
        DROPPED_TRACE.fetch_add(usize::try_from(self.trace).unwrap(), Ordering::SeqCst);
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
impl HandleCall<Hold> for State {
    fn handle_call(
        &mut self,
        request: Hold,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<(Pid, u64), Self> {
        let held = Held;
        let call = beam::held_callback_prepare(ctx, request.observer).unwrap();
        TypedCallReply::<_, Self>::import(call, move |state, result, context| {
            assert_eq!(result.unwrap().as_str(), "ok");
            HELD_RESUMES.fetch_add(1, Ordering::SeqCst);
            drop(held);
            TypedCallReply::Reply((context.self_pid().clone(), state.trace))
        })
    }
}
impl HandleCall<Inspect> for State {
    fn handle_call(
        &mut self,
        _: Inspect,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<(Pid, u64), Self> {
        TypedCallReply::Reply((ctx.self_pid().clone(), self.trace))
    }
}
impl HandleCall<PushCall> for State {
    fn handle_call(
        &mut self,
        _: PushCall,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<(Pid, u64), Self> {
        self.trace = self.trace * 10 + 1;
        TypedCallReply::Reply((ctx.self_pid().clone(), self.trace))
    }
}
impl TypedGenServer for State {
    type Calls =
        dreamvm_host_runtime::calls![Inspect, PushCall, Hold, ArmTimeout, Defer, ReleaseDeferred];
    type Cast = Atom;
    type Info = Atom;
    fn trap_exit() -> bool {
        true
    }
    fn handle_cast(&mut self, msg: Atom, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        assert_eq!(msg.as_str(), "cast");
        self.trace = self.trace * 10 + 2;
        TypedAction::Continue
    }
    fn handle_info(&mut self, msg: Atom, ctx: &mut ServiceContext<'_>) -> TypedAction<Self> {
        match msg.as_str() {
            "info" => self.trace = self.trace * 10 + 3,
            "timeout" => {
                self.trace = self.trace * 10 + 4;
                ctx.send(
                    Atom::known("native_sys_timer"),
                    (Atom::known("timer_fired"), ctx.self_pid().clone()),
                )
                .unwrap();
            }
            _ => panic!("defined ordinary info"),
        }
        TypedAction::Continue
    }
    fn inspect_state(&self) -> Option<OwnedTerm> {
        Some(OwnedTerm::portable_small(self.trace as i64).unwrap())
    }
    fn terminate(self, _: OwnedTerm, _: &mut ServiceContext<'_>) {
        TERMINATES.fetch_add(1, Ordering::SeqCst);
    }
}
impl HandleCall<ArmTimeout> for State {
    fn handle_call(
        &mut self,
        _: ArmTimeout,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        TypedCallReply::ReplyTimeout {
            reply: Atom::known("armed"),
            after: Duration::from_millis(100),
        }
    }
}
impl HandleCall<Defer> for State {
    fn handle_call(
        &mut self,
        _: Defer,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<(Pid, u64), Self> {
        let (send, receive) = tokio::sync::oneshot::channel();
        assert!(self.deferred.replace(send).is_none());
        let deferred = Deferred;
        TypedCallReply::defer(async move {
            let _deferred = deferred;
            receive
                .await
                .expect("the later serialized callback supplies the original reply")
        })
    }
}
impl HandleCall<ReleaseDeferred> for State {
    fn handle_call(
        &mut self,
        _: ReleaseDeferred,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<(Pid, u64), Self> {
        let reply = (ctx.self_pid().clone(), self.trace);
        self.deferred.take().unwrap().send(reply.clone()).unwrap();
        TypedCallReply::Reply(reply)
    }
}

struct Raw;
impl raw::GenServer for Raw {
    type State = State;
    fn init(_: Term) -> Result<State, Term> {
        Ok(State::default())
    }
    fn handle_call(
        mut state: State,
        call: raw::Call,
        ctx: &mut raw::Context<'_>,
    ) -> raw::CallReply<State> {
        let Term::Tuple(fields) = &call.request else {
            panic!("tagged request")
        };
        let Term::Atom(tag) = &fields[0] else {
            panic!("request tag")
        };
        if tag.as_str() == "hold" {
            let Term::Atom(observer) = &fields[1] else {
                panic!("original observer name")
            };
            let prepared = beam::held_callback_prepare(ctx, observer.clone()).unwrap();
            let held = Held;
            return raw::CallReply::import(state, prepared, move |state, result, context| {
                assert_eq!(result.unwrap().as_str(), "ok");
                HELD_RESUMES.fetch_add(1, Ordering::SeqCst);
                drop(held);
                let reply = Term::Tuple(vec![
                    Term::Pid(context.self_pid()),
                    Term::Integer(state.trace as i32),
                ]);
                call.reply(reply, state)
            });
        }
        if tag.as_str() == "arm_timeout" {
            return call.reply_timeout(Term::Atom(Atom::known("armed")), state, 100);
        }
        match tag.as_str() {
            "inspect" => {}
            "push_call" => state.trace = state.trace * 10 + 1,
            _ => panic!("unknown request"),
        }
        call.reply(
            Term::Tuple(vec![
                Term::Pid(ctx.self_pid()),
                Term::Integer(state.trace as i32),
            ]),
            state,
        )
    }
    fn handle_cast(mut state: State, msg: Term, _: &mut raw::Context<'_>) -> raw::Action<State> {
        assert_eq!(msg, Term::Atom(Atom::known("cast")));
        state.trace = state.trace * 10 + 2;
        raw::Action::Continue { state }
    }
    fn handle_info(mut state: State, msg: Term, ctx: &mut raw::Context<'_>) -> raw::Action<State> {
        match &msg {
            Term::Atom(tag) if tag.as_str() == "info" => state.trace = state.trace * 10 + 3,
            Term::Atom(tag) if tag.as_str() == "timeout" => {
                state.trace = state.trace * 10 + 4;
                ctx.send(
                    Term::Atom(Atom::known("native_sys_timer")),
                    Term::Tuple(vec![
                        Term::Atom(Atom::known("timer_fired")),
                        Term::Pid(ctx.self_pid()),
                    ]),
                )
                .unwrap();
            }
            _ => panic!("defined ordinary info"),
        }
        raw::Action::Continue { state }
    }
    fn handle_sys(
        state: State,
        msg: raw::SystemMessage,
        _: &mut raw::Context<'_>,
    ) -> raw::SysReply<State> {
        match msg {
            raw::SystemMessage::GetState => raw::SysReply::Reply {
                reply_term: Term::Tuple(vec![
                    Term::Atom(Atom::known("ok")),
                    Term::Integer(state.trace as i32),
                ]),
                state,
            },
            _ => raw::SysReply::Ignore { state },
        }
    }
    fn terminate(_: Term, _: State, _: &mut raw::Context<'_>) {
        TERMINATES.fetch_add(1, Ordering::SeqCst);
    }
}

fn prepare_sys_policy(
    arguments: OwnedTerm,
    name: Atom,
    runtime: &tokio::runtime::Handle,
) -> Result<dreamvm_host_runtime::PlannedChild, dreamvm_sched::SelectedNativeChildFactoryRefusal> {
    let arguments = dreamvm_etf::owned_to_etf(arguments).unwrap();
    let Term::List { elements, tail } = &arguments else {
        panic!("the real application supplies one service kind")
    };
    assert_eq!(**tail, Term::Nil);
    let spec = match elements.as_slice() {
        [Term::Atom(kind)] if kind.as_str() == "typed" => ServiceSpec::typed(State::default),
        [Term::Atom(kind)] if kind.as_str() == "raw" => ServiceSpec::gen_server::<Raw>(Term::Nil),
        _ => panic!("the real application supplies its selected service kind"),
    };
    Ok(spec.registered(name).start(runtime))
}
inventory::submit! {
    dreamvm_host_runtime::CompiledNativeChildRegistration {
        name: "native_sys_factory",
        prepare: prepare_sys_policy,
    }
}

#[test]
fn typed_sys_suspension_preserves_original_mail_and_fifo() {
    probe(false, "roundtrip");
}
#[test]
fn raw_sys_suspension_preserves_original_mail_and_fifo() {
    probe(true, "roundtrip");
}
#[test]
fn raw_suspend_ack_waits_for_the_active_callback_boundary() {
    probe(true, "callback_boundary");
}
#[test]
fn application_stop_terminates_a_suspended_typed_service() {
    probe(false, "stop_suspended");
}
#[test]
fn kill_retires_a_suspended_raw_service_and_supervisor_replaces_it() {
    probe(true, "kill_suspended");
}
#[test]
fn public_vm_stop_retires_a_suspended_typed_service() {
    probe(false, "prepare_close");
}
#[test]
fn resume_restarts_the_full_relative_typed_receive_timeout() {
    probe(false, "timeout_restart");
}
#[test]
fn deferred_reply_does_not_block_the_serialized_sys_boundary() {
    probe(false, "deferred_boundary");
}

fn probe(raw: bool, function: &str) {
    let _guard = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for counter in [
        &DROPS,
        &TERMINATES,
        &DROPPED_TRACE,
        &HELD_DROPS,
        &HELD_RESUMES,
        &DEFERRED_DROPS,
    ] {
        counter.store(0, Ordering::SeqCst);
    }
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let ebin = scratch.path().join("native_sys_probe-1/ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    std::fs::write(
        ebin.join("native_sys_service.beam"),
        dreamvm_test_fixtures::fixture_bytes("native_sys_service"),
    )
    .unwrap();
    let kind = if raw { "raw" } else { "typed" };
    std::fs::write(ebin.join("native_sys_probe.app"), format!("{{application,native_sys_probe,[{{vsn,\"1\"}},{{modules,[native_sys_service]}},{{applications,[kernel,stdlib]}},{{mod,{{native_sys_service,[]}}}},{{env,[{{kind,{kind}}}]}}]}}.")).unwrap();
    let run = match function {
        "roundtrip" => "run",
        "callback_boundary" => "run_boundary",
        "stop_suspended" => "run_stop",
        "kill_suspended" => "run_kill",
        "prepare_close" => "run_close",
        "timeout_restart" => "run_timeout",
        "deferred_boundary" => "run_deferred",
        _ => unreachable!(),
    };
    let oracle = std::process::Command::new("timeout")
        .arg("15s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2", "-noshell", "-noinput", "-pa"])
        .arg(&ebin)
        .arg("-eval")
        .arg(format!(
            "io:format(\"SYS=~w~n\",[native_sys_service:{run}()]),halt(0)."
        ))
        .output()
        .unwrap();
    assert!(
        oracle.status.success(),
        "OTP: {} {}",
        String::from_utf8_lossy(&oracle.stdout),
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert!(
        String::from_utf8_lossy(&oracle.stdout)
            .lines()
            .any(|line| line == "SYS={true,true,true}")
    );
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dirs([otp.root().join("lib"), scratch.path().to_path_buf()])
            .start_application("native_sys_probe"),
    )
    .unwrap();
    let service: Pid = vm
        .node()
        .eval_blocking("native_sys_service", "target", &[] as &[i64], TIMEOUT)
        .unwrap();
    let result: (bool, bool, bool) = vm
        .node()
        .eval_blocking(
            "native_sys_service",
            function,
            std::slice::from_ref(&service),
            TIMEOUT,
        )
        .unwrap_or_else(|error| match error {
            dreamvm_host_runtime::EvalError::Raised(exception) => panic!(
                "ordinary sys control raised {:?}: {:?}, {:?}",
                exception.class,
                dreamvm_etf::owned_to_etf(exception.reason),
                dreamvm_etf::owned_to_etf(exception.stacktrace)
            ),
            other => panic!("ordinary sys control: {other:?}"),
        });
    assert_eq!(result, (true, true, true));
    if matches!(
        function,
        "roundtrip" | "callback_boundary" | "timeout_restart" | "deferred_boundary"
    ) {
        assert_eq!(
            vm.node()
                .call_blocking(Atom::known("native_sys_policy"), Inspect, TIMEOUT)
                .unwrap(),
            (
                service,
                match function {
                    "roundtrip" => 123,
                    "timeout_restart" => 4,
                    _ => 0,
                }
            )
        );
    }
    let already_stopped = function == "stop_suspended";
    assert_eq!(
        DROPS.load(Ordering::SeqCst),
        usize::from(matches!(function, "stop_suspended" | "kill_suspended"))
    );
    if !already_stopped && function != "prepare_close" {
        let stopped: Atom = vm
            .node()
            .eval_blocking(
                "application",
                "stop",
                &[Atom::known("native_sys_probe")],
                TIMEOUT,
            )
            .unwrap();
        assert_eq!(stopped.as_str(), "ok");
    }
    assert_eq!(
        vm.stop_blocking(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
    assert_eq!(
        DROPS.load(Ordering::SeqCst),
        if function == "kill_suspended" { 2 } else { 1 }
    );
    assert_eq!(TERMINATES.load(Ordering::SeqCst), 1);
    assert_eq!(
        DROPPED_TRACE.load(Ordering::SeqCst),
        match function {
            "roundtrip" => 123,
            "timeout_restart" => 4,
            _ => 0,
        }
    );
    assert_eq!(
        HELD_DROPS.load(Ordering::SeqCst),
        usize::from(function == "callback_boundary")
    );
    assert_eq!(
        HELD_RESUMES.load(Ordering::SeqCst),
        usize::from(function == "callback_boundary")
    );
    assert_eq!(
        DEFERRED_DROPS.load(Ordering::SeqCst),
        usize::from(function == "deferred_boundary")
    );
}
