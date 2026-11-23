//! Bounded BEAM evaluation (`EntryBudget`, `BoundedEvalError`) and descriptive
//! `process_info(Pid, initial_call)` MFAs across host-runtime process homes.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{
    BoundedEvalError, Child, Delivery, EntryBudget, HandleCall, NoMessage, ProcessSpec,
    ServiceContext, ServiceSpec, ShutdownOutcome, SupervisorSpec, TypedCallReply, TypedGenServer,
    Vm, VmConfig,
};
use dreamvm_nif::{BeamDecode as Decode, BeamEncode as Encode, Request};
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(5);

const PROBE_ERL: &str = "\
-module(sdk_bounded_ic_probe).
-export([add/2, my_ic/2, ic_of/1, unset_processes/0, spin/0, bare_wait/0, distant_bif_timer/0]).
add(A, B) -> A + B.
my_ic(_A, _B) -> erlang:process_info(self(), initial_call).
ic_of(P) -> erlang:process_info(P, initial_call).
unset_processes() ->
    [P || P <- erlang:processes(),
          case erlang:process_info(P, initial_call) of
              {initial_call, {M, F, A}} when is_atom(M), is_atom(F), is_integer(A) -> false;
              undefined -> false;
              _ -> true
          end].
spin() -> spin().
bare_wait() -> receive never -> ok end.
distant_bif_timer() ->
    _ = erlang:send_after(60000, self(), wake),
    receive wake -> ok end.
";

#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Ping(i64);

struct ProbeSvc;

impl TypedGenServer for ProbeSvc {
    type Calls = Ping;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ping> for ProbeSvc {
    fn handle_call(
        &mut self,
        req: Ping,
        _ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(req.0 + 1)
    }
}

fn boot_with_probe() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib")))
        .expect("VM starts with OTP lib");
    vm.node()
        .compile_and_load_blocking(PROBE_ERL, TIMEOUT)
        .expect("compile sdk_bounded_ic_probe");
    vm
}

