//! Receive tracing across the public Rust process homes.
//!
//! These tests cross the real `Node` ingress, scheduler-owned mailbox, native
//! bridge, and host body. They arm tracing through `erlang:trace/3`, then prove
//! the trace tuple has OTP's exact shape and preserves mailbox enqueue order.
//! Callback replies separately prove that tracing does not disturb the native
//! body's message handling.

#![cfg(feature = "beam")]

mod common;

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::raw_gen_server::{Call, CallReply, CastReply, GenServer, InfoReply};
use dreamvm_host_runtime::{ProcessHandle, ProcessSpec, SchedulerRuntime, spawn_gen_server};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_sched::Scheduler;
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const NODE: &str = "dream@127.0.0.1";

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn pid_term(handle: &ProcessHandle) -> Term {
    Term::pid(handle.pid().clone())
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn scheduler_with_trace_fixture() -> Scheduler {
    let mut scheduler =
        common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("trace_events"))
        .expect("parse trace_events fixture");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(scheduler.atom_table()),
        &BifTable::new(),
    )
    .expect("lower trace_events fixture");
    scheduler.register_module(Arc::new(module));
    scheduler
}

fn booted_vm() -> SchedulerRuntime {
    SchedulerRuntime::spawn_with_thread_ceiling(scheduler_with_trace_fixture(), 4)
        .expect("scheduler runtime starts")
}

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct TraceReq {
    sequence: i64,
}

fn spawn_trace_sink(node: &dreamvm_host_runtime::Node) -> (ProcessHandle, Receiver<OwnedTerm>) {
    let (tx, rx) = channel();
    let spec = ProcessSpec::async_task(move |mut ctx| async move {
        while let Some(delivery) = ctx.recv::<OwnedTerm>().await {
            if let Delivery::Info(event) = delivery {
                tx.send(event).expect("trace receiver remains live");
            }
        }
        Ok(())
    })
    .registered(atom("native_receive_tracer"));
    let tracer = node.spawn_process_blocking(spec).expect("spawn trace sink");
    (tracer, rx)
}

fn enable_receive_trace(
    node: &dreamvm_host_runtime::Node,
    target: &ProcessHandle,
    tracer: &ProcessHandle,
) {
    let result = node
        .eval_terms_blocking(
            "trace_events",
            "enable_receive_trace",
            vec![
                OwnedTerm::from_raw(&pid_term(target)),
                OwnedTerm::from_raw(&pid_term(tracer)),
            ],
            Duration::from_secs(2),
        )
        .expect("erlang:trace/3 succeeds");
    assert_eq!(result.decode::<i64>(), Ok(1));
}

fn enable_send_trace(
    node: &dreamvm_host_runtime::Node,
    target: &ProcessHandle,
    tracer: &ProcessHandle,
) {
    let result = node
        .eval_terms_blocking(
            "trace_events",
            "enable_send_trace",
            vec![
                OwnedTerm::from_raw(&pid_term(target)),
                OwnedTerm::from_raw(&pid_term(tracer)),
            ],
            Duration::from_secs(2),
        )
        .expect("erlang:trace/3 succeeds");
    assert_eq!(result.decode::<i64>(), Ok(1));
}

