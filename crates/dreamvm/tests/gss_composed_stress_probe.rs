//! COMPOSED gen_server / sys / proc_lib stress probe (vs OTP 29.0.1).
//!
//! ## What this proves
//!
//! The advanced single-feature sweeps (R2 sys-chain, proc_lib advanced,
//! monitor/link battery, hibernate) each test one surface in isolation and are
//! clean. This probe COMPOSES them under interleaved scripted sequences to
//! flush out interaction bugs in DREAM's process / signal / monitor / timer /
//! sys BIF layer that per-feature tests miss:
//!
//! - `sys:suspend` AROUND live calls: a `gen_server:call` while suspended must
//!   time out, and the queued `'$gen_call'` request must be processed on
//!   `sys:resume` (OTP does not cancel the request server-side).
//! - `sys:get_state` / `sys:replace_state` WHILE suspended, then `sys:resume`
//!   and observe the surgically rewritten key through a normal call.
//! - `sys:get_status` returning the 5-element shape with a `format_status/1`
//!   override scrubbing a secret key to `redacted`.
//! - `handle_continue` chains (a -> b -> c) via both a cast and a
//!   `{reply, R, S, {continue, _}}` call, plus the `init` continue.
//! - A deferred `gen_server:reply/2` answered from a SPAWNED task.
//! - `{noreply, S, hibernate}` (cast) and `{reply, R, S, hibernate}` (call)
//!   parking the server, then a later message waking it with state intact --
//!   including the monitor/hibernate interaction (the DOWN must NOT fire while
//!   merely hibernating; it fires exactly once on the real exit).
//! - `{stop, Reason, Reply, S}` (reply then die) vs `{stop, Reason, S}` (the
//!   caller's `gen_server:call` observes the exit).
//! - A `gen_server:call` timeout while the server is suspended, with the
//!   timeout reason naming the gen_server call MFA.
//! - `sys:statistics` on/get/off round-trip.
//! - THE COMPOSED CRASH FLOW: a supervised, registered `gss_worker_named` under
//!   `gss_sup`; `sys:trace` enabled and driving calls; a deliberate
//!   `handle_call` crash; the crash report fires; the supervisor restarts the
//!   child under the same name with a fresh pid; the restarted child serves.
//!
//! DREAM runs OTP's own `gen_server.beam` / `gen.beam` / `sys.beam` /
//! `proc_lib.beam` / `supervisor.beam`; it provides NO behaviour code. The
//! whole battery rides DREAM's substrate (the `{system, From, Msg}` round-trip,
//! the monitor-based `gen:call`, the process dictionary, hibernation, the exit
//! / restart machinery, the timer-driven call timeout).
//!
//! ## Differential oracle (ADR 0008)
//!
//! The identical driver (`gss_composed_driver:run/0`) returns `pass` on the
//! pinned C BEAM (OTP 29.0.1) only when every leg matches OTP's observed
//! behaviour; any divergence crashes the driver with a descriptive
//! `{Leg, Got}` reason captured here as an abnormal exit / exception. DREAM
//! matching `pass` is the differential pass. (Two expected values in the driver
//! were corrected against OTP during authoring: the timed-out call's request is
//! still processed on resume, and the crashing-call reason is nested one level
//! deeper than a naive read suggests -- both now frozen to OTP's behaviour.)
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_process::ExitReason;
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{OffHeapTerm, ReprView, Term};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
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

/// Load a module from raw bytes and register it with the scheduler.
fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    struct L<'a>(&'a AtomTable);
    impl AtomLowerer for L<'_> {
        fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(a.as_str()).expect("atom table cap")
        }
    }
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &L(sched.atom_table()), &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module.clone()));
    module
}

/// Drive the scheduler until `entry` exits. The composed legs park processes in
/// selective receives (every gen:call monitor-wait, every sys round-trip,
/// hibernation), so tolerate transient `Drained` -- but sleep on each drain so
/// the `receive ... after` timers backing the call-timeout / suspend legs
/// actually advance, and bail after sustained no-progress to turn a hang into a
/// failure rather than a wedge.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..5_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("driver exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("driver raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 2000 {
                    return Err("scheduler drained repeatedly without forward progress: a \
                                composed leg deadlocked (a behaviour process never answered \
                                a {system, From, Msg} request, or a timer never fired)"
                        .into());
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 5000000 slots".into())
}

/// COMPOSED gen_server / sys / proc_lib stress: every interleaved leg matches
/// OTP 29.0.1, so the driver returns the atom `pass`.
#[test]
fn gss_composed_gen_server_sys_proc_lib_stress() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping gss_composed_stress_probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // Seed the logger ETS table so `logger_config:get(Tid, _)` succeeds without
    // a live `logger_server`. The sys-message and supervisor crash-report paths
    // emit log events through `logger:log_allowed/4` -> `logger_config:get/2`
    // (`ets:lookup`); without the seeded table that lookup raises `badarg`.
    sched.init_otp_logger_ets();

    // Preload the four composed fixtures: the driver + the worker, its named
    // supervised variant, and the supervisor. (gen / proc_lib / sys /
    // gen_server / supervisor autoload from the OTP code path.)
    let driver_mod = preload_bytes(
        &mut sched,
        "gss_composed_driver",
        dreamvm_test_fixtures::fixture_bytes("gss_composed_driver"),
    );
    preload_bytes(
        &mut sched,
        "gss_worker",
        dreamvm_test_fixtures::fixture_bytes("gss_worker"),
    );
    preload_bytes(
        &mut sched,
        "gss_worker_named",
        dreamvm_test_fixtures::fixture_bytes("gss_worker_named"),
    );
    preload_bytes(
        &mut sched,
        "gss_sup",
        dreamvm_test_fixtures::fixture_bytes("gss_sup"),
    );

    let run_fn = sched.atom_table().intern("run").expect("intern run");

    // The composed legs involve deep selective receives (every gen:call), so
    // spawn + drive on a large-stack thread (the R2 probe pattern).
    let result: Result<OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("gss-composed-stress-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: vec![],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry).map(|term| OffHeapTerm::detach(&term))
            })
            .expect("spawn gss-composed-stress probe thread")
            .join()
            .expect("gss-composed-stress probe thread panicked")
    });

    let value = result
        .unwrap_or_else(|e| {
            panic!(
                "gss_composed_stress_probe: the driver did not return cleanly.\n\
             The driver crashes with a descriptive {{Leg, Got}} reason on ANY \
             divergence from OTP 29.0.1: a wrong callback order, a dropped or \
             mis-routed reply, a premature/missing monitor DOWN around \
             hibernation, a mis-sequenced crash/restart, a wrong sys:get_status \
             shape, or a format_status override that did not fire.\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace."
            )
        })
        .into_term();

    // The driver returns the bare atom `pass` on a full match.
    match value.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!(
            "driver must return `pass` (every composed leg matched OTP 29.0.1); \
             got {other:?}"
        ),
    }
}
