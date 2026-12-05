//! Bounded BEAM evaluation (`EntryBudget`, `BoundedEvalError`) and descriptive
//! `process_info(Pid, initial_call)` MFAs across host-runtime process homes.

#[cfg(all(feature = "fiber", feature = "tokio"))]
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{BoundedEvalError, EntryBudget, ShutdownOutcome, Vm, VmConfig};
#[cfg(all(feature = "fiber", feature = "tokio"))]
use dreamvm_host_runtime::{
    Child, Delivery, HandleCall, NoMessage, ProcessSpec, ServiceContext, ServiceSpec,
    SupervisorSpec, TypedCallReply, TypedGenServer,
};
#[cfg(all(feature = "fiber", feature = "tokio"))]
use dreamvm_nif::{BeamDecode as Decode, BeamEncode as Encode, Request};
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(5);

const PROBE_ERL: &str = "\
-module(sdk_bounded_ic_probe).
-export([
    add/2,
    burn/1,
    my_ic/2,
    ic_of/1,
    unset_processes/0,
    spin/0,
    bare_wait/0,
    distant_bif_timer/0,
    distant_recv_timer/0,
    short_recv_timer/0,
    overlapping_timers/0,
    spawn_bg_distant_bif_timer/0,
    stop_bg/1,
    await_host_wake/0
]).
add(A, B) -> A + B.
burn(0) -> 42;
burn(N) -> burn(N - 1).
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
distant_recv_timer() ->
    receive never -> ok after 60000 -> timeout end.
short_recv_timer() ->
    receive never -> ok after 5 -> 99 end.
overlapping_timers() ->
    _ = erlang:send_after(50, self(), first),
    _ = erlang:send_after(100, self(), second),
    receive first ->
        receive second -> 77 end
    end.
spawn_bg_distant_bif_timer() ->
    Parent = self(),
    Pid = erlang:spawn(fun() ->
        Ref = erlang:send_after(30000, self(), wake),
        Parent ! armed,
        receive stop -> erlang:cancel_timer(Ref), ok end
    end),
    receive armed -> Pid end.
stop_bg(P) -> P ! stop, ok.
await_host_wake() ->
    register(sdk_bounded_waiter, self()),
    receive wake -> 88 after 60000 -> timeout end.
";

/// A typed service whose `initial_call` the probe reads.
#[cfg(all(feature = "fiber", feature = "tokio"))]
#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Ping(i64);

#[cfg(all(feature = "fiber", feature = "tokio"))]
struct ProbeSvc;

#[cfg(all(feature = "fiber", feature = "tokio"))]
impl TypedGenServer for ProbeSvc {
    type Calls = Ping;
    type Cast = NoMessage;
    type Info = NoMessage;
}

#[cfg(all(feature = "fiber", feature = "tokio"))]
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

    // A returning evaluation whose reductions exceed the budget must still be
    // rejected as ReductionLimit rather than slipping through on completion.
    let small_reds = EntryBudget {
        max_reductions: 50,
        max_idle: Duration::from_secs(1),
    };
    let over_budget: Result<i64, BoundedEvalError> =
        node.eval_bounded_blocking("sdk_bounded_ic_probe", "burn", &[500_i64], small_reds);
    assert!(
        matches!(over_budget, Err(BoundedEvalError::ReductionLimit { used }) if used > 50),
        "completed over-budget eval must report ReductionLimit, got {over_budget:?}"
    );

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
    // Immediately after killing a runaway runner, its final slice must not bleed
    // reductions into the next bounded evaluation.
    let tiny_reds = EntryBudget {
        max_reductions: 200,
        max_idle: Duration::from_millis(200),
    };
    let clean_after_kill: i64 = node
        .eval_bounded_blocking("sdk_bounded_ic_probe", "add", &[20_i64, 22_i64], tiny_reds)
        .expect("killed runner reductions must not bleed into next eval_bounded");
    assert_eq!(clean_after_kill, 42);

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
        "distant BIF timer should fail once the budget is spent, without waiting 60s"
    );

    let t1 = Instant::now();
    let distant_recv: Result<Atom, BoundedEvalError> = node.eval_bounded_blocking(
        "sdk_bounded_ic_probe",
        "distant_recv_timer",
        &[] as &[i64],
        Duration::from_millis(15).pipe_idle(500_000),
    );
    assert!(
        matches!(distant_recv, Err(BoundedEvalError::IdleLimit)),
        "expected IdleLimit on distant receive-after timer, got {distant_recv:?}"
    );
    assert!(
        t1.elapsed() < Duration::from_millis(500),
        "distant receive-after timer should fail once the budget is spent, without waiting 60s"
    );

    // Overlapping timers (50 ms and 100 ms) wait 100 ms in all, which fits a
    // 130 ms budget; charging each timer's own span would take 150 ms.
    let overlap_budget = EntryBudget {
        max_reductions: 500_000,
        max_idle: Duration::from_millis(130),
    };
    let overlap_val: i64 = node
        .eval_bounded_blocking(
            "sdk_bounded_ic_probe",
            "overlapping_timers",
            &[] as &[i64],
            overlap_budget,
        )
        .expect("overlapping timers are charged the time they overlap once");
    assert_eq!(overlap_val, 77);

    // A background 30s BIF timer must not starve a 5ms receive-after sleep.
    let bg_pid: Pid = node
        .eval_blocking(
            "sdk_bounded_ic_probe",
            "spawn_bg_distant_bif_timer",
            &[] as &[i64],
            TIMEOUT,
        )
        .expect("spawn_bg_distant_bif_timer");
    let short_val: i64 = node
        .eval_bounded_blocking(
            "sdk_bounded_ic_probe",
            "short_recv_timer",
            &[] as &[i64],
            EntryBudget {
                max_reductions: 500_000,
                max_idle: Duration::from_millis(100),
            },
        )
        .expect("5ms receive-after succeeds despite background 30s BIF timer");
    assert_eq!(short_val, 99);
    let _: Atom = node
        .eval_blocking("sdk_bounded_ic_probe", "stop_bg", &[bg_pid], TIMEOUT)
        .expect("stop bg timer process");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

