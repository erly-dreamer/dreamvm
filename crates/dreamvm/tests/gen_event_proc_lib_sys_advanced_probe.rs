//! gen_event / proc_lib / sys ADVANCED differential probe (v0.6 sweep).
//!
//! These three OTP stdlib modules run as bytecode on DREAM; their advanced
//! callback / introspection semantics route into DREAM's process, signal, and
//! introspection BIFs. Phoenix and the OTP behaviour stack lean on all three.
//! This probe drives the advanced surface the existing `gen_event_probe` and
//! `r2_sys_chain_probe` do not cover, each via a real `.beam` fixture compiled
//! from `.erl` against the mise-pinned OTP 29.0.1.
//!
//! Each driver is self-asserting (returns `ok` on full success; any divergence
//! is a `badmatch` crash that surfaces here as an abnormal exit). The driver
//! was independently confirmed to return `ok` on C BEAM (OTP 29.0.1), so a
//! DREAM `ok` is the differential pass (ADR 0008).
//!
//! Surfaces:
//!
//! | Driver                  | Advanced surface proved                         |
//! |-------------------------|-------------------------------------------------|
//! | `ge_sup_driver`         | add_sup_handler -> {gen_event_EXIT, H, Reason}; |
//! |                         | handler-crash isolation; manager survives;      |
//! |                         | remove_handler return form                      |
//! | `proc_lib_adv_driver`   | $ancestors / $initial_call seeding;             |
//! |                         | initial_call/1; translate_initial_call/1 (incl. |
//! |                         | gen_server -> user module); init_ack handshake; |
//! |                         | proc_lib:format/1 crash-report path             |
//! | `sys_adv_driver`        | replace_state/2; statistics/2,3; log/2,3;       |
//! |                         | get_state/2; get_status/2; no_debug/1           |
//! | `proc_lib_ext_driver`   | start/3 init-failure; start/4 timeout;          |
//! |                         | set_label/get_label (self + cross-process);      |
//! |                         | hibernate/3; stop/1                              |
//! | `gen_call_error_driver` | gen:call/4 noproc exit; gen:call/4 timeout exit |
//! | `supervisor_bridge_     | supervisor_bridge:start_link/2; bridge child    |
//!    driver`               | in which_children; bridge process alive          |
//!
//! Skips cleanly when OTP 29.0.1 is not installed (the same convention as the
//! sibling probes).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_process::ExitReason;
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{OffHeapTerm, ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers (same shape as gen_event_probe.rs / r2_sys_chain_probe.rs)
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

/// Load a module from raw bytes and register it; return the lowered module so
/// the caller can spawn its entry point.
fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    struct L<'a>(&'a AtomTable);
    impl AtomLowerer for L<'_> {
        fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(a.as_str()).expect("atom table cap")
        }
    }
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &L(sched.atom_table()), &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module.clone()));
    module
}

/// Drive the scheduler until `entry` exits. The advanced surfaces park
/// processes in selective-receive on every gen:call / sys round-trip, and the
/// proc_lib path also parks on `receive ... after N` timers (proc_lib:spawn +
/// the init_ack handshake). `expire_timers` fires those on the first slot at or
/// after the deadline (wall-clock `now_ms`), so on a `Drained` slot we must let
/// real time reach the nearest pending timer rather than spin-failing: park on
/// `next_timer_deadline` (bounded) and retry. Only a persistent `Drained` with
/// NO pending timer is a genuine deadlock (a process never answered a request).
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_idle_drains = 0;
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
                match sched.process_table_mut().next_timer_deadline() {
                    Some(_deadline) => {
                        // A timer is pending: a process is parked on `receive
                        // after N`. `expire_timers` fires it on the first slot
                        // at or after its wall-clock deadline, so let real time
                        // advance (bounded) and retry. This is not a deadlock --
                        // reset the idle counter.
                        consecutive_idle_drains = 0;
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    None => {
                        // No timer pending and the run queue is empty: a real
                        // round-trip deadlocked.
                        consecutive_idle_drains += 1;
                        if consecutive_idle_drains > 50 {
                            return Err("scheduler drained repeatedly with no \
                                        pending timer: a round-trip deadlocked \
                                        (a process never answered a request)"
                                .into());
                        }
                    }
                }
            }
            _ => consecutive_idle_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 2000000 slots".into())
}

/// Boot the OTP code path + the named fixtures, spawn `driver:run/0`, and run
/// it to exit. `fixtures` lists `(label, register_entry?)` -- only the first is
/// spawned; the rest are preloaded so they autoload by module name.
fn run_driver(driver: &str, extra_fixtures: &[&str]) -> Result<Term, String> {
    let otp_root = mise_otp_root().ok_or("skip")?;
    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // The sys / proc_lib paths emit log events through logger; seed the logger
    // ETS table so logger_config:get/2 succeeds without a live logger_server
    // (same seeding as r2_sys_chain_probe).
    sched.init_otp_logger_ets();

    let driver_mod = preload_bytes(
        &mut sched,
        driver,
        dreamvm_test_fixtures::fixture_bytes(driver),
    );
    for f in extra_fixtures {
        preload_bytes(&mut sched, f, dreamvm_test_fixtures::fixture_bytes(f));
    }

    let run_fn = sched.atom_table().intern("run").expect("intern run");

    std::thread::scope(|s| {
        std::thread::Builder::new()
            .name(format!("{driver}-probe"))
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: vec![],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry).map(|term| OffHeapTerm::detach(&term))
            })
            .expect("spawn probe thread")
            .join()
            .expect("probe thread panicked")
    })
    .map(OffHeapTerm::into_term)
}

