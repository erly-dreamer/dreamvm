//! BL-STDLIB-13 probe: `application:get_env/{2,3}` via real OTP AC + ac_tab.
//!
//! ## What this verifies
//!
//! With Chain A (real OTP `application_controller.beam` gen_server) and its
//! follow-on (daemon env-seed reorder) landed:
//!
//! 1. AC starts and creates `ac_tab` (a public named ETS `set`).
//! 2. Env tuples seeded via `Apply(ets:insert(ac_tab, {{env,App,Key},Val}))`
//!    after AC owns the table are observable via the real Erlang path:
//!    `application:get_env(App, Key)` -> `application_controller:get_env(App, Key)` ->
//!    `ets:lookup_element(ac_tab, {env,App,Key}, 2, NotFound)`.
//! 3. The absent-key sentinel path (`make_ref()` as `NotFound`) works correctly:
//!    `application:get_env(myapp, absent)` returns the atom `undefined`.
//! 4. The three-arg form with a caller-supplied default also works:
//!    `application:get_env(myapp, absent, fallback)` returns `fallback`.
//!
//! ## OTP source
//!
//! - `~/github/erlang/otp/lib/kernel/src/application.erl::get_env/2,3` (lines
//!   918-933): pure BEAM stubs that delegate to
//!   `application_controller:get_env/2,3`.
//! - `~/github/erlang/otp/lib/kernel/src/application_controller.erl::get_env/2,3`
//!   (lines 353-361): `ets:lookup_element(ac_tab, {env,App,Key}, 2, NotFound)`
//!   where `NotFound = make_ref()` for the two-arg form.
//!
//! ## Relation to Chain A work
//!
//! `phase3_otp_ac_kernelprocess_boot.rs` and `phase3_daemon_env_seed_after_ac.rs`
//! verify the AC starts and that env tuples are ETS-visible. This probe goes one
//! step further and calls the real `application:get_env/{2,3}` Erlang functions
//! through the interpreter on the booted scheduler, confirming the full call
//! chain -- including the `make_ref()` sentinel comparison -- works end-to-end.
//!
//! ## Probe module
//!
//! An Erlang probe is compiled at test time via the mise-pinned `erlc` so the
//! `.beam` bytes exercise the real OTP opcode surface (ADR 0008). If the
//! `mise` OTP 29.0.1 toolchain is not installed, the test prints a skip notice
//! and exits cleanly.
//!
//! ## Skipped when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP. CI provisions mise (per
//! `docs/process/bootstrap.md`); a developer without mise sees a skip notice.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Atom-lowering adapter for the scheduler's own atom table.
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

/// Spin the scheduler until the entry process exits or raises.
/// Returns the exit value or panics with the failure details.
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

