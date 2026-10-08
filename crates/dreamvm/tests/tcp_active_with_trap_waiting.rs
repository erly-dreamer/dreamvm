//! Active-mode socket delivery with a background TrapWaiting process.
//!
//! Reproduces the structural condition of the inets probe:
//! - One process TrapWaiting (like httpd_acceptor waiting for the next connection)
//! - Two active-mode sockets (client + server)
//!
//! If this fails but tcp_two_active_sockets_probe passes,
//! the bug is specifically triggered by having a TrapWaiting process
//! while the has_trap_waiting retry loop runs.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::DreamModule;
use dreamvm_sched::{BootExecutor, Scheduler};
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
fn tcp_active_with_trap_waiting() {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    // Load gen_tcp and its wrappers from the pinned OTP code path, as the
    // ordinary sibling socket probe does.
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    for ebin in otp.ebin_dirs().expect("pinned OTP code path") {
        sched.code_path_mut().add_pathz(ebin);
    }

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("tcp_active_with_trap_waiting");
    preload_bytes(&mut sched, "tcp_active_with_trap_waiting", probe_bytes);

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
        name: "tcp_active_with_trap_waiting".into(),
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
                module: atom("tcp_active_with_trap_waiting"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(10_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "tcp_active_with_trap_waiting failed: {e}\n\
             Active-mode delivery broken when a background TrapWaiting process exists.\n\
             This is the structural condition of the inets probe step 4."
        );
    }
}
