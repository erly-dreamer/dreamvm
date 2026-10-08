//! v0.5 Phase 4: the empirical-loop instrument for the Elixir + `:logger`
//! boot leg.
//!
//! Phase 4 picks up where Phase 3 closed: kernel is `running`, and the next
//! gate is `application:ensure_all_started(elixir)` plus a `:logger`
//! handler-chain check. The model is the same `boot -> observe next blocker ->
//! implement -> repeat` loop (`docs/process/plan.md`). This integration test
//! is the Phase 4 instrument: it drives the OTP-path `BootExecutor` against
//! the selected OTP kernel and Elixir installation so each iteration names
//! its own next target.
//!
//! Goal: `application:ensure_all_started(elixir)` returns `{ok, _}` and the
//! controller marks `elixir` as `running`. The same probe will subsequently
//! drive a `:logger` handler-chain check once the Elixir leg is green (the
//! known landmine: `logger:macro_log` short-circuits the OTP handler chain;
//! see `docs/process/backlog.md` *Known bugs (latent)*).
//!
//! ## Probe history
//!
//! Closed at iter 53: cross-module-closure dispatch fixed
//! (`op_call_fun` / `op_call_fun2` now resolve the closure's `fun_label`
//! against `closure.module` rather than the caller's `cur_module`), plus
//! `binary_to_atom/{1,2}` + `atom_to_binary/{1,2}` BIFs. The probe joins
//! the regular gate; a regression that breaks the elixir / `:logger` boot
//! lights up on `cargo test -p dreamvm`.
//!
//! ## Skipped when the toolchain is unavailable
//!
//! Discovery uses the configured roots or executables on `PATH`. When either
//! toolchain is unavailable, the test prints a notice and returns cleanly.

mod support;

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_symbols::Atom;

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn elixir_root() -> Option<PathBuf> {
    support::elixir_root(file!())
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
}

/// Collect the per-app ebin dirs under Elixir's `lib/`. Elixir layouts
/// `<elixir_root>/lib/<app>/ebin/` for each of {elixir, eex, ex_unit, iex,
/// logger, mix}; the `.app` files live alongside the `.beam`s. We add them
/// all so `application:load(elixir)` finds the `.app`.
fn collect_elixir_ebin_dirs(elixir_root: &Path) -> Vec<PathBuf> {
    support::elixir_ebin_dirs(elixir_root)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "phase4_iter".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// Phase 4 probe: drive `application:ensure_all_started(elixir)` through the
/// OTP-path boot executor and verify the controller actually marked elixir
/// as running afterwards. Until the empirical loop reaches its goal, this
/// panics with the current iteration's surface.
///
/// The authoritative current surface lives in `docs/process/plan.md` *Now*.
///
/// OTP 29.0.1 regression (same as phase3): `prim_tty` now calls
/// `erlang:load_nif/2`; DREAM returns `{error, notsup}` causing kernel boot
/// failure. Re-enable once prim_tty NIF handling is addressed (backlog.md).
#[test]
fn phase4_application_ensure_all_started_elixir() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let mut ebins = collect_otp_ebin_dirs(&otp_root);
    ebins.extend(collect_elixir_ebin_dirs(&elixir_root));
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {} + {}",
        otp_root.display(),
        elixir_root.display()
    );

    // Chain A #36 keystone: with the real OTP AC now driving boot, the
    // boot-driver process recurses deeper through apply_fun than the prior
    // Rust-AC intercept path. Run on a scoped thread with the larger
    // BEAM_INTERP_STACK_SIZE (matches the phase6.3 pattern); the default
    // 8 MiB OS stack overflows during Inspect.Algebra recursion through
    // apply_fun (see `BEAM_INTERP_STACK_SIZE` doc + backlog
    // *BEAM-compat bugs (substantial substrate)*).
    let (outcome, elixir_running, logger_running) = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("phase4-bootexec".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
                    .expect("qualified test VM clock");
                for ebin in &ebins {
                    sched.code_path_mut().add_pathz(ebin.clone());
                }
                let atoms = sched.arc_atom_table();
                let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
                    .expect("kernel.app must be on the code path for phase4 boot");
                let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
                    .expect("pack the validated kernel application descriptor");
                let mut instructions = vec![BootInstruction::KernelProcess(KernelProcessEntry {
                    name: atom("application_controller"),
                    module: atom("application_controller"),
                    function: atom("start"),
                    args: vec![packed_kernel],
                })];
                instructions.extend(dreamvm_logging::make_logger_preamble(true));
                for application in ["kernel", "elixir", "logger"] {
                    instructions.push(BootInstruction::Apply(ApplyEntry {
                        module: atom("application"),
                        function: atom("ensure_all_started"),
                        args: vec![erly_etf::Term::Atom(atom(application))],
                    }));
                }
                instructions.push(BootInstruction::Apply(ApplyEntry {
                    module: atom("logger"),
                    function: atom("log"),
                    args: vec![
                        erly_etf::Term::Atom(atom("info")),
                        erly_etf::Term::Binary(
                            b"phase4 probe: logger handler chain check".to_vec(),
                        ),
                    ],
                }));
                let outcome = BootExecutor::new(&mut sched).run(&make_script(instructions));
                let (elixir_running, logger_running) = if outcome.is_ok() {
                    (
                        sched.is_application_running("elixir"),
                        sched.is_application_running("logger"),
                    )
                } else {
                    (false, false)
                };
                (outcome, elixir_running, logger_running)
            })
            .expect("spawn phase4 boot driver thread")
            .join()
            .expect("phase4 boot driver thread panicked")
    });

    if let Err(e) = outcome {
        panic!("phase4 probe: apply crashed (run with DREAMVM_TRACE_DISPATCH=1 for trace):\n  {e}");
    }

    // Chain A #36 item 4: running checks via `ac_tab` lookup of
    // `{application_master, AppName}` (OTP `application_controller.erl:462`).
    assert!(
        elixir_running,
        "phase4 probe: apply returned normally but elixir is NOT running \
         per `ac_tab` lookup. Re-run with DREAMVM_TRACE_DISPATCH=1 to see the \
         dispatch trace."
    );
    assert!(
        logger_running,
        "phase4 probe: elixir runs but `:logger` is NOT running per `ac_tab` \
         lookup. Re-run with DREAMVM_TRACE_DISPATCH=1 to see the boot surface."
    );
}
