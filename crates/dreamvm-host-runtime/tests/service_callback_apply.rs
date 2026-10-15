//! Same-pid BEAM work from typed lifecycle/event and raw event/continue callbacks.
#![cfg(feature = "beam")]
mod common;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    HandleCall, SchedulerRuntime, ServiceContext, ServiceSpec, TypedAction, TypedCallReply,
    TypedGenServer,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use erly_etf::Term;
use erly_symbols::Atom;
use std::{sync::Arc, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(5);
fn atom(name: &str) -> Atom {
    Atom::known(name)
}
fn runtime() -> SchedulerRuntime {
    let mut scheduler = common::scheduler_on_node(AtomTable::default(), BifTable::new(), None);
    let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "convergence_apply_identity",
    ))
    .unwrap();
    let module = dreamvm_ir::lower(&parsed, &BifTable::new()).unwrap();
    scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    SchedulerRuntime::spawn(scheduler).unwrap()
}
fn returned_pid(result: dreamvm_messaging::ProcessApplyResult) -> erly_symbols::Pid {
    let Term::Pid(ref pid) = dreamvm_etf::owned_to_etf(result.unwrap()).unwrap() else {
        panic!("BEAM returned no PID")
    };
    pid.clone()
}
#[derive(Encode, Decode)]
#[term(tuple)]
struct Records;
impl Request for Records {
    type Reply = Vec<Atom>;
}

#[dreamvm_nif::beam_module("convergence_apply_identity")]
mod imported_identity {
    #[import(process)]
    pub(super) fn target_self() -> dreamvm_term::Pid;
}

struct TypedCallbacks {
    records: Vec<Atom>,
}
impl TypedCallbacks {
    fn apply_record(tag: Atom, context:&mut ServiceContext<'_>) -> TypedAction<Self> {
        if tag == atom("park_cast") || tag == atom("park_info") {
            return TypedAction::<Self>::apply(
                atom("convergence_apply_identity"),
                atom("receiving_fun"),
                vec![],
                move |_, result, _| {
                    TypedAction::<Self>::apply_fun(
                        result.unwrap(),
                        vec![],
                        move |state, result, context| {
                            assert_eq!(returned_pid(result), context.self_pid().to_erly());
                            state.records.push(tag);
                            TypedAction::Continue
                        },
                    )
                },
            );
        }
        let call=imported_identity::target_self_prepare(context).unwrap();
        TypedAction::<Self>::import(call,
            move |state, result, context| {
                assert_eq!(result.unwrap(), *context.self_pid());
                state.records.push(tag);
                TypedAction::Continue
            },
        )
    }
}
impl HandleCall<Records> for TypedCallbacks {
    fn handle_call(
        &mut self,
        _: Records,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Vec<Atom>, Self> {
        TypedCallReply::Reply(self.records.clone())
    }
}
impl TypedGenServer for TypedCallbacks {
    type Calls = Records;
    type Cast = Atom;
    type Info = Atom;
    fn started(&mut self, context: &mut ServiceContext<'_>) -> TypedAction<Self> {
        Self::apply_record(atom("started"),context)
    }
    fn handle_cast(&mut self, tag: Atom, context: &mut ServiceContext<'_>) -> TypedAction<Self> {
        Self::apply_record(tag,context)
    }
    fn handle_info(&mut self, tag: Atom, context: &mut ServiceContext<'_>) -> TypedAction<Self> {
        if tag == atom("fun_started") {
            return TypedAction::Continue;
        }
        Self::apply_record(tag,context)
    }
    fn handle_foreign_cast(
        &mut self,
        _: dreamvm_nif::OwnedTerm,
        context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        Self::apply_record(atom("foreign_cast"),context)
    }
    fn handle_foreign_info(
        &mut self,
        _: dreamvm_nif::OwnedTerm,
        context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        Self::apply_record(atom("foreign_info"),context)
    }
}
#[test]
fn typed_started_cast_info_and_foreign_callbacks_apply_as_original_service() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| TypedCallbacks { records: vec![] }))
        .unwrap();
    assert_eq!(
        service.call_blocking(Records, TIMEOUT).unwrap(),
        [atom("started")]
    );
    service.cast_blocking(atom("cast")).unwrap();
    service.send_blocking(atom("info")).unwrap();
    service.cast_blocking(1_u64).unwrap();
    service.send_blocking(2_u64).unwrap();
    assert_eq!(
        service.call_blocking(Records, TIMEOUT).unwrap(),
        [
            atom("started"),
            atom("cast"),
            atom("info"),
            atom("foreign_cast"),
            atom("foreign_info")
        ]
    );
}

