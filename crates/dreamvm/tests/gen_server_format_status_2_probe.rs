//! Legacy `format_status/2` (arity-2) `sys:get_status` probe (vs OTP 29.0.1).
//!
//! ## What this proves
//!
//! The advanced sys sweeps (gss composed, g6 gen_statem) already prove the
//! OTP 27+ map-form `format_status/1` override fires through `sys:get_status`.
//! This probe closes the remaining leg: the DEPRECATED-but-still-dispatched
//! `format_status/2` (arity 2). A callback module that exports ONLY
//! `format_status/2` (not `/1`) drives the `{false, true}` branch of
//! `gen:format_status/4` (lib/stdlib/src/gen.erl:768) --
//! `Mod:format_status(Opt, [PDict, State])` -- whose return is spliced into the
//! `sys:get_status` Misc section as `'$status'`
//! (lib/stdlib/src/gen_server.erl:3081, the `#{ '$status' := S }` arm).
//!
//! The whole path is OTP bytecode on DREAM's substrate: `sys:get_status` sends
//! `{system, From, get_status}`, `gen_server` routes to its `system_get_state`
//! / `format_status`, `erlang:function_exported/2` selects the `/2` callback,
//! the dynamic `Mod:format_status/2` apply runs, and `gen:reply` answers over
//! the monitored `gen:call`. DREAM ships none of `sys` / `gen` / `gen_server` --
//! they load from the OTP code path.
//!
//! ## Differential oracle (ADR 0008)
//!
//! `gss_fs2_driver:run/0` was run on the pinned C BEAM (OTP 29.0.1) first; its
//! `sys:get_state` / `sys:replace_state` values and the `format_status/2`-
//! scrubbed `sys:get_status` state (`secret => 'GONE'`, `n => 2`) are frozen as
//! self-assertions. OTP ground truth (escript oracle):
//!
//! ```text
//! {status,<0.84.0>,{module,gen_server},
//!  [[{'$initial_call',...},{'$ancestors',[...]}],running,<0.10.0>,[],
//!   [{header,"Status for generic server <0.84.0>"},
//!    {data,[{"Status",running},{"Parent",<0.10.0>},{"Logged events",[]}]},
//!    {data,[{"State",#{secret => 'GONE',n => 2}}]}]]}
//! ```
//!
//! The driver returns the bare atom `pass` only when DREAM reproduces that
//! `format_status/2`-customized status; ANY divergence (the `/2` callback not
//! invoked, the wrong status-tuple shape, an unscrubbed secret) crashes the
//! driver with a `badmatch` naming the failed step.
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_process::ExitReason;
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{OffHeapTerm, ReprView, Term};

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

/// Drive the scheduler until `entry` exits. The gen:call monitor-wait and the
/// `{system, From, Msg}` round-trip park the driver in selective receives, so
/// tolerate transient `Drained` (sleeping so any backing timers advance) and
/// turn sustained no-progress into a failure rather than a wedge.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..5_000_000 {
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
                if consecutive_drains > 2000 {
                    return Err(
                        "scheduler drained repeatedly without forward progress: the \
                                {system, From, get_status} request never got a reply"
                            .into(),
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 5000000 slots".into())
}

/// A gen_server exporting ONLY `format_status/2` reproduces OTP 29.0.1's
/// `format_status/2`-customized `sys:get_status`, so the driver returns `pass`.
#[test]
fn gen_server_legacy_format_status_2_customizes_get_status() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping gen_server_format_status_2_probe: mise OTP 29.0.1 not installed. \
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

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // The sys-message / get_status path can emit log events through
    // logger:log_allowed/4 -> logger_config:get/2 (ets:lookup); seed the table
    // so that lookup does not raise badarg without a live logger_server.
    sched.init_otp_logger_ets();

    let driver_mod = preload_bytes(
        &mut sched,
        "gss_fs2_driver",
        dreamvm_test_fixtures::fixture_bytes("gss_fs2_driver"),
    );
    preload_bytes(
        &mut sched,
        "gss_fs2_worker",
        dreamvm_test_fixtures::fixture_bytes("gss_fs2_worker"),
    );

    let run_fn = sched.atom_table().intern("run").expect("intern run");

    let result: Result<OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("fs2-probe".into())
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
            .expect("spawn fs2-probe thread")
            .join()
            .expect("fs2-probe thread panicked")
    });

    let value = result
        .unwrap_or_else(|e| {
            panic!(
                "gen_server_format_status_2_probe: the driver did not return cleanly.\n\
             It crashes with a badmatch naming the failed step on ANY divergence \
             from OTP 29.0.1: the legacy format_status/2 callback not invoked, a \
             wrong sys:get_status status-tuple shape, or an unscrubbed secret in \
             the reported state.\n\
             First failure:\n  {e}"
            )
        })
        .into_term();

    match value.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!(
            "driver must return `pass` (format_status/2 customized get_status to \
             match OTP 29.0.1); got {other:?}"
        ),
    }
}
