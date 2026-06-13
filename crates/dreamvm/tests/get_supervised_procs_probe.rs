//! Probe: `release_handler_1:get_supervised_procs/0` enumerates `file_server_2`
//! as a supervised child of `kernel_sup` after a real kernel boot.
//!
//! ## What this proves (the Chain-A P0 gate -- the release_handler R-series unblock)
//!
//! `file_io_server_probe` / `phase3_otp_ac_kernelprocess_boot` already prove
//! `file_server_2` is *registered* after the kernel boots through `kernel_sup`.
//! Name registration alone is NOT the gate the release machinery needs. The
//! load-bearing gate (`docs/design/release-handling-and-dist-applications.md`
//! P0, `release_handler_1.erl:583`) is that the SUPERVISION TREE is OTP-shaped:
//! `release_handler_1:get_supervised_procs/0` must be able to *walk* it and
//! enumerate `file_server_2`.
//!
//! `get_supervised_procs/0` (the "magic function") exercises the entire P0
//! chain end-to-end on DREAM's interpreter:
//!
//! ```erlang
//! get_supervised_procs() ->
//!     lists:foldl(
//!       fun(App, Procs) ->
//!           get_master_procs(App, Procs, application_controller:get_master(App))
//!       end, [], get_application_names()).
//!
//! get_application_names() ->
//!     [App || {App, _, _} <- application:which_applications()].
//!
//! get_master_procs(App, Procs, Pid) when is_pid(Pid) ->
//!     {Root, _AppMod} = application_master:get_child(Pid),   %% the master MUST exist
//!     get_supervised_procs(App, Root, Procs, get_supervisor_module(Root)).
//! ```
//!
//! So a non-empty result that contains `file_server_2` proves, in one call:
//!
//! 1. `application:which_applications/0` returns the running apps (kernel),
//! 2. `application_controller:get_master(kernel)` returns a REAL master pid
//!    (not the silent-`[]` failure mode the P0 doc names as the highest risk),
//! 3. `application_master:get_child(Master)` returns the kernel top supervisor,
//! 4. `sys:get_status` + `supervisor:which_children` walk the tree, and
//! 5. `file_server_2` -- a `kernel_sup` child -- is in the enumerated set.
//!
//! This is the empirical discharge of the "silent-no-op `get_supervised_procs/0`
//! trap (highest)" risk in the release-handling design: if AC proper boot were
//! incomplete, this returns `[]` and every relup `suspend`/`code_change`
//! instruction would silently no-op. A real `file_server_2` entry is the proof
//! the trap is closed.
//!
//! OTP source (pinned 29.0.1):
//! - `lib/sasl/src/release_handler_1.erl:583` -- `get_supervised_procs/0`
//!   (exported "because used in a test case", `:28`).
//! - `lib/kernel/src/kernel.erl:117` -- the `file_server_2` `kernel_sup` child.
//! - `lib/kernel/src/application_master.erl` -- `get_child/1`.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1. CI provisions mise; locally a
//! developer without `mise` sees a "skip" line and the test exits clean.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (same shape as net_adm_host_file_probe.rs / file_io_server_probe.rs)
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

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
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

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "get_supervised_procs_probe_kernel_boot".into(),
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
    }
}

/// Drive the scheduler until `entry` exits. Generous slot budget for the full
/// supervision-tree walk (every `which_children` is a `gen_server:call` into a
/// supervisor process + `sys:get_status` round-trips). A transient `Drained`
/// (all processes parked in receive-wait) is tolerated until a long consecutive
/// run signals a true deadlock.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..500_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 10 {
                    return Err(
                        "scheduler drained repeatedly: get_supervised_procs probe not done \
                         (true deadlock: a supervisor never answered which_children)"
                            .into(),
                    );
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 500000 slots".into())
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `release_handler_1:get_supervised_procs/0` enumerates `file_server_2`.
///
/// Boots the kernel through `kernel_sup`, then runs OTP's own
/// `release_handler_1:get_supervised_procs/0` on DREAM's interpreter and asserts
/// `file_server_2` appears in the enumerated supervised-process set -- the
/// release_handler R-series P0 gate.
#[test]
fn get_supervised_procs_enumerates_file_server_2() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

    let dir = unique_tmpdir("get-supervised-procs");

    // Probe module: runs OTP's `release_handler_1:get_supervised_procs/0` (pure
    // Erlang; autoloads release_handler_1.beam + sasl deps from the OTP code
    // path) and projects each `{SupPid, ChildName, ChildPid, Mods}` tuple to its
    // ChildName, so the assertion is over plain atoms (pids are unstable across
    // runs). The whole supervision-tree walk happens inside this one call.
    compile(
        &erlc,
        &dir,
        "get_supervised_procs_probe",
        "-module(get_supervised_procs_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             Procs = release_handler_1:get_supervised_procs(),\n\
             [Name || {_Sup, Name, _Pid, _Mods} <- Procs].\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    // Boot the kernel so the supervision tree (kernel_sup + its children + the
    // kernel application_master) is live before the walk runs.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before get_supervised_procs probe");

    // Pre-condition (the registration gate phase3 already proves): file_server_2
    // is registered. The walk below is the *supervision-tree* gate on top of it.
    use dreamvm_process::RegName;
    let fs2_name = sched.atom_table().intern("file_server_2").expect("atom");
    assert!(
        matches!(
            sched.process_table().whereis_name(&fs2_name),
            Some(RegName::Pid(_))
        ),
        "file_server_2 must be registered after kernel boot (the registration \
         gate) before the supervision-tree walk is meaningful"
    );

    // Load + spawn the probe.
    let bytes = std::fs::read(dir.join("get_supervised_procs_probe.beam"))
        .expect("read get_supervised_procs_probe.beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower module");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit(&mut sched, &entry)
        .expect("get_supervised_procs probe must complete successfully");

    // Collect the ChildName atoms from the returned list.
    let mut names: Vec<String> = Vec::new();
    let mut cur = result.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                if let ReprView::Atom(a) = head.view() {
                    names.push(a.atom().as_str().to_owned());
                }
                cur = tail.clone();
            }
            other => panic!("get_supervised_procs must return a proper list; got {other:?}"),
        }
    }

    // The highest-risk failure mode (`docs/design/release-handling-and-dist-
    // applications.md` §5.1): an incomplete AC boot makes get_supervised_procs
    // return `[]` and every relup suspend/code_change silently no-ops.
    assert!(
        !names.is_empty(),
        "get_supervised_procs/0 returned an EMPTY set -- the silent-no-op P0 trap. \
         The kernel application_master / supervision tree did not yield any \
         supervised procs. Got: {result:?}"
    );

    // The P0 gate proper: file_server_2 -- a kernel_sup child -- is enumerated.
    assert!(
        names.iter().any(|n| n == "file_server_2"),
        "get_supervised_procs/0 must enumerate file_server_2 as a supervised \
         child of kernel_sup (release_handler R-series P0 gate). Enumerated \
         children: {names:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
