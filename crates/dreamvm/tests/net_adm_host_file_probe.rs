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
//! DREAM covers:
//!
//! - `init:get_argument(home)` -- handled by the `init:*` intercept in
//!   `dreamvm-interp`. Returns `error` when no `-home` flag is supplied and
//!   when `home` is not a synthesised built-in (it is not, by design: OTP's
//!   init populates `-home` from the OS environment at emulator boot; DREAM
//!   leaves this to the daemon / test caller via `InitArgs`).
//! - `code:root_dir/0` -- covered by the `dispatch_code_bif` intercept.
//! - `file:path_consult/2` -- **blocked** (see gap below).
//!
//! ## Gap: `file:path_consult/2` needs `file_server_2`
//!
//! `file:path_consult/2` is pure OTP Erlang (`lib/kernel/src/file.erl:2314`).
//! It calls `file:path_open/3`, which calls `gen_server:call(file_server_2,
//! {open, ...})`. The `file_server_2` process is started by `kernel`'s
//! supervision tree -- it is NOT part of Chain A (AC proper boot) but is part
//! of the broader kernel startup that Chain A enables.
//!
//! The `dispatch_file_bif` intercept in `dreamvm-interp` explicitly handles
//! the common `file:*` subset (read_file, write_file, stat, list_dir, etc.)
//! by delegating to `prim_file:*` BIFs, bypassing the gen_server protocol.
//! `path_consult` is NOT in that intercept because it involves:
//! 1. `file_io_server` -- a per-file-descriptor process started by
//!    `file_server_2` for streaming I/O (the `io:read/2` call in
//!    `consult_stream/3` sends requests to this process).
//! 2. `erl_scan` + `erl_parse` -- interpreted Erlang on the read bytes, which
//!    in turn calls `io:request/2` on the `file_io_server` Pid.
//!
//! This falls through to autoloading `file.beam`, which then makes
//! `gen_server:call(file_server_2, ...)` -- raising `noproc` (or hanging)
//! because `file_server_2` is not running in the test scheduler.
//!
//! ## Status: blocked on `file_server_2` (Chain F / kernel supervision)
//!
//! Until `file_server_2` is running in the scheduler under test, this probe
//! cannot exercise the BEAM-side path end-to-end. The test is `#[ignore]`d
//! with the exact error so it can be un-ignored when the dependency lands.
//!
//! Follow-on backlog item: "net_adm:host_file/0 post-Chain-A re-test" --
//! un-ignore this test and add the `HOME`-dir wiring to `InitArgs` once
//! `file_server_2` is started in the test scheduler / boot script.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1. CI provisions mise; locally a
//! developer without `mise` sees a "skip" line and the test exits clean.

#[allow(unused_imports)]
use std::path::{Path, PathBuf};
#[allow(unused_imports)]
use std::process::Command;
#[allow(unused_imports)]
use std::sync::Arc;

#[allow(unused_imports)]
use dreamvm_atom_table::AtomTable;
#[allow(unused_imports)]
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
#[allow(unused_imports)]
use dreamvm_sched::{EntryPoint, InitArgs, RunResult, Scheduler, SpawnOpts};
#[allow(unused_imports)]
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers (same shape as code_root_dir_probe.rs)
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn otp_ebin_dirs() -> Vec<PathBuf> {
    let home = match std::env::var_os("HOME") {
        Some(h) => h,
        None => return Vec::new(),
    };
    let lib_dir = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/lib");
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

/// Spin the scheduler until the entry process exits or raises; return the
/// result.
fn drive(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return Ok(value),
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("{exc:?}"));
            }
            RunResult::Drained => return Err("scheduler drained without entry exiting".into()),
            _ => {}
        }
    }
    Err("entry process did not reach a terminal state in 20000 slots".into())
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `net_adm:host_file/0` returns the host list from `~/.hosts.erlang`.
///
/// Ignored until `file_server_2` runs in the test scheduler. The gap is
/// `file:path_consult/2` -> `file:path_open/3` -> `gen_server:call(file_server_2, ...)`.
/// Without `file_server_2`, the autoloaded `file.beam` raises `{error, noproc}`
/// or hangs on the gen_server call.
///
/// OTP source: `lib/kernel/src/net_adm.erl::host_file/0` (OTP 29.0.1).
/// Gap: `lib/kernel/src/file.erl:2314::path_consult/2` -> `file_server_2`.
#[test]
#[ignore = "net_adm:host_file/0 blocked on file_server_2: \
            file:path_consult/2 -> gen_server:call(file_server_2, {open,...}) \
            raises noproc without a running file_server_2 process. \
            Un-ignore when file_server_2 is started in the test scheduler."]
