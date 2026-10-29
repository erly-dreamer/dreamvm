#![cfg(feature = "beam")]

//! `application:config_change/3` live config reload.
//!
//! Tests the OTP config-reload sequence as called by `release_handler`:
//!   1. `application_controller:prep_config_change/0` -- snapshot env.
//!   2. Mutate env (simulates `change_application_data`).
//!   3. `application_controller:config_change(EnvBefore)` -- diff and return `ok`.
//!
//! Uses the committed `cfg_reload_driver.beam` fixture. Its application has env
//! `[{greeting, hello}, {port, 8080}]` and a callback module that omits the
//! optional `config_change/3` callback.
//!
//! The fixture:
//!   1. Loads + starts `cfg_reload_app`.
//!   2. Calls `prep_config_change/0` -- verifies the snapshot includes the app.
//!   3. Sets `greeting := world` via `application:set_env/3`.
//!   4. Calls `config_change(EnvBefore)` -- must return `ok`.
//!   5. Asserts `get_env(greeting)` == `world`.
//!   6. Stops the app.
//!
//! Boot preamble: the real OTP `application_controller` gen_server is started
//! via the `kernelProcess(application_controller, start, [PackedKernel])`
//! directive (same shape as the phase3/4/5/6 probes).  The `cfg_reload_driver`
//! fixture then talks to that live gen_server.
//!
//! Skipped (not failed) when OTP 29.0.5 is not installed (the `application.beam`
//! auto-load needs the OTP ebin path).
//!
//! OTP source citations:
//!   `application_controller.erl:893` (`prep_config_change`),
//!   `application_controller.erl:898` (`config_change/1`),
//!   `application_controller.erl:1797` (`do_config_change`),
//!   `application_controller.erl:1860` (`do_config_diff`),
//!   `release_handler.erl:1166` (canonical caller sequence).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_loader::parse_beam;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn report_process_exception(
    pid: dreamvm_term::Pid,
    error: dreamvm_sched::SchedulerRunError,
    scheduler: &Scheduler,
) {
    if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(error) = error {
        let (class, _, reason, stacktrace) = error.into_parts();
        let reason = dreamvm_etf::owned_to_etf(reason).expect("portable exception reason");
        // The application master's helper exits normally during stop.
        if class == dreamvm_error::Class::Exit
            && matches!(&reason, EtfTerm::Atom(atom) if atom.as_str() == "normal")
        {
            return;
        }
        panic!(
            "config reload process {pid:?} raised: class={class:?} reason={reason:?} stack={:?} \
             erts_internal dispatchable={}",
            dreamvm_etf::owned_to_etf(stacktrace),
            scheduler.is_module_dispatchable(&dreamvm_term::AtomIndex::pack(
                Atom::known("erts_internal"),
                0,
                0,
            )),
        );
    }
    panic!("config reload process {pid:?} failed: {error:?}");
}

/// OTP 29.0.5 install root. Returns `None` when not installed -- the calling
/// test prints a skip notice and returns cleanly.
fn otp_root() -> Option<PathBuf> {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()
        .map(|otp| otp.root().to_path_buf())
}

/// Collect all `<app>-<vsn>/ebin` directories under `<otp_root>/lib/`.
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

fn fixture_bif_table() -> BifTable {
    let _lists = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let _maps = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    table
}

