//! Ordinary gen_server calls and registry callbacks under the original Rust pid.
#![cfg(feature = "beam")]
mod common;

use dreamvm_atom_table::AtomTable;
use dreamvm_host_runtime::raw_gen_server::{Action, Call, CallReply, Context, GenServer};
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
struct Echo;
impl GenServer for Echo {
    type State = ();
    fn init(_: Term) -> Result<(), Term> {
        Ok(())
    }
    fn handle_cast(state: (), _: Term, _: &mut Context<'_>) -> Action<()> {
        Action::Continue { state }
    }
    fn handle_info(state: (), _: Term, _: &mut Context<'_>) -> Action<()> {
        Action::Continue { state }
    }
    fn handle_call(state: (), call: Call, _: &mut Context<'_>) -> CallReply<()> {
        let Term::Tuple(fields) = &call.request else {
            panic!("typed request tuple");
        };
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0], Term::Atom(atom("inspect")));
        let Term::List { elements, tail } = &fields[1] else {
            panic!("typed values list");
        };
        assert_eq!(tail.as_ref(), &Term::Nil);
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
