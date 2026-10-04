//! eprof differential probe: run the real OTP `eprof` profiler on DREAM and
//! diff the per-MFA call counts (read back via `trace_info(_, call_time)`, the
//! exact primitive `eprof:collect_bpdf` uses) against the C BEAM oracle.
//!
//! ## What eprof exercises
//!
//! `eprof` (lib/tools/src/eprof.erl, OTP 29.0.5) is the call-time profiler.
//! Where cprof counts calls, eprof additionally accumulates wall time, leaning
//! on the `call_time` breakpoint family:
//!
//!   - `eprof:start_profiling(Rootset)` ->
//!     `erlang:trace_pattern({'_','_','_'}, true, [call_time])` +
//!     `erlang:trace(Pid, true, [call, {set_on_spawn, true}])`
//!     (eprof.erl:434-437, :626-629).
//!   - workload dispatch -> the per-MFA call_time breakpoint records, per pid,
//!     `{CallCount, Time}` (OTP: `erts_trace_call_acc`, beam_bp.c).
//!   - `eprof:collect_bpdf` -> for each loaded MFA,
//!     `erlang:trace_info(MFA, call_time)`, folding `{Pid, N, S, Us}` tuples
//!     into the per-pid `{MFA, {Count, Time}}` report (eprof.erl:666-695).
//!
//! These live in DREAM's `dreamvm-trace` / `dreamvm-bif-erlang` trace surface:
//! `trace_pattern(_, _, [call_time])` registers the per-MFA timer,
//! `call_time_enter` (dreamvm-interp call dispatch) bumps the per-pid count +
//! advances the timing cursor, and `trace_info(MFA, call_time)` reads back the
//! `[{Pid, Count, Sec, USec}]` list.
//!
//! ## Why this is a real differential, not a mock
//!
//! The driver is the committed `eprof_driver.beam` fixture, compiled from
//! `crates/dreamvm-test-fixtures/sources/eprof_driver.erl` against the
//! `mise.toml`-pinned OTP 29.0.5. It loads the *real* OTP `eprof.beam` from the
//! pinned install's `tools` ebin and runs it on the DREAM interpreter. The
//! per-MFA CALL COUNT is deterministic (eprof's call_time counts every dispatch,
//! exactly like cprof's call_count), so the counts are asserted by value; the
//! TIME column is wall-volatile and intentionally dropped by the driver.
//!
//! ## Oracle (C BEAM, OTP 29.0.5)
//!
//! ```text
//! $ escript eprof_driver_oracle.escript
//! {go,21,helper,20}
//! ```
//!
//! `go/1` is entered 21 times (N=20 down to the `go(0)` base case is 21 calls);
//! `helper/1` 20 times. `run/0` is NOT counted: it is the frame already
//! executing when `start_profiling` installs the breakpoints -- matching C BEAM
//! exactly (the same `run/0`-is-uncounted property the cprof probe relies on).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::DreamModule;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::ExitReason;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::SchedulerExitReason;
use dreamvm_sched::{
    BEAM_INTERP_STACK_SIZE, BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts,
    kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers (shared shape from cprof_differential_probe.rs)
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn preload_bytes(
    sched: &mut Scheduler,
    label: &str,
    bytes: &[u8],
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates")
}

/// Drive the scheduler until `entry` exits, returning its exit value.
fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<EtfTerm, String> {
    let mut consecutive_drains = 0;
    for _ in 0..5_000_000 {
        match sched.run_one() {
            #[cfg(feature = "term-heap-kernel-migration")]
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string());
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::dream_to_etf(&value).map_err(|error| error.to_string());
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("driver exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("driver raised: {exc:?}"));
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                consecutive_drains += 1;
                if consecutive_drains > 500 {
                    return Err("scheduler drained repeatedly before the driver exited".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 5000000 slots".into())
}

// ---------------------------------------------------------------------------
// Term-decoding helpers
// ---------------------------------------------------------------------------

fn atom_text(t: &EtfTerm) -> Option<String> {
    match t {
        EtfTerm::Atom(a) => Some(a.as_str().to_string()),
        _ => None,
    }
}

fn small_int(t: &EtfTerm) -> Option<i64> {
    match t {
        EtfTerm::SmallInteger(n) => Some(i64::from(*n)),
        EtfTerm::Integer(n) => Some(i64::from(*n)),
        _ => None,
    }
}

fn tuple_to_vec(t: &EtfTerm) -> Option<&[EtfTerm]> {
    match t {
        EtfTerm::Tuple(elems) => Some(elems),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// eprof end-to-end differential: load the real OTP `eprof` module, run it on
/// DREAM over `eprof_driver:run/0`, and assert the per-MFA `call_time` CALL
/// COUNTS read back via `trace_info(_, call_time)` match the C BEAM oracle
/// exactly. Time is volatile and is dropped by the driver, so only the
/// deterministic counts are asserted (per the eprof differential discipline).
#[test]
fn eprof_call_time_counts_match_otp() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping eprof differential probe: no OTP installation available. \
             Set DREAM_OTP_ROOT or run `mise install`."
        );
        return;
    };

    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let result: Result<EtfTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("eprof-differential-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
                for ebin in &ebins {
                    sched.code_path_mut().add_pathz(ebin.clone());
                }
                let atoms = sched.arc_atom_table();
                let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
                    .expect("kernel.app must be on the OTP code path");
                let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
                    .expect("pack the validated kernel application descriptor");
                drop(atoms);
                let boot = BootScript {
                    name: "eprof_differential_probe".into(),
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
                        BootInstruction::Apply(ApplyEntry {
                            module: atom("application"),
                            function: atom("ensure_all_started"),
                            args: vec![EtfTerm::Atom(atom("kernel"))],
                        }),
                    ],
                };
                BootExecutor::new(&mut sched)
                    .run(&boot)
                    .expect("kernel boot must succeed before the eprof probe");
                let driver_mod = preload_bytes(
                    &mut sched,
                    "eprof_driver",
                    dreamvm_test_fixtures::fixture_bytes("eprof_driver"),
                );
                let run_fn = sched.atom_table().intern("run").expect("intern run");
                let entry = sched.spawn_activated_module(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: vec![],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry)
            })
            .expect("spawn eprof probe thread")
            .join()
            .expect("eprof probe thread panicked")
    });

    let report = result.unwrap_or_else(|e| {
        panic!(
            "eprof_driver:run/0 failed on DREAM (eprof relies on \
             trace_pattern([call_time]) + trace_info(call_time)):\n  {e}"
        );
    });

    // Expected C BEAM oracle (OTP 29.0.5): {go, 21, helper, 20}.
    let top = tuple_to_vec(&report)
        .unwrap_or_else(|| panic!("run/0 must return a 4-tuple; got {report:?}"));
    assert_eq!(
        top.len(),
        4,
        "eprof_driver:run/0 must return {{go, GoCount, helper, HelperCount}}; got {top:?}"
    );

    assert_eq!(
        atom_text(&top[0]).as_deref(),
        Some("go"),
        "tuple element 1 must be the atom `go`; got {:?}",
        top[0]
    );
    assert_eq!(
        small_int(&top[1]),
        Some(21),
        "go/1 call_time count must be 21 (matching C BEAM oracle); got {:?}",
        top[1]
    );
    assert_eq!(
        atom_text(&top[2]).as_deref(),
        Some("helper"),
        "tuple element 3 must be the atom `helper`; got {:?}",
        top[2]
    );
    assert_eq!(
        small_int(&top[3]),
        Some(20),
        "helper/1 call_time count must be 20 (matching C BEAM oracle); got {:?}",
        top[3]
    );
}