fn net_adm_host_file_returns_host_list() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };

    let ebins = otp_ebin_dirs();
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

    // Scratch dir: holds the compiled probe module + the fake .hosts.erlang.
    let dir = unique_tmpdir("net-adm-host-file");

    // Write a .hosts.erlang that net_adm:host_file/0 should parse.
    // OTP format: one quoted atom per line, dot-terminated.
    // OTP source: net_adm.erl module doc + hosts_erlang.rs parser.
    let hosts_file = dir.join(".hosts.erlang");
    std::fs::write(
        &hosts_file,
        "'probe-host1.example.com'.\n'probe-host2.example.com'.\n",
    )
    .expect("write .hosts.erlang");

    // Probe module: calls net_adm:host_file/0 and returns the result.
    // Autoloads net_adm.beam from the OTP code path; net_adm:host_file/0
    // is pure Erlang (no DREAM-native BIF intercept needed).
    compile(
        &erlc,
        &dir,
        "net_adm_host_file_probe",
        "-module(net_adm_host_file_probe).\n\
         -export([run/0]).\n\
         %% Calls net_adm:host_file/0. Returns the host list on success,\n\
         %% or {error, Reason} when the file is not found / the file_server_2\n\
         %% gen_server is not running.\n\
         run() -> net_adm:host_file().\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());

    // Populate the OTP code path so net_adm.beam, file.beam, etc. autoload.
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // Add the tmpdir so our probe module is found.
    sched.code_path_mut().add_pathz(dir.clone());

    // Wire `-home <dir>` into init:get_argument/1 so net_adm:host_file/0
    // finds .hosts.erlang via $HOME. OTP's net_adm.erl:
    //   Home = case init:get_argument(home) of {ok, [[H]]} -> [H]; _ -> [] end
    // Without this, Home = [] and the search only covers "." and code:root_dir().
    // With it set to `dir`, the path_consult search includes our tmpdir.
    let mut init_args = InitArgs::new();
    init_args.flags.insert(
        "home".to_owned(),
        vec![vec![dir.to_string_lossy().into_owned()]],
    );
    sched.set_init_args(init_args);

    // Load the probe module.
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

    let result = drive(&mut sched, &entry).expect("probe process must exit normally");

    // Green-state contract: a proper list of atoms.
    //   [{atom, "probe-host1.example.com"}, {atom, "probe-host2.example.com"}]
    // OTP net_adm:host_file/0 returns the raw `Hosts` list from
    // file:path_consult/2's `{ok, Hosts, _}` match -- each element is an atom
    // (the term read from .hosts.erlang, which is a dot-terminated atom).
    fn is_atom_list(term: &Term, expected: &[&str]) -> bool {
        let mut cur = term;
        let mut idx = 0;
        loop {
            match cur.view() {
                ReprView::Nil => return idx == expected.len(),
                ReprView::Cons(pair_h, pair_t) => {
                    let (head, tail) = (pair_h, pair_t);
                    match head.view() {
                        ReprView::Atom(a) if idx < expected.len() => {
                            if a.atom().as_str() != expected[idx] {
                                return false;
                            }
                            idx += 1;
                            cur = tail;
                        }
                        _ => return false,
                    }
                }
                _ => return false,
            }
        }
    }

    assert!(
        is_atom_list(
            &result,
            &["probe-host1.example.com", "probe-host2.example.com"]
        ),
        "net_adm:host_file/0 must return a list of host atoms matching .hosts.erlang; \
         got {result:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
