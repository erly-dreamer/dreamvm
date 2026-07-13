//! cprof differential probe: run the real OTP `cprof` profiler on DREAM and
//! diff the `cprof:analyse/1` structure against the C BEAM oracle.
//!
//! ## What cprof exercises
//!
//! `cprof` (lib/tools/src/cprof.erl, OTP 29.0.1) is the call-count profiler.
//! It is the simplest of the three OTP trace-based profilers -- pure call
//! counting, no timing -- and leans on exactly three primitives:
//!
//!   - `cprof:start/0` -> `erlang:trace_pattern(on_load, true, [call_count])`
//!     + `erlang:trace_pattern({'_','_','_'}, true, [call_count])`.
//!   - workload dispatch -> the per-MFA call_count breakpoint fires for every
//!     call (OTP: `erts_atomic_inc_nob` on the code-info call_count word,
//!     beam_bp.c).
//!   - `cprof:analyse/1` -> for each `{F,A}` in `Mod:module_info(functions)`,
//!     `erlang:trace_info({Mod,F,A}, call_count)`, fold the counts into the
//!     `{Mod, ModCount, [{MFA, Count}]}` shape (cprof.erl:373-382).
//!
//! All three live in DREAM's `dreamvm-trace` / `dreamvm-bif-erlang` trace
//! surface: `trace_pattern(_, _, [call_count])` registers the per-MFA counter,
//! `maybe_increment_call_count` (dreamvm-interp call dispatch) increments it
//! unconditionally (process-agnostic, mirroring OTP's code-pointer model), and
//! `trace_info({M,F,A}, call_count)` reads it back.
//!
//! ## Why this is a real differential, not a mock
//!
//! The driver is the committed `cprof_driver.beam` fixture, compiled from
//! `crates/dreamvm-test-fixtures/sources/cprof_driver.erl` against the
//! `mise.toml`-pinned OTP 29.0.1. It loads the *real* OTP `cprof.beam` from the
//! pinned install's `tools` ebin and runs it on the DREAM interpreter. The
//! analysis structure DREAM produces must match the C BEAM oracle exactly --
//! call counts are deterministic (cprof counts every dispatch), so the SHAPE
//! and the COUNTS are both asserted, not normalised.
//!
//! ## Oracle (C BEAM, OTP 29.0.1)
//!
//! ```text
//! $ escript cprof_driver_oracle.escript
//! {cprof_driver,41,[{{cprof_driver,go,1},21},{{cprof_driver,helper,1},20}]}
//! ```
//!
//! `go/1` is called 21 times (N=20 down to the `go(0)` base case is 21 calls);
//! `helper/1` 20 times; module total 41. `run/0` is NOT counted: it is the
//! frame already executing when `cprof:start/0` installs the breakpoints, so
//! its single entry predates counting -- matching C BEAM exactly.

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
use dreamvm_term::{OffHeapTerm, ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers (shared shape from tprof_probe.rs)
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
// Term-decoding helpers (atom text comes straight off the AtomIndex; no
// scheduler table lookup needed).
// ---------------------------------------------------------------------------

/// Resolve an atom term to its text.
fn atom_text(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
        _ => None,
    }
}

/// Decode a proper list into a Vec of element terms.
fn list_to_vec(t: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                out.push(head.clone());
                cur = tail.clone();
            }
            _ => return None,
        }
    }
}

/// Decode a small integer term.
fn small_int(t: &Term) -> Option<i64> {
    match t.view() {
        ReprView::Int(n) => Some(n),
        _ => None,
    }
}

