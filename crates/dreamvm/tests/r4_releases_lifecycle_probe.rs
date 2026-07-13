//! R4 RELEASES-lifecycle probe: OTP's `release_handler` RELEASES state machine
//! runs on DREAM's interpreter, and the `$ROOT/releases/RELEASES` file bytes
//! written after each lifecycle transition match C BEAM running the identical
//! lifecycle, byte-for-byte.
//!
//! ## What this proves (release-handling design doc R4)
//!
//! The RELEASES registry transitions through the `release_handler` lifecycle:
//!
//! ```text
//!   set_unpacked / unpack_release   [v2 unpacked, v1 permanent]
//!     -> install_release(v2)        in-memory v2 -> current; NO disk write
//!     -> make_permanent(v2)         disk: v2 -> permanent, v1 -> old
//!     -> reboot_old_release(v1)     disk: v1 -> permanent, v2 -> old  (fallback)
//! ```
//!
//! The load-bearing OTP fact (verified against
//! `lib/sasl/src/release_handler.erl`): `install_release/1`
//! (`do_install_release/3` at `:1694`) and `check_install_release/1`
//! (`do_check_install_release/5` at `:1641`) **never write the RELEASES file** --
//! they update only the in-memory `#state.releases` (status -> `current`).
//! `write_releases/3` (`:2575`) deliberately rewrites any `current` to
//! `unpacked` before writing, so a node restart is never confused by a
//! `current` status. The ONLY disk writes in the lifecycle come from
//! `make_permanent` (`do_make_permanent/2` at `:1964` -> `set_status(permanent)`
//! at `:2257` -> `write_releases`) and the fallback `reboot_old_release`
//! (`do_reboot_old_release/2` at `:2041` -> `set_status(permanent)` ->
//! `write_releases`). Both serialise via `do_write_release/3` (`:2598`):
//! `io:format(Fd, "%% ~s~n~tp.~n", [encoding, NewReleases])`.
//!
//! The driver (`r4_releases_lifecycle_driver:run/1`) replays
//! `release_handler:set_status/3`'s exact status transitions (a verbatim copy of
//! the OTP source, which is not exported) over `#release{}` records, and writes
//! each resulting release list with `release_handler:do_write_release/3` --
//! OTP's own exported writer, running UNMODIFIED on DREAM. So the bytes DREAM
//! writes are produced by the same Erlang code C BEAM runs; the only thing under
//! test is whether DREAM's `io_lib` `~tp` term-formatting (indentation, charlist
//! rendering, line wrapping) is byte-faithful to C BEAM's. That is exactly the
//! R4 gate: "RELEASES file bytes match C BEAM's after each transition."
//!
//! ## Differential oracle (ADR 0008)
//!
//! `sources/r4_make_oracle.escript` runs the IDENTICAL lifecycle on the pinned
//! C BEAM (OTP 29.0.1) and captures the three RELEASES byte snapshots, committed
//! as `fixtures/r4/RELEASES.{set_unpacked,make_permanent,fallback}`. This probe
//! asserts DREAM's written bytes equal each oracle snapshot byte-for-byte. A
//! raw-byte match (not a term-level fallback) IS achievable here precisely
//! because the writer is OTP's own code on both sides -- the divergence risk
//! lives entirely in DREAM's `io_lib`, and a raw-byte gate is the strongest test
//! of it. (Contrast `erly_release::print_releases`, whose host-side pretty-form
//! is documented as only term-equivalent, not byte-identical, to OTP's `~tp` --
//! that crate is the registry *reader* for R3, not the byte oracle for R4.)
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned toolchain; CI has it. A local agent
//! without it gets a skip notice instead of a failure.

use std::path::{Path, PathBuf};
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
use dreamvm_test_fixtures::R4ReleasesStep;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (same shape as r3_install_release_probe.rs)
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
        name: "r4_releases_lifecycle_probe_kernel_boot".into(),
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

/// Drive the scheduler until `entry` exits. The driver does a few `gen:call`
/// monitors (application:load/get_key) so processes park in receive-wait;
/// tolerate transient `Drained` until a long consecutive run signals a deadlock.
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
                    return Err("scheduler drained repeatedly: the RELEASES-lifecycle \
                                driver deadlocked"
                        .into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 2000000 slots".into())
}

/// Build a charlist term (list of integer codepoints) from a Rust string.
fn charlist_from_str(s: &str) -> Term {
    let mut acc = Term::nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

/// Collect a proper Erlang list into a Vec, or None if improper.
fn collect_list(term: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                out.push(head.clone());
                cur = tail.clone();
            }
            _ => return None,
        }
    }
}

