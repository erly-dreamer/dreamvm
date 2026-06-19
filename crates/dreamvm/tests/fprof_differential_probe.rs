//! fprof differential probe: run the real OTP `fprof` profiler on DREAM and
//! diff the per-MFA call counts (parsed from `fprof:analyse`'s call-graph
//! report) against the C BEAM oracle.
//!
//! ## What fprof exercises
//!
//! `fprof` (lib/tools/src/fprof.erl, OTP 29.0.1) is the call-graph time
//! profiler. Unlike eprof/cprof (which use `call_time`/`call_count`
//! breakpoints), fprof traces with full call MESSAGES and reconstructs the call
//! tree from them. Its trace setup (`fprof.erl:2125-2145`) is:
//!
//!   - `erlang:trace_pattern({'_','_','_'}, MS, [local])` with
//!     `MS = [{'_', [], [{message, {{cp, {caller}}}}]}]` -- a LOCAL call-trace
//!     match-spec whose action sets the message's 5th element to
//!     `{cp, CallerMFA}` (the continuation pointer = the caller's MFA, via the
//!     `{caller}` match-spec function).
//!   - `erlang:trace(Pid, true, [{tracer, Tracer}, call, return_to, running,
//!     procs, garbage_collection, arity, timestamp, set_on_spawn])`.
//!   - the call tree is rebuilt from the `{trace_ts, Pid, call, {M,F,A},
//!     {cp, CP}, TS}` and `{trace_ts, Pid, return_to, {M,F,A}, TS}` event
//!     stream (`fprof.erl:2366,2381`).
//!
//! The two trace-layer features this exercises in DREAM:
//!   1. the `{caller}` match-spec action (already supported -- `caller_mfa` in
//!      dreamvm-interp) feeding the `{{cp,{caller}}}` message -> the `{cp, CP}`
//!      call-event annotation rides DREAM's existing match-spec-result (5th
//!      element) path, NOT a VM-native cp field.
//!   2. `return_to` event delivery (already emitted by `emit_return_to_event`
//!      from the interpreter's `op_return` path, gated on TRACE_RETURN_TO).
//!
//! ## Why this is a real differential, not a mock
//!
//! The driver is the committed `fprof_driver.beam` fixture, compiled from
//! `crates/dreamvm-test-fixtures/sources/fprof_driver.erl` against the
//! `mise.toml`-pinned OTP 29.0.1. It loads the *real* OTP `fprof.beam` and runs
//! the full `fprof:apply` -> `fprof:profile` -> `fprof:analyse` pipeline on the
//! DREAM interpreter, then parses the deterministic per-MFA CALL COUNTS (the CNT
//! column) out of the call-graph report. Counts are asserted by value; the
//! ACC/OWN time columns are wall-volatile and dropped by the driver.
//!
//! ## Oracle (C BEAM, OTP 29.0.1)
//!
//! ```text
//! $ escript fprof_driver_oracle.escript
//! {go,6,helper,5}
//! ```
//!
//! `go/1` is called 6 times (N=5 down to the `go(0)` base case is 6 calls);
//! `helper/1` 5 times. (`fprof:apply(fprof_driver, go, [5])`.)

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BEAM_INTERP_STACK_SIZE, BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts,
    kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers (shared shape from eprof_differential_probe.rs)
// ---------------------------------------------------------------------------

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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(a.as_str()).expect("atom table cap")
    }
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule =
        dreamvm_ir::lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new())
            .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module.clone()));
    module
}

/// Drive the scheduler until `entry` exits, returning its exit value.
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
                if consecutive_drains > 50 {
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

fn atom_text(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
        _ => None,
    }
}

fn small_int(t: &Term) -> Option<i64> {
    match t.view() {
        ReprView::Int(n) => Some(n),
        _ => None,
    }
}

