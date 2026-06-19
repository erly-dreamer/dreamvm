//! `int`/`debugger` interpret-path probe -- the `erts_debug:breakpoint/2`
//! reroute, end to end.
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
//! ## What DREAM now supplies
//!
//! DREAM implements the reroute at the interpreter's call-dispatch
//! choke-point (`dreamvm_interp::Interp::dispatch_resolved_mfa`):
//!
//! - `erts_debug:breakpoint({Mod,'_','_'}, true)` is an intercept that
//!   populates a module-keyed reroute registry
//!   (`dreamvm_bif_erlang::breakpoint`) and returns the count of matched
//!   functions (`> 0`, the assertion `int:i/1` makes at `int.erl:891`).
//! - Every subsequent call into an interpreted module is rerouted to
//!   `error_handler:breakpoint(Mod, Func, Args)` -> the pure-Erlang
//!   meta-interpreter, which DREAM runs natively. The reroute is gated on a
//!   single relaxed atomic load, so it is free when no module is interpreted.
//!
//! With the reroute in place, `int:i(Mod)` returns `{module, Mod}` and a call
//! into the interpreted module produces the correct value via `dbg_ieval`.
//!
//! ## OTP citation
//!
//! - `lib/debugger/src/int.erl`:
//!     - `i/1` -> `i2/3` -> `int_mod/2` -> `load/2`
//!     - `load/2:891` -- `true = erts_debug:breakpoint({Mod,'_','_'},true) > 0`
//!     - `eval/3` -- `dbg_debugged:eval(Mod, Func, Args)`
//! - `lib/debugger/src/dbg_debugged.erl` -- `dbg_ieval:eval(Mod,Func,Args)`,
//!   "Called via the error handler."
//! - `lib/kernel/src/error_handler.erl:133` -- `breakpoint(M,F,A) ->
//!   (int()):eval(M,F,A)`.
//! - `lib/kernel/src/erts_debug.erl:50` -- "Reroutes calls to the given MFA to
//!   error_handler:breakpoint/3".
//!
//! ## Skipped (not failed) when `mise` OTP 29.0.1 is not installed
//!
//! Mirrors `dbg_tracer_probe.rs`: without the pinned OTP install we print a
//! skip notice and exit clean.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers (shared pattern with dbg_tracer_probe / dialyzer probe)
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

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

