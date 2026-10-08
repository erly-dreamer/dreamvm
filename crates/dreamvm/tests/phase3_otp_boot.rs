//! Boots the real OTP kernel application through DREAM's `BootExecutor`.
//!
//! The test loads modules from the selected OTP installation, starts the real
//! `application_controller` and `logger_server`, then calls
//! `application:ensure_all_started(kernel)`. It checks both that the call
//! completes and that the controller records `kernel` as running.
//!
//! To inspect a boot failure with dispatch tracing:
//!
//! ```sh
//! DREAMVM_TRACE_DISPATCH=1 cargo test -p dreamvm --test phase3_otp_boot \
//!   -- --nocapture
//! ```
//!
//! ## Why this uses a focused boot script
//!
//! A complete `start.boot` walk loads roughly 200 modules and exercises much
//! more than application startup. This smaller script keeps failures specific
//! to the kernel application lifecycle; separate boot tests cover the full
//! script.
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

#[test]
fn phase3_application_ensure_all_started_kernel() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping OTP boot probe: no OTP installation available");
        return;
    };

    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Start OTP's real application controller with the packed kernel
    // descriptor. The controller owns `ac_tab` and serves
    // `application:ensure_all_started/1`.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for phase3 boot");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("kernel application descriptor admits its authored atoms");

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
    // crashing. The running check uses the controller's `ac_tab` entry for
    // `{application_master, kernel}`, matching OTP's own state.
    assert!(
        sched.is_application_running("kernel"),
        "phase3 probe: apply returned normally but kernel is NOT running \
         per `ac_tab` lookup of {{application_master, kernel}}. \
         Re-run with DREAMVM_TRACE_DISPATCH=1 and inspect the dispatch trace."
    );
}
