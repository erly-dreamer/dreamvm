//! Tests active-mode socket delivery when OTP ebin dirs are on the code path.
//!
//! If this test fails but tcp_two_active_sockets_probe passes,
//! the issue is with loading OTP modules affecting socket delivery.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::DreamModule;
use dreamvm_sched::{BootExecutor, Scheduler};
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
fn tcp_active_with_otp_path() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping: no OTP installation available");
        return;
    };

    let otp_ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");

    // Add OTP ebin dirs to the code path (same as inets probe does).
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("tcp_two_active_sockets_probe");
    preload_bytes(&mut sched, "tcp_two_active_sockets_probe", probe_bytes);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _guard = runtime.handle().enter();

    // inet_config requires the genuine application environment owner.
    let atoms = sched.arc_atom_table();
    let kernel_keys = dreamvm_sched::kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app on the genuine OTP code path");
    let packed_kernel = dreamvm_sched::pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the original kernel application descriptor");
    let script = BootScript {
        name: "tcp_active_with_otp_path".into(),
        version: "1.0".into(),
        // The public TCP wrapper reads its default module from real inet_db.
        instructions: vec![
            dreamvm_code_server::BootInstruction::KernelProcess(
                dreamvm_code_server::KernelProcessEntry {
                    name: erly_symbols::Atom::from_utf8(b"application_controller")
                        .expect("AC atom"),
                    module: erly_symbols::Atom::from_utf8(b"application_controller")
                        .expect("AC atom"),
                    function: erly_symbols::Atom::from_utf8(b"start").expect("start atom"),
                    args: vec![packed_kernel],
                },
            ),
            BootInstruction::Apply(ApplyEntry {
                module: atom("inet_db"),
                function: atom("start"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("tcp_two_active_sockets_probe"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(5_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "tcp_active_with_otp_path failed: {e}\n\
             Adding OTP code path breaks active-mode socket delivery.\n\
             This reproduces the inets probe step 4 failure."
        );
    }
}
