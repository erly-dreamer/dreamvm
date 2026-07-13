//! R3 install_release end-to-end probe: a real `systools:make_relup` relup
//! upgrades a live SUPERVISED gen_server v1 -> v2 on DREAM's interpreter, and
//! the gen_server's post-upgrade state matches C BEAM running the identical
//! relup.
//!
//! ## What this proves (release-handling design doc §4 R3)
//!
//! `release_handler:install_release/1` drives a relup's per-process upgrade by
//! feeding the relup's upgrade-instruction list to OTP's own low-level
//! `release_handler_1:eval_script/5` (`lib/sasl/src/release_handler_1.erl:90`),
//! which interprets, in order, over the live supervision tree:
//!
//! ```text
//! {load_object_code, {r3_relup_app, "2", [r3_relup_server, ...]}}
//! point_of_no_return
//! {suspend,     [r3_relup_server]}            sys:suspend/1
//! {load,        {r3_relup_server, _, _}}      code:load_binary/3  (v1 -> old)
//! {code_change, up, [{r3_relup_server, {extra, r3}}]}  sys:change_code/4
//! {resume,      [r3_relup_server]}            sys:resume/1
//! {load,        {r3_relup_sup, _, _}}         code:load_binary/3
//! {load,        {r3_relup_app, _, _}}         code:load_binary/3
//! ```
//!
//! The `{suspend, ...}` instruction walks
//! `release_handler_1:get_supervised_procs/0` (the Chain-A P0 magic function,
//! proven green by `get_supervised_procs_probe.rs`) to find the live pid -- so
//! the gen_server is booted as a supervised child of a real OTP application
//! (`r3_relup_app`) through the application_controller before the relup runs.
//!
//! DREAM ships NO release-handling code: OTP's `release_handler_1.beam` /
//! `sys.beam` / `gen_server.beam` / `supervisor.beam` / `code.beam` all run
//! UNMODIFIED on DREAM's interpreter (the design's "run the .beam" decision,
//! §3). R1 landed the code-swap BIF surface (load_binary / purge / delete /
//! check_old_code), R2 the sys-chain (suspend / change_code / resume); R3 is the
//! whole-relup composition over a live supervised process. The probe is the
//! conformance proof that those pieces compose into a faithful single-node
//! install_release.
//!
//! ## Differential oracle (ADR 0008)
//!
//! The identical driver (`r3_install_release_driver:run/2`) over the identical
//! committed relup, run on the pinned C BEAM (OTP 29.0.1), returns
//! `{pass, {2, v1}, {2, v2, {"1", {extra, r3}}}, {ok, []}}`:
//!
//! - PreState `{2, v1}`     -- the v1 server, count 2, v1 tag.
//! - PostState `{2, v2, {"1", {extra, r3}}}` -- the v2 code_change/3 transformed
//!   `{Count, v1}` into `{Count, v2, {OldVsn, Extra}}`, preserving the count,
//!   flipping the tag, and recording the `(OldVsn, Extra)` the relup handed it
//!   (OldVsn `"1"` is the v1 module's `-vsn("1")`; Extra is the relup's
//!   `{extra, r3}`). This term is the R3 GATE: DREAM's gen_server state after
//!   the upgrade is byte-identical to C BEAM's.
//! - `{ok, []}` -- `eval_script/5`'s clean result with no unpurged modules.
//!
//! DREAM returning the same `{pass, ...}` 4-tuple is the differential pass. Any
//! divergence (a code_change that did not fire, a suspend that found no procs, a
//! wrong state shape) crashes the driver with a badmatch the probe captures.
//!
//! ## RELEASES registry observation (consumes E1, erly-release)
//!
//! The probe also parses the committed `RELEASES` registry bytes via
//! `erly_release::parse_releases` and asserts its shape (v1 `permanent`, v2
//! `unpacked`) -- the registry `release_handler` maintains. R3's GATE is the
//! gen_server-state differential above; the RELEASES write-transition byte
//! differential is R4's headline. R3 only observes the registry shape here.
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
use erly_etf::Term as EtfTerm;
use erly_release::ReleaseStatus;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (same shape as get_supervised_procs_probe.rs / r2_sys_chain_probe.rs)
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

