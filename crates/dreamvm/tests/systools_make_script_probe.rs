//! systools BUILD-side probe: `systools:make_script/2` runs on DREAM's
//! interpreter and produces a `.boot` (and `.script` term) byte-identical to
//! C BEAM (OTP 29.0.1) for the same `.rel` + code path.
//!
//! ## What this proves (the release-tooling BUILD side)
//!
//! The R-series (R1-R7) proved the release_handler *runtime*: install_release
//! over a live supervised gen_server, the RELEASES registry byte-format, the
//! sys-chain, distributed-application placement. This probe proves the other
//! half -- the BUILD side that `rebar3 release` / `relx` / `reltool` drive
//! before any deploy:
//!
//! ```erlang
//! systools:make_script("demo", [local, ...])
//!   -> systools_make:make_script/2     (lib/sasl/src/systools_make.erl)
//! ```
//!
//! `systools_make:make_script/2` reads the `.rel` (`file:consult/1`), resolves
//! each listed application's `.app` from the code path (the `read_application`
//! walk over `erl_prim_loader` / `filename` / `file`), computes the preloaded +
//! per-app module load order, and emits:
//!
//! - `demo.script` -- the `{script, {Name,Vsn}, [Instruction]}` boot-script
//!   term (a `file:consult`-able textual script);
//! - `demo.boot`   -- `term_to_binary(ScriptTerm)`; `systools:script2boot/1` is
//!   exactly that (`lib/sasl/src/systools.erl`). This is the binary boot script
//!   `init` consumes at node start.
//!
//! All of `systools_make`, `beam_lib`, `erl_prim_loader`, `filename`, `file`,
//! `io_lib`, and `term_to_binary` run UNMODIFIED on DREAM's interpreter -- a
//! `.boot`-byte divergence is a VM bug (a wrong module load order, a `.app`
//! resolution miss, an `io_lib` term-format drift, or a `term_to_binary`
//! encoding gap), never a "close enough."
//!
//! ## Differential oracle (ADR 0008)
//!
//! The oracle is generated AT TEST TIME, in the SAME tempdir, against the SAME
//! mise OTP root, by running the identical `systools_make_script_driver:run/2`
//! on the pinned C BEAM via `erl`. Generating it in-process (rather than
//! committing bytes) is the right call here BECAUSE `local` bakes absolute
//! ebin paths into the script -- those paths are machine-specific, so a
//! committed byte-oracle would be non-portable. By running both VMs against the
//! same OTP root in the same run, the absolute paths are identical on both
//! sides, and the differential reduces to: does DREAM's `systools_make` +
//! `term_to_binary` produce the same bytes as C BEAM's?
//!
//! DREAM's `.boot` bytes equalling the C BEAM `.boot` bytes is the pass. Any
//! divergence panics with a readable byte-level diff.
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned toolchain; CI has it. A local agent
//! without it gets a skip notice instead of a failure.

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
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (same shape as r3_install_release_probe.rs / beam_lib_chunks_probe.rs)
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
        name: "systools_make_script_probe_kernel_boot".into(),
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