/// Decode a `{StepAtom, Bytes}` tuple where Bytes is an Erlang binary, into
/// `(step_name, bytes)`. `file:read_file/1` returns a binary, so the RELEASES
/// snapshot arrives as a `Term::Binary` we can compare to the oracle directly.
fn decode_step_entry(term: &Term) -> (String, Vec<u8>) {
    let ReprView::Tuple(t) = term.view() else {
        panic!("each lifecycle entry must be a {{Step, Bytes}} 2-tuple; got {term:?}");
    };
    assert_eq!(
        t.len(),
        2,
        "lifecycle entry must be a 2-tuple; got {term:?}"
    );
    let step = match t[0].view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("lifecycle step tag must be an atom; got {other:?}"),
    };
    let bytes = match t[1].view() {
        ReprView::Binary(b) => b.to_vec(),
        other => {
            panic!("RELEASES snapshot must be a binary (file:read_file/1 result); got {other:?}")
        }
    };
    (step, bytes)
}

/// Pretty-print a byte slice as a lossy string for diff messages.
fn show(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Assert DREAM's written RELEASES bytes equal the C BEAM oracle byte-for-byte,
/// with a readable side-by-side on mismatch.
fn assert_bytes_match(step: &str, dream: &[u8], oracle: &[u8]) {
    if dream == oracle {
        return;
    }
    panic!(
        "R4 byte-differential FAILED at the `{step}` transition: DREAM's \
         release_handler:do_write_release/3 output differs from C BEAM's \
         (OTP 29.0.1).\n\
         This is a DREAM io_lib `~tp` formatting divergence -- the writer is \
         OTP's own code on both sides.\n\
         --- DREAM ({} bytes) ---\n{}\n\
         --- C BEAM oracle ({} bytes) ---\n{}\n",
        dream.len(),
        show(dream),
        oracle.len(),
        show(oracle),
    );
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// R4: OTP's `release_handler` RELEASES state machine runs on DREAM, and the
/// RELEASES file bytes written after each lifecycle transition match C BEAM.
#[test]
fn r4_releases_file_bytes_match_c_beam_after_each_transition() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping r4_releases_lifecycle_probe: mise OTP 29.0.1 not installed. \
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

    // The driver writes $RELDIR/RELEASES at each step and reads it back; RELDIR
    // is a real on-disk dir passed as an Erlang string.
    let work = unique_tmpdir("r4-releases-lifecycle");
    let rel_dir = work.join("releases");
    std::fs::create_dir_all(&rel_dir).expect("mkdir releases dir");

    // ---- Boot the scheduler + kernel through the AC -----------------------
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
        .expect("kernel boot must succeed before the RELEASES-lifecycle probe");

    // ---- Preload the driver (release_handler / lists / io / io_lib /
    // application autoload from the OTP code path) -------------------------
    let driver_mod = preload_bytes(
        &mut sched,
        "r4_releases_lifecycle_driver",
        dreamvm_test_fixtures::fixture_bytes("r4_releases_lifecycle_driver"),
    );

    // ---- Drive the lifecycle ----------------------------------------------
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let rel_dir_arg = OffHeapTerm::detach(&charlist_from_str(
        rel_dir.to_str().expect("rel_dir path utf8"),
    ));

    let result: Result<OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("r4-releases-lifecycle-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: vec![rel_dir_arg.as_term().clone()],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry).map(|term| OffHeapTerm::detach(&term))
            })
            .expect("spawn r4-releases-lifecycle probe thread")
            .join()
            .expect("r4-releases-lifecycle probe thread panicked")
    });

    let value = result
        .unwrap_or_else(|e| {
            let _ = std::fs::remove_dir_all(&work);
            panic!(
                "r4_releases_lifecycle_probe: the driver did not return cleanly.\n\
             The driver crashes with a badmatch if any set_status/3 transition \
             produced the wrong status set (the state-machine semantics R4 \
             proves), or if do_write_release/3 / file:read_file failed.\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace."
            )
        })
        .into_term();

    // ---- Assert the differential gate -------------------------------------
    // Driver returns {pass, [{set_unpacked, B0}, {make_permanent, B1},
    // {fallback, B2}]}.
    let ReprView::Tuple(top) = value.view() else {
        let _ = std::fs::remove_dir_all(&work);
        panic!("driver must return a {{pass, Snapshots}} 2-tuple; got {value:?}");
    };
    assert_eq!(
        top.len(),
        2,
        "driver result must be a 2-tuple; got {value:?}"
    );
    match top[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!(
            "driver result tag must be `pass` (a wrong state-machine transition \
             crashes the driver instead); got {other:?}"
        ),
    }

    let snapshots = collect_list(&top[1]).unwrap_or_else(|| {
        let _ = std::fs::remove_dir_all(&work);
        panic!("driver snapshots must be a proper list; got {:?}", top[1]);
    });
    assert_eq!(
        snapshots.len(),
        3,
        "expected 3 lifecycle snapshots (set_unpacked, make_permanent, \
         fallback); got {snapshots:?}"
    );

    let decoded: Vec<(String, Vec<u8>)> = snapshots.iter().map(decode_step_entry).collect();

    // The order and step tags must be exactly the lifecycle order.
    let expected_steps = [
        ("set_unpacked", R4ReleasesStep::SetUnpacked),
        ("make_permanent", R4ReleasesStep::MakePermanent),
        ("fallback", R4ReleasesStep::Fallback),
    ];
    for (i, (expected_name, oracle_step)) in expected_steps.iter().enumerate() {
        let (got_name, dream_bytes) = &decoded[i];
        assert_eq!(
            got_name, expected_name,
            "lifecycle step {i} must be `{expected_name}`; got `{got_name}`"
        );
        let oracle = dreamvm_test_fixtures::r4_releases_oracle_bytes(*oracle_step);
        assert_bytes_match(expected_name, dream_bytes, oracle);
    }

    let _ = std::fs::remove_dir_all(&work);
}