/// Compile `name.erl` with the given extra erlc flags into `dir`, leaving both
/// the `.erl` source and the `.beam` in `dir` (so `int:find_src/2` resolves
/// the sibling source).
fn compile_with(erlc: &Path, dir: &Path, name: &str, src: &str, extra: &[&str]) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let mut cmd = Command::new(erlc);
    cmd.arg("-o").arg(dir);
    for f in extra {
        cmd.arg(f);
    }
    cmd.arg(&erl);
    let status = cmd.status().expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_script(name: &str, instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: name.into(),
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
// Probe 1: the `int` module loads + starts (the debugger app is present)
// ---------------------------------------------------------------------------

/// `int` loads + starts on DREAM -- proving the debugger app is loadable.
///
/// `int:interpreted/0` returns the list of currently-interpreted modules
/// (empty after a fresh `int:start/0`); it is a pure-Erlang `dbg_iserver`
/// query.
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
    instrs.push(BootInstruction::Apply(ApplyEntry {
        module: atom("int"),
        function: atom("start"),
        args: vec![],
    }));
    instrs.push(BootInstruction::Apply(ApplyEntry {
        module: atom("int"),
        function: atom("interpreted"),
        args: vec![],
    }));

    let script = make_script("int_probe_loads", instrs);
    let outcome = BootExecutor::new(&mut sched).run(&script);
    assert!(
        outcome.is_ok(),
        "int:start/0 + int:interpreted/0 are pure-Erlang dbg_iserver paths and \
         must complete without error (the debugger app loads on DREAM). \
         Got: {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// Probe 2: erts_debug:breakpoint/2 returns the match count (> 0)
// ---------------------------------------------------------------------------

/// `erts_debug:breakpoint({Mod,'_','_'}, true)` returns a positive count.
///
/// This is the exact call `int:i/1` makes at `int.erl:891`
/// (`true = erts_debug:breakpoint({Mod,'_','_'}, true) > 0`). The reroute
/// intercept counts the loaded module's functions (including the
/// auto-generated `module_info/{0,1}`) and returns that count -- no longer the
/// `error:undef` stub. The harness asserts `> 0` with an Erlang guard so a
/// zero / non-integer return crashes the boot.
///
/// `lists` is guaranteed loaded by the kernel boot, so its whole-module
/// wildcard always matches a large number of functions.
#[test]
fn erts_debug_breakpoint_returns_positive_count() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping erts_debug_breakpoint_returns_positive_count: mise OTP not installed");
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "expected ebin dirs under OTP lib");
    let dir = unique_tmpdir("int-bp-count");

    // Harness: assert the count is a positive integer, then clear it again.
    const HARNESS: &str = r#"
-module(int_bp_count_harness).
-export([run/0]).
run() ->
    N = erts_debug:breakpoint({lists, '_', '_'}, true),
    true = is_integer(N),
    true = N > 0,
    %% Clearing returns the same (matched) count and leaves the module native.
    M = erts_debug:breakpoint({lists, '_', '_'}, false),
    true = is_integer(M),
    true = M > 0,
    ok.
"#;
    compile_with(
        &erlc_path(&otp_root),
        &dir,
        "int_bp_count_harness",
        HARNESS,
        &[],
    );

    let mut sched = new_scheduler_with_otp(&ebins);
    sched.code_path_mut().add_pathz(dir.clone());
    let mut instrs = boot_kernel_instructions(&mut sched);
    instrs.push(BootInstruction::Apply(ApplyEntry {
        module: atom("int_bp_count_harness"),
        function: atom("run"),
        args: vec![],
    }));

    let script = make_script("int_probe_bp_count", instrs);
    let outcome = BootExecutor::new(&mut sched).run(&script);
    assert!(
        outcome.is_ok(),
        "erts_debug:breakpoint({{lists,'_','_'}}, true|false) must return a \
         positive integer match count (the int:i/1 line-891 assertion). \
         A crash here means the count was 0, non-integer, or the call still \
         raised undef. Got: {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// Probe 3: full int:i(Mod) -> interpreted call -> correct value via dbg_ieval
// ---------------------------------------------------------------------------

/// `int:i(Mod)` interprets a real module and a call into it evaluates
/// correctly through the pure-Erlang meta-interpreter (`dbg_ieval`).
///
/// The harness compiles a subject module `int_subject` with `+debug_info`
/// (and leaves its `.erl` beside the `.beam` so `int:find_src/2` resolves the
/// source), then:
///
/// 1. `int:start()` -- start `dbg_iserver`.
/// 2. `{module, int_subject} = int:i(int_subject)` -- interpret it. This is the
///    flow that fired `erts_debug:breakpoint({Mod,'_','_'}, true) > 0` at
///    `int.erl:891`; it now succeeds.
/// 3. `[int_subject] = int:interpreted()` -- the module is registered.
/// 4. `21 = int_subject:f(10)` -- the call reroutes to
///    `error_handler:breakpoint/3` -> `dbg_ieval`, which evaluates
///    `f(10) = g(10) + 1 = (10*2) + 1 = 21` from abstract code. The `21 =`
///    match crashes the boot on any wrong value.
/// 5. `int:n(int_subject)` -- stop interpreting; `int_subject:f(10)` is `21`
///    again natively. (Same value; the point is the reroute is cleared and
///    the native path still works.)
///
/// Any mismatch makes the harness crash, which surfaces as a non-`Ok` boot.
#[test]
fn int_i_interprets_module_and_call_evaluates_via_dbg_ieval() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping int_i_interprets_module_and_call_evaluates_via_dbg_ieval: \
             mise OTP 29.0.1 not installed"
        );
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "expected ebin dirs under OTP lib");
    let dir = unique_tmpdir("int-interpret");

    // Subject: a trivial module whose external call (f/1) calls a local (g/1),
    // so the meta-interpreter must evaluate both the rerouted entry and the
    // in-module call from abstract code.
    const SUBJECT: &str = r#"
-module(int_subject).
-export([f/1]).
f(X) -> g(X) + 1.
g(X) -> X * 2.
"#;
    compile_with(
        &erlc_path(&otp_root),
        &dir,
        "int_subject",
        SUBJECT,
        &["+debug_info"],
    );

    // Harness drives the whole int:i / interpret / call / stop flow and pins
    // every observable with an Erlang match (crash-on-mismatch).
    const HARNESS: &str = r#"
-module(int_interpret_harness).
-export([run/0]).
run() ->
    21 = int_subject:f(10),                 %% native baseline
    int:start(),
    {module, int_subject} = int:i(int_subject),
    true = lists:member(int_subject, int:interpreted()),
    21 = int_subject:f(10),                 %% via error_handler:breakpoint/3 -> dbg_ieval
    int:n(int_subject),
    false = lists:member(int_subject, int:interpreted()),
    21 = int_subject:f(10),                 %% native again
    ok.
"#;
    compile_with(
        &erlc_path(&otp_root),
        &dir,
        "int_interpret_harness",
        HARNESS,
        &[],
    );

    let mut sched = new_scheduler_with_otp(&ebins);
    sched.code_path_mut().add_pathz(dir.clone());
    let mut instrs = boot_kernel_instructions(&mut sched);
    instrs.push(BootInstruction::Apply(ApplyEntry {
        module: atom("int_interpret_harness"),
        function: atom("run"),
        args: vec![],
    }));

    let script = make_script("int_probe_interpret", instrs);
    let outcome = BootExecutor::new(&mut sched).run(&script);
    assert!(
        outcome.is_ok(),
        "int:i(int_subject) must interpret the module and int_subject:f(10) \
         must evaluate to 21 through error_handler:breakpoint/3 -> dbg_ieval. \
         A crash here means the reroute did not fire, the meta-interpreter \
         produced the wrong value, or int:i raised. Got: {outcome:?}"
    );
}