/// Load a module from raw bytes and register it with the scheduler.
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
        name: "r3_install_release_probe_kernel_boot".into(),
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

/// Drive the scheduler until `entry` exits. The relup runs an AC app boot + the
/// whole suspend/change_code/resume sys-chain (each a gen:call monitor +
/// selective receive) so processes park in receive-wait; tolerate transient
/// `Drained` until a long consecutive run signals a true deadlock.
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
                    return Err("scheduler drained repeatedly: the install_release relup \
                                deadlocked (a suspended supervised process never resumed, \
                                or get_supervised_procs found no procs to suspend)"
                        .into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 2000000 slots".into())
}

/// Build a charlist term (list of integer codepoints) from a Rust string, to
/// pass the relup + lib-dir paths to the Erlang driver as Erlang strings.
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

/// Assert a term is the tuple `{Count, v1}` (the PreState shape).
fn assert_pre_state(term: &Term) {
    let ReprView::Tuple(t) = term.view() else {
        panic!("PreState must be a 2-tuple {{Count, v1}}; got {term:?}");
    };
    assert_eq!(t.len(), 2, "PreState must be a 2-tuple; got {term:?}");
    assert!(
        matches!(t[0].view(), ReprView::Int(2)),
        "PreState count must be 2; got {:?}",
        t[0]
    );
    match t[1].view() {
        ReprView::Atom(a) if a.atom().as_str() == "v1" => {}
        other => panic!("PreState tag must be `v1`; got {other:?}"),
    }
}

