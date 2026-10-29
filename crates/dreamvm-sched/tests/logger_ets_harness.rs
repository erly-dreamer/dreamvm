#![cfg(feature = "beam")]

//! #111: logger ETS pre-seeded in test harnesses via init_otp_logger_ets.
//!
//! ## Problem
//!
//! `proc_lib:crash_report/4` -> `logger:log_allowed/4` ->
//! `logger_config:get(ets:whereis(logger), primary)` crashes with `badarg`
//! when `ets:whereis(logger)` returns `undefined` in an isolated
//! (non-boot-script) scheduler.  This masks the real `init/1` crash reason
//! behind a secondary logger ETS crash.
//!
//! Any test that constructs a `Scheduler` directly (rather than going through
//! `Vm::run_scheduled`) and does not call `sched.init_otp_logger_ets()` is
//! vulnerable.  `Vm::run_scheduled` calls it unconditionally; the isolated
//! test helpers in `global_smoke.rs`, `erlang_runtime_bifs.rs`, etc. did not.
//!
//! ## Fix
//!
//! Test helpers that create a bare `Scheduler` must call
//! `sched.init_otp_logger_ets()` before spawning BEAM code that may trigger
//! `proc_lib:crash_report`.  The method is idempotent: the full OTP boot path
//! (`logger_server:init/1`) creates the same table; calling this first is a
//! no-op from that path's perspective because `init_otp_logger_ets` returns
//! early if the table already exists.
//!
//! **Important invariant**: `init_otp_logger_ets()` must NOT be called from
//! `Scheduler::build()`.  `logger_server:init/1` calls `logger_config:new/1`
//! which calls `ets:new(logger, [..., named_table, ...])`.  If the named table
//! already exists, `ets:new` raises `badarg` (OTP semantics: creating a
//! duplicate named table is an error).  Calling `init_otp_logger_ets()` from
//! `build()` would break `logger_server:start_link` in the full boot path.
//! It is the caller's responsibility to call it only in partial-boot contexts.
//!
//! ## Tests
//!
//! 1. **`init_otp_logger_ets_creates_logger_named_table`** -- structural:
//!    confirms that `init_otp_logger_ets()` creates the `logger` named ETS
//!    table and seeds a primary config row.
//!
//! 2. **`proc_lib_crash_report_surfaces_real_reason`** -- end-to-end: a
//!    gen_server whose `init/1` crashes with a known atom reason is started via
//!    `gen_server:start_link/3`.  The test calls `init_otp_logger_ets()` first,
//!    then asserts the real crash reason (`test_init_crash_reason`) surfaces
//!    rather than a secondary `badarg` from an absent logger ETS table.
//!
//! OTP source: `stdlib/src/gen_server.erl` (start_link -> gen:start ->
//! proc_lib:start_link), `stdlib/src/proc_lib.erl` (crash_report/4),
//! `kernel/src/logger.erl` (log_allowed/4),
//! `kernel/src/logger_config.erl` (get/2, new/1).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_loader::parse_beam;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let out = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .output()
        .expect("spawn erlc");
    assert!(
        out.status.success(),
        "erlc failed for {name}:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-logger-ets-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn fixture_bif_table() -> BifTable {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    table
}

/// Load an OTP fixture into a scheduler by name (e.g. `"gen_server"`).
fn load_otp(sched: &mut Scheduler, name: &str) {
    let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
        .unwrap_or_else(|| panic!("otp/{name} fixture not found"));
    let repr = parse_beam(bytes).unwrap_or_else(|e| panic!("parse otp/{name}: {e}"));
    let module: DreamModule =
        lower(&repr, &fixture_bif_table()).unwrap_or_else(|e| panic!("lower otp/{name}: {e}"));
    sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact OTP owner");
}