#[test]
fn eval_bounded_enforces_reduction_and_idle_budgets() {
    let vm = boot_with_probe();
    let node = vm.node();

    let roomy = EntryBudget {
        max_reductions: 500_000,
        max_idle: Duration::from_millis(200),
    };
    let sum: i64 = node
        .eval_bounded_blocking("sdk_bounded_ic_probe", "add", &[20_i64, 22_i64], roomy)
        .expect("roomy eval_bounded_blocking");
    assert_eq!(sum, 42);

    let tight_reds = EntryBudget {
        max_reductions: 40_000,
        max_idle: Duration::from_secs(1),
    };
    let looped: Result<Atom, BoundedEvalError> =
        node.eval_bounded_blocking("sdk_bounded_ic_probe", "spin", &[] as &[i64], tight_reds);
    assert!(
        matches!(looped, Err(BoundedEvalError::ReductionLimit { used }) if used > 40_000),
        "expected ReductionLimit, got {looped:?}"
    );

    let tight_idle = EntryBudget {
        max_reductions: 500_000,
        max_idle: Duration::from_millis(25),
    };
    let bare: Result<Atom, BoundedEvalError> = node.eval_bounded_blocking(
        "sdk_bounded_ic_probe",
        "bare_wait",
        &[] as &[i64],
        tight_idle,
    );
    assert!(
        matches!(bare, Err(BoundedEvalError::IdleLimit)),
        "expected IdleLimit on bare receive, got {bare:?}"
    );

    let t0 = Instant::now();
    let distant: Result<Atom, BoundedEvalError> = node.eval_bounded_blocking(
        "sdk_bounded_ic_probe",
        "distant_bif_timer",
        &[] as &[i64],
        tight_idle,
    );
    assert!(
        matches!(distant, Err(BoundedEvalError::IdleLimit)),
        "expected IdleLimit on distant BIF timer, got {distant:?}"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "distant BIF timer should fail without waiting 60s"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn every_host_process_home_and_eval_runner_answers_descriptive_initial_call() {
    let vm = boot_with_probe();
    let node = vm.node();

    let eval_ic: (Atom, (Atom, Atom, u64)) = node
        .eval_blocking("sdk_bounded_ic_probe", "my_ic", &[10_i64, 20_i64], TIMEOUT)
        .expect("eval my_ic");
    assert_eq!(
        (
            eval_ic.0.as_str(),
            eval_ic.1.0.as_str(),
            eval_ic.1.1.as_str(),
            eval_ic.1.2,
        ),
        ("initial_call", "sdk_bounded_ic_probe", "my_ic", 2)
    );

    let async_proc = node
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<String>().await;
            Ok(())
        }))
        .expect("async home");
    let thread_proc = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<String>();
            Ok(())
        }))
        .expect("thread home");
    let (fiber_ready_tx, fiber_ready_rx) = mpsc::channel();
    let fiber_proc = node
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _ = fiber_ready_tx.send(());
            let _ = fiber.recv::<String>();
            Ok(())
        }))
        .expect("fiber home");
    fiber_ready_rx
        .recv_timeout(TIMEOUT)
        .expect("fiber parked in recv");

    let svc = node
        .spawn_service_blocking(ServiceSpec::typed(|| ProbeSvc))
        .expect("typed service");
    let sup = node
        .spawn_supervisor_blocking(SupervisorSpec::new().child(Child::service(
            Atom::known("svc_child"),
            ServiceSpec::typed(|| ProbeSvc),
        )))
        .expect("supervisor");

    let query_ic = |pid: Pid| -> (String, String, u64) {
        let ans: (Atom, (Atom, Atom, u64)) = node
            .eval_blocking("sdk_bounded_ic_probe", "ic_of", &[pid], TIMEOUT)
            .expect("ic_of");
        assert_eq!(ans.0.as_str(), "initial_call");
        (
            ans.1.0.as_str().to_owned(),
            ans.1.1.as_str().to_owned(),
            ans.1.2,
        )
    };

    assert_eq!(
        query_ic(async_proc.pid()),
        ("dreamvm_native".to_owned(), "async_task".to_owned(), 0)
    );
    assert_eq!(
        query_ic(thread_proc.pid()),
        ("dreamvm_native".to_owned(), "thread".to_owned(), 0)
    );
    assert_eq!(
        query_ic(fiber_proc.pid()),
        ("dreamvm_fiber".to_owned(), "boot".to_owned(), 1)
    );
    assert_eq!(
        query_ic(svc.pid()),
        ("dreamvm_native_service".to_owned(), "init".to_owned(), 1)
    );
    assert_eq!(
        query_ic(sup.pid()),
        ("dreamvm_native".to_owned(), "supervisor".to_owned(), 0)
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let with_proc_ic = rt
        .block_on(node.with_process(async |ctx| {
            let self_pid = ctx.self_pid();
            node.eval::<_, (Atom, (Atom, Atom, u64))>(
                "sdk_bounded_ic_probe",
                "ic_of",
                vec![self_pid],
                TIMEOUT,
            )
            .await
            .expect("ic_of with_process")
        }))
        .expect("with_process completes");
    assert_eq!(
        (
            with_proc_ic.1.0.as_str(),
            with_proc_ic.1.1.as_str(),
            with_proc_ic.1.2
        ),
        ("dreamvm_native", "with_process", 0)
    );

    let unset: Vec<Pid> = node
        .eval_blocking(
            "sdk_bounded_ic_probe",
            "unset_processes",
            &[] as &[i64],
            TIMEOUT,
        )
        .expect("unset_processes");
    assert!(
        unset.is_empty(),
        "every live process must answer an {{M, F, A}} initial_call; got unset: {unset:?}"
    );

    let _ = async_proc.send_blocking("stop".to_owned());
    let _ = thread_proc.send_blocking("stop".to_owned());
    let _ = fiber_proc.send_blocking("stop".to_owned());
    let _ = Delivery::Info(());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
