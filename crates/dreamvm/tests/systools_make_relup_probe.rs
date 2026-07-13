//! systools BUILD-side probe: `systools:make_relup/4` runs on DREAM's
//! interpreter and produces a `relup` term byte-identical to C BEAM (OTP
//! 29.0.1) for the same two `.rel` files + the app's `.appup`.
//!
//! ## What this proves (the release-tooling BUILD side, relup half)
//!
//! `systools_make_script_probe.rs` proved `make_script` (the `.boot`). This
//! proves the upgrade-script generator that `rebar3 relup` / `relx` drive:
//!
//! ```erlang
//! systools:make_relup("rel2", ["rel1"], ["rel1"], [{path,_}, silent])
//!   -> systools_relup:make_relup/4   (lib/sasl/src/systools_relup.erl)
//! ```
//!
//! `systools_relup:make_relup/4` reads the two `.rel` files, resolves each
//! application's `.app` + `.appup` from the code path, and -- for every app
//! whose version changed -- expands that app's high-level `.appup` instruction
//! list (`[{load_module, M}]`) into the low-level relup instruction list via
//! `systools_rc:translate_scripts/4`. The result is the relup tuple:
//!
//! The probe drives the RICH appup case (a `{update, M, {advanced, Extra}}`
//! gen_server upgrade plus `{add_module, _}` up / `{delete_module, _}` down),
//! so `systools_rc` expands the full instruction set, e.g. the up-script:
//!
//! ```text
//! {"2",
//!  [{"1", [], [{load_object_code,{relapp,"2",[systools_relup_mod,systools_relup_extra]}},
//!              point_of_no_return,
//!              {suspend,[systools_relup_mod]},
//!              {load,{systools_relup_mod,brutal_purge,brutal_purge}},
//!              {code_change,up,[{systools_relup_mod,[]}]},
//!              {resume,[systools_relup_mod]},
//!              {load,{systools_relup_extra,brutal_purge,brutal_purge}}]}],
//!  [{"1", [], [...remove/purge/suspend/code_change/down...]}]}
//! ```
//!
//! All of `systools_relup`, `systools_rc`, `systools_make`, `beam_lib`,
//! `file:consult`, `io_lib`, and `term_to_binary` run UNMODIFIED on DREAM. A
//! relup-byte divergence is a VM bug: a wrong appup-version match, a missed
//! changed-module, a wrong instruction expansion or sort order, or a
//! `term_to_binary` gap.
//!
//! ## Differential oracle (ADR 0008)
//!
//! The oracle is generated AT TEST TIME in the SAME tempdir against the SAME
//! code path by running the identical `systools_make_relup_driver:run/3` on the
//! pinned C BEAM via `erl`. The relup term carries NO absolute paths (unlike the
//! make_script `local` boot), so the bytes would be portable -- but generating
//! in-process keeps the harness uniform with the make_script probe and pins the
//! oracle to the live OTP install. DREAM's `term_to_binary(Relup)` equalling C
//! BEAM's is the pass.
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BEAM_INTERP_STACK_SIZE, BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts,
    kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_term::{OffHeapTerm, ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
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

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(a.as_str()).expect("atom table cap")
    }
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule =
        dreamvm_ir::lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new())
            .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module.clone()));
    module
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "systools_make_relup_probe_kernel_boot".into(),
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

fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("driver exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("driver raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 50 {
                    return Err("scheduler drained repeatedly: systools:make_relup \
                                deadlocked (a file read never completed)"
                        .into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 2000000 slots".into())
}

fn charlist_from_str(s: &str) -> Term {
    let mut acc = Term::nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

/// Build an Erlang list term of charlist strings (the PathDirs arg).
fn charlist_list(items: &[String]) -> Term {
    let mut acc = Term::nil();
    for s in items.iter().rev() {
        acc = Term::cons(charlist_from_str(s), acc);
    }
    acc
}

fn app_vsn(otp_root: &Path, app: &str) -> String {
    let out = Command::new(otp_root.join("bin/erl"))
        .args([
            "-noshell",
            "-eval",
            &format!(
                "application:load({app}), {{ok,V}}=application:get_key({app},vsn), \
                 io:format(\"~s\",[V]), halt()."
            ),
        ])
        .output()
        .expect("run erl to read app vsn");
    assert!(
        out.status.success(),
        "erl failed reading {app} vsn: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("app vsn utf8")
        .trim()
        .to_string()
}

fn erts_vsn(otp_root: &Path) -> String {
    let out = Command::new(otp_root.join("bin/erl"))
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s\",[erlang:system_info(version)]), halt().",
        ])
        .output()
        .expect("run erl to read erts vsn");
    String::from_utf8(out.stdout)
        .expect("erts vsn utf8")
        .trim()
        .to_string()
}

/// Stage the two relapp ebins + the two `.rel` files in `work`. Returns
/// (to_rel_stem, from_rel_stem, path_dirs).
#[allow(clippy::type_complexity)]
fn stage_relapp(otp_root: &Path, work: &Path) -> (PathBuf, PathBuf, Vec<String>) {
    let kernel_vsn = app_vsn(otp_root, "kernel");
    let stdlib_vsn = app_vsn(otp_root, "stdlib");
    let sasl_vsn = app_vsn(otp_root, "sasl");
    let erts = erts_vsn(otp_root);

    let v1_ebin = work.join("relapp-1").join("ebin");
    let v2_ebin = work.join("relapp-2").join("ebin");
    std::fs::create_dir_all(&v1_ebin).expect("mkdir v1 ebin");
    std::fs::create_dir_all(&v2_ebin).expect("mkdir v2 ebin");

    // v1/v2 module beams (same module name, different -vsn).
    std::fs::write(
        v1_ebin.join("systools_relup_mod.beam"),
        dreamvm_test_fixtures::fixture_bytes("systools_relup_mod"),
    )
    .expect("write v1 mod beam");
    std::fs::write(
        v2_ebin.join("systools_relup_mod.beam"),
        dreamvm_test_fixtures::fixture_bytes("systools_relup_mod_v2"),
    )
    .expect("write v2 mod beam");
    // The `extra` module ADDED in v2 (only on the v2 ebin).
    std::fs::write(
        v2_ebin.join("systools_relup_extra.beam"),
        dreamvm_test_fixtures::fixture_bytes("systools_relup_extra"),
    )
    .expect("write v2 extra beam");

    // .app files. v2 lists both modules (mod + the added extra).
    std::fs::write(
        v1_ebin.join("relapp.app"),
        "{application, relapp, [{description,\"r\"},{vsn,\"1\"},\
         {modules,[systools_relup_mod]},{registered,[]},\
         {applications,[kernel,stdlib]}]}.\n",
    )
    .expect("write v1 app");
    std::fs::write(
        v2_ebin.join("relapp.app"),
        "{application, relapp, [{description,\"r\"},{vsn,\"2\"},\
         {modules,[systools_relup_mod,systools_relup_extra]},{registered,[]},\
         {applications,[kernel,stdlib]}]}.\n",
    )
    .expect("write v2 app");

    // The v2 appup -- the RICH case that exercises systools_rc's full
    // instruction expansion: a gen_server-style {update, M, {advanced, Extra}}
    // (-> suspend / load / code_change / resume) plus add_module (up) /
    // delete_module (down) for `extra` (-> remove / purge ordering). This is
    // where a load-order, dependency-sort, or instruction-shape divergence
    // would surface, far more than a bare load_module.
    std::fs::write(
        v2_ebin.join("relapp.appup"),
        "{\"2\",\n \
         [{\"1\", [{update, systools_relup_mod, {advanced, []}}, \
         {add_module, systools_relup_extra}]}],\n \
         [{\"1\", [{delete_module, systools_relup_extra}, \
         {update, systools_relup_mod, {advanced, []}}]}]}.\n",
    )
    .expect("write v2 appup");

    // .rel files (sasl REQUIRED -- make_relup errors with missing_sasl without
    // it; lib/sasl/src/systools_relup.erl).
    let rel = |vsn: &str, relapp_vsn: &str| {
        format!(
            "{{release, {{\"r\",\"{vsn}\"}}, {{erts,\"{erts}\"}},\n \
             [{{kernel,\"{kernel_vsn}\"}},{{stdlib,\"{stdlib_vsn}\"}},\
             {{sasl,\"{sasl_vsn}\"}},{{relapp,\"{relapp_vsn}\"}}]}}.\n"
        )
    };
    std::fs::write(work.join("rel1.rel"), rel("1", "1")).expect("write rel1");
    std::fs::write(work.join("rel2.rel"), rel("2", "2")).expect("write rel2");

    let path_dirs = vec![
        v1_ebin.to_str().expect("v1 ebin utf8").to_string(),
        v2_ebin.to_str().expect("v2 ebin utf8").to_string(),
    ];
    (work.join("rel2"), work.join("rel1"), path_dirs)
}

/// Generate the C BEAM relup oracle by running the identical driver on OTP.
fn otp_relup_oracle(
    otp_root: &Path,
    work: &Path,
    to_stem: &Path,
    from_stem: &Path,
    path_dirs: &[String],
    driver_src: &Path,
) -> Vec<u8> {
    let status = Command::new(otp_root.join("bin/erlc"))
        .arg("-o")
        .arg(work)
        .arg(driver_src)
        .status()
        .expect("run erlc on the relup driver source");
    assert!(
        status.success(),
        "erlc failed compiling the relup driver oracle"
    );

    let path_list = path_dirs
        .iter()
        .map(|p| format!("\"{p}\""))
        .collect::<Vec<_>>()
        .join(",");
    let escript = format!(
        "{{ok,B,_R,_W}} = systools_make_relup_driver:run(\"{}\", \"{}\", [{}]), \
         ok = file:write_file(\"{}\", B), halt().",
        to_stem.display(),
        from_stem.display(),
        path_list,
        work.join("oracle_relup.bin").display(),
    );
    let status = Command::new(otp_root.join("bin/erl"))
        .arg("-noshell")
        .arg("-pa")
        .arg(work)
        .arg("-eval")
        .arg(&escript)
        .status()
        .expect("run the relup oracle driver on C BEAM");
    assert!(
        status.success(),
        "the C BEAM relup oracle driver did not run cleanly (make_relup error or \
         badmatch); check the .rel/.appup and code path"
    );
    std::fs::read(work.join("oracle_relup.bin")).expect("read C BEAM relup oracle bytes")
}

fn show(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// `systools:make_relup/4` on DREAM produces a relup term byte-identical to C BEAM.
#[test]
fn systools_make_relup_term_bytes_match_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping systools_make_relup_probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    let work = unique_tmpdir("systools-make-relup");
    let (to_stem, from_stem, path_dirs) = stage_relapp(&otp_root, &work);

    let driver_src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/sources/systools_make_relup_driver.erl");
    assert!(
        driver_src.is_file(),
        "driver source must exist at {}",
        driver_src.display()
    );

    // ---- C BEAM oracle ----------------------------------------------------
    let oracle_relup = otp_relup_oracle(
        &otp_root,
        &work,
        &to_stem,
        &from_stem,
        &path_dirs,
        &driver_src,
    );
    assert!(
        !oracle_relup.is_empty(),
        "oracle relup bytes must be non-empty"
    );

    // ---- Boot DREAM's kernel ----------------------------------------------
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before the make_relup probe");

    let driver_mod = preload_bytes(
        &mut sched,
        "systools_make_relup_driver",
        dreamvm_test_fixtures::fixture_bytes("systools_make_relup_driver"),
    );

    // ---- Run make_relup on DREAM ------------------------------------------
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let to_arg = OffHeapTerm::detach(&charlist_from_str(to_stem.to_str().expect("to stem utf8")));
    let from_arg = OffHeapTerm::detach(&charlist_from_str(
        from_stem.to_str().expect("from stem utf8"),
    ));
    let path_arg = OffHeapTerm::detach(&charlist_list(&path_dirs));

    let result: Result<OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("systools-make-relup-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: vec![
                            to_arg.as_term().clone(),
                            from_arg.as_term().clone(),
                            path_arg.as_term().clone(),
                        ],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry).map(|term| OffHeapTerm::detach(&term))
            })
            .expect("spawn systools-make-relup probe thread")
            .join()
            .expect("systools-make-relup probe thread panicked")
    });

    let value = result
        .unwrap_or_else(|e| {
            let _ = std::fs::remove_dir_all(&work);
            panic!(
                "systools_make_relup_probe: the driver did not return cleanly.\n\
             systools:make_relup/4 either errored (a bad .rel/.appup, an \
             unresolvable .app on the code path, an appup-version mismatch) or \
             crashed in systools_rc instruction expansion.\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace."
            )
        })
        .into_term();

    // ---- Extract {ok, RelupBin, Relup, Warnings} --------------------------
    let ReprView::Tuple(top) = value.view() else {
        let _ = std::fs::remove_dir_all(&work);
        panic!("driver must return an {{ok, RelupBin, Relup, Warnings}} 4-tuple; got {value:?}");
    };
    assert_eq!(
        top.len(),
        4,
        "driver result must be a 4-tuple; got {value:?}"
    );
    match top[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!("driver result tag must be `ok`; got {other:?}"),
    }
    let dream_relup = match top[1].view() {
        ReprView::Binary(b) => b.to_vec(),
        other => panic!("RelupBin must be a binary (term_to_binary result); got {other:?}"),
    };

    // ---- The differential gate --------------------------------------------
    if dream_relup != oracle_relup {
        let _ = std::fs::remove_dir_all(&work);
        panic!(
            "systools:make_relup BUILD-side byte-differential FAILED.\n\
             DREAM's generated relup term differs from C BEAM's (OTP 29.0.1) for \
             the same two `.rel`s + `.appup`. `systools_relup` / `systools_rc` \
             run UNMODIFIED on both VMs, so this is a DREAM divergence: a wrong \
             appup-version match, a missed changed-module, a wrong instruction \
             expansion/sort, or a term_to_binary gap.\n\
             DREAM relup: {} bytes; C BEAM relup: {} bytes.\n\
             --- DREAM (lossy) ---\n{}\n\
             --- C BEAM oracle (lossy) ---\n{}\n",
            dream_relup.len(),
            oracle_relup.len(),
            show(&dream_relup),
            show(&oracle_relup),
        );
    }

    let _ = std::fs::remove_dir_all(&work);
}