/// Drive the scheduler until `entry` exits. `make_script` does file I/O +
/// (potentially) a few gen-server-mediated reads; tolerate transient `Drained`.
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
                    return Err("scheduler drained repeatedly: systools:make_script \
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

/// Read an OTP application's version from its `.app` on the code path, so the
/// `.rel` we write lists the EXACT versions installed (a vsn mismatch makes
/// `make_script` error). Returns e.g. "11.0.1" for kernel.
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

/// Generate the C BEAM `.boot` oracle by running the IDENTICAL driver on the
/// pinned OTP, in the same `work` dir, against the same code path. Returns the
/// `.boot` bytes. Compiling the driver source on the fly keeps the oracle
/// self-contained and portable (no committed machine-specific path bytes).
fn otp_boot_oracle(
    otp_root: &Path,
    work: &Path,
    rel_stem: &Path,
    driver_src: &Path,
    extra_path_dirs: &[PathBuf],
) -> Vec<u8> {
    // Compile the driver .erl into work/ with erlc.
    let status = Command::new(otp_root.join("bin/erlc"))
        .arg("-o")
        .arg(work)
        .arg(driver_src)
        .status()
        .expect("run erlc on the driver source");
    assert!(status.success(), "erlc failed compiling the driver oracle");

    // Run the driver on C BEAM; it writes out_dir/<basename>.boot (+ .script).
    let out_dir = work.join("otp_out");
    std::fs::create_dir_all(&out_dir).expect("mkdir otp_out");
    let path_list = extra_path_dirs
        .iter()
        .map(|p| format!("\"{}\"", p.display()))
        .collect::<Vec<_>>()
        .join(",");
    let status = Command::new(otp_root.join("bin/erl"))
        .arg("-noshell")
        .arg("-pa")
        .arg(work)
        .arg("-eval")
        .arg(format!(
            "{{ok,_S,_B,_W}} = systools_make_script_driver:run(\"{}\", \"{}\", [{}]), halt().",
            rel_stem.display(),
            out_dir.display(),
            path_list,
        ))
        .status()
        .expect("run the oracle driver on C BEAM");
    assert!(
        status.success(),
        "the C BEAM oracle driver did not run cleanly (make_script error or \
         badmatch); check the .rel and code path"
    );
    let base = rel_stem
        .file_name()
        .expect("rel stem has a basename")
        .to_str()
        .expect("rel basename utf8");
    std::fs::read(out_dir.join(format!("{base}.boot"))).expect("read C BEAM oracle .boot")
}

fn show(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Run the make_script byte-differential for a pre-staged `.rel` at `rel_stem`
/// (extension-less). `extra_path_dirs` are added to DREAM's code path AND the
/// oracle's `{path,_}` (via the driver), so a custom app's ebin resolves on
/// both VMs. Panics with a readable byte-diff on any divergence; cleans `work`.
fn run_make_script_differential(
    otp_root: &Path,
    otp_ebins: &[PathBuf],
    work: &Path,
    rel_stem: &Path,
    extra_path_dirs: &[PathBuf],
) {
    let driver_src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/sources/systools_make_script_driver.erl");
    assert!(
        driver_src.is_file(),
        "driver source must exist at {}",
        driver_src.display()
    );

    // ---- Generate the C BEAM oracle (same dir, same code path) ------------
    let oracle_boot = otp_boot_oracle(otp_root, work, rel_stem, &driver_src, extra_path_dirs);
    assert!(!oracle_boot.is_empty(), "oracle .boot must be non-empty");

    // ---- Boot DREAM's kernel through the AC -------------------------------
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    for ebin in extra_path_dirs {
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
        .expect("kernel boot must succeed before the make_script probe");

    // ---- Preload the driver (systools_make + deps autoload from code path) -
    let driver_mod = preload_bytes(
        &mut sched,
        "systools_make_script_driver",
        dreamvm_test_fixtures::fixture_bytes("systools_make_script_driver"),
    );

    // ---- Run make_script on DREAM -----------------------------------------
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let dream_out = work.join("dream_out");
    std::fs::create_dir_all(&dream_out).expect("mkdir dream_out");
    let rel_arg = charlist_from_str(rel_stem.to_str().expect("rel stem utf8"));
    let out_arg = charlist_from_str(dream_out.to_str().expect("out dir utf8"));
    let mut path_arg = Term::nil();
    for dir in extra_path_dirs.iter().rev() {
        path_arg = Term::cons(
            charlist_from_str(dir.to_str().expect("extra path dir utf8")),
            path_arg,
        );
    }

    let args = [rel_arg, out_arg, path_arg].map(|term| dreamvm_term::OffHeapTerm::detach(&term));
    let result: Result<dreamvm_term::OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("systools-make-script-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: args.into_iter().map(|term| term.into_term()).collect(),
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry)
                    .map(|term| dreamvm_term::OffHeapTerm::detach(&term))
            })
            .expect("spawn systools-make-script probe thread")
            .join()
            .expect("systools-make-script probe thread panicked")
    });
    let result = result.map(|term| term.into_term());

    let value = result.unwrap_or_else(|e| {
        let _ = std::fs::remove_dir_all(work);
        panic!(
            "systools_make_script_probe: the driver did not return cleanly.\n\
             systools:make_script/2 either errored (a bad .rel, an unresolvable \
             .app on the code path, a module-order computation crash) or the \
             local `BootBin = term_to_binary(Script)` invariant assertion failed \
             (a term_to_binary divergence).\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace."
        )
    });

    // ---- Extract {ok, ScriptBin, BootBin, Warnings} -----------------------
    let ReprView::Tuple(top) = value.view() else {
        let _ = std::fs::remove_dir_all(work);
        panic!("driver must return an {{ok, ScriptBin, BootBin, Warnings}} 4-tuple; got {value:?}");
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
    let script_bin = match top[1].view() {
        ReprView::Binary(b) => b.to_vec(),
        other => panic!("ScriptBin must be a binary (term_to_binary result); got {other:?}"),
    };
    let dream_boot = match top[2].view() {
        ReprView::Binary(b) => b.to_vec(),
        other => panic!("BootBin must be a binary (file:read_file result); got {other:?}"),
    };

    // The driver already asserted BootBin == term_to_binary(Script) locally;
    // re-check here so a regression in that invariant is loud at the Rust layer.
    assert_eq!(
        script_bin, dream_boot,
        "DREAM .boot must equal term_to_binary(.script) (systools:script2boot/1 \
         invariant); they diverged"
    );

    // ---- The differential gate --------------------------------------------
    if dream_boot != oracle_boot {
        let _ = std::fs::remove_dir_all(work);
        panic!(
            "systools:make_script BUILD-side byte-differential FAILED.\n\
             DREAM's generated `.boot` differs from C BEAM's (OTP 29.0.1) for \
             the same `.rel` + code path. `systools_make` / `term_to_binary` run \
             UNMODIFIED on both VMs, so this is a DREAM divergence: a wrong \
             module load order, a `.app` resolution miss, an io_lib term-format \
             drift, or a term_to_binary encoding gap.\n\
             DREAM .boot: {} bytes; C BEAM .boot: {} bytes.\n\
             --- DREAM (lossy) ---\n{}\n\
             --- C BEAM oracle (lossy) ---\n{}\n",
            dream_boot.len(),
            oracle_boot.len(),
            show(&dream_boot),
            show(&oracle_boot),
        );
    }

    let _ = std::fs::remove_dir_all(work);
}