/// Build and run the `cfg_reload_driver:run/0` fixture against a scheduler
/// that has the OTP ebin dirs on its code path (so `application.beam` and
/// friends auto-load).
///
/// Boot phase: starts the real OTP `application_controller` gen_server via the
/// `kernelProcess(application_controller, start, [PackedKernel])` directive,
/// mirroring the phase3/4/5/6 probe preamble.  The driver then calls into the
/// live gen_server.
///
/// Returns `pass` when every step succeeds or a `{fail, Step, Got}` tuple when
/// any step fails.
fn run_cfg_reload_driver(otp_root: &Path) -> EtfTerm {
    let ebins = collect_otp_ebin_dirs(otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let atom_table = AtomTable::default();
    let bif_table = fixture_bif_table();
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");

    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // --- Phase 1: boot the real OTP application_controller gen_server. ---
    //
    // Build the packed kernel descriptor off the code path.  Same shape as
    // `daemon_cmd::run_start_apps` and the phase3 OTP-AC probe.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel =
        pack_app_descriptor_etf("kernel", &kernel_keys, &atoms).expect("pack kernel descriptor");

    // Boot script: start the real OTP AC gen_server then the logger server.
    // The `logger_server` kernel process is required so that `logger_config`'s
    // ETS table exists before any call to `application:stop/1` -- OTP's
    // `stop_appl` calls `info_exited` which calls `?LOG_NOTICE` which reaches
    // `logger:log_allowed/4` -> `logger_config:get/2` -> badarg when the
    // table is absent (application_controller.erl:2165, logger.erl:597).
    //
    // OTP source: kernel/src/logger_server.erl:start_link/0 creates the
    // `?LOGGER_TABLE` ETS table in its init callback.
    let boot_script = BootScript {
        name: "cfg_reload_ac_boot".into(),
        version: "1.0".into(),
        instructions: vec![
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
        ],
    };

    if let Err(e) = BootExecutor::new(&mut sched).run(&boot_script) {
        panic!("cfg_reload: real-AC boot failed: {e}");
    }

    // --- Phase 2: register the fixture modules. ---
    //
    // cfg_reload_cb is the application callback (start/2, stop/1; no
    // config_change/3).  cfg_reload_driver orchestrates the reload sequence
    // and returns `pass` / `{fail, Step, Got}`.
    let cb_bytes = dreamvm_test_fixtures::fixture_bytes("cfg_reload_cb");
    let cb_repr = parse_beam(cb_bytes).expect("cfg_reload_cb.beam must parse");
    let cb_module: DreamModule =
        lower(&cb_repr, &fixture_bif_table()).expect("cfg_reload_cb.beam must lower");
    sched
        .activate_portable_module(Arc::new(cb_module))
        .expect("cfg_reload_cb activates");

    let bytes = dreamvm_test_fixtures::fixture_bytes("cfg_reload_driver");
    let repr = parse_beam(bytes).expect("cfg_reload_driver.beam must parse");
    let module: DreamModule =
        lower(&repr, &fixture_bif_table()).expect("cfg_reload_driver.beam must lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("cfg_reload_driver activates");

    // --- Phase 3: run the driver and capture its return value. ---
    //
    // `BootExecutor::Apply` only exposes ok/err, not the actual return term,
    // so we spawn + run_one manually to capture `pass` vs `{fail, _, _}`.
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut idle_parks = 0;
    for _ in 0..500_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("portable config reload result");
            }
            RunResult::Exception(pid, err) => {
                report_process_exception(pid, err, &sched);
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(
                    idle_parks <= 500,
                    "scheduler stayed idle for five seconds\n{}",
                    sched.render_process_snapshot()
                );
            }
            RunResult::NodeTerminated(reason) => {
                panic!("node terminated: {reason:?}")
            }
            _ => idle_parks = 0,
        }
    }
    panic!("cfg_reload_driver did not finish within 500_000 scheduler slots");
}

/// Live config reload sequence through the real OTP `application_controller`
/// gen_server started via `kernelProcess`.
///
/// Exercises `prep_config_change/0`, `config_change/1`, and the env-diff
/// logic end-to-end.  The driver's `cfg_reload_app` uses `cfg_reload_cb` as
/// its callback module; `cfg_reload_cb` does NOT export `config_change/3`
/// (optional_callback per OTP), so `do_config_change` takes the
/// `{'EXIT',{undef,_}} -> ok` path (application_controller.erl:1829).
///
/// Skip when OTP 29.0.5 ebin is not installed (the `application.beam`
/// auto-load path is not available).
#[test]
fn cfg_reload_driver_returns_pass() {
    let Some(otp_root) = otp_root() else {
        eprintln!("SKIP cfg_reload_driver_returns_pass: no OTP installation available");
        return;
    };

    let result = run_cfg_reload_driver(&otp_root);

    assert!(
        matches!(&result, EtfTerm::Atom(a) if a.as_str() == "pass"),
        "cfg_reload_driver:run/0 must return `pass`, got: {result:?}"
    );
}