/// #79 v0.7 SHIP LIST (pure coverage): `file:rename/2` + `file:make_link/2`
/// are callable in a release-handler context. Real OTP's
/// `write_releases_m/3` (`release_handler.erl:2620`) uses `file:rename/2`
/// for the master-node atomic RELEASES swap (`RELEASES.change` ->
/// `RELEASES`); this proves DREAM answers `ok` for that exact rename shape.
/// `file:make_link/2` has no release_handler call site in OTP -- proven
/// callable here purely for coverage, per the task ask. Both BIFs already
/// exist in `dreamvm-bif-file`; this is a smoke check, not a new BIF.
#[test]
fn r4_rename_and_make_link_are_callable_in_release_handler_context() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping r4_rename_and_make_link_are_callable_in_release_handler_context: \
             mise OTP 29.0.1 not installed. Run `mise install` to provision the pinned \
             toolchain."
        );
        return;
    };

    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    let work = unique_tmpdir("r4-rename-link-smoke");
    let rel_dir = work.join("releases");
    std::fs::create_dir_all(&rel_dir).expect("mkdir releases dir");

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
        .expect("kernel boot must succeed before the rename/make_link smoke probe");

    let driver_mod = preload_bytes(
        &mut sched,
        "r4_releases_lifecycle_driver",
        dreamvm_test_fixtures::fixture_bytes("r4_releases_lifecycle_driver"),
    );

    let smoke_fn = sched
        .atom_table()
        .intern("rename_and_link_smoke")
        .expect("intern rename_and_link_smoke");
    let rel_dir_arg = OffHeapTerm::detach(&charlist_from_str(
        rel_dir.to_str().expect("rel_dir path utf8"),
    ));

    let result: Result<OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("r4-rename-link-smoke".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: smoke_fn,
                        args: vec![rel_dir_arg.as_term().clone()],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry).map(|term| OffHeapTerm::detach(&term))
            })
            .expect("spawn r4-rename-link-smoke thread")
            .join()
            .expect("r4-rename-link-smoke thread panicked")
    });

    let value = result
        .unwrap_or_else(|e| {
            let _ = std::fs::remove_dir_all(&work);
            panic!("rename_and_link_smoke/1 did not return cleanly: {e}");
        })
        .into_term();

    // {RenameResult, LinkResult} -- both must be plain `ok`.
    let ReprView::Tuple(top) = value.view() else {
        let _ = std::fs::remove_dir_all(&work);
        panic!("expected a {{RenameResult, LinkResult}} 2-tuple; got {value:?}");
    };
    assert_eq!(top.len(), 2, "expected a 2-tuple; got {value:?}");
    match top[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!("file:rename/2 must answer `ok` in this context; got {other:?}"),
    }
    match top[1].view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!("file:make_link/2 must answer `ok` in this context; got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&work);
}