// ---------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------

/// `systools:make_script/2` on DREAM produces a `.boot` byte-identical to C BEAM
/// for a minimal kernel+stdlib release.
#[test]
fn systools_make_script_boot_bytes_match_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping systools_make_script_probe: mise OTP 29.0.1 not installed. \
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

    // A minimal release referencing only kernel + stdlib (always present, with
    // exact installed versions). `local` resolves these from the OTP code path
    // -- the same code path both VMs use -- so the absolute ebin paths the
    // script bakes in are identical on both sides.
    let work = unique_tmpdir("systools-make-script");
    let kernel_vsn = app_vsn(&otp_root, "kernel");
    let stdlib_vsn = app_vsn(&otp_root, "stdlib");
    let erts = erts_vsn(&otp_root);
    let rel_body = format!(
        "{{release, {{\"demo\",\"1\"}}, {{erts,\"{erts}\"}},\n \
         [{{kernel,\"{kernel_vsn}\"}}, {{stdlib,\"{stdlib_vsn}\"}}]}}.\n"
    );
    let rel_stem = work.join("demo");
    std::fs::write(work.join("demo.rel"), &rel_body).expect("write demo.rel");

    run_make_script_differential(&otp_root, &otp_ebins, &work, &rel_stem, &[]);
}

/// `systools:make_script/2` on DREAM produces a `.boot` byte-identical to C BEAM
/// for a RICHER release: a custom application carrying a `{mod, _}` callback and
/// `start_phases`, so the script's `application:load` instruction bakes in the
/// full app-descriptor normalization (`id`, `maxT`, `maxP`,
/// `optional_applications`, `included_applications`, `start_phases`, ...). This
/// exercises far more of `systools_make`'s app-descriptor walk and io_lib term
/// formatting than the kernel+stdlib base case.
#[test]
fn systools_make_script_boot_bytes_match_c_beam_with_start_phases_app() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping systools_make_script_probe (start_phases): mise OTP 29.0.1 \
             not installed."
        );
        return;
    };
    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    let work = unique_tmpdir("systools-make-script-sp");
    let kernel_vsn = app_vsn(&otp_root, "kernel");
    let stdlib_vsn = app_vsn(&otp_root, "stdlib");
    let sasl_vsn = app_vsn(&otp_root, "sasl");
    let erts = erts_vsn(&otp_root);

    // Stage a custom relapp ebin with the rich `.app` (mod + start_phases) and
    // its `.beam` (the `mod` module reference; make_script does not call it).
    let ebin = work.join("relapp-1").join("ebin");
    std::fs::create_dir_all(&ebin).expect("mkdir relapp ebin");
    std::fs::write(
        ebin.join("systools_relup_mod.beam"),
        dreamvm_test_fixtures::fixture_bytes("systools_relup_mod"),
    )
    .expect("write mod beam");
    std::fs::write(
        ebin.join("relapp.app"),
        "{application, relapp, [{description,\"r\"},{vsn,\"1\"},\
         {modules,[systools_relup_mod]},{registered,[]},\
         {mod,{systools_relup_mod,[]}},{start_phases,[{init,[]},{go,[]}]},\
         {applications,[kernel,stdlib]}]}.\n",
    )
    .expect("write rich app");

    // sasl REQUIRED in the rel: a release with start_phases is a "real" release
    // shape and make_script wants sasl present (no_warn_sasl only quiets the
    // warning; including it exercises the sasl app-descriptor walk too).
    let rel_body = format!(
        "{{release, {{\"sp\",\"1\"}}, {{erts,\"{erts}\"}},\n \
         [{{kernel,\"{kernel_vsn}\"}}, {{stdlib,\"{stdlib_vsn}\"}}, \
         {{sasl,\"{sasl_vsn}\"}}, {{relapp,\"1\"}}]}}.\n"
    );
    let rel_stem = work.join("sp");
    std::fs::write(work.join("sp.rel"), &rel_body).expect("write sp.rel");

    run_make_script_differential(&otp_root, &otp_ebins, &work, &rel_stem, &[ebin]);
}
