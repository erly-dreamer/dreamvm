//! v0.5 Phase 3: the empirical-loop instrument.
//!
//! Phase 3's working model is "boot -> observe next `undef` -> implement ->
//! repeat" (`docs/process/plan.md`). This integration test is the instrument:
//! it drives the OTP-path `BootExecutor` against the selected OTP
//! 28.3 kernel modules on disk so each empirical-loop iteration names its own
//! next target.
//!
//! The Phase 3 goal (per plan.md "Phase 3 -- OTP kernel/stdlib boot") is
//! `application:ensure_all_started(kernel)` with the controller marking
//! kernel `running`. The test asserts that end state; while iterations remain
//! it surfaces the current blocker via the panic message so the next commit's
//! fix is named in the test diff.
//!
//! ## On the regular gate
//!
//! Phase 3 closed when `application:ensure_all_started(kernel)` returned
//! `{ok, _}` with the controller marking kernel `running`; the `#[ignore]`
//! attribute was dropped in the same commit and the probe now runs on the
//! regular `just preflight` gate. A regression that breaks kernel boot
//! fires here loudly. The diagnostic envelope below stays useful when a
//! future BIF / dispatch change regresses the boot:
//!
//! ```sh
//! DREAMVM_TRACE_DISPATCH=1 cargo test -p dreamvm --test phase3_otp_boot \
//!   -- --nocapture
//! ```
//!
//! ## Why a single-iteration test (not a full start.boot walk)
//!
//! Running a real OTP `start.boot` end-to-end means primLoading ~200
//! modules and applying `application:start_boot(kernel/stdlib)` plus
//! `c:erlangrc/0` -- every one of those is a potential first-undef site. A
//! single-apply probe surfaces exactly one blocker per iteration, in
//! dependency order, which is what the empirical loop wants. The start.boot
//! walk is the Phase 5 verification gate, not a Phase 3 instrument.
//!
//! ## Skipped when OTP is unavailable
//!
//! Set `DREAM_OTP_ROOT` or put `erl` on `PATH`. When neither is available, the
//! test prints a notice and returns cleanly.

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "phase3_iter".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// Phase 3 probe: drive `application:ensure_all_started(kernel)` through the
/// OTP-path boot executor and verify the controller actually marked kernel as
/// running afterwards. Until the empirical loop reaches its goal, this panics
/// with the current iteration's surface.
///
/// **Iteration churn moves faster than this docstring.** The authoritative
/// current surface lives in `docs/process/plan.md` *Now* (and the prior
/// surfaces in *Last completed* + the git log). The probe's panic messages
/// distinguish the two failure modes the empirical loop can reach:
///
/// - Apply *crashed* (BootExecutor returned `Err`): the boot driver raised
///   an exception that didn't unwind cleanly to the controller. The error
///   string + stacktrace (now populated since the iter-12 undef-MFA fix)
///   names the failing M:F/A.
/// - Apply *returned normally* but `is_running("kernel") == false`: the body
///   returned an error term (e.g. `{error, {bad_config, _}}`) without
///   crashing. Re-run with `DREAMVM_TRACE_DISPATCH=1` and read the dispatch
///   trace tail to name the next BIF/call gap.
///
/// When `is_running("kernel")` flips green, drop the `#[ignore]` attribute
/// in the same commit and Phase 3 joins the regular gate.
///
/// OTP 29.0.1 regression (tracked in backlog.md): `prim_tty` now calls
/// `erlang:load_nif/2` at startup; DREAM's NIF loader returns `{error,
/// notsup}` because it does not support native shared-library NIFs. The
/// kernel supervisor catches the crash, `standard_error_sup` terminates, and
/// the kernel boot fails before reaching `inet_db:start_link`. Re-enable
/// once DREAM handles the `prim_tty` load_nif gracefully (e.g. stub NIF
/// return, skip-nif-load path, or a prim_tty native shim).
#[test]

fn phase3_application_ensure_all_started_kernel() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping OTP boot probe: no OTP installation available");
        return;
    };

    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Chain A #36 keystone: drive the OTP-faithful kernelProcess boot. The
    // synthesized `kernelProcess(application_controller, start, [PackedKernel])`
    // directive starts the real OTP `application_controller.beam` gen_server
    // (per `kernel/src/application_controller.erl:198`), which owns `ac_tab`
    // and answers `application:ensure_all_started/1`. Without this directive
    // there is no AC to start kernel.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for phase3 boot");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let script = make_script(vec![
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
            args: vec![erly_etf::Term::Atom(atom("kernel"))],
        }),
    ]);

    let outcome = BootExecutor::new(&mut sched).run(&script);

    if let Err(e) = outcome {
        panic!("phase3 probe: apply crashed (run with DREAMVM_TRACE_DISPATCH=1 for trace):\n  {e}");
    }

    // The apply returning normally is necessary but not sufficient: the body
    // might have returned an error term like `{error, {kernel, ...}}` without
    // crashing. With the Rust-AC intercept retired (Chain A #36 item 4), the
    // running check goes via `ac_tab` lookup of `{application_master, kernel}`
    // (OTP `application_controller.erl:462`), matching how the real AC tracks
    // running apps.
    assert!(
        sched.is_application_running("kernel"),
        "phase3 probe: apply returned normally but kernel is NOT running \
         per `ac_tab` lookup of {{application_master, kernel}}. \
         Re-run with DREAMVM_TRACE_DISPATCH=1 and inspect the dispatch trace."
    );
}
