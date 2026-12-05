//! Shared harness for app-codec differential probes (snmp / diameter / megaco).
//!
//! Compiles an Erlang driver with the pinned `erlc`, boots `VmIsolate`, loads the
//! driver `.beam`, calls `Module:run/1` with each selector atom on DREAM, and
//! asserts the returned binary's hex matches the committed the pinned OTP reference.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_host_runtime::core_vm::{CodePath, ExecOutcome, VmIsolate};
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
    /// `lib/<prefix>*` app whose ebin carries the codec `.beam`.
    pub codec_app_prefix: &'static str,
    /// When true, pass the OTP `lib` root as a `-I` include dir.
    pub include_lib_root: bool,
    /// `(selector, expected_hex)` reference pairs.
    pub reference: &'static [(&'static str, &'static str)],
    /// Human label for the divergence assert message.
    pub diverge_label: &'static str,
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// The position of the `lib/<prefix>*` app's `ebin` in the sorted, validated
/// OTP ebin list, so the selection cannot depend on directory enumeration.
fn codec_ebin_position(ebins: &[PathBuf], prefix: &str) -> Option<usize> {
    ebins.iter().position(|p| {
        p.parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name.to_string_lossy().starts_with(prefix))
    })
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Run a `Probe` on `VmIsolate` (`dreamvm_host_runtime::core_vm::VmIsolate`) against the pinned OTP reference.
pub fn run_probe_hex(probe: Probe) {
    let Some(otp_root) = support::otp_root(file!()) else {
        return;
    };
    let erlc = support::otp_executable(&otp_root, "erlc");
    let mut ebins = support::otp_ebin_dirs(&otp_root);
    let Some(codec_position) = codec_ebin_position(&ebins, probe.codec_app_prefix) else {
        eprintln!(
            "SKIP: codec app ebin (lib/{}*) not found",
            probe.codec_app_prefix
        );
        return;
    };
    let codec_ebin = ebins.remove(codec_position);

    let tmp = tempfile::Builder::new()
        .prefix(&format!("dreamvm-{}-", probe.tag))
        .tempdir()
        .expect("probe tempdir");
    let dir = tmp.path();
    let lib_root = otp_root.join("lib");
    let includes: Vec<&Path> = if probe.include_lib_root {
        vec![lib_root.as_path()]
    } else {
        Vec::new()
    };
    compile(&erlc, dir, probe.module, probe.driver_src, &includes);

    // The selected codec app ebin leads the path so another installed version
    // of the same app cannot shadow it (earlier directories win).
    ebins.insert(0, codec_ebin);
    ebins.push(dir.to_path_buf());

    let mut vm = VmIsolate::new();
    vm.enable_real_time_clock();
    vm.configure_code_path(CodePath::from_dirs(ebins));
    vm.ensure_kernel_io().expect("kernel I/O setup");

    let probe_bytes =
        std::fs::read(dir.join(format!("{}.beam", probe.module))).expect("read driver .beam");
    vm.load_bytes(&probe_bytes, probe.module)
        .expect("load driver .beam");

    let mut failures = Vec::new();
    for (selector, expected_hex) in probe.reference {
        match vm.run_scheduled_etf(probe.module, "run", &[EtfTerm::Atom(atom(selector))]) {
            Ok(ExecOutcome::Value(EtfTerm::Binary(ref bytes))) => {
                let got = hex(bytes);
                if &got.as_str() != expected_hex {
                    failures.push(format!(
                        "  {selector}:\n    DREAM: {got}\n    OTP:   {expected_hex}"
                    ));
                }
            }
            Ok(other) => {
                failures.push(format!("  {selector}: unexpected outcome {other:?}"));
            }
            Err(e) => failures.push(format!("  {selector}: scheduled ETF execution failed: {e}")),
        }
    }

    assert!(
        failures.is_empty(),
        "{} diverged from the pinned OTP:\n{}",
        probe.diverge_label,
        failures.join("\n")
    );
}
