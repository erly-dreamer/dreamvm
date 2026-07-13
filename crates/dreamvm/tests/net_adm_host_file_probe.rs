//! Probe: `net_adm:host_file/0` returns the host list from `~/.hosts.erlang`.
//!
//! ## What this proves (green-state contract)
//!
//! `net_adm:host_file/0` is pure OTP Erlang (no DREAM-native BIF). It calls
//! `init:get_argument(home)` to locate `$HOME`, then delegates to
//! `file:path_consult([".", Home, code:root_dir()], ".hosts.erlang")`.
//!
//! OTP source: `lib/kernel/src/net_adm.erl::host_file/0` (OTP 29.0.1):
//!
//! ```erlang
//! host_file() ->
//!     Home = case init:get_argument(home) of
//!                {ok, [[H]]} -> [H];
//!                _ -> []
//!            end,
//!     case file:path_consult(["."] ++ Home ++ [code:root_dir()], ".hosts.erlang") of
//!         {ok, Hosts, _} -> Hosts;
//!         Error -> Error
//!     end.
//! ```
//!
//! ## The path under test (Chain-A: `file_server_2` + the `file_io_server` device)
//!
//! `file:path_consult/2` (`lib/kernel/src/file.erl:2314`) calls
//! `file:path_open/3` -> `gen_server:call(file_server_2, {open, ...})`, which
//! returns a `file_io_server` **device pid**; `consult_stream/3` then reads it
//! with `io:read(Fd, '')` (an `{get_until, ...}` io_request). The whole chain
//! needs `file_server_2` *and* its `{open, ...}` streaming device live in the
//! scheduler -- which is what the kernel boot brings up (OTP's own
//! `file_server` + `file_io_server`, the get_until-capable device that the
//! Chain-A `file_server_2` boot path enables).
//!
//! This probe boots the kernel (so `file_server_2` is registered by
//! `kernel_sup` and serves `{open, ...}` -> a device pid), wires `-home` so
//! `init:get_argument(home)` finds `.hosts.erlang`, and asserts the parsed host
//! list -- the same end-to-end path a real `dreamvm` daemon takes.
//!
//! Previously `#[ignore]`d as "blocked on file_server_2": the kernel boot path
//! that registers `file_server_2` + serves the `{open, ...}` device is now in
//! place (the same boot `file_io_server_probe` exercises), so the probe runs.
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
use dreamvm_sched::{
    BootExecutor, EntryPoint, InitArgs, RunResult, Scheduler, SpawnOpts,
    kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (same shape as file_io_server_probe.rs)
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
        name: "net_adm_host_file_probe_kernel_boot".into(),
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

/// Drive the scheduler until `entry` exits or raises. Generous slot budget for
/// the full file_server_2 + file_io_server + erl_scan/erl_parse round-trip; a
/// transient `Drained` is tolerated (processes parked in receive-wait) until a
/// long consecutive run signals a true deadlock.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..500_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return Ok(value),
            RunResult::Exception(pid, exc) if &pid == entry => return Err(format!("{exc:?}")),
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 10 {
                    return Err("scheduler drained repeatedly: probe not done (deadlock)".into());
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

/// `net_adm:host_file/0` returns the host list from `~/.hosts.erlang`.
///
/// Boots the kernel so `file_server_2` + the `file_io_server` `{open, ...}`
/// device serve `file:path_consult/2`, wires `-home` to the scratch dir, and
/// asserts the parsed host atoms.
///
/// OTP source: `lib/kernel/src/net_adm.erl::host_file/0` (OTP 29.0.1);
/// `lib/kernel/src/file.erl:2314::path_consult/2` -> `file_server_2`.
#[test]
fn net_adm_host_file_returns_host_list() {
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

    // Scratch dir: holds the compiled probe module + the fake .hosts.erlang.
    let dir = unique_tmpdir("net-adm-host-file");

    // Write a .hosts.erlang that net_adm:host_file/0 should parse.
    // OTP format: one quoted atom per line, dot-terminated.
    let hosts_file = dir.join(".hosts.erlang");
    std::fs::write(
        &hosts_file,
        "'probe-host1.example.com'.\n'probe-host2.example.com'.\n",
    )
    .expect("write .hosts.erlang");

    // Probe module: calls net_adm:host_file/0 (pure Erlang; autoloads
    // net_adm.beam from the OTP code path).
    compile(
        &erlc,
        &dir,
        "net_adm_host_file_probe",
        "-module(net_adm_host_file_probe).\n\
         -export([run/0]).\n\
         run() -> net_adm:host_file().\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    // Wire `-home <dir>` so net_adm:host_file/0 finds .hosts.erlang via $HOME.
    let mut init_args = InitArgs::new();
    init_args.flags.insert(
        "home".to_owned(),
        vec![vec![dir.to_string_lossy().into_owned()]],
    );
    sched.set_init_args(init_args);

    // Boot the kernel so file_server_2 (and its {open, ...} streaming device)
    // is registered and serving before path_consult/2 runs.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before net_adm:host_file probe");

    // Load + spawn the probe module.
    let bytes = std::fs::read(dir.join("net_adm_host_file_probe.beam"))
        .expect("read net_adm_host_file_probe.beam");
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

    let result = drive_to_exit(&mut sched, &entry).expect("probe process must exit normally");

    // Green-state contract: a proper list of host atoms.
    fn is_atom_list(term: &Term, expected: &[&str]) -> bool {
        let mut cur = term.clone();
        let mut idx = 0;
        loop {
            match cur.view() {
                ReprView::Nil => return idx == expected.len(),
                ReprView::Cons(head, tail) => match head.view() {
                    ReprView::Atom(a) if idx < expected.len() => {
                        if a.atom().as_str() != expected[idx] {
                            return false;
                        }
                        idx += 1;
                        cur = tail.clone();
                    }
                    _ => return false,
                },
                _ => return false,
            }
        }
    }

    assert!(
        is_atom_list(
            &result,
            &["probe-host1.example.com", "probe-host2.example.com"]
        ),
        "net_adm:host_file/0 must return the host atoms from .hosts.erlang; got {result:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
