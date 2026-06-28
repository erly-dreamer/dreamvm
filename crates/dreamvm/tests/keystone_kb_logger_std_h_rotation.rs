//! Keystone K-B logger_std_h size-rotation proof (plan T2 #12).
//!
//! ## What this pins
//!
//! The K-B Chain-A logger boot (`logger_sup` + `logger_olp` +
//! `logger_std_h` as real supervised kernel processes) is LANDED and proven
//! by `keystone_kb_logger_olp_lazy_timer.rs` for the *default* handler. This
//! probe closes the named residual: OTP's REAL `logger_std_h` running in its
//! `max_no_bytes` / `max_no_files` size-rotation mode end-to-end on DREAM.
//!
//! The rotation path exercises the raw `prim_file` surface OTP's handler needs
//! via the `delayed_write` raw-IO layer (`raw_file_io_delayed`):
//! `file:open(F,[raw,append,delayed_write])`, `file:write`, `prim_file:datasync`
//! (the delayed_write flush), `file:read_file_info(F,[raw])`, `file:rename`,
//! `file:delete` -- all driven by the supervised `logger_olp` handler process,
//! not a DREAM shim. On rotation, OTP renames `FileName` -> `FileName.0`,
//! `FileName.0` -> `FileName.1`, ... keeping at most `max_no_files` archives
//! (`logger_std_h.erl` `rotate_files/3`).
//!
//! Because the handler's flush path traps on the async `prim_file:datasync`
//! BIF, the probe runs inside a multi-thread tokio runtime and drives the
//! scheduler via `run_one` (the same harness the `file_io_server_probe` uses
//! for `prim_file:read`'s `trap_io`). A plain no-runtime `BootExecutor::run`
//! makes `datasync` raise `badarg` -- it is the async trap path, not the
//! rotation logic, that needs the runtime.
//!
//! The probe (spawned as its own process, driven to exit):
//!
//! 1. Adds a `logger_std_h` handler in file/rotation mode pointed at a temp
//!    file with a tiny `max_no_bytes` so a handful of events forces rotation.
//! 2. Emits enough notice events to cross the size cap several times.
//! 3. `logger_std_h:filesync/1` flushes the delayed_write buffer.
//! 4. Returns `ok`.
//!
//! The Rust side then asserts the rotated archive `FileName.0` exists and the
//! live file is capped at/under `max_no_bytes` -- proving OTP's real rotation
//! fired.
//!
//! ## Skipped (not failed) when the pinned toolchain is absent
//!
//! Needs both the `mise`-pinned OTP 29.0.1 install (kernel.app on the code
//! path) and `erlc` (to compile the probe). Without either, prints a skip
//! notice and returns clean.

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

const MAX_NO_BYTES: u64 = 64;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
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

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-kb-rot-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmp");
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
    assert!(status.success(), "erlc failed for {name}");
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "keystone_kb_logger_std_h_rotation_kernel_boot".into(),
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

