//! `int`/`debugger` interpret-path verdict probe.
//!
//! The OTP `int` debugger makes a module "interpreted" by routing every call
//! to that module's functions through a pure-Erlang meta-interpreter
//! (`dbg_ieval`). The mechanism that performs the routing is the native
//! `erts_debug:breakpoint(MFA, Flag)` BIF: it reroutes calls to the matched
//! MFA to `error_handler:breakpoint/3` -> `int:eval/3` -> `dbg_debugged:eval/3`
//! -> `dbg_ieval:eval/3`. There is no alternate entry into `dbg_ieval`; the
//! meta-interpreter is *pure Erlang* but it is *only reached* via the native
//! breakpoint trap.
//!
//! ## Why this matters for DREAM
//!
//! `int:i(Mod)` (`lib/debugger/src/int.erl:872 load/2`) hard-asserts the
//! native breakpoint succeeded:
//!
//! ```erlang
//! true = erts_debug:breakpoint({Mod, '_', '_'}, true) > 0    % int.erl:891
//! ```
//!
//! DREAM stubs `erts_debug:breakpoint/2` as `error:undef`
//! (`dreamvm-bif-erlang/src/erts_debug.rs`), so this assertion crashes and
//! `int:i/1` fails. The meta-interpreter cannot be reached *without* a
//! working breakpoint reroute, so there is no "meta-interpreter-only" subset
//! that side-steps the native mechanism. See the module-level verdict in
//! `erts_debug.rs::bif_erts_debug_breakpoint_2`.
//!
//! ## What this probe asserts (the verdict, made executable)
//!
//! 1. The `int` module itself **loads** on DREAM (the "PARTIAL" classification
//!    is correct -- the app is present and loadable, only the interpret path
//!    is blocked).
//! 2. `erts_debug:breakpoint({Mod, '_', '_'}, true)` raises `error:undef` on
//!    DREAM -- pinning the exact blocker that `int:i/1` line 891 hits.
//!
//! When (and if) a future lane implements an interpreter-level breakpoint
//! reroute, assertion (2) flips and this probe must be updated to drive the
//! full `int:i` -> `int:break` -> session flow.
//!
//! ## OTP citation
//!
//! - `lib/debugger/src/int.erl` (Ericsson AB, Apache 2.0):
//!     - `i/1` -> `i2/3` -> `int_mod/2` -> `load/2` (lines 185, 229, 855, 872)
//!     - `load/2:891` -- `true = erts_debug:breakpoint({Mod,'_','_'},true) > 0`
//!     - `break/2:447` -- talks to `dbg_iserver` (pure Erlang), NOT the BIF
//!     - `eval/3:827` -- `dbg_debugged:eval(Mod, Func, Args)`
//! - `lib/debugger/src/dbg_debugged.erl:37` -- `dbg_ieval:eval(Mod,Func,Args)`,
//!   "Called via the error handler."
//! - `lib/kernel/src/error_handler.erl:133` -- `breakpoint(M,F,A) ->
//!   (int()):eval(M,F,A)`.
//! - `lib/kernel/src/erts_debug.erl:50` -- "Reroutes calls to the given MFA to
//!   error_handler:breakpoint/3"; `breakpoint/2 -> erlang:nif_error(undef)`
//!   (the BIF body lives in `erts/emulator/beam/beam_debug.c`).
//!
//! ## Skipped (not failed) when `mise` OTP 29.0.1 is not installed
//!
//! Mirrors `dbg_tracer_probe.rs`: without the pinned OTP install we print a
//! skip notice and exit clean.

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecError, BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers (shared pattern with dbg_tracer_probe)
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

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "int_interpret_probe".into(),
        version: "1.0".into(),
        instructions,
    }
}

fn boot_kernel_instructions(sched: &mut Scheduler) -> Vec<BootInstruction> {
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the int probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    vec![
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
    ]
}

fn new_scheduler_with_otp(ebins: &[PathBuf]) -> Scheduler {
    let sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched
}

// ---------------------------------------------------------------------------
// Probe 1: the `int` module loads (the "PARTIAL" classification is correct)
// ---------------------------------------------------------------------------