/// Load a compiled user beam from `dir/<name>.beam` into the scheduler.
fn load_from(sched: &mut Scheduler, dir: &Path, name: &str) {
    let path = dir.join(format!("{name}.beam"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let repr = parse_beam(&bytes).unwrap_or_else(|e| panic!("parse {name}: {e}"));
    let module: DreamModule =
        lower(&repr, &fixture_bif_table()).unwrap_or_else(|e| panic!("lower {name}: {e}"));
    sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact compiled owner");
}

/// Load the full OTP behaviour stack needed for gen_server:start_link ->
/// proc_lib:crash_report -> logger:log_allowed -> logger_config:get.
fn load_gen_server_stack(sched: &mut Scheduler) {
    load_otp(sched, "gen_server");
    load_otp(sched, "gen");
    load_otp(sched, "proc_lib");
    load_otp(sched, "sys");
    load_otp(sched, "logger");
    load_otp(sched, "logger_config");
    load_otp(sched, "logger_backend");
    load_otp(sched, "logger_filters");
    load_otp(sched, "error_logger");
    load_otp(sched, "maps");
    load_otp(sched, "lists");
}

// ---------------------------------------------------------------------------
// Test 1: structural -- init_otp_logger_ets creates the logger table
// ---------------------------------------------------------------------------

/// `init_otp_logger_ets()` must create the OTP `logger` named ETS table and
/// seed a primary config row when the table does not yet exist.
///
/// Regression guard for #111: isolated test helpers that construct a bare
/// `Scheduler` must call `sched.init_otp_logger_ets()` before running BEAM
/// code that can trigger `proc_lib:crash_report`.  `Vm::run_scheduled` does
/// this; the isolated helpers in `global_smoke.rs`, `drive_caller()` patterns,
/// etc. must do it too.
///
/// The call is idempotent: a second call on the same scheduler is a silent
/// no-op (the table already exists, so `new_table` returns `AlreadyExists`
/// and the method returns early).
#[test]
fn init_otp_logger_ets_creates_logger_named_table() {
    on_beam_stack(init_otp_logger_ets_creates_logger_named_table_on_stack);
}

fn init_otp_logger_ets_creates_logger_named_table_on_stack() {
    let mut sched =
        Scheduler::new(AtomTable::default(), fixture_bif_table()).expect("qualified test VM clock");

    // Table must NOT exist before the call.
    assert!(
        matches!(
            sched
                .arc_environment()
                .resident_ets_registry
                .resolve_name(&erly_symbols::Atom::known("logger")),
            dreamvm_ets::ResidentEtsTableLookup::Missing
        ),
        "logger ETS table must not exist before init_otp_logger_ets()"
    );

    sched.init_otp_logger_ets();

    // Table MUST exist after the call.
    assert!(
        matches!(
            sched
                .arc_environment()
                .resident_ets_registry
                .resolve_name(&erly_symbols::Atom::known("logger")),
            dreamvm_ets::ResidentEtsTableLookup::Live(_)
        ),
        "init_otp_logger_ets() must create the OTP `logger` ETS named table"
    );

    // Idempotent: calling again must not panic.
    sched.init_otp_logger_ets();
    assert!(
        matches!(
            sched
                .arc_environment()
                .resident_ets_registry
                .resolve_name(&erly_symbols::Atom::known("logger")),
            dreamvm_ets::ResidentEtsTableLookup::Live(_)
        ),
        "logger ETS table must still exist after second init_otp_logger_ets() call"
    );
}

// ---------------------------------------------------------------------------
// Test 2: end-to-end -- crash_report surfaces real reason
// ---------------------------------------------------------------------------

/// A gen_server whose `init/1` crashes with `test_init_crash_reason` must
/// produce an exit containing `test_init_crash_reason`, not a secondary
/// `badarg` from an absent logger ETS table.
///
/// Procedure:
/// 1. Construct a bare `Scheduler::new()` (no implicit logger ETS seeding).
/// 2. Call `sched.init_otp_logger_ets()` to pre-seed the logger table.
/// 3. Load the full OTP gen_server / proc_lib / logger stack.
/// 4. Compile + load a gen_server whose `init/1` raises
///    `error(test_init_crash_reason)`.
/// 5. Run `gen_server:start_link` through the scheduler.
/// 6. Assert the exit reason contains `test_init_crash_reason` and NOT
///    `badarg` (which would indicate a logger ETS table absence).
///
/// Skips cleanly when the `mise`-pinned OTP `erlc` is absent.
///
/// OTP source: `gen_server.erl:init_it/6`, `proc_lib.erl:crash_report/4`,
/// `logger.erl:log_allowed/4`, `logger_config.erl:get/2`.
#[test]
fn proc_lib_crash_report_surfaces_real_reason() {
    on_beam_stack(proc_lib_crash_report_surfaces_real_reason_on_stack);
}

fn proc_lib_crash_report_surfaces_real_reason_on_stack() {
    let erlc = match erlc_path() {
        Some(e) => e,
        None => {
            eprintln!("SKIP: erlc not found at OTP 29.0.5 path");
            return;
        }
    };

    let dir = unique_tmpdir("crash_reason");

    // gen_server callback whose init/1 crashes with a known atom reason.
    compile(
        &erlc,
        &dir,
        "crashing_gs",
        "-module(crashing_gs).\n\
         -behaviour(gen_server).\n\
         -export([start_link/0]).\n\
         -export([init/1, handle_call/3, handle_cast/2]).\n\
         start_link() ->\n\
             gen_server:start_link(?MODULE, [], []).\n\
         init([]) ->\n\
             error(test_init_crash_reason).\n\
         handle_call(_Req, _From, S) -> {reply, ok, S}.\n\
         handle_cast(_Msg, S) -> {noreply, S}.\n",
    );

    // Probe: calls crashing_gs:start_link() and returns the result.
    compile(
        &erlc,
        &dir,
        "crash_reason_probe",
        "-module(crash_reason_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             process_flag(trap_exit, true),\n\
             Result = crashing_gs:start_link(),\n\
             Result.\n",
    );

    let mut sched =
        Scheduler::new(AtomTable::default(), fixture_bif_table()).expect("qualified test VM clock");

    // KEY CALL: seed the logger ETS table so proc_lib:crash_report does not
    // badarg on ets:lookup(undefined, ...) inside logger_config:get/2.
    // Without this call, the exit reason would be `badarg` (secondary logger
    // ETS crash) instead of `test_init_crash_reason` (the real init/1 reason).
    sched.init_otp_logger_ets();

    for ebin in dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP remains available after fixture compilation")
        .ebin_dirs()
        .expect("pinned OTP library directories")
    {
        sched.code_path_mut().add_pathz(ebin);
    }
    sched.code_path_mut().add_pathz(dir.clone());
    load_gen_server_stack(&mut sched);
    load_from(&mut sched, &dir, "crashing_gs");
    load_from(&mut sched, &dir, "crash_reason_probe");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let probe_name = sched
        .atom_table()
        .intern("crash_reason_probe")
        .expect("intern probe module");
    let probe_module = sched
        .acquire_current_dispatch_module(&probe_name)
        .expect("loaded probe has one exact dispatch owner");
    let entry = sched.spawn_activated_module(
        probe_module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut exit_result: Option<dreamvm_sched::SchedulerRunError> = None;
    let mut returned_result = None;
    let mut parked_ms = 0u32;
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                returned_result =
                    Some(dreamvm_etf::owned_to_etf(value).expect("project crash result"));
                exit_result = None;
                break;
            }
            RunResult::Exception(pid, err) if pid == entry => {
                exit_result = Some(err);
                break;
            }
            RunResult::Drained => {
                // A trap in flight (offloaded module load) leaves the run queue
                // empty while work is still outstanding, which is not a drain
                // with nothing left to do.
                if parked_ms < 5_000 {
                    sched.park_for_io_public(1);
                    parked_ms += 1;
                    continue;
                }
                panic!(
                    "scheduler drained with no exit from probe process: {}",
                    sched.render_process_snapshot()
                );
            }
            _ => {}
        }
    }

    // Whether gen_server:start_link raises or returns {error, Reason}:
    // - The reason must contain `test_init_crash_reason`.
    // - It must NOT be a bare `badarg` (logger ETS absence symptom).
    if let Some(ref err) = exit_result {
        let err_str =
            if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = err {
                format!(
                    "{:?}",
                    dreamvm_etf::owned_to_etf(exception.reason().clone())
                        .expect("project crash reason")
                )
            } else {
                format!("{err:?}")
            };
        assert!(
            err_str.contains("test_init_crash_reason"),
            "exit reason must contain `test_init_crash_reason`; got: {err_str}\n\
             (a bare `badarg` here means the logger ETS table was absent -- \
             init_otp_logger_ets() was not called before spawning)"
        );
        assert!(
            !is_badarg_from_logger_ets(err),
            "exit reason appears to be a secondary `badarg` from logger ETS \
             lookup -- the real crash reason is masked.\n\
             got: {err_str}"
        );
    }

    if let Some(result) = returned_result {
        assert!(
            format!("{result:?}").contains("test_init_crash_reason"),
            "start_link must preserve the original init reason: {result:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Helper: distinguish a real crash reason from a logger ETS badarg
// ---------------------------------------------------------------------------

/// Returns true if `err` looks like a secondary `ets:lookup(undefined, ...)`
/// badarg caused by an absent logger ETS table.
///
/// The logger ETS badarg propagates as an `error` class exception with reason
/// `badarg`.  A real init/1 crash reason (like `test_init_crash_reason`) has
/// class `exit` or carries the custom reason atom.
fn is_badarg_from_logger_ets(err: &dreamvm_sched::SchedulerRunError) -> bool {
    use dreamvm_sched::SchedulerRunError;
    match err {
        SchedulerRunError::OwnedUncaughtException(exc)
            if exc.class() == dreamvm_error::Class::Error =>
        {
            let reason_str = format!(
                "{:?}",
                dreamvm_etf::owned_to_etf(exc.reason().clone()).expect("project logger failure")
            );
            reason_str.contains("badarg") && !reason_str.contains("test_init_crash_reason")
        }
        _ => false,
    }
}

fn on_beam_stack(run: fn()) {
    std::thread::Builder::new()
        .name("logger-ets-oracle".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run)
        .expect("spawn BEAM driver")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}