fn assert_receive_events(
    rx: &Receiver<OwnedTerm>,
    target: &ProcessHandle,
    expected_sequences: &[i64],
) {
    for expected in expected_sequences {
        let event = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("receive trace event arrives");
        let top = event
            .borrow()
            .raw()
            .as_tuple()
            .unwrap_or_else(|| panic!("trace event must be a tuple, got {event:?}"));
        assert_eq!(top.len(), 4, "receive trace event is a 4-tuple");
        assert!(matches!(top[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace"));
        assert!(matches!(top[1].view(), ReprView::Pid(p) if p == target.pid()));
        assert!(matches!(top[2].view(), ReprView::Atom(a) if a.atom().as_str() == "receive"));

        let call = top[3]
            .as_tuple()
            .unwrap_or_else(|| panic!("traced message must be the gen_call call: {:?}", top[3]));
        assert_eq!(call.len(), 3);
        assert!(matches!(call[0].view(), ReprView::Atom(a) if a.atom().as_str() == "$gen_call"));
        let request = call[2]
            .as_tuple()
            .unwrap_or_else(|| panic!("request must be tagged tuple: {:?}", call[2]));
        assert_eq!(request.len(), 2);
        assert!(matches!(request[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace_req"));
        assert!(matches!(request[1].view(), ReprView::Int(n) if n == *expected));
    }
    assert!(
        rx.try_recv().is_err(),
        "one mailbox enqueue emits exactly one receive event"
    );
}

fn exercise_traced_target(target: ProcessHandle, trace_rx: Receiver<OwnedTerm>) {
    for sequence in [11, 22] {
        let reply: i64 = target
            .call_blocking(TraceReq { sequence }, std::time::Duration::from_secs(2))
            .expect("native target replies after consuming the call");
        assert_eq!(reply, sequence);
    }
    assert_receive_events(&trace_rx, &target, &[11, 22]);
}

#[test]
fn async_home_emits_receive_events_in_enqueue_order() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                loop {
                    match ctx.recv::<TraceReq>().await {
                        Some(Delivery::Call { msg, from }) => {
                            ctx.reply(from, msg.sequence).ok();
                        }
                        Some(_) => {}
                        None => return Ok(()),
                    }
                }
            })
            .registered(atom("traced_async")),
        )
        .expect("spawn async target");
    let (tracer, trace_rx) = spawn_trace_sink(&node);
    enable_receive_trace(&node, &target, &tracer);
    exercise_traced_target(target, trace_rx);
}

#[test]
fn context_reply_uses_the_native_process_as_trace_sender() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                loop {
                    match ctx.recv::<TraceReq>().await {
                        Some(Delivery::Call { msg, from }) => {
                            ctx.reply(from, msg.sequence).ok();
                        }
                        Some(_) => {}
                        None => return Ok(()),
                    }
                }
            })
            .registered(atom("reply_trace_sender")),
        )
        .expect("spawn traced reply target");
    let (tracer, trace_rx) = spawn_trace_sink(&node);
    enable_send_trace(&node, &target, &tracer);

    let reply: i64 = target
        .call_blocking(TraceReq { sequence: 42 }, std::time::Duration::from_secs(2))
        .expect("native target replies");
    assert_eq!(reply, 42);

    let event = trace_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("send trace event arrives");
    let fields = event
        .borrow()
        .raw()
        .as_tuple()
        .unwrap_or_else(|| panic!("send trace event must be a tuple, got {event:?}"));
    assert_eq!(fields.len(), 5);
    assert!(matches!(fields[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace"));
    assert!(matches!(fields[1].view(), ReprView::Pid(p) if p == target.pid()));
    assert!(matches!(fields[2].view(), ReprView::Atom(a) if a.atom().as_str() == "send"));
    let reply_message = fields[3]
        .as_tuple()
        .unwrap_or_else(|| panic!("traced reply must be a tuple: {:?}", fields[3]));
    assert_eq!(reply_message.len(), 2);
    assert!(matches!(reply_message[1].view(), ReprView::Int(42)));
}

#[test]
fn thread_home_emits_receive_events_in_enqueue_order() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                loop {
                    match ctx.recv::<TraceReq>() {
                        Some(Delivery::Call { msg, from }) => {
                            ctx.reply(from, msg.sequence).ok();
                        }
                        Some(_) => {}
                        None => return Ok(()),
                    }
                }
            })
            .registered(atom("traced_thread")),
        )
        .expect("spawn thread target");
    let (tracer, trace_rx) = spawn_trace_sink(&node);
    enable_receive_trace(&node, &target, &tracer);
    exercise_traced_target(target, trace_rx);
}

#[test]
fn fiber_home_emits_receive_events_in_enqueue_order() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::fiber(move |fiber| {
                loop {
                    if let Delivery::Call { msg, from } = fiber.recv::<TraceReq>() {
                        fiber.reply(from, msg.sequence).ok();
                    }
                }
            })
            .registered(atom("traced_fiber")),
        )
        .expect("spawn fiber target");
    let (tracer, trace_rx) = spawn_trace_sink(&node);
    enable_receive_trace(&node, &target, &tracer);
    exercise_traced_target(target, trace_rx);
}

struct EchoGenServer;

impl GenServer for EchoGenServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        let EtfTerm::Tuple(ref request) = call.request else {
            panic!("expected tagged TraceReq")
        };
        let sequence = match &request[1] {
            EtfTerm::SmallInteger(value) => i64::from(*value),
            EtfTerm::Integer(value) => i64::from(*value),
            other => panic!("expected request integer, got {other:?}"),
        };
        call.reply(EtfTerm::Integer(sequence as i32), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

#[test]
fn native_gen_server_emits_receive_events_in_enqueue_order() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds");
    let mut scheduler = scheduler_with_trace_fixture();
    let target = spawn_gen_server::<EchoGenServer>(
        &mut scheduler,
        atom("traced_gen_server"),
        EtfTerm::Nil,
        runtime.handle(),
    )
    .expect("spawn native gen_server");
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, runtime.handle().clone())
        .expect("scheduler runtime starts");
    let node = vm.node().clone();
    let target = node
        .try_assume_pid_scope(target.to_erly())
        .expect("spawned target PID belongs to this VM");
    let (tracer, trace_rx) = spawn_trace_sink(&node);
    enable_receive_trace(&node, &target, &tracer);
    exercise_traced_target(target, trace_rx);
}

#[test]
fn otp_oracle_traces_an_unmatched_message_before_it_is_consumed() {
    let script = r#"
        Parent = self(),
        Pid = spawn(fun() -> receive wanted -> Parent ! consumed end end),
        1 = erlang:trace(Pid, true, ['receive', {tracer, Parent}]),
        Pid ! unmatched,
        receive
            {trace, Pid, 'receive', unmatched} -> io:format("traced_unmatched~n")
        after 1000 -> halt(2)
        end,
        receive
            consumed -> halt(3)
        after 0 -> io:format("still_pending~n")
        end,
        exit(Pid, kill),
        halt().
    "#;
    let output = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", script])
        .output()
        .expect("run the mise-pinned OTP oracle");
    assert!(
        output.status.success(),
        "OTP oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("OTP output is UTF-8"),
        "traced_unmatched\nstill_pending\n"
    );
}
