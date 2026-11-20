//! A Rust raw gen_server driven by stock OTP `gen_server` and `sys` calls.
//!
//! The committed `raw_gen_server_contract` bytecode calls the service; the
//! pinned OTP installation supplies `gen_server`, `sys`, and `timer`.

#![cfg(feature = "beam")]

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
        if let EtfTerm::Tuple(elems) = reason
            && matches!(elems.first(), Some(EtfTerm::Atom(a)) if a.as_str() == "shutdown")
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
                dreamvm_test_fixtures::fixture_bytes("raw_gen_server_contract").to_vec(),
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
        ServiceSpec::hibernating_gen_server::<SleepyServer>(
            EtfTerm::SmallInteger(3),
            dreamvm_host_runtime::HibernateAfter::After(Duration::from_millis(10)),
        )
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
