//! Keystone K-B / KA-1 logger_olp full smoke + lazy-`timer` proof.
//!
//! ## What this pins
//!
//! `logger_olp`'s overload-kill restart path
//! (`logger_olp:terminate({shutdown,{overloaded,...}}, _)`) calls
//! `timer:apply_after(RestartAfter, ?MODULE, restart, [Fun])`
//! (`logger_olp.erl:295`). `timer:apply_after/4` with a positive `Time`
//! routes through `timer:req/2`, which `gen_server:call(timer_server, ...)`s
//! and, on `exit:{noproc,_}`, lazily `do_start()`s the `timer_server` as a
//! `kernel_sup` child, then retries (`timer.erl:778-786`).
//!
//! This is OTP's OWN lazy-start contract: stock OTP does NOT eager-start
//! `timer` at boot (it is a `start_timer`-gated `kernel_safe_sup` child, only
//! brought up when a consumer first calls a server-backed `timer` function).
//! The first K-B attempt eager-started `timer` at boot, which polluted the
//! profiling call-count diffs (`dream_eprof_*`, `dream_cprof_*`,
//! `dream_call_time_*`) -- the timer process adds calls/timing the exact-count
//! diffs catch. The fix is to satisfy logger_olp's dependency the way OTP does:
//! LAZILY, via `timer.beam`'s own self-start. No DREAM-side eager start.
//!
//! The smoke proves two things on the real AC-driven kernel boot:
//!
//! 1. **A log event flows through the supervised default `logger_std_h`** --
//!    `logger:log(notice, ...)` returns `ok` with `logger_sup` /
//!    `logger_std_h` live (the supervision the default handler needs).
//! 2. **The lazy `timer` path works** -- `timer_server` is unregistered before
//!    the probe, `timer:apply_after(SmallMs, erlang, send, [self(), Msg])`
//!    fires (the probe receives `Msg`), and `timer_server` is registered
//!    afterwards (the lazy `do_start` ran). The probe `badmatch`es -> the boot
//!    `apply` crashes -> the test fails if any step is wrong.
//!
//! The post-boot assertions then confirm `timer_server` is up (the consumer
//! needed it) -- the inverse of the KA-0 anchor, which proves a boot that
//! never touches the timer leaves it down (profiling-clean).
//!
//! ## Skipped (not failed) when the pinned toolchain is absent
//!
//! Needs both the `mise`-pinned OTP 29.0.1 install (kernel.app on the code
//! path) and `erlc` (to compile the probe). Without either, prints a skip
//! notice and returns clean.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_process::RegName;
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-kb-ka1-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmp");
    p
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
        name: "keystone_kb_ka1_logger_olp_lazy_timer".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// The probe source. Runs inline on the boot driver during the `apply`
/// directive:
///
/// 1. Asserts `timer_server` is NOT registered yet (lazy precondition).
/// 2. Emits a log event through the supervised default handler.
/// 3. Drives `timer:apply_after/4` (positive Time -> the `req`/`do_start`
///    lazy path) to send itself a message, and receives it (proving the
///    timer fired and the lazy server start worked).
/// 4. Asserts `timer_server` IS registered now (the lazy `do_start` ran).
///
/// Any mismatch is a `badmatch` / `receive` timeout -> the boot `apply`
/// crashes -> the test's `expect("...")` on the boot outcome fails loudly.
const PROBE_SRC: &str = r#"-module(kb_ka1_probe).
-export([go/0]).

go() ->
    %% (1) lazy precondition: the timer server must not be up yet.
    undefined = whereis(timer_server),
    %% (2) a real log event flows through the supervised default logger_std_h.
    ok = logger:log(notice, "kb-ka1 smoke log event ~p", [smoke]),
    %% (3) the lazy timer path: positive Time routes through timer:req/2,
    %%     which lazily do_start()s timer_server, then the timer fires and
    %%     sends us the message.
    {ok, _TRef} = timer:apply_after(1, erlang, send, [self(), kb_ka1_fired]),
    receive
        kb_ka1_fired -> ok
    after 5000 ->
        error({kb_ka1_timer_never_fired, whereis(timer_server)})
    end,
    %% (4) the lazy do_start must have registered the timer server.
    TimerPid = whereis(timer_server),
    true = is_pid(TimerPid),
    ok.
"#;

/// KA-1 full smoke + lazy-timer proof. See module docs for the contract.
#[test]
fn keystone_kb_logger_olp_lazy_timer_smoke() {
    let (Some(otp_root), Some(erlc)) = (mise_otp_root(), erlc_path()) else {
        eprintln!(
            "skipping KA-1 logger_olp lazy-timer smoke: mise OTP 29.0.1 / erlc not installed"
        );
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let probe_dir = unique_tmpdir("probe");
    compile(&erlc, &probe_dir, "kb_ka1_probe", PROBE_SRC);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(probe_dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the KA-1 smoke");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // OTP-faithful synthetic boot, then primLoad + apply the probe.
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
        BootInstruction::PrimLoad(vec![atom("kb_ka1_probe")]),
        BootInstruction::Apply(ApplyEntry {
            module: atom("kb_ka1_probe"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    let outcome = BootExecutor::new(&mut sched).run(&script);
    let _ = std::fs::remove_dir_all(&probe_dir);
    if let Err(e) = outcome {
        panic!(
            "KA-1 logger_olp lazy-timer smoke: boot/probe failed (a step in the \
             lazy-timer + log-event path did not hold):\n  {e}"
        );
    }

    // Post-boot: the probe consumed the timer, so timer_server is now a live
    // pid -- the lazy do_start ran exactly when the consumer needed it.
    let timer_name = atoms.intern("timer_server").expect("atom");
    match sched.process_table().whereis_name(&timer_name) {
        Some(RegName::Pid(pid)) => assert!(
            sched.process_table().get(&pid).is_some(),
            "timer_server resolved to a pid but the process is not alive"
        ),
        other => panic!(
            "timer_server must be registered as a live Pid after the probe drove \
             timer:apply_after/4 (the lazy do_start path); got {other:?}"
        ),
    }

    // logger_sup is still the live supervision the default handler needs.
    let logger_sup = atoms.intern("logger_sup").expect("atom");
    assert!(
        matches!(
            sched.process_table().whereis_name(&logger_sup),
            Some(RegName::Pid(_))
        ),
        "logger_sup must remain a live supervised pid through the smoke"
    );
}
