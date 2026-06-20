//! Probe: `release_handler` deterministic QUERY surface (`which_releases/0,1` +
//! the `make_permanent` / `install_release` / `check_install_release` /
//! `remove_release` / `set_unpacked` error returns) over OTP's own
//! `release_handler.beam` running UNMODIFIED on DREAM's interpreter, against a
//! seeded `RELEASES` file.
//!
//! ## What this proves
//!
//! This is the differential gate for the sasl `release_handler` query/parse
//! surface that does NOT need a live multi-version running system (full hot
//! code upgrade is a separate, deeper boundary -- see the R3 install-release
//! probe). It exercises:
//!
//! - `consult` of the on-disk `RELEASES` file into the gen_server's
//!   `#state.releases` (release_handler.erl `init/1` -> `consult` ->
//!   `transform_release`).
//! - `which_releases/0` -- the `[{Name, Vsn, Apps, Status}]` shape, where
//!   `Apps` is the list of `"app-vsn"` lib-dir basenames (`transform_release`
//!   strips the `$ROOT/lib/` prefix and the bare version).
//! - `which_releases/1` -- status-filtered (`permanent` / `unpacked` / `old`).
//! - the deterministic error returns on a non-existent / wrong-status target:
//!   `{error, {no_such_release, Vsn}}`, `{error, {permanent, Vsn}}`,
//!   `{error, {enoent, RelFile}}`.
//!
//! These are the load-bearing BEAM-compat facts a release-management tool
//! (relx, the OTP `release_handler` itself, a custom upgrade orchestrator)
//! observes when it queries the running node. The shapes were captured from the
//! pinned C BEAM (OTP 29.0.1) via the same seeded `RELEASES` file; this probe
//! runs OTP's `release_handler.beam` on DREAM and asserts the identical shapes.
//!
//! ## Method
//!
//! The driver points `sasl`'s `releases_dir` env at a seeded tempdir, boots the
//! `release_handler` gen_server with `release_handler:start_link/0`, and returns
//! `{which_releases(), which_releases(permanent), which_releases(unpacked),
//!  which_releases(old), {make_permanent("99"), install_release("99"),
//!  check_install_release("99"), remove_release("99"), remove_release("1"),
//!  set_unpacked("/no/such.rel", [])}}`. The Rust harness asserts each element
//! against the OTP-captured shape.
//!
//! No mocks: the real `dreamvm_sched::Scheduler` boots the real kernel + the
//! OTP `release_handler.beam` over a real on-disk `RELEASES` file.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1. CI provisions mise; locally a
//! developer without it sees a "skip" line and the test exits clean.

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
// Helpers (mirrors file_io_server_probe.rs)
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn erl_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erl")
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

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "release_handler_query_probe_kernel_boot".into(),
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

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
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

/// Query the pinned OTP for an application's vsn (so the seeded RELEASES file
/// uses the exact lib-dir names the OTP code path resolves).
fn app_vsn(otp_root: &Path, app: &str) -> String {
    let eval = format!(
        "application:load({app}), {{ok,V}}=application:get_key({app},vsn), io:format(\"~s\",[V]), halt()."
    );
    let out = Command::new(erl_path(otp_root))
        .args(["-noshell", "-eval", &eval])
        .output()
        .expect("spawn erl for app vsn");
    String::from_utf8(out.stdout).expect("vsn utf8")
}

fn erts_vsn(otp_root: &Path) -> String {
    let out = Command::new(erl_path(otp_root))
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s\",[erlang:system_info(version)]), halt().",
        ])
        .output()
        .expect("spawn erl for erts vsn");
    String::from_utf8(out.stdout).expect("erts vsn utf8")
}

fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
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
                        "scheduler drained continuously: all processes parked (deadlock)".into(),
                    );
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry did not complete within 2_000_000 slots".into())
}

// ---------------------------------------------------------------------------
// Term -> Rust decoders for the assertion
// ---------------------------------------------------------------------------

/// Decode a proper list into a Vec of element terms.
fn list_elems(t: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(h, tail) => {
                out.push(h.clone());
                cur = tail.clone();
            }
            _ => return None,
        }
    }
}

/// Decode a charlist (or binary) term into a String.
fn term_to_string(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Binary(b) => std::str::from_utf8(b).ok().map(str::to_owned),
        ReprView::Nil => Some(String::new()),
        ReprView::Cons(..) => {
            let mut s = String::new();
            for el in list_elems(t)? {
                match el.view() {
                    ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                        s.push(char::from_u32(n as u32)?)
                    }
                    _ => return None,
                }
            }
            Some(s)
        }
        _ => None,
    }
}