fn tuple_to_vec(t: &Term) -> Option<Vec<Term>> {
    match t.view() {
        ReprView::Tuple(elems) => Some(elems.to_vec()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// fprof end-to-end differential: load the real OTP `fprof` module, run the
/// full `apply` -> `profile` -> `analyse` pipeline on DREAM over
/// `fprof_driver:run/0`, and assert the per-MFA CALL COUNTS parsed from the
/// call-graph report match the C BEAM oracle exactly. Time is volatile and is
/// dropped by the driver, so only the deterministic counts are asserted. This
/// exercises the `{caller}` -> `{cp, CP}` call-event annotation and `return_to`
/// delivery -- the two trace-layer features fprof depends on.
///
/// SCOPED GAP (`#[ignore]`): the *trace-layer* features fprof needs are
/// implemented and differentially verified at the unit level by
/// `dreamvm-sched/tests/trace_matchspec_oracle.rs::
/// oracle_fprof_cp_annotation_and_return_to` (the `{{cp,{caller}}}` call
/// annotation + `return_to` events under fprof's exact `[call,return_to,arity]`
/// flag combo + match-spec). What this full-pipeline probe additionally needs
/// is OUT of the trace layer's scope: `fprof:apply`/`profile`/`analyse` spawns a
/// tracer PORT, drives real FILE I/O (writes the raw trace to a file, then
/// `file:consult`s the analysis back), and uses timers -- all of which require
/// the scheduler to run inside a Tokio runtime with a live port table + file
/// driver. The bare `Scheduler::run_one` differential harness (shared with the
/// cprof/eprof probes, which are pure in-memory `trace_info` reads) panics at
/// `dreamvm-interp`'s port-BIF path with "no reactor running". Un-`#[ignore]`
/// this once an fprof-grade port+file e2e harness exists; the differential
/// infrastructure + the `{go,6,helper,5}` oracle are ready for it.
#[test]
#[ignore = "fprof full pipeline needs a port + file-I/O + Tokio harness; the \
            trace-layer features (cp annotation + return_to) are covered by \
            trace_matchspec_oracle::oracle_fprof_cp_annotation_and_return_to"]
fn fprof_call_graph_counts_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping fprof differential probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Boot kernel + AC so code:ensure_loaded / autoload work for fprof + deps.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the OTP code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);

    let boot = BootScript {
        name: "fprof_differential_probe".into(),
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
        .expect("kernel boot must succeed before the fprof probe");

    // Preload the driver fixture (fprof + tools deps autoload from the OTP path).
    let driver_mod = preload_bytes(
        &mut sched,
        "fprof_driver",
        dreamvm_test_fixtures::fixture_bytes("fprof_driver"),
    );

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let result: Result<Term, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("fprof-differential-probe".into())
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
                drive_to_exit(&mut sched, &entry)
            })
            .expect("spawn fprof probe thread")
            .join()
            .expect("fprof probe thread panicked")
    });

    let report = result.unwrap_or_else(|e| {
        panic!(
            "fprof_driver:run/0 failed on DREAM (fprof relies on the \
             {{caller}} match-spec -> {{cp, CP}} call annotation + return_to \
             delivery):\n  {e}"
        );
    });

    // Expected C BEAM oracle (OTP 29.0.1): {go, 6, helper, 5}.
    let top = tuple_to_vec(&report)
        .unwrap_or_else(|| panic!("run/0 must return a 4-tuple; got {report:?}"));
    assert_eq!(
        top.len(),
        4,
        "fprof_driver:run/0 must return {{go, GoCount, helper, HelperCount}}; got {top:?}"
    );

    assert_eq!(
        atom_text(&top[0]).as_deref(),
        Some("go"),
        "tuple element 1 must be the atom `go`; got {:?}",
        top[0]
    );
    assert_eq!(
        small_int(&top[1]),
        Some(6),
        "go/1 fprof call count must be 6 (matching C BEAM oracle); got {:?}",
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
        Some(5),
        "helper/1 fprof call count must be 5 (matching C BEAM oracle); got {:?}",
        top[3]
    );
}
