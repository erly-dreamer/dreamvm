//! Raw gen_servers run in a Rust-only VM: calls, hibernation, and a typed
//! refusal for BEAM imports, which need the BEAM engine.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::raw_gen_server::{
    Action, Call, CallReply, Context, EtfTerm, GenServer, Hibernate,
};
use dreamvm_host_runtime::{HibernateAfter, ServiceSpec, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TermSink, TurnDecoder,
};
use dreamvm_nif::imports::ImportError;
use erly_symbols::{Atom, Ref};

const TIMEOUT: Duration = Duration::from_secs(5);

#[dreamvm_nif::beam_module("native_rules")]
mod native_rules {
    /// A same-pid import a Rust-only VM cannot run.
    #[import(process)]
    pub fn check() -> Atom;
}

/// A request that is just an atom; the raw service replies with an atom.
struct Ask(&'static str);

impl BeamEncode for Ask {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom(self.0).encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Ask {
    fn decode_beam<'turn>(
        _dec: &TurnDecoder<'a, 'turn>,
        _word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        Err(CoreDecodeError::WrongType {
            expected: "an outgoing request",
            actual: "term",
        })
    }
}

impl Request for Ask {
    type Reply = Atom;
}

static RESUMES: AtomicUsize = AtomicUsize::new(0);

struct Napper;

impl GenServer for Napper {
    type State = u32;

    fn init(_args: EtfTerm) -> Result<u32, EtfTerm> {
        Ok(0)
    }

    fn handle_call(state: u32, call: Call, context: &mut Context<'_>) -> CallReply<u32> {
        let reply = |name: &str| EtfTerm::Atom(Atom::known(name));
        match &call.request {
            EtfTerm::Atom(a) if a.as_str() == "ping" => call.reply(reply("pong"), state),
            EtfTerm::Atom(a) if a.as_str() == "nap" => call.reply_hibernate(reply("zzz"), state),
            EtfTerm::Atom(a) if a.as_str() == "import" => {
                let answer = match native_rules::check_prepare(context) {
                    Err(ImportError::Unavailable) => "unavailable",
                    Err(_) => "other_error",
                    Ok(_) => "prepared",
                };
                call.reply(reply(answer), state)
            }
            _ => call.reply(reply("unknown"), state),
        }
    }

    fn handle_cast(state: u32, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u32> {
        Action::Continue { state }
    }

    fn handle_info(state: u32, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u32> {
        Action::Continue { state }
    }
}

impl Hibernate for Napper {
    type Dormant = u32;

    fn hibernate(state: u32) -> u32 {
        state
    }

    fn resume(dormant: u32) -> Result<u32, EtfTerm> {
        RESUMES.fetch_add(1, Ordering::SeqCst);
        Ok(dormant)
    }
}

#[test]
fn a_raw_gen_server_runs_hibernates_and_refuses_beam_imports_without_beam() {
    let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("Rust-only VM boots");
    let node = vm.node();
    let service = node
        .spawn_service_blocking(
            ServiceSpec::gen_server_builder::<Napper>(EtfTerm::Nil)
                .hibernate(HibernateAfter::Never)
                .build(),
        )
        .expect("raw service starts");
    let ask = |what| service.call_blocking(Ask(what), TIMEOUT).expect("call");
    assert_eq!(ask("ping"), atom("pong"));
    assert_eq!(ask("nap"), atom("zzz"));
    assert_eq!(ask("ping"), atom("pong"));
    assert_eq!(
        RESUMES.load(Ordering::SeqCst),
        1,
        "the nap's state came back"
    );
    assert_eq!(ask("import"), atom("unavailable"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A later idle check leaves the state of a callback-requested hibernation
/// in place, so the next call resumes it.
#[test]
fn a_raw_gen_server_keeps_its_dormant_state_through_an_idle_check() {
    let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("Rust-only VM boots");
    let node = vm.node();
    let service = node
        .spawn_service_blocking(
            ServiceSpec::gen_server_builder::<Napper>(EtfTerm::Nil)
                .hibernate(HibernateAfter::After(Duration::from_millis(20)))
                .build(),
        )
        .expect("raw service starts");
    assert_eq!(
        service.call_blocking(Ask("nap"), TIMEOUT).expect("nap"),
        atom("zzz")
    );
    // Several idle checks elapse while the service is already dormant.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        service
            .call_blocking(Ask("ping"), TIMEOUT)
            .expect("the dormant service resumes"),
        atom("pong")
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// The process `InFlightWatcher` monitors, kills, and demonitors.
static VICTIM: std::sync::OnceLock<dreamvm_host_runtime::ProcessHandle> =
    std::sync::OnceLock::new();

/// Counts the `DOWN`s it receives after `go` monitors, kills, and demonitors
/// the victim in one callback, demonitoring through an equal reference with a
/// trailing zero number.
struct InFlightWatcher;

impl GenServer for InFlightWatcher {
    type State = u32;

    fn init(_args: EtfTerm) -> Result<u32, EtfTerm> {
        Ok(0)
    }

    fn handle_call(downs: u32, call: Call, context: &mut Context<'_>) -> CallReply<u32> {
        if matches!(&call.request, EtfTerm::Atom(a) if a.as_str() == "go") {
            let victim = VICTIM.get().expect("victim set");
            let monitor = context.monitor(&victim.pid()).expect("monitor");
            assert!(victim.exit("kill"), "the victim is alive");
            let ids = monitor.ids();
            let padded = Ref::new(
                monitor.node().clone(),
                monitor.creation(),
                &[ids[0], ids[1], ids[2], 0],
            )
            .expect("a four-number reference");
            assert_eq!(padded, monitor, "trailing zeros keep a reference equal");
            context.demonitor(&padded).expect("demonitor");
            return call.reply(EtfTerm::Atom(Atom::known("ok")), downs);
        }
        call.reply(
            EtfTerm::Integer(i32::try_from(downs).expect("a few")),
            downs,
        )
    }

    fn handle_cast(downs: u32, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u32> {
        Action::Continue { state: downs }
    }

    fn handle_info(downs: u32, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u32> {
        Action::Continue { state: downs + 1 }
    }
}

/// How many `DOWN`s the watcher has seen.
struct Count;

impl BeamEncode for Count {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("count").encode_beam(sink)
    }
}

impl Request for Count {
    type Reply = i64;
}

/// A raw gen_server's demonitor drops a `DOWN` it has not yet delivered, as
/// OTP does.
#[test]
fn a_raw_gen_server_never_receives_a_down_after_demonitor() {
    let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("Rust-only VM boots");
    let node = vm.node();
    let victim = node
        .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<dreamvm_nif::core_codec::OwnedTerm>();
            Ok(())
        }))
        .expect("victim starts");
    assert!(VICTIM.set(victim).is_ok(), "one victim");
    let service = node
        .spawn_service_blocking(ServiceSpec::gen_server::<InFlightWatcher>(EtfTerm::Nil))
        .expect("watcher starts");
    let _: Atom = service.call_blocking(Ask("go"), TIMEOUT).expect("go");
    std::thread::sleep(Duration::from_millis(300));
    let downs = service.call_blocking(Count, TIMEOUT).expect("count");
    assert_eq!(downs, 0, "no DOWN follows a demonitor");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// The process `ForgedDemonitorWatcher` monitors and then kills.
static FORGED_VICTIM: std::sync::OnceLock<dreamvm_host_runtime::ProcessHandle> =
    std::sync::OnceLock::new();

/// On `go`, monitors the victim, demonitors references that differ from the
/// monitor's only in the high bits of its third number, in creation, or in
/// node, and kills the victim; counts the `DOWN`s it then receives.
struct ForgedDemonitorWatcher;

impl GenServer for ForgedDemonitorWatcher {
    type State = u32;

    fn init(_args: EtfTerm) -> Result<u32, EtfTerm> {
        Ok(0)
    }

    fn handle_call(downs: u32, call: Call, context: &mut Context<'_>) -> CallReply<u32> {
        if matches!(&call.request, EtfTerm::Atom(a) if a.as_str() == "go") {
            let victim = FORGED_VICTIM.get().expect("victim set");
            let monitor = context.monitor(&victim.pid()).expect("monitor");
            let ids = monitor.ids();
            let others = [
                Ref::new(
                    monitor.node().clone(),
                    monitor.creation(),
                    &[ids[0], ids[1], ids[2] | (1 << 14)],
                ),
                Ref::new(monitor.node().clone(), monitor.creation() + 1, ids),
                Ref::new(Atom::known("peer@host"), monitor.creation(), ids),
            ];
            for other in others {
                let other = other.expect("a three-number reference");
                context.demonitor(&other).expect("demonitor");
            }
            assert!(victim.exit("kill"), "the victim is alive");
            return call.reply(EtfTerm::Atom(Atom::known("ok")), downs);
        }
        call.reply(
            EtfTerm::Integer(i32::try_from(downs).expect("a few")),
            downs,
        )
    }

    fn handle_cast(downs: u32, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u32> {
        Action::Continue { state: downs }
    }

    fn handle_info(downs: u32, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u32> {
        Action::Continue { state: downs + 1 }
    }
}

/// Demonitoring a reference the gen_server's monitor did not return leaves the
/// monitor in place, even when the two share their numbers or most of them.
#[test]
fn a_raw_gen_server_demonitor_of_another_reference_keeps_the_monitor() {
    let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("Rust-only VM boots");
    let node = vm.node();
    let victim = node
        .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<dreamvm_nif::core_codec::OwnedTerm>();
            Ok(())
        }))
        .expect("victim starts");
    assert!(FORGED_VICTIM.set(victim).is_ok(), "one victim");
    let service = node
        .spawn_service_blocking(ServiceSpec::gen_server::<ForgedDemonitorWatcher>(
            EtfTerm::Nil,
        ))
        .expect("watcher starts");
    let _: Atom = service.call_blocking(Ask("go"), TIMEOUT).expect("go");
    let deadline = std::time::Instant::now() + TIMEOUT;
    let mut downs = 0;
    while downs == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        downs = service.call_blocking(Count, TIMEOUT).expect("count");
    }
    assert_eq!(downs, 1, "the monitor's DOWN still arrives");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Continues forever: each continuation returns another one.
struct Spinner;

impl GenServer for Spinner {
    type State = u64;

    fn init(_args: EtfTerm) -> Result<u64, EtfTerm> {
        Ok(0)
    }

    fn init_continue(_state: &u64) -> Option<EtfTerm> {
        Some(EtfTerm::Atom(Atom::known("spin")))
    }

    fn handle_continue(
        spins: u64,
        continue_term: EtfTerm,
        _context: &mut Context<'_>,
    ) -> Action<u64> {
        Action::ContinueWith {
            state: spins + 1,
            continue_term,
        }
    }

    fn handle_call(spins: u64, call: Call, _context: &mut Context<'_>) -> CallReply<u64> {
        call.reply(EtfTerm::Nil, spins)
    }

    fn handle_cast(spins: u64, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u64> {
        Action::Continue { state: spins }
    }

    fn handle_info(spins: u64, _message: EtfTerm, _context: &mut Context<'_>) -> Action<u64> {
        Action::Continue { state: spins }
    }
}

/// Each continuation runs in a scheduler step of its own, so a server that
/// keeps continuing leaves its scheduler free for other processes.
#[test]
fn a_continuing_raw_server_yields_its_scheduler_between_continuations() {
    let vm = Vm::start_blocking(VmConfig::new().native_only().schedulers(1))
        .expect("Rust-only VM boots");
    let node = vm.node();
    let spinner = node
        .spawn_service_blocking(ServiceSpec::gen_server::<Spinner>(EtfTerm::Nil))
        .expect("spinner starts");
    let probe = node
        .spawn_service_blocking(
            ServiceSpec::gen_server_builder::<Napper>(EtfTerm::Nil)
                .hibernate(HibernateAfter::Never)
                .build(),
        )
        .expect("probe starts");
    assert_eq!(
        probe
            .call_blocking(Ask("ping"), TIMEOUT)
            .expect("the probe answers"),
        atom("pong")
    );
    assert!(spinner.exit("kill"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
