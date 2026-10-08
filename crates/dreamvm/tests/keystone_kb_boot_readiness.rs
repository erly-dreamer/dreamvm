//! Verifies the supervised kernel processes available after boot.
//!
//! The probe drives the same synthetic boot used by the daemon through
//! [`BootExecutor`] and checks these registered processes:
//!
//! - `file_server_2` -- a `kernel_sup` child (`file_server:start_link/0` ->
//!   `gen_server:start_link({local, file_server_2}, ...)`,
//!   `kernel.erl` normal-mode child list).
//! - `logger` -- the boot-owned `kernelProcess(logger_server, start_link, [])`
//!   (`logger_server:start_link/0` registers `{local, logger}`).
//! - `logger_sup` -- a `kernel_sup` child
//!   (`supervisor:start_link({local, logger_sup}, ...)`,
//!   `kernel.erl:163`), the supervision the default `logger_std_h` needs.
//!
//! `timer_server` must remain absent. OTP starts it lazily when a caller first
//! uses a server-backed timer operation; ordinary kernel boot does not need it.
//!
//! Set `DREAM_OTP_ROOT` or put `erl` on `PATH`. Without either, the probe
//! prints a skip notice and returns cleanly.

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_process::RegName;
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "kernel_supervision_boot_readiness".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// Assert `name` resolves to a live, supervised pid in `sched`.
fn assert_live_registered(sched: &mut Scheduler, atoms: &AtomTable, name: &str) {
    let interned = atoms.intern(name).expect("atom");
    let pid = match sched.test_with_resident_ops(|residents| residents.whereis_name(&interned)) {
        Some(RegName::Pid(p)) => p,
        other => panic!(
            "{name} must be registered as a pid after kernel boot; \
             got {other:?}"
        ),
    };
    assert!(
        sched.test_contains_resident(&pid),
        "{name} resolved to a registered pid but the process is not alive"
    );
}

/// The kernel boot registers its supervised logger and file-server processes.
#[test]
fn kernel_boot_registers_supervised_front_doors() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping boot-readiness probe: no OTP installation available");
        return;
    };

    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the boot probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    // Start the application controller and logger, then let the kernel
    // application bring up kernel_sup and its children.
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
            args: vec![EtfTerm::Atom(atom("kernel"))],
        }),
    ]);

    if let Err(error) = BootExecutor::new(&mut sched).run(&script) {
        panic!("kernel boot probe failed:\n  {error}");
    }

    assert_live_registered(&mut sched, &atoms, "logger");
    assert_live_registered(&mut sched, &atoms, "logger_sup");
    assert_live_registered(&mut sched, &atoms, "file_server_2");

    // Timer startup is demand-driven, not part of ordinary kernel boot.
    let timer_name = atoms.intern("timer_server").expect("atom");
    assert!(
        sched
            .test_with_resident_ops(|residents| residents.whereis_name(&timer_name))
            .is_none(),
        "timer_server must remain unregistered until a timer operation needs it"
    );
}
