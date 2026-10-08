//! Verifies logger supervision and OTP's lazy timer-server startup.
//!
//! `logger_olp`'s overload-kill restart path
//! (`logger_olp:terminate({shutdown,{overloaded,...}}, _)`) calls
//! `timer:apply_after(RestartAfter, ?MODULE, restart, [Fun])`
//! (`logger_olp.erl:295`). `timer:apply_after/4` with a positive `Time`
//! routes through `timer:req/2`, which `gen_server:call(timer_server, ...)`s
//! and, on `exit:{noproc,_}`, lazily `do_start()`s the `timer_server` as a
//! `kernel_sup` child, then retries (`timer.erl:778-786`).
//!
//! OTP does not start `timer_server` during an ordinary kernel boot. It starts
//! when a caller first uses a server-backed timer function. DREAM must preserve
//! that behavior: eager startup changes the process tree and profiler output.
//!
//! The probe boots the kernel through `BootExecutor`, then checks that:
//!
//! - a notice reaches the supervised default logger;
//! - `timer_server` is absent before the first timer call;
//! - `timer:apply_after/4` delivers its message; and
//! - `timer_server` is live afterward.
//!
//! Set `DREAM_OTP_ROOT` or put the pinned OTP tools on `PATH`. The test reports
//! a skip when `erlc` is unavailable.

use std::path::Path;
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_process::RegName;
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn tempdir(tag: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("dreamvm-logger-lazy-timer-{tag}-"))
        .tempdir()
        .expect("create temporary probe directory")
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "logger_olp_lazy_timer".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// Probe run by the boot driver's `apply` instruction.
///
/// 1. Asserts `timer_server` is not registered yet.
/// 2. Emits a log event through the supervised default handler.
/// 3. Uses `timer:apply_after/4` to send itself a message and receives it.
/// 4. Asserts `timer_server` is now registered.
const PROBE_SRC: &str = r#"-module(logger_lazy_timer_probe).
-export([go/0]).

go() ->
    undefined = whereis(timer_server),
    ok = logger:log(notice, "lazy timer probe ~p", [smoke]),
    {ok, _TRef} = timer:apply_after(1, erlang, send, [self(), timer_fired]),
    receive
        timer_fired -> ok
    after 5000 ->
        error({timer_never_fired, whereis(timer_server)})
    end,
    TimerPid = whereis(timer_server),
    true = is_pid(TimerPid),
    ok.
"#;

/// The logger smoke and lazy-timer proof described in the module docs.
#[test]
fn logger_olp_uses_the_supervised_logger_and_lazy_timer() {
    let (otp, erlc) = match OtpInstallation::discover().and_then(|otp| {
        let erlc = otp.executable("erlc")?;
        Ok((otp, erlc))
    }) {
        Ok(tools) => tools,
        Err(error) => {
            eprintln!("SKIP logger_olp_lazy_timer: {error}");
            return;
        }
    };
    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let probe_dir = tempdir("probe");
    compile(
        &erlc,
        probe_dir.path(),
        "logger_lazy_timer_probe",
        PROBE_SRC,
    );

    // Production scheduler hosts enter their Tokio context before driving
    // asynchronous I/O traps. Keep that context alive through scheduler drop.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("build logger probe host runtime");
    let _runtime_context = runtime.enter();
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched
        .code_path_mut()
        .add_pathz(probe_dir.path().to_path_buf());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the lazy-timer probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    // Boot the same kernel processes used by the daemon, then load the probe.
    let script = make_script(vec![
        BootInstruction::KernelProcess(KernelProcessEntry {
            name: atom("application_controller"),
            module: atom("application_controller"),
            function: atom("start"),
            args: vec![packed_kernel],
        }),
        BootInstruction::KernelProcess(KernelProcessEntry {
            name: atom("logger"),
            module: atom("logger_server"),
            function: atom("start_link"),
            args: vec![],
        }),
        BootInstruction::Apply(ApplyEntry {
            module: atom("application"),
            function: atom("ensure_all_started"),
            args: vec![EtfTerm::Atom(atom("kernel"))],
        }),
        BootInstruction::PrimLoad(vec![atom("logger_lazy_timer_probe")]),
        BootInstruction::Apply(ApplyEntry {
            module: atom("logger_lazy_timer_probe"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    if let Err(error) = BootExecutor::new(&mut sched).run(&script) {
        panic!("logger and lazy-timer probe failed:\n  {error}");
    }

    // The first timer call should have started a live timer server.
    let timer_name = atoms.intern("timer_server").expect("atom");
    match sched.test_with_resident_ops(|residents| residents.whereis_name(&timer_name)) {
        Some(RegName::Pid(pid)) => assert!(
            sched.test_contains_resident(&pid),
            "timer_server resolved to a pid but the process is not alive"
        ),
        other => panic!("timer_server must be a live pid after timer:apply_after/4; got {other:?}"),
    }

    // The default handler remains supervised after the probe.
    let logger_sup = atoms.intern("logger_sup").expect("atom");
    assert!(
        matches!(
            sched.test_with_resident_ops(|residents| residents.whereis_name(&logger_sup)),
            Some(RegName::Pid(_))
        ),
        "logger_sup must remain registered after the probe"
    );
}