/// Decode a tuple into a Vec of element terms.
fn tuple_to_vec(t: &Term) -> Option<Vec<Term>> {
    match t.view() {
        ReprView::Tuple(elems) => Some(elems.to_vec()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// cprof end-to-end differential: load the real OTP `cprof` module, run it on
/// DREAM over `cprof_driver:run/0`, and assert the `cprof:analyse/1` structure
/// matches the C BEAM oracle exactly (deterministic call counts).
#[test]
fn cprof_analyse_call_counts_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping cprof differential probe: mise OTP 29.0.1 not installed. \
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

    // Boot kernel + AC so code:ensure_loaded / autoload work for cprof + deps.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the OTP code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);

    let boot = BootScript {
        name: "cprof_differential_probe".into(),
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
        .expect("kernel boot must succeed before the cprof probe");

    // Preload the driver fixture (cprof + tools deps autoload from the OTP path).
    let driver_mod = preload_bytes(
        &mut sched,
        "cprof_driver",
        dreamvm_test_fixtures::fixture_bytes("cprof_driver"),
    );

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let result: Result<OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("cprof-differential-probe".into())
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
            .expect("spawn cprof probe thread")
            .join()
            .expect("cprof probe thread panicked")
    });

    let analysis = result
        .unwrap_or_else(|e| {
            panic!(
                "cprof_driver:run/0 failed on DREAM (cprof relies on \
             trace_pattern([call_count]) + trace_info(call_count)):\n  {e}"
            );
        })
        .into_term();

    // Expected C BEAM oracle (OTP 29.0.1):
    //   {cprof_driver, 41, [{{cprof_driver,go,1},21},{{cprof_driver,helper,1},20}]}
    let top = tuple_to_vec(&analysis)
        .unwrap_or_else(|| panic!("analyse/1 must return a 3-tuple; got {analysis:?}"));
    assert_eq!(
        top.len(),
        3,
        "cprof:analyse/1 must return {{Mod, ModCount, FuncList}}; got {top:?}"
    );

    assert_eq!(
        atom_text(&top[0]).as_deref(),
        Some("cprof_driver"),
        "tuple element 1 must be the module atom `cprof_driver`; got {:?}",
        top[0]
    );

    assert_eq!(
        small_int(&top[1]),
        Some(41),
        "module total call count must be 41 (matching C BEAM oracle); got {:?}",
        top[1]
    );

    // FuncList: [{{cprof_driver,go,1},21}, {{cprof_driver,helper,1},20}].
    let funcs = list_to_vec(&top[2])
        .unwrap_or_else(|| panic!("analyse/1 FuncList must be a proper list; got {:?}", top[2]));

    // Collect into a (Fun, Arity, Count) set so ordering differences (if any)
    // do not flake the structural assertion. cprof:analyse sorts by count
    // descending; we assert the SET of (MFA -> Count) pairs.
    let mut got: Vec<(String, i64, i64)> = funcs
        .iter()
        .map(|entry| {
            let pair = tuple_to_vec(entry).unwrap_or_else(|| {
                panic!("each FuncList entry must be {{MFA, Count}}; got {entry:?}")
            });
            assert_eq!(
                pair.len(),
                2,
                "FuncList entry must be a 2-tuple; got {pair:?}"
            );
            let mfa = tuple_to_vec(&pair[0])
                .unwrap_or_else(|| panic!("MFA must be a 3-tuple; got {:?}", pair[0]));
            assert_eq!(mfa.len(), 3, "MFA must be {{M,F,A}}; got {mfa:?}");
            assert_eq!(
                atom_text(&mfa[0]).as_deref(),
                Some("cprof_driver"),
                "MFA module must be cprof_driver; got {:?}",
                mfa[0]
            );
            let fun = atom_text(&mfa[1])
                .unwrap_or_else(|| panic!("MFA function must be an atom; got {:?}", mfa[1]));
            let arity = small_int(&mfa[2])
                .unwrap_or_else(|| panic!("MFA arity must be an int; got {:?}", mfa[2]));
            let count = small_int(&pair[1])
                .unwrap_or_else(|| panic!("Count must be an int; got {:?}", pair[1]));
            (fun, arity, count)
        })
        .collect();
    got.sort();

    let expected: Vec<(String, i64, i64)> =
        vec![("go".to_string(), 1, 21), ("helper".to_string(), 1, 20)];

    assert_eq!(
        got, expected,
        "cprof:analyse/1 call counts must match the C BEAM oracle exactly:\n  \
         expected {expected:?}\n  got      {got:?}\n\
         (go/1 = 21 calls, helper/1 = 20 calls; deterministic per-MFA call_count)"
    );
}
