//! Probe: `code:root_dir/0` returns a non-empty charlist.
//!
//! Drives `code:root_dir/0` and `code:lib_dir/0` through the full
//! `dispatch_code_bif` intercept path in `dreamvm-interp`.  Compiled
//! against the mise-pinned OTP 29.0.1 so we exercise the real BIF
//! dispatch, not a stub.
//!
//! Acceptance criteria:
//! - `code:root_dir/0` -> a non-empty proper list (charlist).
//! - `code:lib_dir/0`  -> the same charlist with "/lib" appended.
//! - No `{error, _}` tuple or atom `error` in either return value.
//!
//! Skips gracefully when the mise OTP 29.0.1 toolchain is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers shared with other probe tests in this suite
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
    assert!(status.success(), "erlc compilation failed for {name}");
}

/// Spin the scheduler until the entry process exits; return its exit value.
fn drive(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Term {
    for _ in 0..8_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return value,
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!("entry process raised: {exc:?}")
            }
            RunResult::Drained => panic!("scheduler drained without entry process exiting"),
            _ => {}
        }
    }
    panic!("entry process did not reach a terminal state in 8000 slots")
}

/// Decode a proper charlist to a Rust String for assertion messages.
fn charlist_to_string(term: &Term) -> Option<String> {
    let mut buf = String::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Nil => return Some(buf),
            ReprView::Cons(pair_h, pair_t) => {
                let (head, tail) = (pair_h, pair_t);
                match head.view() {
                    ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                        let ch = char::from_u32(n as u32)?;
                        buf.push(ch);
                        cur = tail;
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `code:root_dir/0` returns a non-empty charlist whose "/lib" suffix equals
/// `code:lib_dir/0`.
///
/// Drives both BIFs through the full interp dispatch path over a scheduler
/// that has the mise OTP 29.0.1 code path set, so `derive_otp_root_from_code_path`
/// can identify the root from an OTP-layout `<root>/lib/<app>/ebin` entry.
#[test]
fn code_root_dir_returns_non_empty_charlist() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };

    let ebins = otp_ebin_dirs();
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

    let dir = unique_tmpdir("code-root-dir");

    compile(
        &erlc,
        &dir,
        "code_root_dir_caller",
        "-module(code_root_dir_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Root = code:root_dir(),\n\
             Lib  = code:lib_dir(),\n\
             %% Both must be non-empty proper lists (charlists).\n\
             true = is_list(Root),\n\
             true = length(Root) > 0,\n\
             true = is_list(Lib),\n\
             %% lib_dir/0 must equal root_dir() ++ \"/lib\".\n\
             true = (Lib =:= Root ++ \"/lib\"),\n\
             {ok, Root, Lib}.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());

    // Populate the code path with all OTP ebin dirs so
    // `derive_otp_root_from_code_path` finds an OTP-layout entry and can
    // return the real install root rather than the CWD fallback.
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("code_root_dir_caller.beam"))
        .expect("read code_root_dir_caller.beam");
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

    let result = drive(&mut sched, &entry);

    // Expected: {ok, Root, Lib} where both are non-empty charlists.
    match result.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => {
            match elems[0].view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
                other => panic!("expected ok atom in first position, got {other:?}"),
            }
            let root_str = charlist_to_string(&elems[1]).expect(
                "code:root_dir/0 must return a proper charlist, not an error tuple or atom",
            );
            let lib_str = charlist_to_string(&elems[2])
                .expect("code:lib_dir/0 must return a proper charlist, not an error tuple or atom");
            assert!(
                !root_str.is_empty(),
                "code:root_dir/0 returned an empty charlist"
            );
            assert_eq!(
                lib_str,
                format!("{root_str}/lib"),
                "code:lib_dir/0 must equal code:root_dir() ++ \"/lib\""
            );
        }
        other => panic!("expected {{ok, Root, Lib}} tuple, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