trait PipeIdle {
    fn pipe_idle(self, max_reductions: u64) -> EntryBudget;
}

impl PipeIdle for Duration {
    fn pipe_idle(self, max_reductions: u64) -> EntryBudget {
        EntryBudget {
            max_reductions,
            max_idle: self,
        }
    }
}

/// A wait ended by a message from outside the VM is charged for the time it
/// actually took, not for the distant timer that would otherwise end it.
#[test]
fn eval_bounded_charges_the_wait_a_host_message_ends() {
    let vm = boot_with_probe();
    let node = vm.node();
    let waiter = Atom::from_utf8(b"sdk_bounded_waiter").expect("atom");
    let wake = Atom::from_utf8(b"wake").expect("atom");

    let sender = std::thread::spawn({
        let node = node.clone();
        move || {
            let give_up = Instant::now() + TIMEOUT;
            // The send fails until the runner has registered its name.
            loop {
                std::thread::sleep(Duration::from_millis(20));
                if node.send_blocking(waiter.clone(), wake.clone()).is_ok() {
                    break;
                }
                assert!(Instant::now() < give_up, "waiter never registered");
            }
        }
    });
    let woken: i64 = node
        .eval_bounded_blocking(
            "sdk_bounded_ic_probe",
            "await_host_wake",
            &[] as &[i64],
            EntryBudget {
                max_reductions: 500_000,
                max_idle: Duration::from_millis(500),
            },
        )
        .expect("a 20 ms wait for a host message fits a 500 ms idle budget");
    assert_eq!(woken, 88);
    sender.join().expect("sender thread");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Names the `initial_call` of every home, so requires all of them.
#[test]
#[cfg(all(feature = "fiber", feature = "tokio"))]
fn every_host_process_home_and_eval_runner_answers_descriptive_initial_call() {
    let vm = boot_with_probe();
    let node = vm.node();

    let eval_ic: (Atom, (Atom, Atom, u64)) = node
        .eval_blocking("sdk_bounded_ic_probe", "my_ic", [10_i64, 20_i64], TIMEOUT)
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

#[test]
fn eval_bounded_charges_autoload_on_load_against_budget() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let erlc = otp.executable("erlc").expect("pinned erlc");
    let apps = tempfile::tempdir().expect("tempdir for autoload app");
    let ebin = apps.path().join("heavy_onload-0/ebin");
    std::fs::create_dir_all(&ebin).expect("create ebin");
    let erl_path = ebin.join("heavy_onload_probe.erl");
    std::fs::write(
        &erl_path,
        "-module(heavy_onload_probe).\n\
         -on_load(init/0).\n\
         -export([val/0]).\n\
         init() ->\n\
             burn(5000),\n\
             ok.\n\
         burn(0) -> ok;\n\
         burn(N) -> burn(N - 1).\n\
         val() -> 42.\n",
    )
    .expect("write erl source");
    let compile = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&ebin)
        .arg(&erl_path)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run erlc");
    assert!(
        compile.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .library_dir(apps.path()),
    )
    .expect("VM boots");
    let budget = EntryBudget {
        max_reductions: 100,
        max_idle: Duration::from_secs(1),
    };
    let res: Result<i64, BoundedEvalError> =
        vm.node()
            .eval_bounded_blocking("heavy_onload_probe", "val", &[] as &[i64], budget);
    assert!(
        matches!(res, Err(BoundedEvalError::ReductionLimit { used }) if used > 100),
        "autoloading a 5000-call -on_load module under a 100-reduction budget must report ReductionLimit, got {res:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
