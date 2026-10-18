//! Active-mode socket delivery check within the inets boot context.
//!
//! Starts the full OTP kernel + inets supervisor tree (same as inets_probe.rs)
//! then performs a DIRECT TCP active-mode round-trip (bypassing httpc entirely).
//!
//! If this test passes but inets_probe step 4 (httpc round-trip) fails,
//! the issue is specific to how httpc/httpd uses sockets in that context,
//! NOT a general active-mode socket delivery failure in the inets boot context.
//!
//! Run: `cargo test -p dreamvm --test inets_with_active_check -- --nocapture`

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::DreamModule;
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    let _module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");
}

#[test]
fn inets_with_active_check() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping: no OTP installation available");
        return;
    };

    let otp_ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("inets_with_active_check");
    preload_bytes(&mut sched, "inets_with_active_check", probe_bytes);

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack validated kernel application descriptor");

    let script = BootScript {
        name: "inets_with_active_check".into(),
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
                args: vec![erly_etf::Term::Atom(atom("kernel"))],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("inets_with_active_check"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _guard = runtime.handle().enter();

    // The boot driver inherits its group leader when it is admitted. Prepare
    // the shipped init relay and kernel I/O before starting the kernel script;
    // kernel user_sup remains responsible for registering user.
    let io_bootstrap = BootScript {
        name: "inets_with_active_check_kernel_io".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::Apply(ApplyEntry {
                module: atom("dreamvm_user_io"),
                function: atom("ensure_init_relay"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("dreamvm_user_io"),
                function: atom("ensure_kernel_io_no_user"),
                args: vec![],
            }),
        ],
    };
    BootExecutor::new(&mut sched)
        .run(&io_bootstrap)
        .expect("canonical init relay and kernel I/O bootstrap");
    dreamvm_sched::controllers::boot_executor::admit_boot_init_identity(&mut sched)
        .expect("original boot owner admits its init relay");

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(50_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "inets_with_active_check failed: {e}\n\
             Active-mode socket delivery broken within the inets boot context.\n\
             This means the issue affects general socket delivery, not just httpc."
        );
    }
}
