//! Keystone K-B / KA-0 boot-readiness anchor.
//!
//! Verifies the "kernel boots through the real supervisor" claim BEFORE
//! KA-1 builds the lazy-`timer` / `logger_olp` path on top of it. The probe
//! drives the OTP-faithful synthetic boot (the same shape
//! `daemon_cmd::run_start_apps` synthesizes) through [`BootExecutor`] and
//! asserts the post-boot supervised front doors resolve to LIVE pids:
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
//! This is the anchor the KA-1 work stands on: it pins that the supervised
//! processes are real, registered pids on the AC-driven boot path. It does
//! NOT assert `timer` is up -- per KA-1, `timer` must stay LAZY (a normal
//! boot that never hits the logger_olp overload path never starts it, which
//! keeps the profiling call-count diffs green).
//!
//! ## Skipped (not failed) when the pinned OTP is absent
//!
//! Mirrors `phase3_otp_ac_kernelprocess_boot.rs`: without the `mise`-pinned
//! OTP 29.0.1 install, the probe prints a skip notice and returns clean.

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_process::RegName;
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// The `mise`-pinned OTP install root. `None` when not installed.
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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "keystone_kb_boot_readiness".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// Assert `name` resolves to a live, supervised pid in `sched`.
fn assert_live_registered(sched: &Scheduler, atoms: &AtomTable, name: &str) {
    let interned = atoms.intern(name).expect("atom");
    let pid = match sched.process_table().whereis_name(&interned) {
        Some(RegName::Pid(p)) => p,
        other => panic!(
            "{name} must be registered as a Pid after the AC-driven kernel boot; \
             got {other:?}"
        ),
    };
    assert!(
        sched.process_table().get(&pid).is_some(),
        "{name} resolved to a registered pid but the process is not alive"
    );
}

/// KA-0 boot-readiness anchor. See module docs for the green-state contract.
#[test]
fn keystone_kb_boot_readiness_supervised_front_doors() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping KA-0 boot-readiness anchor: mise OTP 29.0.1 not installed");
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

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the KA-0 anchor");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // OTP-faithful synthetic boot: AC start, logger_server kernelProcess, then
    // ensure_all_started(kernel) (which brings up kernel_sup and its children,
    // including logger_sup and file_server_2).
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

    if let Err(e) = BootExecutor::new(&mut sched).run(&script) {
        panic!("KA-0 boot-readiness anchor: boot driver failed:\n  {e}");
    }

    // The supervised front doors KA-1 builds on must all be live pids.
    assert_live_registered(&sched, &atoms, "logger");
    assert_live_registered(&sched, &atoms, "logger_sup");
    assert_live_registered(&sched, &atoms, "file_server_2");

    // KA-1 invariant: `timer` MUST NOT be up after a normal boot. Eager-starting
    // it pollutes the profiling call-count diffs (the first K-B attempt's
    // regression). A boot that never exercises the logger_olp overload path
    // must leave `timer` unregistered.
    let timer_name = atoms.intern("timer_server").expect("atom");
    assert!(
        sched.process_table().whereis_name(&timer_name).is_none(),
        "timer_server must stay LAZY: a normal kernel boot that does not hit the \
         logger_olp overload path must not start the timer server (eager-start \
         pollutes the profiling call-count diffs -- the K-B first-attempt regression)"
    );
}