/// The probe source, parameterised by the absolute log-file path. Spawned as
/// its own process and driven to exit. The `max_no_bytes` cap is tiny so a
/// handful of payload lines force several rotations.
fn probe_src(log_file: &Path) -> String {
    // Erlang string literal -> charlist. The temp path is ASCII (process id +
    // nanos), so a direct quote is safe; escape backslashes defensively.
    let path = log_file.to_string_lossy().replace('\\', "\\\\");
    format!(
        r#"-module(kb_rot_probe).
-export([run/0]).

run() ->
    File = "{path}",
    %% OTP's real logger_std_h in file/rotation mode. max_no_bytes is tiny so a
    %% handful of payload lines cross it repeatedly; max_no_files keeps 3
    %% archives. The handler runs as a supervised logger_olp process and the
    %% delayed_write raw-IO layer flushes via prim_file:datasync.
    ok = logger:add_handler(rot_h, logger_std_h,
           #{{config => #{{file => File,
                           max_no_bytes => {MAX_NO_BYTES},
                           max_no_files => 3}},
             level => all,
             formatter => {{logger_formatter,
                 #{{single_line => true, template => [msg, <<"\n">>]}}}}}}),
    %% Emit well past the cap. Each line is ~60 bytes -> many rotations.
    lists:foreach(
        fun(N) ->
            logger:notice("rotation probe payload line number ~p pad pad pad pad", [N])
        end, lists:seq(1, 40)),
    %% Flush the delayed_write buffer + any queued events into the handler.
    ok = logger_std_h:filesync(rot_h),
    ok.
"#
    )
}

/// K-B logger_std_h size-rotation proof. See module docs for the contract.
#[test]
fn keystone_kb_logger_std_h_rotation_smoke() {
    // Multi-thread runtime: logger_std_h's delayed_write flush traps on the
    // async `prim_file:datasync` BIF, which spawns a blocking task that must
    // complete on a worker thread while the test drives run_one on this thread.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio multi-thread runtime");
    rt.block_on(async { rotation_smoke_inner() });
}

fn rotation_smoke_inner() {
    let (Some(otp_root), Some(erlc)) = (mise_otp_root(), erlc_path()) else {
        eprintln!("skipping K-B logger_std_h rotation smoke: mise OTP 29.0.1 / erlc not installed");
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let work_dir = unique_tmpdir("work");
    let log_file = work_dir.join("rot.log");
    let probe_dir = work_dir.join("probe");
    std::fs::create_dir_all(&probe_dir).expect("mkdir probe");
    compile(&erlc, &probe_dir, "kb_rot_probe", &probe_src(&log_file));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(probe_dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the rotation smoke");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);

    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before the rotation probe");

    // Load + spawn the probe as its own process so run_one can resolve the
    // datasync trap between the emit loop and filesync.
    let beam_bytes =
        std::fs::read(probe_dir.join("kb_rot_probe.beam")).expect("read kb_rot_probe.beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse probe .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower kb_rot_probe module");
    sched.register_module(Arc::new(module.clone()));

    let run_atom = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_atom,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit(&mut sched, &entry);

    // Snapshot rotation state before cleanup so failures report it.
    let rotated = with_archive_suffix(&log_file, 0);
    let rotated_exists = rotated.exists();
    let live_size = std::fs::metadata(&log_file).map(|m| m.len()).ok();
    let work_listing = list_dir(&work_dir);
    let _ = std::fs::remove_dir_all(&work_dir);

    let value = result.unwrap_or_else(|e| {
        panic!(
            "rotation probe did not complete: {e}\n  rotated_exists={rotated_exists} \
             live_size={live_size:?}\n  dir: {work_listing:?}"
        )
    });
    assert!(
        matches!(value.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "rotation probe must return ok; got {value:?}"
    );

    // OTP's real logger_std_h rotation must have renamed the live file aside.
    assert!(
        rotated_exists,
        "logger_std_h size-rotation must produce the newest archive {}; \
         dir contained: {work_listing:?}",
        rotated.display()
    );
    // The live file is reset on rotation, so it must be at/under the cap.
    if let Some(size) = live_size {
        assert!(
            size <= MAX_NO_BYTES,
            "live log file must be capped at/under max_no_bytes ({MAX_NO_BYTES}); was {size}"
        );
    }
}

/// `FileName.N` archive path (OTP's `logger_std_h` rotation naming).
fn with_archive_suffix(log_file: &Path, n: u32) -> PathBuf {
    let mut name = log_file.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{n}"));
    log_file.with_file_name(name)
}

fn list_dir(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Drive the scheduler until `entry` exits. Returns the exit value on normal
/// exit or a description on failure.
///
/// `Drained` means no process is currently runnable -- which is the EXPECTED
/// transient state while the probe is parked on the async `prim_file:datasync`
/// trap (the delayed_write flush): the blocking `fdatasync` runs on a tokio
/// worker thread, and only when it completes does `run_one`'s
/// `resume_completed_traps` re-queue the parked process. A spin-without-sleep
/// drain counter would falsely declare deadlock before the worker thread
/// finishes, so this drives on a WALL-CLOCK deadline and naps briefly on each
/// drain (the scheduler's own `park_for_io(10)` idle-poll idiom).
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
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
                if Instant::now() >= deadline {
                    return Err("timed out (30s) with all processes parked: the probe \
                         never resumed from its datasync trap"
                        .into());
                }
                // Let the background fdatasync worker make progress; the next
                // run_one's resume_completed_traps re-queues the parked process.
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                if Instant::now() >= deadline {
                    return Err("timed out (30s): entry never exited".into());
                }
            }
        }
    }
}
