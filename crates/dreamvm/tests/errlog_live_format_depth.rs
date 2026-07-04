//! Live-depth probe: `error_logger:get_format_depth/0` + `limit_term/1` reflect
//! a *post-boot* `application:set_env(kernel, error_logger_format_depth, N)`.
//!
//! ## The residual this closes
//!
//! DREAM serves `error_logger:get_format_depth/0` and `error_logger:limit_term/1`
//! as native BIFs in `dreamvm-logging` (they must run even when
//! `error_logger.beam` is not loaded -- `proc_lib:crash_report` calls them from
//! contexts with a minimal code path). The `BifFn` calling convention carries
//! no ETS handle, so the reader consults a process-global singleton that used to
//! be frozen at its boot-seeded value. OTP instead reads the env *live* on every
//! crash report:
//!
//! ```erlang
//! get_format_depth() ->
//!     case application:get_env(kernel, error_logger_format_depth, unlimited) of
//!         Depth when is_integer(Depth) -> max(10, Depth);
//!         unlimited -> unlimited
//!     end.
//! ```
//! (`~/github/erlang/otp/lib/kernel/src/error_logger.erl:986`), and `limit_term/1`
//! calls it inline (`error_logger.erl:964`). So a `set_env` *after* boot takes
//! effect on the next report. Before the fix, DREAM's singleton stayed at the
//! boot default and the report was truncated at the wrong (stale) depth.
//!
//! ## The fix under test
//!
//! `dreamvm-interp` mirrors the live `ac_tab` value into the `dreamvm-logging`
//! singleton just before either reader dispatches (the interp CAN reach
//! `ac_tab`; the logging crate cannot). This probe drives the real path
//! end-to-end: boot the real OTP `application_controller.beam` (owns `ac_tab`),
//! then from BEAM code call `application:set_env/3` at runtime and observe the
//! new depth through `error_logger:get_format_depth/0` and the truncation of
//! `error_logger:limit_term/1`.
//!
//! ## OTP 29 oracle (`mise exec -- erl`)
//!
//! ```text
//! before (no set_env)               -> unlimited
//! after set_env(.., 15)             -> 15
//! after set_env(.., 5)              -> 10          %% max(10, 5)
//! limit_term(<16-deep tuple>) @ 15  -> {a,{b,{c,{d,{e,{f,{g,{'...'}}}}}}}}
//! ```
//!
//! Baked into the probe's pattern matches below; each assertion fails as a
//! `badmatch` that surfaces here as a probe exception.
//!
//! ## Skipped when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP; without it the test prints a skip
//! notice and exits cleanly (same posture as `bl_stdlib13_application_get_env`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (mirrors bl_stdlib13_application_get_env.rs)
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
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

fn compile_erl(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation failed for {name}");
}

fn drive_entry(sched: &mut Scheduler, entry: &erly_symbols::Pid, max_slots: usize) -> Term {
    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return value,
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!("probe process raised an exception: {exc:?}")
            }
            RunResult::Drained => {
                panic!("scheduler drained without probe process exiting")
            }
            _ => {}
        }
    }
    panic!("probe process did not reach a terminal state in {max_slots} slots")
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// A post-boot `application:set_env(kernel, error_logger_format_depth, N)` is
/// reflected by `error_logger:get_format_depth/0` and `error_logger:limit_term/1`
/// -- the live read the residual was missing.
#[test]
fn error_logger_format_depth_reflects_post_boot_set_env() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "SKIP errlog_live_format_depth: mise OTP 29.0.1 not installed; \
             run `mise install` to provision the pinned OTP toolchain"
        );
        return;
    };

    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!(
            "SKIP errlog_live_format_depth: erlc not found at {}",
            erlc.display()
        );
        return;
    }

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    // Step 1: boot a scheduler with the real OTP AC (creates + owns `ac_tab`).
    // Crucially we do NOT seed `error_logger_format_depth`: the boot default is
    // `unlimited`, and the probe sets it at runtime.
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let boot_script = BootScript {
        name: "errlog_live_format_depth_probe".into(),
        version: "1.0".into(),
        instructions: vec![
            // AC start: `application_controller:init/2` does
            // `ets:new(ac_tab, [set,public,named_table,...])` (OTP line 544).
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
        ],
    };

    if let Err(e) = BootExecutor::new(&mut sched).run(&boot_script) {
        panic!("errlog_live_format_depth: boot failed:\n  {e}");
    }

    // Step 2: compile the probe. Each pattern match is an OTP-29 oracle value
    // (see the module doc); a mismatch crashes the probe with `badmatch`, which
    // `drive_entry` reports as an exception.
    let probe_src = "-module(errlog_depth_probe).\n\
                     -export([run/0]).\n\
                     run() ->\n\
                         %% Boot default: no error_logger_format_depth set.\n\
                         %% OTP error_logger.erl:986 -> application:get_env(.., unlimited).\n\
                         unlimited = error_logger:get_format_depth(),\n\
                         %% Post-boot runtime set_env; get_format_depth reads it LIVE.\n\
                         ok = application:set_env(kernel, error_logger_format_depth, 15),\n\
                         15 = error_logger:get_format_depth(),\n\
                         %% OTP clamp: max(10, 5) = 10 (error_logger.erl:989).\n\
                         ok = application:set_env(kernel, error_logger_format_depth, 5),\n\
                         10 = error_logger:get_format_depth(),\n\
                         %% limit_term truncates a 16-deep tuple at the live depth 15.\n\
                         ok = application:set_env(kernel, error_logger_format_depth, 15),\n\
                         Deep = {a,{b,{c,{d,{e,{f,{g,{h,{i,{j,{k,{l,{m,{n,{o,{p,deep}}}}}}}}}}}}}}}},\n\
                         {a,{b,{c,{d,{e,{f,{g,{'...'}}}}}}}} = error_logger:limit_term(Deep),\n\
                         pass.\n";

    let dir = unique_tmpdir("errlog-live-depth");
    compile_erl(&erlc, &dir, "errlog_depth_probe", probe_src);

    // Step 3: load the probe on the same scheduler (AC already running).
    sched.code_path_mut().add_pathz(dir.clone());

    let beam_bytes = std::fs::read(dir.join("errlog_depth_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse probe .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower probe .beam");
    sched.register_module(Arc::new(module.clone()));

    // Step 4: spawn errlog_depth_probe:run/0 and drive to completion. The probe
    // does two `application:set_env/3` gen_server:calls into the running AC plus
    // three depth reads; 2_000_000 slots is ample headroom.
    let run_fn = sched.atom_table().intern("run").expect("intern atom `run`");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_entry(&mut sched, &entry, 2_000_000);

    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {
            // All live-depth oracle assertions held.
        }
        other => panic!(
            "errlog_depth_probe:run/0 expected atom `pass`; got: {other:?}\n\
             \n\
             A failing match means the post-boot set_env was NOT reflected live:\n\
             - unlimited = error_logger:get_format_depth()            (boot default)\n\
             - 15 = error_logger:get_format_depth()  after set_env 15 (live read)\n\
             - 10 = error_logger:get_format_depth()  after set_env 5  (max(10,5) clamp)\n\
             - {{a,{{b,...{{g,{{'...'}}}}...}}}} = error_logger:limit_term(Deep) @ 15\n\
             \n\
             OTP source: error_logger.erl:964,986. Oracle: `mise exec -- erl`."
        ),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
