//! Shared harness for app-codec differential probes (snmp / diameter / megaco).
//!
//! Each probe compiles a small Erlang driver with the pinned `erlc`, boots a
//! minimal kernel on DREAM, loads the driver `.beam`, calls `Module:run/1`
//! with a selector atom *on DREAM* (so the real codec `.beam` runs on DREAM),
//! and asserts the returned binary's hex equals the committed OTP 29.0.5
//! reference bytes. This mirrors the eldap probe
//! (`eldap_ber_encode_probe.rs::eldap_request_pdus_ber_encode_byte_identical_to_otp`),
//! generalised over the codec app and selectors.
//!
//! The driver's `run/1` is expected to encode AND decode-round-trip internally
//! (a `=:=` match in the driver), so a green run also proves the decode path.
//! The harness only diffs the encoded bytes -- the strongest byte-level check.
//!
//! Skips clean when the pinned OTP toolchain is not installed.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{DreamModule, lower};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::ExitReason;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_sched::EntryPoint;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::SchedulerExitReason;
use dreamvm_sched::{
    BootExecutor, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

use crate::support;

/// One app-codec differential probe.
pub struct Probe {
    /// Short tag for the tmpdir (e.g. `"snmp-pdus"`).
    pub tag: &'static str,
    /// Driver module name (must match `-module(...)` in `driver_src`).
    pub module: &'static str,
    /// Driver `.erl` source. Must export `run/1` returning a flat binary.
    pub driver_src: &'static str,
    /// `lib/<prefix>*` app whose ebin carries the codec `.beam` (e.g.
    /// `"snmp-"`, `"diameter-"`, `"megaco-"`). Added to the code path so the
    /// driver can call the codec.
    pub codec_app_prefix: &'static str,
    /// When true, pass the OTP `lib` root as a `-I` include dir (drivers that
    /// `-include_lib("app/include/...")`).
    pub include_lib_root: bool,
    /// `(selector, expected_hex)` reference pairs.
    pub reference: &'static [(&'static str, &'static str)],
    /// Human label for the divergence assert message.
    pub diverge_label: &'static str,
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    support::otp_executable(otp_root, "erlc")
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
}

/// The ebin of the `lib/<prefix>*` app carrying the codec `.beam`.
fn app_ebin(otp_root: &Path, prefix: &str) -> Option<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let read = std::fs::read_dir(&lib_dir).ok()?;
    read.filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix))
        })
        .map(|p| p.join("ebin"))
        .filter(|p| p.is_dir())
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str, extra_includes: &[&Path]) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let mut cmd = Command::new(erlc);
    cmd.arg("-o").arg(dir);
    for a in extra_includes {
        cmd.arg("-I").arg(a);
    }
    cmd.arg(&erl);
    let status = cmd.status().expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "codec_diff_kernel_boot".into(),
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
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    }
}

fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<EtfTerm, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
        match sched.run_one() {
            #[cfg(feature = "term-heap-kernel-migration")]
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string());
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::dream_to_etf(&value).map_err(|error| error.to_string());
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                consecutive_drains += 1;
                if consecutive_drains > 500 {
                    return Err("scheduler drained repeatedly; encode did not complete".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 2000000 slots".into())
}

fn encode_one(
    sched: &mut Scheduler,
    module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    selector: &str,
) -> Result<Vec<u8>, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let sel_atom = sched
        .atom_table()
        .intern(selector)
        .expect("intern selector");
    #[cfg(feature = "term-heap-kernel-migration")]
    let entry_point = sched
        .prepare_selected_direct_entry(run_fn, &[EtfTerm::Atom(atom(selector))])
        .expect("prepare selected codec selector");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let entry_point = EntryPoint {
        function: run_fn,
        args: vec![Term::atom_indexed(sel_atom)],
    };
    let entry = sched.spawn_activated_module(module.clone(), entry_point, SpawnOpts::default());
    let result = drive_to_exit(sched, &entry)?;
    match &result {
        EtfTerm::Binary(bytes) => Ok(bytes.clone()),
        other => Err(format!(
            "run({selector}) must return a binary; got {other:?}"
        )),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Run a `Probe`: compile + boot + load + run each selector on DREAM, assert
/// every encode is byte-identical to its OTP 29.0.5 reference. Skips clean when
/// the pinned toolchain / app is absent.
pub fn run_probe_hex(probe: Probe) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let erlc = erlc_path(&otp_root);
    let ebins = otp_ebin_dirs(&otp_root);
    let Some(codec_ebin) = app_ebin(&otp_root, probe.codec_app_prefix) else {
        eprintln!(
            "SKIP: codec app ebin (lib/{}*) not found",
            probe.codec_app_prefix
        );
        return;
    };

    let dir = unique_tmpdir(probe.tag);
    let lib_root = otp_root.join("lib");
    let includes: Vec<&Path> = if probe.include_lib_root {
        vec![lib_root.as_path()]
    } else {
        Vec::new()
    };
    compile(&erlc, &dir, probe.module, probe.driver_src, &includes);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(codec_ebin);
    sched.code_path_mut().add_pathz(dir.clone());

    // Boot the kernel for a faithful environment (autoload + code path live).
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before codec probe");

    let probe_bytes =
        std::fs::read(dir.join(format!("{}.beam", probe.module))).expect("read driver .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse driver .beam");
    let module: DreamModule =
        lower(&repr, &dreamvm::build_bif_table()).expect("lower driver module");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");

    let mut failures = Vec::new();
    for (selector, expected_hex) in probe.reference {
        match encode_one(&mut sched, &module, selector) {
            Ok(bytes) => {
                let got = hex(&bytes);
                if &got.as_str() != expected_hex {
                    failures.push(format!(
                        "  {selector}:\n    DREAM: {got}\n    OTP:   {expected_hex}"
                    ));
                }
            }
            Err(e) => failures.push(format!("  {selector}: encode failed: {e}")),
        }
    }

    assert!(
        failures.is_empty(),
        "{} diverged from OTP 29.0.5:\n{}",
        probe.diverge_label,
        failures.join("\n")
    );
}