/// `int` loads on DREAM -- proving the debugger app is present and loadable.
///
/// `int:interpreted/0` returns the list of currently-interpreted modules
/// (empty after a fresh `int:start/0`); it is a pure-Erlang `dbg_iserver`
/// query that does NOT touch the native breakpoint BIF. If `int` itself were
/// unloadable, the classification would be "MISSING", not "PARTIAL".
///
/// OTP: `int.erl:interpreted/0` -> `dbg_iserver:safe_call(all_interpreted)`.
#[test]
fn int_module_loads_and_starts() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping int_module_loads_and_starts: mise OTP 29.0.1 not installed");
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "expected ebin dirs under OTP lib");

    let mut sched = new_scheduler_with_otp(&ebins);
    let mut instrs = boot_kernel_instructions(&mut sched);
    // int:start/0 -> dbg_iserver:start() (pure Erlang gen_server; no BIF trap).
    instrs.push(BootInstruction::Apply(ApplyEntry {
        module: atom("int"),
        function: atom("start"),
        args: vec![],
    }));
    // int:interpreted/0 -> dbg_iserver:safe_call(all_interpreted) -> [].
    instrs.push(BootInstruction::Apply(ApplyEntry {
        module: atom("int"),
        function: atom("interpreted"),
        args: vec![],
    }));

    let script = make_script(instrs);
    let outcome = BootExecutor::new(&mut sched).run(&script);
    assert!(
        outcome.is_ok(),
        "int:start/0 + int:interpreted/0 are pure-Erlang dbg_iserver paths and \
         must complete without error (the debugger app loads on DREAM). \
         Got: {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// Probe 2: the blocker -- erts_debug:breakpoint/2 raises undef
// ---------------------------------------------------------------------------

/// `erts_debug:breakpoint({Mod,'_','_'}, true)` raises `error:undef` on DREAM.
///
/// This is the exact call `int:i/1` makes at `int.erl:891`
/// (`true = erts_debug:breakpoint({Mod,'_','_'}, true) > 0`). DREAM stubs the
/// BIF as `error:undef` (`erts_debug.rs::bif_erts_debug_breakpoint_2`), so the
/// `int:i/1` assertion crashes and the interpret path is blocked.
///
/// FAILING-FIRST CONTRACT: this probe asserts the *current* (blocked) state.
/// If a future lane implements an interpreter-level breakpoint reroute, the
/// BIF stops raising `undef` and this assertion flips -- the probe must then
/// be rewritten to drive the full `int:i`/`int:break`/session flow.
///
/// OTP: `lib/kernel/src/erts_debug.erl:50-66`,
/// `erts/emulator/beam/beam_debug.c::erts_debug_breakpoint_2`.
#[test]
fn erts_debug_breakpoint_is_the_int_blocker() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping erts_debug_breakpoint_is_the_int_blocker: mise OTP 29.0.1 not installed"
        );
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "expected ebin dirs under OTP lib");

    let mut sched = new_scheduler_with_otp(&ebins);
    let mut instrs = boot_kernel_instructions(&mut sched);
    // erts_debug:breakpoint({lists, '_', '_'}, true)
    //   -- the MFA-wildcard form int:i/1 uses (lists is guaranteed loaded).
    instrs.push(BootInstruction::Apply(ApplyEntry {
        module: atom("erts_debug"),
        function: atom("breakpoint"),
        args: vec![
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("lists")),
                EtfTerm::Atom(atom("_")),
                EtfTerm::Atom(atom("_")),
            ]),
            EtfTerm::Atom(atom("true")),
        ],
    }));

    let script = make_script(instrs);
    let outcome = BootExecutor::new(&mut sched).run(&script);

    match outcome {
        Err(BootExecError::ApplyFailed {
            module,
            function,
            reason,
            ..
        }) => {
            assert_eq!(module, "erts_debug");
            assert_eq!(function, "breakpoint");
            assert!(
                reason.contains("undef"),
                "expected erts_debug:breakpoint/2 to raise error:undef (the \
                 int:i/1 blocker); got reason: {reason}"
            );
        }
        other => panic!(
            "expected BootExecError::ApplyFailed with an `undef` reason from \
             erts_debug:breakpoint/2 -- this is the documented int:i/1 blocker. \
             Got: {other:?}\n\n\
             If breakpoint/2 now succeeds, a breakpoint-reroute mechanism has \
             landed: rewrite this probe to drive the full int:i/int:break flow."
        ),
    }
}