struct RawCallbacks;
fn raw_apply_record(
    state: Vec<Atom>,
    tag: Atom,
    next: Option<Atom>,
    context:&mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
) -> dreamvm_host_runtime::raw_gen_server::Action<Vec<Atom>> {
    use dreamvm_host_runtime::raw_gen_server::Action;
    let call=imported_identity::target_self_prepare(context).unwrap();
    Action::import(state,call,
        move |mut state, result, context| {
            assert_eq!(result.unwrap().to_erly(), context.self_pid());
            state.push(tag);
            match next {
                Some(cont) => Action::ContinueWith {
                    state,
                    cont: Term::Atom(cont),
                },
                None => Action::Continue { state },
            }
        },
    )
}
impl dreamvm_host_runtime::raw_gen_server::GenServer for RawCallbacks {
    type State = Vec<Atom>;
    fn init(_: Term) -> Result<Self::State, Term> {
        Ok(vec![])
    }
    fn init_continue(_: &Self::State) -> Option<Term> {
        Some(Term::Atom(atom("first_continue")))
    }
    fn handle_continue(
        state: Self::State,
        msg: Term,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        let Term::Atom(ref tag) = msg else {
            panic!("unexpected continue instruction")
        };
        let next = (*tag == atom("first_continue")).then(|| atom("last_continue"));
        raw_apply_record(state, tag.clone(), next,context)
    }
    fn handle_call(
        state: Self::State,
        call: dreamvm_host_runtime::raw_gen_server::Call,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::CallReply<Self::State> {
        let result = Term::List {
            elements: state.iter().cloned().map(Term::Atom).collect(),
            tail: Box::new(Term::Nil),
        };
        call.reply(result, state)
    }
    fn handle_cast(
        state: Self::State,
        msg: Term,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        let Term::Atom(ref tag) = msg else {
            panic!("unexpected cast")
        };
        raw_apply_record(state, tag.clone(), None,context)
    }
    fn handle_info(
        state: Self::State,
        msg: Term,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        let Term::Atom(ref tag) = msg else {
            panic!("unexpected info")
        };
        raw_apply_record(state, tag.clone(), None,context)
    }
    fn handle_sys(
        state: Self::State,
        message: dreamvm_host_runtime::raw_gen_server::SystemMessage,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::SysReply<Self::State> {
        use dreamvm_host_runtime::raw_gen_server::{SysReply, SystemMessage};
        assert!(matches!(message, SystemMessage::GetState));
        let records = Term::List {
            elements: state.iter().cloned().map(Term::Atom).collect(),
            tail: Box::new(Term::Nil),
        };
        SysReply::Reply {
            reply_term: Term::Tuple(vec![Term::Atom(atom("ok")), records]),
            state,
        }
    }
}
#[test]
fn raw_continue_chain_cast_and_info_apply_before_next_callback() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawCallbacks>(Term::Nil))
        .unwrap();
    assert_eq!(
        service.call_blocking(Records, TIMEOUT).unwrap(),
        [atom("first_continue"), atom("last_continue")]
    );
    service.cast_blocking(atom("cast")).unwrap();
    service.send_blocking(atom("info")).unwrap();
    assert_eq!(
        service.call_blocking(Records, TIMEOUT).unwrap(),
        [
            atom("first_continue"),
            atom("last_continue"),
            atom("cast"),
            atom("info")
        ]
    );
}

fn wait_for_applied_receive(service: &dreamvm_host_runtime::ProcessHandle, mail: usize) {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let summary = service.summary_blocking().unwrap().unwrap();
        // Only the applied closure publishes fun_started. The mailbox also
        // contains the explicitly queued callback envelopes for this leg.
        if summary.status == "waiting" && summary.message_queue_len == mail {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "applied receive did not reach its mailbox witness: {summary:?}"
        );
        std::thread::yield_now();
    }
}
#[test]
fn typed_cast_and_info_keep_later_callbacks_queued_during_applied_receive() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| TypedCallbacks { records: vec![] }))
        .unwrap();
    assert_eq!(
        service.call_blocking(Records, TIMEOUT).unwrap(),
        [atom("started")]
    );
    service.cast_blocking(atom("park_cast")).unwrap();
    wait_for_applied_receive(&service, 1);
    service.send_blocking(atom("park_info")).unwrap();
    let queued = service.clone();
    let query = std::thread::spawn(move || queued.call_blocking(Records, TIMEOUT).unwrap());
    wait_for_applied_receive(&service, 3);
    service.send_blocking(atom("fun_release")).unwrap();
    wait_for_applied_receive(&service, 2);
    service.send_blocking(atom("fun_release")).unwrap();
    assert_eq!(
        query.join().unwrap(),
        [atom("started"), atom("park_cast"), atom("park_info")]
    );
}