/// Boot a scheduler with OTP ebin dirs, register the v2 fixtures (callback
/// module exports `config_change/3`), and run `cfg_reload_driver_v2:run/0`.
///
/// The v2 path exercises OTP's `do_config_change` invoking the callback
/// directly (application_controller.erl:1823).  The callback stores its args
/// in `persistent_term`; the driver reads them back and verifies the diff.
fn run_cfg_reload_driver_v2(otp_root: &Path) -> EtfTerm {
    let ebins = collect_otp_ebin_dirs(otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let atom_table = AtomTable::default();
    let bif_table = fixture_bif_table();
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");

    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Boot the real OTP AC gen_server + logger_server (same preamble as v1).
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel =
        pack_app_descriptor_etf("kernel", &kernel_keys, &atoms).expect("pack kernel descriptor");

    let boot_script = BootScript {
        name: "cfg_reload_v2_ac_boot".into(),
        version: "1.0".into(),
        instructions: vec![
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
        ],
    };

    if let Err(e) = BootExecutor::new(&mut sched).run(&boot_script) {
        panic!("cfg_reload_v2: real-AC boot failed: {e}");
    }

    // Register cfg_reload_cb_v2 (the callback module WITH config_change/3).
    let cb_bytes = dreamvm_test_fixtures::fixture_bytes("cfg_reload_cb_v2");
    let cb_repr = parse_beam(cb_bytes).expect("cfg_reload_cb_v2.beam must parse");
    let cb_module: DreamModule =
        lower(&cb_repr, &fixture_bif_table()).expect("cfg_reload_cb_v2.beam must lower");
    sched
        .activate_portable_module(Arc::new(cb_module))
        .expect("cfg_reload_cb_v2 activates");

    let bytes = dreamvm_test_fixtures::fixture_bytes("cfg_reload_driver_v2");
    let repr = parse_beam(bytes).expect("cfg_reload_driver_v2.beam must parse");
    let module: DreamModule =
        lower(&repr, &fixture_bif_table()).expect("cfg_reload_driver_v2.beam must lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("cfg_reload_driver_v2 activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut idle_parks = 0;
    for _ in 0..500_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("portable config reload result");
            }
            RunResult::Exception(pid, err) => {
                report_process_exception(pid, err, &sched);
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(
                    idle_parks <= 500,
                    "scheduler stayed idle for five seconds\n{}",
                    sched.render_process_snapshot()
                );
            }
            RunResult::NodeTerminated(reason) => {
                panic!("node terminated: {reason:?}")
            }
            _ => idle_parks = 0,
        }
    }
    panic!("cfg_reload_driver_v2 did not finish within 500_000 scheduler slots");
}

/// `config_change/3` callback invocation -- full path through real OTP AC.
///
/// Boots the real OTP `application_controller` gen_server, starts
/// `cfg_reload_app_v2` (mod = `cfg_reload_cb_v2`), mutates one env key, and
/// calls `config_change(EnvBefore)`.
///
/// Because `cfg_reload_cb_v2` exports `config_change/3`, OTP's
/// `do_config_change` (application_controller.erl:1823) must invoke it with
/// `Changed = [{greeting, world}], New = [], Removed = []`.  The callback
/// stores its args in `persistent_term`; the driver reads them back and
/// returns `pass` only when the args match exactly.
///
/// This test verifies the end-to-end callback invocation path, as opposed to
/// `cfg_reload_driver_returns_pass` which only exercises the undef-catch path
/// (no `config_change/3` exported).
///
/// OTP citations:
///   `application_controller.erl:1823` -- `case catch Mod:config_change(...)`
///   `application_controller.erl:1829` -- `{'EXIT', {undef, _}} -> ok` (NOT hit here)
///   `release_handler.erl:1166` -- canonical caller sequence.
///
/// Skip when OTP 29.0.5 ebin is not installed.
#[test]
fn cfg_reload_callback_invoked_with_correct_diff() {
    let Some(otp_root) = otp_root() else {
        eprintln!(
            "SKIP cfg_reload_callback_invoked_with_correct_diff: no OTP installation available"
        );
        return;
    };

    let result = run_cfg_reload_driver_v2(&otp_root);

    assert!(
        matches!(&result, EtfTerm::Atom(a) if a.as_str() == "pass"),
        "cfg_reload_driver_v2:run/0 must return `pass`, got: {result:?}"
    );
}
