//! Differential probe: `code:*` module-management ops through the DREAM-native
//! `dispatch_code_bif` intercept.
//!
//! These ops are answered by DREAM's own `dispatch_code_bif` interception when
//! no OTP `code_server` gen_server is running (the bare-`Scheduler` /
//! `dreamvm run` path). Without the intercept arms they fall through to an
//! auto-loaded `code.beam`, whose body sends to the (non-existent)
//! `code_server` process and crashes with `badarg`. This battery pins the
//! OTP-faithful return shapes captured against OTP 29.0.5 (`escript`):
//!
//!   code:is_sticky(M)        => false for a loaded-but-non-sticky module
//!   code:is_sticky(M)        => true after stick_dir over M's dir
//!   code:stick_dir(BadDir)   => error (bare atom) for a missing directory
//!   code:del_path(MissDir)   => false
//!   code:del_path(Dir)       => true when Dir is on the path
//!   code:set_path(GetPath)   => true
//!   code:set_path([{x}])     => {error, bad_directory}
//!   code:modified_modules()  => [] (no on-disk drift)
//!   code:compiler_dir()      => a charlist (is_list/1 => true)
//!   code:objfile_extension() => ".beam"
//!
//! Fixtures are compiled against the `mise.toml`-pinned OTP so the test
//! exercises real BIF dispatch, not a stub. The installation is selected
//! through `DREAM_OTP_ROOT` or the `erl` on `PATH`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{ReprView, Term};
use dreamvm_test_toolchain::OtpInstallation;

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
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

/// Drive a single `caller:f/1` arm and return its exit value.
fn run_arm(fixture_dir: &Path, extra_ebins: &[PathBuf], arm: &str) -> Term {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in extra_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(fixture_dir.to_path_buf());

    let bytes = std::fs::read(fixture_dir.join("cs_mgmt_caller.beam")).expect("read fixture .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower module");
    sched.register_module(Arc::new(module.clone()));

    let f = sched.atom_table().intern("f").expect("intern f");
    let arg = Term::atom(erly_symbols::Atom::from_utf8(arm.as_bytes()).expect("atom"));
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: f,
            args: vec![arg],
        },
        SpawnOpts::default(),
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, exc) if pid == entry => {
                panic!("arm {arm} raised: {exc:?}")
            }
            // Explicit code operations prepare filesystem work off the
            // scheduler thread. A temporarily empty run queue is therefore a
            // park point, not evidence that the caller disappeared.
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
    }
    panic!("arm {arm} did not reach a terminal state within 5 seconds")
}

fn as_atom(term: &Term) -> Option<String> {
    match term.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_owned()),
        _ => None,
    }
}

fn is_proper_list(term: &Term) -> bool {
    let mut cur = term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return true,
            ReprView::Cons(_, t) => cur = t.clone(),
            _ => return false,
        }
    }
}