struct RawReceivingContinue;
impl dreamvm_host_runtime::raw_gen_server::GenServer for RawReceivingContinue {
    type State = Vec<Atom>;
    fn init(_: Term) -> Result<Self::State, Term> {
        Ok(vec![])
    }
    fn init_continue(_: &Self::State) -> Option<Term> {
        Some(Term::Atom(atom("park_continue")))
    }
    fn handle_continue(
        mut state: Self::State,
        msg: Term,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        use dreamvm_host_runtime::raw_gen_server::Action;
        if msg == Term::Atom(atom("tail_continue")) {
            state.push(atom("tail_continue"));
            return Action::Continue { state };
        }
        Action::apply(
            state,
            atom("convergence_apply_identity"),
            atom("receiving_fun"),
            vec![],
            |state, result, _| {
                Action::apply_fun(
                    state,
                    result.unwrap(),
                    vec![],
                    |mut state, result, context| {
                        assert_eq!(returned_pid(result), context.self_pid());
                        state.push(atom("continued"));
                        Action::ContinueWith {
                            state,
                            cont: Term::Atom(atom("tail_continue")),
                        }
                    },
                )
            },
        )
    }
    fn handle_call(
        state: Self::State,
        call: dreamvm_host_runtime::raw_gen_server::Call,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::CallReply<Self::State> {
        <RawCallbacks as dreamvm_host_runtime::raw_gen_server::GenServer>::handle_call(
            state, call, context,
        )
    }
    fn handle_cast(
        state: Self::State,
        msg: Term,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        <RawCallbacks as dreamvm_host_runtime::raw_gen_server::GenServer>::handle_cast(
            state, msg, context,
        )
    }
    fn handle_info(
        state: Self::State,
        msg: Term,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        if msg == Term::Atom(atom("fun_started")) {
            return dreamvm_host_runtime::raw_gen_server::Action::Continue { state };
        }
        <RawCallbacks as dreamvm_host_runtime::raw_gen_server::GenServer>::handle_info(
            state, msg, context,
        )
    }
}
#[test]
fn raw_continue_receives_then_finishes_its_chain_before_queued_cast_and_call() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawReceivingContinue>(Term::Nil))
        .unwrap();
    wait_for_applied_receive(&service, 1);
    service.cast_blocking(atom("cast")).unwrap();
    let queued = service.clone();
    let query = std::thread::spawn(move || queued.call_blocking(Records, TIMEOUT).unwrap());
    wait_for_applied_receive(&service, 3);
    service.send_blocking(atom("fun_release")).unwrap();
    assert_eq!(
        query.join().unwrap(),
        [atom("continued"), atom("tail_continue"), atom("cast")]
    );
}

#[test]
fn raw_system_reply_keeps_exact_original_tag_and_state_after_apply() {
    let runtime = runtime();
    let service = runtime
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawCallbacks>(Term::Nil))
        .unwrap();
    let expected = vec![atom("first_continue"), atom("last_continue")];
    assert_eq!(service.call_blocking(Records, TIMEOUT).unwrap(), expected);
    let reference = runtime.node().make_ref().unwrap();
    let server = service.pid().clone();
    let (done, received) = std::sync::mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::async_task(
            move |mut context| async move {
                context
                    .send(
                        &server,
                        (
                            atom("system"),
                            (context.self_pid().clone(), reference.clone()),
                            atom("get_state"),
                        ),
                    )
                    .unwrap();
                let Some(dreamvm_messaging::Delivery::Info((returned, (ok, records)))) = context
                    .recv::<(dreamvm_term::Ref, (Atom, Vec<Atom>))>()
                    .await
                else {
                    panic!("missing actual system reply")
                };
                assert_eq!(returned, reference);
                assert_eq!(ok, atom("ok"));
                done.send(records).unwrap();
                Ok(())
            },
        ))
        .unwrap();
    assert_eq!(received.recv_timeout(TIMEOUT).unwrap(), expected);
    assert_eq!(service.call_blocking(Records, TIMEOUT).unwrap(), expected);
}