/// BL-STDLIB-13: `application:get_env/{2,3}` reads env seeded into `ac_tab`
/// via the real OTP `application_controller.beam` gen_server path.
///
/// Contract:
/// - `application:get_env(myapp, mykey)`          -> `{ok, myval}`
/// - `application:get_env(myapp, absent)`         -> `undefined`
/// - `application:get_env(myapp, absent, backup)` -> `backup`
/// - `application:get_env(myapp, mykey, backup)`  -> `myval`
///
/// OTP source:
/// - `application.erl::get_env/2` (line 919): `application_controller:get_env(App, Key)`.
/// - `application.erl::get_env/3` (line 933): `application_controller:get_env(App, Key, Default)`.
/// - `application_controller.erl::get_env/2` (line 355):
///   `ets:lookup_element(ac_tab, {env,App,Key}, 2, make_ref())`.
/// - `application_controller.erl::get_env/3` (line 360-361):
///   `ets:lookup_element(ac_tab, {env,App,Key}, 2, Default)`.
#[test]
fn application_get_env_via_real_ac() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "SKIP bl_stdlib13_application_get_env: mise OTP 29.0.1 not installed; \
             run `mise install` to provision the pinned OTP toolchain"
        );
        return;
    };

    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!(
            "SKIP bl_stdlib13_application_get_env: erlc not found at {}",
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

    // Step 1: build and boot a scheduler with the real OTP AC.
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // Env tuple for seeding: {{env, myapp, mykey}, myval}.
    // Shape mirrors the objects `application_controller:set_env_l/2` inserts
    // (OTP `application_controller.erl:927`):
    //   `ets:insert(ac_tab, {{env, AppName, Key}, Val})`.
    let env_object = EtfTerm::Tuple(vec![
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("env")),
            EtfTerm::Atom(atom("myapp")),
            EtfTerm::Atom(atom("mykey")),
        ]),
        EtfTerm::Atom(atom("myval")),
    ]);

    let boot_script = BootScript {
        name: "bl_stdlib13_get_env_probe".into(),
        version: "1.0".into(),
        instructions: vec![
            // AC start: creates ac_tab via `ets:new(ac_tab, [set,public,named_table,...])`
            // in `application_controller:init/2` (OTP line 544).
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            // Env seed: insert after AC owns ac_tab (Chain A follow-on ordering).
            // `ac_tab` is public so any caller can insert (OTP line 927).
            BootInstruction::Apply(ApplyEntry {
                module: atom("ets"),
                function: atom("insert"),
                args: vec![EtfTerm::Atom(atom("ac_tab")), env_object],
            }),
        ],
    };

    let boot_result = BootExecutor::new(&mut sched).run(&boot_script);
    if let Err(e) = boot_result {
        panic!("bl_stdlib13_application_get_env: boot failed:\n  {e}");
    }

    // Step 2: compile the probe Erlang module at test time.
    //
    // The probe exercises all four contract variants:
    //   - get_env/2 present -> {ok, Val}
    //   - get_env/2 absent  -> undefined
    //   - get_env/3 absent  -> Default
    //   - get_env/3 present -> Val (not Default)
    //
    // Returns `pass` on success; crashes with a `badmatch` on the first
    // mismatch (the test catches that as an exception from the entry process).
    let probe_src = "-module(application_get_env_probe).\n\
                     -export([run/0]).\n\
                     run() ->\n\
                         %% get_env/2: present key -> {ok, Val}\n\
                         %% OTP application.erl:919 -> application_controller.erl:355\n\
                         {ok, myval} = application:get_env(myapp, mykey),\n\
                         %% get_env/2: absent key -> undefined\n\
                         %% OTP application_controller.erl:355: NotFound = make_ref();\n\
                         %% ets:lookup_element returns NotFound; the case returns `undefined`.\n\
                         undefined = application:get_env(myapp, absent),\n\
                         %% get_env/3: absent key -> Default\n\
                         %% OTP application_controller.erl:361:\n\
                         %% ets:lookup_element(ac_tab, {env,App,Key}, 2, Default).\n\
                         backup = application:get_env(myapp, absent, backup),\n\
                         %% get_env/3: present key -> Val (Default is ignored)\n\
                         myval = application:get_env(myapp, mykey, backup),\n\
                         pass.\n";

    let dir = unique_tmpdir("bl-stdlib13");
    compile_erl(&erlc, &dir, "application_get_env_probe", probe_src);

    // Step 3: load the probe module on the same scheduler (AC is already running).
    sched.code_path_mut().add_pathz(dir.clone());

    let beam_bytes =
        std::fs::read(dir.join("application_get_env_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse probe .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower probe .beam");
    sched.register_module(Arc::new(module.clone()));

    // Step 4: spawn probe:run/0 and drive the scheduler to completion.
    let run_fn = sched.atom_table().intern("run").expect("intern atom `run`");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // 500_000 slots: AC is already running so the probe only needs to drive
    // `application:get_env/{2,3}` through autoloaded application.beam ->
    // application_controller.beam -> ets:lookup_element -- well within budget.
    let result = drive_entry(&mut sched, &entry, 500_000);

    // Assertion: the probe must return the atom `pass`.
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {
            // All four contract variants passed.
        }
        other => panic!(
            "application_get_env_probe:run/0 expected atom `pass`; got: {other:?}\n\
             \n\
             Failing means one of the four get_env contract variants did not hold:\n\
             - {{ok, myval}} = application:get_env(myapp, mykey)\n\
             - undefined = application:get_env(myapp, absent)\n\
             - backup = application:get_env(myapp, absent, backup)\n\
             - myval = application:get_env(myapp, mykey, backup)\n\
             \n\
             See OTP application.erl:919 + application_controller.erl:355-361 for the\n\
             expected behaviour."
        ),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