fn atom_name(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_owned()),
        _ => None,
    }
}

/// Decode one `{Name, Vsn, Apps, Status}` release tuple into
/// `(name, vsn, [app-vsn strings], status-atom)`.
fn decode_release(t: &Term) -> Option<(String, String, Vec<String>, String)> {
    let ReprView::Tuple(elems) = t.view() else {
        return None;
    };
    if elems.len() != 4 {
        return None;
    }
    let name = term_to_string(&elems[0])?;
    let vsn = term_to_string(&elems[1])?;
    let apps: Vec<String> = list_elems(&elems[2])?
        .iter()
        .map(term_to_string)
        .collect::<Option<_>>()?;
    let status = atom_name(&elems[3])?;
    Some((name, vsn, apps, status))
}

// ---------------------------------------------------------------------------
// The probe
// ---------------------------------------------------------------------------

#[test]
fn release_handler_which_releases_and_error_returns_match_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "OTP ebin dirs must be present");

    let kernel_v = app_vsn(&otp_root, "kernel");
    let stdlib_v = app_vsn(&otp_root, "stdlib");
    let sasl_v = app_vsn(&otp_root, "sasl");
    let erts_v = erts_vsn(&otp_root);

    // Seed the on-disk RELEASES file: v1 permanent, v2 unpacked. The lib-dir
    // entries use $ROOT/lib/<app>-<vsn> -- transform_release strips them to the
    // basename "<app>-<vsn>", which is what which_releases reports.
    let dir = unique_tmpdir("release-handler-query-probe");
    let rel_dir = dir.join("releases");
    std::fs::create_dir_all(&rel_dir).expect("mkdir releases");
    let releases_body = format!(
        "%% coding: utf-8\n\
         [{{release,\"myrel\",\"1\",\"{erts}\",\n\
         [{{kernel,\"{kv}\",\"$ROOT/lib/kernel-{kv}\"}},\n\
         {{stdlib,\"{sv}\",\"$ROOT/lib/stdlib-{sv}\"}},\n\
         {{sasl,\"{sav}\",\"$ROOT/lib/sasl-{sav}\"}}],\n\
         permanent}},\n\
         {{release,\"myrel\",\"2\",\"{erts}\",\n\
         [{{kernel,\"{kv}\",\"$ROOT/lib/kernel-{kv}\"}},\n\
         {{stdlib,\"{sv}\",\"$ROOT/lib/stdlib-{sv}\"}},\n\
         {{sasl,\"{sav}\",\"$ROOT/lib/sasl-{sav}\"}}],\n\
         unpacked}}].\n",
        erts = erts_v,
        kv = kernel_v,
        sv = stdlib_v,
        sav = sasl_v,
    );
    std::fs::write(rel_dir.join("RELEASES"), releases_body).expect("write RELEASES");

    // The driver: point sasl at the seeded dir, boot release_handler, query.
    let rel_dir_str = rel_dir
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let driver_src = format!(
        "-module(release_handler_query_probe).\n\
         -export([run/0]).\n\
         t(F) -> try F() catch C:E -> {{C,E}} end.\n\
         run() ->\n\
             application:load(sasl),\n\
             application:set_env(sasl, releases_dir, \"{reldir}\"),\n\
             {{ok, _}} = release_handler:start_link(),\n\
             All  = release_handler:which_releases(),\n\
             Perm = release_handler:which_releases(permanent),\n\
             Unp  = release_handler:which_releases(unpacked),\n\
             Old  = release_handler:which_releases(old),\n\
             Errs = {{\n\
                 t(fun() -> release_handler:make_permanent(\"99\") end),\n\
                 t(fun() -> release_handler:install_release(\"99\") end),\n\
                 t(fun() -> release_handler:check_install_release(\"99\") end),\n\
                 t(fun() -> release_handler:remove_release(\"99\") end),\n\
                 t(fun() -> release_handler:remove_release(\"1\") end),\n\
                 t(fun() -> release_handler:set_unpacked(\"/no/such.rel\", []) end)\n\
             }},\n\
             {{All, Perm, Unp, Old, Errs}}.\n",
        reldir = rel_dir_str,
    );
    compile(&erlc, &dir, "release_handler_query_probe", &driver_src);

    // Boot the scheduler with the full kernel boot sequence.
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before release_handler query probe");

    // Load + spawn the driver.
    let beam =
        std::fs::read(dir.join("release_handler_query_probe.beam")).expect("read driver .beam");
    let repr = dreamvm_loader::parse_beam(&beam).expect("parse driver .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower driver module");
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

    let result = drive_to_exit(&mut sched, &entry)
        .unwrap_or_else(|e| panic!("release_handler query driver failed: {e}"));

    // {All, Perm, Unp, Old, Errs}
    let ReprView::Tuple(top) = result.view() else {
        panic!("expected 5-tuple, got {result:?}");
    };
    assert_eq!(
        top.len(),
        5,
        "expected {{All,Perm,Unp,Old,Errs}}: {result:?}"
    );

    // --- which_releases/0: [{ "myrel","1",apps,permanent }, { "myrel","2",apps,unpacked }] ---
    let all: Vec<_> = list_elems(&top[0])
        .expect("which_releases() must be a list")
        .iter()
        .map(|r| decode_release(r).expect("release tuple shape"))
        .collect();
    let expected_apps = vec![
        format!("kernel-{kernel_v}"),
        format!("stdlib-{stdlib_v}"),
        format!("sasl-{sasl_v}"),
    ];
    assert_eq!(
        all,
        vec![
            (
                "myrel".into(),
                "1".into(),
                expected_apps.clone(),
                "permanent".into()
            ),
            (
                "myrel".into(),
                "2".into(),
                expected_apps.clone(),
                "unpacked".into()
            ),
        ],
        "which_releases/0 shape must match C BEAM (transform_release strips \
         $ROOT/lib/ to app-dir basenames; order is file order)"
    );

    // --- which_releases(permanent) / (unpacked) / (old) ---
    let perm: Vec<_> = list_elems(&top[1])
        .expect("permanent list")
        .iter()
        .map(|r| decode_release(r).expect("release tuple"))
        .collect();
    assert_eq!(
        perm,
        vec![(
            "myrel".into(),
            "1".into(),
            expected_apps.clone(),
            "permanent".into()
        )],
        "which_releases(permanent) must filter to v1"
    );
    let unp: Vec<_> = list_elems(&top[2])
        .expect("unpacked list")
        .iter()
        .map(|r| decode_release(r).expect("release tuple"))
        .collect();
    assert_eq!(
        unp,
        vec![(
            "myrel".into(),
            "2".into(),
            expected_apps.clone(),
            "unpacked".into()
        )],
        "which_releases(unpacked) must filter to v2"
    );
    assert!(
        list_elems(&top[3]).expect("old list").is_empty(),
        "which_releases(old) must be empty: got {:?}",
        top[3]
    );

    // --- error returns ---
    let ReprView::Tuple(errs) = top[4].view() else {
        panic!("expected error 6-tuple, got {:?}", top[4]);
    };
    assert_eq!(errs.len(), 6);

    // {error, {no_such_release, "99"}} for make_permanent / install_release /
    // check_install_release / remove_release.
    for (i, op) in [
        "make_permanent",
        "install_release",
        "check_install_release",
        "remove_release",
    ]
    .iter()
    .enumerate()
    {
        assert_error_tuple2(&errs[i], "no_such_release", "99", op);
    }
    // remove_release("1") on a permanent release -> {error, {permanent, "1"}}.
    assert_error_tuple2(&errs[4], "permanent", "1", "remove_release(permanent)");
    // set_unpacked of a missing .rel -> {error, {enoent, "/no/such.rel"}}.
    assert_error_tuple2(&errs[5], "enoent", "/no/such.rel", "set_unpacked");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Assert a term is `{error, {Tag, Payload}}` where Payload is a charlist/atom
/// string equal to `payload`.
fn assert_error_tuple2(t: &Term, tag: &str, payload: &str, label: &str) {
    let ReprView::Tuple(outer) = t.view() else {
        panic!("{label}: expected {{error, _}} tuple, got {t:?}");
    };
    assert_eq!(outer.len(), 2, "{label}: outer arity");
    assert_eq!(
        atom_name(&outer[0]).as_deref(),
        Some("error"),
        "{label}: outer tag"
    );
    let ReprView::Tuple(inner) = outer[1].view() else {
        panic!("{label}: expected inner 2-tuple, got {:?}", outer[1]);
    };
    assert_eq!(inner.len(), 2, "{label}: inner arity");
    assert_eq!(
        atom_name(&inner[0]).as_deref(),
        Some(tag),
        "{label}: inner tag"
    );
    let got = term_to_string(&inner[1])
        .or_else(|| atom_name(&inner[1]))
        .unwrap_or_else(|| format!("{:?}", inner[1]));
    assert_eq!(got, payload, "{label}: inner payload");
}