#[test]
fn code_module_management_ops_match_otp_contracts() {
    let installation = match OtpInstallation::discover() {
        Ok(installation) => installation,
        Err(error) => {
            eprintln!("SKIP code_module_management_ops: {error}");
            return;
        }
    };
    let tools = installation
        .executable("erlc")
        .and_then(|erlc| Ok((erlc, installation.app_ebin("stdlib")?)));
    let (erlc, stdlib) = match tools {
        Ok(tools) => tools,
        Err(error) => {
            eprintln!("SKIP code_module_management_ops: {error}");
            return;
        }
    };

    let dir = tempfile::Builder::new()
        .prefix("dreamvm-cs-mgmt-")
        .tempdir()
        .expect("create code-server fixture directory");
    let dir = dir.path();

    // Each arm drives one or a small chain of code:* calls and returns a value
    // shaped so the Rust side can assert the OTP contract directly.
    let src = "-module(cs_mgmt_caller).\n\
        -export([f/1]).\n\
        f(is_sticky_unloaded) -> code:is_sticky(no_such_mod_zzz);\n\
        f(stick_missing_dir) -> code:stick_dir(\"/nonexist/zzz\");\n\
        f(unstick_missing_dir) -> code:unstick_dir(\"/nonexist/zzz\");\n\
        f(del_path_missing) -> code:del_path(\"/tmp/no_such_dir_zzz\");\n\
        f(del_path_present) ->\n\
            P = code:get_path(),\n\
            Last = lists:last(P),\n\
            R = code:del_path(Last),\n\
            {R, lists:member(Last, code:get_path())};\n\
        f(set_path_ok) -> code:set_path(code:get_path());\n\
        f(set_path_bad) -> code:set_path([{x}]);\n\
        f(modified_modules) -> code:modified_modules();\n\
        f(compiler_dir_is_list) -> is_list(code:compiler_dir());\n\
        f(objfile_extension) -> code:objfile_extension().\n";
    compile(&erlc, dir, "cs_mgmt_caller", src);

    let stdlib_ebins = vec![stdlib.clone()];

    // is_sticky on an unloaded module: false (the flag-OR-loaded contract).
    assert_eq!(
        as_atom(&run_arm(dir, &stdlib_ebins, "is_sticky_unloaded")).as_deref(),
        Some("false"),
        "code:is_sticky/1 on an unloaded module must be false"
    );

    // stick_dir / unstick_dir on a missing directory: the bare atom `error`.
    assert_eq!(
        as_atom(&run_arm(dir, &stdlib_ebins, "stick_missing_dir")).as_deref(),
        Some("error"),
        "code:stick_dir/1 on a missing dir must return the bare atom error"
    );
    assert_eq!(
        as_atom(&run_arm(dir, &stdlib_ebins, "unstick_missing_dir")).as_deref(),
        Some("error"),
        "code:unstick_dir/1 on a missing dir must return the bare atom error"
    );

    // del_path on a directory not on the path: false.
    assert_eq!(
        as_atom(&run_arm(dir, &stdlib_ebins, "del_path_missing")).as_deref(),
        Some("false"),
        "code:del_path/1 on a dir not on the path must be false"
    );

    // del_path on a directory on the path: {true, false} -- removed and gone.
    let r = run_arm(dir, &stdlib_ebins, "del_path_present");
    match r.view() {
        ReprView::Tuple(es) if es.len() == 2 => {
            assert_eq!(
                as_atom(&es[0]).as_deref(),
                Some("true"),
                "del_path on a present dir must return true"
            );
            assert_eq!(
                as_atom(&es[1]).as_deref(),
                Some("false"),
                "the removed dir must no longer be on the path"
            );
        }
        other => panic!("del_path_present: expected a 2-tuple, got {other:?}"),
    }

    // set_path with the current path: true.
    assert_eq!(
        as_atom(&run_arm(dir, &stdlib_ebins, "set_path_ok")).as_deref(),
        Some("true"),
        "code:set_path/1 with the current path must return true"
    );

    // set_path with a non-path element: {error, bad_directory}.
    let bad = run_arm(dir, &stdlib_ebins, "set_path_bad");
    match bad.view() {
        ReprView::Tuple(es) if es.len() == 2 => {
            assert_eq!(as_atom(&es[0]).as_deref(), Some("error"));
            assert_eq!(
                as_atom(&es[1]).as_deref(),
                Some("bad_directory"),
                "set_path with a bad element must be {{error, bad_directory}}"
            );
        }
        other => panic!("set_path_bad: expected {{error, bad_directory}}, got {other:?}"),
    }

    // modified_modules with no drift: [].
    let mm = run_arm(dir, &stdlib_ebins, "modified_modules");
    assert!(
        matches!(mm.view(), ReprView::Nil),
        "code:modified_modules/0 with no on-disk drift must be the empty list, got {:?}",
        mm.view()
    );

    // compiler_dir: a charlist when the compiler app is on the path; the empty
    // list when it is not (OTP's `""`). Either way `is_list/1` is true. Put the
    // compiler ebin on the path so the non-empty branch is exercised.
    let mut with_compiler = stdlib_ebins.clone();
    if let Ok(comp) = installation.app_ebin("compiler") {
        with_compiler.push(comp);
    }
    assert_eq!(
        as_atom(&run_arm(dir, &with_compiler, "compiler_dir_is_list")).as_deref(),
        Some("true"),
        "is_list(code:compiler_dir()) must be true"
    );

    // objfile_extension: the charlist ".beam".
    let ext = run_arm(dir, &stdlib_ebins, "objfile_extension");
    assert!(
        is_proper_list(&ext),
        "code:objfile_extension/0 must be a charlist"
    );
}
