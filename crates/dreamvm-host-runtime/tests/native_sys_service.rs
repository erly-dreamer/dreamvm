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

#[derive(Default)]
struct State {
    trace: u64,
}
impl Drop for State {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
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
    type Calls = dreamvm_host_runtime::calls![Inspect, PushCall];
    type Cast = Atom;
    type Info = Atom;
    fn handle_cast(&mut self, msg: Atom, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        assert_eq!(msg.as_str(), "cast");
        self.trace = self.trace * 10 + 2;
        TypedAction::Continue
    }
    fn handle_info(&mut self, msg: Atom, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        assert_eq!(msg.as_str(), "info");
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
    fn handle_info(mut state: State, msg: Term, _: &mut raw::Context<'_>) -> raw::Action<State> {
        assert_eq!(msg, Term::Atom(Atom::known("info")));
        state.trace = state.trace * 10 + 3;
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
    roundtrip(false);
}
#[test]
fn raw_sys_suspension_preserves_original_mail_and_fifo() {
    roundtrip(true);
}

fn roundtrip(raw: bool) {
    let _guard = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    DROPS.store(0, Ordering::SeqCst);
    TERMINATES.store(0, Ordering::SeqCst);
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
    let oracle = std::process::Command::new("timeout")
        .arg("15s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2", "-noshell", "-noinput", "-pa"])
        .arg(&ebin)
        .arg("-eval")
        .arg("io:format(\"SYS=~w~n\",[native_sys_service:run()]),halt(0).")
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
            "roundtrip",
            &[service.clone()],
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
    assert_eq!(
        vm.node()
            .call_blocking(Atom::known("native_sys_policy"), Inspect, TIMEOUT)
            .unwrap(),
        (service, 123)
    );
    assert_eq!(DROPS.load(Ordering::SeqCst), 0);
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
    assert_eq!(DROPS.load(Ordering::SeqCst), 1);
    assert_eq!(TERMINATES.load(Ordering::SeqCst), 1);
    assert_eq!(
        vm.stop_blocking(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
    assert_eq!(DROPS.load(Ordering::SeqCst), 1);
}
