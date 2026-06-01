//! v0.5 Phase 3: the empirical-loop instrument.
//!
//! Phase 3's working model is "boot -> observe next `undef` -> implement ->
//! repeat" (`docs/process/plan.md`). This integration test is the instrument:
//! it drives the OTP-path `BootExecutor` against the real `mise`-pinned OTP
//! 28.3 kernel modules on disk so each empirical-loop iteration names its own
//! next target.
//!
//! The Phase 3 goal (per plan.md "Phase 3 -- OTP kernel/stdlib boot") is
//! `application:ensure_all_started(kernel)` with the controller marking
//! kernel `running`. The test asserts that end state; while iterations remain
//! it surfaces the current blocker via the panic message so the next commit's
//! fix is named in the test diff.
//!
//! ## Why `#[ignore]`d
//!
//! Until the empirical loop reaches its goal, the probe fails by design --
//! that's the entire point of a probe. Marking it `#[ignore]` keeps `just
//! preflight` green while the instrument is committed and addressable:
//!
//! ```sh
//! DREAMVM_TRACE_DISPATCH=1 cargo test -p dreamvm --test phase3_otp_boot \
//!   -- --ignored --nocapture
//! ```
//!
//! When the last iteration lands the assertion goes green; the `#[ignore]`
//! attribute is removed in the same commit and the test joins the regular
//! gate.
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
//! ## Skipped (not failed) when `mise` OTP 28.3 is not installed
//!
//! `mise install` provisions the pinned OTP the test reads modules from; when
//! it is absent the test prints a notice and returns cleanly. CI provisions
//! mise (per `docs/process/bootstrap.md`).

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_sched::{BootExecutor, Scheduler};
use erly_symbols::Atom;

/// The `mise`-pinned OTP install root. Returns `None` when not installed --
/// the calling test prints a skip notice and returns cleanly.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/28.3");
    root.is_dir().then_some(root)
}

/// Walk `$OTP/lib/*/ebin` and return every ebin dir. The kernel/stdlib boot
/// resolves modules by `<module>.beam` on the code path; OTP layouts each lib
/// as `<otp_root>/lib/<name>-<vsn>/ebin/`.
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
    // Deterministic order so a failure log names the same files across runs.
    ebins.sort();
    ebins
}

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
/// with the current iteration's surface in the message.
///
/// **Iteration 1 surface (current):** the apply returns normally but the
/// process result is `{error, {kernel, {no_app_resource, kernel}}}` -- DREAM's
/// `application_controller:load_application/1` Rust intercept short-circuits
/// bare-atom args (no in-line resource) with `{error, {no_app_resource, X}}`
/// (`dreamvm-interp/src/lib.rs::handle_load_application`), so
/// `application:ensure_all_started/1`'s `ensure_loaded` step never reads
/// `<otp_root>/lib/kernel-*/ebin/kernel.app` off disk. Phase 1's file BIFs
/// (`prim_file:read_file` / `erl_prim_loader:read_file`) are in place; the
/// next iteration wires the intercept to consult the `.app` resource from the
/// code path and pass the parsed keys to `ApplicationController::load`.
#[test]
#[ignore = "phase3 empirical-loop probe: pass --ignored to iterate"]
fn phase3_application_ensure_all_started_kernel() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping phase3 probe: mise OTP 28.3 not installed");
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let script = make_script(vec![BootInstruction::Apply(ApplyEntry {
        module: atom("application"),
        function: atom("ensure_all_started"),
        args: vec![erly_etf::Term::Atom(atom("kernel"))],
    })]);

    let outcome = BootExecutor::new(&mut sched).run(&script);

    if let Err(e) = outcome {
        // The apply *crashed* -- a different surface than the iteration-1
        // pass-through error term. Re-run with `DREAMVM_TRACE_DISPATCH=1` for
        // the precise `undef` / shadow site emitted to stderr.
        panic!("phase3 probe: apply crashed (run with DREAMVM_TRACE_DISPATCH=1 for trace):\n  {e}");
    }

    // The apply returning normally is necessary but not sufficient: the body
    // might have returned an error term like `{error, {kernel, ...}}` without
    // crashing. The controller's `is_running` flag is the gate -- a Phoenix
    // tree can only start if kernel/stdlib/sasl are actually running.
    let (ctrl, _ets) = sched.application_env_mut();
    assert!(
        ctrl.is_running("kernel"),
        "phase3 probe: apply returned normally but kernel is NOT running. \
         Current iteration surface: `application_controller:load_application(atom, [])` \
         in `dreamvm-interp/src/lib.rs::handle_load_application` short-circuits the \
         bare-atom case with `{{error, {{no_app_resource, X}}}}`, so \
         `application:ensure_all_started/1`'s `ensure_loaded` step never reads \
         `kernel.app` from the code path. Next iteration: wire disk-based .app \
         resource resolution into the intercept (Phase 1 file BIFs are in place)."
    );
}