/// Assert the driver returned the bare atom `ok` (its self-asserting success
/// value); any divergence crashed the driver and is reported instead.
fn assert_ok(driver: &str, result: Result<Term, String>, surface: &str) {
    let value = result.unwrap_or_else(|e| {
        panic!(
            "{driver}: driver did not return cleanly.\n\
             It crashes with a badmatch on ANY divergence in: {surface}\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace."
        )
    });
    match value.view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!("{driver}: expected `ok`, got {other:?} ({value:?})"),
    }
}

// ---------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------

/// gen_event supervised-handler crash: add_sup_handler delivers
/// {gen_event_EXIT, Handler, Reason} on crash; a sibling plain handler is
/// isolated and survives; the manager stays alive; remove_handler removes.
#[test]
fn gen_event_sup_handler_crash_isolation() {
    match run_driver("ge_sup_driver", &[]) {
        Err(e) if e == "skip" => {
            eprintln!("skipping ge_sup_driver: mise OTP 29.0.1 not installed.");
        }
        r => assert_ok(
            "ge_sup_driver",
            r,
            "add_sup_handler gen_event_EXIT / handler-crash isolation / \
             manager survival / remove_handler return form",
        ),
    }
}

/// proc_lib advanced: $ancestors / $initial_call seeding, initial_call/1,
/// translate_initial_call/1 (incl. gen_server -> user module), init_ack
/// handshake, and the proc_lib:format/1 crash-report path.
#[test]
fn proc_lib_ancestors_initial_call_crash_report() {
    match run_driver("proc_lib_adv_driver", &["sys_adv_srv"]) {
        Err(e) if e == "skip" => {
            eprintln!("skipping proc_lib_adv_driver: mise OTP 29.0.1 not installed.");
        }
        r => assert_ok(
            "proc_lib_adv_driver",
            r,
            "$ancestors / $initial_call seeding / initial_call/1 / \
             translate_initial_call/1 / init_ack / proc_lib:format crash report",
        ),
    }
}

/// sys advanced introspection: replace_state/2, statistics/2,3, log/2,3,
/// get_state/2, get_status/2, no_debug/1 over a real gen_server.
#[test]
fn sys_advanced_introspection_round_trip() {
    match run_driver("sys_adv_driver", &["sys_adv_srv"]) {
        Err(e) if e == "skip" => {
            eprintln!("skipping sys_adv_driver: mise OTP 29.0.1 not installed.");
        }
        r => assert_ok(
            "sys_adv_driver",
            r,
            "replace_state / statistics / log / get_state-2 / get_status-2 / no_debug",
        ),
    }
}

/// proc_lib extended: start/3 init failure, start/4 timeout, set_label/get_label
/// (self + cross-process), hibernate/3, and stop/1 on a gen_server.
///
/// OTP-confirmed: all six surfaces produce the expected values on OTP 29.0.1.
#[test]
fn proc_lib_extended_surfaces() {
    match run_driver("proc_lib_ext_driver", &["proc_lib_ext_gs"]) {
        Err(e) if e == "skip" => {
            eprintln!("skipping proc_lib_ext_driver: mise OTP 29.0.1 not installed.");
        }
        r => assert_ok(
            "proc_lib_ext_driver",
            r,
            "start/3 init-failure / start/4 timeout / set_label+get_label (self+cross) \
             / hibernate/3 / stop/1",
        ),
    }
}

/// gen:call/4 error shapes: noproc and timeout both raise exit/1 with the
/// correct reason atom.
///
/// OTP-confirmed: noproc -> exit(noproc), timeout -> exit(timeout) on OTP 29.0.1.
#[test]
fn gen_call_error_shapes() {
    match run_driver("gen_call_error_driver", &[]) {
        Err(e) if e == "skip" => {
            eprintln!("skipping gen_call_error_driver: mise OTP 29.0.1 not installed.");
        }
        r => assert_ok(
            "gen_call_error_driver",
            r,
            "gen:call/4 noproc exit / gen:call/4 timeout exit",
        ),
    }
}

/// supervisor_bridge:start_link/2: bridge a non-OTP plain process under a
/// one_for_one supervisor; verify the bridge child appears in which_children
/// as a live supervisor-type child.
///
/// OTP-confirmed: supervisor_bridge works correctly on OTP 29.0.1.
#[test]
fn supervisor_bridge_plain_process() {
    match run_driver("supervisor_bridge_driver", &["sb_bridge_cb"]) {
        Err(e) if e == "skip" => {
            eprintln!("skipping supervisor_bridge_driver: mise OTP 29.0.1 not installed.");
        }
        r => assert_ok(
            "supervisor_bridge_driver",
            r,
            "supervisor_bridge:start_link/2 / which_children bridge entry / bridge alive",
        ),
    }
}
