//! R5a distributed-application boot-time placement probe.
//!
//! # What this proves (when green)
//!
//! `dreamvm_dist_ac` implements the OTP boot-time placement rule for a
//! `{distributed, App, [Nodes]}` application: the app starts on the PRIMARY node
//! only -- the first reachable node in the configured list -- and is left
//! loaded-but-not-running on a standby node.
//!
//! The probe drives the REAL `application_controller.beam` (no mock VM, ADR
//! 0008): it boots the AC + kernel, preloads the `r5_dist_app` application and a
//! driver, and runs the driver in two modes:
//!
//!   * `primary` -- the node list is `[node() | _]`. dist_ac (registered as the
//!     app's controller via the simplified `dist_take_control`) replies
//!     `start_it`, the AC runs `r5_dist_app:start/2`, the supervisor registers,
//!     and the app appears in `application:which_applications/0`.
//!   * `standby` -- the node list contains no reachable node. dist_ac's
//!     simplified `find_start_node` returns `not_started`, dist_ac replies
//!     `not_started`, the callback never runs, the supervisor stays unbound, and
//!     the app is absent from `which_applications/0`.
//!
//! Both branches ride the real AC <-> dist_ac protocol
//! (`{ac_start_application_req, App}` / `{ac_start_application_reply, App, _}`),
//! so this is a conformance proof of the placement seam, not a stubbed assertion.
//!
//! # The OTP rule matched (verified against source)
//!
//! `dist_ac.erl:1067` `find_start_node/4` walks the configured node list in
//! order and returns the first node in `AllNodes` (reachable + permitted).
//! DREAM's simplified form (no weight tie-break, no `global:trans`, every
//! configured node treated as permitted) picks the first node that is `node()`
//! or a connected peer. When that node is local, dist_ac tells the AC `start_it`
//! (OTP `application_controller.erl:1101`); otherwise the app stays loaded-only
//! on the standby node (OTP `:1109`).
//!
//! # Scope (R5a vs R5b)
//!
//! This is the single-node, in-VM placement proof. The full 2-daemon
//! differential against C BEAM (`application:which_applications/0` listing the
//! app on n1 only) is R5b, tracked in
//! `docs/design/release-handling-and-dist-applications.md`.
//!
//! # Skips cleanly when OTP 29.0.1 is not installed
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
use dreamvm_term::{ReprView, Term};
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
        name: "r5_dist_app_placement_kernel_boot".into(),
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

/// Drive the scheduler until `entry` exits. The driver runs an AC app boot +
/// gen_server/supervisor start handshakes, so processes park in receive-wait;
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
                    return Err("scheduler drained repeatedly: the placement driver \
                                deadlocked (dist_ac never replied to the AC's \
                                ac_start_application_req)"
                        .into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 2000000 slots".into())
}

/// Decode the driver's `{placement, Running, SupRegistered, StartRes}` result.
/// Returns `(running, sup_registered)`; the `StartRes` tail is asserted to be
/// `ok` (a failed callback would surface as `{error, _}`).
fn decode_placement(value: &Term) -> (bool, bool) {
    let ReprView::Tuple(t) = value.view() else {
        panic!(
            "driver must return a {{placement, Running, SupRegistered, StartRes}} \
             4-tuple; got {value:?}"
        );
    };
    assert_eq!(
        t.len(),
        4,
        "placement result must be a 4-tuple; got {value:?}"
    );
    match t[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "placement" => {}
        other => panic!("placement result tag must be `placement`; got {other:?}"),
    }
    // StartRes must be `ok`: application:start returns ok both when the app is
    // started locally (primary) and when it is left loaded-not-running (standby,
    // dist_ac replied not_started -> AC marks it started, OTP :1109). An
    // `{error, _}` here means the callback crashed, not a placement decision.
    match t[3].view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!("application:start must return ok; got {other:?}"),
    }
    let as_bool = |term: &Term, what: &str| match term.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => true,
        ReprView::Atom(a) if a.atom().as_str() == "false" => false,
        other => panic!("{what} must be a boolean atom; got {other:?}"),
    };
    (as_bool(&t[1], "Running"), as_bool(&t[2], "SupRegistered"))
}

/// Boot the real AC + kernel, preload the R5 app + driver, and run the driver
/// in `mode` (`primary` or `standby`). Returns `(running, sup_registered)`.
fn run_placement(otp_ebins: &[PathBuf], mode: &str) -> (bool, bool) {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in otp_ebins {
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
        .expect("kernel boot must succeed before the placement probe");

    // Preload the driver + the R5 app modules. dreamvm_dist_ac is auto-preloaded
    // by Scheduler::new (a dreamvm-sched embedded fixture).
    let driver_mod = preload_bytes(
        &mut sched,
        "r5_dist_app_driver",
        dreamvm_test_fixtures::fixture_bytes("r5_dist_app_driver"),
    );
    preload_bytes(
        &mut sched,
        "r5_dist_app",
        dreamvm_test_fixtures::fixture_bytes("r5_dist_app"),
    );
    preload_bytes(
        &mut sched,
        "r5_dist_app_sup",
        dreamvm_test_fixtures::fixture_bytes("r5_dist_app_sup"),
    );
    preload_bytes(
        &mut sched,
        "r5_dist_app_server",
        dreamvm_test_fixtures::fixture_bytes("r5_dist_app_server"),
    );

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let mode_atom = Term::atom_indexed(sched.atom_table().intern(mode).expect("intern mode"));

    let mode_atom = dreamvm_term::OffHeapTerm::detach(&mode_atom);
    let result: Result<dreamvm_term::OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name(format!("r5-placement-{mode}"))
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: vec![mode_atom.into_term()],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry)
                    .map(|term| dreamvm_term::OffHeapTerm::detach(&term))
            })
            .expect("spawn r5-placement probe thread")
            .join()
            .expect("r5-placement probe thread panicked")
    });
    let result = result.map(|term| term.into_term());

    let value = result.unwrap_or_else(|e| {
        panic!(
            "r5_dist_app_placement_probe ({mode}): the driver did not return cleanly.\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace."
        )
    });
    decode_placement(&value)
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// R5a: dist_ac starts a `{distributed, ...}` app on the primary node and leaves
/// it loaded-not-running on a standby node, through the real AC.
#[test]
fn r5_dist_app_placement_primary_starts_standby_does_not() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping r5_dist_app_placement_probe: mise OTP 29.0.1 not installed. \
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

    // Primary: the local node is the head of the node list -> the app starts.
    let (running_primary, sup_primary) = run_placement(&otp_ebins, "primary");
    assert!(
        running_primary,
        "primary node: r5_dist_app must be in which_applications/0 \
         (dist_ac replied start_it because node() is the first reachable node)"
    );
    assert!(
        sup_primary,
        "primary node: r5_dist_app_sup must be registered (the start/2 callback ran)"
    );

    // Standby: no reachable node in the list -> the app stays loaded-not-running.
    let (running_standby, sup_standby) = run_placement(&otp_ebins, "standby");
    assert!(
        !running_standby,
        "standby node: r5_dist_app must NOT be in which_applications/0 \
         (dist_ac replied not_started because no listed node is reachable)"
    );
    assert!(
        !sup_standby,
        "standby node: r5_dist_app_sup must NOT be registered (start/2 never ran)"
    );
}