/// Assert a term is `{Count, v2, {OldVsn, Extra}}` with Count=2, OldVsn="1",
/// Extra={extra, r3} -- the C BEAM golden PostState. This is the R3 gate: the
/// gen_server's state after the upgrade is structurally identical to C BEAM's.
fn assert_post_state(term: &Term) {
    let ReprView::Tuple(t) = term.view() else {
        panic!("PostState must be a 3-tuple {{Count, v2, {{OldVsn, Extra}}}}; got {term:?}");
    };
    assert_eq!(
        t.len(),
        3,
        "PostState must be a 3-tuple (the v2 code_change/3 shape); got {term:?}"
    );
    assert!(
        matches!(t[0].view(), ReprView::Int(2)),
        "PostState count must be carried over as 2; got {:?}",
        t[0]
    );
    match t[1].view() {
        ReprView::Atom(a) if a.atom().as_str() == "v2" => {}
        other => panic!("PostState tag must be flipped to `v2` by the upgrade; got {other:?}"),
    }
    // {OldVsn, Extra} -- proves code_change/3 fired with the relup's args.
    let ReprView::Tuple(cc) = t[2].view() else {
        panic!(
            "PostState code_change record must be a 2-tuple {{OldVsn, Extra}}; got {:?}",
            t[2]
        );
    };
    assert_eq!(
        cc.len(),
        2,
        "code_change record must be a 2-tuple; got {:?}",
        t[2]
    );
    // OldVsn = "1" -- the v1 module's -vsn("1"), an Erlang string (charlist).
    let old_vsn = collect_list(&cc[0]).expect("OldVsn must be a charlist string");
    let old_vsn_bytes: Vec<i64> = old_vsn
        .iter()
        .map(|c| match c.view() {
            ReprView::Int(i) => i,
            other => panic!("OldVsn charlist element must be an int; got {other:?}"),
        })
        .collect();
    assert_eq!(
        old_vsn_bytes,
        vec![b'1' as i64],
        "code_change OldVsn must be the v1 module's -vsn(\"1\") (charlist [49]); got {old_vsn_bytes:?}"
    );
    // Extra = {extra, r3} -- the relup's code_change Extra term.
    let ReprView::Tuple(extra) = cc[1].view() else {
        panic!("Extra must be the tuple {{extra, r3}}; got {:?}", cc[1]);
    };
    assert_eq!(
        extra.len(),
        2,
        "Extra must be a 2-tuple {{extra, r3}}; got {:?}",
        cc[1]
    );
    match (extra[0].view(), extra[1].view()) {
        (ReprView::Atom(a0), ReprView::Atom(a1))
            if a0.atom().as_str() == "extra" && a1.atom().as_str() == "r3" => {}
        other => panic!("Extra must be {{extra, r3}}; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// R3: a real relup upgrades a live supervised gen_server v1 -> v2 on DREAM,
/// and the post-upgrade gen_server state matches C BEAM.
#[test]
fn r3_install_release_gen_server_state_matches_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping r3_install_release_probe: mise OTP 29.0.1 not installed. \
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

    // ---- Stage the on-disk inputs the relup reads -------------------------
    // The relup's load_object_code instruction reads the v2 .beam from a real
    // lib dir via erl_prim_loader:read_file/1 (P1), and the driver reads the
    // committed relup via file:consult/1. Both must be real on-disk paths.
    let work = unique_tmpdir("r3-install-release");
    let v2_lib = work.join("r3_relup_app");
    let v2_ebin = v2_lib.join("ebin");
    std::fs::create_dir_all(&v2_ebin).expect("mkdir v2 ebin");
    // v2 server is the SAME module name (r3_relup_server) from the _v2 fixture.
    std::fs::write(
        v2_ebin.join("r3_relup_server.beam"),
        dreamvm_test_fixtures::fixture_bytes("r3_relup_server_v2"),
    )
    .expect("write v2 server beam");
    std::fs::write(
        v2_ebin.join("r3_relup_sup.beam"),
        dreamvm_test_fixtures::fixture_bytes("r3_relup_sup"),
    )
    .expect("write v2 sup beam");
    std::fs::write(
        v2_ebin.join("r3_relup_app.beam"),
        dreamvm_test_fixtures::fixture_bytes("r3_relup_app"),
    )
    .expect("write v2 app beam");
    // The committed relup, written to a real path for file:consult/1.
    let relup_path = work.join("relup");
    std::fs::write(&relup_path, dreamvm_test_fixtures::r3_relup_bytes()).expect("write relup");

    // The v1 app ebin on the code path so application:load/start can resolve +
    // load the v1 modules before the upgrade demotes them to old.
    let v1_ebin = work.join("v1_ebin");
    std::fs::create_dir_all(&v1_ebin).expect("mkdir v1 ebin");
    std::fs::write(
        v1_ebin.join("r3_relup_server.beam"),
        dreamvm_test_fixtures::fixture_bytes("r3_relup_server"),
    )
    .expect("write v1 server beam");
    std::fs::write(
        v1_ebin.join("r3_relup_sup.beam"),
        dreamvm_test_fixtures::fixture_bytes("r3_relup_sup"),
    )
    .expect("write v1 sup beam");
    std::fs::write(
        v1_ebin.join("r3_relup_app.beam"),
        dreamvm_test_fixtures::fixture_bytes("r3_relup_app"),
    )
    .expect("write v1 app beam");

    // ---- Boot the scheduler + kernel through the AC -----------------------
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(v1_ebin.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before the install_release probe");

    // ---- Preload the driver + the v1 app modules --------------------------
    // (release_handler_1 / sys / gen_server / supervisor / code autoload from
    // the OTP code path.)
    let driver_mod = preload_bytes(
        &mut sched,
        "r3_install_release_driver",
        dreamvm_test_fixtures::fixture_bytes("r3_install_release_driver"),
    );
    preload_bytes(
        &mut sched,
        "r3_relup_server",
        dreamvm_test_fixtures::fixture_bytes("r3_relup_server"),
    );
    preload_bytes(
        &mut sched,
        "r3_relup_sup",
        dreamvm_test_fixtures::fixture_bytes("r3_relup_sup"),
    );
    preload_bytes(
        &mut sched,
        "r3_relup_app",
        dreamvm_test_fixtures::fixture_bytes("r3_relup_app"),
    );

    // ---- Drive the relup --------------------------------------------------
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let relup_arg = OffHeapTerm::detach(&charlist_from_str(
        relup_path.to_str().expect("relup path utf8"),
    ));
    let lib_arg = OffHeapTerm::detach(&charlist_from_str(v2_lib.to_str().expect("lib path utf8")));

    let result: Result<OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("r3-install-release-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: vec![relup_arg.as_term().clone(), lib_arg.as_term().clone()],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry).map(|term| OffHeapTerm::detach(&term))
            })
            .expect("spawn r3-install-release probe thread")
            .join()
            .expect("r3-install-release probe thread panicked")
    });

    let value = result
        .unwrap_or_else(|e| {
            let _ = std::fs::remove_dir_all(&work);
            panic!(
                "r3_install_release_probe: the driver did not return cleanly.\n\
             The driver crashes with a badmatch on ANY relup divergence: a suspend \
             that found no supervised procs (get_supervised_procs returned []), a \
             load that did not demote v1 to old, a code_change that did not fire \
             with the right (OldVsn, Extra), a wrong post-upgrade state shape, or a \
             server that stopped answering after resume.\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace."
            )
        })
        .into_term();

    // ---- Assert the differential gate -------------------------------------
    // Driver returns {pass, PreState, PostState, {ok, Unpurged}}.
    let ReprView::Tuple(top) = value.view() else {
        let _ = std::fs::remove_dir_all(&work);
        panic!("driver must return a {{pass, Pre, Post, Eval}} 4-tuple; got {value:?}");
    };
    assert_eq!(
        top.len(),
        4,
        "driver result must be a 4-tuple; got {value:?}"
    );
    match top[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!(
            "driver result tag must be `pass` (any relup divergence crashes the \
             driver instead); got {other:?}"
        ),
    }
    // PreState == {2, v1}; PostState == {2, v2, {"1", {extra, r3}}} -- the gate.
    assert_pre_state(&top[1]);
    assert_post_state(&top[2]);
    // EvalResult == {ok, Unpurged} (clean eval_script/5 result).
    let ReprView::Tuple(eval) = top[3].view() else {
        let _ = std::fs::remove_dir_all(&work);
        panic!(
            "EvalResult must be the tuple {{ok, Unpurged}}; got {:?}",
            top[3]
        );
    };
    assert_eq!(
        eval.len(),
        2,
        "EvalResult must be a 2-tuple; got {:?}",
        top[3]
    );
    match eval[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!("EvalResult tag must be `ok`; got {other:?}"),
    }
    assert!(
        collect_list(&eval[1]).is_some(),
        "EvalResult unpurged must be a proper list; got {:?}",
        eval[1]
    );

    // ---- Observe the RELEASES registry via erly-release (consumes E1) ------
    // R3 only observes the registry shape; the byte transition is R4's gate.
    let releases = erly_release::parse_releases(dreamvm_test_fixtures::r3_releases_bytes())
        .expect("committed RELEASES must parse via erly-release");
    assert_eq!(
        releases.len(),
        2,
        "RELEASES must record both the v1 and v2 releases; got {releases:?}"
    );
    let v1 = &releases[0];
    let v2 = &releases[1];
    assert_eq!(v1.vsn, "1", "first release must be v1");
    assert_eq!(
        v1.status,
        ReleaseStatus::Permanent,
        "v1 release must be `permanent` (the running boot-default)"
    );
    assert_eq!(v2.vsn, "2", "second release must be v2");
    assert_eq!(
        v2.status,
        ReleaseStatus::Unpacked,
        "v2 release must be `unpacked` (the pre-install state; R4 promotes it to \
         current/permanent)"
    );
    assert!(
        v2.libs
            .iter()
            .any(|l| l.lib.as_str() == "r3_relup_app" && l.vsn == "2"),
        "v2 release libs must record r3_relup_app-2; got {:?}",
        v2.libs
    );

    let _ = std::fs::remove_dir_all(&work);
}
