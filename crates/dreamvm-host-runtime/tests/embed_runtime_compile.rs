//! End-to-end polyglot tests for straight-line stackful `ProcessSpec::fiber`,
//! `TypedGenServer` (`calls!`), `SupervisorSpec`, and `#[beam_module]` imports.

#![cfg(feature = "beam")]

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{
    Child, Delivery, FiberExit, HandleCall, NoMessage, ProcessSpec, RestartType, ServiceContext,
    ServiceSpec, ShutdownOutcome, SpawnError, SupervisorSpec, TypedAction, TypedCallReply,
    TypedGenServer, Vm, VmConfig, atom, calls,
};
use dreamvm_nif::{BeamDecode as Decode, BeamEncode as Encode, Request, beam_module};

#[beam_module("fiber_beam_math")]
mod fiber_beam_math {
    #[import]
    pub fn add_pair(a: i64, b: i64) -> i64;
}

#[derive(Clone, Debug, Decode, Encode, Request, PartialEq, Eq)]
#[term(tuple)]
#[reply(i64)]
struct AddReq {
    delta: i64,
}

#[derive(Clone, Debug, Decode, Encode, Request, PartialEq, Eq)]
#[term(tuple)]
#[reply(i64)]
struct GetReq;

#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
struct BumpCast {
    by: i64,
}

struct CounterSvc {
    total: i64,
}

impl TypedGenServer for CounterSvc {
    type Calls = calls![AddReq, GetReq];
    type Cast = BumpCast;
    type Info = NoMessage;

    fn handle_cast(&mut self, message: BumpCast, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        self.total += message.by;
        TypedAction::Continue
    }
}

impl HandleCall<AddReq> for CounterSvc {
    fn handle_call(
        &mut self,
        request: AddReq,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        self.total += request.delta;
        TypedCallReply::Reply(self.total)
    }
}

impl HandleCall<GetReq> for CounterSvc {
    fn handle_call(&mut self, _: GetReq, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(self.total)
    }
}

fn compile_math_beam() -> Option<Vec<u8>> {
    let otp = match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(err) if err.is_absent() => return None,
        Err(err) => panic!("{err}"),
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let erl_path = tmp.path().join("fiber_beam_math.erl");
    std::fs::write(
        &erl_path,
        "-module(fiber_beam_math).\n-export([add_pair/2]).\nadd_pair(A, B) -> A + B.\n",
    )
    .expect("write .erl");
    let erlc = otp.executable("erlc").expect("erlc");
    let status = std::process::Command::new(erlc)
        .arg("-o")
        .arg(tmp.path())
        .arg(&erl_path)
        .status()
        .expect("run erlc");
    assert!(status.success());
    Some(std::fs::read(tmp.path().join("fiber_beam_math.beam")).expect("read .beam"))
}

#[test]
fn stackful_fiber_typed_service_supervision_and_beam_imports_roundtrip() {
    let mut cfg = VmConfig::new().thread_ceiling(1);
    let has_beam_mod = if let Some(bytes) = compile_math_beam() {
        cfg = cfg.with_beam_bytes(bytes);
        true
    } else {
        false
    };

    let vm = Vm::start_blocking(cfg).expect("start VM");
    let node = vm.node();

    // 1. Spawn `TypedGenServer` with `calls![AddReq, GetReq]` + `Cast`.
    let counter = node
        .spawn_service_blocking(ServiceSpec::typed(|| CounterSvc { total: 10 }).named("counter"))
        .expect("spawn CounterSvc");
    counter
        .cast_blocking(BumpCast { by: 5 })
        .expect("cast bump");
    assert_eq!(
        counter
            .call_blocking(AddReq { delta: 27 }, Duration::from_secs(2))
            .expect("call AddReq"),
        42
    );

    // 2. Spawn straight-line stackful `ProcessSpec::fiber` holding `!Send` `Rc<Cell<i64>>`
    //    across `call`, `sleep`, `recv`, and `_fiber` import!
    let (done_tx, done_rx) = mpsc::channel();
    let counter_pid = counter.pid().clone();
    let fiber_handle = node
        .spawn_process_blocking(
            ProcessSpec::fiber(move |fiber| {
                let acc = Rc::new(Cell::new(0_i64));
                let v = fiber
                    .call(&counter_pid, GetReq, Duration::from_secs(2))
                    .expect("fiber gen_call GetReq");
                acc.set(acc.get() + v);
                fiber.sleep(Duration::from_millis(5));
                if has_beam_mod {
                    let sum = fiber_beam_math::add_pair_fiber(
                        fiber,
                        acc.get(),
                        8,
                        Duration::from_secs(2),
                    )
                    .expect("fiber import add_pair_fiber");
                    acc.set(sum);
                }
                if let Delivery::Info(bonus) = fiber.recv::<i64>() {
                    acc.set(acc.get() + bonus);
                }
                let _ = done_tx.send(acc.get());
                Ok(())
            })
            .stack_size(128 * 1024),
        )
        .expect("spawn stackful fiber");

    fiber_handle.send_blocking(100_i64).expect("send bonus");
    let total = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("fiber completed");
    assert_eq!(total, if has_beam_mod { 150 } else { 142 });

    // 3. Supervised transient worker restart + `trap_exit(true)` linked fiber observer.
    let (exit_tx, exit_rx) = mpsc::channel();
    let observer = node
        .spawn_process_blocking(
            // The observer stays alive: the restarted worker links to it, and
            // linking to a dead process would kill the worker with `noproc`.
            ProcessSpec::fiber(move |fiber| {
                loop {
                    if let Delivery::Exit { reason_atom, .. } = fiber.recv::<()>() {
                        let _ = exit_tx.send(reason_atom);
                    }
                }
            })
            .trap_exit(true),
        )
        .expect("spawn trap_exit observer");

    let (started_tx, started_rx) = mpsc::channel();
    let obs_parent = observer.clone();
    let child = Child::process(atom("transient_worker"), move || {
        let tx = started_tx.clone();
        let parent = obs_parent.clone();
        ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let _ = tx.send(ctx.self_pid());
            if let Some(Delivery::Info(cmd)) = ctx.recv::<String>()
                && cmd == "crash"
            {
                return Err(FiberExit::stop("worker_boom"));
            }
            Ok(())
        })
        .registered(atom("transient_worker"))
        .link_to_parent(parent)
    })
    .restart(RestartType::Transient);

    let _sup = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .named(atom("test_sup"))
                .intensity(5, Duration::from_secs(60))
                .child(child),
        )
        .expect("spawn supervisor");

    let first_pid = started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first worker started");

    // Thread ceiling is 1: overflow thread is immediately rejected!
    let overflow_res = node.spawn_process_blocking(ProcessSpec::thread(|_| Ok(())));
    assert!(matches!(
        overflow_res,
        Err(SpawnError::ThreadPoolSaturated { ceiling: 1 })
    ));

    node.send_blocking("transient_worker", "crash".to_owned())
        .expect("crash first worker");
    let trapped_reason = exit_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("observer received Delivery::Exit");
    assert_eq!(trapped_reason.as_deref(), Some("worker_boom"));

    let second_pid = started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("transient worker restarted");
    assert_ne!(first_pid, second_pid);

    node.send_blocking("transient_worker", "done".to_owned())
        .expect("finish restarted worker cleanly");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
